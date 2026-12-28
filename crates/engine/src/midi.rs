//! Sending notes, clock, start, continue and stop to a MIDI port.
//!
//! Everything is handed to CoreMIDI a moment ahead with the exact time to send
//! it at, so how promptly this program runs does not matter to the beat. Only a
//! moment, because nothing can be taken back after that: a stop has to come
//! last.
//!
//! A pause is a stop too. A device keeps its position then, which is the last
//! pulse that it got. Continue tells it to go on from there with the next pulse,
//! while start puts it back to the beginning. There are no answers over MIDI, so
//! nobody here can know whether a device did what it was told.

use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use core_foundation::runloop::{CFRunLoop, kCFRunLoopDefaultMode};
use coremidi::{Client, Destination, Destinations, OutputPort, PacketBuffer};

use crate::config::FILE_NAME;
use crate::osc::{after, between, earlier, now};
use crate::pattern::STEPS_PER_BAR;
use crate::report::Error;

/// Clock pulses in a bar: 24 for each quarter note.
pub const PULSES_PER_BAR: u32 = 24 * STEPS_PER_BAR / 4;

/// How long ahead messages are handed to CoreMIDI.
const HANDOFF: Duration = Duration::from_millis(10);

/// How long a start or continue comes before what it is for, so that the device
/// is ready for it. After a start, the first pulse is the first beat.
const START_AHEAD: Duration = Duration::from_millis(1);

/// How long the port stays open after the last message.
const LINGER: Duration = Duration::from_millis(20);

/// How long to keep asking CoreMIDI for a client, as it sometimes refuses one for
/// a moment, and how long to wait before each time. Only threads that do nothing
/// else ask, as that must not hold up what plays.
const REFUSED: Duration = Duration::from_secs(3);
const AGAIN: Duration = Duration::from_millis(100);

/// How long after CoreMIDI refused for that long this is still its answer. After
/// that, it is asked again.
const FRESH: Duration = Duration::from_secs(1);

/// The code of the error that says to look for a port again later.
const NOT_READY: &str = "midi_not_ready";

const NOTE_OFF: u8 = 0x80;
const NOTE_ON: u8 = 0x90;
const CLOCK: u8 = 0xf8;
const START: u8 = 0xfa;
const CONTINUE: u8 = 0xfb;
const STOP: u8 = 0xfc;

/// A MIDI port that notes can be sent to.
#[derive(Debug, Clone)]
pub struct Port {
    pub name: String,
    destination: Destination,
}

/// The ports that there are now, or why CoreMIDI cannot be asked for them. Before
/// this process has a client, even looking at the list would keep it as it is then
/// for good. A [`Port`] only comes from here, so nothing is sent before then either.
fn ports() -> Result<Vec<Port>, Unknown> {
    match WATCH.look() {
        Watching::UpToDate => {}
        Watching::Asking => return Err(Unknown::NotReady),
        Watching::Refused { status, .. } => {
            let problem = format!("CoreMIDI refused to say which ports there are (error {status})");
            return Err(Unknown::Failed(problem));
        }
        Watching::NotStarted | Watching::GaveUp => {
            let problem = "could not start a thread to ask CoreMIDI which ports there are";
            return Err(Unknown::Failed(problem.to_owned()));
        }
    }
    let ports = Destinations.into_iter().filter_map(|destination| {
        let name = destination.display_name().or_else(|| destination.name())?;
        Some(Port { name, destination })
    });
    Ok(ports.collect())
}

/// Why the ports are not known.
enum Unknown {
    /// CoreMIDI is still being asked.
    NotReady,
    Failed(String),
}

impl Unknown {
    /// `wanted` says what the ports were needed for.
    fn error(self, wanted: &str) -> Error {
        match self {
            Self::NotReady => {
                let message = "CoreMIDI has not said yet which MIDI ports there are; try again";
                Error::new(NOT_READY, message)
            }
            Self::Failed(problem) => {
                let message = format!(
                    "{wanted}; {problem}; try again, and restart Aion if that does not help"
                );
                Error::new("no_midi_port", message)
            }
        }
    }
}

