//! What `aion export` does: render named sounds offline and write each one as
//! a WAV in `exports/`.

mod bounce;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::{DirEntryExt, MetadataExt};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::check;
use crate::config::{self, Config};
use crate::diagnostic::Diagnostic;
use crate::engines::{self, Build, Compiler};
use crate::js::{self, Evaluation, NamedSound};
use crate::master;
use crate::pattern::Params;
use crate::render::{self, RATE, Voice};
use crate::report::Error;
use crate::sclang::Limits;
use crate::supercollider::{self, SearchEnv};
use crate::wav::{self, Depth};

pub use bounce::{Bounce, Bounced, export_pattern};

pub const DIRECTORY: &str = "exports";

/// How long a sound may ring after its release, or after its start if it has
/// no `duration`.
pub const CAP_SECONDS: f64 = 10.0;

/// The longest `duration` that is exported. A render takes 23 MB a minute.
const MAX_DURATION: f64 = 600.0;

/// The lowest `headroom_dbfs` that makes sense for a sample.
const MIN_HEADROOM_DBFS: f64 = -40.0;

/// What an export is made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum Profile {
    /// 16-bit mono, which is what a Digitakt 1 plays.
    #[default]
    #[serde(rename = "digitakt-1")]
    Digitakt1,
    /// 24-bit stereo.
    #[serde(rename = "stereo")]
    Stereo,
}

impl Profile {
    fn depth(self) -> Depth {
        match self {
            Profile::Digitakt1 => Depth::Sixteen,
            Profile::Stereo => Depth::TwentyFour,
        }
    }
}

