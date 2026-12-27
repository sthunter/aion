//! `aion export --pattern` with the installed SuperCollider. Exports are
//! rendered offline. The one test that also plays live does so muted, see
//! [`common`].

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use aion_engine::diagnostic::Diagnostic;
use aion_engine::export::{Bounce, Bounced, Profile, export_pattern};
use aion_engine::js;
use aion_engine::live::Preview;
use aion_engine::play::Reason;
use aion_engine::report::Error;
use aion_engine::supercollider::SearchEnv;
use aion_engine::wav;
use common::{CONFIG, RATE, Session, request, unpack};
use tempfile::TempDir;

/// A constant `amp` for exactly `frames` frames, unless its gate goes to 0.
const BEEP: &str = r#"SynthDef(\beep, { |out = 0, amp = 0.1, seed = 0, voice = 0, gate = 1, frames = 4800|
	var sig = DC.ar(amp) * (Sweep.ar(0, SampleRate.ir) < (frames - 0.5));
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Line.kr(0, 1, (frames + 128) / SampleRate.ir, doneAction: 2);
	Out.ar(out, sig * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2) ! 2);
}, metadata: (specs: (amp: [0, 1], frames: [1, 2000000])))
"#;

/// Noise that ends by itself.
const NOISE: &str = r#"SynthDef(\noise, { |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, WhiteNoise.ar(amp) * EnvGen.ar(Env.perc(0, 0.05), doneAction: 2) ! 2);
})
"#;

/// Never ends, and its limiter must not crash `scsynth` at the end.
const DRONE: &str = r#"SynthDef(\drone, { |out = 0, amp = 0.3, seed = 0, voice = 0, gate = 1|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, Limiter.ar(SinOsc.ar(440, 0, amp), 0.9) * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2) ! 2);
})
"#;

/// Frees its group when it ends.
const GROUPED: &str = r#"SynthDef(\grouped, { |out = 0, amp = 0.3, seed = 0, voice = 0, gate = 1|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, SinOsc.ar(440, 0, amp) * EnvGen.ar(Env.perc(0.001, 0.05), doneAction: 14) ! 2);
})
"#;

