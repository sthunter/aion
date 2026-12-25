//! What `aion play` does: loop a pattern, or play sounds one after another, in
//! a live `scsynth`.
//!
//! Every voice is sent a little ahead of time with the exact time to start at,
//! so how promptly this program runs does not matter to the beat. All times
//! come from the start of the pattern, never from the previous hit, so nothing
//! adds up over time.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use serde::Serialize;

use crate::check::{self, InspectedPattern, InspectedSound};
use crate::config::Config;
use crate::diagnostic::Diagnostic;
use crate::engines::{self, Compiler};
use crate::export::{self, CAP_SECONDS};
use crate::js::{self, NamedSound};
use crate::live::bus::CEILING;
use crate::live::{Event, Live, Loudest, Preview};
use crate::master::decibels;
use crate::osc::{after, between, now};
use crate::pattern::{Params, Pattern};
use crate::report::Error;
use crate::sclang::Limits;
use crate::supercollider::{self, Installation, SearchEnv};

/// How long before its time each voice is sent.
pub const LOOKAHEAD: Duration = Duration::from_millis(100);

/// When a sound of a batch makes way for the next one, if it has not ended.
pub const BATCH_LIMIT: Duration = Duration::from_secs(3);

/// How long the last sound takes from the voice to the speakers: the delay of
/// the safety bus and the buffers of the audio device.
const TAIL: Duration = Duration::from_millis(100);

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
    Warning(Diagnostic),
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
    /// Whether the output is muted, see [`crate::live::SILENT_VAR`].
    pub silent: bool,
    /// What loops, unless sounds are played.
    pub pattern: Option<InspectedPattern>,
    /// The names of the sounds to play once.
    pub sounds: Option<Vec<String>>,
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
    /// A sound or batch to play once, instead of the pattern.
    pub sound: Option<&'a str>,
    pub preview: Preview,
    /// Overrides `audio_device`.
    pub device: Option<&'a str>,
}

/// Everything that is needed to play, checked and compiled.
#[derive(Debug)]
pub struct Playback {
    file: String,
    config: Config,
    installation: Installation,
    preview: Preview,
    /// The compiled engines, by name.
    synthdefs: BTreeMap<String, Vec<u8>>,
    program: Program,
}

#[derive(Debug)]
enum Program {
    Loop(Pattern),
    /// The sounds, and whether they are a batch.
    Once(Vec<NamedSound>, bool),
}

/// Gets ready to play without opening the audio device. The diagnostics are
/// warnings.
pub fn prepare(
    root: &Path,
    env: &SearchEnv,
    request: &Request,
) -> Result<(Playback, Vec<Diagnostic>), Error> {
    let mut config = Config::load(root)?;
    if let Some(device) = request.device {
        config.audio_device = Some(device.to_owned());
    }
    let evaluation = js::evaluate(root, request.file)?;
    let file = request.file.display().to_string();
    let program = match (request.sound, &evaluation.pattern) {
        (Some(name), _) => {
            let sounds = export::select(&evaluation, request.file, Some(name))?;
            let is_batch = evaluation.batches.iter().any(|batch| batch.name == name);
            Program::Once(sounds.into_iter().cloned().collect(), is_batch)
        }
        (None, Some(pattern)) => Program::Loop(pattern.clone()),
        (None, None) => {
            let message = format!(
                "{file} has no pattern; add one with export default pattern(...), or name one of \
                 its sounds with --sound"
            );
            return Err(Error::new("no_pattern", message));
        }
    };

    let (installation, warnings) = supercollider::locate(&config, env)?;
    // Problems in engines matter only if something here uses them.
    let build = Compiler::new(root, &installation, Limits::default()).build()?;
    let (problems, engines) = match &program {
        Program::Loop(pattern) => {
            let tracks = &pattern.structure.tracks;
            let engines: Vec<_> = tracks.iter().map(|t| t.sound.engine.clone()).collect();
            (check::check_pattern(&file, &evaluation, &build), engines)
        }
        Program::Once(sounds, _) => {
            let engines: Vec<_> = sounds.iter().map(|s| s.sound.engine.clone()).collect();
            let check = |named| check::check_sound(&file, &evaluation, &build, named);
            (sounds.iter().flat_map(check).collect(), engines)
        }
    };
    let causes = check::broken_engines(&build, &engines);
    let problems: Vec<_> = problems.into_iter().chain(causes).collect();
    if !problems.is_empty() {
        let plural = if problems.len() == 1 { "" } else { "s" };
        let message = format!("could not play {file}: {} problem{plural}", problems.len());
        let mut error = Error::new("play_failed", message);
        error.diagnostics = problems;
        return Err(error);
    }

    let mut synthdefs = BTreeMap::new();
    for engine in engines {
        if !synthdefs.contains_key(&*engine) {
            let path = engines::synthdef_path(root, &engine);
            let synthdef = std::fs::read(&path).map_err(|e| {
                let message = format!("could not read {}: {e}", path.display());
                Error::new("play_failed", message)
            })?;
            synthdefs.insert(engine.to_string(), synthdef);
        }
    }
    let playback = Playback {
        file,
        config,
        installation,
        preview: request.preview,
        synthdefs,
        program,
    };
    Ok((playback, warnings))
}

