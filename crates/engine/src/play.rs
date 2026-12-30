//! What `aion play` does: loop a pattern, or play sounds one after another, in
//! a live `scsynth`.
//!
//! Every voice is sent a little ahead of time with the exact time to start at,
//! so how promptly this program runs does not matter to the beat. All times
//! come from the start of the pattern, never from the previous hit, so nothing
//! adds up over time.
//!
//! MIDI tracks go the same way, to a thread that keeps their time, see
//! [`crate::midi`].
//!
//! Meanwhile, another thread loads what is saved, see [`crate::reload`]. A new
//! pattern starts on a bar line, and is counted from there. What is heard when
//! is written down in a [`Timeline`].
//!
//! A pattern can be paused, see [`Transport`]. What was sent cannot be taken
//! back, so it stops before the first step that nothing was sent for. All later
//! times move once it goes on. A MIDI device is stopped at that step, and told to
//! continue if the same pattern goes on. Another pattern starts it afresh.

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use serde::Serialize;

use crate::check::{self, InspectedPattern, InspectedSound};
use crate::config::Config;
use crate::diagnostic::Diagnostic;
use crate::engines::{self, Compiler, Engine};
use crate::export::CAP_SECONDS;
use crate::js::NamedSound;
use crate::live::bus::CEILING;
use crate::live::{Event, Live, Loudest, Preview};
use crate::master::decibels;
use crate::meter::{INTERVAL, Meter};
use crate::midi::{self, Opening, Output, PULSES_PER_BAR, Port};
use crate::osc::{NOW, after, between, earlier, now};
use crate::pattern::{self, Difference, Params, Pattern, SAME_TIME, STEPS_PER_BAR, Structure};
use crate::reload::{self, Given, Program, Reloader, Source, Update, Version, Watched};
use crate::report::Error;
use crate::sclang::Limits;
use crate::supercollider::{self, Installation, SearchEnv};
use crate::timeline::{Bar, Timeline, Transport};

/// How long before its time each voice is sent. It is longer by as much as MIDI
/// is sent earlier than the audio.
pub const LOOKAHEAD: Duration = Duration::from_millis(100);

/// When a sound of a batch makes way for the next one, if it has not ended.
pub const BATCH_LIMIT: Duration = Duration::from_secs(3);

/// How long the last sound takes from the voice to the speakers: the delay of
/// the safety bus and the buffers of the audio device.
const TAIL: Duration = Duration::from_millis(100);

/// How long a loaded update can wait until it is noticed.
const TICK: Duration = Duration::from_millis(10);

/// How long a save that needs the MIDI port waits for it here. Far less than
/// [`LOOKAHEAD`], so that everything else is still sent in time.
const OPENING: Duration = Duration::from_millis(20);

/// The longest `duration` that is told apart from forever: about 30 years.
const MAX_SECONDS: f64 = 1e9;