/// The result of `aion export`.
#[derive(Debug, Serialize)]
pub struct Exported {
    pub profile: Profile,
    pub sounds: Vec<ExportedSound>,
    /// The names of the sounds that could not be exported.
    pub failed: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ExportedSound {
    pub name: String,
    pub engine: String,
    /// As set by the sound. The engine's defaults apply to the others.
    pub params: Params,
    pub seed: i64,
    /// From the library root.
    pub path: String,
    /// Length of the WAV in seconds.
    pub duration: f64,
    /// Peak of the WAV. `None` if it is silent.
    pub peak_dbfs: Option<f64>,
    /// Peak of the render, before the fold-down and normalizing.
    pub rendered_peak_dbfs: Option<f64>,
    /// The version that rendered it.
    pub sc_version: String,
    pub warnings: Vec<String>,
}

/// Exports sounds of `file`, given from the library root: the sound or batch
/// called `name`, or else all of them.
///
/// A sound that fails does not stop the others. It is listed in
/// [`Exported::failed`], with the reasons in the diagnostics.
pub fn export(
    root: &Path,
    env: &SearchEnv,
    file: &Path,
    name: Option<&str>,
    profile: Profile,
) -> Result<(Exported, Vec<Diagnostic>), Error> {
    let config = Config::load(root)?;
    let target = target_level(&config)?;
    let evaluation = js::evaluate(root, file)?;
    let sounds = select(&evaluation, file, name)?;

    let (installation, mut diagnostics) = supercollider::locate(&config, env)?;
    // Problems in engines matter only to the sounds that use them.
    let build = Compiler::new(root, &installation, Limits::default()).build()?;

    let directory = root.join(DIRECTORY);
    fs::create_dir_all(&directory).map_err(|e| {
        let message = format!("could not make {}: {e}", directory.display());
        Error::new("export_unwritable", message)
    })?;
    let mut job = Job {
        root,
        file: file.display().to_string(),
        evaluation: &evaluation,
        build,
        scsynth: &installation.binaries.scsynth,
        sc_version: &installation.scsynth_version,
        target,
        profile,
        synthdefs: BTreeMap::new(),
    };
    let mut exported = Exported {
        profile,
        sounds: Vec::new(),
        failed: Vec::new(),
    };
    // Reserve names even when the first sound fails to render. Empty files on
    // the destination volume follow its Unicode and case comparison rules.
    let reservations = tempfile::tempdir_in(&directory).map_err(|e| {
        Error::new(
            "export_unwritable",
            format!("could not reserve names in {DIRECTORY}/: {e}"),
        )
    })?;
    let mut taken = HashSet::new();
    for sound in sounds {
        let file_name = format!("{}.wav", sound.name);
        let result = if file_name.contains('/') {
            Err(job.problem(sound, "a sound name cannot contain /".to_owned()))
        } else if !taken.insert(sound.name.to_lowercase()) {
            Err(job.problem(
                sound,
                "another sound's name differs only in upper and lower case, and both would \
                 use the same file; rename one"
                    .to_owned(),
            ))
        } else {
            match fs::File::create_new(reservations.path().join(&file_name)) {
                Ok(_) => job.export(sound),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(job.problem(
                    sound,
                    "another sound would use the same file; rename one".to_owned(),
                )),
                Err(e) => Err(job.problem(sound, format!("could not reserve {file_name}: {e}"))),
            }
        };
        match result {
            Ok(sound) => exported.sounds.push(sound),
            Err(problems) => {
                exported.failed.push(sound.name.clone());
                diagnostics.extend(problems);
            }
        }
    }
    Ok((exported, diagnostics))
}

/// The peak to normalize to, where 1.0 is full scale.
fn target_level(config: &Config) -> Result<f64, Error> {
    let headroom = config.headroom_dbfs;
    if (MIN_HEADROOM_DBFS..=0.0).contains(&headroom) {
        return Ok(10f64.powf(headroom / 20.0));
    }
    let hint = if (0.0..=-MIN_HEADROOM_DBFS).contains(&headroom) {
        format!("; exports would clip above 0, so did you mean -{headroom}?")
    } else {
        String::new()
    };
    let message =
        format!("headroom_dbfs is {headroom}, but it must be from {MIN_HEADROOM_DBFS} to 0{hint}");
    Err(Error::new(
        "config_invalid",
        format!("invalid {}: {message}", config::FILE_NAME),
    )
    .with_diagnostic(Diagnostic::error(message).in_file(config::FILE_NAME)))
}

/// The sounds that `name` stands for: one, or those of a batch.
pub(crate) fn select<'a>(
    evaluation: &'a Evaluation,
    file: &Path,
    name: Option<&str>,
) -> Result<Vec<&'a NamedSound>, Error> {
    let batched = || evaluation.batches.iter().flat_map(|batch| &batch.sounds);
    let all = || evaluation.sounds.iter().chain(batched());
    let Some(name) = name else {
        let sounds: Vec<_> = all().collect();
        if sounds.is_empty() {
            let message = format!(
                "{} exports no sounds; add one, as in export const kick = sound(\"kick\")",
                file.display()
            );
            return Err(Error::new("no_sounds", message));
        }
        return Ok(sounds);
    };
    if let Some(batch) = evaluation.batches.iter().find(|batch| batch.name == name) {
        if batch.sounds.is_empty() {
            let message = format!("the batch {name:?} in {} is empty", file.display());
            return Err(Error::new("no_sounds", message));
        }
        return Ok(batch.sounds.iter().collect());
    }
    if let Some(sound) = all().find(|sound| sound.name == name) {
        return Ok(vec![sound]);
    }
    let sounds = evaluation.sounds.iter().map(|sound| sound.name.clone());
    let batches = evaluation.batches.iter().map(|batch| {
        let count = batch.sounds.len();
        format!("{} (a batch of {count})", batch.name)
    });
    let known: Vec<_> = sounds.chain(batches).collect();
    let known = if known.is_empty() {
        "no sounds".to_owned()
    } else {
        known.join(", ")
    };
    Err(Error::new(
        "sound_not_found",
        format!(
            "{} exports no sound or batch {name:?}; it has {known}",
            file.display()
        ),
    ))
}

