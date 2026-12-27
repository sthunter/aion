use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aion_engine::diagnostic::Severity;
use aion_engine::js::{Evaluation, Limits, evaluate, evaluate_with};
use aion_engine::pattern::{Event, Params, Pattern, SYNTH_SEED_LIMIT, merge};
use aion_engine::report::Error;
use tempfile::TempDir;

const EXAMPLE: &str = r#"export const kick = sound("kick", { decay: 0.4, drive: 0.2 })
export const hat  = sound("hat",  { tone: 8000 })

export default pattern({ bpm: 128 }, [
  kick.play("x... x... x... x..."),
  hat.play("..x. ..x. ..x. ..x."),
])
"#;

fn library(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in files {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    dir
}

fn eval_files(files: &[(&str, &str)]) -> Result<Evaluation, Error> {
    evaluate(library(files).path(), Path::new(files[0].0))
}

fn eval(source: &str) -> Evaluation {
    eval_files(&[("main.js", source)]).unwrap_or_else(|e| panic!("{e}: {:?}", e.diagnostics))
}

fn eval_pattern(source: &str) -> Pattern {
    eval(source).pattern.expect("a default export")
}

/// The file, line and message of the only diagnostic.
fn problem(result: Result<Evaluation, Error>) -> (String, Option<u32>, String) {
    let error = result.expect_err("evaluation should fail");
    assert_eq!(error.diagnostics.len(), 1, "{error:?}");
    let diagnostic = error.diagnostics.into_iter().next().unwrap();
    assert_eq!(diagnostic.severity, Severity::Error);
    (
        diagnostic.file.expect("a file"),
        diagnostic.line,
        diagnostic.message,
    )
}

#[track_caller]
fn assert_problem(source: &str, line: u32, expected: &str) {
    assert_problem_in(&[("main.js", source)], "main.js", line, expected);
}

#[track_caller]
fn assert_problem_in(files: &[(&str, &str)], file: &str, line: u32, expected: &str) {
    let (found_file, found_line, message) = problem(eval_files(files));
    assert!(message.contains(expected), "{message}");
    assert_eq!(
        (found_file.as_str(), found_line),
        (file, Some(line)),
        "{message}"
    );
}

fn params(entries: &[(&str, f64)]) -> Params {
    entries.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

fn times(pattern: &Pattern) -> Vec<f64> {
    pattern.events.iter().map(|e| e.time).collect()
}

fn seeds(pattern: &Pattern, cycle: u64) -> Vec<u32> {
    pattern.events.iter().map(|e| e.synth_seed(cycle)).collect()
}

fn sound_values(evaluation: &Evaluation, name: &str) -> Vec<f64> {
    let named = evaluation.sounds.iter().find(|s| s.name == name).unwrap();
    named.sound.params.values().copied().collect()
}

#[test]
fn the_example_gives_the_expected_events() {
    let evaluation = eval(EXAMPLE);
    let names: Vec<_> = evaluation.sounds.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["hat", "kick"]);
    assert_eq!(evaluation.sounds[1].sound.duration, None);
    assert!(evaluation.batches.is_empty());

    let pattern = evaluation.pattern.unwrap();
    let structure = &pattern.structure;
    assert_eq!(
        (structure.bpm, structure.bars, structure.swing),
        (128.0, 1, 50.0)
    );
    assert_eq!(structure.tracks.len(), 2);
    assert_eq!(structure.tracks[0].steps.len(), 16);
    assert_eq!(structure.cycle_seconds(), 1.875);

    // A 16th at 128 BPM is exactly 0.1171875 seconds.
    let events: Vec<_> = pattern
        .events
        .iter()
        .map(|e| (e.time, e.track, e.step, &*e.engine))
        .collect();
    let expected: Vec<_> = (0..4)
        .flat_map(|beat| {
            let start = f64::from(beat) * 0.46875;
            [
                (start, 0, beat * 4, "kick"),
                (start + 0.234375, 1, beat * 4 + 2, "hat"),
            ]
        })
        .collect();
    assert_eq!(events, expected);
    assert_eq!(
        *pattern.events[0].base,
        params(&[("decay", 0.4), ("drive", 0.2)])
    );
    assert!(pattern.events[0].overrides.is_empty());
}

#[test]
fn swing_delays_every_second_16th() {
    let source = |swing: &str| {
        format!(r#"export default pattern({{ bpm: 150{swing} }}, [sound("hat").play("xxxx")])"#)
    };
    // A 16th at 150 BPM is 0.1 seconds.
    let straight = times(&eval_pattern(&source("")));
    let swung = times(&eval_pattern(&source(", swing: 60")));
    assert_eq!(straight.len(), 16);
    for (step, (straight, swung)) in straight.iter().zip(&swung).enumerate() {
        let on_grid = step as f64 * 0.1;
        let delay = if step % 2 == 1 { 0.02 } else { 0.0 };
        assert!((straight - on_grid).abs() < 1e-12, "step {step}");
        assert!((swung - on_grid - delay).abs() < 1e-12, "step {step}");
    }
}

#[test]
fn events_are_sorted_by_time_then_track_and_tracks_repeat_over_all_bars() {
    let pattern = eval_pattern(
        r#"const s = sound("hat")
export default pattern({ bpm: 120, bars: 2, swing: 80 }, [s.play("xx."), s.play("x")])"#,
    );
    assert_eq!(pattern.structure.steps(), 32);
    assert_eq!(pattern.structure.tracks[0].steps.len(), 3);
    let order: Vec<_> = pattern.events.iter().map(|e| (e.step, e.track)).collect();
    let expected: Vec<_> = (0..32)
        .flat_map(|step| [(step, 0), (step, 1)])
        .filter(|(step, track)| *track == 1 || step % 3 != 2)
        .collect();
    assert_eq!(order, expected);
    assert!(times(&pattern).is_sorted());
}

#[test]
fn midi_tracks_give_notes_and_leave_the_sounds_alone() {
    let text = |midi: &str| {
        format!(
            "const k = sound('kick', {{}}, {{ seed: 3 }})
            export default pattern({{ bpm: 60, swing: 60 }}, [{midi} k.play('x.x.')])"
        )
    };
    let pattern = eval_pattern(&text(
        "midi(10).play([{ note: 36 }, { velocity: 1 }, null, null]),
        midi(2, { note: 0 }).play('x...............'),",
    ));
    let notes: Vec<_> = pattern.notes[..4]
        .iter()
        .map(|n| (n.time, n.track, n.step, n.channel, n.note, n.velocity))
        .collect();
    let expected = [
        (0.0, 0, 0, 10, 36, 100),
        (0.0, 1, 0, 2, 0, 100),
        (0.3, 0, 1, 10, 60, 1),
        (1.0, 0, 4, 10, 36, 100),
    ];
    assert_eq!(notes, expected);
    assert_eq!(pattern.notes.len(), 9);
    assert!(pattern.structure.has_midi());
    // The sounds are the same as without.
    let alone = eval_pattern(&text(""));
    assert!(!alone.structure.has_midi());
    assert_eq!(times(&pattern), times(&alone));
    assert!(pattern.events.iter().all(|event| event.track == 2));
}

#[test]
fn overrides_stay_apart_from_base_params_and_win_when_merged() {
    let pattern = eval_pattern(
        r#"const bass = sound("bass", { cutoff: 400, decay: 0.3 }, { duration: 0.5 })
export default pattern({ bpm: 120 }, [bass.play([{}, null, { cutoff: 900, glide: 0.1 }, null])])"#,
    );
    let hit = &pattern.events[1];
    assert_eq!(hit.step, 2);
    assert_eq!(hit.duration, Some(0.5));
    assert_eq!(*hit.base, params(&[("cutoff", 400.0), ("decay", 0.3)]));
    assert_eq!(*hit.overrides, params(&[("cutoff", 900.0), ("glide", 0.1)]));
    let merged = params(&[("cutoff", 900.0), ("decay", 0.3), ("glide", 0.1)]);
    assert_eq!(hit.params(), merged);
    assert_eq!(merge(&hit.base, &hit.overrides), merged);
    assert_eq!(pattern.events[0].params(), *hit.base);
}

#[test]
fn seeds_change_synth_seeds_but_not_rng() {
    let source = |pattern_seed: u32, sound_seed: u32| {
        format!(
            r#"const r = rng(5)
export const s = sound("hat", {{ a: r(), b: Math.random() }}, {{ seed: {sound_seed} }})
export default pattern({{ bpm: 120, seed: {pattern_seed} }}, [s.play("xxxx"), s.play("xxxx")])"#
        )
    };
    let first = eval(&source(1, 1));
    assert_eq!(first, eval(&source(1, 1)));

    let original = seeds(first.pattern.as_ref().unwrap(), 1);
    let mut distinct = original.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), 32, "each track and step has its own seed");
    assert!(original.iter().all(|seed| *seed < SYNTH_SEED_LIMIT));

    for changed in [eval(&source(2, 1)), eval(&source(1, 2))] {
        let other = seeds(changed.pattern.as_ref().unwrap(), 1);
        assert!(original.iter().zip(&other).all(|(a, b)| a != b));
        assert_eq!(sound_values(&first, "s"), sound_values(&changed, "s"));
    }
}

