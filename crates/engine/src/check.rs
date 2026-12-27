//! What `aion check` and `aion inspect` do: bring the engines up to date,
//! evaluate every `.js` file, and compare the two.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use crate::config::Config;
use crate::diagnostic::{Diagnostic, Severity};
use crate::engines::{Build, Compiler, DIRECTORY, RESERVED, Specs, Status};
use crate::js::{self, Evaluation, NamedSound};
use crate::pattern::{Instrument, Origin, Params, Pattern, Sound, Structure};
use crate::report::Error;
use crate::sclang::Limits;
use crate::supercollider::{self, SearchEnv};

/// The result of `aion check`.
#[derive(Debug, Serialize)]
pub struct Checked {
    pub engines: Vec<CheckedEngine>,
    /// The `.js` files, from the library root.
    pub files: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct CheckedEngine {
    pub name: String,
    pub status: Status,
}

/// The result of `aion inspect`.
#[derive(Debug, Serialize)]
pub struct Inspected {
    pub engines: Vec<InspectedEngine>,
    pub files: Vec<InspectedFile>,
}

#[derive(Debug, Serialize)]
pub struct InspectedEngine {
    pub name: String,
    pub specs: Specs,
}

#[derive(Debug, Serialize)]
pub struct InspectedFile {
    pub file: String,
    pub sounds: Vec<InspectedSound>,
    pub batches: Vec<InspectedBatch>,
    pub pattern: Option<InspectedPattern>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InspectedSound {
    pub name: String,
    #[serde(flatten)]
    pub settings: SoundSettings,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SoundSettings {
    pub engine: String,
    pub params: Params,
    pub duration: Option<f64>,
    pub seed: i64,
    pub vary: bool,
}

#[derive(Debug, Serialize)]
pub struct InspectedBatch {
    pub name: String,
    pub sounds: Vec<InspectedSound>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InspectedPattern {
    pub bpm: f64,
    pub bars: u32,
    pub swing: f64,
    pub seed: i64,
    pub tracks: Vec<InspectedTrack>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InspectedTrack {
    #[serde(flatten)]
    pub instrument: InspectedInstrument,
    /// As written: `null` is a rest or tie, and a hit holds what it overrides.
    pub steps: Vec<Option<Params>>,
    /// Zero-based positions of ties in steps.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ties: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum InspectedInstrument {
    Sound(SoundSettings),
    Midi { midi: MidiSettings },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MidiSettings {
    pub channel: u8,
    pub note: u8,
}

impl InspectedTrack {
    /// `None` for a MIDI track.
    pub fn sound(&self) -> Option<&SoundSettings> {
        match &self.instrument {
            InspectedInstrument::Sound(sound) => Some(sound),
            InspectedInstrument::Midi { .. } => None,
        }
    }
}

/// Checks the whole library. On success, the diagnostics are warnings.
pub fn check(root: &Path, env: &SearchEnv) -> Result<(Checked, Vec<Diagnostic>), Error> {
    let mut library = Library::load(root, env)?;
    let mut problems = validate(&library.files, &library.build);
    library.diagnostics.append(&mut problems);
    let diagnostics = library.finish("check_failed")?;
    let engines = library.build.engines.into_iter();
    let checked = Checked {
        engines: engines
            .map(|engine| CheckedEngine {
                name: engine.name,
                status: engine.status,
            })
            .collect(),
        files: library.files.into_iter().map(|(file, _)| file).collect(),
    };
    Ok((checked, diagnostics))
}

/// Lists what the library holds. Fails if part of it cannot be listed.
pub fn inspect(root: &Path, env: &SearchEnv) -> Result<(Inspected, Vec<Diagnostic>), Error> {
    let mut library = Library::load(root, env)?;
    let diagnostics = library.finish("inspect_failed")?;
    let engines = library.build.engines.into_iter();
    let inspected = Inspected {
        engines: engines
            .filter_map(|engine| {
                Some(InspectedEngine {
                    name: engine.name,
                    specs: engine.specs?,
                })
            })
            .collect(),
        files: library
            .files
            .iter()
            .map(|(file, evaluation)| inspect_file(file, evaluation))
            .collect(),
    };
    Ok((inspected, diagnostics))
}

/// A file and what it evaluates to.
type Source = (String, Evaluation);

struct Library {
    build: Build,
    /// The files that evaluate.
    files: Vec<Source>,
    diagnostics: Vec<Diagnostic>,
}

impl Library {
    fn load(root: &Path, env: &SearchEnv) -> Result<Self, Error> {
        let config = Config::load(root)?;
        let (installation, mut diagnostics) = supercollider::locate(&config, env)?;
        let mut build = Compiler::new(root, &installation, Limits::default()).build()?;
        diagnostics.append(&mut build.diagnostics);

        let mut files = Vec::new();
        for file in js_files(root)? {
            match js::evaluate(root, &file) {
                Ok(evaluation) => files.push((file.display().to_string(), evaluation)),
                Err(error) if error.diagnostics.is_empty() => return Err(error),
                Err(error) => diagnostics.extend(error.diagnostics),
            }
        }
        Ok(Self {
            build,
            files,
            diagnostics,
        })
    }

    /// The diagnostics, or a failure if one of them is an error.
    fn finish(&mut self, code: &'static str) -> Result<Vec<Diagnostic>, Error> {
        // A problem in an imported file shows up for each file that imports it.
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut seen = HashSet::new();
        for diagnostic in self.diagnostics.drain(..) {
            if seen.insert(diagnostic.to_string()) {
                diagnostics.push(diagnostic);
            }
        }
        let errors = diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count();
        if errors == 0 {
            return Ok(diagnostics);
        }
        let plural = if errors == 1 { "" } else { "s" };
        let mut error = Error::new(code, format!("found {errors} problem{plural}"));
        error.diagnostics = diagnostics;
        Err(error)
    }
}

/// The library's `.js` files from its root, sorted. Leaves out hidden
/// directories and `node_modules`, and does not follow links to directories.
fn js_files(root: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut files = Vec::new();
    let mut directories = vec![PathBuf::new()];
    while let Some(directory) = directories.pop() {
        let unreadable = |e: std::io::Error| {
            Error::new(
                "library_unreadable",
                format!("could not list {}: {e}", root.join(&directory).display()),
            )
        };
        for entry in std::fs::read_dir(root.join(&directory)).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            let name = entry.file_name();
            if name.as_encoded_bytes().starts_with(b".") || name == "node_modules" {
                continue;
            }
            let path = directory.join(&name);
            if entry.file_type().map_err(unreadable)?.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|e| e == "js") && root.join(&path).is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Compares the sounds in the files with the engines' specs.
fn validate(files: &[Source], build: &Build) -> Vec<Diagnostic> {
    let mut problems = Problems {
        build,
        seen: HashSet::new(),
        diagnostics: Vec::new(),
    };
    // Exports of every file come first, so that a sound with a name is
    // reported by that name.
    for (file, evaluation) in files {
        let batched = evaluation.batches.iter().flat_map(|batch| &batch.sounds);
        for NamedSound { name, sound } in evaluation.sounds.iter().chain(batched) {
            problems.check_sound(file, evaluation, name, sound);
        }
    }
    for (file, evaluation) in files {
        problems.check_pattern(file, evaluation);
    }
    problems.diagnostics
}

pub(crate) fn resolve_durations(pattern: &mut Pattern, build: &Build) {
    let native: HashSet<_> = build
        .engines
        .iter()
        .filter(|engine| {
            engine
                .specs
                .as_ref()
                .is_some_and(|specs| specs.contains_key("duration"))
        })
        .map(|engine| engine.name.as_str())
        .collect();
    if !native.is_empty() {
        pattern.resolve_durations(|name| native.contains(name));
    }
}

/// Compares the pattern of one file with the specs of its engines. Does not
/// report engines that do not compile, see [`broken_engines`].
pub(crate) fn check_pattern(file: &str, evaluation: &Evaluation, build: &Build) -> Vec<Diagnostic> {
    let mut problems = Problems {
        build,
        seen: HashSet::new(),
        diagnostics: Vec::new(),
    };
    problems.check_pattern(file, evaluation);
    problems.diagnostics
}

/// Why any of `engines` do not compile.
pub(crate) fn broken_engines(build: &Build, engines: &[Arc<str>]) -> Vec<Diagnostic> {
    let is_broken = |name: &str| {
        let engine = build.engines.iter().find(|engine| engine.name == name);
        engine.is_some_and(|engine| engine.specs.is_none())
    };
    let files: HashSet<_> = engines
        .iter()
        .filter(|name| is_broken(name))
        .map(|name| format!("{DIRECTORY}/{name}.scd"))
        .collect();
    let causes = build.diagnostics.iter();
    causes
        .filter(|cause| cause.file.as_ref().is_some_and(|file| files.contains(file)))
        .cloned()
        .collect()
}

/// Compares one sound with the specs of its engine. Does not report that the
/// engine does not compile.
pub(crate) fn check_sound(
    file: &str,
    evaluation: &Evaluation,
    build: &Build,
    named: &NamedSound,
) -> Vec<Diagnostic> {
    let mut problems = Problems {
        build,
        seen: HashSet::new(),
        diagnostics: Vec::new(),
    };
    problems.check_sound(file, evaluation, &named.name, &named.sound);
    problems.diagnostics
}

struct Problems<'a> {
    build: &'a Build,
    /// What was reported and where. A sound can be exported and also played on
    /// several tracks, in several files.
    seen: HashSet<(&'a Origin, String)>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> Problems<'a> {
    fn check_pattern(&mut self, file: &str, evaluation: &'a Evaluation) {
        let tracks = evaluation.pattern.iter().flat_map(|p| &p.structure.tracks);
        for (index, track) in tracks.enumerate() {
            // The evaluation checked all there is to a MIDI track.
            let Some(sound) = track.sound() else { continue };
            let label = format!("track {}", index + 1);
            self.check_sound(file, evaluation, &label, sound);
            for (step, params) in track.steps.iter().enumerate() {
                let Some(params) = params else { continue };
                let label = format!("{label}, step {}", step + 1);
                let origin = track.origin.as_ref();
                let engine = &sound.engine;
                let source = (file, evaluation);
                self.check_params(
                    source,
                    &label,
                    engine,
                    (params, track.named_pitches[step]),
                    origin,
                    "play",
                );
            }
        }
    }

    fn check_sound(&mut self, file: &str, evaluation: &Evaluation, label: &str, sound: &'a Sound) {
        let source = (file, evaluation);
        let origin = sound.origin.as_ref();
        let engines = &self.build.engines;
        if engines.iter().any(|engine| *engine.name == *sound.engine) {
            self.check_params(
                source,
                label,
                &sound.engine,
                (&sound.params, sound.named_pitch),
                origin,
                "sound",
            );
            return;
        }
        let known = list(engines.iter().map(|engine| engine.name.as_str()));
        self.add(
            source,
            label,
            format!(
                "there is no engine {:?}; {DIRECTORY}/ has {known}",
                sound.engine
            ),
            origin,
            "sound",
        );
    }

    fn check_params(
        &mut self,
        source: (&str, &Evaluation),
        label: &str,
        engine: &str,
        (params, named_pitch): (&Params, bool),
        origin: Option<&'a Origin>,
        function: &str,
    ) {
        // An engine that does not compile is a problem of its own.
        let found = self.build.engines.iter().find(|e| e.name == engine);
        let Some(specs) = found.and_then(|engine| engine.specs.as_ref()) else {
            return;
        };
        for (name, value) in params {
            let problem = match specs.get(name) {
                _ if name == "freq" && named_pitch && specs.contains_key("note") => format!(
                    "engine {engine:?} has a numeric note parameter; it cannot use note names"
                ),
                Some(spec) if spec.contains(*value) => continue,
                Some(spec) => format!(
                    "{name} is {value}, outside the range of {} to {} in engine {engine:?}",
                    spec.min.min(spec.max),
                    spec.min.max(spec.max)
                ),
                None if function == "play" && name == "gate" => continue,
                None if function == "play" && name == "duration" => {
                    if *value <= 0.0 {
                        format!("duration must be a number of seconds above 0, got {value}")
                    } else if params.contains_key("gate") {
                        "use either duration or gate, not both".to_owned()
                    } else {
                        continue;
                    }
                }
                None if name == "seed" => "seed is not a parameter; set it in the options, as in \
                     sound(engine, params, { seed: 1 })"
                    .to_owned(),
                None if RESERVED.contains(&name.as_str()) => {
                    format!("{name} is not a parameter; Aion sets it")
                }
                None => format!(
                    "engine {engine:?} has no parameter {name:?}; it has {}",
                    list(specs.keys().map(String::as_str))
                ),
            };
            self.add(source, label, problem, origin, function);
        }
    }

    fn add(
        &mut self,
        (file, evaluation): (&str, &Evaluation),
        label: &str,
        problem: String,
        origin: Option<&'a Origin>,
        function: &str,
    ) {
        let message = format!("{label}: {problem}");
        let Some(origin) = origin else {
            self.diagnostics
                .push(Diagnostic::error(message).in_file(file));
            return;
        };
        // Steps are apart even though one call makes them all.
        let same = if function == "play" {
            message.clone()
        } else {
            problem
        };
        if self.seen.insert((origin, same)) {
            let line = evaluation.line(origin, function);
            self.diagnostics.push(
                Diagnostic::error(message)
                    .in_file(&*origin.file)
                    .at_line(line),
            );
        }
    }
}

fn list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<_> = names.collect();
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    }
}

fn inspect_file(file: &str, evaluation: &Evaluation) -> InspectedFile {
    InspectedFile {
        file: file.to_owned(),
        sounds: inspect_sounds(&evaluation.sounds),
        batches: evaluation
            .batches
            .iter()
            .map(|batch| InspectedBatch {
                name: batch.name.clone(),
                sounds: inspect_sounds(&batch.sounds),
            })
            .collect(),
        pattern: evaluation
            .pattern
            .as_ref()
            .map(|pattern| inspect_pattern(&pattern.structure)),
    }
}

fn inspect_sounds(sounds: &[NamedSound]) -> Vec<InspectedSound> {
    let sounds = sounds.iter();
    sounds
        .map(|named| inspect_sound(&named.name, &named.sound))
        .collect()
}

pub(crate) fn inspect_sound(name: &str, sound: &Sound) -> InspectedSound {
    InspectedSound {
        name: name.to_owned(),
        settings: settings(sound),
    }
}

pub(crate) fn inspect_pattern(structure: &Structure) -> InspectedPattern {
    InspectedPattern {
        bpm: structure.bpm,
        bars: structure.bars,
        swing: structure.swing,
        seed: structure.seed,
        tracks: structure
            .tracks
            .iter()
            .map(|track| InspectedTrack {
                instrument: match &track.instrument {
                    Instrument::Sound(sound) => InspectedInstrument::Sound(settings(sound)),
                    Instrument::Midi(midi) => InspectedInstrument::Midi {
                        midi: MidiSettings {
                            channel: midi.channel,
                            note: midi.note,
                        },
                    },
                },
                ties: track.ties.clone(),
                steps: track
                    .steps
                    .iter()
                    .map(|step| step.as_deref().cloned())
                    .collect(),
            })
            .collect(),
    }
}

fn settings(sound: &Sound) -> SoundSettings {
    SoundSettings {
        engine: sound.engine.to_string(),
        params: (*sound.params).clone(),
        duration: sound.duration,
        seed: sound.seed,
        vary: sound.vary,
    }
}
