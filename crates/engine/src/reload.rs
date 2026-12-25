//! Watching the files that something plays from, and loading what they say
//! now.
//!
//! Files are watched by looking at them often. That needs no other library,
//! notices files that are replaced as well as those that are written to, and is
//! quicker than the 200 ms in which a change should be heard.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::check;
use crate::config::{self, Config};
use crate::diagnostic::Diagnostic;
use crate::engines::{self, Build, Compiler, Engine};
use crate::export;
use crate::js::{self, Evaluation, NamedSound};
use crate::live::Loader;
use crate::pattern::Pattern;
use crate::play::Line;
use crate::report::Error;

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
                tracks.map(|track| track.sound.engine.clone()).collect()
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

/// Which file to play, and what of it.
#[derive(Debug, Clone)]
pub(crate) struct Source {
    pub root: PathBuf,
    /// From the root.
    pub file: PathBuf,
    /// A sound or batch, instead of the pattern.
    pub sound: Option<String>,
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
        program: Program,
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
        let engines = build.engines.iter();
        let engines = engines.filter(|engine| used.iter().any(|name| **name == *engine.name));
        Ok(Version {
            engines: engines.map(|e| (e.name.clone(), e.clone())).collect(),
            program,
        })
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
            .filter(|path| self.stamp(path) != now.stamp(path))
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

/// What has changed and is still to be dealt with.
#[derive(Debug, Clone, Default)]
struct Changes {
    config: bool,
    engines: BTreeSet<PathBuf>,
    scripts: bool,
    /// The engines that `scsynth` got in a new version, by name.
    loaded: BTreeSet<String>,
}

/// Loads a new version after each save.
pub(crate) struct Reloader {
    source: Source,
    /// What plays, and whether its audio device was given on the command line.
    config: Config,
    device_given: bool,
    compiler: Compiler,
    /// Each engine as it last compiled.
    build: Build,
    /// Whether some engines could not be looked at since they changed.
    is_stale: bool,
    /// The SynthDefs that `scsynth` has.
    loaded: BTreeMap<String, Vec<u8>>,
    /// The files as they were when they were last read.
    seen: Watched,
    /// What was read too early, and has to be read again even if nothing else
    /// changes.
    unfinished: Option<Changes>,
    /// The files with errors that were reported and are still there.
    failing: BTreeSet<String>,
}

/// What a [`Reloader`] needs from the player.
pub(crate) struct Player {
    pub loader: Loader,
    pub updates: Sender<Update>,
    pub lines: Sender<Line>,
    pub stop: Arc<AtomicBool>,
}

impl Reloader {
    /// `seen` is the state of the files from just before they were read for
    /// `version`, whose engines are already in `scsynth`, or will be.
    pub fn new(
        source: Source,
        config: Config,
        device_given: bool,
        compiler: Compiler,
        build: Build,
        version: &Version,
        seen: Watched,
    ) -> Self {
        let engines = version.engines.values();
        let loaded = engines.filter_map(|engine| {
            let synthdef = engine.synthdef.clone()?;
            Some((engine.name.clone(), synthdef))
        });
        Self {
            source,
            config,
            device_given,
            compiler,
            build,
            is_stale: false,
            loaded: loaded.collect(),
            seen,
            unfinished: None,
            failing: BTreeSet::new(),
        }
    }

    /// Watches the files until `player.stop` is set, which also ends a compile
    /// that is running.
    pub fn run(mut self, player: &Player) {
        self.compiler.stop_with(player.stop.clone());
        while let Some(now) = self.next_save(&player.stop) {
            self.reload(now, player);
        }
    }

    /// Waits until files have changed and are settled. `None` when it is time
    /// to stop.
    fn next_save(&self, stop: &AtomicBool) -> Option<Watched> {
        let mut last = self.seen.clone();
        let mut first_change = None;
        let mut last_change = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            let now = self.seen.again(&self.source.root);
            if now == self.seen && self.unfinished.is_none() {
                first_change = None;
            } else {
                let first_change = *first_change.get_or_insert_with(Instant::now);
                if now != last {
                    last_change = Instant::now();
                }
                let is_settled = last_change.elapsed() >= SETTLE && !self.seen.is_halfway(&now);
                if is_settled || first_change.elapsed() >= PATIENCE {
                    return Some(now);
                }
            }
            last = now;
            std::thread::sleep(POLL);
        }
        None
    }

