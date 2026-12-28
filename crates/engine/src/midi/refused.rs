//! What happens when CoreMIDI refuses a client, for a moment or for good. It
//! never has to for this: [`ask`] refuses in its place.
//!
//! Which ports a process knows depends on its first client, so each test runs in
//! a process of its own.

use std::collections::BTreeMap;
use std::fs;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;

use coremidi::VirtualDestination;
use tempfile::TempDir;

use super::*;
use crate::live::{Preview, SILENT_VAR};
use crate::play::{Change, Line, Playback, Reason, prepare};
use crate::supercollider::SearchEnv;
use common::{Session, apart, library, request, warnings};

#[path = "../../tests/common/mod.rs"]
mod common;

/// The clients that Aion asks for: the one for the list of ports, and the one
/// that sends.
const PORTS: &str = "aion ports";
const OUTPUT: &str = "aion";

const STATUS: i32 = -304;
const ALWAYS: u32 = u32::MAX;

/// Says which test runs in this process, and which port it needs from it.
const ALONE_VAR: &str = "AION_TEST_ALONE";
const PORT_VAR: &str = "AION_TEST_PORT";

/// What to do with the requests for a client.
#[derive(Clone, Copy, Default)]
struct Refusals {
    /// How many more to refuse, and how long each of those takes.
    left: u32,
    takes: Duration,
    /// How many there were.
    asked: u32,
}

static REFUSALS: Mutex<BTreeMap<&str, Refusals>> = Mutex::new(BTreeMap::new());

pub fn ask(name: &str) -> Result<(), i32> {
    let mut all = REFUSALS.lock().unwrap();
    let Some(refusals) = all.get_mut(name) else {
        return Ok(());
    };
    refusals.asked += 1;
    if refusals.left == 0 {
        return Ok(());
    }
    refusals.left -= 1;
    let takes = refusals.takes;
    drop(all);
    std::thread::sleep(takes);
    Err(STATUS)
}

fn refuse(name: &'static str, left: u32, takes: Duration) {
    let refusals = Refusals {
        left,
        takes,
        asked: 0,
    };
    REFUSALS.lock().unwrap().insert(name, refusals);
}

fn asked(name: &str) -> u32 {
    REFUSALS.lock().unwrap()[name].asked
}