/// One line of output.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Line {
    /// Audio runs, and playing starts.
    Start(Start),
    /// A sound starts to play.
    Sound(InspectedSound),
    /// A bar of the pattern starts. Both count from 1, `bar` within the cycle.
    Bar {
        cycle: u64,
        bar: u32,
    },
    /// The limiter had to turn the sound down. Reported once in each bar or
    /// sound.
    Clip {
        /// How far the peak was above what is allowed.
        over_db: f64,
    },
    /// What was saved is loaded. A save that changes an engine and something
    /// else gives two of these.
    Reload(Reload),
    Warning(Diagnostic),
    /// Playing goes on if this is about a save, and ends otherwise.
    Error {
        code: &'static str,
        message: String,
        diagnostics: Vec<Diagnostic>,
    },
    /// Nothing sounds any more. This is the last line.
    Stop {
        reason: Reason,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Start {
    pub file: String,
    pub preview: Preview,
    /// The default output if `None`.
    pub device: Option<String>,
    /// The MIDI port, if the pattern has MIDI tracks.
    pub midi: Option<String>,
    /// Whether the output is muted, see [`crate::live::SILENT_VAR`].
    pub silent: bool,
    /// What loops, unless sounds are played.
    pub pattern: Option<InspectedPattern>,
    /// The names of the sounds to play once.
    pub sounds: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reload {
    pub change: Change,
    /// The engines that changed, if this is [`Change::Engine`].
    pub engines: Vec<String>,
    /// The new pattern, if that is what changed.
    pub pattern: Option<InspectedPattern>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Change {
    /// Only parameters of sounds, or the notes of MIDI voices, changed. They
    /// apply at once.
    Parameter,
    /// The pattern changed in another way. The new one starts at the next bar,
    /// which is bar 1 of cycle 1, or with that bar when a pause ends. With
    /// sounds, they changed in another way.
    Structural,
    /// Engines changed. They apply from the next hit.
    Engine,
    /// What plays is what the files say. For a pattern, this is only reported
    /// after an error, or if a change was undone before it started.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    /// Every sound was played.
    Finished,
    /// It was asked to stop.
    Interrupted,
    /// An error line says why.
    Failed,
}

impl From<Error> for Line {
    fn from(error: Error) -> Self {
        Line::Error {
            code: error.code,
            message: error.message,
            diagnostics: error.diagnostics,
        }
    }
}

/// What to play, and how.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// From the library root.
    pub file: &'a Path,
    /// A sound or batch to play now and after each save, instead of the
    /// pattern.
    pub sound: Option<&'a str>,
    /// End after playing `sound` once.
    pub once: bool,
    pub preview: Preview,
    /// Overrides `audio_device`.
    pub device: Option<&'a str>,
    /// Overrides `midi_device`.
    pub midi: Option<&'a str>,
}

/// What a [`Playback`] plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Material {
    /// The pattern of the file, until it is stopped.
    Loop,
    /// One sound.
    Sound,
    /// The sounds of a batch, one after another.
    Batch,
}

/// Everything that is needed to play, checked and compiled.
pub struct Playback {
    file: String,
    config: Config,
    installation: Installation,
    preview: Preview,
    version: Version,
    /// `None` to play sounds only once.
    reloader: Option<Reloader>,
    timeline: Timeline,
    /// `None` if nobody shows the levels.
    meter: Option<Meter>,
}

/// Gets ready to play without opening the audio device. The diagnostics are
/// warnings.
pub fn prepare(
    root: &Path,
    env: &SearchEnv,
    request: &Request,
) -> Result<(Playback, Vec<Diagnostic>), Error> {
    let watched = Watched::look(root);
    let mut config = Config::load(root)?;
    if let Some(device) = request.device {
        config.audio_device = Some(device.to_owned());
    }
    if let Some(device) = request.midi {
        config.midi_device = Some(device.to_owned());
    }
    let source = Source {
        root: root.to_owned(),
        file: request.file.to_owned(),
        sound: request.sound.map(str::to_owned),
        midi_device: config.midi_device.clone(),
        midi: OnceCell::new(),
    };
    let (result, scripts) = source.evaluate(&AtomicBool::new(false));
    let (evaluation, program) = result?;
    let (installation, warnings) = supercollider::locate(&config, env)?;
    let mut compiler = Compiler::new(root, &installation, Limits::default());
    let build = compiler.build()?;
    if let Program::Loop(pattern) = &program
        && pattern.structure.has_midi()
    {
        // Nothing plays yet that this could hold up.
        midi::get_ready();
    }
    let version = source.check(&evaluation, program, &build)?;

    let file = source.label();
    let is_once = request.once && request.sound.is_some();
    let reloader = (!is_once).then(|| {
        Reloader::new(
            source,
            config.clone(),
            Given {
                audio_device: request.device.is_some(),
                midi_device: request.midi.is_some(),
            },
            compiler,
            build,
            (evaluation, &version),
            watched.with_scripts(scripts),
        )
    });
    let playback = Playback {
        file,
        config,
        installation,
        preview: request.preview,
        version,
        reloader,
        timeline: Timeline::default(),
        meter: None,
    };
    Ok((playback, warnings))
}

impl Playback {
    pub fn material(&self) -> Material {
        match self.version.program {
            Program::Loop(_) => Material::Loop,
            Program::Sounds(_, false) => Material::Sound,
            Program::Sounds(_, true) => Material::Batch,
        }
    }

    /// Where to look up what is heard while it plays. Nobody has to.
    pub fn timeline(&self) -> Timeline {
        self.timeline.clone()
    }

    /// Where to look up how loud it is while it plays. Unless this is called, the
    /// levels are dropped. A batch has none.
    pub fn meter(&mut self) -> Meter {
        self.meter.get_or_insert_default().clone()
    }

    /// Pauses and resumes the pattern, also before it runs. Nobody has to. `None`
    /// if it plays sounds.
    pub fn transport(&self) -> Option<Transport> {
        (self.material() == Material::Loop).then(|| Transport::new(self.timeline()))
    }

    /// Plays until something sets `stop`, or until the sounds are over if they
    /// play only once. When this returns, `scsynth` is gone and `stop` is set.
    ///
    /// `lines` receives what happens as it happens. Whoever prints it should do
    /// so on another thread, as a slow reader would hold up the beat here.
    pub fn run(mut self, stop: Arc<AtomicBool>, lines: &Sender<Line>) -> Reason {
        let reloader = self.reloader.take();
        let reason = match self.play(&stop, lines, reloader) {
            Ok(()) => Reason::Finished,
            // Nothing passes on that there is an update.
            Err(Halt::Interrupted | Halt::Updated) => Reason::Interrupted,
            Err(Halt::Failed(error)) => {
                let _ = lines.send(error.into());
                Reason::Failed
            }
        };
        stop.store(true, Ordering::Relaxed);
        let _ = lines.send(Line::Stop { reason });
        reason
    }

    fn play(
        &self,
        stop: &Arc<AtomicBool>,
        lines: &Sender<Line>,
        reloader: Option<Reloader>,
    ) -> Result<(), Halt> {
        // Being stopped looks like a failure to these.
        let halt = |error| {
            if stop.load(Ordering::Relaxed) {
                Halt::Interrupted
            } else {
                Halt::Failed(error)
            }
        };
        let live = Live::start(&self.config, &self.installation, self.preview, stop.clone());
        let (live, events) = live.map_err(halt)?;
        for (name, engine) in &self.version.engines {
            if let Some(synthdef) = &engine.synthdef {
                live.load(name, synthdef).map_err(halt)?;
            }
        }
        let (pattern, sounds) = match &self.version.program {
            Program::Loop(pattern) => (Some(check::inspect_pattern(&pattern.structure)), None),
            Program::Sounds(sounds, _) => {
                let names = sounds.iter().map(|sound| sound.name.clone());
                (None, Some(names.collect()))
            }
        };
        let (sender, updates) = channel();
        let link = reload::Player {
            loader: live.loader(),
            updates: sender,
            lines: lines.clone(),
            timeline: self.timeline(),
            stop: stop.clone(),
        };
        let mut player = Player {
            live,
            events,
            updates,
            update: None,
            stop,
            lines,
            timeline: &self.timeline,
            meter: self.meter.as_ref(),
            audition: None,
            is_pause_wanted: false,
            voices: HashMap::new(),
            started: HashSet::new(),
            releases: Vec::new(),
            limits: Vec::new(),
            warned: HashSet::new(),
            clipping: Clipping::default(),
            lookahead: self.lookahead(),
            midi: None,
            opening: None,
            midi_offset_ms: self.config.midi_offset_ms,
        };
        if let Some(port) = &self.version.midi {
            // Before anything can be heard.
            let mut opening = player.open_midi(port);
            let result = loop {
                if stop.load(Ordering::Relaxed) {
                    return Err(Halt::Interrupted);
                }
                if let Some(result) = opening.wait(TICK) {
                    break result;
                }
            };
            player.midi = Some(result.map_err(Halt::Failed)?);
        }
        player.tell(Line::Start(Start {
            file: self.file.clone(),
            preview: self.preview,
            device: self.config.audio_device.clone(),
            midi: self.version.midi.as_ref().map(|port| port.name.clone()),
            silent: player.live.is_silent(),
            pattern,
            sounds,
        }));
        // Ends once `finish` has set `stop`.
        std::thread::scope(|scope| {
            let is_once = reloader.is_none();
            if let Some(reloader) = reloader {
                let thread = std::thread::Builder::new().name("aion-reload".to_owned());
                let spawned = thread.spawn_scoped(scope, move || reloader.run(&link));
                if let Err(e) = spawned {
                    let message = format!("could not start a thread, so saves are ignored: {e}");
                    player.warn(Diagnostic::warning(message));
                }
            }
            let result = match self.version.program.clone() {
                Program::Loop(pattern) => player.play_pattern(pattern, self.preview),
                Program::Sounds(sounds, is_batch) => player.play_sounds(sounds, is_batch, is_once),
            };
            player.finish();
            result
        })
    }

    /// How long before its time everything is sent. It stays the same while
    /// playing, as a save can add the first MIDI track.
    fn lookahead(&self) -> Duration {
        let is_early = self.config.midi_offset_ms < 0.0 && self.config.midi_device.is_some();
        match self.version.program {
            Program::Loop(_) if is_early => {
                LOOKAHEAD + seconds(-self.config.midi_offset_ms / 1000.0)
            }
            _ => LOOKAHEAD,
        }
    }
}

/// Why playing ended early.
enum Halt {
    Interrupted,
    /// [`Player::update`] should be played instead.
    Updated,
    Failed(Error),
}

struct Player<'a> {
    live: Live,
    events: Receiver<Event>,
    updates: Receiver<Update>,
    /// The next one to deal with.
    update: Option<Update>,
    stop: &'a AtomicBool,
    lines: &'a Sender<Line>,
    timeline: &'a Timeline,
    meter: Option<&'a Meter>,
    /// The voice to trace, once `scsynth` says that it started, and the name of
    /// its sound.
    audition: Option<(i32, String)>,
    /// What the timeline said last.
    is_pause_wanted: bool,
    /// The voices that have not ended.
    voices: HashMap<i32, Voice>,
    /// Those of them that `scsynth` said it started.
    started: HashSet<i32>,
    /// When to set the gates of voices to 0, in OSC time. `scsynth` can only
    /// remember so many of these, so they are sent when their time comes.
    releases: Vec<(u64, i32)>,
    /// When voices are cut off that nothing else ends, and whether they were
    /// released before.
    limits: Vec<(u64, i32, bool)>,
    /// The engines that were reported for voices that do not end.
    warned: HashSet<Arc<str>>,
    clipping: Clipping,
    /// How long before its time everything is sent.
    lookahead: Duration,
    /// Open once a pattern has had MIDI tracks.
    midi: Option<Output>,
    /// The same, until it is open. The pattern goes on without it, and the device
    /// starts with the next bar after that.
    opening: Option<Opening>,
    midi_offset_ms: f64,
}

