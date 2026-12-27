//! Exporting sounds with the installed SuperCollider. Everything is rendered
//! offline with `scsynth -N`, so nothing makes sound.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use aion_engine::diagnostic::Diagnostic;
use aion_engine::export::{Exported, ExportedSound, Profile, export};
use aion_engine::report::Error;
use aion_engine::supercollider::{SearchEnv, resolve};
use aion_engine::wav::read_float;
use tempfile::TempDir;

/// Ends by itself. `right` is the level of the right channel.
const HIT: &str = r#"SynthDef(\hit, { |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1,
	freq = 440, noise = 0, right = 1, decay = 0.2|
	var sig;
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	sig = SinOsc.ar(freq) + (WhiteNoise.ar * noise);
	sig = sig * EnvGen.ar(Env.perc(0.001, decay), doneAction: 2);
	sig = sig * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2);
	Out.ar(out, sig * amp * [1, right]);
}, metadata: (specs: (
	amp: [0, 8], freq: [20, 20000, \exp], noise: [0, 1], right: [-1, 1], decay: [0.01, 5]
)))
"#;

/// Sounds at an even level until the gate goes to 0.
const HELD: &str = r#"SynthDef(\held, { |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1, release = 0.005|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, SinOsc.ar(440, 0, amp * EnvGen.ar(Env.asr(0, 1, release, 0), gate, doneAction: 2)) ! 2);
}, metadata: (specs: (release: [0, 60])))
"#;

/// Divides by `by`, half a second in.
const DIVIDED: &str = r#"SynthDef(\divided, { |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1, top = 1, by = 1|
	var late = Line.ar(1, 0, 0.5) <= 0;
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, Select.ar(late, [SinOsc.ar(440), DC.ar(top) / K2A.ar(by)]) * amp
		* EnvGen.ar(Env.perc(0, 1), doneAction: 2) ! 2);
}, metadata: (specs: (top: [0, 1], by: [0, 1])))
"#;

/// Plays `unit` and never ends.
fn endless(name: &str, unit: &str) -> String {
    format!(
        r#"SynthDef(\{name}, {{ |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, {unit} * amp ! 2);
}})
"#
    )
}

const RATE: f64 = 48000.0;

