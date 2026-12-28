//! Watching the files that something plays from, and loading what they say
//! now.
//!
//! Files are watched by looking at them often. That needs no other library,
//! notices files that are replaced as well as those that are written to, and is
//! quicker than the 200 ms in which a change should be heard.
//!
//! Engines take long to compile, up to 10 seconds if one hangs. That happens on
//! a thread of its own, so that it holds up nothing else.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::check;
use crate::config::{self, Config};
use crate::diagnostic::{Diagnostic, Severity};
use crate::engines::{self, Build, Compiler, Engine};
use crate::export;
use crate::js::{self, Evaluation, NamedSound};
use crate::live::Loader;
use crate::midi::{self, Port};
use crate::pattern::Pattern;
use crate::play::Line;
use crate::report::Error;
use crate::timeline::Timeline;

/// How often to look at the files.
const POLL: Duration = Duration::from_millis(10);

/// How long the files have to stay as they are before they are read. Some
/// editors write a file in several steps, or save several files.
const SETTLE: Duration = Duration::from_millis(30);

/// When to read them in any case, counted from the first change. Until then, a
/// file that is missing or empty is taken for one that is being saved.
const PATIENCE: Duration = Duration::from_millis(500);

/// Something to play.
#[derive(Debug, Clone)]
pub(crate) enum Program {
    Loop(Pattern),
    /// The sounds, and whether they are a batch.
    Sounds(Vec<NamedSound>, bool),
}

impl Program {
    fn engines(&self) -> Vec<Arc<str>> {
        match self {
            Program::Loop(pattern) => {
                let tracks = pattern.structure.tracks.iter();
                tracks
                    .filter_map(|track| Some(track.sound()?.engine.clone()))
                    .collect()
            }
            Program::Sounds(sounds, _) => {
                let sounds = sounds.iter();
                sounds.map(|named| named.sound.engine.clone()).collect()
            }
        }
    }
}

/// Something to play that was checked.
#[derive(Debug, Clone)]
pub(crate) struct Version {
    pub program: Program,
    /// What it uses, by name. Each has its specs and SynthDef.
    pub engines: BTreeMap<String, Engine>,
    /// Where its MIDI tracks go. `None` if it has none.
    pub midi: Option<Port>,
}

/// A version that was loaded after a save. It can be the same as the last one.
#[derive(Debug)]
pub(crate) struct Update {
    pub version: Version,
    /// The engines that `scsynth` had before and that sound different now.
    pub changed_engines: Vec<String>,
    /// Whether this ends a series of errors.
    pub recovered: bool,
}

/// The settings that were given on the command line, so that `aion.json` does
/// not matter to them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Given {
    pub audio_device: bool,
    pub midi_device: bool,
}

/// Which file to play, and what of it.
#[derive(Debug, Clone)]
pub(crate) struct Source {
    pub root: PathBuf,
    /// From the root.
    pub file: PathBuf,
    /// A sound or batch, instead of the pattern.
    pub sound: Option<String>,
    pub midi_device: Option<String>,
    /// That port, once something needed it. It is not looked for again, so that
    /// a device that is unplugged does not hold up saves.
    pub midi: OnceCell<Port>,
}

impl Source {
    pub fn label(&self) -> String {
        self.file.display().to_string()
    }

    /// Evaluates the file, and also returns the files that this depends on, as
    /// they were just before they were read.
    pub fn evaluate(&self, stop: &AtomicBool) -> (Result<(Evaluation, Program), Error>, Files) {
        let files = Arc::new(Mutex::new(Files::default()));
        let list = files.clone();
        let on_file = move |path: PathBuf| {
            let stamp = Stamp::of(&path);
            let mut files = list.lock().unwrap_or_else(PoisonError::into_inner);
            files.0.entry(path).or_insert(stamp);
        };
        let limits = js::Limits::default();
        let result = js::evaluate_watched(&self.root, &self.file, limits, Arc::new(on_file), stop);
        let result = result.and_then(|evaluation| {
            let program = self.choose(&evaluation)?;
            Ok((evaluation, program))
        });
        let files = files.lock().unwrap_or_else(PoisonError::into_inner);
        (result, files.clone())
    }