/// The names of the MIDI ports that there are now. This can wait for CoreMIDI.
pub fn port_names() -> Result<Vec<String>, Error> {
    get_ready();
    let ports = ports().map_err(|unknown| unknown.error("could not list the MIDI ports"))?;
    Ok(ports.into_iter().map(|port| port.name).collect())
}

/// The port with exactly this name. This does not wait for CoreMIDI: as long as
/// that has to be asked for the ports, it fails with an error that
/// [`is_not_ready`] knows.
pub fn find(name: Option<&str>) -> Result<Port, Error> {
    let not_chosen = format!(
        "the pattern has MIDI tracks, but no MIDI port is chosen; set midi_device in {FILE_NAME} \
         or use --midi <name>"
    );
    let mut ports = ports().map_err(|unknown| match name {
        Some(name) => unknown.error(&format!("could not look for the MIDI port {name:?}")),
        None => unknown.error(&not_chosen),
    })?;
    let problem = match name {
        Some(name) => match ports.iter().position(|port| port.name == name) {
            Some(at) => return Ok(ports.swap_remove(at)),
            None => format!("there is no MIDI port {name:?}"),
        },
        None => not_chosen,
    };
    let names: Vec<_> = ports
        .iter()
        .map(|port| format!("{:?}", port.name))
        .collect();
    let available = if names.is_empty() {
        "none are available".to_owned()
    } else {
        format!("available: {}", names.join(", "))
    };
    Err(Error::new(
        "no_midi_port",
        format!("{problem}; {available}"),
    ))
}

/// Whether [`find`] failed only because CoreMIDI is still being asked.
pub(crate) fn is_not_ready(error: &Error) -> bool {
    error.code == NOT_READY
}

/// Whether CoreMIDI is being asked, so that [`find`] cannot know the ports yet.
pub(crate) fn is_asking() -> bool {
    matches!(*WATCH.state(), Watching::Asking)
}

/// Waits until [`find`] knows the ports, or until CoreMIDI has refused to tell
/// for [`REFUSED`]. Not for a thread that has anything else to do.
pub(crate) fn get_ready() {
    WATCH.get_ready();
}

/// Asks CoreMIDI for a client, and again for a while if it refuses one. The
/// error is its last answer. Gives up earlier once nobody wants the client.
fn ask(name: &str, is_wanted: impl Fn() -> bool) -> Result<Client, i32> {
    let start = Instant::now();
    loop {
        match new_client(name) {
            Err(_) if start.elapsed() < REFUSED && is_wanted() => std::thread::sleep(AGAIN),
            result => return result,
        }
    }
}

fn new_client(name: &str) -> Result<Client, i32> {
    #[cfg(test)]
    refused::ask(name)?;
    Client::new(name)
}

/// Lets this process notice ports that come and go. CoreMIDI only updates its
/// list while the thread that made the first client runs its run loop. So one
/// thread does all of that, and is the first to ask for a client.
struct Watch {
    state: Mutex<Watching>,
    changed: Condvar,
}

static WATCH: Watch = Watch {
    state: Mutex::new(Watching::NotStarted),
    changed: Condvar::new(),
};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Watching {
    /// There is no thread yet.
    NotStarted,
    /// The thread asks for a client.
    Asking,
    /// The list stays up to date from now on.
    UpToDate,
    /// The thread gave up, as CoreMIDI refused with this status.
    Refused { status: i32, at: Instant },
    /// Somebody was told of that. The thread asks again when it is needed.
    GaveUp,
}

impl Watch {
    fn state(&self) -> MutexGuard<'_, Watching> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How it stands, without waiting. Lets the thread ask if it does not. A
    /// refusal is told only once and only while it is [`FRESH`], as nobody may have
    /// looked then. Otherwise, a look lets the thread ask again.
    fn look(&'static self) -> Watching {
        let mut state = self.state();
        match *state {
            Watching::Refused { at, .. } if at.elapsed() < FRESH => {
                std::mem::replace(&mut *state, Watching::GaveUp)
            }
            _ => self.start(&mut state),
        }
    }

    fn get_ready(&'static self) {
        let mut state = self.state();
        self.start(&mut state);
        let is_asking = |state: &mut Watching| *state == Watching::Asking;
        drop(self.changed.wait_while(state, is_asking));
    }