#[test]
fn synth_seeds_do_not_change_between_releases() {
    let pattern = eval_pattern(
        r#"export default pattern({ bpm: 120, seed: 7 }, [sound("hat", {}, { seed: 3 }).play("x.......")])"#,
    );
    assert_eq!(seeds(&pattern, 1), PINNED_SEEDS);
}

#[test]
fn rng_depends_only_on_its_seed() {
    let draws = r#"const draw = (r) => ({ a: r(), b: r(), c: r() })
export const one = sound("x", draw(rng(1)))
export const two = sound("x", draw(rng(2)))
"#;
    let plain = eval(draws);
    let noisy = format!("import \"./lib/noisy.js\"\n{draws}");
    let imported = eval_files(&[
        ("main.js", &noisy),
        (
            "lib/noisy.js",
            "const r = rng(1); for (let i = 0; i < 9; i++) { r(); rng(2)(); Math.random() }
export const one = sound('x', { a: rng(1)() })",
        ),
    ])
    .unwrap();

    let one = sound_values(&plain, "one");
    assert_eq!(one, sound_values(&imported, "one"));
    assert_eq!(sound_values(&plain, "two"), sound_values(&imported, "two"));
    assert_ne!(one, sound_values(&plain, "two"));
    assert!(one.iter().all(|v| (0.0..1.0).contains(v)));
    assert!(one[0] != one[1] && one[1] != one[2]);
    // The sequence itself is part of what makes a library reproducible.
    assert_eq!(one, PINNED_RNG);
}

