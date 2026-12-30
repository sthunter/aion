use std::process::{Command, Output};

use serde_json::{Value, json};

fn aion(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_aion"))
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn json_of(output: &Output) -> Value {
    let text = stdout(output);
    assert_eq!(text.lines().count(), 1, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn help_and_version() {
    for args in [&["--help"][..], &[]] {
        let output = aion(args);
        assert!(output.status.success());
        assert!(stdout(&output).contains("Usage: aion"));
    }

    let output = aion(&["--version"]);
    assert!(output.status.success());
    assert_eq!(
        stdout(&output),
        format!("aion {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn help_and_version_as_json() {
    let output = aion(&["--version", "--json"]);
    assert!(output.status.success());
    assert_eq!(
        json_of(&output),
        json!({"ok": true, "result": {"version": env!("CARGO_PKG_VERSION")}, "diagnostics": []})
    );

    for args in [&["--json", "--help"][..], &["--json"]] {
        let output = aion(args);
        assert!(output.status.success());
        let help = json_of(&output)["result"]["help"].clone();
        assert!(help.as_str().unwrap().contains("Usage: aion"), "{help}");
    }
}

#[test]
fn usage_errors() {
    let output = aion(&["--nope"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--nope"));

    let output = aion(&["--nope", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let value = json_of(&output);
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "usage");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--nope")
    );
    assert_eq!(value["diagnostics"], json!([]));
}

#[test]
fn help_says_how_programs_should_play() {
    let text = stdout(&aion(&["--help"]));
    assert!(text.contains("aion check --json"), "{text}");
    assert!(text.contains("sends no MIDI"), "{text}");
    assert!(!text.to_lowercase().contains("coding agent"), "{text}");

    let text = stdout(&aion(&["play", "--help"]));
    assert!(!text.to_lowercase().contains("coding agent"), "{text}");
    for part in [
        "Space pauses it",
        "Ctrl-C stops",
        "--plain",
        "Scripting and safe checks:",
        "aion check --json",
        "AION_SILENT=1 aion play patterns/first.js --sound kick --once --json",
        "until they are stopped",
        "AION_SILENT=1 only mutes the audio after the limiter.",
        "MIDI notes, clock, start, continue and stop are still sent.",
        "aion export <file.js> --pattern",
        "no permission to trigger external\n  hardware.",
    ] {
        assert!(text.contains(part), "{part:?} is not in {text}");
    }
}