fn pattern_library(js: &str) -> TempDir {
    let dir = common::library(js);
    fs::write(
        dir.path().join("aion.json"),
        CONFIG.replace(r#", "sc_path": "stand-ins""#, ""),
    )
    .unwrap();
    for (name, source) in [
        ("beep", BEEP),
        ("noise", NOISE),
        ("drone", DRONE),
        ("grouped", GROUPED),
    ] {
        fs::write(dir.path().join(format!("engines/{name}.scd")), source).unwrap();
    }
    dir
}

const ONCE: Bounce = Bounce {
    cycles: 1,
    tail_wrap: false,
    profile: Profile::Digitakt1,
};
const TWICE: Bounce = Bounce { cycles: 2, ..ONCE };
const WRAPPED: Bounce = Bounce {
    tail_wrap: true,
    ..ONCE
};
const STEREO: Bounce = Bounce {
    profile: Profile::Stereo,
    ..ONCE
};

type Outcome = Result<(Bounced, Vec<Diagnostic>), Error>;

fn try_bounce(root: &Path, bounce: Bounce) -> Outcome {
    let env = SearchEnv::from_process();
    export_pattern(root, &env, Path::new("main.js"), bounce)
}

/// The first channel of a bounce, where 1.0 is full scale, with its report.
#[track_caller]
fn bounce(root: &Path, how: Bounce) -> (Bounced, Vec<f32>) {
    let (bounced, diagnostics) = try_bounce(root, how).unwrap();
    assert_eq!(diagnostics, []);
    assert_eq!(bounced.path, "exports/main-pattern.wav");
    let wav = wav::read(&fs::read(root.join(&bounced.path)).unwrap()).unwrap();
    let (channels, bits) = match how.profile {
        Profile::Digitakt1 => (1, 16),
        Profile::Stereo => (2, 24),
    };
    assert_eq!(
        (wav.channels, wav.rate, wav.encoding.bits()),
        (channels, 48000, bits)
    );
    let samples: Vec<_> = wav
        .samples
        .iter()
        .step_by(channels.into())
        .copied()
        .collect();
    assert_eq!(samples.len(), bounced.frames);
    assert_eq!(bounced.duration, bounced.frames as f64 / RATE as f64);
    (bounced, samples)
}

/// Dither alone stays far below this.
const QUIET: f32 = 0.001;

/// The stretches that are louder than the dither, as start and end.
fn sounding(samples: &[f32]) -> Vec<(usize, usize)> {
    let mut found: Vec<(usize, usize)> = Vec::new();
    for (at, sample) in samples.iter().enumerate() {
        if sample.abs() > QUIET {
            match found.last_mut() {
                Some((_, end)) if *end == at => *end += 1,
                _ => found.push((at, at + 1)),
            }
        }
    }
    found
}

/// How many voices of the same level sound at `at`, given a frame where only
/// one does.
#[track_caller]
fn voices(samples: &[f32], at: usize, one: usize) -> u32 {
    let count = samples[at] / samples[one];
    assert!((count - count.round()).abs() < 0.01, "{at}: {count}");
    count.round() as u32
}

#[test]
fn lengths_and_hits_are_exact_to_the_frame() {
    // 137 bpm and swing put hits and bar lines between frames.
    let js = |frames: u32| {
        format!(
            "const beep = sound('beep', {{ frames: {frames} }})
            export default pattern({{ bpm: 137, swing: 63 }}, [beep.play('x... .... .... ...x')])"
        )
    };
    let cycle = 16.0 * 15.0 / 137.0;
    let swung = 15.0 / 137.0 * (15.0 + 13.0 / 50.0);
    let frame = |seconds: f64| (seconds * RATE as f64).round() as usize;

    // Everything ends within the cycles, which set the length.
    let dir = pattern_library(&js(480));
    for (how, cycles) in [(ONCE, 1), (TWICE, 2), (WRAPPED, 1)] {
        let (bounced, samples) = bounce(dir.path(), how);
        assert_eq!(bounced.frames, frame(f64::from(cycles) * cycle), "{how:?}");
        assert_eq!(bounced.warnings, [""; 0]);
        let expected: Vec<_> = (0..cycles)
            .flat_map(|n| {
                let start = f64::from(n) * cycle;
                [frame(start), frame(start + swung)]
            })
            .map(|start| (start, start + 480))
            .collect();
        let found = sounding(&samples);
        assert_eq!(found.len(), expected.len(), "{found:?}");
        for ((start, end), (expected_start, expected_end)) in found.into_iter().zip(expected) {
            // The first sample of the engine's envelope is 0.
            assert!(
                (expected_start..=expected_start + 1).contains(&start),
                "{how:?}: {start}"
            );
            assert_eq!(end, expected_end, "{how:?}");
        }
    }

    // The last hit rings on past the cycles: its frames and a 5 ms fade follow.
    let dir = pattern_library(&js(20_000));
    let (bounced, _) = bounce(dir.path(), ONCE);
    assert_eq!(bounced.frames, frame(swung) + 20_000 + 240);
    let (bounced, _) = bounce(dir.path(), TWICE);
    assert_eq!(bounced.frames, frame(cycle + swung) + 20_000 + 240);
    let (bounced, _) = bounce(dir.path(), WRAPPED);
    assert_eq!(bounced.frames, frame(cycle));
    let twice_wrapped = Bounce {
        cycles: 2,
        ..WRAPPED
    };
    let (bounced, _) = bounce(dir.path(), twice_wrapped);
    assert_eq!(bounced.frames, frame(2.0 * cycle));
}

#[test]
fn a_wrapped_tail_is_added_to_the_start_without_fades() {
    // A cycle of 24000 frames, with one hit at 21000.
    let js = |frames: u32| {
        format!(
            "const beep = sound('beep', {{ frames: {frames} }})
            export default pattern({{ bpm: 480 }}, [beep.play('.... .... .... ..x.')])"
        )
    };
    let how = Bounce {
        tail_wrap: true,
        ..STEREO
    };
    let dir = pattern_library(&js(6000));
    let (bounced, samples) = bounce(dir.path(), how);
    assert_eq!(bounced.frames, 24_000);
    assert_eq!(sounding(&samples), [(0, 3000), (21_001, 24_000)]);
    // At full level right up to both edges.
    for at in [0, 1, 2999, 21_001, 23_999] {
        assert_eq!(voices(&samples, at, 100), 1);
    }

    // Longer than two cycles, so it goes round twice and more.
    let dir = pattern_library(&js(60_000));
    let (bounced, samples) = bounce(dir.path(), how);
    assert_eq!(bounced.frames, 24_000);
    // Two voices between the frames 9000 and 21000, three everywhere else.
    let third = samples[100] / 3.0;
    for (at, count) in [(0, 3), (8999, 3), (9000, 2), (20_999, 2), (21_100, 3)] {
        assert!((samples[at] / third - count as f32).abs() < 0.01, "{at}");
    }
}

#[test]
fn only_the_digitakt_profile_cuts_the_last_voice_of_a_track() {
    // Two hits of one track, at 0 and 12000 in a cycle of 24000 frames.
    let dir = pattern_library(
        "const beep = sound('beep', { frames: 36000 })
        export default pattern({ bpm: 480 }, [beep.play('x... .... x... ....')])",
    );
    let (bounced, samples) = bounce(dir.path(), ONCE);
    assert_eq!(bounced.warnings, [""; 0]);
    assert_eq!(bounced.frames, 12_000 + 36_000 + 240);
    for at in [100, 11_999, 12_300, 30_000, 47_999] {
        assert_eq!(voices(&samples, at, 100), 1, "{at}");
    }
    let (_, samples) = bounce(dir.path(), STEREO);
    assert_eq!(voices(&samples, 11_999, 100), 1);
    assert_eq!(voices(&samples, 12_300, 100), 2);
    assert_eq!(voices(&samples, 35_999, 100), 2);
    assert_eq!(voices(&samples, 36_000, 100), 1);

    // In a loop, the first hit cuts off the last one of the time round before.
    let (_, samples) = bounce(dir.path(), WRAPPED);
    for at in [300, 11_999, 12_300, 23_999] {
        assert_eq!(voices(&samples, at, 6000), 1, "{at}");
    }
    // The 5 ms of the fade are wrapped to the start with the cut.
    assert!(samples[40] > 1.1 * samples[6000], "{}", samples[40]);
}

#[test]
fn voices_that_do_not_end_are_cut_off_with_one_warning() {
    // An engine that ignores its gate is freed 50 ms after the cut.
    let dir = pattern_library("export default pattern({ bpm: 480 }, [sound('deaf').play('x.x.')])");
    let (bounced, samples) = bounce(dir.path(), WRAPPED);
    let [warning] = &bounced.warnings[..] else {
        panic!("{:?}", bounced.warnings);
    };
    assert!(
        warning.contains("\"deaf\" does not end when its gate"),
        "{warning}"
    );
    // Hits every 3000 frames, and each voice lasts 2400 more.
    assert_eq!(voices(&samples, 2000, 2900), 2);
    assert_eq!(voices(&samples, 3300, 2900), 2);
    assert_eq!(voices(&samples, 5700, 2900), 1);

    // Without a next hit, it is followed for 10 seconds after the cycle.
    let dir = pattern_library(
        "export default pattern({ bpm: 480 }, [sound('drone').play('x...............')])",
    );
    let (bounced, _) = bounce(dir.path(), ONCE);
    assert_eq!(bounced.frames, 24_000 + 480_000);
    assert!(
        matches!(&bounced.warnings[..], [w] if w.contains("10 seconds after the last cycle")),
        "{:?}",
        bounced.warnings
    );
    // In the stereo preview a voice has 10 seconds from its start.
    let (bounced, _) = bounce(dir.path(), STEREO);
    assert!(
        (480_000..480_700).contains(&bounced.frames),
        "{}",
        bounced.frames
    );
    assert!(
        matches!(&bounced.warnings[..], [w] if w.contains("as in the stereo preview")),
        "{:?}",
        bounced.warnings
    );
}

#[test]
fn a_duration_releases_a_hit_and_an_engine_may_free_its_group() {
    let dir = pattern_library(
        "export default pattern({ bpm: 120 }, [
            sound('beep', { frames: 90000 }, { duration: 0.25 }).play('x'.padEnd(16, '.')),
            sound('grouped').play('........x.......'),
        ])",
    );
    let (bounced, samples) = bounce(dir.path(), ONCE);
    assert_eq!(bounced.warnings, [""; 0]);
    assert_eq!(bounced.frames, 96_000);
    let found = sounding(&samples);
    assert!((12_000..12_400).contains(&found[0].1), "{found:?}");
    assert!((47_990..48_100).contains(&found[1].0), "{found:?}");
}