impl Playback {
    /// Plays until the sounds are over, or until something sets `stop`. When
    /// this returns, `scsynth` is gone and `stop` is set.
    ///
    /// `lines` receives what happens as it happens. Whoever prints it should do
    /// so on another thread, as a slow reader would hold up the beat here.
    pub fn run(self, stop: Arc<AtomicBool>, lines: &Sender<Line>) -> Reason {
        let reason = match self.play(&stop, lines) {
            Ok(()) => Reason::Finished,
            Err(Halt::Interrupted) => Reason::Interrupted,
            Err(Halt::Failed(error)) => {
                let _ = lines.send(error.into());
                Reason::Failed
            }
        };
        stop.store(true, Ordering::Relaxed);
        let _ = lines.send(Line::Stop { reason });
        reason
    }

    fn play(&self, stop: &Arc<AtomicBool>, lines: &Sender<Line>) -> Result<(), Halt> {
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
        for (engine, synthdef) in &self.synthdefs {
            live.load(engine, synthdef).map_err(halt)?;
        }
        let (pattern, sounds) = match &self.program {
            Program::Loop(pattern) => (Some(check::inspect_pattern(&pattern.structure)), None),
            Program::Once(sounds, _) => {
                let names = sounds.iter().map(|sound| sound.name.clone());
                (None, Some(names.collect()))
            }
        };
        let mut player = Player {
            live,
            events,
            stop,
            lines,
            voices: HashMap::new(),
            started: HashSet::new(),
            releases: Vec::new(),
            limits: Vec::new(),
            warned: HashSet::new(),
            clipping: Clipping::default(),
        };
        player.tell(Line::Start(Start {
            file: self.file.clone(),
            preview: self.preview,
            device: self.config.audio_device.clone(),
            silent: player.live.is_silent(),
            pattern,
            sounds,
        }));
        let result = match &self.program {
            Program::Loop(pattern) => player.play_pattern(pattern, self.preview),
            Program::Once(sounds, is_batch) => player.play_sounds(sounds, *is_batch),
        };
        player.finish();
        result
    }
}

/// Why playing ended early.
enum Halt {
    Interrupted,
    Failed(Error),
}