/// Where the player is in a pattern. All of these count over all cycles.
#[derive(Default)]
struct Position {
    /// What to send next: a hit of a sound, a MIDI note, a clock pulse, and a
    /// bar line.
    hit: u64,
    note: u64,
    pulse: u64,
    bar: u64,
}

/// A pattern that plays.
struct Course {
    pattern: Pattern,
    /// What to go on with from the next bar line, or after a pause.
    next: Option<Pattern>,
    /// The pattern for the timeline, and how many there were before it.
    shown: Arc<InspectedPattern>,
    revision: u64,
    /// When the pattern started, in OSC time. If it was held up or paused, it is
    /// as much later.
    start: u64,
    position: Position,
    /// The first step that nothing was sent for. Counts over all cycles.
    free: u64,
    /// Each track's last voice.
    last: Vec<Option<i32>>,
    /// A pause stopped the MIDI device within this pattern, and nothing was sent
    /// since. The next pulse is the one after the last that the device got.
    is_midi_held: bool,
}

impl Course {
    fn new(pattern: Pattern, start: u64) -> Self {
        Self {
            next: None,
            shown: Arc::new(check::inspect_pattern(&pattern.structure)),
            revision: 0,
            start,
            position: Position::default(),
            free: 0,
            last: vec![None; pattern.structure.tracks.len()],
            is_midi_held: false,
            pattern,
        }
    }

    /// When a step is heard, counted over all cycles.
    fn time_of(&self, step: u64) -> u64 {
        after(self.start, seconds(self.pattern.structure.time_of(step)))
    }

    /// The bar that a step is in, and the step within it.
    fn bar_of(&self, step: u64) -> (Bar, u32) {
        let bars = u64::from(self.pattern.structure.bars);
        let steps = u64::from(STEPS_PER_BAR);
        let bar = step / steps;
        let bar = Bar {
            at: self.time_of(bar * steps),
            cycle: bar / bars + 1,
            bar: (bar % bars) as u32 + 1,
            revision: self.revision,
            pattern: self.shown.clone(),
        };
        (bar, (step % steps) as u32)
    }

    /// The first step that can still be left out at `now`.
    fn next_free(&self, now: u64) -> u64 {
        if !between(now, self.start).is_zero() {
            return self.free;
        }
        let since = between(self.start, now).as_secs_f64();
        self.free.max(self.pattern.structure.step_after(since))
    }
}

/// A pause that was asked for. Its step is the first one that is left out, and
/// the one to go on with. It counts over all cycles.
#[derive(Clone, Copy)]
enum Pause {
    /// Nothing has changed yet, so it can still be called off. There is no step
    /// yet either: which one it can be depends on what is sent until then, on
    /// when the pattern started, which a stall moves, and on which one plays.
    Planned,
    /// All voices and MIDI notes were told to end at this step. From here on,
    /// nothing is sent, and the times of the pattern stay as they are.
    Released(u64),
    /// The time of the step has come.
    Held(u64),
}

/// The bar lines that were sent, until they are printed.
type Upcoming = VecDeque<(u64, Announced, Line)>;

/// What to send next.
enum Item<'a> {
    /// While it plays, the pattern can only be replaced here, as nothing after
    /// the line was sent.
    Line,
    Pulse,
    Note(&'a pattern::Note),
    Hit(&'a pattern::Event),
}

impl Position {
    /// The next item, and its time in seconds from the start of the pattern.
    /// All that is in a bar comes after its line and before the next one.
    fn next<'a>(&self, pattern: &'a Pattern) -> (f64, Item<'a>) {
        let Pattern {
            structure,
            events,
            notes,
        } = pattern;
        let bars = u64::from(structure.bars);
        let cycle_seconds = structure.cycle_seconds();
        let bar_seconds = cycle_seconds / f64::from(structure.bars);
        // Finds the bar with whole numbers, as the times are rounded.
        let cycle_of = |index: u64, count: usize| {
            let count = count as u64;
            (count > 0).then(|| (index / count, (index % count) as usize))
        };
        let mut next: Option<(f64, Item)> = None;
        let mut offer = |bar: u64, time: f64, item: Item<'a>| {
            // Of those at the same time, the first one offered.
            if bar < self.bar && next.as_ref().is_none_or(|(first, _)| time < *first) {
                next = Some((time, item));
            }
        };
        if structure.has_midi() {
            let pulses = u64::from(PULSES_PER_BAR);
            let time = self.pulse as f64 * (bar_seconds / f64::from(PULSES_PER_BAR));
            offer(self.pulse / pulses, time, Item::Pulse);
        }
        if let Some((cycle, index)) = cycle_of(self.note, notes.len()) {
            let note = &notes[index];
            let bar = cycle * bars + u64::from(note.bar());
            let time = cycle as f64 * cycle_seconds + note.time;
            offer(bar, time, Item::Note(note));
        }
        if let Some((cycle, index)) = cycle_of(self.hit, events.len()) {
            let event = &events[index];
            let bar = cycle * bars + u64::from(event.bar());
            let time = cycle as f64 * cycle_seconds + event.time;
            offer(bar, time, Item::Hit(event));
        }
        next.unwrap_or((self.bar as f64 * bar_seconds, Item::Line))
    }
}