struct Job<'a> {
    root: &'a Path,
    file: String,
    evaluation: &'a Evaluation,
    build: Build,
    scsynth: &'a Path,
    sc_version: &'a str,
    target: f64,
    profile: Profile,
    /// The compiled engines read so far.
    synthdefs: BTreeMap<String, Vec<u8>>,
}

impl Job<'_> {
    fn export(&mut self, named: &NamedSound) -> Result<ExportedSound, Vec<Diagnostic>> {
        self.check(named)?;
        let NamedSound { name, sound } = named;
        let fail = |message: String| self.problem(named, message);

        let file_name = format!("{name}.wav");
        let twin = name_twin(self.root, &file_name)
            .map_err(|e| fail(format!("could not read {DIRECTORY}/: {e}")))?;
        if let Some(twin) = twin {
            return Err(fail(format!(
                "{DIRECTORY}/{twin} exists and conflicts with {file_name}; \
                 rename the sound, or delete the file"
            )));
        }

        let release = sound.duration;
        if let Some(duration) = release.filter(|duration| *duration > MAX_DURATION) {
            return Err(fail(format!(
                "duration is {duration} seconds, but an export can be at most {MAX_DURATION}"
            )));
        }
        let engine = &*sound.engine;
        let synthdef = match self.synthdefs.get(engine) {
            Some(synthdef) => synthdef,
            None => {
                let path = engines::synthdef_path(self.root, engine);
                let bytes = fs::read(&path)
                    .map_err(|e| fail(format!("could not read {}: {e}", path.display())))?;
                self.synthdefs.entry(engine.to_owned()).or_insert(bytes)
            }
        };
        let rendered = render::render(
            self.scsynth,
            &Voice {
                engine,
                synthdef,
                params: &sound.params,
                seed: sound.synth_seed(),
                release,
                length: release.unwrap_or(0.0) + CAP_SECONDS,
            },
        )
        .map_err(|message| self.problem(named, message))?;

        // Anywhere in the render, even in a part that would be trimmed.
        if let Some(at) = rendered.samples.iter().position(|x| !x.is_finite()) {
            let frame = at / usize::from(render::CHANNELS);
            return Err(self.problem(
                named,
                format!(
                    "the engine {engine:?} produced {} at {:.3} seconds, so nothing was written; \
                     look for a division by 0, or a filter with a frequency of 0 or feedback \
                     that keeps growing",
                    rendered.samples[at],
                    frame as f64 / f64::from(RATE),
                ),
            ));
        }

        let mut warnings = Vec::new();
        let mut channels = master::split(&rendered.samples, usize::from(render::CHANNELS));
        let rendered_peak = master::peak(&channels);
        if self.profile == Profile::Digitakt1 {
            channels = fold_down(&channels, &mut warnings);
        }
        let count = channels.len();
        let depth = self.profile.depth();
        let dither_seed = u64::from(sound.synth_seed());
        let mastered = master::master(channels, self.target, depth, dither_seed);
        if mastered.silent {
            warnings.push("the export is silent".to_owned());
        }
        if rendered.running {
            let since = if release.is_some() {
                "release"
            } else {
                "start"
            };
            let effect = if mastered.cut {
                "was cut off"
            } else {
                "had gone quiet but had not ended"
            };
            warnings.push(format!(
                "the sound {effect} {CAP_SECONDS} seconds after its {since}, the longest that an \
                 export follows it; end the voice with doneAction: 2 in the engine{}",
                if release.is_some() {
                    ""
                } else {
                    ", or set a duration"
                }
            ));
        }

        let path = Path::new(DIRECTORY).join(file_name);
        wav::write_pcm(RATE, count as u16, depth, &mastered.samples)
            .and_then(|bytes| replace(&self.root.join(&path), &bytes).map_err(|e| e.to_string()))
            .map_err(|e| self.problem(named, format!("could not write {}: {e}", path.display())))?;

        let level = |level: f64| (level > 0.0).then(|| master::decibels(level));
        let peak = mastered.samples.iter().map(|x| x.unsigned_abs()).max();
        let peak = f64::from(peak.unwrap_or(0)) / f64::from(depth.full_scale());
        Ok(ExportedSound {
            name: name.clone(),
            engine: engine.to_owned(),
            params: (*sound.params).clone(),
            seed: sound.seed,
            path: path.display().to_string(),
            duration: mastered.frames as f64 / f64::from(RATE),
            peak_dbfs: level(peak),
            rendered_peak_dbfs: level(rendered_peak),
            sc_version: self.sc_version.to_owned(),
            warnings,
        })
    }

    /// Whether the engine compiles and accepts the sound.
    fn check(&self, named: &NamedSound) -> Result<(), Vec<Diagnostic>> {
        let mut problems = check::check_sound(&self.file, self.evaluation, &self.build, named);
        let engines = &self.build.engines;
        let broken = engines
            .iter()
            .any(|engine| *engine.name == *named.sound.engine && engine.specs.is_none());
        if broken {
            let engine = &named.sound.engine;
            problems.push(self.origin(named, format!("the engine {engine:?} does not compile")));
            let file = format!("{}/{engine}.scd", engines::DIRECTORY);
            let causes = self.build.diagnostics.iter();
            problems.extend(causes.filter(|d| d.file.as_ref() == Some(&file)).cloned());
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }

    fn problem(&self, named: &NamedSound, message: String) -> Vec<Diagnostic> {
        vec![self.origin(named, message)]
    }

    /// An error at the call that made the sound.
    fn origin(&self, named: &NamedSound, message: String) -> Diagnostic {
        let diagnostic = Diagnostic::error(format!("{}: {message}", named.name));
        match &named.sound.origin {
            Some(origin) => diagnostic
                .in_file(&*origin.file)
                .at_line(self.evaluation.line(origin, "sound")),
            None => diagnostic.in_file(&self.file),
        }
    }
}