#[test]
fn a_batch_is_named_by_position_and_usable_in_a_pattern() {
    let evaluation = eval(
        r#"const r = rng(1)
export const kicks = []
for (let i = 0; i < 12; i++) kicks.push(sound("kick", { index: i, decay: 0.1 + r() }))
export default pattern({ bpm: 120 }, [kicks[2].play("x...............")])"#,
    );
    assert!(evaluation.sounds.is_empty());
    let [batch] = &evaluation.batches[..] else {
        panic!("{:?}", evaluation.batches);
    };
    assert_eq!(batch.name, "kicks");
    assert_eq!(batch.sounds.len(), 12);
    for (index, named) in batch.sounds.iter().enumerate() {
        assert_eq!(named.name, format!("kicks-{}", index + 1));
        assert_eq!(named.sound.params["index"], index as f64);
    }
    for (named, random) in batch.sounds.iter().zip(PINNED_RNG) {
        assert_eq!(named.sound.params["decay"], 0.1 + random);
    }
    let event = &evaluation.pattern.unwrap().events[0];
    assert_eq!(event.base, batch.sounds[2].sound.params);
}

#[test]
fn a_batch_may_only_hold_sounds() {
    assert_problem(
        "const s = sound('kick')\n\nexport const kicks = [s, 3]",
        3,
        "kicks[1] is 3",
    );
    assert_problem(
        "const kicks = [\n  sound('kick').play('x'),\n]\nexport { kicks }",
        1,
        "kicks[0] is a track",
    );
}

#[test]
fn vary_changes_seeds_per_cycle_and_repeats_per_run() {
    let source = r#"const fixed = sound("hat")
const varied = sound("hat", {}, { vary: true })
export default pattern({ bpm: 120 }, [fixed.play("x..."), varied.play("x...")])"#;
    let pattern = eval_pattern(source);
    let again = eval_pattern(source);
    let of_track = |pattern: &Pattern, track: usize, cycle: u64| -> Vec<u32> {
        let hits = pattern.events.iter().filter(|e| e.track == track);
        hits.map(|e| e.synth_seed(cycle)).collect()
    };
    assert_eq!(of_track(&pattern, 0, 1), of_track(&pattern, 0, 2));
    let (first, second) = (of_track(&pattern, 1, 1), of_track(&pattern, 1, 2));
    assert!(first.iter().zip(&second).all(|(a, b)| a != b));
    assert_eq!(first, of_track(&again, 1, 1));
    assert_eq!(second, of_track(&again, 1, 2));
}

#[test]
fn a_varied_seed_stays_in_range() {
    let pattern = eval_pattern(
        r#"export default pattern({ bpm: 120 }, [sound("hat", {}, { vary: true }).play("x")])"#,
    );
    let event = Event {
        base_seed: SYNTH_SEED_LIMIT - 1,
        ..pattern.events[0].clone()
    };
    assert_eq!(event.synth_seed(1), 0);
    assert_eq!(event.synth_seed(u64::MAX), SYNTH_SEED_LIMIT - 2);
}

#[test]
fn the_clock_is_unavailable() {
    assert_problem("\nDate.now()", 2, "Date is not defined");
    assert_problem("performance.now()", 1, "performance is not defined");
}

#[test]
fn files_import_from_the_library() {
    let evaluation = eval_files(&[
        (
            "patterns/main.js",
            "import { kick } from '../sounds/kick.js'\nexport { kick }",
        ),
        (
            "sounds/kick.js",
            "import { decay } from './decay.js'\nexport const kick = sound('kick', { decay })",
        ),
        ("sounds/decay.js", "export const decay = 0.25"),
    ])
    .unwrap();
    assert_eq!(sound_values(&evaluation, "kick"), [0.25]);
}

#[test]
fn imports_outside_the_library_are_refused() {
    let dir = library(&[
        ("outside.js", "export const x = 1"),
        ("lib/up.js", "\nimport { x } from '../outside.js'"),
        ("lib/link.js", "import { x } from './linked.js'"),
        ("lib/dynamic.js", "await import('../outside.js')"),
        ("lib/data.js", "import './data.txt'"),
        ("lib/data.txt", ""),
        ("lib/missing.js", "import {\n  x,\n} from './nothing.js'"),
        ("lib/bare.js", "// import 'fs'\nimport fs from 'fs'"),
    ]);
    let root = dir.path().join("lib");
    std::os::unix::fs::symlink("../outside.js", root.join("linked.js")).unwrap();
    let absolute = format!("import '{}/outside.js'", dir.path().display());
    std::fs::write(root.join("absolute.js"), absolute).unwrap();

    for (file, line, expected) in [
        ("up.js", Some(2), "outside the library"),
        ("link.js", Some(1), "outside the library"),
        ("absolute.js", Some(1), "starting with ./ or ../"),
        ("data.js", Some(1), "not a .js file"),
        ("missing.js", Some(3), "no such file"),
        ("bare.js", Some(2), "starting with ./ or ../"),
        ("dynamic.js", None, "outside the library"),
    ] {
        let (found, found_line, message) = problem(evaluate(&root, Path::new(file)));
        assert!(message.contains(expected), "{file}: {message}");
        assert_eq!((found.as_str(), found_line), (file, line), "{message}");
    }

    let (_, _, message) = problem(evaluate(&root, Path::new("../outside.js")));
    assert!(message.contains("outside the library"), "{message}");
    assert!(evaluate(&root, &root.join("nothing.js")).is_err());
}