    fn start(&'static self, state: &mut Watching) -> Watching {
        match *state {
            Watching::Asking | Watching::UpToDate => {}
            Watching::Refused { .. } | Watching::GaveUp => {
                *state = Watching::Asking;
                self.changed.notify_all();
            }
            Watching::NotStarted => {
                let thread = std::thread::Builder::new().name("aion-midi-ports".to_owned());
                // Without it, the next look tries again.
                if thread.spawn(|| self.run()).is_ok() {
                    *state = Watching::Asking;
                }
            }
        }
        *state
    }

    fn run(&self) {
        let _client = loop {
            let result = ask("aion ports", || true);
            let mut state = self.state();
            *state = match result {
                Ok(_) => Watching::UpToDate,
                Err(status) => Watching::Refused {
                    status,
                    at: Instant::now(),
                },
            };
            self.changed.notify_all();
            if let Ok(client) = result {
                break client;
            }
            let is_idle = |state: &mut Watching| *state != Watching::Asking;
            drop(self.changed.wait_while(state, is_idle));
        };
        loop {
            // SAFETY: a constant of the system.
            let mode = unsafe { kCFRunLoopDefaultMode };
            CFRunLoop::run_in_mode(mode, Duration::from_secs(3600), false);
            // It returns at once if it has nothing to wait for.
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// What to do at a time.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    Start,
    Continue,
    Pulse,
    Note {
        /// From 0.
        channel: u8,
        note: u8,
        velocity: u8,
        /// How long the note lasts, in OSC time.
        length: u64,
    },
    /// Ends all notes, and stops the device if it runs.
    Stop,
}

/// An [`Output`] that another thread opens, as CoreMIDI may have to be asked
/// more than once. Dropping it ends that, without waiting for it.
pub struct Opening {
    opened: Receiver<Result<(Client, OutputPort), String>>,
    port: Port,
    offset_ms: f64,
    /// Stays here, as nothing that the caller waits for may depend on that
    /// thread. `None` once there was a result.
    on_problem: Option<OnProblem>,
    _is_wanted: Arc<()>,
}

type OnProblem = Box<dyn FnOnce(String) + Send>;

impl Opening {
    /// Waits for the result, but only for so long. It is given only once.
    pub fn wait(&mut self, patience: Duration) -> Option<Result<Output, Error>> {
        let opened = match self.opened.recv_timeout(patience) {
            Ok(opened) => opened,
            Err(RecvTimeoutError::Timeout) => return None,
            Err(RecvTimeoutError::Disconnected) => Err("its thread panicked".to_owned()),
        };
        let on_problem = self.on_problem.take()?;
        let output =
            opened.and_then(|opened| Output::new(opened, &self.port, self.offset_ms, on_problem));
        Some(output.map_err(|problem| {
            let name = &self.port.name;
            let message = format!("could not open the MIDI port {name:?}: {problem}");
            Error::new("midi_failed", message)
        }))
    }
}

/// An open port. Dropping it stops the device and ends all notes.
///
/// The times are the OSC times of the audio. The offset is added here.
pub struct Output {
    actions: Option<Sender<(u64, Action)>>,
    thread: Option<JoinHandle<()>>,
    offset_ms: f64,
    running: bool,
}

impl Output {
    /// `on_problem` is told once if sending fails. This does not wait. If CoreMIDI
    /// goes on refusing, the result comes after about 3 seconds.
    pub fn open(
        port: &Port,
        offset_ms: f64,
        on_problem: impl FnOnce(String) + Send + 'static,
    ) -> Opening {
        let (sender, opened) = channel();
        let is_wanted = Arc::new(());
        let wanted = Arc::downgrade(&is_wanted);
        let thread = std::thread::Builder::new().name("aion-midi-open".to_owned());
        let spawned = thread.spawn({
            let sender = sender.clone();
            move || {
                let client = ask("aion", || wanted.strong_count() > 0);
                let opened = client.and_then(|client| {
                    let output = client.output_port("aion")?;
                    Ok((client, output))
                });
                // Nobody may want it any more, and then it is closed again.
                let _ = sender.send(opened.map_err(|status| format!("CoreMIDI error {status}")));
            }
        });
        if let Err(e) = spawned {
            let _ = sender.send(Err(e.to_string()));
        }
        Opening {
            opened,
            port: port.clone(),
            offset_ms,
            on_problem: Some(Box::new(on_problem)),
            _is_wanted: is_wanted,
        }
    }

    fn new(
        (client, output): (Client, OutputPort),
        port: &Port,
        offset_ms: f64,
        on_problem: OnProblem,
    ) -> Result<Self, String> {
        let link = Link {
            _client: client,
            output,
            port: port.clone(),
            on_problem: Some(on_problem),
            last: 0,
        };
        let (actions, received) = channel();
        let thread = std::thread::Builder::new()
            .name("aion-midi".to_owned())
            .spawn(move || link.run(&received))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            actions: Some(actions),
            thread: Some(thread),
            offset_ms,
            running: false,
        })
    }