    fn choose(&self, evaluation: &Evaluation) -> Result<Program, Error> {
        if let Some(name) = &self.sound {
            let sounds = export::select(evaluation, &self.file, Some(name))?;
            let is_batch = evaluation.batches.iter().any(|batch| batch.name == *name);
            let sounds = sounds.into_iter().cloned().collect();
            return Ok(Program::Sounds(sounds, is_batch));
        }
        let pattern = evaluation.pattern.clone().ok_or_else(|| {
            let message = format!(
                "{} has no pattern; add one with export default pattern(...), or name one of its \
                 sounds with --sound",
                self.label()
            );
            Error::new("no_pattern", message)
        })?;
        Ok(Program::Loop(pattern))
    }

    /// Checks what was chosen against the engines. Problems in engines matter
    /// only if something in it uses them.
    pub fn check(
        &self,
        evaluation: &Evaluation,
        mut program: Program,
        build: &Build,
    ) -> Result<Version, Error> {
        let file = self.label();
        let mut problems = match &program {
            Program::Loop(_) => check::check_pattern(&file, evaluation, build),
            Program::Sounds(sounds, _) => {
                let check = |named| check::check_sound(&file, evaluation, build, named);
                sounds.iter().flat_map(check).collect()
            }
        };
        let used = program.engines();
        problems.extend(check::broken_engines(build, &used));
        if !problems.is_empty() {
            let count = count(problems.len());
            let mut error = Error::new("play_failed", format!("could not play {file}: {count}"));
            error.diagnostics = problems;
            return Err(error);
        }
        if let Program::Loop(pattern) = &mut program {
            check::resolve_durations(pattern, build);
        }
        let midi = match &program {
            Program::Loop(pattern) if pattern.structure.has_midi() => Some(self.port()?),
            _ => None,
        };
        let engines = build.engines.iter();
        let engines = engines.filter(|engine| used.iter().any(|name| **name == *engine.name));
        Ok(Version {
            engines: engines.map(|e| (e.name.clone(), e.clone())).collect(),
            program,
            midi,
        })
    }

    fn port(&self) -> Result<Port, Error> {
        if let Some(port) = self.midi.get() {
            return Ok(port.clone());
        }
        let port = midi::find(self.midi_device.as_deref())?;
        Ok(self.midi.get_or_init(|| port).clone())
    }
}

fn count(problems: usize) -> String {
    let plural = if problems == 1 { "" } else { "s" };
    format!("{problems} problem{plural}")
}

/// What tells two versions of a file apart without reading it. A file that is
/// replaced gets another inode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
}

impl Stamp {
    /// `None` if there is no such file.
    fn of(path: &Path) -> Option<Self> {
        let data = std::fs::metadata(path).ok()?;
        Some(Self {
            device: data.dev(),
            inode: data.ino(),
            size: data.size(),
            modified: (data.mtime(), data.mtime_nsec()),
        })
    }
}

/// The state of some files. The paths start at the library root or are
/// absolute.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Files(BTreeMap<PathBuf, Option<Stamp>>);

impl Files {
    fn look(root: &Path, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let paths = paths.into_iter();
        Self(
            paths
                .map(|path| {
                    let stamp = Stamp::of(&root.join(&path));
                    (path, stamp)
                })
                .collect(),
        )
    }

    fn stamp(&self, path: &Path) -> Option<Stamp> {
        self.0.get(path).copied().flatten()
    }

    /// The files that are not the same as in `now`.
    fn changed(&self, now: &Files) -> BTreeSet<PathBuf> {
        let paths = self.0.keys().chain(now.0.keys());
        paths
            .filter(|path| self.0.get(*path) != now.0.get(*path))
            .cloned()
            .collect()
    }