#[track_caller]
fn wait_for(what: &str, limit: Duration, mut has_come: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !has_come() {
        assert!(Instant::now() < deadline, "{what} took over {limit:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Ends the process with this.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// This program, to run only this test in it.
fn program(test: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([&format!("midi::refused::{test}"), "--exact", "--nocapture"])
        .env(ALONE_VAR, test)
        .env(SILENT_VAR, "1")
        .stdin(Stdio::null());
    command
}

/// Whether this is the process that only runs `test`. If not, runs it in one,
/// one at a time as they are sensitive to timing, and fails if it does.
#[track_caller]
fn is_alone(test: &str) -> bool {
    static ONE: Mutex<()> = Mutex::new(());
    if std::env::var(ALONE_VAR).is_ok_and(|name| name == test) {
        return true;
    }
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut running = Running(program(test).spawn().unwrap());
    wait_for(test, Duration::from_secs(90), || {
        running.0.try_wait().unwrap().is_some()
    });
    assert!(running.0.wait().unwrap().success(), "{test} failed");
    false
}

/// CoreMIDI can really refuse these too.
fn client(name: &str) -> Client {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match Client::new(name) {
            Ok(client) => return client,
            Err(status) => assert!(Instant::now() < deadline, "CoreMIDI error {status}"),
        }
        std::thread::sleep(AGAIN);
    }
}

/// A port of this process, and the messages that it got.
struct Virtual {
    name: String,
    log: Arc<Mutex<Vec<Vec<u8>>>>,
    /// When the first start came, in OSC time.
    started: Arc<Mutex<Option<u64>>>,
    _port: VirtualDestination,
    _client: Client,
}

impl Virtual {
    /// The thread that watches the ports has to be the first with a client.
    fn new() -> Self {
        get_ready();
        Self::early()
    }

    /// For when that does not matter.
    fn early() -> Self {
        let name = format!("aion-refused-{}", std::process::id());
        let client = client(&name);
        let log = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(Mutex::new(None));
        let port = client.virtual_destination(&name, {
            let (log, started) = (Arc::clone(&log), Arc::clone(&started));
            move |packets| {
                for packet in packets.iter() {
                    let mut data = packet.data();
                    while let Some(status) = data.first() {
                        if *status == START {
                            started.lock().unwrap().get_or_insert(now());
                        }
                        let length = if *status >= 0xf8 { 1 } else { 3 };
                        let (message, rest) = data.split_at(length);
                        log.lock().unwrap().push(message.to_vec());
                        data = rest;
                    }
                }
            }
        });
        Self {
            name,
            log,
            started,
            _port: port.unwrap(),
            _client: client,
        }
    }

    fn count(&self, status: u8) -> usize {
        let log = self.log.lock().unwrap();
        log.iter().filter(|message| message[0] == status).count()
    }

    /// Checks that nothing came before a start or after a stop, and that all
    /// notes ended.
    #[track_caller]
    fn assert_in_order(&self) {
        let log = self.log.lock().unwrap().clone();
        assert_eq!(log.first(), Some(&vec![START]), "{log:x?}");
        assert_eq!(log.last(), Some(&vec![STOP]), "{log:x?}");
        assert_eq!(log[1], [CLOCK], "{log:x?}");
        let count = |kind: u8| log.iter().filter(|message| message[0] == kind).count();
        assert!(count(NOTE_ON) > 0);
        assert_eq!(count(NOTE_ON), count(NOTE_OFF));
        assert_eq!((count(START), count(STOP)), (1, 1));
    }
}

/// A port of another process, as a device is.
struct OtherPort(String, Running);

impl OtherPort {
    fn new(name: &str) -> Self {
        let mut program = program("a_port_for_another_process");
        let running = Running(program.env(PORT_VAR, name).spawn().unwrap());
        Self(name.to_owned(), running)
    }

    /// Starts another process if CoreMIDI really refused that one. It then goes on
    /// to do so, but not for a new process.
    fn keep(&mut self) {
        if self.1.0.try_wait().unwrap().is_some() {
            *self = Self::new(&self.0);
        }
    }
}

/// Not a test of its own: it is the process of an [`OtherPort`].
#[test]
fn a_port_for_another_process() {
    let Ok(name) = std::env::var(PORT_VAR) else {
        return;
    };
    let client = Client::new(&name).expect("OtherPort starts another one");
    let _port = client.virtual_destination(&name, |_| {}).unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

/// This is what kept a port that was plugged in later from being seen at all.
#[test]
fn after_a_brief_refusal_new_ports_are_still_noticed() {
    if !is_alone("after_a_brief_refusal_new_ports_are_still_noticed") {
        return;
    }
    refuse(PORTS, 3, Duration::ZERO);
    let name = format!("aion-refused-other-{}", std::process::id());
    let start = Instant::now();
    let error = find(Some(&name)).unwrap_err();
    assert!(is_not_ready(&error), "{error:?}");
    // It does not wait for the answer.
    assert!(start.elapsed() < AGAIN);
    get_ready();
    assert!(start.elapsed() >= 3 * AGAIN);
    assert_eq!(asked(PORTS), 4);
    let error = find(Some(&name)).unwrap_err();
    assert_eq!(error.code, "no_midi_port");
    assert!(!error.message.contains("refused to"), "{error:?}");

    let mut other = OtherPort::new(&name);
    wait_for("the new port", Duration::from_secs(20), || {
        other.keep();
        find(Some(&name)).is_ok()
    });
    assert_eq!(asked(PORTS), 4);
}

#[test]
fn a_lasting_refusal_of_the_list_is_an_error_and_can_end_later() {
    if !is_alone("a_lasting_refusal_of_the_list_is_an_error_and_can_end_later") {
        return;
    }
    refuse(PORTS, ALWAYS, Duration::ZERO);
    let start = Instant::now();
    get_ready();
    let took = start.elapsed();
    assert!(took >= REFUSED && took < REFUSED + 5 * AGAIN, "{took:?}");
    let error = find(Some("no such port")).unwrap_err();
    assert_eq!(error.code, "no_midi_port");
    let message = &error.message;
    assert!(message.contains("the MIDI port \"no such port\""));
    assert!(message.contains("(error -304)"), "{message}");

    // It is not asked in vain for ever, but again when a port is needed.
    let before = asked(PORTS);
    std::thread::sleep(5 * AGAIN);
    assert_eq!(asked(PORTS), before);
    refuse(PORTS, 2, Duration::ZERO);
    assert!(is_not_ready(&find(None).unwrap_err()));
    get_ready();
    let error = find(None).unwrap_err();
    assert_eq!(error.code, "no_midi_port");
    assert!(!error.message.contains("-304"), "{error:?}");
}

/// Looking at the list while there is no client would keep it as it is for good.
#[test]
fn after_a_lasting_refusal_new_ports_are_still_noticed() {
    if !is_alone("after_a_lasting_refusal_new_ports_are_still_noticed") {
        return;
    }
    let name = format!("aion-refused-other-{}", std::process::id());
    refuse(PORTS, ALWAYS, Duration::ZERO);
    let error = port_names().unwrap_err();
    assert!(error.message.contains("(error -304)"), "{error:?}");
    get_ready();
    let error = find(Some(&name)).unwrap_err();
    assert!(error.message.contains("(error -304)"), "{error:?}");

    refuse(PORTS, 0, Duration::ZERO);
    get_ready();
    let error = find(Some(&name)).unwrap_err();
    assert!(error.message.contains("there is no MIDI port"), "{error:?}");
    let mut other = OtherPort::new(&name);
    wait_for("the new port", Duration::from_secs(20), || {
        other.keep();
        find(Some(&name)).is_ok()
    });
    assert!(port_names().unwrap().contains(&name));
}

/// What needed the ports can be gone by the time that CoreMIDI has refused.
#[test]
fn a_refusal_that_nobody_was_told_of_does_not_count_later() {
    if !is_alone("a_refusal_that_nobody_was_told_of_does_not_count_later") {
        return;
    }
    refuse(PORTS, ALWAYS, Duration::ZERO);
    assert!(is_not_ready(&find(None).unwrap_err()));
    wait_for("the refusal", REFUSED + 5 * AGAIN, || !is_asking());
    std::thread::sleep(FRESH + AGAIN);
    refuse(PORTS, 0, Duration::ZERO);
    let error = find(None).unwrap_err();
    assert!(is_not_ready(&error), "{error:?}");
    get_ready();
    assert_eq!(asked(PORTS), 1);
    let error = find(None).unwrap_err();
    assert_eq!(error.code, "no_midi_port");
    assert!(!error.message.contains("-304"), "{error:?}");
}

#[test]
fn an_output_opens_after_a_brief_refusal_and_not_after_a_lasting_one() {
    if !is_alone("an_output_opens_after_a_brief_refusal_and_not_after_a_lasting_one") {
        return;
    }
    let port = Virtual::new();
    let found = find(Some(&port.name)).unwrap();
    let open = || Output::open(&found, 0.0, |problem| panic!("{problem}"));

    refuse(OUTPUT, 3, Duration::ZERO);
    let mut opening = open();
    assert!(opening.wait(AGAIN).is_none());
    let mut output = opening.wait(REFUSED).unwrap().unwrap();
    assert_eq!(asked(OUTPUT), 4);
    let time = after(now(), Duration::from_millis(50));
    let note = |output: &Output| output.note(time, AGAIN, 1, 60, 100);
    // As if it had opened in the middle of a bar.
    note(&output);
    output.pulse(earlier(time, Duration::from_millis(20)));
    output.start(time);
    output.pulse(time);
    note(&output);
    std::thread::sleep(2 * AGAIN);
    drop(output);
    std::thread::sleep(AGAIN);
    port.assert_in_order();
    assert_eq!((port.count(CLOCK), port.count(NOTE_ON)), (1, 1));

    refuse(OUTPUT, ALWAYS, Duration::ZERO);
    let start = Instant::now();
    let error = open().wait(2 * REFUSED).unwrap().err().unwrap();
    let took = start.elapsed();
    assert!(took >= REFUSED && took < REFUSED + 5 * AGAIN, "{took:?}");
    assert_eq!(error.code, "midi_failed");
    assert!(error.message.ends_with("CoreMIDI error -304"), "{error:?}");

    // Nobody waits for this one any more.
    drop(open());
    std::thread::sleep(2 * AGAIN);
    let before = asked(OUTPUT);
    std::thread::sleep(5 * AGAIN);
    assert_eq!(asked(OUTPUT), before);
}

/// With the installed `scsynth`, not the one that waits for a [`Session`].
fn without_relay(library: &TempDir) {
    fs::write(
        library.path().join("aion.json"),
        r#"{"sc_version": "3.14.1"}"#,
    )
    .unwrap();
}

fn prepared(library: &TempDir, port: &Virtual) -> Playback {
    let request = crate::play::Request {
        midi: Some(&port.name),
        ..request(Preview::Digitakt)
    };
    let prepared = prepare(library.path(), &SearchEnv::from_process(), &request);
    prepared.unwrap().0
}

const MIDI_ONLY: &str = "export default pattern({ bpm: 480 }, [midi(1).play('x')])";

/// What it takes to end `scsynth` and all else, on a busy machine.
const END: Duration = Duration::from_secs(2);

#[test]
fn starting_waits_for_a_brief_refusal() {
    if !is_alone("starting_waits_for_a_brief_refusal") {
        return;
    }
    // The first client of all is the one that is refused.
    refuse(PORTS, 3, Duration::ZERO);
    refuse(OUTPUT, 3, Duration::ZERO);
    let port = Virtual::new();
    assert_eq!(asked(PORTS), 4);
    let library = library(MIDI_ONLY);
    without_relay(&library);
    let playback = prepared(&library, &port);
    let (sender, lines) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let player = std::thread::spawn({
        let stop = stop.clone();
        move || playback.run(stop, &sender)
    });
    wait_for("the third bar", Duration::from_secs(30), || {
        port.count(CLOCK) > 2 * PULSES_PER_BAR as usize
    });
    stop.store(true, Ordering::Relaxed);
    assert_eq!(player.join().unwrap(), Reason::Interrupted);
    assert_eq!(asked(OUTPUT), 4);
    let lines: Vec<_> = lines.iter().collect();
    assert!(matches!(&lines[0], Line::Start(start) if start.midi.is_some()));
    assert_eq!(warnings(&lines), Vec::<String>::new());
    std::thread::sleep(AGAIN);
    port.assert_in_order();
}

#[test]
fn starting_ends_with_a_lasting_refusal_or_ctrl_c() {
    if !is_alone("starting_ends_with_a_lasting_refusal_or_ctrl_c") {
        return;
    }
    let port = Virtual::new();
    let library = library(MIDI_ONLY);
    without_relay(&library);
    for is_stopped in [false, true] {
        // One of these takes long.
        refuse(OUTPUT, ALWAYS, Duration::from_millis(500));
        let playback = prepared(&library, &port);
        let (sender, lines) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let player = std::thread::spawn({
            let stop = stop.clone();
            move || playback.run(stop, &sender)
        });
        wait_for("scsynth", Duration::from_secs(30), || asked(OUTPUT) > 1);
        let start = Instant::now();
        stop.store(is_stopped, Ordering::Relaxed);
        let reason = player.join().unwrap();
        let took = start.elapsed();
        let lines: Vec<_> = lines.iter().collect();
        if is_stopped {
            assert!(took < END, "{took:?}");
            assert_eq!(reason, Reason::Interrupted);
            assert_eq!(lines, [Line::Stop { reason }]);
            continue;
        }
        assert!(took < REFUSED + END, "{took:?}");
        assert_eq!(reason, Reason::Failed);
        let [Line::Error { code, message, .. }, Line::Stop { .. }] = &lines[..] else {
            panic!("{lines:?}");
        };
        assert_eq!(*code, "midi_failed");
        assert!(message.ends_with("CoreMIDI error -304"), "{message}");
    }
    assert_eq!(port.log.lock().unwrap().len(), 0);
}

/// Bars of 400 ms with a hit every 100 ms.
fn text(id: u32, more: &str) -> String {
    format!(
        "export default pattern({{ bpm: 600 }}, [
            sound('hold', {{ id: {id} }}).play('x...'), {more}
        ])"
    )
}

fn save(library: &TempDir, text: &str) {
    fs::write(library.path().join("main.js"), text).unwrap();
}

/// Checks that each hit came when it should, and was sent in good time.
#[track_caller]
fn assert_audio_in_time(session: &Session) {
    let voices = session.voices();
    assert!(voices.len() > 10);
    for (index, voice) in voices.iter().enumerate() {
        let error = apart(voices[0].due, voice.due) - index as f64 * 0.1;
        assert!(error.abs() < 1e-6, "{index}: {error}");
        let ahead = apart(voice.at, voice.due);
        assert!(ahead > 0.04, "{index}: {ahead}");
    }
}

/// The next line that is not about a bar, and how long it took.
#[track_caller]
fn next(session: &Session) -> (Line, Duration) {
    let start = Instant::now();
    loop {
        match session.next() {
            Line::Bar { .. } => {}
            line => return (line, start.elapsed()),
        }
    }
}

#[track_caller]
fn assert_reloads(session: &Session, change: Change, limit: Duration) {
    let (line, took) = next(session);
    assert!(
        matches!(&line, Line::Reload(reload) if reload.change == change),
        "{line:?}"
    );
    assert!(took < limit, "{took:?}");
}

/// Each refusal takes longer than anything is sent ahead.
const SLOW: Duration = Duration::from_millis(150);

/// How long a save takes that has to wait for nothing.
const RELOAD: Duration = Duration::from_millis(1000);

#[test]
fn a_brief_refusal_while_playing_does_not_hold_up_the_audio() {
    if !is_alone("a_brief_refusal_while_playing_does_not_hold_up_the_audio") {
        return;
    }
    refuse(PORTS, 4, SLOW);
    refuse(OUTPUT, 4, SLOW);
    let port = Virtual::early();
    let library = library(&text(1, ""));
    let request = crate::play::Request {
        midi: Some(&port.name),
        once: false,
        ..request(Preview::Digitakt)
    };
    let mut session = Session::start(&library, &request);
    session.wait_for_bar((2, 1));
    // Until now, nothing needed a port.
    assert_eq!(asked(PORTS), 0);
    save(&library, &text(1, "midi(1).play('x')"));
    wait_for("the save", RELOAD, || asked(PORTS) > 0);
    // One that needs no port does not wait for the other.
    save(&library, &text(2, ""));
    assert_reloads(&session, Change::Parameter, RELOAD);
    assert!(asked(PORTS) < 5);
    save(&library, &text(2, "midi(1).play('x')"));
    assert_reloads(&session, Change::Structural, REFUSED);
    assert_eq!(asked(PORTS), 5);
    wait_for("the start", REFUSED, || port.count(NOTE_ON) > 8);
    assert_eq!(asked(OUTPUT), 5);
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());
    assert_audio_in_time(&session);
    std::thread::sleep(AGAIN);
    port.assert_in_order();
    // It started on a bar line of the audio.
    let start = port.started.lock().unwrap().unwrap();
    let bars = apart(session.voices()[0].due, start) / 0.4;
    assert!((bars - bars.round()).abs() < 0.1, "{bars}");
}