const VARIED: &str = "const noise = sound('noise', {}, { seed: 4, vary: true })
const same = sound('noise', { amp: 0.25 })
export default pattern({ bpm: 480, seed: 9 }, [
    noise.play('x... .... x... ....'),
    same.play('.... x... .... x...'),
])";

#[test]
fn repeated_exports_are_identical_and_vary_changes_each_cycle() {
    let (first, second) = (pattern_library(VARIED), pattern_library(VARIED));
    let path = "exports/main-pattern.wav";
    let bytes = |dir: &TempDir| fs::read(dir.path().join(path)).unwrap();
    for how in [ONCE, TWICE, WRAPPED, STEREO] {
        bounce(first.path(), how);
        let before = bytes(&first);
        bounce(first.path(), how);
        assert_eq!(bytes(&first), before, "{how:?}");
        bounce(second.path(), how);
        assert_eq!(bytes(&second), before, "{how:?}");
    }

    let (_, samples) = bounce(first.path(), TWICE);
    // Beyond the dither: the same noise differs by a step or two at most.
    let differs = |from: usize| {
        let (a, b) = (
            &samples[from..from + 2000],
            &samples[from + 24_000..from + 26_000],
        );
        a.iter().zip(b).any(|(a, b)| (a - b).abs() > QUIET)
    };
    assert!(differs(100), "the sound that varies");
    assert!(!differs(6100), "the one that does not");
}