    /// Forgets how files differ from an earlier state, so that they count as
    /// changed. Keeps those that are not in it.
    fn go_back_to(&mut self, earlier: &Files) {
        for (path, stamp) in &mut self.0 {
            if let Some(earlier) = earlier.0.get(path) {
                *stamp = *earlier;
            }
        }
    }

    /// Whether one of the files that changed since `self` looks as if it was
    /// just being saved.
    fn is_halfway(&self, now: &Files) -> bool {
        let changed = self.changed(now);
        changed
            .iter()
            .any(|path| now.stamp(path).is_none_or(|stamp| stamp.size == 0))
    }
}

/// The state of all files that are watched.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Watched {
    config: Files,
    engines: Files,
    /// The file that plays, and all that it imports.
    scripts: Files,
}

impl Watched {
    /// Looks at the settings and engines. Call this before reading them, so
    /// that no change is missed.
    pub fn look(root: &Path) -> Self {
        let engines = engines::engine_files(root).unwrap_or_default();
        Self {
            config: Files::look(root, [PathBuf::from(config::FILE_NAME)]),
            engines: Files::look(root, engines),
            scripts: Files::default(),
        }
    }

    pub fn with_scripts(self, scripts: Files) -> Self {
        Self { scripts, ..self }
    }

    /// The same files now, and all engines that there are now.
    fn again(&self, root: &Path) -> Self {
        let scripts = self.scripts.0.keys().cloned();
        Self::look(root).with_scripts(Files::look(root, scripts))
    }

    fn is_halfway(&self, now: &Watched) -> bool {
        self.config.is_halfway(&now.config)
            || self.engines.is_halfway(&now.engines)
            || self.scripts.is_halfway(&now.scripts)
    }
}

/// What the file that plays says, and what was chosen from it.
type Script = Arc<(Evaluation, Program)>;

/// What a compile gives, see [`Compiler::build_file`].
type Compiled = Result<(Option<Engine>, Vec<Diagnostic>), Error>;

/// Loads a new version after each save.
pub(crate) struct Reloader {
    compiler: Compiler,
    watcher: Watcher,
}

/// What a [`Reloader`] needs from the player.
pub(crate) struct Player {
    pub loader: Loader,
    pub updates: Sender<Update>,
    pub lines: Sender<Line>,
    pub timeline: Timeline,
    pub stop: Arc<AtomicBool>,
}

impl Reloader {
    /// `seen` is the state of the files from just before they were read for the
    /// evaluation and the version made from it, whose engines are already in `scsynth`, or will be.
    pub fn new(
        source: Source,
        config: Config,
        given: Given,
        compiler: Compiler,
        build: Build,
        (evaluation, version): (Evaluation, &Version),
        seen: Watched,
    ) -> Self {
        let engines = version.engines.values();
        let loaded = engines.filter_map(|engine| {
            let synthdef = engine.synthdef.clone()?;
            Some((engine.name.clone(), synthdef))
        });
        let good = Arc::new((evaluation, version.program.clone()));
        let watcher = Watcher {
            source,
            config,
            given,
            settled: seen.scripts.clone(),
            seen,
            script: Ok(good.clone()),
            is_new: false,
            is_unread: false,
            awaits_ports: false,
            told: None,
            good,
            build,
            waiting: VecDeque::new(),
            compiling: None,
            skipped: BTreeSet::new(),
            retry: BTreeSet::new(),
            loaded: loaded.collect(),
            changed: BTreeSet::new(),
            failing: Failing::default(),
            stuck: None,
            is_troubled: false,
        };
        Self { compiler, watcher }
    }