#[test]
fn a_lasting_refusal_while_playing_is_told_and_playing_goes_on() {
    if !is_alone("a_lasting_refusal_while_playing_is_told_and_playing_goes_on") {
        return;
    }
    const WITH: &str = "midi(1).play('x')";
    let wait = REFUSED + 2 * SLOW + RELOAD;
    refuse(PORTS, ALWAYS, SLOW);
    refuse(OUTPUT, ALWAYS, SLOW);
    let library = library(&text(1, ""));
    let name = format!("aion-refused-{}", std::process::id());
    let request = crate::play::Request {
        midi: Some(&name),
        once: false,
        ..request(Preview::Digitakt)
    };
    let mut session = Session::start(&library, &request);
    session.wait_for_bar((2, 1));

    // No list of ports.
    save(&library, &text(1, WITH));
    let (line, took) = next(&session);
    let Line::Error { code, message, .. } = line else {
        panic!("{line:?}");
    };
    assert_eq!(code, "no_midi_port");
    assert!(message.contains("(error -304)"), "{message}");
    assert!(message.ends_with("; what played before goes on"));
    assert!(took >= REFUSED && took < wait, "{took:?}");

    // The next save finds the port, but cannot open it. The rest of the pattern
    // changes at once.
    refuse(PORTS, 0, SLOW);
    let port = Virtual::new();
    save(&library, &text(2, WITH));
    assert_reloads(&session, Change::Structural, RELOAD);
    let (line, took) = next(&session);
    let Line::Warning(warning) = line else {
        panic!("{line:?}");
    };
    let message = &warning.message;
    assert!(message.contains("could not open the MIDI port"));
    assert!(message.ends_with("CoreMIDI error -304"), "{message}");
    assert!(took < wait, "{took:?}");
    assert_eq!(port.log.lock().unwrap().len(), 0);

    // The one after that can.
    save(&library, &text(3, WITH));
    assert_reloads(&session, Change::Parameter, RELOAD);
    wait_for("asking again", RELOAD, || asked(OUTPUT) > 0);
    refuse(OUTPUT, 0, SLOW);
    wait_for("the start", REFUSED, || port.count(NOTE_ON) > 8);
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());
    assert_audio_in_time(&session);
    std::thread::sleep(AGAIN);
    port.assert_in_order();
}

