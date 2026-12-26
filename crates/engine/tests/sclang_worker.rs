//! Compiling engines and checking libraries with the installed SuperCollider.
//! `sclang` only builds SynthDefs here, so nothing makes sound.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use aion_engine::check;
use aion_engine::diagnostic::Diagnostic;
use aion_engine::engines::{Build, Compiler, ParamSpec, Specs, Status, Warp};
use aion_engine::report::Error;
use aion_engine::sclang::Limits;
use aion_engine::supercollider::{Installation, SearchEnv, resolve};
use tempfile::TempDir;

/// An engine that keeps the contract. Tests break one part of it at a time.
const NOISE: &str = r#"// A burst of filtered noise.
(
SynthDef(\noise, { |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1, decay = 0.4, tone = 800|
	var sig;
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	sig = WhiteNoise.ar * EnvGen.kr(Env.perc(0.001, decay), doneAction: 2);
	sig = LPF.ar(sig, tone) * \drive.kr(0.3, spec: [0, 1, -4]);
	sig = sig * EnvGen.kr(Env.asr(0, 1, 0.005), gate, doneAction: 2);
	Out.ar(out, (sig * amp) ! 2);
}, metadata: (specs: (
	decay: [0.05, 2, \exp, 0, 0.1, "s"],
	tone: \freq
)))
)
"#;

const CONFIG: &str = r#"{"sc_version": "3.14.1"}"#;

fn library(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "aion.json", CONFIG);
    for (name, text) in files {
        write(dir.path(), name, text);
    }
    dir
}

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn compiler_with(root: &Path, limits: Limits) -> Compiler {
    let installation = Installation {
        binaries: resolve(None, &SearchEnv::from_process()).expect("SuperCollider is installed"),
        sclang_version: "test".to_owned(),
        scsynth_version: "test".to_owned(),
    };
    Compiler::new(root, &installation, limits)
}

fn compiler(root: &Path) -> Compiler {
    compiler_with(root, Limits::default())
}

fn statuses(build: &Build) -> Vec<(&str, Status)> {
    let engines = build.engines.iter();
    engines.map(|e| (e.name.as_str(), e.status)).collect()
}

/// The names and contents of everything in the cache except the lock.
fn cache(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(root.join(".cache"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .map(|entry| {
            let name = entry.file_name().into_string().unwrap();
            (name, fs::read(entry.path()).unwrap())
        })
        .filter(|(name, _)| name != "lock")
        .collect();
    files.sort();
    files
}

fn is_running(pid: u32) -> bool {
    let mut kill = Command::new("/bin/sh");
    kill.args(["-c", "kill -0 \"$0\" 2>/dev/null", &pid.to_string()]);
    kill.status().unwrap().success()
}

fn spec(min: f64, max: f64, warp: Warp, default: f64, units: &str) -> ParamSpec {
    ParamSpec {
        min,
        max,
        warp,
        default,
        units: units.to_owned(),
    }
}

fn named(warp: &str) -> Warp {
    Warp::Named(warp.to_owned())
}

/// The diagnostics from compiling `noise.scd` with `source`.
fn problems(source: &str) -> Vec<Diagnostic> {
    let dir = library(&[("engines/noise.scd", source)]);
    let build = compiler(dir.path()).build().unwrap();
    assert_eq!(statuses(&build), [("noise", Status::Failed)]);
    assert_eq!(cache(dir.path()), []);
    for diagnostic in &build.diagnostics {
        assert_eq!(diagnostic.file.as_deref(), Some("engines/noise.scd"));
    }
    build.diagnostics
}

#[track_caller]
fn assert_problem(source: &str, line: Option<u32>, expected: &str) {
    let found = problems(source);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].message.contains(expected), "{:?}", found[0]);
    assert_eq!(found[0].line, line, "{:?}", found[0]);
}

/// Replaces part of [`NOISE`], which must be there.
#[track_caller]
fn broken(from: &str, to: &str) -> String {
    assert_eq!(NOISE.matches(from).count(), 1, "{from}");
    NOISE.replace(from, to)
}