#[test]
fn a_varied_sound_has_the_seeds_of_the_live_cycles() {
    let dir = common::library(VARIED);
    fs::write(dir.path().join("engines/noise.scd"), NOISE).unwrap();
    // Keeps the score of each render, which the export deletes.
    let kept = tempfile::tempdir().unwrap();
    let stand_in = dir.path().join("stand-ins/scsynth");
    let script = fs::read_to_string(&stand_in).unwrap().replacen(
        "[ \"$1\" = \"-u\" ]",
        &format!(
            "[ \"$1\" = -N ] && cp score.osc '{}'/$$.osc\n[ \"$1\" = \"-u\" ]",
            kept.path().display()
        ),
        1,
    );
    fs::write(&stand_in, script).unwrap();

    let mut session = Session::start(&dir, &request(Preview::Digitakt));
    session.wait_for_bar((3, 1));
    session.finish(Reason::Interrupted);
    // Four hits in each cycle.
    let live: BTreeSet<_> = session.voices()[..8]
        .iter()
        .map(|voice| voice.controls["seed"] as u32)
        .collect();

    try_bounce(dir.path(), TWICE).unwrap();
    let mut exported = BTreeSet::new();
    for entry in fs::read_dir(kept.path()).unwrap() {
        let score = fs::read(entry.unwrap().path()).unwrap();
        let mut rest = &score[..];
        while let Some((size, after)) = rest.split_first_chunk() {
            let (packet, after) = after.split_at(u32::from_be_bytes(*size) as usize);
            rest = after;
            for (_, message) in unpack(packet) {
                if message.address == "/s_new" {
                    let args = &message.args;
                    let seed = args.iter().position(|a| a.text() == Some("seed")).unwrap();
                    exported.insert(args[seed + 1].number().unwrap() as u32);
                }
            }
        }
    }
    assert_eq!(exported, live);

    let evaluation = js::evaluate(dir.path(), Path::new("main.js")).unwrap();
    let events = evaluation.pattern.unwrap().events;
    let expected: BTreeSet<_> = [1, 2]
        .into_iter()
        .flat_map(|cycle| events.iter().map(move |event| event.synth_seed(cycle)))
        .collect();
    assert_eq!(exported, expected);
    // Two hits that vary, in two cycles, and two that stay.
    assert_eq!(exported.len(), 6);
}