/// As when a device is plugged in after a save that CoreMIDI refused.
#[test]
fn a_save_after_a_lasting_refusal_finds_a_port_that_is_new() {
    if !is_alone("a_save_after_a_lasting_refusal_finds_a_port_that_is_new") {
        return;
    }
    const WITH: &str = "midi(1).play('x')";
    refuse(PORTS, ALWAYS, Duration::ZERO);
    let library = library(&text(1, ""));
    let name = format!("aion-refused-other-{}", std::process::id());
    let request = crate::play::Request {
        midi: Some(&name),
        once: false,
        ..request(Preview::Digitakt)
    };
    let mut session = Session::start(&library, &request);
    session.wait_for_bar((2, 1));
    save(&library, &text(1, WITH));
    let (line, _) = next(&session);
    assert!(
        matches!(&line, Line::Error { message, .. } if message.contains("(error -304)")),
        "{line:?}"
    );

    refuse(PORTS, 0, Duration::ZERO);
    let mut other = OtherPort::new(&name);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut text = text(1, WITH);
    loop {
        // The other process takes a moment.
        std::thread::sleep(5 * AGAIN);
        other.keep();
        text.push(' ');
        save(&library, &text);
        match next(&session).0 {
            Line::Reload(reload) => break assert_eq!(reload.change, Change::Structural),
            line => assert!(Instant::now() < deadline, "{line:?}"),
        }
    }
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());
    assert_audio_in_time(&session);
}