fn small_limits() -> Limits {
    Limits {
        time: Duration::from_millis(300),
        memory: 16 << 20,
    }
}

#[test]
fn endless_work_is_stopped() {
    for source in [
        "while (true) {}",
        "const a = []\nfor (;;) a.at(0)",
        "try { for (;;) {} } finally { for (;;) {} }",
        "const f = () => { Promise.resolve().then(f) }\nf()",
        "const f = async () => { for (;;) await 0 }\nf()",
        "/^(a+)+$/.test('a'.repeat(40) + 'b')",
        // A built-in function that does not check the time limit.
        "[].lastIndexOf.call({ length: 2 ** 53 - 1 }, 1)",
    ] {
        let dir = library(&[("main.js", source)]);
        let started = Instant::now();
        let result = evaluate_with(dir.path(), Path::new("main.js"), small_limits());
        assert!(started.elapsed() < Duration::from_secs(10), "{source}");
        let (file, line, message) = problem(result);
        assert!(message.contains("stopped after 0.3"), "{source}: {message}");
        assert_eq!((file.as_str(), line), ("main.js", None), "{source}");
    }

    // The file is known even when the loop is in an import.
    let dir = library(&[
        ("main.js", "import { spin } from './spin.js'\nspin()"),
        ("spin.js", "export const spin = () => { for (;;) {} }"),
    ]);
    let (file, _, _) = problem(evaluate_with(
        dir.path(),
        Path::new("main.js"),
        small_limits(),
    ));
    assert_eq!(file, "spin.js");
}

#[test]
fn excessive_memory_use_is_stopped() {
    for source in [
        "const a = []; for (;;) a.push([a.length])",
        "const a = []; for (;;) a.push('x'.repeat(2 ** 20 + a.length))",
        "new Array(2 ** 28).fill(0)",
        "const a = []; for (;;) a.push(sound('kick', { decay: a.length }))",
        "const a = []; for (;;) a.push(() => a)",
        "const m = new Map(); for (let i = 0; ; i++) m.set('k' + i, { i })",
        "new Uint8Array(2 ** 30)",
        "const a = []; try { for (;;) a.push({}) } catch { for (;;) a.push({ a }) }",
        "const f = async () => { const a = []; for (;;) a.push(new Promise(() => {})) }; await f()",
    ] {
        let dir = library(&[("main.js", source)]);
        let limits = Limits {
            time: Duration::from_secs(20),
            ..small_limits()
        };
        let result = evaluate_with(dir.path(), Path::new("main.js"), limits);
        let (_, _, message) = problem(result);
        assert!(message.contains("16 MB of memory"), "{source}: {message}");
    }
}

#[test]
fn running_out_of_memory_at_any_point_is_an_error_and_not_a_crash() {
    let dir = library(&[("main.js", EXAMPLE)]);
    let run = |memory| {
        let limits = Limits {
            memory,
            ..Limits::default()
        };
        evaluate_with(dir.path(), Path::new("main.js"), limits)
    };
    let mut failures = 0;
    for memory in (1..).map(|n| n * 5_000) {
        match run(memory) {
            Ok(_) => break,
            Err(error) => assert_ne!(error.code, "internal", "{memory} bytes: {error:?}"),
        }
        failures += 1;
    }
    assert!(failures > 10, "{failures}");
}

#[test]
fn endless_recursion_is_stopped() {
    assert_problem("const f = () => f() + 1\nf()", 1, "call stack");
}

#[test]
fn a_promise_that_never_settles_is_reported() {
    let (_, _, message) = problem(eval_files(&[("main.js", "await new Promise(() => {})")]));
    assert!(message.contains("never finished"), "{message}");
}

#[test]
fn syntax_errors_report_file_and_line() {
    assert_problem("const a = 1\nconst b = = 2\n", 2, "");
    assert_problem_in(
        &[
            ("main.js", "\n\nimport './lib/broken.js'"),
            ("lib/broken.js", "export const a = 1\n\nlet let = }"),
        ],
        "lib/broken.js",
        3,
        "",
    );
    assert_problem_in(
        &[
            ("main.js", "// nope\nimport {\n  nope,\n} from './lib/a.js'"),
            ("lib/a.js", "export const a = 1"),
        ],
        "main.js",
        3,
        "nope",
    );
}

#[test]
fn exporting_an_undeclared_name_reports_file_and_line() {
    assert_problem_in(
        &[
            ("main.js", "import './lib/a.js'"),
            ("lib/a.js", "const a = 1\nexport { nope }"),
        ],
        "lib/a.js",
        2,
        "'nope' does not exist",
    );
}