    /// Whether the device was told to run, and not to stop since.
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Starts the device. The first pulse has to come at the same `time`.
    pub fn start(&mut self, time: u64) {
        self.running = true;
        self.send(earlier(time, START_AHEAD), Action::Start);
    }

    /// Lets a device that was stopped go on from where it is. Nothing may come
    /// before `time`, and the next pulse has to be the one after the last that it
    /// got.
    pub fn go_on(&mut self, time: u64) {
        self.running = true;
        self.send(earlier(time, START_AHEAD), Action::Continue);
    }

    pub fn pulse(&self, time: u64) {
        // The port can open in the middle of a bar, before the device starts.
        if self.running {
            self.send(time, Action::Pulse);
        }
    }

    /// Plays a note if the device runs. `channel` counts from 1.
    pub fn note(&self, time: u64, length: Duration, channel: u8, note: u8, velocity: u8) {
        if !self.running {
            return;
        }
        let action = Action::Note {
            channel: channel - 1,
            note,
            velocity,
            length: after(0, length),
        };
        self.send(time, action);
    }

    /// Stops the device and ends all notes. What was to come at `time` or later
    /// is left out, a start or an earlier request to stop too. If `time` is over,
    /// this happens as soon as possible. A device that does not run by then is not
    /// told anything.
    pub fn stop(&mut self, time: u64) {
        self.running = false;
        self.send(time, Action::Stop);
    }

