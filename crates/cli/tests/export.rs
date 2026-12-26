//! The output of `aion export` with the installed SuperCollider. Sounds are
//! rendered offline, so nothing makes sound.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

const TONE: &str = r#"SynthDef(\tone, { |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1, freq = 440|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, SinOsc.ar(freq, 0, amp * EnvGen.ar(Env.perc(0.001, 0.1), doneAction: 2)) ! 2);
}, metadata: (specs: (freq: [20, 2000, \exp, 0, 440, "Hz"])))
"#;

fn library(js: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    fs::create_dir(dir.path().join("engines")).unwrap();
    write("aion.json", r#"{"sc_version": "3.14.1"}"#);
    write("engines/tone.scd", TONE);
    write("main.js", js);
    dir
}

fn aion(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_aion"))
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn json_of(output: &Output) -> Value {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn an_export_reports_each_sound() {
    let dir = library(r#"export const low = sound("tone", { freq: 50 }, { seed: 7 })"#);
    let output = aion(dir.path(), &["export", "main.js", "--json"]);
    let value = json_of(&output);
    assert_eq!(output.status.code(), Some(0), "{value}");
    assert_eq!(value["ok"], true);
    assert_eq!(value["diagnostics"], json!([]));
    assert_eq!(value["result"]["profile"], "digitakt-1");
    assert_eq!(value["result"]["failed"], json!([]));
    let sound = &value["result"]["sounds"][0];
    assert_eq!(sound["name"], "low");
    assert_eq!(sound["params"], json!({"freq": 50.0}));
    assert_eq!(sound["path"], "exports/low.wav");
    assert_eq!(sound["seed"], 7);
    assert_eq!(sound["sc_version"], "3.14.1");
    assert_eq!(sound["warnings"], json!([]));
    assert!((sound["peak_dbfs"].as_f64().unwrap() + 0.5).abs() < 0.01);
    assert!((0.05..0.12).contains(&sound["duration"].as_f64().unwrap()));
    assert!(dir.path().join("exports/low.wav").is_file());

    let output = aion(dir.path(), &["export", "main.js", "--profile", "stereo"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.starts_with("exports/low.wav: tone { freq: 50 }, seed 7, "),
        "{text}"
    );
}

#[test]
fn a_failed_sound_fails_the_command_but_not_the_others() {
    let dir = library(r#"export const set = [100, 1, 200].map((freq) => sound("tone", { freq }))"#);
    let output = aion(
        dir.path(),
        &["export", "main.js", "--sound", "set", "--json"],
    );
    let value = json_of(&output);
    assert_eq!(output.status.code(), Some(1), "{value}");
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "export_failed");
    assert_eq!(value["result"]["failed"], json!(["set-2"]));
    assert_eq!(value["result"]["sounds"].as_array().unwrap().len(), 2);
    assert_eq!(value["diagnostics"].as_array().unwrap().len(), 1);
    for (name, exists) in [("set-1", true), ("set-2", false), ("set-3", true)] {
        let file = dir.path().join(format!("exports/{name}.wav"));
        assert_eq!(file.exists(), exists, "{name}");
    }

    let output = aion(dir.path(), &["export", "main.js"]);
    assert_eq!(output.status.code(), Some(1));
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(
        errors.contains("main.js:1: error: set-2: freq is 1"),
        "{errors}"
    );
    assert!(
        errors.contains("could not export 1 of 3 sounds: set-2"),
        "{errors}"
    );
}

#[test]
fn a_name_that_differs_only_in_case_fails_the_command() {
    let dir = library(r#"export default pattern({ bpm: 480 }, [sound("tone").play("x")])"#);
    fs::create_dir(dir.path().join("exports")).unwrap();
    for name in ["Low.wav", "Main-pattern.wav"] {
        fs::write(dir.path().join("exports").join(name), "kept").unwrap();
    }

    let output = aion(dir.path(), &["export", "main.js", "--pattern", "--json"]);
    let value = json_of(&output);
    assert_eq!(output.status.code(), Some(1), "{value}");
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "export_failed");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.contains("exports/Main-pattern.wav"), "{message}");

    let js = r#"export const low = sound("tone")"#;
    fs::write(dir.path().join("main.js"), js).unwrap();
    let output = aion(dir.path(), &["export", "main.js", "--json"]);
    let value = json_of(&output);
    assert_eq!(output.status.code(), Some(1), "{value}");
    assert_eq!(value["ok"], false);
    assert_eq!(value["result"]["failed"], json!(["low"]));
    let message = value["diagnostics"][0]["message"].as_str().unwrap();
    assert!(message.contains("exports/Low.wav"), "{message}");
    for name in ["Low.wav", "Main-pattern.wav"] {
        let bytes = fs::read(dir.path().join("exports").join(name)).unwrap();
        assert_eq!(bytes, b"kept", "{name}");
    }
}

#[test]
fn an_unknown_profile_is_refused() {
    let dir = library("");
    let args = ["export", "main.js", "--profile", "mp3", "--json"];
    let output = aion(dir.path(), &args);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(json_of(&output)["error"]["code"], "usage");
}

#[test]
fn a_pattern_is_exported_and_its_options_need_it() {
    let dir = library(r#"export default pattern({ bpm: 480 }, [sound("tone").play("x...")])"#);
    let args = ["export", "main.js", "--pattern", "--cycles", "2", "--json"];
    let output = aion(dir.path(), &args);
    let value = json_of(&output);
    assert_eq!(output.status.code(), Some(0), "{value}");
    assert_eq!(value["result"]["path"], "exports/main-pattern.wav");
    assert_eq!(value["result"]["cycles"], 2);
    assert_eq!(value["result"]["frames"], 48000);
    let output = aion(
        dir.path(),
        &["export", "main.js", "--pattern", "--tail-wrap"],
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.starts_with("exports/main-pattern.wav: cycles 1, tail wrapped, 0.500 s"),
        "{text}"
    );

    for args in [
        &["--cycles", "2"][..],
        &["--tail-wrap"],
        &["--pattern", "--sound", "a"],
        &["--pattern", "--cycles", "0"],
    ] {
        let output = aion(
            dir.path(),
            &[&["export", "main.js", "--json"], args].concat(),
        );
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let value = json_of(&output);
        assert_eq!(value["error"]["code"], "usage");
        let message = value["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("--pattern") || message.contains("--cycles"),
            "{message}"
        );
    }

    let dir = library(r#"export const a = sound("tone")"#);
    let output = aion(dir.path(), &["export", "main.js", "--pattern"]);
    assert_eq!(output.status.code(), Some(1));
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(
        errors.contains("main.js has no pattern to export"),
        "{errors}"
    );
}