#[test]
fn runtime_errors_report_file_and_line() {
    assert_problem("const a = null\n\na.b()", 3, "null");
    assert_problem(
        "const f = () => {\n  throw new Error('oops')\n}\nf()",
        2,
        "oops",
    );
    assert_problem("await 0\nthrow new Error('late')", 2, "late");
    assert_problem_in(
        &[
            ("main.js", "import { make } from './lib/a (1).js'\n\nmake()"),
            (
                "lib/a (1).js",
                "export const make = () => {\n  return sound(5)\n}",
            ),
        ],
        "lib/a (1).js",
        2,
        "the engine must be a name, got 5",
    );
    let (file, _, message) = problem(eval_files(&[("main.js", "throw 'plain'")]));
    assert_eq!(file, "main.js");
    assert!(message.contains("\"plain\""), "{message}");
}

#[test]
fn unknown_step_characters_report_their_line() {
    assert_problem(
        "const kick = sound('kick')\nexport default pattern({ bpm: 128 }, [\n  kick.play('x...'),\n  kick.play('x..q'),\n])",
        4,
        "unknown step character \"q\" at position 4",
    );
}

#[test]
fn wrong_arguments_report_their_line() {
    for (call, expected) in [
        ("sound()", "engine must be a name, got undefined"),
        ("sound('a', 1)", "params must be an object of numbers"),
        ("sound('a', { b: '1' })", "b must be a finite number"),
        ("sound('a', { b: 0 / 0 })", "b must be a finite number"),
        ("sound('a', {}, { duration: 0 })", "duration must be"),
        (
            "sound('a', {}, { seed: 1.5 })",
            "seed must be a whole number",
        ),
        ("sound('a', {}, { vary: 1 })", "vary must be true or false"),
        ("sound('a', {}, { length: 1 })", "unknown option length"),
        ("sound('a').play()", "steps must be a string or an array"),
        ("sound('a').play('  ')", "no steps"),
        ("sound('a').play([null, 1])", "step 2 must be null"),
        (
            "sound('a').play([{ b: null }])",
            "b must be a finite number",
        ),
        ("sound('a').play([sound('b')])", "got a sound"),
        ("midi()", "channel must be a whole number from 1 to 16"),
        ("midi(0)", "channel must be a whole number from 1 to 16"),
        ("midi(17)", "channel must be a whole number from 1 to 16"),
        ("midi(1.5)", "channel must be a whole number from 1 to 16"),
        ("midi('1')", "channel must be a whole number from 1 to 16"),
        ("midi(1, 60)", "options must be an object"),
        ("midi(1, { velocity: 1 })", "unknown option velocity"),
        (
            "midi(1, { note: 128 })",
            "note must be a whole number from 0 to 127",
        ),
        ("midi(1).play()", "steps must be a string or an array"),
        ("midi(1).play('y')", "unknown step character"),
        ("midi(1).play([1])", "step 1 must be null"),
        (
            "midi(1).play([null, { note: -1 }])",
            "step 2: note must be a whole number from 0 to 127",
        ),
        (
            "midi(1).play([{ velocity: 0 }])",
            "step 1: velocity must be a whole number from 1 to 127",
        ),
        ("midi(1).play([{ decay: 1 }])", "unknown option decay"),
        (
            "pattern({ bpm: 99 }, [midi(1)])",
            "track 1 must be the result of .play(steps)",
        ),
        ("rng()", "seed must be a whole number"),
        ("pattern()", "options must be an object"),
        ("pattern({}, [])", "bpm must be a number"),
        ("pattern({ bpm: 0 }, [])", "bpm must be a number"),
        ("pattern({ bpm: 99, bars: 0 }, [])", "bars must be"),
        ("pattern({ bpm: 99, swing: 0.6 }, [])", "swing must be"),
        ("pattern({ bpm: 99, seed: 'a' }, [])", "seed must be"),
        ("pattern({ bpm: 99 })", "tracks must be an array"),
        ("pattern({ bpm: 99 }, [sound('a')])", "track 1 must be"),
        (
            "pattern({ bpm: 99 }, [sound('a').play('x'.repeat(17))])",
            "set bars to 2",
        ),
        (
            "pattern({ bpm: 99, bars: 256 }, Array(999).fill(sound('a').play('x')))",
            "too large",
        ),
    ] {
        assert_problem(&format!("const a = 1\n\n{call}"), 3, expected);
    }
}

#[test]
fn a_call_over_several_lines_is_reported_where_it_starts() {
    let tracks =
        "const k = sound('k')\nexport default pattern({ bpm: BPM }, [\n  k.play('x'),\n  k,\n])";
    assert_problem(&tracks.replace("BPM", "0"), 2, "bpm must be");
    assert_problem(&tracks.replace("BPM", "99"), 2, "track 2 must be");
    assert_problem("sound(\n  'k',\n  { a: 'b' },\n)", 1, "a must be");
    assert_problem(
        "const k = sound('k')\nk\n  .play([\n    null,\n    { a: [].length },\n    { b: '' },\n  ])",
        3,
        "step 3: b must be",
    );
    // Called by another name.
    assert_problem("const s = sound\n\ns(1)", 3, "engine must be");
}

