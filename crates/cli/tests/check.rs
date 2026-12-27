//! `aion check` and `aion inspect` with the installed SuperCollider.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

const TONE: &str = r#"SynthDef(\tone, { |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1, freq = 440|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, SinOsc.ar(freq, 0, amp * Linen.kr(gate, 0, 1, 0.005, 2)) ! 2);
}, metadata: (specs: (freq: [20, 2000, \exp, 0, 440, "Hz"])))
"#;

const JS: &str = r#"export const low = sound("tone", { freq: 50 }, { duration: 0.5, seed: 7 })
export const set = [100, 200].map((freq) => sound("tone", { freq }))
export default pattern({ bpm: 120 }, [low.play([{}, null, { freq: 60 }])])
"#;

fn library() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    fs::create_dir(dir.path().join("engines")).unwrap();
    write("aion.json", r#"{"sc_version": "3.14.1"}"#);
    write("engines/tone.scd", TONE);
    write("main.js", JS);
    dir
}

fn command(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aion"));
    command
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn aion(root: &Path, args: &[&str]) -> Output {
    command(root, args).output().unwrap()
}

fn json_of(output: &Output) -> Value {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    serde_json::from_str(&text).unwrap()
}

/// The IDs of the processes that `parent` started.
fn children(parent: u32) -> Vec<(u32, String)> {
    let output = Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,comm="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let ppid: u32 = words.next()?.parse().ok()?;
            (ppid == parent).then(|| (pid, words.collect::<Vec<_>>().join(" ")))
        })
        .collect()
}

fn is_running(pid: u32) -> bool {
    let mut ps = Command::new("/bin/ps");
    ps.args(["-p", &pid.to_string()]).stdout(Stdio::null());
    ps.status().unwrap().success()
}