#[test]
fn an_engine_compiles_with_its_specs() {
    let dir = library(&[("engines/noise.scd", NOISE)]);
    let build = compiler(dir.path()).build().unwrap();
    assert_eq!(build.diagnostics, []);
    assert_eq!(statuses(&build), [("noise", Status::Compiled)]);
    let expected = Specs::from([
        ("amp".to_owned(), spec(0.0, 1.0, named("amp"), 0.5, "")),
        // The control's default, not the 0.1 in the spec.
        ("decay".to_owned(), spec(0.05, 2.0, named("exp"), 0.4, "s")),
        (
            "drive".to_owned(),
            spec(0.0, 1.0, Warp::Curve(-4.0), 0.3, ""),
        ),
        (
            "tone".to_owned(),
            spec(20.0, 20000.0, named("exp"), 800.0, "Hz"),
        ),
    ]);
    assert_eq!(build.engines[0].specs.as_ref(), Some(&expected));

    let files = cache(dir.path());
    let names: Vec<_> = files.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["noise.scsyndef", "noise.specs.json"]);
    assert!(files[0].1.starts_with(b"SCgf"));
    let stored: serde_json::Value = serde_json::from_slice(&files[1].1).unwrap();
    assert_eq!(
        stored["specs"]["decay"],
        serde_json::json!({"min": 0.05, "max": 2.0, "warp": "exp", "default": 0.4, "units": "s"})
    );
}

#[test]
fn unchanged_engines_are_skipped_without_starting_sclang() {
    let dir = library(&[("engines/noise.scd", NOISE)]);
    let first = compiler(dir.path()).build().unwrap();
    let files = cache(dir.path());

    let mut again = compiler(dir.path());
    let second = again.build().unwrap();
    assert_eq!(statuses(&second), [("noise", Status::Unchanged)]);
    assert_eq!(second.engines[0].specs, first.engines[0].specs);
    assert_eq!(again.sclang_pid(), None);
    assert_eq!(cache(dir.path()), files);
}

#[test]
fn a_damaged_cache_is_compiled_again() {
    let dir = library(&[("engines/noise.scd", NOISE)]);
    let mut compiler = compiler(dir.path());
    compiler.build().unwrap();
    let files = cache(dir.path());

    for name in ["noise.scsyndef", "noise.specs.json"] {
        write(dir.path(), &format!(".cache/{name}"), "SCgf");
        let build = compiler.build().unwrap();
        assert_eq!(statuses(&build), [("noise", Status::Compiled)]);
        assert_eq!(cache(dir.path()), files);
    }
}

/// How the cache hashes, see `key` in `src/engines/cache.rs`.
fn cache_key(parts: &[&[u8]]) -> String {
    let hash = parts.iter().fold(0xcbf2_9ce4_8422_2325, |hash, part| {
        let length = (part.len() as u64).to_le_bytes();
        length.iter().chain(*part).fold(hash, |hash: u64, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        })
    });
    format!("{hash:016x}")
}

#[test]
fn an_engine_without_the_voice_control_is_refused_even_if_it_is_cached() {
    let old = broken(" voice = 0,", "").replace("\tRandID.ir(voice);\n", "");
    let dir = library(&[("engines/noise.scd", NOISE)]);
    compiler(dir.path()).build().unwrap();
    let synthdef = fs::read(dir.path().join(".cache/noise.scsyndef")).unwrap();
    let path = dir.path().join(".cache/noise.specs.json");
    let mut stored: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["synthdef"], cache_key(&[&synthdef]));

    // As if it had passed the check of a version with other rules, whose key did
    // not cover them.
    let key = cache_key(&[
        env!("CARGO_PKG_VERSION").as_bytes(),
        include_bytes!("../src/sclang/compile.scd"),
        b"test",
        old.as_bytes(),
    ]);
    stored["key"] = key.into();
    fs::write(&path, stored.to_string()).unwrap();
    write(dir.path(), "engines/noise.scd", &old);
    let build = compiler(dir.path()).build().unwrap();
    assert_eq!(statuses(&build), [("noise", Status::Failed)]);
    let messages: Vec<_> = build.diagnostics.iter().map(|d| &d.message[..]).collect();
    assert_eq!(
        messages,
        [
            "there is no control \"voice\", which keeps the noise of overlapping voices apart; add \
             voice = 0 to the arguments, and RandID.ir(voice); on a line before \
             RandSeed.ir(1, seed);"
        ]
    );

    // Does what the message says.
    let updated = old.replace("|out = 0,", "|voice = 0, out = 0,").replace(
        "\tRandSeed.ir(1, seed);",
        "\tRandID.ir(voice);\n\tRandSeed.ir(1, seed);",
    );
    write(dir.path(), "engines/noise.scd", &updated);
    let build = compiler(dir.path()).build().unwrap();
    assert_eq!(build.diagnostics, []);
}

