//! What `aion export --pattern` does: render every hit of the pattern offline,
//! mix them where they belong, and finish the mix as a sound is finished.
//!
//! Each hit has an `scsynth` of its own, as an exported sound does, so it
//! starts on its exact frame and no other voice changes what it renders.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::Serialize;

use super::{CAP_SECONDS, DIRECTORY, Profile, fold_down, name_twin, replace, target_level};
use crate::check::{self, InspectedPattern};
use crate::config::Config;
use crate::diagnostic::Diagnostic;
use crate::engines::{self, Build, Compiler};
use crate::js::{self, Evaluation};
use crate::master::{self, Channels, Edges, FADE_OUT_FRAMES};
use crate::pattern::{Event, Instrument, Pattern};
use crate::render::{self, CHANNELS, CUT_ROOM, Hit, RATE, Voice};
use crate::report::Error;
use crate::sclang::Limits;
use crate::supercollider::{self, SearchEnv};
use crate::wav;

/// The longest run of cycles that is exported, in seconds.
const MAX_SECONDS: f64 = 600.0;

/// How much of a pattern to export, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounce {
    /// Cycles from cycle 1 on, at least one.
    pub cycles: u32,
    /// Make a loop as long as the cycles, with the tail added to its start.
    pub tail_wrap: bool,
    pub profile: Profile,
}

/// The result of `aion export --pattern`.
#[derive(Debug, Serialize)]
pub struct Bounced {
    pub profile: Profile,
    pub cycles: u32,
    pub tail_wrap: bool,
    /// From the library root.
    pub path: String,
    /// Length of the WAV in seconds.
    pub duration: f64,
    /// Length of the WAV in frames of 48 kHz.
    pub frames: usize,
    /// Peak of the WAV. `None` if it is silent.
    pub peak_dbfs: Option<f64>,
    /// Peak of the mix, before the fold-down and normalizing.
    pub rendered_peak_dbfs: Option<f64>,
    /// The version that rendered it.
    pub sc_version: String,
    pub pattern: InspectedPattern,
    pub warnings: Vec<String>,
}