#[test]
fn a_correct_line_is_not_replaced_by_another_call() {
    assert_problem(
        "const kick = sound('kick'); kick.play('q')",
        1,
        "unknown step",
    );
    // Each file has a valid call to the same function earlier on.
    let first = "const kick = sound('kick', { decay: 0.4 });\n\n";
    for (rest, line, expected) in [
        ("['snare', 'hat'].map(sound)", 3, "got 0"),
        ("const s = sound\ns(1)", 4, "engine must be"),
        (
            "const s = sound\ns(\n  'a',\n  { b: [].c },\n)",
            4,
            "b must be",
        ),
        ("const s = sound\nkick.play('x', s(1))", 4, "engine must be"),
        (
            "pattern({ bpm: 99 }, [\n  kick['play']('q'),\n])",
            4,
            "unknown step",
        ),
        (
            "pattern({ bpm: 99 }, [\n  sound(\n    'a',\n    {},\n  ).play('q'),\n])",
            7,
            "unknown step",
        ),
        ("sound.call(null, 1)", 3, "engine must be"),
        ("sound(...[1])", 3, "engine must be"),
        ("kick.play?.(\n  'q'\n)", 3, "unknown step"),
        ("kick['play'](\n  'q'\n)", 3, "unknown step"),
        ("sound('a').play('x'); sound(\n  1)", 3, "engine must be"),
        (
            "kick.play('x'); kick\n  .play(\n  'é', { q: {} })",
            4,
            "unknown step",
        ),
        ("const é = 'é'; [é, sound(\n  kick)]", 3, "got a sound"),
    ] {
        assert_problem(&format!("{first}{rest}"), line, expected);
    }
}

#[test]
fn calling_something_that_is_not_a_function_reports_where_the_call_starts() {
    assert_problem(
        "const kick = sound('kick')\nkick.ply(\n  'x...',\n)",
        2,
        "not a function",
    );
}

#[test]
fn comments_strings_and_local_variables_are_not_mistaken_for_the_line() {
    assert_problem(
        "const k = sound('k')\nk.play(\n  // same as play(\"x...\")\n  /* play( */ 'q', {}, 'play(', `play(${1}`,\n)",
        2,
        "unknown step",
    );
    let make = "const make = () => {\n  const kicks = [sound('a')]\n  return kicks\n}\n";
    let lib = "export const kicks = [3]";
    for (export, line) in [
        ("export const kicks = [...make(), 3]", 5),
        ("/*\nexport const kicks = 1\n*/ export const kicks = [3]", 7),
        ("`\nexport const kicks = ${1}`\nexport const kicks = [3]", 7),
        ("export const a = 1,\n  kicks = [3]", 6),
        ("export const {\n  kicks } = { kicks: [3] }", 6),
        ("let kicks\nkicks = [3]\nexport { kicks }", 5),
        ("const list = [3]\nexport {\n  list as kicks,\n}", 5),
        ("export { kicks } from './lib.js'\nconst other = 1", 5),
        ("export * from './lib.js'", 5),
    ] {
        let files = [("main.js", &*format!("{make}{export}")), ("lib.js", lib)];
        assert_problem_in(&files, "main.js", line, "only hold sounds");
    }
    assert_problem(
        "const f = () => {\n  // export default\n}\nexport default f",
        4,
        "default export must be",
    );
    assert_problem(
        "const s = `\nimport './nothing.js'`\nimport './nothing.js'",
        3,
        "no such file",
    );
}

#[test]
fn errors_in_promises_nothing_waits_for_are_reported() {
    let build = "const kicks = []\nconst build = async () => {\n  kicks.push(sound('k'))\n  await 0\n  throw new Error('lost')\n}\n";
    assert_problem(&format!("{build}build()\nexport {{ kicks }}"), 5, "lost");
    assert_problem(
        "Promise.resolve().then(() => {\n  sound(1)\n})",
        2,
        "engine must",
    );
    assert_problem_in(
        &[
            ("main.js", "import './lib.js'\nexport const s = sound('k')"),
            ("lib.js", "const f = async () => { null.x }\nf()"),
        ],
        "lib.js",
        1,
        "null",
    );
    // The lost error explains the wait.
    let waits =
        "\nlet done\nconst wait = new Promise((r) => { done = r })\nbuild().then(done)\nawait wait";
    assert_problem(&format!("{build}{waits}"), 5, "lost");
    let (_, _, message) = problem(eval_files(&[("main.js", "Promise.reject('plain')")]));
    assert!(message.contains("\"plain\""), "{message}");
}

#[test]
fn handled_promise_errors_are_not_reported() {
    let evaluation = eval_files(&[
        (
            "main.js",
            "const fail = async () => { throw new Error('handled') }
fail().catch(() => {})
try { await fail() } catch {}
const late = fail()
await 0
await 0
await late.catch(() => {})
await Promise.allSettled([fail(), fail()])
await Promise.any([fail(), 1])
try { await import('./bad.js') } catch {}
try { await import('../outside.js') } catch {}
try { await import('./broken.js') } catch {}
export const kicks = []
const fill = async () => { await 0; kicks.push(sound('k')) }
fill()",
        ),
        ("bad.js", "await 0; throw new Error('handled')"),
        ("broken.js", "let let"),
    ]);
    assert_eq!(evaluation.unwrap().batches[0].sounds.len(), 1);
}