#[test]
fn an_engine_with_a_parameter_called_voice_is_told_to_rename_it() {
    let expected = "metadata has a spec for \"voice\", but Aion sets voice itself, to another \
         number for each voice; if the engine has a parameter of that name, rename it and its \
         spec, otherwise remove the spec; then have voice = 0 in the arguments, only for \
         RandID.ir(voice); on a line before RandSeed.ir(1, seed);";
    // It kept the contract until Aion took the name.
    let old = broken(" voice = 0,", " voice = 2,")
        .replace("\tRandID.ir(voice);\n", "")
        .replace("LPF.ar(sig, tone)", "LPF.ar(sig, tone * voice)")
        .replace("tone: \\freq", "tone: \\freq, voice: [1, 5]");
    let with_id = old.replace("\tRandSeed", "\tRandID.ir(voice);\n\tRandSeed");
    let named = old
        .replace(" voice = 2,", "")
        .replace("tone * voice", "tone * \\voice.kr(2, spec: [1, 5])")
        .replace(", voice: [1, 5]", "");
    for source in [&old, &with_id, &named] {
        let messages: Vec<_> = problems(source).into_iter().map(|d| d.message).collect();
        assert_eq!(messages, [expected], "{source}");
    }

    // Does what the message says.
    let renamed = with_id
        .replace(" voice = 2,", " voice = 0, voicing = 2,")
        .replace("tone * voice", "tone * voicing")
        .replace("voice: [1, 5]", "voicing: [1, 5]");
    let unused = broken("tone: \\freq", "tone: \\freq, voice: [0, 1]");
    assert_problem(&unused, Some(3), expected);
    for source in [&renamed, &unused.replace(", voice: [0, 1]", "")] {
        let dir = library(&[("engines/noise.scd", source)]);
        let build = compiler(dir.path()).build().unwrap();
        assert_eq!(build.diagnostics, [], "{source}");
    }
}

#[test]
fn a_second_changed_engine_uses_the_same_sclang() {
    let dir = library(&[("engines/noise.scd", NOISE)]);
    let mut compiler = compiler(dir.path());
    compiler.build().unwrap();
    let pid = compiler.sclang_pid().expect("sclang keeps running");

    write(dir.path(), "engines/hiss.scd", &broken("\\noise", "\\hiss"));
    let build = compiler.build().unwrap();
    assert_eq!(build.diagnostics, []);
    assert_eq!(
        statuses(&build),
        [("hiss", Status::Compiled), ("noise", Status::Unchanged)]
    );
    assert_eq!(compiler.sclang_pid(), Some(pid));

    // Not even an engine that fails needs a new one.
    write(dir.path(), "engines/hiss.scd", "SynthDef(");
    compiler.build().unwrap();
    assert_eq!(compiler.sclang_pid(), Some(pid));

    drop(compiler);
    assert!(!is_running(pid));
}

#[test]
fn engines_do_not_affect_each_other() {
    let leaky = "~drive = 3; x = 4; Spec.add(\\mine, [0, 1]); { loop { } }.fork(AppClock);\n";
    let user = broken("var sig;", "var sig, left = [~drive, x, \\mine.asSpec];")
        .replace(
            "RandSeed.ir(1, seed);",
            "RandSeed.ir(1, seed); if (left != [nil, nil, nil]) { Error(\"leak\").throw };",
        )
        .replace("\\noise", "\\user");
    let dir = library(&[
        ("engines/noise.scd", &format!("{leaky}{NOISE}")),
        ("engines/user.scd", &user),
    ]);
    let build = compiler(dir.path()).build().unwrap();
    assert_eq!(build.diagnostics, []);
    assert_eq!(
        statuses(&build),
        [("noise", Status::Compiled), ("user", Status::Compiled)]
    );
}