#[test]
fn a_pattern_that_cannot_be_exported_writes_nothing() {
    let fail = |js: &str| {
        let dir = pattern_library(js);
        fs::write(
            dir.path().join("engines/nan.scd"),
            r#"SynthDef(\nan, { |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1, by = 0|
                RandID.ir(voice);
                RandSeed.ir(1, seed);
                Out.ar(out, DC.ar(0) / K2A.ar(by) * EnvGen.ar(Env.perc(0, 0.1), doneAction: 2) ! 2);
            }, metadata: (specs: (by: [0, 1])))
            "#,
        )
        .unwrap();
        let error = try_bounce(dir.path(), ONCE).unwrap_err();
        assert!(!dir.path().join("exports/main-pattern.wav").exists());
        error
    };
    let error = fail("export const kick = sound('noise')");
    assert_eq!(error.code, "no_pattern");
    assert!(error.message.contains("main.js has no pattern"), "{error}");

    let error = fail("export default pattern({ bpm: 1, bars: 3 }, [sound('noise').play('x')])");
    assert_eq!(error.code, "pattern_too_long");

    let error = fail("export default pattern({ bpm: 120 }, [sound('gone').play('x')])");
    assert_eq!(error.code, "export_failed");
    assert!(
        error.diagnostics[0].message.contains("there is no engine"),
        "{error:?}"
    );

    let error = fail(
        "const nan = sound('nan')
        export default pattern({ bpm: 120 }, [sound('noise').play('x'), nan.play('..x.')])",
    );
    assert_eq!(error.code, "export_failed");
    let [diagnostic] = &error.diagnostics[..] else {
        panic!("{error:?}");
    };
    assert!(
        diagnostic.message.starts_with("track 2, step 3: "),
        "{diagnostic}"
    );
    assert!(diagnostic.message.contains("NaN"), "{diagnostic}");
    assert_eq!(diagnostic.line, Some(1));
}

#[test]
fn a_file_name_that_differs_only_in_case_keeps_the_earlier_export() {
    let dir = pattern_library("export default pattern({ bpm: 480 }, [sound('noise').play('x')])");
    bounce(dir.path(), ONCE);
    let wav = dir.path().join("exports/main-pattern.wav");
    let before = fs::read(&wav).unwrap();
    // In a directory of its own, as `Main.js` and `main.js` can be one file.
    fs::create_dir(dir.path().join("other")).unwrap();
    fs::write(
        dir.path().join("other/Main.js"),
        "export default pattern({ bpm: 240 }, [sound('noise').play('x')])",
    )
    .unwrap();

    let env = SearchEnv::from_process();
    let error = export_pattern(dir.path(), &env, Path::new("other/Main.js"), ONCE).unwrap_err();
    assert_eq!(error.code, "export_failed");
    assert!(
        error.message.contains("exports/main-pattern.wav exists"),
        "{error}"
    );
    assert!(error.message.contains("rename other/Main.js"), "{error}");
    assert_eq!(fs::read(&wav).unwrap(), before);
    assert_eq!(fs::read_dir(dir.path().join("exports")).unwrap().count(), 1);

    // The same name replaces it.
    bounce(dir.path(), TWICE);
    assert_ne!(fs::read(&wav).unwrap(), before);
}