#[test]
fn repeated_sounds_are_copied_once() {
    let evaluation = eval(
        "const s = sound('x'.repeat(1000000), { a: 1 })
export const b = Array(2000).fill(s)
export const alone = s
export default pattern({ bpm: 99 }, [s.play('x'), s.play('x')])",
    );
    let engine = &evaluation.sounds[0].sound.engine;
    let sounds = &evaluation.batches[0].sounds;
    assert_eq!(sounds.len(), 2000);
    assert!(sounds.iter().all(|s| Arc::ptr_eq(&s.sound.engine, engine)));
    let pattern = evaluation.pattern.unwrap();
    assert!(
        pattern
            .events
            .iter()
            .all(|e| Arc::ptr_eq(&e.engine, engine))
    );
}

#[test]
fn large_results_count_as_memory_use() {
    let big = "const big = 'x'.repeat(1000000)\n";
    for source in [
        // Text that the values share in JavaScript, but not once copied.
        "export const b = Array.from({ length: 2000 }, () => sound(big))",
        "export const b = Array.from({ length: 2000 }, () => sound('a', { [big]: 1 }))",
        "const s = sound('a')
export default pattern({ bpm: 99, bars: 256 }, [
  s.play(Array.from({ length: 2000 }, () => ({ [big]: 1 }))),
])",
        // Tracks are copied each time they are used.
        "const p = Object.fromEntries(Array.from({ length: 20000 }, (_, i) => ['p' + i, i]))
const t = sound('a').play([p])
export default pattern({ bpm: 99 }, Array(1000).fill(t))",
    ] {
        let (_, _, message) = problem(eval_files(&[("main.js", &format!("{big}{source}"))]));
        assert!(message.contains("64 MB of memory"), "{source}: {message}");
    }
}

#[test]
fn the_default_export_must_be_a_pattern() {
    assert_problem(
        "const kick = sound('kick')\nexport default [kick.play('x')]",
        2,
        "the default export must be a pattern, got an array",
    );
}

const PINNED_SEEDS: [u32; 2] = [10973689, 2413390];
const PINNED_RNG: [f64; 3] = [0.45416540713928677, 0.15395221600293263, 0.623297922929989];

#[test]
fn named_pitches_are_frequencies_before_overrides_are_merged() {
    let evaluation = eval(
        r#"
export const bass = sound("bass", { note: "F1" })
export default pattern({ bpm: 120 }, [
  sound("bass", { freq: 55 }).play([{ note: "Gb1" }, { note: "F#1" }, {}]),
  bass.play([{ freq: 110 }]),
  sound("native", { note: 42, freq: 220 }).play([{ note: 45 }]),
])
"#,
    );
    let base = &evaluation.sounds[0].sound.params;
    assert_eq!(base.len(), 1);
    assert!((base["freq"] - 43.65).abs() < 0.01);
    let events = evaluation.pattern.unwrap().events;
    let flat = events[0].params();
    assert!((flat["freq"] - 46.25).abs() < 0.01);
    assert_eq!(flat, events[3].params());
    assert_eq!(events[6].params(), params(&[("freq", 55.)]));
    assert_eq!(events[1].params(), params(&[("freq", 110.)]));
    assert_eq!(events[2].params(), params(&[("freq", 220.), ("note", 45.)]));
}

#[test]
fn invalid_pitches_report_the_sound_or_hit() {
    for name in ["H1", "F##1", "A", "C1x", "440", ""] {
        assert_problem(
            &format!("\nsound('bass', {{ note: '{name}' }})"),
            2,
            "invalid note",
        );
    }
    assert_problem(
        "sound('bass', { note: 'A4', freq: 440 })",
        1,
        "either note or freq",
    );
    assert_problem(
        "const s = sound('bass')\ns.play([{}, { freq: 220, note: 'A3' }])",
        2,
        "step 2: use either note or freq",
    );
    assert_problem(
        "sound('bass').play([{ note: 'A9999' }])",
        1,
        "outside the frequency range",
    );
}