/// `sclang` sets `s` to the default server when it starts.
const USES_S: &str = "var sig, buffers = s.options.numBuffers;\n\
    if (s != Server.default or: { buffers < 1000 }) { Error(\"changed\").throw };";

#[test]
fn an_engine_can_use_the_startup_variables_after_another_engine() {
    let changes = "s.options.numBuffers = 5; Server.default = Server.internal; s = 1;";
    let a = broken("\\noise", "\\a");
    let dir = library(&[
        // Both change the variables, and the second one fails.
        ("engines/a.scd", &format!("{changes}\n{a}")),
        ("engines/b.scd", "s = nil; nil.nope"),
        (
            "engines/c.scd",
            &broken("var sig;", USES_S).replace("\\noise", "\\c"),
        ),
        (
            "engines/d.scd",
            &broken("var sig;", USES_S).replace("\\noise", "\\d"),
        ),
    ]);
    let mut compiler = compiler(dir.path());
    let build = compiler.build().unwrap();
    assert_eq!(build.diagnostics.len(), 1, "{:?}", build.diagnostics);
    assert_eq!(
        statuses(&build),
        [
            ("a", Status::Compiled),
            ("b", Status::Failed),
            ("c", Status::Compiled),
            ("d", Status::Compiled),
        ]
    );
}

#[test]
fn a_kept_compiler_compiles_the_same_engine_after_each_change() {
    let source = broken("var sig;", USES_S);
    let dir = library(&[("engines/noise.scd", &source)]);
    let mut kept = compiler(dir.path());
    kept.build().unwrap();
    let pid = kept.sclang_pid();
    for tone in [900, 1000, 1100] {
        let changed = source.replace("tone = 800", &format!("tone = {tone}"));
        write(dir.path(), "engines/noise.scd", &changed);
        let build = kept.build().unwrap();
        assert_eq!(build.diagnostics, []);
        assert_eq!(statuses(&build), [("noise", Status::Compiled)]);
        let specs = build.engines[0].specs.as_ref().unwrap();
        assert_eq!(specs["tone"].default, f64::from(tone));
        assert_eq!(kept.sclang_pid(), pid);

        // The same as from an sclang that has compiled nothing else.
        let fresh = library(&[("engines/noise.scd", &changed)]);
        compiler(fresh.path()).build().unwrap();
        let synthdef = |root: &Path| fs::read(root.join(".cache/noise.scsyndef")).unwrap();
        assert!(synthdef(dir.path()) == synthdef(fresh.path()));
    }
}

#[test]
fn a_spec_without_finite_ends_is_reported_as_such() {
    for (spec, expected) in [
        (
            "\\db",
            r#"goes from -inf to 0, but both ends must be finite numbers; write it as [min, 0, \db, 0, 800, "dB"]"#,
        ),
        (
            "[20, inf, -4]",
            r#"goes from 20 to inf, but both ends must be finite numbers; write it as [20, max, -4, 0, 800, ""]"#,
        ),
        (
            "[\\low, 1000]",
            r#"goes from low to 1000, but both ends must be finite numbers; write it as [min, 1000, \lin, 0, 800, ""]"#,
        ),
    ] {
        assert_problem(
            &broken("tone: \\freq", &format!("tone: {spec}")),
            Some(3),
            &format!("the spec of control \"tone\" {expected}"),
        );
    }
    // `amp` can go without a spec, but one that it has is held to the same.
    assert_problem(
        &broken("tone: \\freq", "tone: \\freq, amp: \\db"),
        Some(3),
        "the spec of control \"amp\" goes from -inf to 0",
    );
    assert_problem(
        &broken("tone: \\freq", "tone: 3"),
        Some(3),
        "the spec of control \"tone\" is not valid; write it as",
    );
    assert_problem(
        &broken("\\drive.kr(0.3,", "\\drive.kr(inf,"),
        Some(3),
        "the default of control \"drive\" is inf, but it must be a finite number",
    );
}