    fn reload(&mut self, now: Watched, player: &Player) {
        let mut changes = self.unfinished.take().unwrap_or_default();
        changes.config |= self.seen.config != now.config;
        changes
            .engines
            .extend(self.seen.engines.changed(&now.engines));
        changes.scripts |= self.seen.scripts != now.scripts;
        self.seen = now;
        let failing_before = self.failing.clone();
        let settled = self.seen.scripts.clone();

        let mut warning = None;
        let mut errors = Vec::new();
        if changes.config {
            match self.read_config() {
                Ok(found) => {
                    self.failing.remove(config::FILE_NAME);
                    warning = found;
                }
                Err(error) => {
                    self.failing.insert(config::FILE_NAME.to_owned());
                    errors.push(error);
                }
            }
        }
        let mut engine_problems = Vec::new();
        if self.is_stale || !changes.engines.is_empty() {
            let result = self.compiler.build();
            self.is_stale = result.is_err();
            match result {
                Ok(build) => engine_problems = self.keep(build, &changes.engines),
                Err(error) => errors.push(error),
            }
        }
        let name = self.source.label();
        let version = match self.load(player, &mut changes.loaded) {
            Ok(version) => {
                self.failing.remove(&name);
                if !engine_problems.is_empty() {
                    let count = count(engine_problems.len());
                    let message = format!("could not compile {}/: {count}", engines::DIRECTORY);
                    let mut error = Error::new("engine_failed", message);
                    error.diagnostics = engine_problems;
                    errors.push(error);
                }
                Some(version)
            }
            Err(mut error) => {
                self.failing.insert(name);
                for problem in engine_problems {
                    if !error.diagnostics.contains(&problem) {
                        error.diagnostics.push(problem);
                    }
                }
                errors.push(error);
                None
            }
        };

        if !errors.is_empty() {
            // A file that another save was replacing just now can look broken.
            self.seen.scripts.go_back_to(&settled);
            if self.seen.again(&self.source.root) != self.seen {
                self.failing = failing_before;
                self.unfinished = Some(changes);
                return;
            }
        }
        if player.stop.load(Ordering::Relaxed) {
            // Stopping makes things fail that are fine.
            return;
        }
        if let Some(warning) = warning {
            let _ = player.lines.send(Line::Warning(warning));
        }
        let has_news = changes.scripts || !changes.loaded.is_empty();
        let is_only_broken = !errors.is_empty() && !has_news;
        for mut error in errors {
            error.message.push_str("; what played before goes on");
            let _ = player.lines.send(error.into());
        }
        if let Some(version) = version
            && !is_only_broken
        {
            let _ = player.updates.send(Update {
                version,
                changed_engines: changes.loaded.into_iter().collect(),
                recovered: !failing_before.is_empty() && self.failing.is_empty() && !self.is_stale,
            });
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
                !self.device_given && old.audio_device != new.audio_device,
            ),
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

    /// Takes over the engines that compile, and keeps the last good version of
    /// the others. Returns the problems in the files that changed.
    fn keep(&mut self, mut build: Build, changed: &BTreeSet<PathBuf>) -> Vec<Diagnostic> {
        let mut broken = BTreeSet::new();
        for engine in &mut build.engines {
            if engine.specs.is_some() {
                continue;
            }
            broken.insert(format!("{}/{}.scd", engines::DIRECTORY, engine.name));
            let good = |e: &&Engine| e.name == engine.name && e.specs.is_some();
            if let Some(good) = self.build.engines.iter().find(good) {
                *engine = good.clone();
            }
        }
        // Leaves the settings and the file that plays as they are.
        self.failing
            .retain(|file| !file.ends_with(".scd") || broken.contains(file));
        let mut problems = Vec::new();
        for problem in &build.diagnostics {
            let Some(file) = &problem.file else { continue };
            if changed.contains(Path::new(file)) {
                problems.push(problem.clone());
                if broken.contains(file) {
                    self.failing.insert(file.clone());
                }
            }
        }
        self.build = build;
        problems
    }

    /// Evaluates and checks the file, and loads the engines it needs into
    /// `scsynth`. Adds those that it had in another version to `changed`.
    fn load(&mut self, player: &Player, changed: &mut BTreeSet<String>) -> Result<Version, Error> {
        let (result, scripts) = self.source.evaluate(&player.stop);
        self.seen.scripts = scripts;
        let (evaluation, program) = result?;
        let version = self.source.check(&evaluation, program, &self.build)?;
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
                changed.insert(name.clone());
            }
        }
        Ok(version)
    }
}