#[test]
fn a_path_typed_in_another_case_is_named_as_the_file_on_disk() {
    let dir = pattern_library("export default pattern({ bpm: 480 }, [sound('noise').play('x')])");
    fs::create_dir(dir.path().join("patterns")).unwrap();
    fs::write(
        dir.path().join("patterns/first.js"),
        "export default pattern({ bpm: 480 }, [sound('noise').play('x')])",
    )
    .unwrap();
    // Only on a volume that ignores case does `First.js` name the same file.
    if !dir.path().join("patterns/First.js").is_file() {
        eprintln!("skipped: this volume tells the case of file names apart");
        return;
    }

    let env = SearchEnv::from_process();
    let export = |file: &str| export_pattern(dir.path(), &env, Path::new(file), ONCE);
    // In a new library, then with the WAV already there.
    let (bounced, _) = export("patterns/First.js").unwrap();
    assert_eq!(bounced.path, "exports/first-pattern.wav");
    let (bounced, _) = export("patterns/First.js").unwrap();
    assert_eq!(bounced.path, "exports/first-pattern.wav");
    let (bounced, _) = export("patterns/first.js").unwrap();
    assert_eq!(bounced.path, "exports/first-pattern.wav");
    assert_eq!(fs::read_dir(dir.path().join("exports")).unwrap().count(), 1);
}

#[test]
fn a_symbolic_link_keeps_its_own_name() {
    let dir = pattern_library("export default pattern({ bpm: 480 }, [sound('noise').play('x')])");
    std::os::unix::fs::symlink("main.js", dir.path().join("Linked.js")).unwrap();

    let env = SearchEnv::from_process();
    let (bounced, _) = export_pattern(dir.path(), &env, Path::new("Linked.js"), ONCE).unwrap();
    assert_eq!(bounced.path, "exports/Linked-pattern.wav");
    assert!(dir.path().join("exports/Linked-pattern.wav").is_file());
}

#[test]
fn a_silent_pattern_is_as_long_as_its_cycles() {
    let dir = pattern_library("export default pattern({ bpm: 480 }, [sound('noise').play('.')])");
    let (bounced, samples) = bounce(dir.path(), TWICE);
    assert_eq!((bounced.frames, bounced.peak_dbfs), (48_000, None));
    assert_eq!(bounced.warnings, ["the export is silent"]);
    assert!(samples.iter().all(|x| *x == 0.0));
}

#[test]
fn an_attack_on_the_first_frame_is_kept() {
    // One sample at full level, then a quiet tone.
    let click = |tone: f64| {
        let dir = pattern_library(
            "export default pattern({ bpm: 120 }, [sound('click').play('x...............')])",
        );
        let source = format!(
            r#"SynthDef(\click, {{ |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1|
                RandID.ir(voice);
                RandSeed.ir(1, seed);
                Out.ar(out, (Impulse.ar(0, 0, amp)
                    + (SinOsc.ar(200, 0, {tone}) * EnvGen.ar(Env.perc(0, 0.1), doneAction: 2))
                    + (DC.ar(0) * Line.kr(0, 1, 0.2, doneAction: 2))) ! 2);
            }})
            "#
        );
        fs::write(dir.path().join("engines/click.scd"), source).unwrap();
        dir
    };
    for tone in [0.1, 0.0] {
        let dir = click(tone);
        for how in [ONCE, WRAPPED, STEREO] {
            let (bounced, samples) = bounce(dir.path(), how);
            assert_eq!(bounced.frames, 96_000, "{how:?}");
            let peak = bounced.peak_dbfs.unwrap();
            assert!((peak + 0.5).abs() < 0.01, "{tone} {how:?}: {peak}");
            let first = samples[0];
            assert!((first - 0.944).abs() < 0.001, "{tone} {how:?}: {first}");
        }
    }
}

/// The largest step from one sample to the next, without the dither.
fn largest_step(samples: &[f32]) -> f32 {
    let steps = samples.windows(2).map(|pair| (pair[1] - pair[0]).abs());
    steps.fold(0.0, f32::max)
}