#[test]
fn symbol_hits_repeat_like_array_overrides() {
    let play = |steps: &str| {
        eval_pattern(&format!(
            r#"
const bass = sound("bass", {{ cutoff: 300 }})
export default pattern({{ bpm: 120 }}, [bass.play({steps})])
"#
        ))
    };
    let mapped = play(r#"".fF.", { f: { note: "F1" }, F: { note: "F2", cutoff: 470 } }"#);
    let array = play(r#"[null, { note: "F1" }, { note: "F2", cutoff: 470 }, null]"#);
    assert_eq!(mapped.events.len(), 8);
    assert_eq!(times(&mapped), times(&array));
    for (hit, expected) in mapped.events.iter().zip(&array.events) {
        assert_eq!(hit.overrides, expected.overrides);
        assert_eq!(hit.params(), expected.params());
    }
    let mixed = play("'x. 🎧', { '🎧': { cutoff: 500 } }");
    assert!(mixed.events[0].overrides.is_empty());
    assert_eq!(mixed.events[1].step, 2);
}

#[test]
fn symbol_errors_identify_bad_keys_and_overrides() {
    for key in ["x", ".", " ", "\\t", "|", "-"] {
        assert_problem(
            &format!("sound('bass').play('x', {{ '{key}': {{}} }})"),
            1,
            "is reserved",
        );
    }
    for (args, message) in [
        ("'x', []", "symbols must be an object"),
        ("[{}], {}", "requires a sound and a step string"),
        ("'x', { '': {} }", "exactly one character"),
        ("'x', { ff: {} }", "exactly one character"),
        (
            "'fF', { f: {} }",
            r#"unknown step character "F" at position 2"#,
        ),
        ("'x', { f: null }", r#"symbol "f" must be an object"#),
        ("'f', { f: { note: 'H1' } }", r#"symbol "f": invalid note"#),
        (
            "'f', { f: { cutoff: false } }",
            r#"symbol "f": cutoff must be a finite number"#,
        ),
    ] {
        assert_problem(
            &format!("const bass = sound('bass')\nbass.play({args})"),
            2,
            message,
        );
    }
    assert_problem(
        "midi(1).play('a', { a: {} })",
        1,
        "requires a sound and a step string",
    );
}

#[test]
fn visual_bars_preserve_swung_events_and_seven_step_repetition() {
    let play = |bass: &str, hat: &str| {
        eval_pattern(&format!(
            r#"export default pattern({{ bpm: 120, bars: 4, swing: 60 }}, [
  sound("bass").play(`{bass}`, {{ f: {{ note: "F1" }} }}),
  sound("hat").play(`{hat}`),
])"#
        ))
    };
    let compact = play(&".f..............".repeat(4), "x......");
    let formatted = play(&"\n  | .f.. .... .... .... |".repeat(4), "x..\t| ....");
    assert_eq!(formatted.events, compact.events);
    let hats: Vec<_> = formatted
        .events
        .iter()
        .filter(|e| e.track == 1)
        .map(|e| e.step)
        .collect();
    assert_eq!(hats, (0..64).step_by(7).collect::<Vec<_>>());
}

#[test]
fn multiline_tracks_report_empty_steps_and_bad_characters() {
    assert_problem("sound('hat').play(` |\n || `)", 1, "there are no steps");
    assert_problem(
        "sound('hat').play(`x... |\n ?`)",
        1,
        r#"unknown step character "?" at position 9"#,
    );
}

#[test]
fn hit_gates_do_not_change_the_next_hit_or_its_controls() {
    for steps in [
        "[{ duration: 0.125, amp: 0.3 }, {}]",
        "'ax', { a: { duration: 0.125, amp: 0.3 } }",
    ] {
        let pattern = eval_pattern(&format!(
            "export default pattern({{ bpm: 120 }}, [
            sound('bass', {{}}, {{ duration: 0.25 }}).play({steps}),
        ])"
        ));
        assert_eq!(pattern.events.len(), 16);
        for pair in pattern.events.as_chunks::<2>().0 {
            assert_eq!(pair[0].duration, Some(0.125));
            assert_eq!(pair[0].params(), Params::from([("amp".into(), 0.3)]));
            assert_eq!(pair[1].duration, Some(0.25));
            assert!(pair[1].params().is_empty());
        }
    }
    for (steps, expected) in [
        ("[{ duration: Infinity }]", "step 1: duration must be"),
        ("'a', { a: { duration: null } }", "duration must be"),
        ("[{ gate: 0 }]", "step 1: gate must be"),
        ("'a', { a: { gate: -1 } }", "gate must be"),
    ] {
        assert_problem(
            &format!("const bass = sound('bass')\nbass.play({steps})"),
            2,
            expected,
        );
    }
}

#[test]
fn ties_follow_swung_boundaries_on_every_repeat() {
    let straight = eval_pattern(
        "export default pattern({ bpm: 120 }, [
        sound('bass').play('............ f---', { f: { duration: 0.04 } }),
    ])",
    );
    assert_eq!(straight.events.len(), 1);
    assert_eq!(straight.events[0].duration, Some(0.5));

    let swung = eval_pattern(
        "export default pattern({ bpm: 120, swing: 60 }, [
        sound('bass', {}, { duration: 0.2 }).play('f | -- fx', { f: { gate: 0.03 } }),
    ])",
    );
    // Last repeat starts at step 15 with no room for a dash.
    for (hit, expected) in swung
        .events
        .iter()
        .zip([0.4, 0.03, 0.2, 0.35, 0.03, 0.2, 0.4, 0.03, 0.2, 0.03])
    {
        assert!((hit.duration.unwrap() - expected).abs() < 1e-9, "{hit:?}");
    }
    assert_eq!(swung.events.len(), 10);
}

#[test]
fn ties_need_a_preceding_sound_hit() {
    for steps in ["-x", "x. | -"] {
        assert_problem(
            &format!("sound('bass').play('{steps}')"),
            1,
            "must follow a hit or tie",
        );
    }
    assert_problem("midi(1).play('x-')", 1, "unknown step character");
}