fn library(js: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    fs::create_dir(dir.path().join("engines")).unwrap();
    write("aion.json", r#"{"sc_version": "3.14.1"}"#);
    write("engines/hit.scd", HIT);
    write("engines/held.scd", HELD);
    write("engines/divided.scd", DIVIDED);
    write("main.js", js);
    dir
}

type Outcome = Result<(Exported, Vec<Diagnostic>), Error>;

fn try_export(root: &Path, name: Option<&str>, profile: Profile) -> Outcome {
    let env = SearchEnv::from_process();
    export(root, &env, Path::new("main.js"), name, profile)
}

/// Exports everything, which must work.
#[track_caller]
fn export_all(root: &Path, profile: Profile) -> Vec<ExportedSound> {
    let (exported, diagnostics) = try_export(root, None, profile).unwrap();
    assert_eq!(exported.failed, [""; 0], "{diagnostics:?}");
    exported.sounds
}

/// The only sound of `js`, and its WAV.
#[track_caller]
fn export_one(js: &str, profile: Profile) -> (ExportedSound, Wav) {
    let dir = library(js);
    let mut sounds = export_all(dir.path(), profile);
    assert_eq!(sounds.len(), 1);
    let sound = sounds.remove(0);
    let wav = Wav::read(dir.path(), &sound.name);
    assert_eq!(sound.duration, wav.seconds());
    (sound, wav)
}

fn bytes(root: &Path, name: &str) -> Vec<u8> {
    fs::read(root.join(format!("exports/{name}.wav"))).unwrap()
}

/// The names of everything in `exports/`.
fn files(root: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(root.join("exports"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

struct Wav {
    channels: u16,
    rate: u32,
    bits: u16,
    /// Interleaved, where 1.0 is full scale.
    samples: Vec<f64>,
}

impl Wav {
    /// Reads the plain 44-byte header that exports have.
    fn read(root: &Path, name: &str) -> Self {
        let wav = bytes(root, name);
        let short = |at: usize| u16::from_le_bytes([wav[at], wav[at + 1]]);
        let long = |at: usize| u32::from_le_bytes(wav[at..at + 4].try_into().unwrap());
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(long(4) as usize, wav.len() - 8);
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!((long(16), short(20)), (16, 1));
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(long(40) as usize, wav.len() - 44);
        let bits = short(34);
        let width = usize::from(bits / 8);
        let samples = wav[44..].chunks_exact(width).map(|sample| {
            // Fills the top of 32 bits, so that the sign is right.
            let mut whole = [0; 4];
            whole[4 - width..].copy_from_slice(sample);
            f64::from(i32::from_le_bytes(whole)) / 2f64.powi(31)
        });
        Self {
            channels: short(22),
            rate: long(24),
            bits,
            samples: samples.collect(),
        }
    }

    fn format(&self) -> (u16, u32, u16) {
        (self.channels, self.rate, self.bits)
    }

    fn seconds(&self) -> f64 {
        self.samples.len() as f64 / f64::from(self.channels) / RATE
    }

    fn peak(&self) -> f64 {
        self.peak_between(0.0, self.seconds())
    }

    fn peak_between(&self, from: f64, to: f64) -> f64 {
        let at = |seconds: f64| (seconds * RATE).round() as usize * usize::from(self.channels);
        let part = &self.samples[at(from)..at(to)];
        part.iter().fold(0.0, |peak, x| peak.max(x.abs()))
    }
}

fn dbfs(level: f64) -> f64 {
    20.0 * level.log10()
}

#[track_caller]
fn assert_near(value: f64, expected: f64, tolerance: f64) {
    assert!(
        (value - expected).abs() <= tolerance,
        "{value}, not {expected}"
    );
}

#[test]
fn exports_repeat_exactly_in_the_format_of_the_profile() {
    let js = r#"export const kick = sound("hit", { noise: 0.5 }, { seed: 4 })"#;
    for (profile, format) in [
        (Profile::Digitakt1, (1, 48000, 16)),
        (Profile::Stereo, (2, 48000, 24)),
    ] {
        let (first, second) = (library(js), library(js));
        let sounds = export_all(first.path(), profile);
        let wav = Wav::read(first.path(), "kick");
        assert_eq!(wav.format(), format);
        assert_near(dbfs(wav.peak()), -0.5, 0.01);
        assert_eq!(sounds[0].peak_dbfs, Some(dbfs(wav.peak())));
        assert_eq!(sounds[0].warnings, [""; 0]);
        assert_eq!(sounds[0].path, "exports/kick.wav");
        assert_eq!(sounds[0].sc_version, "3.14.1");

        let before = bytes(first.path(), "kick");
        export_all(first.path(), profile);
        assert_eq!(bytes(first.path(), "kick"), before);
        export_all(second.path(), profile);
        assert_eq!(bytes(second.path(), "kick"), before);
        assert_eq!(files(first.path()), ["kick.wav"]);
    }
}

#[test]
fn the_render_is_offline_with_two_float_channels() {
    let dir = library(r#"export const kick = sound("hit")"#);
    let scsynth = resolve(None, &SearchEnv::from_process()).unwrap().scsynth;
    // Runs the real one, and keeps what the exporter deletes.
    let kept = tempfile::tempdir().unwrap();
    let script = format!(
        "#!/bin/sh\n'{}' \"$@\" || exit\n\
         [ \"$1\" = -N ] || exit 0\n\
         cp raw.wav '{kept}/' && echo \"$@\" > '{kept}/args'\n",
        scsynth.display(),
        kept = kept.path().display(),
    );
    let wrapper = kept.path().join("scsynth");
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let env = SearchEnv {
        sc_dir: Some(kept.path().to_owned()),
        ..SearchEnv::from_process()
    };
    let file = Path::new("main.js");
    export(dir.path(), &env, file, None, Profile::Digitakt1).unwrap();

    let args = fs::read_to_string(kept.path().join("args")).unwrap();
    let expected = "-N score.osc _ raw.wav 48000 WAV float -o 2";
    assert!(args.starts_with(expected), "{args}");
    let raw = read_float(&fs::read(kept.path().join("raw.wav")).unwrap()).unwrap();
    assert_eq!((raw.channels, raw.rate), (2, 48000));
}

#[test]
fn a_sound_above_full_scale_is_not_clipped() {
    let js = |amp: f64| format!(r#"export const a = sound("hit", {{ amp: {amp} }})"#);
    let (loud, loud_wav) = export_one(&js(4.0), Profile::Digitakt1);
    let (quiet, quiet_wav) = export_one(&js(0.25), Profile::Digitakt1);
    assert!(loud.rendered_peak_dbfs.unwrap() > 11.0);
    assert!(quiet.rendered_peak_dbfs.unwrap() < -12.0);
    assert_eq!(loud_wav.samples.len(), quiet_wav.samples.len());
    // Clipping would change the shape. Rounding differs by a step at most.
    for (loud, quiet) in loud_wav.samples.iter().zip(&quiet_wav.samples) {
        assert_near(*loud, *quiet, 1.01 / 32768.0);
    }
}

#[test]
fn a_silent_sound_is_exported() {
    let js = r#"export const a = sound("hit", { amp: 0 })"#;
    for profile in [Profile::Digitakt1, Profile::Stereo] {
        let (sound, wav) = export_one(js, profile);
        assert!(!wav.samples.is_empty());
        assert_eq!(wav.peak(), 0.0);
        assert_eq!((sound.peak_dbfs, sound.rendered_peak_dbfs), (None, None));
        assert_eq!(sound.warnings, ["the export is silent"]);
    }
}

#[test]
fn nan_and_infinity_fail_without_a_file() {
    let dir = library(
        r#"export const nan = sound("divided", { top: 0, by: 0 })
export const inf = sound("divided", { top: 1, by: 0 })
export const fine = sound("divided")
"#,
    );
    let (exported, diagnostics) = try_export(dir.path(), None, Profile::Digitakt1).unwrap();
    assert_eq!(exported.failed, ["inf", "nan"]);
    assert_eq!(exported.sounds.len(), 1);
    assert_eq!(files(dir.path()), ["fine.wav"]);
    let [inf, nan] = &diagnostics[..] else {
        panic!("{diagnostics:?}");
    };
    assert_eq!((nan.file.as_deref(), nan.line), (Some("main.js"), Some(1)));
    assert!(nan.message.contains("NaN at 0.5"), "{nan}");
    assert_eq!(inf.line, Some(2));
    assert!(inf.message.contains("inf at 0.5"), "{inf}");
}

#[test]
fn a_failure_keeps_the_earlier_export() {
    let dir = library(r#"export const a = sound("divided")"#);
    export_all(dir.path(), Profile::Digitakt1);
    let before = bytes(dir.path(), "a");
    let broken = r#"export const a = sound("divided", { by: 0 })"#;
    fs::write(dir.path().join("main.js"), broken).unwrap();
    let (exported, _) = try_export(dir.path(), None, Profile::Digitakt1).unwrap();
    assert_eq!(exported.failed, ["a"]);
    assert_eq!(files(dir.path()), ["a.wav"]);
    assert_eq!(bytes(dir.path(), "a"), before);
}

#[test]
fn a_name_that_differs_only_in_case_keeps_the_earlier_export() {
    let dir = library(r#"export const hit = sound("hit")"#);
    export_all(dir.path(), Profile::Digitakt1);
    let before = bytes(dir.path(), "hit");

    let renamed = r#"export const Hit = sound("hit", { freq: 100 })
export const other = sound("hit")
"#;
    fs::write(dir.path().join("main.js"), renamed).unwrap();
    let (exported, diagnostics) = try_export(dir.path(), None, Profile::Digitakt1).unwrap();
    assert_eq!(exported.failed, ["Hit"]);
    assert_eq!(exported.sounds.len(), 1);
    let [diagnostic] = &diagnostics[..] else {
        panic!("{diagnostics:?}");
    };
    assert_eq!(diagnostic.line, Some(1));
    assert!(
        diagnostic
            .message
            .starts_with("Hit: exports/hit.wav exists"),
        "{diagnostic}"
    );
    assert!(
        diagnostic
            .message
            .ends_with("rename the sound, or delete the file"),
        "{diagnostic}"
    );
    assert_eq!(files(dir.path()), ["hit.wav", "other.wav"]);
    assert_eq!(bytes(dir.path(), "hit"), before);
}

#[test]
fn the_same_name_replaces_the_earlier_export() {
    let dir = library(r#"export const hit = sound("hit")"#);
    export_all(dir.path(), Profile::Digitakt1);
    let before = bytes(dir.path(), "hit");
    let changed = r#"export const hit = sound("hit", { freq: 100 })"#;
    fs::write(dir.path().join("main.js"), changed).unwrap();
    export_all(dir.path(), Profile::Digitakt1);
    assert_eq!(files(dir.path()), ["hit.wav"]);
    assert_ne!(bytes(dir.path(), "hit"), before);
}

#[test]
fn a_batch_sound_exports_the_same_alone() {
    let js = r#"export const kicks = [200, 300, 400].map((freq) =>
  sound("hit", { freq, noise: 0.2 }, { seed: freq }))
export const other = sound("hit")
"#;
    let batch = library(js);
    let (exported, _) = try_export(batch.path(), Some("kicks"), Profile::Digitakt1).unwrap();
    let names: Vec<_> = exported.sounds.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["kicks-1", "kicks-2", "kicks-3"]);
    assert_eq!(
        files(batch.path()),
        ["kicks-1.wav", "kicks-2.wav", "kicks-3.wav"]
    );
    assert_eq!(exported.sounds[2].params["freq"], 400.0);
    assert_eq!(exported.sounds[2].seed, 400);

    let alone = library(js);
    let (exported, _) = try_export(alone.path(), Some("kicks-3"), Profile::Digitakt1).unwrap();
    assert_eq!(exported.sounds.len(), 1);
    assert_eq!(files(alone.path()), ["kicks-3.wav"]);
    assert_eq!(
        bytes(alone.path(), "kicks-3"),
        bytes(batch.path(), "kicks-3")
    );
    assert_ne!(
        bytes(batch.path(), "kicks-2"),
        bytes(batch.path(), "kicks-3")
    );

    export_all(alone.path(), Profile::Digitakt1);
    assert_eq!(files(alone.path()).len(), 4);
}

#[test]
fn the_seed_changes_the_noise() {
    let dir =
        library(r#"export const a = [1, 2].map((seed) => sound("hit", { noise: 1 }, { seed }))"#);
    export_all(dir.path(), Profile::Digitakt1);
    assert_ne!(bytes(dir.path(), "a-1"), bytes(dir.path(), "a-2"));
}

#[test]
fn channels_that_cancel_out_give_a_warning_in_mono() {
    let js = |right: f64| format!(r#"export const a = sound("hit", {{ right: {right} }})"#);
    for right in [-1.0, -0.8] {
        let (sound, _) = export_one(&js(right), Profile::Digitakt1);
        assert!(sound.warnings[0].contains("phase loss"), "{sound:?}");
        assert_eq!(sound.warnings.len(), if right == -1.0 { 2 } else { 1 });
        let (sound, wav) = export_one(&js(right), Profile::Stereo);
        assert_eq!(sound.warnings, [""; 0]);
        assert_near(wav.samples[2001] / wav.samples[2000], right, 0.001);
    }
    // One side silent loses 3 dB, but nothing cancels out.
    for right in [0.0, 1.0] {
        let (sound, _) = export_one(&js(right), Profile::Digitakt1);
        assert_eq!(sound.warnings, [""; 0]);
    }
}

#[test]
fn a_sound_that_never_ends_stops_at_the_cap() {
    let (sound, wav) = export_one(r#"export const a = sound("held")"#, Profile::Digitakt1);
    assert_near(wav.seconds(), 10.0, 0.001);
    assert_near(wav.peak_between(9.9, 9.99), wav.peak(), 0.001);
    assert_eq!(sound.warnings.len(), 1);
    assert!(
        sound.warnings[0].contains("10 seconds after its start"),
        "{sound:?}"
    );
}

/// `scsynth` 3.14.1 crashes if one of these units still runs when it quits.
#[test]
fn units_that_still_run_at_the_cap_do_not_crash_the_export() {
    let dir = library(
        r#"export const limited = sound("limited", {}, { duration: 0.5 })
export const delayed = sound("delayed", {}, { duration: 0.5 })
"#,
    );
    for (name, unit) in [
        ("limited", "Limiter.ar(SinOsc.ar(440, 0, 0.5), 0.9)"),
        ("delayed", "DelayN.ar(SinOsc.ar(440), 0.1, 0.1)"),
    ] {
        let path = dir.path().join(format!("engines/{name}.scd"));
        fs::write(path, endless(name, unit)).unwrap();
    }
    let sounds = export_all(dir.path(), Profile::Digitakt1);
    assert_eq!(sounds.len(), 2);
    for sound in sounds {
        // The voice is freed only after the last frame and the last look at it.
        let wav = Wav::read(dir.path(), &sound.name);
        assert_near(wav.seconds(), 10.5, 0.001);
        assert_near(wav.peak_between(10.4, 10.49), wav.peak(), 0.001);
        assert_eq!(sound.warnings.len(), 1);
        assert!(
            sound.warnings[0].contains("was cut off 10 seconds after its release"),
            "{sound:?}"
        );
    }
}

/// It takes 64 MB, far more than the 8 MB that `scsynth` has by default.
#[test]
fn a_sound_with_a_200_second_delay_is_exported() {
    let dir = library(r#"export const a = sound("long", {}, { duration: 0.5 })"#);
    let long = endless("long", "CombN.ar(SinOsc.ar(440), 200, 200, 1)");
    fs::write(dir.path().join("engines/long.scd"), long).unwrap();
    export_all(dir.path(), Profile::Digitakt1);
    assert_eq!(files(dir.path()), ["a.wav"]);
}

/// It takes 512 MB.
#[test]
fn a_delay_that_does_not_fit_in_memory_is_reported_as_that() {
    let dir = library(r#"export const a = sound("huge")"#);
    let huge = endless("huge", "DelayN.ar(SinOsc.ar(440), 2000, 0.1)");
    fs::write(dir.path().join("engines/huge.scd"), huge).unwrap();
    let (exported, diagnostics) = try_export(dir.path(), None, Profile::Digitakt1).unwrap();
    assert_eq!(exported.failed, ["a"]);
    assert_eq!(diagnostics.len(), 1);
    let message = &diagnostics[0].message;
    assert!(message.contains("DelayN_Ctor: alloc failed"), "{message}");
    assert!(!message.contains("crashed"), "{message}");
}

#[test]
fn a_release_longer_than_the_cap_is_cut() {
    let js = r#"export const a = sound("held", { release: 60 }, { duration: 1 })"#;
    let (sound, wav) = export_one(js, Profile::Digitakt1);
    assert_near(wav.seconds(), 11.0, 0.001);
    assert_eq!(sound.warnings.len(), 1);
    assert!(
        sound.warnings[0].contains("10 seconds after its release"),
        "{sound:?}"
    );
}

#[test]
fn a_duration_releases_the_sound_then() {
    let js = r#"export const a = sound("held", {}, { duration: 0.5 })"#;
    let (sound, wav) = export_one(js, Profile::Digitakt1);
    assert_eq!(sound.warnings, [""; 0]);
    assert_near(wav.peak_between(0.48, 0.499), wav.peak(), 0.001);
    // 5 ms of release and 5 ms of fade, and `scsynth` acts on whole blocks.
    assert!((0.505..0.513).contains(&wav.seconds()), "{}", wav.seconds());
    assert!(wav.peak_between(0.508, wav.seconds()) < 0.002);

    // Ended before its release.
    let js = r#"export const a = sound("hit", { decay: 0.1 }, { duration: 2 })"#;
    let (sound, wav) = export_one(js, Profile::Digitakt1);
    assert_eq!(sound.warnings, [""; 0]);
    assert!(wav.seconds() < 0.2, "{}", wav.seconds());
}

#[test]
fn a_long_duration_is_exported_in_full() {
    let js = r#"export const a = sound("held", { release: 2 }, { duration: 12 })"#;
    let (sound, wav) = export_one(js, Profile::Digitakt1);
    assert_eq!(sound.warnings, [""; 0]);
    assert_near(wav.peak_between(11.9, 12.0), wav.peak(), 0.001);
    // The release is a straight line down, so it is at half after a second and
    // reaches -60 dBFS 2 ms before its end.
    assert_near(wav.peak_between(12.99, 13.01), wav.peak() / 2.0, 0.01);
    assert_near(wav.seconds(), 14.0, 0.01);
}

#[test]
fn sounds_that_break_a_rule_fail_alone() {
    let dir = library(
        r#"export const a = sound("hit", { freq: 5 })
export const b = sound("missing")
export const c = sound("broken")
export const d = sound("hit", {}, { duration: 10000 })
export const same = sound("hit")
export const Same = sound("hit", { freq: 100 })
"#,
    );
    fs::write(dir.path().join("engines/broken.scd"), "SynthDef(\n").unwrap();
    let (exported, diagnostics) = try_export(dir.path(), None, Profile::Digitakt1).unwrap();
    assert_eq!(exported.sounds.len(), 1);
    assert_eq!(files(dir.path()).len(), 1);
    assert_eq!(exported.failed, ["a", "b", "c", "d", "same"]);
    let text: Vec<_> = diagnostics.iter().map(ToString::to_string).collect();
    for (found, expected) in text.iter().zip([
        "main.js:1: error: a: freq is 5, outside the range",
        "main.js:2: error: b: there is no engine",
        "main.js:3: error: c: the engine \"broken\" does not compile",
        "engines/broken.scd:",
        "main.js:4: error: d: duration is 10000 seconds",
        "main.js:5: error: same: another sound's name differs only in",
    ]) {
        assert!(found.starts_with(expected), "{found}");
    }
    assert_eq!(text.len(), 6);
    // The broken engine does not matter to a sound that does not use it.
    let (_, diagnostics) = try_export(dir.path(), Some("Same"), Profile::Digitakt1).unwrap();
    assert_eq!(diagnostics, []);
}

#[test]
fn an_unknown_name_lists_what_there_is() {
    let dir = library(
        r#"export const a = sound("hit")
export const b = [sound("hit")]
export const none = []
"#,
    );
    let code = |name: &str| {
        let error = try_export(dir.path(), Some(name), Profile::Digitakt1).unwrap_err();
        (error.code, error.message)
    };
    let (found, message) = code("b-2");
    assert_eq!(found, "sound_not_found");
    assert!(message.contains("it has a, b (a batch of 1)"), "{message}");
    assert_eq!(code("none").0, "no_sounds");
    assert!(!dir.path().join("exports").exists());
}

#[test]
fn headroom_sets_the_peak_and_must_not_clip() {
    let dir = library(r#"export const a = sound("hit")"#);
    let configure = |headroom: &str| {
        let text = format!(r#"{{"sc_version": "3.14.1", "headroom_dbfs": {headroom}}}"#);
        fs::write(dir.path().join("aion.json"), text).unwrap();
    };
    for headroom in ["0.5", "3", "-200"] {
        configure(headroom);
        let error = try_export(dir.path(), None, Profile::Digitakt1).unwrap_err();
        assert_eq!(error.code, "config_invalid");
        assert_eq!(error.diagnostics[0].file.as_deref(), Some("aion.json"));
        let hint = format!("did you mean -{headroom}?");
        assert_eq!(error.message.contains(&hint), !headroom.starts_with('-'));
    }
    assert!(!dir.path().join("exports").exists());
    for (headroom, expected) in [("-6", -6.0), ("0", 0.0)] {
        configure(headroom);
        export_all(dir.path(), Profile::Digitakt1);
        assert_near(dbfs(Wav::read(dir.path(), "a").peak()), expected, 0.01);
    }
}

#[test]
fn unicode_aliases_cannot_replace_an_export_or_share_a_batch() {
    let dir = library("");
    let exports = dir.path().join("exports");
    fs::create_dir(&exports).unwrap();
    let mut js = String::new();
    let mut expected = Vec::new();
    for (first, second) in [
        ("ς", "σ"),
        ("e\u{301}", "é"),
        ("ss", "ß"),
        ("s", "ſ"),
        ("fi", "ﬁ"),
    ] {
        let existing = exports.join(format!("{first}.wav"));
        fs::write(&existing, b"original").unwrap();
        if !exports.join(format!("{second}.wav")).exists() {
            // This volume distinguishes the two spellings.
            continue;
        }
        js.push_str(&format!("export const {second} = sound('hit')\n"));
        js.push_str(&format!("export const batch{first} = sound('hit')\n"));
        js.push_str(&format!("export const batch{second} = sound('hit')\n"));
        expected.push((existing, second));
    }
    if expected.is_empty() {
        return;
    }
    fs::write(dir.path().join("main.js"), js).unwrap();
    let (result, diagnostics) = try_export(dir.path(), None, Profile::Digitakt1).unwrap();
    assert_eq!(result.sounds.len(), expected.len(), "{diagnostics:?}");
    for (existing, second) in expected {
        assert_eq!(fs::read(existing).unwrap(), b"original");
        assert!(result.failed.contains(&second.to_owned()));
        let alias = format!("batch{second}");
        assert!(result.failed.contains(&alias));
        assert!(
            diagnostics
                .iter()
                .any(|d| d.message.starts_with(&format!("{alias}: another sound")))
        );
    }
}