    /// Watches the files until `player.stop` is set, which also ends a compile
    /// that is running.
    pub fn run(self, player: &Player) {
        let Self {
            mut compiler,
            mut watcher,
        } = self;
        compiler.stop_with(player.stop.clone());
        let (jobs, files) = channel::<PathBuf>();
        let (results, compiled) = channel();
        std::thread::scope(|scope| {
            let thread = std::thread::Builder::new().name("aion-compile".to_owned());
            let spawned = thread.spawn_scoped(scope, move || {
                for file in files {
                    if results.send(compiler.build_file(&file)).is_err() {
                        break;
                    }
                }
            });
            if let Err(e) = spawned {
                let message = format!("could not start a thread, so saves are ignored: {e}");
                let _ = player
                    .lines
                    .send(Line::Warning(Diagnostic::warning(message)));
                return;
            }
            // Takes `jobs` along, which ends the thread.
            watcher.run(player, jobs, &compiled);
        });
    }
}

/// What there is to tell the player.
#[derive(Default)]
struct News {
    errors: Vec<Error>,
    /// The engine file that was compiled as it is now.
    judged: Option<PathBuf>,
    /// What is wrong with it.
    problems: Vec<Diagnostic>,
}

/// Files with what is wrong with each, the latest last.
#[derive(Default)]
struct Failing(Vec<(String, Diagnostic)>);

impl Failing {
    fn insert(&mut self, file: String, problem: Diagnostic) {
        self.remove(&file);
        self.0.push((file, problem));
    }

    fn remove(&mut self, file: &str) {
        self.0.retain(|(name, _)| name != file);
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn latest(&self) -> Option<&Diagnostic> {
        self.0.last().map(|(_, problem)| problem)
    }
}

/// The problem that says most about an error.
fn headline(error: &Error) -> Diagnostic {
    let mut problems = error.diagnostics.iter();
    let first = problems.find(|problem| problem.severity == Severity::Error);
    first.map_or_else(|| Diagnostic::error(&error.message), Diagnostic::clone)
}

/// Knows what the files said last, and what of that plays.
struct Watcher {
    source: Source,
    /// What plays, and what of it was given on the command line.
    config: Config,
    given: Given,
    /// The files as they were when they were last read.
    seen: Watched,
    /// The scripts as they were when they had settled, before they were read.
    settled: Files,

    /// What the scripts say.
    script: Result<Script, Error>,
    /// Whether the player does not have `script` yet.
    is_new: bool,
    /// Whether the scripts were read too early, and have to be read again even
    /// if they do not change any more.
    is_unread: bool,
    /// Whether `script` cannot be judged before CoreMIDI has said which ports
    /// there are.
    awaits_ports: bool,
    /// The error in `script` that was reported.
    told: Option<Error>,
    /// The last script that was fine, which is what plays.
    good: Script,

    /// Each engine as it last compiled, and what is wrong with it now.
    build: Build,
    /// The engine files to compile, in this order.
    waiting: VecDeque<PathBuf>,
    /// The one that is being compiled, as it was before.
    compiling: Option<(PathBuf, Option<Stamp>)>,
    /// The engine files whose last result came too late, as they had changed
    /// again.
    skipped: BTreeSet<PathBuf>,
    /// The engine files that could not be compiled for another reason than
    /// what is in them. Any save is a reason to try again.
    retry: BTreeSet<PathBuf>,
    /// The SynthDefs that `scsynth` has.
    loaded: BTreeMap<String, Vec<u8>>,
    /// Those that it got in a new version, until the player knows.
    changed: BTreeSet<String>,

