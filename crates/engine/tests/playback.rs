//! Playing patterns and sounds with the installed SuperCollider, muted: see
//! [`common`].

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use aion_engine::js;
use aion_engine::live::Preview;
use aion_engine::osc;
use aion_engine::play::{BATCH_LIMIT, Line, Reason, Request, prepare};
use aion_engine::report::Error;
use aion_engine::supercollider::SearchEnv;
use aion_engine::timeline::Phase;
use common::*;
use tempfile::TempDir;

#[test]
fn hits_keep_the_beat_over_many_bars() {
    // An odd tempo, so that rounding would add up.
    const BPM: f64 = 487.3;
    const SWING: f64 = 62.0;
    let library = library(
        "const blip = sound('blip', { length: 0.02 })
        export default pattern({ bpm: 487.3, bars: 2, swing: 62 }, [
            blip.play('xx.x x..x'),
            blip.play('x...'),
            blip.play('.... .... .... .... .... .... .... ...x'),
        ])",
    );
    // The steps of one cycle with a hit, once for each hit.
    let first = (0..32).filter(|step| [0, 1, 3, 4, 7].contains(&(step % 8)));
    let mut steps: Vec<u32> = first.chain((0..32).step_by(4)).chain([31]).collect();
    steps.sort();

    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((15, 1));
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());

    let voices = session.voices();
    assert!(voices.len() >= 14 * steps.len());
    let start = voices[0].due;
    let mut early = f64::INFINITY;
    for (index, voice) in voices.iter().enumerate() {
        let step = steps[index % steps.len()];
        let swing = if step % 2 == 1 {
            (SWING - 50.0) / 50.0
        } else {
            0.0
        };
        let steps_before = (index / steps.len() * 32) as f64 + f64::from(step) + swing;
        let expected = steps_before * 60.0 / BPM / 4.0;
        let error = apart(start, voice.due) - expected;
        // A thousandth of what is allowed.
        assert!(error.abs() < 1e-6, "hit {index}: {error}");
        early = early.min(apart(voice.at, voice.due));
    }
    // `scsynth` had each of them in time: it works up to 30 ms ahead.
    assert!(early > 0.04, "{early}");
}