/// A voice that was sent to `scsynth`.
struct Voice {
    engine: Arc<str>,
    /// When it starts, in OSC time.
    start: u64,
    /// The index of its track.
    track: usize,
    /// The parameters that its step sets.
    overrides: Arc<Params>,
}

/// The number of a bar or sound that `scsynth` was told about.
struct Announced(i32);

/// Which bar or sound the clipping belongs to. `scsynth` works ahead, so it
/// notices some of it before that bar or sound is heard and printed. All of the
/// numbers count bars or sounds from 1.
#[derive(Default)]
struct Clipping {
    /// The last one that `scsynth` was told about.
    sent: i32,
    /// The last one that was printed.
    printed: i32,
    /// The last one that clipped.
    clipped: i32,
    /// What to report as soon as `clipped` is printed.
    held: Option<Line>,
}

impl Player<'_> {
    /// Loops the pattern until something stops it.
    fn play_pattern(&mut self, pattern: Pattern, preview: Preview) -> Result<(), Halt> {
        let mut course = Course::new(pattern, after(now(), self.lookahead));
        let mut upcoming = Upcoming::new();
        let mut pause: Option<Pause> = None;
        if let Some(meter) = self.meter {
            meter.follow(now());
        }
        loop {
            if let Some(update) = self.update.take() {
                self.apply(update, &mut course.pattern, &mut course.next);
                if let Some(Pause::Held(step)) = pause {
                    self.show_held(&course, step);
                }
            }

            self.is_pause_wanted = self.timeline.is_pause_wanted();
            match pause {
                None if self.is_pause_wanted => pause = Some(Pause::Planned),
                Some(Pause::Planned) if !self.is_pause_wanted => pause = None,
                // If the voices were told to end, it has to come to that first.
                Some(Pause::Held(step)) if !self.is_pause_wanted => {
                    // What was loaded before counts.
                    self.update = self.updates.try_recv().ok();
                    if self.update.is_some() {
                        continue;
                    }
                    if self.stop.load(Ordering::Relaxed) {
                        return Err(Halt::Interrupted);
                    }
                    self.resume(&mut course, step, preview);
                    pause = None;
                }
                _ => {}
            }

            match pause {
                Some(Pause::Released(step)) => {
                    let time = course.time_of(step);
                    let now = now();
                    if between(now, time).is_zero() {
                        // They all come before the step.
                        self.begin_bars(&mut upcoming, now);
                        self.show_held(&course, step);
                        pause = Some(Pause::Held(step));
                    } else {
                        self.idle(time, &mut upcoming)?;
                    }
                    continue;
                }
                Some(Pause::Held(_)) => {
                    self.idle(after(now(), LOOKAHEAD), &mut upcoming)?;
                    continue;
                }
                _ => {}
            }

            let (next_seconds, item) = course.position.next(&course.pattern);

            // Being a little late is made up for. But after the computer slept
            // or this process was suspended, it would play all that was missed
            // at once.
            let looked = now();
            let late = between(after(course.start, seconds(next_seconds)), looked);
            if late > LOOKAHEAD {
                let by = late + self.lookahead;
                course.start = after(course.start, by);
                self.timeline.hold_up(by, looked);
                self.warn(Diagnostic::warning(format!(
                    "playback was held up for {:.1} seconds; it goes on from where it was",
                    late.as_secs_f64()
                )));
            }

            if let Some(Pause::Planned) = pause {
                // By the same look at the clock, so that a stall in between
                // does not count as time that was played.
                let step = course.next_free(looked);
                // Otherwise, something before the step is still to be sent.
                if next_seconds > course.pattern.structure.time_of(step) - SAME_TIME {
                    let time = course.time_of(step);
                    // The voices are told as late as hits are sent. Until then,
                    // nothing is lost if it is called off.
                    let wait = between(after(looked, self.lookahead), time);
                    if wait.is_zero() {
                        if step > 0 {
                            let (bar, last) = course.bar_of(step - 1);
                            self.timeline.pause_after(bar.time_of(last));
                        }
                        self.release_all(time);
                        if let Some(midi) = &mut self.midi {
                            // It does not run if it was only just to continue.
                            course.is_midi_held |= midi.is_running();
                            midi.stop(time);
                        }
                        course.last.fill(None);
                        pause = Some(Pause::Released(step));
                    } else {
                        self.idle(after(looked, wait), &mut upcoming)?;
                    }
                    continue;
                }
            }
            self.timeline.vouch(now());

            self.begin_bars(&mut upcoming, now());
            let time = after(course.start, seconds(next_seconds));
            let wait = between(after(now(), self.lookahead), time);
            if !wait.is_zero() {
                self.idle(after(now(), wait), &mut upcoming)?;
                continue;
            }

            let free = course.pattern.structure.step_after(next_seconds);
            course.free = course.free.max(free);
            // Only now, with the first message, as another pause or pattern could
            // come before it. Another pattern starts the device below.
            let is_replaced = matches!(item, Item::Line) && course.next.is_some();
            if course.is_midi_held && !is_replaced {
                course.is_midi_held = false;
                if let Some(midi) = &mut self.midi {
                    midi.go_on(time);
                }
            }
            let event = match item {
                Item::Hit(event) => event,
                Item::Pulse => {
                    if let Some(midi) = &self.midi {
                        midi.pulse(time);
                    }
                    course.position.pulse += 1;
                    continue;
                }
                Item::Note(note) => {
                    if let Some(midi) = &self.midi {
                        let length = seconds(course.pattern.structure.step_seconds());
                        midi.note(time, length, note.channel, note.note, note.velocity);
                    }
                    course.position.note += 1;
                    continue;
                }
                Item::Line => {
                    self.take_over(&mut course, time, preview);
                    if let Some(midi) = &mut self.midi {
                        match (midi.is_running(), course.pattern.structure.has_midi()) {
                            (false, true) => midi.start(time),
                            (true, false) => midi.stop(time),
                            _ => {}
                        }
                    }
                    let number = self.announce(time);
                    let step = course.position.bar * u64::from(STEPS_PER_BAR);
                    let (sent, _) = course.bar_of(step);
                    let Bar { cycle, bar, .. } = sent;
                    self.timeline.add(sent, now());
                    upcoming.push_back((time, number, Line::Bar { cycle, bar }));
                    course.position.bar += 1;
                    course.free = course.free.max(step + 1);
                    continue;
                }
            };
            let last = &mut course.last[event.track];
            if let Some(voice) = last.take()
                && preview == Preview::Digitakt
                && self.voices.contains_key(&voice)
            {
                self.cut(time, voice);
            }
            let cycle = course.position.hit / course.pattern.events.len() as u64 + 1;
            let seed = event.synth_seed(cycle);
            let voice = Voice {
                engine: event.engine.clone(),
                start: time,
                track: event.track,
                overrides: event.overrides.clone(),
            };
            // `None` leaves the hit out while scsynth restarts.
            *last = self.start(voice, &event.params(), seed, event.duration);
            if let Some(voice) = *last
                && preview == Preview::Stereo
            {
                // No later hit ends it, so it could stay until scsynth is full.
                let limit = seconds(event.duration.unwrap_or(0.0) + CAP_SECONDS);
                self.limits
                    .push((after(time, limit), voice, event.duration.is_some()));
            }
            course.position.hit += 1;
            // Notices a request to stop even if there is always a hit to send.
            self.listen(now(), None)?;
        }
    }

    /// Lets the pattern that waits start at `time`, if there is one.
    fn take_over(&mut self, course: &mut Course, time: u64, preview: Preview) {
        let Some(next) = course.next.take() else {
            return;
        };
        self.leave_tracks(&mut course.last, &next, preview, time);
        course.shown = Arc::new(check::inspect_pattern(&next.structure));
        course.revision += 1;
        course.pattern = next;
        course.start = time;
        course.position = Position::default();
        course.free = 0;
        course.is_midi_held = false;
    }

    /// Tells all voices to end at `time`.
    fn release_all(&mut self, time: u64) {
        let voices: Vec<_> = self.voices.keys().copied().collect();
        for voice in voices {
            self.cut(time, voice);
        }
    }

    /// Sends nothing until `until`, but prints the bars that start. Can return
    /// before, as [`Player::listen`] does and after each bar.
    fn idle(&mut self, until: u64, upcoming: &mut Upcoming) -> Result<(), Halt> {
        let now = now();
        self.begin_bars(upcoming, now);
        let mut wait = between(now, until);
        if let Some((at, ..)) = upcoming.front() {
            wait = wait.min(between(now, *at));
        }
        self.listen(after(now, wait), None)
    }

    /// Shows the step that comes next, which is the first one of the pattern
    /// that waits, if there is one.
    fn show_held(&self, course: &Course, step: u64) {
        let (bar, step) = match &course.next {
            Some(next) => {
                let bar = Bar {
                    at: now(),
                    cycle: 1,
                    bar: 1,
                    revision: course.revision + 1,
                    pattern: Arc::new(check::inspect_pattern(&next.structure)),
                };
                (bar, 0)
            }
            None => course.bar_of(step),
        };
        // First, so that whoever sees the pause sees the last levels too.
        if let Some(meter) = self.meter {
            meter.hold(now());
        }
        self.timeline.hold(bar, step);
    }

    /// Goes on after a pause, with its step or with the pattern that waits.
    fn resume(&mut self, course: &mut Course, step: u64, preview: Preview) {
        let time = after(now(), self.lookahead);
        let step = if course.next.is_some() {
            self.take_over(course, time, preview);
            0
        } else {
            let before = seconds(course.pattern.structure.time_of(step));
            course.start = earlier(time, before);
            // Another pause must not go back.
            course.free = step;
            step
        };
        if let Some(meter) = self.meter {
            // `scsynth` works ahead, so the first report with this step in it can
            // come a little before it is heard.
            meter.follow(earlier(time, INTERVAL));
        }
        let (bar, step) = course.bar_of(step);
        self.timeline.resume(bar, step, now());
    }

    /// Changes the parameters of `pattern` at once if that is all that is new.
    /// Otherwise, makes the update the `next` pattern.
    fn apply(&mut self, update: Update, pattern: &mut Pattern, next: &mut Option<Pattern>) {
        let Update {
            version,
            changed_engines,
            recovered,
        } = update;
        let Program::Loop(new) = version.program else {
            return;
        };
        if let Some(port) = &version.midi
            && self.midi.is_none()
            && self.opening.is_none()
        {
            self.opening = Some(self.open_midi(port));
            // Mostly, it is open in time for the next bar.
            self.take_opened(OPENING);
        }
        let mut is_told = !changed_engines.is_empty();
        if is_told {
            self.tell_reload(Change::Engine, changed_engines, None);
        }
        let difference = pattern.structure.difference(&new.structure);
        let inspected = Some(check::inspect_pattern(&new.structure));
        // Before the lines that tell of it, so that nobody sees less than those.
        let is_waiting = difference == Some(Difference::Structure);
        self.timeline.wait(is_waiting);
        match difference {
            Some(Difference::Structure) => {
                let waiting = next.as_ref().map(|next| &next.structure);
                let is_new = waiting.is_none_or(|old| old.difference(&new.structure).is_some());
                if is_new {
                    self.tell_reload(Change::Structural, Vec::new(), inspected);
                    is_told = true;
                }
                *next = Some(new);
            }
            Some(Difference::Params) => {
                self.set_params(&pattern.structure, &new.structure, &version.engines);
                self.tell_reload(Change::Parameter, Vec::new(), inspected);
                is_told = true;
                *pattern = new;
                *next = None;
            }
            None => {
                if next.take().is_some() && !is_told {
                    self.tell_reload(Change::None, Vec::new(), None);
                    is_told = true;
                }
            }
        }
        if recovered && !is_told {
            self.tell_reload(Change::None, Vec::new(), None);
        }
    }

    /// Brings the voices up to date with the sounds of their tracks. The two
    /// patterns only differ in parameters.
    fn set_params(&self, old: &Structure, new: &Structure, engines: &BTreeMap<String, Engine>) {
        for (index, (old, new)) in old.tracks.iter().zip(&new.tracks).enumerate() {
            // Notes that sound over MIDI stay as they are.
            let (Some(old), Some(new)) = (old.sound(), new.sound()) else {
                continue;
            };
            let (engine, old, new) = (&new.engine, &old.params, &new.params);
            let mut changes = Params::clone(new);
            changes.retain(|name, value| old.get(name) != Some(value));
            // One that is not set any more goes back to the engine's default.
            let specs = engines.get(&**engine).and_then(|e| e.specs.as_ref());
            for name in old.keys().filter(|name| !new.contains_key(*name)) {
                if let Some(spec) = specs.and_then(|specs| specs.get(name)) {
                    changes.insert(name.clone(), spec.default);
                }
            }
            // This can include voices from before the last structural change.
            let voices = self.voices.iter();
            for (id, voice) in voices.filter(|(_, v)| v.track == index && v.engine == *engine) {
                let mut changes = changes.clone();
                changes.retain(|name, _| !voice.overrides.contains_key(name));
                if changes.is_empty() {
                    continue;
                }
                // Some voices were sent already but are still to start.
                let has_started = self.started.contains(id);
                let time = if has_started { NOW } else { voice.start };
                self.live.set_at(time, *id, &changes);
            }
        }
    }

    /// Prepares each track's last voice for the pattern that starts at `time`.
    /// The voice rings on until the next hit on its track, as it does within a
    /// pattern, or is cut off if no such hit will come.
    fn leave_tracks(
        &mut self,
        last: &mut Vec<Option<i32>>,
        next: &Pattern,
        preview: Preview,
        time: u64,
    ) {
        let played: HashSet<_> = next.events.iter().map(|event| event.track).collect();
        for (track, voice) in last.iter_mut().enumerate() {
            if !played.contains(&track)
                && let Some(voice) = voice.take()
                // In stereo, voices always ring on, up to their limit.
                && preview == Preview::Digitakt
                && self.voices.contains_key(&voice)
            {
                self.cut(time, voice);
            }
        }
        last.resize(next.structure.tracks.len(), None);
    }

    /// Plays the sounds once, or now and again after each update.
    fn play_sounds(
        &mut self,
        mut sounds: Vec<NamedSound>,
        mut is_batch: bool,
        is_once: bool,
    ) -> Result<(), Halt> {
        let mut time = after(now(), LOOKAHEAD);
        loop {
            match self.play_once(&sounds, is_batch, time) {
                Ok(()) if is_once => return Ok(()),
                Ok(()) | Err(Halt::Updated) => {}
                Err(halt) => return Err(halt),
            }
            let update = loop {
                if let Some(update) = self.update.take() {
                    break update;
                }
                self.listen(after(now(), LOOKAHEAD), None)?;
            };
            let Program::Sounds(new, new_is_batch) = update.version.program else {
                continue;
            };
            let has_engines = !update.changed_engines.is_empty();
            if has_engines {
                self.tell_reload(Change::Engine, update.changed_engines, None);
            }
            match difference(&sounds, &new) {
                Some(Difference::Params) => {
                    self.tell_reload(Change::Parameter, Vec::new(), None);
                }
                Some(Difference::Structure) => {
                    self.tell_reload(Change::Structural, Vec::new(), None);
                }
                None if has_engines => {}
                None => self.tell_reload(Change::None, Vec::new(), None),
            }
            (sounds, is_batch) = (new, new_is_batch);
            time = after(now(), LOOKAHEAD);
            self.release_all(time);
        }
    }

    /// Plays each sound once, one at a time, from `time` on. An update ends it
    /// early.
    fn play_once(
        &mut self,
        sounds: &[NamedSound],
        is_batch: bool,
        mut time: u64,
    ) -> Result<(), Halt> {
        if let Some(meter) = self.meter.filter(|_| is_batch) {
            meter.clear();
        }
        for NamedSound { name, sound } in sounds {
            let seed = sound.synth_seed();
            let voice = loop {
                let voice = Voice {
                    engine: sound.engine.clone(),
                    start: time,
                    track: 0,
                    overrides: Arc::default(),
                };
                if let Some(voice) = self.start(voice, &sound.params, seed, sound.duration) {
                    break voice;
                }
                // scsynth is being started again.
                self.listen_or_update(after(now(), LOOKAHEAD), None)?;
                time = after(now(), LOOKAHEAD);
            };
            self.audition = (!is_batch).then(|| (voice, name.clone()));
            let number = self.announce(time);
            self.listen_or_update(time, None)?;
            self.begin(number, Line::Sound(check::inspect_sound(name, sound)));

            let limit = if is_batch {
                BATCH_LIMIT
            } else {
                seconds(sound.duration.unwrap_or(0.0) + CAP_SECONDS)
            };
            // Early enough to start the next one in time.
            self.listen_or_update(after(time, limit - LOOKAHEAD), Some(voice))?;
            time = if self.voices.contains_key(&voice) {
                let limit = after(time, limit);
                self.cut(limit, voice);
                if !is_batch {
                    self.warn(Diagnostic::warning(format!(
                        "{name} was stopped {CAP_SECONDS} seconds after its {}; end the voice \
                         with doneAction: 2 in the engine",
                        if sound.duration.is_some() {
                            "release"
                        } else {
                            "start"
                        }
                    )));
                }
                limit
            } else {
                after(now(), LOOKAHEAD)
            };
        }
        // The last one may just have been cut off.
        while !self.voices.is_empty() && !between(now(), after(time, LOOKAHEAD)).is_zero() {
            let voice = self.voices.keys().next().copied();
            self.listen_or_update(after(time, LOOKAHEAD), voice)?;
        }
        self.listen_or_update(after(now(), TAIL), None)?;
        if let Some(meter) = self.meter {
            meter.hold(now());
        }
        Ok(())
    }

    /// Tells `scsynth` when the next bar or sound starts.
    fn announce(&mut self, time: u64) -> Announced {
        self.clipping.sent += 1;
        self.live.mark_at(time, self.clipping.sent);
        Announced(self.clipping.sent)
    }

    /// Prints the bars that have started by `now`.
    fn begin_bars(&mut self, upcoming: &mut Upcoming, now: u64) {
        while let Some((_, number, line)) =
            upcoming.pop_front_if(|(at, ..)| between(now, *at).is_zero())
        {
            self.begin(number, line);
        }
    }

    /// Prints a bar or sound that was announced, as it starts.
    fn begin(&mut self, Announced(number): Announced, line: Line) {
        self.tell(line);
        self.clipping.printed = number;
        if let Some(clip) = self.clipping.held.take() {
            self.tell(clip);
        }
    }

    /// Starts a voice. `None` while `scsynth` is being restarted.
    fn start(
        &mut self,
        voice: Voice,
        params: &Params,
        seed: u32,
        duration: Option<f64>,
    ) -> Option<i32> {
        let time = voice.start;
        let id = self.live.play_at(time, &voice.engine, params, seed)?;
        self.voices.insert(id, voice);
        if let Some(duration) = duration {
            self.releases.push((after(time, seconds(duration)), id));
        }
        Some(id)
    }

    /// Cuts off the voices that sounded for too long by OSC time `ahead`.
    fn enforce_limits(&mut self, ahead: u64) {
        let is_due = |(time, ..): &mut (u64, i32, bool)| between(ahead, *time).is_zero();
        let due: Vec<_> = self.limits.extract_if(.., is_due).collect();
        for (time, voice, released) in due {
            if !self.started.contains(&voice) {
                // There was no room for it, which is not up to its engine.
                self.voices.remove(&voice);
                continue;
            }
            let Some(engine) = self.voices.get(&voice).map(|v| v.engine.clone()) else {
                continue;
            };
            self.cut(time, voice);
            if self.warned.insert(engine.clone()) {
                let file = format!("{}/{engine}.scd", engines::DIRECTORY);
                let (since, fix) = if released {
                    ("release", "")
                } else {
                    ("start", ", or set a duration")
                };
                let message = format!(
                    "the engine {engine:?} still sounds {CAP_SECONDS} seconds after its {since}, \
                     so its voices are cut off then; end them with doneAction: 2 in the \
                     engine{fix}"
                );
                self.warn(Diagnostic::warning(message).in_file(file));
            }
        }
    }

    /// Ends a voice at `time`, whether its engine wants to or not.
    fn cut(&mut self, time: u64, voice: i32) {
        // A release that comes first still counts.
        self.releases
            .retain(|(release, id)| *id != voice || !between(*release, time).is_zero());
        self.live.cut_at(time, voice);
    }

    /// Like [`Player::listen`], but an update is a reason to halt.
    fn listen_or_update(&mut self, until: u64, voice: Option<i32>) -> Result<(), Halt> {
        self.listen(until, voice)?;
        if self.update.is_some() {
            return Err(Halt::Updated);
        }
        Ok(())
    }

    /// Handles what happens until `until`, until `voice` has ended, or until
    /// there is an update or a request to pause or resume.
    fn listen(&mut self, until: u64, voice: Option<i32>) -> Result<(), Halt> {
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Err(Halt::Interrupted);
            }
            let ahead = after(now(), self.lookahead);
            let live = &self.live;
            self.releases.retain(|(time, voice)| {
                let is_due = between(ahead, *time).is_zero();
                if is_due {
                    live.release_at(*time, *voice);
                }
                !is_due
            });
            self.enforce_limits(ahead);
            self.take_opened(Duration::ZERO);
            if self.update.is_none() {
                self.update = self.updates.try_recv().ok();
            }
            if self.update.is_some()
                || voice.is_some_and(|voice| !self.voices.contains_key(&voice))
                || self.timeline.is_pause_wanted() != self.is_pause_wanted
            {
                return Ok(());
            }
            let releases = self.releases.iter().map(|(time, _)| *time);
            let limits = self.limits.iter().map(|(time, ..)| *time);
            let due = releases.chain(limits).map(|time| between(ahead, time));
            let wait = between(now(), until);
            if wait.is_zero() {
                return Ok(());
            }
            // Past that, only the caller knows whether it is too late.
            self.timeline.vouch(now());
            let wait = due.fold(wait.min(TICK), Duration::min);
            match self.events.recv_timeout(wait) {
                Ok(event) => self.hear(event)?,
                Err(RecvTimeoutError::Timeout) => {}
                // It only ends by itself after an error, which `hear` returned.
                Err(RecvTimeoutError::Disconnected) => return Err(Halt::Interrupted),
            }
        }
    }

    fn hear(&mut self, event: Event) -> Result<(), Halt> {
        match event {
            Event::Levels(levels) => {
                if let Some(meter) = self.meter {
                    meter.add(levels.rms, now());
                }
            }
            Event::Loudest(loudest) => self.watch(loudest),
            Event::Started(voice) => {
                self.started.insert(voice);
                // It comes in order with the levels. By the clock, the start would
                // be off by how far `scsynth` works ahead.
                if let Some(meter) = self.meter
                    && let Some((_, name)) = self.audition.take_if(|(id, _)| *id == voice)
                {
                    meter.trace(&name, now());
                }
            }
            Event::Ended(voice) => {
                self.voices.remove(&voice);
                self.started.remove(&voice);
                self.releases.retain(|(_, id)| *id != voice);
                self.limits.retain(|(_, id, _)| *id != voice);
            }
            Event::Overdue(voice) => {
                if let Some(Voice { engine, .. }) = self.voices.get(&voice)
                    && self.warned.insert(engine.clone())
                {
                    let file = format!("{}/{engine}.scd", engines::DIRECTORY);
                    let message = format!(
                        "the engine {engine:?} does not end when its gate goes to 0, so its \
                         voices are cut off with a click; fade out in 5 ms with \
                         EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2)"
                    );
                    self.warn(Diagnostic::warning(message).in_file(file));
                }
            }
            Event::Problem(problem) => {
                self.warn(Diagnostic::warning(format!("scsynth reported: {problem}")));
            }
            Event::Crashed(reason) => {
                self.voices.clear();
                self.started.clear();
                self.releases.clear();
                self.limits.clear();
                self.warn(Diagnostic::warning(format!(
                    "{reason}; starting it again, without sound until then"
                )));
            }
            Event::Recovered => self.warn(Diagnostic::warning("scsynth runs again")),
            Event::Failed(error) => return Err(Halt::Failed(error)),
        }
        Ok(())
    }

    /// Reports clipping.
    fn watch(&mut self, Loudest { peak, mark }: Loudest) {
        let clipping = &mut self.clipping;
        if peak <= CEILING || clipping.clipped >= mark {
            return;
        }
        clipping.clipped = mark;
        let over_db = decibels(f64::from(peak / CEILING));
        let clip = Line::Clip { over_db };
        if mark > clipping.printed {
            clipping.held = Some(clip);
        } else {
            self.tell(clip);
        }
    }

    fn open_midi(&self, port: &Port) -> Opening {
        let lines = self.lines.clone();
        Output::open(port, self.midi_offset_ms, move |problem| {
            let _ = lines.send(Line::Warning(Diagnostic::warning(problem)));
        })
    }

    /// Takes over the MIDI port if it is open by then, or says why it is not.
    fn take_opened(&mut self, patience: Duration) {
        let Some(result) = self.opening.as_mut().and_then(|o| o.wait(patience)) else {
            return;
        };
        self.opening = None;
        match result {
            Ok(midi) => self.midi = Some(midi),
            // The next save tries again.
            Err(error) => self.warn(Diagnostic::warning(error.message)),
        }
    }

    /// Stops the sound, `scsynth` and the MIDI device, and reports if that went
    /// wrong.
    fn finish(mut self) {
        // First, as `scsynth` can take a while. The sound ends now too. This also
        // replaces a stop or start that is still to come.
        if let Some(midi) = &mut self.midi {
            midi.stop(now());
        }
        drop(self.live);
        for event in self.events {
            if let Event::Problem(problem) = event {
                let _ = self.lines.send(Line::Warning(Diagnostic::warning(problem)));
            }
        }
    }

    fn tell(&self, line: Line) {
        // Nobody has to listen.
        let _ = self.lines.send(line);
    }

    fn tell_reload(&self, change: Change, engines: Vec<String>, pattern: Option<InspectedPattern>) {
        self.tell(Line::Reload(Reload {
            change,
            engines,
            pattern,
        }));
    }

    fn warn(&self, warning: Diagnostic) {
        self.tell(Line::Warning(warning));
    }
}