    fn send(&self, time: u64, action: Action) {
        let offset = Duration::from_secs_f64(self.offset_ms.abs() / 1000.0);
        let time = if self.offset_ms < 0.0 {
            earlier(time, offset)
        } else {
            after(time, offset)
        };
        if let Some(actions) = &self.actions {
            // It fails only if the thread panicked.
            let _ = actions.send((time, action));
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if self.running {
            self.stop(now());
        }
        // The thread ends once it has sent everything.
        self.actions = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The way to the port, on a thread of its own.
struct Link {
    /// The output needs it.
    _client: Client,
    output: OutputPort,
    port: Port,
    on_problem: Option<OnProblem>,
    /// The host time of the last message.
    last: u64,
}

impl Link {
    fn run(mut self, actions: &Receiver<(u64, Action)>) {
        let mut queue = Queue::new(now());
        let mut is_open = true;
        loop {
            let wait = queue
                .next_time()
                .map(|time| between(after(now(), HANDOFF), time));
            let received = match wait {
                None if !is_open => break,
                None => actions.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(wait) if is_open => actions.recv_timeout(wait),
                Some(wait) => {
                    std::thread::sleep(wait);
                    Err(RecvTimeoutError::Timeout)
                }
            };
            match received {
                Ok((time, action)) => queue.add(time, action),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => is_open = false,
            }
            self.send(&queue.take(after(now(), HANDOFF)));
        }
        // Closing the port would lose what is still to be sent.
        std::thread::sleep(HANDOFF + LINGER);
    }

    fn send(&mut self, messages: &[(u64, Vec<u8>)]) {
        if messages.is_empty() {
            return;
        }
        let clocks = Clocks::read();
        for (time, message) in messages {
            // CoreMIDI keeps the order of messages for the same time. Reading the
            // clocks again can put it a little earlier than before.
            self.last = self.last.max(clocks.host_time(*time));
            let packet = PacketBuffer::new(self.last, message);
            if let Err(status) = self.output.send(&self.port.destination, &packet)
                && let Some(on_problem) = self.on_problem.take()
            {
                on_problem(format!(
                    "could not send to the MIDI port {:?}: CoreMIDI error {status}",
                    self.port.name
                ));
            }
        }
    }
}

/// What is still to be sent. Times are in OSC time, and compared by how far
/// they are from `base`, as OSC time starts over in 2036.
struct Queue {
    base: u64,
    /// By time, and in the order in which they came.
    actions: BTreeMap<(u64, u64), Action>,
    count: u64,
    /// When the notes that sound end, by channel and note.
    sounding: HashMap<(u8, u8), u64>,
    /// Whether the device was started, by the messages that were taken.
    is_running: bool,
    /// The time of the last message that was taken.
    last: u64,
}

impl Queue {
    fn new(now: u64) -> Self {
        Self {
            // Nothing is ever this late.
            base: earlier(now, Duration::from_secs(3600)),
            actions: BTreeMap::new(),
            count: 0,
            sounding: HashMap::new(),
            is_running: false,
            last: 0,
        }
    }

    fn add(&mut self, time: u64, action: Action) {
        let mut time = time.wrapping_sub(self.base);
        if action == Action::Stop {
            time = time.max(self.last);
            self.actions.retain(|(other, _), _| *other < time);
        }
        self.count += 1;
        self.actions.insert((time, self.count), action);
    }

    /// The next note to end.
    fn next_end(&self) -> Option<(u64, (u8, u8))> {
        let ends = self.sounding.iter().map(|(key, end)| (*end, *key));
        ends.min()
    }

    /// Counted from `base`.
    fn next(&self) -> Option<u64> {
        let action = self.actions.keys().next().map(|(time, _)| *time);
        let end = self.next_end().map(|(time, _)| time);
        action.into_iter().chain(end).min()
    }

    fn next_time(&self) -> Option<u64> {
        self.next().map(|time| time.wrapping_add(self.base))
    }

    /// The messages up to `until`, in order.
    fn take(&mut self, until: u64) -> Vec<(u64, Vec<u8>)> {
        let until = until.wrapping_sub(self.base);
        let mut messages = Vec::new();
        while let Some(time) = self.next().filter(|time| *time <= until) {
            // Never before one that was sent already.
            self.last = self.last.max(time);
            let at = self.last.wrapping_add(self.base);
            let mut push = |message: &[u8]| messages.push((at, message.to_vec()));
            let off = |(channel, note)| [NOTE_OFF | channel, note, 0];
            // Notes end before anything else happens at that time.
            if let Some((_, key)) = self.next_end().filter(|(end, _)| *end == time) {
                self.sounding.remove(&key);
                push(&off(key));
                continue;
            }
            let Some((_, action)) = self.actions.pop_first() else {
                break;
            };
            match action {
                Action::Start => {
                    self.is_running = true;
                    push(&[START]);
                }
                Action::Continue => {
                    self.is_running = true;
                    push(&[CONTINUE]);
                }
                Action::Pulse => push(&[CLOCK]),
                Action::Note {
                    channel,
                    note,
                    velocity,
                    length,
                } => {
                    let key = (channel, note);
                    if self.sounding.insert(key, time + length).is_some() {
                        push(&off(key));
                    }
                    push(&[NOTE_ON | channel, note, velocity]);
                }
                Action::Stop => {
                    let mut left: Vec<_> = self.sounding.drain().map(|(key, _)| key).collect();
                    left.sort();
                    for key in left {
                        push(&off(key));
                    }
                    if std::mem::take(&mut self.is_running) {
                        push(&[STOP]);
                    }
                }
            }
        }
        messages
    }
}

// From the C library, which the standard library already links.
unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut Timebase) -> i32;
}

/// A tick of the host clock takes `numerator / denominator` nanoseconds.
#[repr(C)]
#[derive(Clone, Copy)]
struct Timebase {
    numerator: u32,
    denominator: u32,
}

/// The same moment on the system's clock and on the one that CoreMIDI uses.
struct Clocks {
    osc: u64,
    host: u64,
    timebase: Timebase,
}

impl Clocks {
    fn read() -> Self {
        let mut timebase = Timebase {
            numerator: 1,
            denominator: 1,
        };
        // SAFETY: it only writes to `timebase`.
        unsafe { mach_timebase_info(&mut timebase) };
        // SAFETY: it has no conditions.
        let host_now = || unsafe { mach_absolute_time() };
        // This thread can be interrupted between the clocks, so the reading that
        // took the least time counts.
        let readings = (0..4).map(|_| {
            let before = host_now();
            let osc = now();
            let took = host_now() - before;
            (took, osc, before + took / 2)
        });
        let (_, osc, host) = readings.min().unwrap_or((0, now(), host_now()));
        Self {
            osc,
            host,
            timebase,
        }
    }