/// Stops while CoreMIDI does not even answer the request for this client.
fn stop_while_asking(name: &'static str) {
    let port = Virtual::early();
    let library = library(&text(1, ""));
    let request = crate::play::Request {
        midi: Some(&port.name),
        once: false,
        ..request(Preview::Digitakt)
    };
    refuse(name, ALWAYS, Duration::from_secs(20));
    let mut session = Session::start(&library, &request);
    session.wait_for_bar((1, 1));
    save(&library, &text(1, "midi(1).play('x')"));
    wait_for(name, RELOAD, || asked(name) > 0);
    session.wait_for_bar((5, 1));
    let start = Instant::now();
    session.finish(Reason::Interrupted);
    let took = start.elapsed();
    assert!(took < END, "{took:?}");
    assert_audio_in_time(&session);
}

#[test]
fn stopping_does_not_wait_for_the_list_of_ports() {
    if is_alone("stopping_does_not_wait_for_the_list_of_ports") {
        stop_while_asking(PORTS);
    }
}

#[test]
fn stopping_does_not_wait_for_the_port() {
    if is_alone("stopping_does_not_wait_for_the_port") {
        stop_while_asking(OUTPUT);
    }
}

/// Whether a port that opens late does so before a pause, during it, or once the
/// pattern goes on.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Opens {
    Before,
    During,
    After,
}