/// Exports the default-export pattern of `file`, given from the library root,
/// as `exports/<file name>-pattern.wav`. The diagnostics are warnings.
pub fn export_pattern(
    root: &Path,
    env: &SearchEnv,
    file: &Path,
    bounce: Bounce,
) -> Result<(Bounced, Vec<Diagnostic>), Error> {
    let config = Config::load(root)?;
    let target = target_level(&config)?;
    let mut evaluation = js::evaluate(root, file)?;
    let label = file.display().to_string();
    let Some(pattern) = &evaluation.pattern else {
        let message = format!(
            "{label} has no pattern to export; add one, as in export default pattern({{ bpm: \
             120 }}, [kick.play(\"x...\")])"
        );
        return Err(Error::new("no_pattern", message));
    };

    // The name as it is spelled on disk, so that a path typed in another case
    // gives the same WAV as the file itself does.
    let on_disk = disk_name(root, file).unwrap_or_else(|| file.to_path_buf().into_os_string());
    let name = Path::new(&on_disk).file_stem().unwrap_or_default();
    let name = name.to_string_lossy();
    let file_name = format!("{name}-pattern.wav");
    let path = Path::new(DIRECTORY).join(&file_name);
    let unwritable = |message: String| {
        let message = format!("could not write {}: {message}", path.display());
        Error::new("export_unwritable", message)
    };
    let twin = name_twin(root, &file_name).map_err(|e| unwritable(e.to_string()))?;
    if let Some(twin) = twin {
        let message = format!(
            "could not export the pattern of {label}: {DIRECTORY}/{twin} exists and \
             conflicts with {file_name}; rename {label}, or delete {DIRECTORY}/{twin}"
        );
        return Err(Error::new("export_failed", message));
    }

    let cycle_seconds = pattern.structure.cycle_seconds();
    let seconds = f64::from(bounce.cycles) * cycle_seconds;
    if seconds > MAX_SECONDS {
        let message = format!(
            "{} cycles of this pattern take {seconds:.0} seconds, but an export can be at most \
             {MAX_SECONDS}; use fewer --cycles or a shorter pattern",
            bounce.cycles
        );
        return Err(Error::new("pattern_too_long", message));
    }

    let (installation, diagnostics) = supercollider::locate(&config, env)?;
    let build = Compiler::new(root, &installation, Limits::default()).build()?;
    check_engines(&label, &evaluation, pattern, &build)?;
    let mut resolved = evaluation.pattern.take().unwrap();
    check::resolve_durations(&mut resolved, &build);
    let pattern = &resolved;

    let total = frames(seconds);
    // Where the last voices are no longer followed.
    let cap = total + frames(CAP_SECONDS);
    let hits = plan(pattern, bounce, total, cap);
    let rendered = render_all(&installation.binaries.scsynth, &build, &hits)
        .map_err(|(hit, message)| failure(&label, &evaluation, pattern, &hits[hit], &message))?;

    let length = if bounce.tail_wrap { total } else { cap };
    let mut mix: Channels = vec![vec![0.0; length]; usize::from(CHANNELS)];
    // Engines, so that each problem is reported once for each of them.
    let mut overdue = BTreeSet::new();
    let mut limited = BTreeSet::new();
    let mut endless = BTreeSet::new();
    for hit in &hits {
        let voice = &rendered[&hit.key()];
        let engine = &*hit.event.engine;
        if let Some(at) = voice.samples.iter().position(|x| !x.is_finite()) {
            let message = format!(
                "the engine {engine:?} produced {} at {:.3} seconds of this hit, so nothing was \
                 written; look for a division by 0, or a filter with a frequency of 0 or \
                 feedback that keeps growing",
                voice.samples[at],
                (at / usize::from(CHANNELS)) as f64 / f64::from(RATE),
            );
            return Err(failure(&label, &evaluation, pattern, hit, &message));
        }
        let (frames, _) = voice.samples.as_chunks::<{ CHANNELS as usize }>();
        // A voice that is not cut off can reach the cap and stop there. In a
        // loop that is not the end of the file, which would be faded.
        let fades = bounce.tail_wrap && hit.cut.is_none();
        for (offset, frame) in frames.iter().enumerate() {
            let left = hit.length - 1 - offset;
            let gain = if fades && left < FADE_OUT_FRAMES {
                left as f64 / FADE_OUT_FRAMES as f64
            } else {
                1.0
            };
            let at = hit.start + offset;
            // The tail of a loop goes on at its start.
            let at = if bounce.tail_wrap { at % total } else { at };
            for (channel, sample) in mix.iter_mut().zip(frame) {
                channel[at] += f64::from(*sample) * gain;
            }
        }
        if hit.is_limit && voice.sounding_at_cut {
            limited.insert(engine);
        } else if voice.overdue {
            overdue.insert(engine);
        }
        if voice.running {
            endless.insert((engine, hit.event.duration.is_some()));
        }
    }

    let mut warnings = Vec::new();
    for (index, track) in pattern.structure.tracks.iter().enumerate() {
        if let Instrument::Midi(midi) = &track.instrument {
            warnings.push(format!(
                "track {} is a MIDI track (channel {}), so it is not in the export",
                index + 1,
                midi.channel
            ));
        }
    }
    let rendered_peak = master::peak(&mix);
    if bounce.profile == Profile::Digitakt1 {
        mix = fold_down(&mix, &mut warnings);
    }
    let count = mix.len() as u16;
    let depth = bounce.profile.depth();
    let edges = if bounce.tail_wrap {
        Edges::Loop
    } else {
        Edges::Pattern { frames: total }
    };
    let dither_seed = pattern.structure.seed as u64;
    let mastered = master::master_pattern(mix, edges, target, depth, dither_seed);
    if mastered.silent {
        warnings.push("the export is silent".to_owned());
    }
    for engine in overdue {
        warnings.push(format!(
            "the engine {engine:?} does not end when its gate goes to 0, so its voices are cut \
             off with a click; fade out in 5 ms with EnvGen.ar(Env.asr(0, 1, 0.005), gate, \
             doneAction: 2)"
        ));
    }
    for engine in limited {
        warnings.push(format!(
            "the engine {engine:?} still sounds {CAP_SECONDS} seconds after the release of a \
             voice, or after its start without a duration, so it is cut off then, as in the \
             stereo preview; end the voice with doneAction: 2 in the engine"
        ));
    }
    for (engine, has_duration) in endless {
        let fix = if has_duration {
            "shorten its duration or its release"
        } else {
            "set a duration"
        };
        warnings.push(format!(
            "a voice of the engine {engine:?} had not ended {CAP_SECONDS} seconds after the last \
             cycle, the longest that an export follows it, so it is faded out there; end the \
             voice with doneAction: 2 in the engine, or {fix}"
        ));
    }

    fs::create_dir_all(root.join(DIRECTORY)).map_err(|e| unwritable(e.to_string()))?;
    let bytes = wav::write_pcm(RATE, count, depth, &mastered.samples).map_err(unwritable)?;
    replace(&root.join(&path), &bytes).map_err(|e| unwritable(e.to_string()))?;

    let level = |level: f64| (level > 0.0).then(|| master::decibels(level));
    let peak = mastered.samples.iter().map(|x| x.unsigned_abs()).max();
    let peak = f64::from(peak.unwrap_or(0)) / f64::from(depth.full_scale());
    let bounced = Bounced {
        profile: bounce.profile,
        cycles: bounce.cycles,
        tail_wrap: bounce.tail_wrap,
        path: path.display().to_string(),
        duration: mastered.frames as f64 / f64::from(RATE),
        frames: mastered.frames,
        peak_dbfs: level(peak),
        rendered_peak_dbfs: level(rendered_peak),
        sc_version: installation.scsynth_version.clone(),
        pattern: check::inspect_pattern(&pattern.structure),
        warnings,
    };
    Ok((bounced, diagnostics))
}