#[test]
fn a_syntax_error_reports_its_line_and_keeps_the_cache() {
    let dir = library(&[("engines/noise.scd", NOISE)]);
    let mut compiler = compiler(dir.path());
    compiler.build().unwrap();
    let files = cache(dir.path());

    for (from, to, line, message) in [
        ("sig = WhiteNoise", "sig = = WhiteNoise", 7, "syntax error"),
        (
            "LPF.ar(sig, tone)",
            "LPF.ar(sig, tune)",
            8,
            "Variable 'tune' not defined",
        ),
        ("LPF.ar", "LFP.ar", 8, "Class LFP not defined"),
    ] {
        write(dir.path(), "engines/noise.scd", &broken(from, to));
        let build = compiler.build().unwrap();
        assert_eq!(statuses(&build), [("noise", Status::Failed)]);
        let [problem] = &build.diagnostics[..] else {
            panic!("{:?}", build.diagnostics);
        };
        assert!(problem.message.contains(message), "{problem}");
        assert_eq!(problem.file.as_deref(), Some("engines/noise.scd"));
        assert_eq!(problem.line, Some(line), "{problem}");
        assert_eq!(cache(dir.path()), files);
    }

    // Going back to the version in the cache needs no compile.
    write(dir.path(), "engines/noise.scd", NOISE);
    let build = compiler.build().unwrap();
    assert_eq!(statuses(&build), [("noise", Status::Unchanged)]);
}

#[test]
fn error_lines_do_not_depend_on_line_ends() {
    // An error in each way that a line is found, after a comment and a string
    // that go over several lines.
    let start = "/* a\n\nb */ ~a = \"c\nd\"; // 'e\n(";
    let after = |source: String| source.replacen('(', start, 1);
    for (source, message) in [
        (
            after(broken("LPF.ar(sig, tone)", "LPF.ar(sig, tune)")),
            "Variable 'tune' not defined",
        ),
        (after(broken("LPF.ar(", "LFP.ar(")), "Class LFP not defined"),
        (after(broken("= LPF", "= = LPF")), "syntax error"),
        (
            after(broken("sig, tone)", "sig, tone.dubble)")),
            "message 'dubble' not understood",
        ),
        (after(broken("tone: \\freq", "")), "has no spec"),
    ] {
        let expected = if message == "has no spec" { 7 } else { 12 };
        for end in ["\n", "\r\n", "\r"] {
            assert_problem(&source.replace('\n', end), Some(expected), message);
        }
    }

    // An error at the very end.
    for end in ["\n", "\r\n", "\r"] {
        let source = "SynthDef(\\noise, {\n\n".replace('\n', end);
        assert_problem(&source, Some(3), "unexpected end of file");
    }
}

#[test]
fn an_engine_with_other_line_ends_compiles() {
    let build = |source: &str| {
        let dir = library(&[("engines/noise.scd", source)]);
        let build = compiler(dir.path()).build().unwrap();
        assert_eq!(build.diagnostics, []);
        let synthdef = fs::read(dir.path().join(".cache/noise.scsyndef")).unwrap();
        (build.engines, synthdef)
    };
    let expected = build(NOISE);
    for end in ["\r\n", "\r"] {
        assert!(build(&NOISE.replace('\n', end)) == expected, "{end:?}");
    }
}

#[test]
fn a_spec_with_an_unusable_warp_is_reported() {
    for (warp, shown) in [
        ("inf", "inf"),
        ("-inf", "-inf"),
        ("0/0", "nan"),
        ("Warp", "Warp"),
    ] {
        assert_problem(
            &broken("tone: \\freq", &format!("tone: [20, 1000, {warp}]")),
            Some(3),
            &format!("the spec of control \"tone\" has the warp {shown}; use a finite number"),
        );
    }
    assert_problem(
        &broken("tone: \\freq", "tone: [20, inf, inf]"),
        Some(3),
        r#"goes from 20 to inf, but both ends must be finite numbers; write it as [20, max, warp, 0, 800, ""]"#,
    );
    // The step and the default of a spec are not used.
    let source = broken("tone: \\freq", "tone: [20, 1000, \\cos, inf, inf]");
    let dir = library(&[("engines/noise.scd", &source)]);
    let build = compiler(dir.path()).build().unwrap();
    assert_eq!(build.diagnostics, []);
    let specs = build.engines[0].specs.as_ref().unwrap();
    assert_eq!(specs["tone"], spec(20.0, 1000.0, named("cos"), 800.0, ""));
}