    fn host_time(&self, time: u64) -> u64 {
        let ticks = |duration: Duration| {
            let nanos = duration.as_nanos() * u128::from(self.timebase.denominator);
            (nanos / u128::from(self.timebase.numerator)) as u64
        };
        // One of the two is 0.
        (self.host + ticks(between(self.osc, time))).saturating_sub(ticks(between(time, self.osc)))
    }
}

#[cfg(test)]
mod refused;

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 1 << 40;

    fn note(note: u8, length: u64) -> Action {
        Action::Note {
            channel: 2,
            note,
            velocity: 90,
            length,
        }
    }

    fn taken(queue: &mut Queue, until: u64) -> Vec<(u64, Vec<u8>)> {
        let messages = queue.take(BASE + until).into_iter();
        messages.map(|(at, bytes)| (at - BASE, bytes)).collect()
    }

    #[test]
    fn a_note_that_is_played_again_ends_first() {
        let mut queue = Queue::new(BASE);
        queue.add(BASE + 10, note(60, 20));
        queue.add(BASE + 20, note(60, 20));
        // Ends just as the next one starts.
        queue.add(BASE + 40, note(60, 5));
        let on = vec![0x92, 60, 90];
        let off = vec![0x82, 60, 0];
        assert_eq!(
            taken(&mut queue, 100),
            [
                (10, on.clone()),
                (20, off.clone()),
                (20, on.clone()),
                (40, off.clone()),
                (40, on),
                (45, off),
            ]
        );
        assert_eq!(queue.next_time(), None);
    }

    #[test]
    fn a_stop_ends_notes_and_drops_what_was_to_come() {
        let mut queue = Queue::new(BASE);
        queue.add(BASE + 9, Action::Start);
        for time in [10, 20, 30, 40] {
            queue.add(BASE + time, Action::Pulse);
        }
        queue.add(BASE + 20, note(60, 100));
        assert_eq!(taken(&mut queue, 25).len(), 4);
        // Not before what was sent already.
        queue.add(BASE + 5, Action::Stop);
        assert_eq!(
            taken(&mut queue, 1000),
            [(20, vec![0x82, 60, 0]), (20, vec![STOP])]
        );
    }

    #[test]
    fn an_earlier_stop_replaces_a_later_one() {
        for (second, at) in [(20, 20), (40, 30)] {
            let mut queue = Queue::new(BASE);
            queue.add(BASE + 10, Action::Start);
            queue.add(BASE + 10, note(60, 100));
            queue.add(BASE + 30, Action::Stop);
            queue.add(BASE + second, Action::Stop);
            let messages = taken(&mut queue, 1000);
            assert_eq!(
                messages[2..],
                [(at, vec![0x82, 60, 0]), (at, vec![STOP])],
                "{second}"
            );
        }
    }

    #[test]
    fn what_was_to_start_the_device_is_dropped_by_a_stop() {
        for action in [Action::Start, Action::Continue] {
            let mut queue = Queue::new(BASE);
            queue.add(BASE + 1, Action::Start);
            queue.add(BASE + 2, Action::Stop);
            assert_eq!(taken(&mut queue, 5).len(), 2);
            queue.add(BASE + 20, action);
            queue.add(BASE + 21, Action::Pulse);
            queue.add(BASE + 21, note(60, 100));
            queue.add(BASE + 10, Action::Stop);
            // It still stands, so it is not told again.
            assert_eq!(taken(&mut queue, 1000), []);
        }
    }

    #[test]
    fn times_are_compared_across_the_end_of_osc_time() {
        let mut queue = Queue::new(u64::MAX - 5);
        queue.add(4, Action::Pulse);
        queue.add(u64::MAX - 1, Action::Start);
        let messages = queue.take(10);
        assert_eq!(messages, [(u64::MAX - 1, vec![START]), (4, vec![CLOCK])]);
    }
}