#[test]
fn a_voice_that_reaches_the_cap_does_not_click_in_a_loop() {
    // At 60 bpm a step is 12000 frames. The only hit is on step 45 of 64, so
    // the loop would cut it 11 seconds after its end, past the cap.
    let dir = pattern_library(&format!(
        "export default pattern({{ bpm: 60, bars: 4 }}, [
            sound('beep', {{ frames: 2000000 }}).play('{}x{}'),
        ])",
        ".".repeat(44),
        ".".repeat(19),
    ));
    let (bounced, samples) = bounce(dir.path(), WRAPPED);
    assert_eq!(bounced.frames, 768_000);
    // It is followed up to 10 seconds into the loop, where it fades out.
    assert_eq!(sounding(&samples)[0].0, 0);
    assert!(samples[479_000].abs() > 0.9);
    assert!(samples[480_000..528_000].iter().all(|x| x.abs() <= QUIET));
    let step = largest_step(&samples[470_000..490_000]);
    assert!(step < 0.01, "{step}");
    // The edges of the file are not faded.
    assert!(samples[0].abs() > 0.9 && samples[767_999].abs() > 0.9);
    let [warning] = &bounced.warnings[..] else {
        panic!("{:?}", bounced.warnings);
    };
    assert!(warning.contains("faded out there"), "{warning}");
    assert!(warning.ends_with("or set a duration"), "{warning}");

    // A duration that ends after the cap, in stereo.
    let dir = pattern_library(
        "export default pattern({ bpm: 140 }, [
            sound('beep', { frames: 2000000 }, { duration: 14 }).play('x...............'),
        ])",
    );
    let how = Bounce {
        tail_wrap: true,
        ..STEREO
    };
    let (bounced, samples) = bounce(dir.path(), how);
    // The end of the voice, 10 seconds after the cycle, is 10 s into the loop.
    let end = 480_000 % bounced.frames;
    assert!(largest_step(&samples[end - 1000..end + 1000]) < 0.01);
    let [warning] = &bounced.warnings[..] else {
        panic!("{:?}", bounced.warnings);
    };
    assert!(
        warning.ends_with("shorten its duration or its release"),
        "{warning}"
    );
}

#[test]
fn midi_tracks_are_left_out_with_a_warning() {
    let text = |midi: &str| {
        format!(
            "export default pattern({{ bpm: 240 }}, [
                sound('noise').play('x...'), {midi} sound('beep').play('..x.'),
            ])"
        )
    };
    // A sound's seed depends on where its track is.
    let silent = "sound('beep').play([null]),";
    let without = pattern_library(&text(silent));
    let with = pattern_library(&text("midi(3).play('x'),"));
    let (alone, expected) = bounce(without.path(), ONCE);
    let (bounced, samples) = bounce(with.path(), ONCE);
    assert!(samples == expected, "the sounds differ");
    assert_eq!(alone.warnings, Vec::<String>::new());
    assert_eq!(
        bounced.warnings,
        ["track 2 is a MIDI track (channel 3), so it is not in the export"]
    );
}

#[test]
fn a_unicode_alias_keeps_the_earlier_pattern_export() {
    let dir = pattern_library("export default pattern({ bpm: 480 }, [sound('noise').play('x')])");
    let root = dir.path();
    fs::rename(root.join("main.js"), root.join("ß.js")).unwrap();
    fs::create_dir(root.join("exports")).unwrap();
    let wav = root.join("exports/ss-pattern.wav");
    fs::write(&wav, b"original").unwrap();
    if !root.join("exports/ß-pattern.wav").exists() {
        return;
    }
    let error =
        export_pattern(root, &SearchEnv::from_process(), Path::new("ß.js"), ONCE).unwrap_err();
    assert_eq!(error.code, "export_failed");
    assert!(error.message.contains("exports/ss-pattern.wav exists"));
    assert_eq!(fs::read(wav).unwrap(), b"original");
}