/// What a display shows is what the voices do, by the same clock.
#[test]
fn the_timeline_has_the_times_of_the_hits_and_every_step_between_them() {
    let library = library(
        "const blip = sound('blip', { length: 0.02 })
        export default pattern({ bpm: 211.3, bars: 2, swing: 64 }, [
            blip.play('x..x .... .... .... .x.. .... .... ...x'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    let mut steps = Vec::new();
    let mut last = None;
    while steps.len() < 5 * 16 {
        let moment = session.timeline.look(osc::now());
        assert!(!moment.pending);
        assert_eq!(moment.failure, None);
        if let Some((bar, step)) = moment.heard
            && last != Some((bar.at, step))
        {
            last = Some((bar.at, step));
            steps.push((bar, step));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    session.finish(Reason::Interrupted);
    let voices = session.voices();
    let mut hits = voices.iter();
    for (index, (bar, step)) in steps.into_iter().enumerate() {
        let index = index as u32;
        assert_eq!(bar.cycle, u64::from(index / 32) + 1);
        assert_eq!((bar.bar, step), (index / 16 % 2 + 1, index % 16));
        assert_eq!(bar.revision, 0);
        if [0, 3, 17, 31].contains(&(index % 32)) {
            let error = apart(bar.time_of(step), hits.next().unwrap().due);
            assert!(error.abs() < 1e-6, "step {index}: {error}");
        }
    }
}

/// The stretches of a recording where the level is above `level`, as where they
/// start and how long they are.
fn stretches(recorded: &[f32], level: f32) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut start = None;
    for (at, sample) in recorded.iter().enumerate() {
        match (sample > &level, start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                found.push((from, at - from));
                start = None;
            }
            _ => {}
        }
    }
    found
}

fn loudest(recorded: &[f32]) -> f32 {
    recorded.iter().copied().fold(0.0, f32::max)
}

fn quietest(recorded: &[f32]) -> f32 {
    recorded.iter().copied().fold(f32::INFINITY, f32::min)
}

#[test]
fn a_hit_cuts_off_the_last_one_on_its_track_only() {
    // A hit every 62.5 ms, over a voice that holds for the whole bar.
    let library = library(
        "const hold = sound('hold')
        export default pattern({ bpm: 240 }, [
            sound('hold', { amp: 0.5 }).play('x... .... .... ....'),
            hold.play('x'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((2, 1));
    let recorded = session.record(&library);
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());

    // Always both tracks, and never more than one voice that is fading on each.
    assert!(quietest(&recorded) > 0.599, "{}", quietest(&recorded));
    let overlaps = stretches(&recorded, 0.601);
    assert!((14..=17).contains(&overlaps.len()), "{overlaps:?}");
    for (start, length) in &overlaps {
        let longest = RATE * 5 / 1000 + 2 * BLOCK;
        assert!(*length <= longest, "{start}: {length}");
    }
    // The start of a bar cuts both.
    assert!(loudest(&recorded) < 1.201, "{}", loudest(&recorded));
    let bar = stretches(&recorded, 0.71);
    assert!(bar.len() <= 1, "{bar:?}");

    // The voices start on the beat in the audio too, to within a block and the
    // jitter of the device's clock.
    for pair in overlaps.windows(2) {
        let step = pair[1].0 - pair[0].0;
        assert!(step.abs_diff(RATE / 16) <= 2 * BLOCK, "{step}");
    }
    // Each hit is told to end exactly when the next one starts.
    let voices = session.voices();
    let track: Vec<_> = voices.iter().filter(|v| v.controls.len() == 4).collect();
    assert!(track.len() > 20);
    for pair in track.windows(2) {
        assert_eq!(session.release_of(pair[0]), [pair[1].due]);
    }
}

#[test]
fn a_voice_that_ignores_its_gate_is_cut_off_with_one_warning() {
    let library = library(
        "export default pattern({ bpm: 240 }, [
            sound('deaf').play('x'),
            sound('hold').play('x'),
            sound('deaf').play('x.'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    let mut lines = session.wait_for_bar((2, 1));
    let recorded = session.record(&library);
    lines.extend(session.finish(Reason::Interrupted));

    let warnings = warnings(&lines);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with("engines/deaf.scd: warning: the engine \"deaf\" does not end"),
        "{warnings:?}"
    );
    // One voice on each track, and for 50 ms after a hit the ones before: first
    // three for 5 ms, then the two that are deaf.
    assert!(quietest(&recorded) > 0.299, "{}", quietest(&recorded));
    assert!(loudest(&recorded) < 0.601, "{}", loudest(&recorded));
    let overlaps = stretches(&recorded, 0.301);
    assert!((14..=17).contains(&overlaps.len()), "{overlaps:?}");
    for (start, length) in overlaps {
        let longest = RATE * 50 / 1000 + 2 * BLOCK;
        assert!(length <= longest, "{start}: {length}");
    }
}

#[test]
fn stereo_preview_lets_tails_overlap() {
    // Four hits long.
    let library = library(
        "export default pattern({ bpm: 240 }, [
            sound('hold', {}, { duration: 0.25 }).play('x'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Stereo));
    session.wait_for_bar((2, 1));
    let recorded = session.record(&library);
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());
    assert!(quietest(&recorded) > 0.399, "{}", quietest(&recorded));
    assert!(loudest(&recorded) < 0.501, "{}", loudest(&recorded));

    // Only the duration ends a voice.
    let voices = session.voices();
    let released = &voices[..voices.len() - 8];
    assert!(released.len() > 16);
    for voice in released {
        let [release] = session.release_of(voice)[..] else {
            panic!("{voice:?}");
        };
        assert!((apart(voice.due, release) - 0.25).abs() < 1e-6);
        assert!(session.sent.about("/n_free", voice.id).is_empty());
    }
}

#[test]
fn stereo_preview_ends_voices_that_would_never_end() {
    // Bars of a second. Neither ends by itself, and one ignores its gate too.
    let library = library(
        "export default pattern({ bpm: 240 }, [
            sound('hold', { amp: 0.01 }).play('x...'),
            sound('deaf', { amp: 0.001 }, { duration: 0.25 }).play('x... .... .... ....'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Stereo));
    let mut lines = session.wait_for_bar((13, 1));
    let recorded = session.record(&library);
    lines.extend(session.finish(Reason::Interrupted));

    // The hits of the last 10 seconds all sound, and no others: 40 and 11, and
    // up to 2 more while they are cut off.
    assert!(quietest(&recorded) > 0.408, "{}", quietest(&recorded));
    assert!(loudest(&recorded) < 0.424, "{}", loudest(&recorded));

    let warnings = warnings(&lines);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    for (warning, engine, since) in [
        (&warnings[0], "hold", "start"),
        (&warnings[1], "deaf", "release"),
    ] {
        let expected = format!(
            "engines/{engine}.scd: warning: the engine \"{engine}\" still sounds 10 seconds after \
             its {since}"
        );
        assert!(warning.starts_with(&expected), "{warning}");
    }

    let voices = session.voices();
    let end = voices.last().unwrap().due;
    for (engine, releases, count) in [("hold", vec![10.0], 8), ("deaf", vec![0.25, 10.25], 2)] {
        let old = voices
            .iter()
            .filter(|v| v.engine == engine && apart(v.due, end) > 11.0);
        let old: Vec<_> = old.collect();
        assert!(old.len() >= count, "{engine}: {}", old.len());
        for voice in old {
            let released = session.release_of(voice);
            assert_eq!(released.len(), releases.len(), "{voice:?}");
            for (released, expected) in released.iter().zip(&releases) {
                assert!((apart(voice.due, *released) - expected).abs() < 1e-6);
            }
            assert_eq!(session.heard.about("/n_end", voice.id).len(), 1);
        }
    }
}

/// More voices than `scsynth` has room for do not get the wrong engine blamed.
#[test]
fn a_voice_that_there_is_no_room_for_is_not_said_to_go_on() {
    // 267 voices a second that stay, so `scsynth` is full after 2 seconds.
    let library = library(
        "const hold = sound('hold', { amp: 0.0001 })
        const blip = sound('blip', { amp: 0.0001, length: 0.02 })
        export default pattern({ bpm: 1000 }, [
            blip.play('x...'),
            hold.play('x'), hold.play('x'), hold.play('x'), hold.play('x'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Stereo));
    // 13 seconds.
    let mut lines = session.wait_for_bar((55, 1));
    lines.extend(session.finish(Reason::Interrupted));
    let warnings = warnings(&lines);
    let (full, others): (Vec<_>, Vec<_>) = warnings
        .iter()
        .partition(|warning| warning.contains("too many nodes"));
    assert!(!full.is_empty());
    assert_eq!(others.len(), 1, "{others:?}");
    assert!(others[0].contains("\"hold\""), "{others:?}");
    // There is room again once the first ones were cut off.
    let voices = session.voices();
    let blips = voices.iter().filter(|v| v.engine == "blip");
    let late = blips.filter(|v| apart(voices[0].due, v.due) > 10.2);
    let played = late.filter(|v| !session.heard.about("/n_go", v.id).is_empty());
    assert!(played.count() > 0);
}

#[test]
fn the_preview_sets_the_output_to_mono_or_stereo() {
    for (preview, mono) in [(Preview::Digitakt, 1), (Preview::Stereo, 0)] {
        let library = library("export const one = sound('blip')");
        let request = Request {
            sound: Some("one"),
            ..request(preview)
        };
        let mut session = Session::start(&library, &request);
        session.finish(Reason::Finished);
        let sent = session.sent.all();
        let master = sent
            .iter()
            .find(|m| m.message.args.first().and_then(|a| a.text()) == Some("aion-master"));
        let args = &master.unwrap().message.args;
        let at = args.iter().position(|a| a.text() == Some("mono")).unwrap();
        assert_eq!(args[at + 1].int(), Some(mono));
    }
}

fn names(lines: &[Line]) -> Vec<&str> {
    let lines = lines.iter();
    lines
        .filter_map(|line| match line {
            Line::Sound(sound) => Some(sound.name.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_batch_plays_each_sound_once_and_in_order() {
    let library = library(
        "const blip = (length) => sound('blip', { length })
        const hold = (id, options) => sound('hold', { id }, options)
        // Ends, is cut off, ends when it is released, is cut off, is cut off.
        export const set = [
            blip(0.2), hold(1), hold(2, { duration: 0.3 }), sound('deaf'), hold(3),
        ]",
    );
    let request = Request {
        sound: Some("set"),
        ..request(Preview::Digitakt)
    };
    let mut session = Session::start(&library, &request);
    let mut lines = Vec::new();
    // Each name comes while its sound plays.
    for count in 1..=5 {
        lines.push(session.next());
        assert_eq!(names(&lines).len(), count, "{lines:?}");
        let voice = &session.voices()[count - 1];
        let since = apart(voice.due, osc::now());
        assert!((0.0..0.1).contains(&since), "{count}: {since}");
    }
    assert_eq!(names(&lines), ["set-1", "set-2", "set-3", "set-4", "set-5"]);
    let rest = session.finish(Reason::Finished);
    let warnings = warnings(&rest);
    assert_eq!((rest.len(), warnings.len()), (1, 1), "{rest:?}");
    assert!(warnings[0].contains("\"deaf\""), "{warnings:?}");

    let voices = session.voices();
    let engines: Vec<_> = voices.iter().map(|v| v.engine.as_str()).collect();
    assert_eq!(engines, ["blip", "hold", "hold", "deaf", "hold"]);
    let ids: Vec<_> = voices.iter().filter_map(|v| v.controls.get("id")).collect();
    assert_eq!(ids, [&1.0, &2.0, &3.0]);
    for (index, pair) in voices.windows(2).enumerate() {
        let [before, next] = pair else { unreachable!() };
        let gap = apart(before.due, next.due);
        let ended = session.heard.about("/n_end", before.id)[0].at;
        if [1, 3].contains(&index) {
            // Cut off after the longest time, exactly when the next one starts.
            assert!((gap - BATCH_LIMIT.as_secs_f64()).abs() < 1e-6, "{gap}");
            assert_eq!(session.release_of(before), [next.due]);
            assert!(apart(next.due, ended) < 0.2);
        } else {
            // The next one only started after it had ended.
            assert!(apart(ended, next.due) > 0.0, "{index}");
            assert!(gap < 1.0, "{index}: {gap}");
        }
    }
    let last = &voices[4];
    let [release] = session.release_of(last)[..] else {
        panic!("the last sound was not cut off");
    };
    assert!((apart(last.due, release) - 3.0).abs() < 1e-6);
}

#[test]
fn one_sound_plays_to_its_end_and_not_in_a_loop() {
    // Longer than a sound of a batch may take.
    let library = library("export const long = [sound('hold', {}, { duration: 3.5 })]");
    let request = Request {
        sound: Some("long-1"),
        ..request(Preview::Digitakt)
    };
    let mut session = Session::start(&library, &request);
    let lines = session.finish(Reason::Finished);
    assert_eq!(names(&lines), ["long-1"]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let [voice] = &session.voices()[..] else {
        panic!("it played more than once");
    };
    let [release] = session.release_of(voice)[..] else {
        panic!("it was not released once");
    };
    assert!((apart(voice.due, release) - 3.5).abs() < 1e-6);
}

#[test]
fn only_a_vary_sound_gets_a_new_seed_each_cycle() {
    let library = library(
        "const sounds = [false, true].map((vary) =>
            sound('blip', { length: 0.02 }, { seed: 5, vary }))
        export default pattern({ bpm: 960, seed: 3 }, sounds.map((s) => s.play('x.......')))",
    );
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((7, 1));
    session.finish(Reason::Interrupted);

    let evaluation = js::evaluate(library.path(), Path::new("main.js")).unwrap();
    let events = evaluation.pattern.unwrap().events;
    assert_eq!(events.len(), 4);
    let seeds: Vec<_> = session
        .voices()
        .iter()
        .map(|voice| voice.controls["seed"] as u32)
        .collect();
    assert!(seeds.len() >= 6 * 4);
    for (index, seed) in seeds.iter().enumerate() {
        let cycle = index as u64 / 4 + 1;
        assert_eq!(*seed, events[index % 4].synth_seed(cycle), "{index}");
    }
    let distinct = |event: usize| {
        let seeds = seeds.iter().skip(event).step_by(4).take(6);
        seeds.collect::<BTreeSet<_>>().len()
    };
    // Tracks take turns, and only the second one varies.
    assert_eq!([0, 1, 2, 3].map(distinct), [1, 6, 1, 6]);
}

#[test]
fn clipping_is_reported_once_in_each_bar_that_has_it() {
    // Only the first bar is too loud, from its start. The meter reports every
    // 50 ms and a cycle takes 626 ms, so that bar starts at another moment
    // between two reports each time.
    let library = library(
        "const loud = sound('blip', { amp: 0.89125 * 2, length: 0.02 })
        const fine = sound('blip', { amp: 0.8, length: 0.02 })
        export default pattern({ bpm: 480 / 0.626, bars: 2 }, [
            loud.play('x.x. .... .... .... .... .... .... ....'),
            fine.play('.... .... x... .... x... .... x... ....'),
        ])",
    );
    fs::write(
        library.path().join("engines/blip.scd"),
        BLIP.replace("specs: (", "specs: (amp: [0, 4], "),
    )
    .unwrap();
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    let mut lines = session.wait_for_bar((21, 1));
    lines.extend(session.finish(Reason::Interrupted));
    let mut bars = Vec::new();
    let mut highest = 0.0f64;
    for line in &lines {
        match line {
            Line::Bar { cycle, bar } => bars.push((*cycle, *bar, 0)),
            Line::Clip { over_db } => {
                // The first report can come before the loudest moment.
                assert!((0.0..6.2).contains(over_db), "{over_db}");
                highest = highest.max(*over_db);
                bars.last_mut().expect("a bar comes first").2 += 1;
            }
            line => panic!("{line:?}"),
        }
    }
    let cycles = (1..=20).flat_map(|cycle| [(cycle, 1, 1), (cycle, 2, 0)]);
    assert_eq!(bars[..40], cycles.collect::<Vec<_>>());
    assert!((highest - 6.02).abs() < 0.1, "{highest}");
}

#[test]
fn a_file_that_cannot_play_is_refused_before_there_is_sound() {
    let library = library(
        "export const wild = sound('hold', { id: 2000 })
        export const fine = [sound('hold')]
        export const broken = sound('broken')
        export default pattern({ bpm: 120 }, [fine[0].play([{ id: -1 }, { nothing: 1 }])])",
    );
    fs::write(
        library.path().join("engines/broken.scd"),
        "SynthDef(\\broken, {\n\tSinOsc.ar(;\n})",
    )
    .unwrap();
    fs::write(library.path().join("empty.js"), "").unwrap();
    let refused = |file: &str, sound: Option<&str>| -> Error {
        let request = Request {
            file: Path::new(file),
            sound,
            ..request(Preview::Digitakt)
        };
        let result = prepare(library.path(), &SearchEnv::from_process(), &request);
        result.map(drop).unwrap_err()
    };
    let problems = |error: &Error| -> Vec<String> {
        let diagnostics = error.diagnostics.iter();
        diagnostics.map(ToString::to_string).collect()
    };

    let error = refused("main.js", None);
    assert_eq!(error.code, "play_failed");
    let found = problems(&error);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(
        found[0].starts_with("main.js:4: error: track 1, step 1: id is -1"),
        "{found:?}"
    );
    assert!(found[1].contains("track 1, step 2"), "{found:?}");

    let found = problems(&refused("main.js", Some("wild")));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("main.js:1: error: wild: id is 2000"),
        "{found:?}"
    );

    let found = problems(&refused("main.js", Some("broken")));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("engines/broken.scd:2: error: "),
        "{found:?}"
    );

    let error = refused("main.js", Some("nothing"));
    assert_eq!(error.code, "sound_not_found");
    assert!(error.message.contains("fine (a batch of 1)"), "{error}");
    let error = refused("empty.js", None);
    assert_eq!(error.code, "no_pattern");
    assert!(error.message.contains("--sound"), "{error}");
}

#[test]
fn starter_pattern_plays_without_clipping() {
    let library = tempfile::tempdir().unwrap();
    aion_engine::init::init(library.path(), &SearchEnv::from_process()).unwrap();
    setup_relay(&library);
    fs::write(library.path().join("aion.json"), CONFIG).unwrap();
    for preview in [Preview::Digitakt, Preview::Stereo] {
        let request = Request {
            file: Path::new("patterns/first.js"),
            ..request(preview)
        };
        let mut session = Session::start(&library, &request);
        let mut lines = session.wait_for_bar((3, 1));
        lines.extend(session.finish(Reason::Interrupted));
        for line in lines {
            assert!(!matches!(line, Line::Clip { .. }), "{preview:?}: {line:?}");
        }
    }
}

/// A tie of eight steps, rests, and hits up to the end of each bar. All but the
/// hits of the second track last until something ends them.
const TIED: &str = "export default pattern({ bpm: 180, bars: 2, swing: 60, seed: 3 }, [
    sound('hold', { id: 1 }).play('x--- ---- .... ....'),
    sound('blip', { length: 0.02 }, { vary: true }).play('.... .... .... ..xx'),
    sound('hold', { id: 2 }).play('.... .... .... ..x. .... .... .... ....'),
])";

#[test]
fn a_pattern_pauses_before_a_step_and_goes_on_with_it() {
    // Steps take 83 ms, so what is sent 100 ms ahead is 1.2 steps ahead. For
    // each bar, how many steps of it are over when a pause is asked for, and the
    // first one that nothing was sent for.
    let cases = [
        // During the tie, before a step that is on the beat and one that is not.
        (3.3, 4),
        (4.3, 5),
        // On a rest.
        (9.4, 10),
        // Between two hits, the first of which was sent.
        (13.3, 15),
        // The last hit was sent, but not the bar line: that of a cycle, and then
        // one within it.
        (14.35, 16),
        (3.3, 4),
        (14.35, 16),
        (9.4, 10),
    ];
    for preview in [Preview::Digitakt, Preview::Stereo] {
        let library = library(TIED);
        let pattern = evaluated(&library);
        let mut session = Session::start(&library, &request(preview));
        let mut lines = Vec::new();
        let mut held = Vec::new();
        let mut stops = Vec::new();
        for (bar, (over, step)) in (1..).zip(cases) {
            session.wait_for_step(bar, over);
            session.transport().pause();
            // At once.
            assert_eq!(session.phase(), Phase::Pausing);
            let (next, heard) = session.wait_for_pause();
            assert_eq!(next, bar * 16 + step, "{preview:?}");
            let stop = heard.time_of((step % 16) as u32);
            assert!((0.0..0.05).contains(&apart(stop, osc::now())));
            held.push(next);

            // All that was sent has started, and then ended.
            sleep(100);
            let voices = session.voices();
            for voice in &voices {
                assert!(apart(voice.due, stop) > 0.0, "{voice:?}");
                assert_eq!(session.heard.about("/n_go", voice.id).len(), 1);
                assert_eq!(session.heard.about("/n_end", voice.id).len(), 1);
            }
            // The voice of the tie, by the pause. Nothing cuts it off otherwise.
            if step < 8 {
                let tied = voices.last().unwrap();
                assert_eq!(tied.controls["id"], 1.0);
                let [release] = session.release_of(tied)[..] else {
                    panic!("it was not released once");
                };
                assert!(apart(stop, release).abs() < 1e-6);
            }
            stops.push((voices.len(), stop));
            lines.extend(session.lines.try_iter());
            // Nothing happens, for longer than a bar at times.
            sleep(if step == 5 { 1500 } else { 200 });
            assert_eq!(session.voices().len(), voices.len());
            assert_eq!(session.lines.try_iter().count(), 0);
            let moment = session.timeline.look(osc::now());
            assert_eq!((moment.phase, moment.next), (Phase::Paused, None));
            assert_eq!(moment.heard.unwrap().0, heard);
            session.resume(next);
        }
        lines.extend(session.wait_for_bar((6, 1)));
        lines.extend(session.finish(Reason::Interrupted));

        // Each bar once, and nothing else.
        let expected = (0..lines.len() as u64).map(|bar| Line::Bar {
            cycle: bar / 2 + 1,
            bar: (bar % 2) as u32 + 1,
        });
        assert_eq!(lines, expected.collect::<Vec<_>>());
        let voices = session.voices();
        let waits = assert_continues(&voices, &pattern, &held);
        assert_eq!(waits.len(), held.len());
        for (wait, (_, step)) in waits.into_iter().zip(cases) {
            let longest = if step == 5 { 1.9 } else { 0.6 };
            assert!((0.4..longest).contains(&wait), "{wait}");
        }
        // No voice went on over a pause.
        for (count, stop) in stops {
            for voice in &voices[..count] {
                let ended = session.heard.about("/n_end", voice.id)[0].at;
                assert!(apart(stop, ended) < 0.1, "{voice:?}");
            }
        }
    }
}

/// The mix of the voices is silent while it is paused, also if engines hold for
/// long or ignore their gate.
#[test]
fn a_pause_is_silent() {
    let library = library(
        "export default pattern({ bpm: 240 }, [
            sound('hold').play('x...'),
            sound('hold', {}, { duration: 3 }).play('x.......'),
            sound('deaf').play('x--- ----'),
        ])",
    );
    for preview in [Preview::Digitakt, Preview::Stereo] {
        let mut session = Session::start(&library, &request(preview));
        let mut lines = session.wait_for_bar((2, 1));
        session.transport().pause();
        let (step, _) = session.wait_for_pause();
        // What has to be freed is freed after 50 ms.
        sleep(100);
        assert_eq!(loudest(&session.record(&library)), 0.0);
        assert_eq!(session.phase(), Phase::Paused);
        session.resume(step);
        sleep(300);
        assert!(loudest(&session.record(&library)) > 0.05);
        lines.extend(session.finish(Reason::Interrupted));
        let warnings = warnings(&lines);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("\"deaf\" does not end"),
            "{warnings:?}"
        );
    }
}

#[test]
fn a_pause_that_is_called_off_in_time_changes_nothing() {
    // Steps of 250 ms.
    let library = library(
        "export default pattern({ bpm: 60, swing: 60 }, [sound('hold').play('x--- .x..')])",
    );
    let pattern = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    // During a tie and on a rest.
    for over in [1.3, 2.3, 4.3, 7.3] {
        session.wait_for_step(0, over);
        session.transport().pause();
        assert_eq!(session.phase(), Phase::Pausing);
        sleep(25);
        session.transport().resume();
        assert_eq!(session.phase(), Phase::Playing);
    }
    session.wait_for_bar((2, 1));
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(lines, []);
    let voices = session.voices();
    assert_continues(&voices, &pattern, &[]);
    // No tie was cut short.
    let [release, ..] = session.release_of(&voices[0])[..] else {
        panic!("it was not released");
    };
    assert!((apart(voices[0].due, release) - 1.0).abs() < 1e-6);
}

#[test]
fn of_many_requests_the_last_one_counts_and_no_hit_is_lost() {
    // Steps of 31 ms.
    let library = library(
        "const blip = sound('blip', { length: 0.02 }, { vary: true })
        export default pattern({ bpm: 480, bars: 2, swing: 60 }, [
            blip.play('x.xx xxxx .xxx xx.x'),
            sound('hold').play('x--- x-.. x... ..x. x--'),
        ])",
    );
    let pattern = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    // From much shorter than a look at the requests to longer than a pause takes.
    for round in 0..120_u64 {
        session.transport().toggle();
        std::thread::sleep(Duration::from_micros(round * round * 7919 % 170_000));
    }
    assert_ne!(session.phase(), Phase::Paused);
    // Twice in a moment is nothing.
    for _ in 0..1000 {
        session.transport().toggle();
    }
    assert_eq!(session.phase(), Phase::Playing);
    let (bar, _) = session.timeline.look(osc::now()).heard.unwrap();
    session.wait_for_bar((bar.cycle + 2, 1));
    session.transport().toggle();
    session.wait_for_pause();
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(lines, []);

    let voices = session.voices();
    let mut waits = 0;
    let mut late = 0.0;
    for (index, voice) in voices.iter().enumerate() {
        let cycle = index / pattern.events.len();
        let event = &pattern.events[index % pattern.events.len()];
        assert_eq!(voice.engine, *event.engine, "hit {index}");
        let seed = event.synth_seed(cycle as u64 + 1);
        assert_eq!(voice.controls["seed"] as u32, seed, "hit {index}");
        let time = cycle as f64 * pattern.structure.cycle_seconds() + event.time;
        let now_late = apart(voices[0].due, voice.due) - time;
        // Never early, and hits of one step stay together.
        assert!(
            now_late > late - 1e-6,
            "hit {index}: {now_late} after {late}"
        );
        if now_late > late + 1e-6 {
            waits += 1;
            assert!(voices[index - 1].due != voice.due);
        }
        late = now_late;
    }
    println!("{waits} pauses, {late} seconds");
    assert!(waits > 10, "{waits}");
}

#[test]
fn a_pause_before_the_first_bar_holds_that_bar() {
    let library = library(TIED);
    let pattern = evaluated(&library);
    let request = request(Preview::Digitakt);
    let mut session = Session::start_with(&library, &request, |transport| transport.pause());
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.phase() != Phase::Paused {
        assert!(Instant::now() < deadline);
        sleep(1);
    }
    assert_eq!(session.wait_for_pause().0, 0);
    sleep(300);
    assert_eq!(session.voices().len(), 0);
    assert_eq!(session.lines.try_iter().count(), 0);
    session.resume(0);
    // Again, before anything is heard: it does not go back.
    session.transport().pause();
    let (step, _) = session.wait_for_pause();
    assert!(step <= 1, "{step}");
    session.resume(step);
    // The same in the middle of a bar.
    session.wait_for_step(0, 9.4);
    session.transport().pause();
    let (step, _) = session.wait_for_pause();
    assert_eq!(step, 10);
    for _ in 0..5 {
        session.resume(step);
        session.transport().pause();
        assert_eq!(session.wait_for_pause().0, step);
    }
    session.resume(step);
    let lines = session.wait_for_bar((2, 1));
    assert_eq!(lines.len(), 3, "{lines:?}");
    session.finish(Reason::Interrupted);
    // There is no hit between the first two.
    assert_continues(&session.voices(), &pattern, &[10]);
}

/// A stall moves all that is still to come, and the pause does not wait for
/// what was missed.
#[test]
fn a_pause_does_not_wait_for_what_a_stall_missed() {
    // Steps of 125 ms, and a hit every second one.
    let library = library(
        "export default pattern({ bpm: 120 }, [sound('blip', { length: 0.02 }).play('x.')])",
    );
    let pattern = evaluated(&library);
    // Whether it is asked for just before the stall or just after it.
    for is_before in [true, false, true, false] {
        let mut session = Session::start(&library, &request(Preview::Digitakt));
        // Step 6 was sent, and step 8 is sent after 7.2 steps.
        session.wait_for_step(0, 6.4);
        if is_before {
            session.transport().pause();
        }
        freeze(2500);
        let woke = Instant::now();
        session.transport().pause();
        let (step, _) = session.wait_for_pause();
        let took = woke.elapsed();
        println!("{is_before}: step {step} after {took:?}");
        // The next hit is moved to 100 ms from now. It may have been sent before
        // anyone could ask.
        assert!(took < Duration::from_millis(400), "{is_before}: {took:?}");
        assert!((7..=9).contains(&step), "{is_before}: {step}");
        let hits = (0..step).step_by(2).count();
        assert_eq!(session.voices().len(), hits, "{is_before}");
        // No hit was skipped and none is played twice.
        session.resume(step);
        session.wait_for_bar((2, 1));
        session.finish(Reason::Interrupted);
        let voices = session.voices();
        assert!(voices.len() > 8);
        for (index, voice) in voices.iter().enumerate() {
            let engine = &pattern.events[index % pattern.events.len()].engine;
            assert_eq!(voice.engine, **engine);
            // After the pause, the grid is as it was.
            if index > hits {
                let step = apart(voices[index - 1].due, voice.due);
                assert!((step - 0.25).abs() < 1e-6, "hit {index}: {step}");
            }
        }
    }
}

/// Once the voices were told to end at a step, that is where it pauses.
#[test]
fn a_stall_does_not_move_a_pause_that_was_sent() {
    // Steps of 125 ms.
    let library = library("export default pattern({ bpm: 120 }, [sound('hold').play('x.')])");
    let pattern = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    // The hit on step 6 sounds, and nothing ends it yet.
    session.wait_for_step(0, 6.3);
    session.transport().pause();
    let release = loop {
        let voices = session.voices();
        if let [release] = session.release_of(voices.last().unwrap())[..] {
            break release;
        }
        sleep(1);
    };
    assert_eq!(session.voices().len(), 4);
    freeze(1500);
    let (step, bar) = session.wait_for_pause();
    assert_eq!(step, 7);
    assert!(apart(bar.time_of(7), release).abs() < 1e-6);
    sleep(300);
    assert_eq!(session.voices().len(), 4);
    session.resume(7);
    let lines = session.wait_for_bar((2, 1));
    // It was not held up either, as there was nothing left to play.
    assert_eq!(warnings(&lines), Vec::<String>::new());
    session.finish(Reason::Interrupted);
    assert_continues(&session.voices(), &pattern, &[7]);
}

#[test]
fn stopping_wins_over_any_pause() {
    // Steps of a second.
    let library = library("export default pattern({ bpm: 15 }, [sound('hold').play('x-')])");
    for case in 0..5 {
        let mut session = Session::start(&library, &request(Preview::Digitakt));
        session.wait_for_bar((1, 1));
        sleep(200);
        session.transport().pause();
        match case {
            // The voices still sound.
            0 => assert_eq!(session.phase(), Phase::Pausing),
            // They were told to end.
            1 => {
                while session.release_of(&session.voices()[0]).is_empty() {
                    sleep(1);
                }
                assert_eq!(session.phase(), Phase::Pausing);
            }
            _ => {
                assert_eq!(session.wait_for_pause().0, 1);
                match case {
                    2 => {}
                    // The next step is to come.
                    3 => session.resume(1),
                    // Both at once.
                    _ => session
                        .stop
                        .store(true, std::sync::atomic::Ordering::Relaxed),
                }
                session.transport().toggle();
            }
        }
        let stopped = Instant::now();
        let lines = session.finish(Reason::Interrupted);
        assert!(stopped.elapsed() < Duration::from_millis(1500), "{case}");
        assert_eq!(lines, []);
        assert_eq!(session.voices().len(), 1, "{case}");
    }
}

/// Ends the `scsynth` of a session as a crash would.
fn crash(library: &TempDir) {
    let pid = fs::read_to_string(library.path().join("pid")).unwrap();
    let mut kill = Command::new("/bin/kill");
    assert!(kill.args(["-9", pid.trim()]).status().unwrap().success());
}

#[test]
fn a_pause_outlasts_a_crash_of_scsynth() {
    // Steps of half a second.
    let library = library(
        "export default pattern({ bpm: 30 }, [
            sound('hold', { id: 1 }).play('x---'), sound('blip').play('.x'),
        ])",
    );
    let pattern = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    let crashed = |session: &mut Session| {
        crash(&library);
        session.relay_again(&library);
        let lines = [session.next(), session.next()];
        let warnings = warnings(&lines);
        assert!(warnings[0].contains("without sound until then"));
        assert!(warnings[1].contains("runs again"));
    };
    // While paused.
    session.wait_for_step(0, 2.3);
    session.transport().pause();
    assert_eq!(session.wait_for_pause().0, 3);
    assert!(matches!(session.next(), Line::Bar { cycle: 1, bar: 1 }));
    crashed(&mut session);
    sleep(300);
    assert_eq!(session.phase(), Phase::Paused);
    let count = session.voices().len();
    assert_eq!(count, 2);
    session.resume(3);
    // Before the step at which it pauses.
    session.wait_for_step(0, 5.6);
    session.transport().pause();
    crashed(&mut session);
    let (step, _) = session.wait_for_pause();
    assert_eq!(step, 6);
    session.resume(step);
    session.wait_for_step(0, 9.3);
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(lines, []);
    let voices = session.voices();
    assert_continues(&voices, &pattern, &[3, 6]);
    // The new server played them.
    for voice in &voices[count..voices.len() - 1] {
        assert_eq!(session.heard.about("/n_go", voice.id).len(), 1, "{voice:?}");
    }
}

#[test]
fn a_paused_pattern_ends_if_scsynth_does_not_come_back() {
    let library = library("export default pattern({ bpm: 240 }, [sound('hold').play('x')])");
    for is_pausing in [false, true] {
        let mut session = Session::start(&library, &request(Preview::Stereo));
        session.wait_for_bar((1, 1));
        let path = library.path().join("stand-ins/scsynth");
        let working = fs::read_to_string(&path).unwrap();
        fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
        session.transport().pause();
        if !is_pausing {
            session.wait_for_pause();
        }
        crash(&library);
        let lines = session.finish(Reason::Failed);
        assert!(
            matches!(lines.last(), Some(Line::Error { .. })),
            "{lines:?}"
        );
        fs::write(&path, working).unwrap();
    }
}

/// The processor time that this program has used.
fn used() -> Duration {
    let pid = std::process::id().to_string();
    let output = Command::new("/bin/ps")
        .args(["-o", "cputime=", "-p", &pid])
        .output()
        .unwrap();
    // As in `0:01.23`.
    let text = String::from_utf8(output.stdout).unwrap();
    let parts = text.trim().split(':');
    let seconds = parts.fold(0.0, |sum, part| sum * 60.0 + part.parse::<f64>().unwrap());
    Duration::from_secs_f64(seconds)
}

#[test]
fn a_pause_takes_next_to_no_processor_time() {
    // Steps of 3 seconds, so there is time to look at each part.
    let library = library("export default pattern({ bpm: 5 }, [sound('hold').play('x-')])");
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    sleep(100);
    session.transport().pause();
    let before = used();
    sleep(2000);
    let pausing = used() - before;
    assert_eq!(session.phase(), Phase::Pausing);
    session.wait_for_pause();
    let before = used();
    sleep(2000);
    let paused = used() - before;
    println!("pausing: {pausing:?}, paused: {paused:?}");
    // A loop that never waits would take all of it.
    assert!(pausing.max(paused) < Duration::from_millis(500));
    session.finish(Reason::Interrupted);
}

#[test]
fn sounds_have_no_transport() {
    let library = library("export const one = sound('blip')");
    let request = Request {
        sound: Some("one"),
        ..request(Preview::Digitakt)
    };
    let mut session = Session::start(&library, &request);
    assert!(session.transport.is_none());
    session.finish(Reason::Finished);
}

/// The levels as they are now, and whether more are to come.
fn levels(session: &Session) -> (Vec<Option<f32>>, bool) {
    let reading = session.meter.look(osc::now()).unwrap();
    (reading.levels, reading.is_live)
}

fn is_near(level: Option<f32>, expected: f32) -> bool {
    level.is_some_and(|level| (level - expected).abs() < 0.1 * expected)
}

/// The RMS of `blip`.
const TONE: f32 = 0.070_71;

/// All of these are muted, and yet measured.
#[test]
fn the_meter_follows_a_pattern_and_starts_afresh_after_a_pause() {
    // A bar takes two seconds. The long hit goes on for half a second of the next
    // bar, and the short one starts with that bar.
    let library = library(
        "export default pattern({ bpm: 120 }, [
            sound('blip', { length: 1.5 }).play('.... .... x... ....'),
            sound('blip', { length: 0.4 }).play('x... .... .... ....'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_step(2, 7.5);
    // The long one alone for a second, both, and then silence.
    let (before, is_live) = levels(&session);
    assert!(is_live);
    assert_eq!(before.len(), 40);
    let all = |columns: &[Option<f32>], level| columns.iter().all(|l| is_near(*l, level));
    assert!(all(&before[3..20], TONE), "{before:?}");
    let both = 2.0 * TONE;
    assert!(all(&before[23..28], both), "{before:?}");
    let is_silent = |level: &Option<f32>| level.is_some_and(|level| level < 1e-3);
    assert!(before[34..].iter().all(is_silent), "{before:?}");

    // On the step after the next hit.
    session.wait_for_step(2, 9.2);
    session.transport().pause();
    let (step, _) = session.wait_for_pause();
    let held = levels(&session);
    assert!(!held.1);
    assert!(
        held.0.iter().flatten().any(|level| *level > 0.05),
        "{held:?}"
    );
    sleep(500);
    assert_eq!(levels(&session), held);

    session.resume(step);
    // From before the step until now, there is nothing of what was before.
    let (fresh, is_live) = levels(&session);
    assert!(is_live);
    let count = fresh.iter().flatten().count();
    assert!(count <= 3, "{fresh:?}");
    assert!(
        fresh.iter().flatten().all(|level| *level < 1e-3),
        "{fresh:?}"
    );
    sleep(1000);
    let count = levels(&session).0.iter().flatten().count();
    assert!((17..=24).contains(&count), "{count}");
    session.finish(Reason::Interrupted);
}

#[test]
fn the_meter_has_the_louder_channel_and_only_silence_for_rests() {
    let library = library("export default pattern({ bpm: 240 }, [sound('blip').play('....')])");
    // Only on the right, and only on the left.
    let panned = BLIP.replace("! 2)", "* [pan > 0, pan < 0])");
    let panned = panned.replace("length = 0.2|", "length = 0.2, pan = 0|");
    let panned = panned.replace("\\blip", "\\panned");
    let panned = panned.replace("(specs: (", "(specs: (pan: [-1, 1], ");
    fs::write(library.path().join("engines/panned.scd"), panned).unwrap();
    let mut session = Session::start(&library, &request(Preview::Stereo));
    session.wait_for_bar((3, 1));
    let (rests, _) = levels(&session);
    assert!(rests.iter().flatten().count() > 30, "{rests:?}");
    assert!(
        rests.iter().flatten().all(|level| *level == 0.0),
        "{rests:?}"
    );
    session.finish(Reason::Interrupted);

    for pan in [-1, 1] {
        let js = format!("export const one = sound('panned', {{ pan: {pan}, length: 0.5 }})");
        fs::write(library.path().join("main.js"), js).unwrap();
        let request = Request {
            sound: Some("one"),
            ..request(Preview::Stereo)
        };
        let mut session = Session::start(&library, &request);
        session.finish(Reason::Finished);
        let (trace, _) = levels(&session);
        let loud = trace.iter().filter(|level| is_near(**level, TONE)).count();
        assert!((8..=10).contains(&loud), "{pan}: {trace:?}");
    }
}

#[test]
fn a_sound_leaves_the_trace_of_its_whole_length() {
    let library = library("");
    let trace = |js: &str, name: &str| {
        fs::write(library.path().join("main.js"), js).unwrap();
        let request = Request {
            sound: Some(name),
            ..request(Preview::Digitakt)
        };
        let mut session = Session::start(&library, &request);
        session.finish(Reason::Finished);
        let reading = session.meter.look(osc::now());
        if let Some(reading) = &reading {
            assert!(!reading.is_live);
            assert_eq!(reading.sound.as_deref(), Some(name));
        }
        reading
    };
    let loud = |levels: &[Option<f32>]| {
        let is_loud = |level: &&Option<f32>| level.is_some_and(|level| level > 0.01);
        // Its start is in the first two columns, however short it is.
        assert!(
            levels[..2].iter().any(|level| is_loud(&level)),
            "{levels:?}"
        );
        levels.iter().filter(is_loud).count()
    };
    // Which part of a report they fall into is up to chance.
    for (length, columns) in [(0.02, 1..=2), (0.2, 4..=6), (0.8, 16..=18)] {
        let js = format!("export const one = sound('blip', {{ length: {length} }})");
        let reading = trace(&js, "one").unwrap();
        assert_eq!(reading.column, Duration::from_millis(50));
        let count = loud(&reading.levels);
        assert!(columns.contains(&count), "{length}: {count}, {reading:?}");
        // Not much more than the sound.
        assert!(reading.levels.len() <= count + 5, "{length}: {reading:?}");
    }
    // Too long for two seconds.
    let reading = trace("export const long = sound('blip', { length: 3 })", "long").unwrap();
    assert_eq!(reading.column, Duration::from_millis(100));
    let count = loud(&reading.levels);
    assert!((30..=32).contains(&count), "{count}, {reading:?}");

    // The sounds of a batch have none.
    let batch = "export const set = [1, 2].map(() => sound('blip'))";
    assert_eq!(trace(batch, "set"), None);
}