/// The name of `file`, a path from the library root, as its directory lists
/// it. An exact match wins, so that of two files whose names differ only in
/// case, each keeps its own. A symbolic link is listed under its own name.
fn disk_name(root: &Path, file: &Path) -> Option<OsString> {
    let name = file.file_name()?;
    let dir = root.join(file.parent().unwrap_or(Path::new("")));
    let names: Vec<OsString> = fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.file_name()))
        .collect();
    if names.iter().any(|found| found == name) {
        return Some(name.to_owned());
    }
    let wanted = name.to_string_lossy().to_lowercase();
    names
        .into_iter()
        .find(|found| found.to_string_lossy().to_lowercase() == wanted)
}

/// Whether every engine of the pattern compiles and accepts its values.
fn check_engines(
    file: &str,
    evaluation: &Evaluation,
    pattern: &Pattern,
    build: &Build,
) -> Result<(), Error> {
    let tracks = pattern.structure.tracks.iter();
    let used: Vec<_> = tracks
        .filter_map(|track| Some(track.sound()?.engine.clone()))
        .collect();
    let mut problems = check::broken_engines(build, &used);
    problems.extend(check::check_pattern(file, evaluation, build));
    if problems.is_empty() {
        return Ok(());
    }
    let message = format!("could not export the pattern of {file}");
    let mut error = Error::new("export_failed", message);
    error.diagnostics = problems;
    Err(error)
}

fn frames(seconds: f64) -> usize {
    (seconds * f64::from(RATE)).round() as usize
}

fn seconds(frames: usize) -> f64 {
    frames as f64 / f64::from(RATE)
}

/// One voice of the bounce. All lengths are in frames.
struct Planned<'a> {
    event: &'a Event,
    /// Counted from 1.
    cycle: u64,
    /// Where it goes in the mix.
    start: usize,
    /// How long after its start it is cut off.
    cut: Option<usize>,
    /// Whether the cut is the limit of the stereo preview.
    is_limit: bool,
    /// How much of it is rendered.
    length: usize,
}

/// What a voice renders depends on nothing else, so equal ones render once.
type Key = (String, u32, Option<u64>, Option<usize>, usize);

impl Planned<'_> {
    fn key(&self) -> Key {
        let settings = format!("{} {:?}", self.event.engine, self.event.params());
        let release = self.event.duration.map(f64::to_bits);
        let seed = self.event.synth_seed(self.cycle);
        (settings, seed, release, self.cut, self.length)
    }
}