#[test]
fn per_hit_gates_match_live_releases_and_preserve_native_duration() {
    let dir = common::library(
        "export default pattern({ bpm: 240 }, [
        sound('beep', { frames: 90000 }, { duration: 0.25 }).play('a....x..........', {
            a: { duration: 0.125 },
        }),
        sound('native', {}, { duration: 0.25 }).play([
            ...Array(10).fill(null), { duration: 0, gate: 0.125 }, null, null,
            { duration: 0.5 }, null, null,
        ]),
    ])",
    );
    fs::write(dir.path().join("engines/beep.scd"), BEEP).unwrap();
    let native = BEEP
        .replace(r"\beep", r"\native")
        .replace("frames = 4800", "frames = 90000, duration = 1")
        .replace("specs: (", "specs: (duration: [0, 1], ")
        .replace("DC.ar(amp)", "DC.ar(amp * (1 - duration))");
    fs::write(dir.path().join("engines/native.scd"), native).unwrap();

    let mut session = Session::start(&dir, &request(Preview::Stereo));
    session.wait_for_bar((3, 1));
    session.finish(Reason::Interrupted);
    let (_, samples) = bounce(dir.path(), STEREO);
    let spans = sounding(&samples);
    assert_eq!(spans.len(), 4, "{spans:?}");
    let voices = session.voices();
    assert_eq!(voices[2].controls["duration"], 0.0);
    assert_eq!(voices[3].controls["duration"], 0.5);
    for (i, expected) in [0.125, 0.25, 0.125, 0.25].into_iter().enumerate() {
        let voice = &voices[i];
        let [release] = session.release_of(voice)[..] else {
            panic!("{voice:?}")
        };
        let live = common::apart(voice.due, release);
        assert!((live - expected).abs() < 1e-6);
        let (start, end) = spans[i];
        // EnvGen adds a 5 ms tail. Allow two control blocks of rounding.
        let exported = (end - start) as f64 / RATE as f64;
        assert!((exported - live - 0.005).abs() < 0.003, "{spans:?}");
    }
}

#[test]
fn nonpositive_gate_shorthand_reports_the_play_call() {
    let dir = pattern_library(
        "export default pattern({ bpm: 120 }, [
        sound('beep').play([{ duration: 0 }]),
    ])",
    );
    let error = try_bounce(dir.path(), ONCE).unwrap_err();
    let diagnostic = &error.diagnostics[0];
    assert_eq!(diagnostic.file.as_deref(), Some("main.js"));
    assert_eq!(diagnostic.line, Some(2));
    assert!(
        diagnostic.message.contains("step 1: duration must be"),
        "{diagnostic:?}"
    );
}

#[test]
fn guide_bassline_checks_and_renders_like_explicit_gates() {
    let guide = include_str!("../src/init/library-guide.md");
    let source = guide
        .split_once("four-bar bassline")
        .unwrap()
        .1
        .split_once("```js")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let dir = pattern_library(source);
    let root = dir.path();
    fs::write(
        root.join("engines/bass.scd"),
        include_str!("../src/init/bass.scd"),
    )
    .unwrap();
    aion_engine::check::check(root, &SearchEnv::from_process()).unwrap();
    let (_, mapped) = bounce(root, STEREO);
    fs::write(
        root.join("main.js"),
        r#"
        const steps = Array(64).fill(null)
        const hit = (i, note, duration = 0.08) => steps[i] = { note, duration }
        hit(0, "F1", 0.5); hit(10, "C2"); hit(12, "F1")
        hit(16, "F1", 0.4); hit(23, "C2"); hit(25, "Ab1", 0.35)
        hit(32, "Ab1", 0.5); hit(42, "C2"); hit(44, "Ab1")
        hit(48, "C2", 0.4); hit(55, "Ab1"); hit(60, "F1", 0.5)
        export default pattern({ bpm: 120, bars: 4, swing: 60 }, [
            sound("bass", { decay: 1 }).play(steps),
        ])
    "#,
    )
    .unwrap();
    let (_, explicit) = bounce(root, STEREO);
    assert!(mapped.iter().any(|x| x.abs() > 0.01));
    assert!(mapped == explicit);
}