    /// The files with errors that were reported and are still there.
    failing: Failing,
    /// Why nothing could be compiled, while there is something in `retry`.
    stuck: Option<Diagnostic>,
    /// Whether there was an error since all was well.
    is_troubled: bool,
}

impl Watcher {
    /// Reads files that have changed once they are settled, and passes engines
    /// on to be compiled one at a time.
    fn run(&mut self, player: &Player, jobs: Sender<PathBuf>, compiled: &Receiver<Compiled>) {
        let mut last = self.seen.clone();
        let mut first_change = None;
        let mut last_change = Instant::now();
        while !player.stop.load(Ordering::Relaxed) {
            let now = self.seen.again(&self.source.root);
            if now == self.seen && !self.is_unread {
                first_change = None;
            } else {
                let since = *first_change.get_or_insert_with(Instant::now);
                if now != last {
                    last_change = Instant::now();
                }
                let is_settled = last_change.elapsed() >= SETTLE && !self.seen.is_halfway(&now);
                if is_settled || since.elapsed() >= PATIENCE {
                    self.read(now.clone(), player);
                    first_change = None;
                }
            }
            last = now;
            if self.awaits_ports && !midi::is_asking() {
                self.tell(News::default(), player);
            }

            if self.compiling.is_none()
                && let Some(file) = self.waiting.pop_front()
            {
                let stamp = self.seen.engines.stamp(&file);
                self.compiling = Some((file.clone(), stamp));
                let _ = jobs.send(file);
            }
            match compiled.recv_timeout(POLL) {
                Ok(result) => self.judge(result, player),
                Err(RecvTimeoutError::Timeout) => {}
                // It panicked, which the end of its scope passes on.
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Deals with files that have changed. Engines only get in line.
    fn read(&mut self, now: Watched, player: &Player) {
        let has_config = self.seen.config != now.config;
        let engines = self.seen.engines.changed(&now.engines);
        let has_scripts = self.is_unread || self.seen.scripts != now.scripts;
        self.seen = now;

        let mut news = News::default();
        let mut has_news = has_scripts;
        if has_config {
            let name = PathBuf::from(config::FILE_NAME);
            match self.read_config() {
                Ok(warning) => {
                    self.failing.remove(config::FILE_NAME);
                    if let Some(warning) = warning {
                        let _ = player.lines.send(Line::Warning(warning));
                    }
                    has_news = true;
                }
                // Another save was replacing it just now, so it is read again.
                Err(_) if Files::look(&self.source.root, [name]) != self.seen.config => {}
                Err(error) => {
                    let name = config::FILE_NAME.to_owned();
                    self.failing.insert(name, headline(&error));
                    news.errors.push(error);
                    has_news = true;
                }
            }
        }
        let compiling = self.compiling.as_ref().map(|(file, _)| file);
        let retry = self.retry.iter().filter(|file| Some(*file) != compiling);
        for file in retry.cloned().chain(engines).collect::<Vec<_>>() {
            if !self.seen.engines.0.contains_key(&file) {
                self.forget(&file);
                has_news = true;
            } else if !self.waiting.contains(&file) {
                self.waiting.push_back(file);
            }
        }
        if has_scripts {
            self.settled = self.seen.scripts.clone();
            let (result, scripts) = self.source.evaluate(&player.stop);
            self.seen.scripts = scripts;
            self.script = result.map(Arc::new);
            self.is_new = true;
            self.is_unread = false;
            self.told = None;
        }
        if has_news {
            self.tell(news, player);
        }
    }

    /// Reads the settings again. The warning says which of them cannot change
    /// while `scsynth` runs.
    fn read_config(&self) -> Result<Option<Diagnostic>, Error> {
        let new = Config::load(&self.source.root)?;
        let old = &self.config;
        let changed: Vec<_> = [
            ("sc_version", old.sc_version != new.sc_version),
            ("sc_path", old.sc_path != new.sc_path),
            (
                "audio_device",
                !self.given.audio_device && old.audio_device != new.audio_device,
            ),
            (
                "midi_device",
                !self.given.midi_device && old.midi_device != new.midi_device,
            ),
            ("midi_offset_ms", old.midi_offset_ms != new.midi_offset_ms),
        ]
        .into_iter()
        .filter_map(|(name, has_changed)| has_changed.then_some(name))
        .collect();
        Ok((!changed.is_empty()).then(|| {
            let message = format!(
                "the change of {} applies when you start aion play again",
                changed.join(" and ")
            );
            Diagnostic::warning(message).in_file(config::FILE_NAME)
        }))
    }

    /// Drops an engine whose file is gone.
    fn forget(&mut self, file: &Path) {
        self.waiting.retain(|waiting| waiting != file);
        self.skipped.remove(file);
        self.retry.remove(file);
        self.failing.remove(&file.to_string_lossy());
        self.build.engines.retain(|e| engine_file(&e.name) != file);
        self.build.diagnostics.retain(|d| !is_in(d, file));
    }

    /// Deals with the result of the compile that was running.
    fn judge(&mut self, result: Compiled, player: &Player) {
        let Some((file, stamp)) = self.compiling.take() else {
            return;
        };
        let mut news = News::default();
        match result {
            // It is the same for all others.
            Err(error) => {
                self.retry.insert(file);
                self.retry.extend(self.waiting.drain(..));
                self.stuck = Some(headline(&error));
                news.errors.push(error);
            }
            Ok((engine, problems)) => {
                let now = Stamp::of(&self.source.root.join(&file));
                if now.is_none() || !self.seen.engines.0.contains_key(&file) {
                    // It is gone, or will be back in a moment.
                    return;
                }
                // The next compile says more about a file that has changed
                // again. But one that never stops changing has to be judged too.
                let is_final = now == stamp || self.skipped.contains(&file);
                if is_final {
                    self.skipped.remove(&file);
                } else {
                    self.skipped.insert(file.clone());
                    if !problems.is_empty() {
                        return;
                    }
                }
                self.keep(&file, engine, &problems);
                news.problems = problems;
                news.judged = is_final.then_some(file);
            }
        }
        self.tell(news, player);
    }

    /// Takes over an engine that compiled. Of one that did not, keeps the last
    /// good version and the problems.
    fn keep(&mut self, file: &Path, engine: Option<Engine>, problems: &[Diagnostic]) {
        self.retry.remove(file);
        let name = file.to_string_lossy().into_owned();
        match problems.first() {
            None => self.failing.remove(&name),
            Some(problem) => self.failing.insert(name, problem.clone()),
        }
        let Build {
            engines,
            diagnostics,
        } = &mut self.build;
        diagnostics.retain(|d| !is_in(d, file));
        diagnostics.extend_from_slice(problems);
        let Some(engine) = engine else { return };
        match engines.iter_mut().find(|old| old.name == engine.name) {
            Some(good) if good.specs.is_some() && engine.specs.is_none() => {}
            Some(old) => *old = engine,
            None => {
                engines.push(engine);
                engines.sort_by(|a, b| a.name.cmp(&b.name));
            }
        }
    }

    /// Reports errors, and passes on what can play now. If the scripts are
    /// broken, that is what plays already, with the engines as they are now.
    fn tell(&mut self, news: News, player: &Player) {
        let News {
            mut errors,
            judged,
            mut problems,
        } = news;
        let label = self.source.label();
        let checked = self.script.clone().and_then(|script| {
            let version = self.check(&script)?;
            Ok((script, version))
        });
        self.awaits_ports = checked.as_ref().is_err_and(midi::is_not_ready);
        let mut version = None;
        match checked {
            Ok((script, checked)) => match self.load(&checked, player) {
                Ok(()) => {
                    self.good = script;
                    self.told = None;
                    self.failing.remove(&label);
                    let has_news = self.is_new || !self.changed.is_empty();
                    if has_news || (errors.is_empty() && problems.is_empty()) {
                        self.is_new = false;
                        version = Some(checked);
                    }
                }
                Err(error) => {
                    self.failing.insert(label, headline(&error));
                    errors.push(error);
                }
            },
            Err(mut error) => {
                let is_early = self.is_early(judged.as_deref()) || self.awaits_ports;
                let uses = |script: &Script| {
                    let mut files = script.1.engines().into_iter().map(|e| engine_file(&e));
                    judged.is_some() && files.any(|file| Some(file) == judged)
                };
                let is_known = self.told.as_ref() == Some(&error);
                if !is_early && (!is_known || self.script.as_ref().is_ok_and(uses)) {
                    self.told = Some(error.clone());
                    self.failing.insert(label.clone(), headline(&error));
                    for problem in problems.drain(..) {
                        if !error.diagnostics.contains(&problem) {
                            error.diagnostics.push(problem);
                        }
                    }
                    errors.push(error);
                }
                let good = self.good.clone();
                match self.check(&good) {
                    Ok(checked) => match self.load(&checked, player) {
                        Ok(()) if self.changed.is_empty() => {}
                        Ok(()) => version = Some(checked),
                        Err(error) => errors.push(error),
                    },
                    // Nothing else would say why the engine is not heard.
                    Err(_) if !is_early && errors.is_empty() && uses(&good) => {
                        let message = format!(
                            "the new engines do not fit what plays, so they wait until {label} is \
                             fixed"
                        );
                        errors.push(Error::new("play_failed", message));
                    }
                    Err(_) => {}
                }
            }
        }
        if !problems.is_empty() {
            let count = count(problems.len());
            let message = format!("could not compile {}/: {count}", engines::DIRECTORY);
            let mut error = Error::new("engine_failed", message);
            error.diagnostics = problems;
            errors.push(error);
        }
        if player.stop.load(Ordering::Relaxed) {
            // Stopping makes things fail that are fine.
            return;
        }

        if self.retry.is_empty() {
            self.stuck = None;
        }
        let failure = self.stuck.as_ref().or(self.failing.latest());
        player.timeline.fail(failure.cloned());
        self.is_troubled |= !errors.is_empty();
        for mut error in errors {
            error.message.push_str("; what played before goes on");
            let _ = player.lines.send(error.into());
        }
        if let Some(version) = version {
            let is_well = self.failing.is_empty() && self.retry.is_empty();
            let _ = player.updates.send(Update {
                version,
                changed_engines: std::mem::take(&mut self.changed).into_iter().collect(),
                recovered: is_well && std::mem::take(&mut self.is_troubled),
            });
        }
    }

    fn check(&self, script: &Script) -> Result<Version, Error> {
        let (evaluation, program) = &**script;
        self.source.check(evaluation, program.clone(), &self.build)
    }

    /// Whether it is too early to say that the scripts are broken, as they or
    /// the engines they use have changed again. `judged` counts as unchanged,
    /// so that this comes to an end.
    fn is_early(&mut self, judged: Option<&Path>) -> bool {
        // A file that another save was replacing just now can look broken.
        self.seen.scripts.go_back_to(&self.settled);
        let now = self.seen.again(&self.source.root);
        if now.scripts != self.seen.scripts {
            self.is_unread = true;
            return true;
        }
        let Ok(script) = &self.script else {
            return false;
        };
        let changed = self.seen.engines.changed(&now.engines);
        let compiling = self.compiling.as_ref().map(|(file, _)| file);
        script.1.engines().iter().any(|engine| {
            let file = engine_file(engine);
            let is_open =
                compiling == Some(&file) || self.waiting.contains(&file) || changed.contains(&file);
            is_open && judged != Some(&*file)
        })
    }

    /// Loads the engines that the version needs into `scsynth`.
    fn load(&mut self, version: &Version, player: &Player) -> Result<(), Error> {
        for (name, engine) in &version.engines {
            let Some(synthdef) = &engine.synthdef else {
                continue;
            };
            let before = self.loaded.get(name);
            if before == Some(synthdef) {
                continue;
            }
            let is_change = before.is_some();
            player.loader.load(name, synthdef)?;
            self.loaded.insert(name.clone(), synthdef.clone());
            if is_change {
                self.changed.insert(name.clone());
            }
        }
        Ok(())
    }
}

/// The file of an engine, from the library root.
fn engine_file(name: &str) -> PathBuf {
    Path::new(engines::DIRECTORY).join(format!("{name}.scd"))
}

fn is_in(problem: &Diagnostic, file: &Path) -> bool {
    let of = problem.file.as_ref();
    of.is_some_and(|name| Path::new(name) == file)
}