#[test]
fn every_usable_warp_is_stored() {
    for (given, stored) in [
        ("\\lin", named("lin")),
        ("\\linear", named("lin")),
        ("\\exp", named("exp")),
        ("\\exponential", named("exp")),
        ("\\amp", named("amp")),
        ("\\db", named("db")),
        ("\\sin", named("sin")),
        ("\\cos", named("cos")),
        ("3", Warp::Curve(3.0)),
        ("0", named("lin")),
    ] {
        let source = broken("tone: \\freq", &format!("tone: [20, 1000, {given}]"));
        let dir = library(&[("engines/noise.scd", &source)]);
        let build = compiler(dir.path()).build().unwrap();
        assert_eq!(build.diagnostics, [], "{given}");
        let specs = build.engines[0].specs.as_ref().unwrap();
        assert_eq!(specs["tone"].warp, stored, "{given}");
    }
}

#[test]
fn errors_while_building_the_synthdef_are_reported() {
    assert_problem(
        &broken("LPF.ar(sig, tone)", "LPF.ar(sig, tone.dubble)"),
        Some(8),
        "message 'dubble' not understood by an instance of OutputProxy",
    );
    assert_problem(
        &broken("LPF.ar(sig, tone)", "LPF.ar(sig, \"a\")"),
        None,
        "bad input",
    );
    assert_problem("3", None, "must end with a SynthDef");
    assert_problem("Error(\"stop \\\"here\\\"\").throw", None, "stop \"here\"");
}

#[test]
fn each_part_of_the_contract_is_checked() {
    let at_synthdef = Some(3);
    for (from, to, expected) in [
        ("\\noise", "\\noize", "the SynthDef is called \"noize\""),
        (" ! 2", "", "must be stereo, but Out writes 1 channel"),
        (" ! 2", " ! 3", "must be stereo, but Out writes 3 channels"),
        (
            "Out.ar(out",
            "Out.ar(0",
            "does not write to the bus in the out control",
        ),
        (
            "Out.ar(out",
            "Out.ar(amp",
            "does not write to the bus in the out control",
        ),
        (
            "Out.ar(out, (sig * amp) ! 2)",
            "Out.kr(out, A2K.kr(sig * amp) ! 2)",
            "control signal",
        ),
        ("Out.ar(out, (sig * amp) ! 2)", "sig", "there is no output"),
        (
            "RandSeed.ir(1, seed);",
            "",
            "seed control does not feed RandSeed.ir",
        ),
        (
            "RandSeed.ir(1, seed)",
            "RandSeed.ir(1, 5)",
            "seed control does not feed RandSeed.ir",
        ),
        (
            "RandSeed.ir(1, seed)",
            "RandSeed.kr(1, seed)",
            "seed control does not feed RandSeed.ir",
        ),
        (
            "RandSeed.ir(1, seed)",
            "RandSeed.ir(0, seed)",
            "seed control does not feed RandSeed.ir",
        ),
        (
            "RandID.ir(voice);",
            "",
            "voice control does not feed RandID.ir",
        ),
        (
            "RandID.ir(voice)",
            "RandID.ir(5)",
            "a RandID that is not RandID.ir(voice)",
        ),
        // Voices 64 apart would share a generator.
        (
            "RandID.ir(voice)",
            "RandID.ir(voice % 64)",
            "a RandID that is not RandID.ir(voice)",
        ),
        (
            "RandID.ir(voice)",
            "RandID.kr(voice)",
            "a RandID that is not RandID.ir(voice)",
        ),
        (
            "RandID.ir(voice);",
            "RandID.ir(voice); RandID.ir(5);",
            "a RandID that is not RandID.ir(voice)",
        ),
        (
            "RandID.ir(voice);\n\tRandSeed.ir(1, seed);",
            "RandSeed.ir(1, seed);\n\tRandID.ir(voice);",
            "RandID.ir comes after RandSeed.ir",
        ),
        (
            "RandID.ir(voice);",
            "RandSeed.ir(1, 5); RandID.ir(voice);",
            "RandID.ir comes after RandSeed.ir",
        ),
        ("gate = 1", "gait = 1", "there is no control \"gate\""),
        ("tone: \\freq", "", "control \"tone\" has no spec"),
        ("tone: \\freq", "tone: \\nope", "control \"tone\""),
        (
            "tone: \\freq",
            "tone: [1000, 2000]",
            "the default of control \"tone\" is 800, outside",
        ),
        (
            "tone: \\freq",
            "tone: \\freq, tune: \\freq",
            "spec for \"tune\", but there is no such",
        ),
        (
            "tone = 800",
            "tone = #[1, 2]",
            "control \"tone\" is an array of 2 values",
        ),
    ] {
        let source = broken(from, to)
            // These replace the only use of a control.
            .replace(
                "), gate,",
                if to.starts_with("gait") {
                    "), gait,"
                } else {
                    "), gate,"
                },
            );
        let found = problems(&source);
        let matching: Vec<_> = found
            .iter()
            .filter(|d| d.message.contains(expected))
            .collect();
        assert_eq!(matching.len(), 1, "{to}: {found:?}");
        assert_eq!(matching[0].line, at_synthdef, "{to}");
        // Renaming a control breaks two parts.
        assert_eq!(
            found.len(),
            if to.starts_with("gait") { 2 } else { 1 },
            "{found:?}"
        );
    }

    for control in ["out", "amp", "seed", "voice"] {
        let source = broken(&format!("{control} = 0"), &format!("other_{control} = 0")).replacen(
            "var sig;",
            &format!("var sig, {control} = 0;"),
            1,
        );
        let found = problems(&source);
        let expected = format!("there is no control {control:?}");
        assert!(
            found.iter().any(|d| d.message.contains(&expected)),
            "{found:?}"
        );
    }
}