struct Player<'a> {
    live: Live,
    events: Receiver<Event>,
    stop: &'a AtomicBool,
    lines: &'a Sender<Line>,
    /// The engines of the voices that have not ended.
    voices: HashMap<i32, Arc<str>>,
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
}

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
    fn play_pattern(&mut self, pattern: &Pattern, preview: Preview) -> Result<(), Halt> {
        let Pattern { structure, events } = pattern;
        let cycle_seconds = structure.cycle_seconds();
        let bar_seconds = cycle_seconds / f64::from(structure.bars);
        // Each track's last voice.
        let mut last = vec![None; structure.tracks.len()];
        let mut start = after(now(), LOOKAHEAD);
        // What comes next: a hit, counted over all cycles, and a bar.
        let mut hit = 0u64;
        let mut bar = 0u64;
        // The next bar to tell scsynth about.
        let mut announced = 0u64;
        let count = events.len() as u64;
        loop {
            let hit_seconds = (count > 0).then(|| {
                let event = &events[(hit % count) as usize];
                (hit / count) as f64 * cycle_seconds + event.time
            });
            let bar_seconds = bar as f64 * bar_seconds;
            let next = hit_seconds.map_or(bar_seconds, |seconds| seconds.min(bar_seconds));

            // Being a little late is made up for. But after the computer slept
            // or this process was suspended, it would play all that was missed
            // at once.
            let late = between(after(start, seconds(next)), now());
            if late > LOOKAHEAD {
                start = after(start, late + LOOKAHEAD);
                self.warn(Diagnostic::warning(format!(
                    "playback was held up for {:.1} seconds; it goes on from where it was",
                    late.as_secs_f64()
                )));
            }

            let bar_time = after(start, seconds(bar_seconds));
            let bar_ahead = between(after(now(), LOOKAHEAD), bar_time);
            if announced == bar && bar_ahead.is_zero() {
                self.announce(bar_time);
                announced += 1;
            }
            if between(now(), bar_time).is_zero() {
                let bars = u64::from(structure.bars);
                self.begin(Line::Bar {
                    cycle: bar / bars + 1,
                    bar: (bar % bars) as u32 + 1,
                });
                bar += 1;
                continue;
            }
            let bar_wait = if announced == bar {
                bar_ahead
            } else {
                between(now(), bar_time)
            };
            let Some(hit_seconds) = hit_seconds else {
                self.listen(after(now(), bar_wait), None)?;
                continue;
            };
            let time = after(start, seconds(hit_seconds));
            let wait = between(after(now(), LOOKAHEAD), time);
            if !wait.is_zero() {
                self.listen(after(now(), wait.min(bar_wait)), None)?;
                continue;
            }

            let event = &events[(hit % count) as usize];
            let last = &mut last[event.track];
            if let Some(voice) = last.take()
                && preview == Preview::Digitakt
                && self.voices.contains_key(&voice)
            {
                self.cut(time, voice);
            }
            let seed = event.synth_seed(hit / count + 1);
            // `None` leaves the hit out while scsynth restarts.
            *last = self.start(time, &event.engine, &event.params(), seed, event.duration);
            if let Some(voice) = *last
                && preview == Preview::Stereo
            {
                // No later hit ends it, so it could stay until scsynth is full.
                let limit = seconds(event.duration.unwrap_or(0.0) + CAP_SECONDS);
                self.limits
                    .push((after(time, limit), voice, event.duration.is_some()));
            }
            hit += 1;
            // Notices a request to stop even if there is always a hit to send.
            self.listen(now(), None)?;
        }
    }

    /// Plays each sound once, one at a time.
    fn play_sounds(&mut self, sounds: &[NamedSound], is_batch: bool) -> Result<(), Halt> {
        let mut time = after(now(), LOOKAHEAD);
        for NamedSound { name, sound } in sounds {
            let seed = sound.synth_seed();
            let voice = loop {
                let voice = self.start(time, &sound.engine, &sound.params, seed, sound.duration);
                if let Some(voice) = voice {
                    break voice;
                }
                // scsynth is being started again.
                self.listen(after(now(), LOOKAHEAD), None)?;
                time = after(now(), LOOKAHEAD);
            };
            self.announce(time);
            self.listen(time, None)?;
            self.begin(Line::Sound(check::inspect_sound(name, sound)));

            let limit = if is_batch {
                BATCH_LIMIT
            } else {
                seconds(sound.duration.unwrap_or(0.0) + CAP_SECONDS)
            };
            // Early enough to start the next one in time.
            self.listen(after(time, limit - LOOKAHEAD), Some(voice))?;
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
            self.listen(after(time, LOOKAHEAD), voice)?;
        }
        self.listen(after(now(), TAIL), None)
    }

    /// Tells `scsynth` when the next bar or sound starts.
    fn announce(&mut self, time: u64) {
        self.clipping.sent += 1;
        self.live.mark_at(time, self.clipping.sent);
    }

    /// Prints the bar or sound that was announced last, as it starts.
    fn begin(&mut self, line: Line) {
        self.tell(line);
        self.clipping.printed = self.clipping.sent;
        if let Some(clip) = self.clipping.held.take() {
            self.tell(clip);
        }
    }

    /// Starts a voice at `time`. `None` while `scsynth` is being restarted.
    fn start(
        &mut self,
        time: u64,
        engine: &Arc<str>,
        params: &Params,
        seed: u32,
        duration: Option<f64>,
    ) -> Option<i32> {
        let voice = self.live.play_at(time, engine, params, seed)?;
        self.voices.insert(voice, engine.clone());
        if let Some(duration) = duration {
            self.releases.push((after(time, seconds(duration)), voice));
        }
        Some(voice)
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
            let Some(engine) = self.voices.get(&voice).cloned() else {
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

    /// Handles what happens until `until`, or until `voice` has ended.
    fn listen(&mut self, until: u64, voice: Option<i32>) -> Result<(), Halt> {
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Err(Halt::Interrupted);
            }
            let ahead = after(now(), LOOKAHEAD);
            let live = &self.live;
            self.releases.retain(|(time, voice)| {
                let is_due = between(ahead, *time).is_zero();
                if is_due {
                    live.release_at(*time, *voice);
                }
                !is_due
            });
            self.enforce_limits(ahead);
            if voice.is_some_and(|voice| !self.voices.contains_key(&voice)) {
                return Ok(());
            }
            let releases = self.releases.iter().map(|(time, _)| *time);
            let limits = self.limits.iter().map(|(time, ..)| *time);
            let due = releases.chain(limits).map(|time| between(ahead, time));
            let wait = between(now(), until);
            if wait.is_zero() {
                return Ok(());
            }
            let wait = due.fold(wait, Duration::min);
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
            Event::Levels(_) => {}
            Event::Loudest(loudest) => self.watch(loudest),
            Event::Started(voice) => {
                self.started.insert(voice);
            }
            Event::Ended(voice) => {
                self.voices.remove(&voice);
                self.started.remove(&voice);
                self.releases.retain(|(_, id)| *id != voice);
                self.limits.retain(|(_, id, _)| *id != voice);
            }
            Event::Overdue(voice) => {
                if let Some(engine) = self.voices.get(&voice)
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

    /// Stops the sound and `scsynth`, and reports if that went wrong.
    fn finish(self) {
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

    fn warn(&self, warning: Diagnostic) {
        self.tell(Line::Warning(warning));
    }
}

fn seconds(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds.clamp(0.0, MAX_SECONDS))
}