/// Every voice, in the order of their starts, with the cuts that the preview
/// for the profile makes.
fn plan(pattern: &Pattern, bounce: Bounce, total: usize, cap: usize) -> Vec<Planned<'_>> {
    let cycle_seconds = pattern.structure.cycle_seconds();
    let mut hits = Vec::new();
    for cycle in 0..u64::from(bounce.cycles) {
        for event in &pattern.events {
            let start = frames(cycle as f64 * cycle_seconds + event.time);
            hits.push(Planned {
                event,
                cycle: cycle + 1,
                start,
                cut: None,
                is_limit: false,
                length: 0,
            });
        }
    }
    // Where the next voice of each track starts, going backwards. In a loop,
    // the last one is followed by the first one of the next time round.
    let mut next = vec![None; pattern.structure.tracks.len()];
    if bounce.tail_wrap {
        for hit in hits.iter().rev() {
            next[hit.event.track] = Some(total + hit.start);
        }
    }
    for hit in hits.iter_mut().rev() {
        match bounce.profile {
            Profile::Digitakt1 => {
                let next = next[hit.event.track].replace(hit.start);
                hit.cut = next.map(|next| next - hit.start);
            }
            Profile::Stereo => {
                let release = hit.event.duration.unwrap_or(0.0);
                // Longer than any render, so a huge duration cannot overflow.
                hit.cut = Some(frames((release + CAP_SECONDS).min(2.0 * MAX_SECONDS)));
                hit.is_limit = true;
            }
        }
        let left = cap - hit.start;
        let freed = hit.cut.map(|cut| cut + CUT_ROOM);
        hit.cut = hit.cut.filter(|_| freed.is_some_and(|freed| freed <= left));
        hit.length = freed.map_or(left, |freed| freed.min(left));
    }
    hits
}

type Failure = (usize, String);

/// Renders each different voice of `hits`, several at a time. After a failure
/// no more are started, and the earliest voice that failed is named.
fn render_all(
    scsynth: &Path,
    build: &Build,
    hits: &[Planned],
) -> Result<HashMap<Key, Hit>, Failure> {
    let mut seen = BTreeSet::new();
    let jobs: Vec<_> = (0..hits.len())
        .filter(|index| seen.insert(hits[*index].key()))
        .collect();
    let render = |index: usize| -> Result<Hit, String> {
        let hit = &hits[index];
        let engine = &*hit.event.engine;
        let synthdef = build
            .engines
            .iter()
            .find(|found| found.name == engine)
            .and_then(|found| found.synthdef.as_deref())
            .ok_or_else(|| format!("the engine {engine:?} was not compiled"))?;
        let params = hit.event.params();
        let voice = Voice {
            engine,
            synthdef,
            params: &params,
            seed: hit.event.synth_seed(hit.cycle),
            release: hit.event.duration,
            length: seconds(hit.length),
        };
        let mut rendered = render::render_hit(scsynth, &voice, hit.cut.map(seconds))?;
        // Silence after a voice has ended adds nothing to the mix.
        let last = rendered.samples.iter().rposition(|x| *x != 0.0);
        let frames = last.map_or(0, |last| last / usize::from(CHANNELS) + 1);
        rendered.samples.truncate(frames * usize::from(CHANNELS));
        rendered.samples.shrink_to_fit();
        Ok(rendered)
    };

    let done = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    std::thread::scope(|scope| {
        for _ in 0..threads.min(jobs.len()) {
            scope.spawn(|| {
                while let Some(&index) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let result = render(index);
                    // One failure ends the export, so the rest need not run.
                    if result.is_err() {
                        next.store(jobs.len(), Ordering::Relaxed);
                    }
                    if let Ok(mut done) = done.lock() {
                        done.push((index, result));
                    }
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(|e| e.into_inner());
    done.sort_by_key(|(index, _)| *index);
    done.into_iter()
        .map(|(index, result)| match result {
            Ok(voice) => Ok((hits[index].key(), voice)),
            Err(message) => Err((index, message)),
        })
        .collect()
}

/// The failure of one hit, at the call that made its sound.
fn failure(
    file: &str,
    evaluation: &Evaluation,
    pattern: &Pattern,
    hit: &Planned,
    message: &str,
) -> Error {
    let (track, step) = (hit.event.track + 1, hit.event.step + 1);
    let diagnostic = Diagnostic::error(format!("track {track}, step {step}: {message}"));
    let sound = pattern.structure.tracks[hit.event.track].sound();
    let diagnostic = match sound.and_then(|sound| sound.origin.as_ref()) {
        Some(origin) => diagnostic
            .in_file(&*origin.file)
            .at_line(evaluation.line(origin, "sound")),
        None => diagnostic.in_file(file),
    };
    let file = format!("{}/{}.scd", engines::DIRECTORY, hit.event.engine);
    Error::new(
        "export_failed",
        format!("could not render a hit of {file}, so no pattern was written"),
    )
    .with_diagnostic(diagnostic)
}