#[test]
fn equivalent_ways_to_keep_the_contract_are_accepted() {
    let two_outputs = "Out.ar(out, sig ! 2); OffsetOut.ar(out, (sig * amp) ! 2);";
    for source in [
        broken("Out.ar(out, (sig * amp) ! 2);", two_outputs),
        broken("RandSeed.ir(1, seed)", "RandSeed.ir(1, seed + 1)"),
        broken("tone: \\freq\n)))", "tone: \\freq\n))).add"),
        broken(
            "var sig;",
            "var sig, loopback = LocalIn.ar(1); LocalOut.ar(loopback);",
        ),
        broken("seed = 0, voice = 0, gate = 1,", "").replace(
            "var sig;",
            "var sig, seed = \\seed.ir(0), voice = \\voice.kr(0), gate = \\gate.kr(1, 0.1);",
        ),
    ] {
        let dir = library(&[("engines/noise.scd", &source)]);
        let build = compiler(dir.path()).build().unwrap();
        assert_eq!(build.diagnostics, [], "{source}");
    }
}

#[test]
fn a_hung_compile_is_stopped_and_the_next_one_works() {
    let dir = library(&[
        ("engines/a.scd", &broken("\\noise", "\\a")),
        ("engines/hung.scd", "loop { }"),
        ("engines/noisy.scd", "loop { \"posting\".postln }"),
        ("engines/quits.scd", "0.exit; loop { }"),
        ("engines/z.scd", &broken("\\noise", "\\z")),
    ]);
    let limits = Limits {
        compile: Duration::from_secs(2),
        ..Limits::default()
    };
    let mut compiler = compiler_with(dir.path(), limits);
    let started = Instant::now();
    let build = compiler.build().unwrap();
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(
        statuses(&build),
        [
            ("a", Status::Compiled),
            ("hung", Status::Failed),
            ("noisy", Status::Failed),
            ("quits", Status::Failed),
            ("z", Status::Compiled),
        ]
    );
    let messages: Vec<_> = build.diagnostics.iter().map(|d| d.to_string()).collect();
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert!(messages[0].starts_with("engines/hung.scd: error: stopped compiling after 2 seconds"));
    assert!(messages[1].starts_with("engines/noisy.scd: error: stopped compiling"));
    assert!(
        messages[2].starts_with("engines/quits.scd: error: "),
        "{messages:?}"
    );
    let pid = compiler.sclang_pid().unwrap();
    drop(compiler);
    assert!(!is_running(pid));
}