/// The device never got anything of this pattern when it pauses, so there is
/// nothing to continue. A pause must not start it either.
#[test]
fn a_port_that_opens_around_a_pause_starts_the_device_at_a_bar_line() {
    if !is_alone("a_port_that_opens_around_a_pause_starts_the_device_at_a_bar_line") {
        return;
    }
    // Bars of a second, with a hit on each line.
    let text = |id: u32, more: &str| {
        format!(
            "export default pattern({{ bpm: 240 }}, [
                sound('hold', {{ id: {id} }}).play('x... .... .... ....'), {more}
            ])"
        )
    };
    let pause = |session: &Session| {
        session.transport().pause();
        session.wait_for_pause();
    };
    let port = Virtual::new();
    // Whether the first MIDI track is saved during the pause, or before it.
    for (is_saved_paused, opens) in [
        (false, Opens::Before),
        (false, Opens::During),
        (false, Opens::After),
        (true, Opens::During),
        (true, Opens::After),
    ] {
        let what = format!("saved while paused: {is_saved_paused}, opens: {opens:?}");
        port.log.lock().unwrap().clear();
        *port.started.lock().unwrap() = None;
        let library = library(&text(1, ""));
        let request = crate::play::Request {
            midi: Some(&port.name),
            once: false,
            ..request(Preview::Digitakt)
        };
        let mut session = Session::start(&library, &request);
        session.wait_for_bar((2, 1));

        // It is asked again within 100 ms, for up to 3 s.
        refuse(OUTPUT, ALWAYS, Duration::ZERO);
        let open = || {
            refuse(OUTPUT, 0, Duration::ZERO);
            wait_for("the port", RELOAD, || asked(OUTPUT) > 0);
            std::thread::sleep(AGAIN / 2);
        };
        if is_saved_paused {
            pause(&session);
        }
        save(&library, &text(2, "midi(1).play('x')"));
        assert_reloads(&session, Change::Structural, RELOAD);
        if !is_saved_paused {
            session.wait_for_bar((1, 1));
            if opens == Opens::Before {
                open();
            }
            // In the middle of the first bar of the new pattern.
            pause(&session);
        }
        if opens == Opens::During {
            open();
        }
        // Longer than anything is sent ahead.
        std::thread::sleep(3 * AGAIN);
        assert_eq!(port.log.lock().unwrap().len(), 0, "{what}");

        let resumed = now();
        session.transport().resume();
        if opens == Opens::After {
            wait_for("the resume", RELOAD, || {
                session.phase() == crate::timeline::Phase::Playing
            });
            open();
        }
        wait_for("the start", REFUSED, || port.count(NOTE_ON) > 4);
        let start = port.started.lock().unwrap().unwrap();

        // From now on, a pause is for the device too.
        pause(&session);
        std::thread::sleep(2 * AGAIN);
        let stopped = port.log.lock().unwrap().clone();
        assert_eq!(stopped.last(), Some(&vec![STOP]), "{what}");
        std::thread::sleep(2 * AGAIN);
        assert_eq!(port.log.lock().unwrap().len(), stopped.len(), "{what}");
        session.transport().resume();
        let notes = port.count(NOTE_ON);
        wait_for("more notes", REFUSED, || port.count(NOTE_ON) > notes + 4);
        let lines = session.finish(Reason::Interrupted);
        assert_eq!(warnings(&lines), Vec::<String>::new(), "{what}");
        std::thread::sleep(AGAIN);

        let voices = session.voices();
        let mut lines = voices.iter().filter(|voice| voice.controls["id"] == 2.0);
        let first = lines.clone().next().unwrap();
        let line = lines.find(|voice| apart(voice.due, start).abs() < 0.04);
        let line = line.unwrap_or_else(|| panic!("{what}: no bar starts at {start}"));
        assert!(apart(resumed, line.due) > 0.0, "{what}");
        // With the port open by then, a new pattern brings its start.
        let is_first = is_saved_paused && opens == Opens::During;
        assert_eq!(line.id == first.id, is_first, "{what}");

        // Once started, it is always where the pattern is.
        let log = port.log.lock().unwrap().clone();
        assert_eq!(log[..2], [vec![START], vec![CLOCK]], "{what}");
        assert_eq!(log[stopped.len()], [CONTINUE], "{what}");
        assert_eq!(log.last(), Some(&vec![STOP]), "{what}");
        let count = |kind: u8| log.iter().filter(|message| message[0] == kind).count();
        assert_eq!((count(START), count(CONTINUE), count(STOP)), (1, 1, 2));
        assert_eq!(count(NOTE_ON), count(NOTE_OFF), "{what}");
        let (mut pulses, mut notes) = (0, 0);
        for message in &log {
            match message[0] {
                CLOCK => pulses += 1,
                NOTE_ON => {
                    assert_eq!(pulses, notes * 6 + 1, "{what}: note {notes}");
                    notes += 1;
                }
                _ => {}
            }
        }
    }
}