fn seconds(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds.clamp(0.0, MAX_SECONDS))
}

/// How the sounds of a batch differ from what they were.
fn difference(old: &[NamedSound], new: &[NamedSound]) -> Option<Difference> {
    if !old.iter().map(|s| &s.name).eq(new.iter().map(|s| &s.name)) {
        return Some(Difference::Structure);
    }
    let pairs = old.iter().zip(new);
    let differences = pairs.filter_map(|(old, new)| old.sound.difference(&new.sound));
    // Anything but parameters counts more.
    differences.max_by_key(|difference| *difference == Difference::Structure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pattern::{Instrument, Midi, Track};

    const START: u64 = 1000 << 32;

    /// A pattern without any hits that has a clock.
    fn course(bpm: f64, swing: f64) -> Course {
        let track = Track {
            instrument: Instrument::Midi(Midi {
                channel: 1,
                note: 60,
            }),
            steps: vec![None],
            ties: Vec::new(),
            named_pitches: vec![false],
            origin: None,
        };
        let structure = Structure {
            bpm,
            bars: 3,
            swing,
            seed: 0,
            tracks: vec![track],
        };
        Course::new(Pattern::new(structure), START)
    }

    /// The step is the first one after now, whatever the tempo and swing, and
    /// also on bar and cycle lines and after a long time.
    #[test]
    fn the_first_free_step_is_the_next_one() {
        for (bpm, swing) in [(120.0, 50.0), (126.0, 54.0), (1000.0, 80.0), (1.0, 66.0)] {
            let course = course(bpm, swing);
            for step in (0..100).chain(1_000_000..1_000_100) {
                let time = course.time_of(step);
                let moment = Duration::from_micros(10);
                assert_eq!(course.next_free(time), step + 1, "{bpm} {swing}");
                assert_eq!(course.next_free(after(time, moment)), step + 1);
                assert_eq!(course.next_free(earlier(time, moment)), step);
            }
        }
    }

    #[test]
    fn a_step_that_was_sent_is_not_free() {
        let mut course = course(120.0, 60.0);
        course.free = 7;
        assert_eq!(course.next_free(earlier(START, LOOKAHEAD)), 7);
        assert_eq!(course.next_free(course.time_of(3)), 7);
        assert_eq!(course.next_free(course.time_of(9)), 10);
    }

    /// A pause takes a step together with its bar line and clock pulse, and the
    /// pulses before it are not left out.
    #[test]
    fn what_belongs_to_a_step_is_not_before_it() {
        for (bpm, swing) in [(487.3, 50.0), (126.0, 54.0), (1000.0, 80.0), (263.7, 62.0)] {
            let mut course = course(bpm, swing);
            let structure = &course.pattern.structure;
            for step in 0..2000_u64 {
                // What is sent before the step.
                let end = structure.time_of(step);
                let (bar, pulse) = loop {
                    let (time, item) = course.position.next(&course.pattern);
                    if time > end - SAME_TIME {
                        break (course.position.bar, course.position.pulse);
                    }
                    match item {
                        Item::Line => course.position.bar += 1,
                        Item::Pulse => course.position.pulse += 1,
                        _ => unreachable!(),
                    }
                };
                assert_eq!(bar, step.div_ceil(16), "{bpm}, step {step}");
                let late = if step % 2 == 1 {
                    (swing - 50.0) / 50.0
                } else {
                    0.0
                };
                let pulses = (step as f64 + late) * 6.0;
                assert_eq!(pulse, (pulses - 1e-3).ceil() as u64, "{bpm}, step {step}");
            }
        }
    }

    #[test]
    fn a_step_knows_its_bar() {
        let course = course(120.0, 60.0);
        for (step, cycle, bar, within) in
            [(0, 1, 1, 0), (47, 1, 3, 15), (48, 2, 1, 0), (85, 2, 3, 5)]
        {
            let (found, step_in_bar) = course.bar_of(step);
            assert_eq!((found.cycle, found.bar, step_in_bar), (cycle, bar, within));
            let error = between(found.time_of(within), course.time_of(step))
                + between(course.time_of(step), found.time_of(within));
            assert!(error < Duration::from_micros(1), "{error:?}");
        }
    }
}