#[test]
fn an_sclang_that_does_not_start_is_an_error() {
    let dir = library(&[("engines/noise.scd", NOISE)]);
    let installation = |path: &str| {
        let mut found = resolve(None, &SearchEnv::from_process()).unwrap();
        found.sclang = path.into();
        Installation {
            binaries: found,
            sclang_version: String::new(),
            scsynth_version: String::new(),
        }
    };
    let limits = Limits {
        startup: Duration::from_millis(300),
        ..Limits::default()
    };
    for path in ["/bin/cat", "/usr/bin/true", "/nowhere/sclang"] {
        let mut compiler = Compiler::new(dir.path(), &installation(path), limits);
        // `cat` repeats the request, which does not count as an answer.
        let error = compiler.build().unwrap_err();
        assert_eq!(error.code, "sclang_failed", "{path}");
        assert_eq!(compiler.sclang_pid(), None);
    }
    assert_eq!(cache(dir.path()), []);
}

fn check_errors(files: &[(&str, &str)]) -> Vec<String> {
    let dir = library(files);
    let result = check::check(dir.path(), &SearchEnv::from_process());
    let error: Error = result.expect_err("the check should fail");
    assert_eq!(error.code, "check_failed");
    error
        .diagnostics
        .iter()
        .map(|d| d.to_string())
        .filter(|d| !d.contains("pins sc_version"))
        .collect()
}

#[track_caller]
fn assert_starts(found: &[String], expected: &[&str]) {
    assert_eq!(found.len(), expected.len(), "{found:#?}");
    for (found, expected) in found.iter().zip(expected) {
        assert!(found.starts_with(expected), "{found}\n{expected}");
    }
}

#[test]
fn sounds_and_patterns_are_checked_against_the_specs() {
    let found = check_errors(&[
        ("engines/noise.scd", NOISE),
        (
            "sounds.js",
            r#"export const typo = sound("nose", { decay: 1 })
export const unknown = sound("noise", { decya: 1 })
export const high = sound("noise", {
  tone: 800,
  decay: 3,
})
export const steps = [0.1, 9].map((decay) =>
  sound("noise", { decay }))
export const own = sound("noise", { seed: 3, gate: 1, voice: 1 })
export const edges = sound("noise", { decay: 2, drive: 0, amp: 1 })
"#,
        ),
        (
            "patterns/main.js",
            r#"import { high, edges } from "../sounds.js"
export default pattern({ bpm: 120 }, [
  high.play("x..."),
  edges.play([
    { decay: 1 }, null, { tone: 5 }, { tone: 5, wet: 1 },
  ]),
  sound("noise", { amp: 2 }).play("x"),
])
"#,
        ),
    ]);
    assert_starts(
        &found,
        &[
            r#"sounds.js:3: error: high: decay is 3, outside the range of 0.05 to 2 in engine "noise""#,
            "sounds.js:9: error: own: gate is not a parameter; Aion sets it",
            "sounds.js:9: error: own: seed is not a parameter; set it in the options",
            "sounds.js:9: error: own: voice is not a parameter; Aion sets it",
            r#"sounds.js:1: error: typo: there is no engine "nose"; engines/ has noise"#,
            r#"sounds.js:2: error: unknown: engine "noise" has no parameter "decya"; it has amp, decay, drive, tone"#,
            "sounds.js:8: error: steps-2: decay is 9, outside",
            "patterns/main.js:4: error: track 2, step 3: tone is 5, outside",
            "patterns/main.js:4: error: track 2, step 4: tone is 5, outside",
            r#"patterns/main.js:4: error: track 2, step 4: engine "noise" has no parameter "wet""#,
            "patterns/main.js:7: error: track 3: amp is 2, outside the range of 0 to 1",
        ],
    );
}

#[test]
fn one_check_reports_every_broken_file() {
    let found = check_errors(&[
        ("engines/bad.scd", "SynthDef(\\bad, {\n  nope\n})"),
        ("a.js", "import './b.js'"),
        ("b.js", "\nnope()"),
        // The engine is broken, so its parameters are not known.
        ("c.js", "export const c = sound('bad', { anything: 1 })"),
        (".hidden/d.js", "nope()"),
        ("node_modules/e/e.js", "nope()"),
    ]);
    assert_starts(
        &found,
        &[
            "engines/bad.scd:2: error: Variable 'nope' not defined",
            "b.js:2: error: ",
        ],
    );
}