#[track_caller]
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn check_compiles_once_and_reports_as_json() {
    let dir = library();
    for status in ["compiled", "unchanged"] {
        let output = aion(dir.path(), &["check", "--json"]);
        assert!(output.status.success(), "{output:?}");
        let value = json_of(&output);
        assert_eq!(value["ok"], true);
        assert_eq!(
            value["result"],
            json!({"engines": [{"name": "tone", "status": status}], "files": ["main.js"]})
        );
    }
    let output = aion(dir.path(), &["check"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert_eq!(
        text,
        "ok: 1 engines (0 compiled, 1 unchanged), 1 .js files\n"
    );
}

#[test]
fn check_fails_with_diagnostics() {
    let dir = library();
    fs::write(
        dir.path().join("main.js"),
        "\nexport const a = sound('tone', { freq: 1 })",
    )
    .unwrap();

    let output = aion(dir.path(), &["check", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let value = json_of(&output);
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "check_failed");
    let diagnostics = value["diagnostics"].as_array().unwrap();
    let error = diagnostics
        .iter()
        .find(|d| d["severity"] == "error")
        .unwrap();
    assert_eq!(
        (&error["file"], &error["line"]),
        (&json!("main.js"), &json!(2))
    );

    let output = aion(dir.path(), &["check"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let text = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        text.contains("main.js:2: error: a: freq is 1, outside the range"),
        "{text}"
    );
}

#[test]
fn a_directory_that_is_not_a_library_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["check", "inspect"] {
        let output = aion(dir.path(), &[name, "--json"]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(json_of(&output)["error"]["code"], "config_unreadable");
    }
}

#[test]
fn inspect_lists_engines_and_files() {
    let dir = library();
    let output = aion(dir.path(), &["inspect", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let sound = |name: &str, freq: f64| {
        json!({"name": name, "engine": "tone", "params": {"freq": freq}, "duration": null,
               "seed": 0, "vary": false})
    };
    assert_eq!(
        json_of(&output)["result"],
        json!({
            "engines": [{"name": "tone", "specs": {
                "amp": {"min": 0.0, "max": 1.0, "warp": "amp", "default": 0.5, "units": ""},
                "freq": {"min": 20.0, "max": 2000.0, "warp": "exp", "default": 440.0, "units": "Hz"},
            }}],
            "files": [{
                "file": "main.js",
                "sounds": [{"name": "low", "engine": "tone", "params": {"freq": 50.0},
                            "duration": 0.5, "seed": 7, "vary": false}],
                "batches": [{"name": "set", "sounds": [sound("set-1", 100.0), sound("set-2", 200.0)]}],
                "pattern": {"bpm": 120.0, "bars": 1, "swing": 50.0, "seed": 0, "tracks": [{
                    "engine": "tone", "params": {"freq": 50.0}, "duration": 0.5, "seed": 7,
                    "vary": false, "steps": [{}, null, {"freq": 60.0}],
                }]},
            }],
        })
    );

    let output = aion(dir.path(), &["inspect"]);
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    for expected in [
        "  freq: 20 to 2000 Hz, exp, default 440\n",
        "  sound low: tone { freq: 50 }, duration 0.5, seed 7\n",
        "    track 1: x.x  tone { freq: 50 }, duration 0.5, seed 7\n      step 3: freq: 60\n",
    ] {
        assert!(text.contains(expected), "{text}");
    }
}

#[test]
fn checks_at_the_same_time_leave_a_valid_cache() {
    let dir = library();
    for round in 0..3 {
        // A new version of the engine for each round.
        let source = format!("{TONE}// {round}\n");
        fs::write(dir.path().join("engines/tone.scd"), source).unwrap();
        let running: Vec<_> = (0..3)
            .map(|_| command(dir.path(), &["check", "--json"]).spawn().unwrap())
            .collect();
        for child in running {
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        let output = aion(dir.path(), &["check", "--json"]);
        assert_eq!(
            json_of(&output)["result"]["engines"][0]["status"],
            "unchanged"
        );
    }
    let mut names: Vec<_> = fs::read_dir(dir.path().join(".cache"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["lock", "tone.scsyndef", "tone.specs.json"]);
}

/// Kills `aion` in the middle of a hung compile, where it cannot clean up.
#[test]
fn sclang_ends_with_the_command_even_if_that_is_killed() {
    let dir = library();
    let hung = "File.use(\"started\", \"w\") { }; loop { }";
    fs::write(dir.path().join("engines/hung.scd"), hung).unwrap();
    let mut child = command(dir.path(), &["check"]).spawn().unwrap();
    wait_until("the compile hangs", || dir.path().join("started").exists());

    let started = children(child.id());
    assert!(
        started.iter().any(|(_, name)| name.contains("sclang")),
        "{started:?}"
    );
    child.kill().unwrap();
    child.wait().unwrap();
    for (pid, name) in started {
        wait_until(&format!("{name} ends"), || !is_running(pid));
    }
}

#[test]
fn named_pitches_require_freq_without_a_native_note_and_obey_its_range() {
    let dir = library();
    let native = TONE
        .replace(r"\tone", r"\native")
        .replace("freq = 440", "freq = 440, note = 60")
        .replace("specs: (", r"specs: (note: [0, 127, \lin, 1, 60], ");
    let fixed = TONE.replace(r"\tone", r"\fixed").replace("freq", "pitch");
    fs::write(dir.path().join("engines/native.scd"), native).unwrap();
    fs::write(dir.path().join("engines/fixed.scd"), fixed).unwrap();
    fs::write(
        dir.path().join("main.js"),
        r#"export const a = sound("fixed", { note: "A4" })
export const b = sound("native", { note: 60, freq: 440 })
export default pattern({ bpm: 120 }, [
  b.play([{ note: "A4" }]),
  sound("tone").play([{ note: "A8" }]),
])"#,
    )
    .unwrap();
    let output = aion(dir.path(), &["check"]);
    let text = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert_eq!(text.matches("error:").count(), 3, "{text}");
    for expected in [
        r#"main.js:1: error: a: engine "fixed" has no parameter "freq""#,
        r#"main.js:4: error: track 1, step 1: engine "native" has a numeric note"#,
        "main.js:5: error: track 2, step 1: freq is 7040, outside the range",
    ] {
        assert!(text.contains(expected), "{text}");
    }
}