/// The mono of a Digitakt, with a warning if that loses too much.
fn fold_down(channels: &master::Channels, warnings: &mut Vec<String>) -> master::Channels {
    let (mono, loss) = master::fold_down(channels);
    if let Some(loss) = loss {
        let lost = if loss < 100.0 {
            format!("{loss:.1} dB of the sound is")
        } else {
            "the whole sound is".to_owned()
        };
        warnings.push(format!(
            "phase loss: the left and right channels cancel each other out, and {lost} lost in \
             mono; make them more alike, or use --profile stereo"
        ));
    }
    mono
}

/// Compare the directory entry reached by this spelling with the name on
/// disk. Do not follow symlinks or mistake a second hard link for an alias.
fn name_twin(root: &Path, file_name: &str) -> io::Result<Option<String>> {
    let directory = root.join(DIRECTORY);
    let inode = match fs::symlink_metadata(directory.join(file_name)) {
        Ok(metadata) => Some(metadata.ino()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let wanted = file_name.to_lowercase();
    let mut alias = None;
    let mut exact = false;
    for entry in entries {
        let entry = entry?;
        let found = entry.file_name();
        if found == file_name {
            exact = true;
        } else if found.to_string_lossy().to_lowercase() == wanted {
            // Preserve the case check even on case-sensitive volumes.
            return Ok(Some(found.to_string_lossy().into_owned()));
        } else if Some(entry.ino()) == inode {
            alias = Some(found.to_string_lossy().into_owned());
        }
    }
    Ok(if exact { None } else { alias })
}

/// Writes under a temporary name first, so that a reader never sees half a
/// file and a failure leaves an earlier export as it was.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut temporary = PathBuf::from(path).into_os_string();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let temporary = PathBuf::from(temporary);
    let result = fs::write(&temporary, bytes).and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
