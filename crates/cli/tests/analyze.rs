//! The output of `aion analyze`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

fn aion(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_aion"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn json_of(output: &Output) -> Value {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    serde_json::from_str(&text).unwrap()
}

/// A mono 16-bit WAV of one sample at half of full scale, at 48 kHz.
fn click() -> Vec<u8> {
    let mut wav = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    wav.extend(48_000u32.to_le_bytes());
    wav.extend(96_000u32.to_le_bytes());
    wav.extend(b"\x02\0\x10\0data\x02\0\0\0\0\x40");
    wav
}

#[test]
fn an_analysis_is_printed() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("click.wav"), click()).unwrap();
    // No library is needed.
    let output = aion(dir.path(), &["analyze", "click.wav", "--json"]);
    let value = json_of(&output);
    assert_eq!(output.status.code(), Some(0), "{value}");
    assert_eq!(value["ok"], true);
    assert_eq!(value["diagnostics"], json!([]));
    let result = &value["result"];
    assert_eq!(result["file"], "click.wav");
    assert_eq!(result["bits"], 16);
    assert_eq!(result["channels"], 1);
    assert_eq!(result["onsets"], json!([0.0]));
    assert_eq!(result["lufs"], Value::Null);
    assert_eq!(result["mono_loss_db"], Value::Null);
    assert!((result["peak_dbfs"].as_f64().unwrap() + 6.0206).abs() < 0.001);
    for key in [
        "rms_dbfs",
        "dc_offset",
        "tail_seconds",
        "duration",
        "sample_rate",
    ] {
        assert!(result[key].is_number(), "{key}");
    }
    assert!(result.get("spectral_centroid_hz").is_some());

    let output = aion(dir.path(), &["analyze", "click.wav"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("peak: -6.02 dBFS"), "{text}");
    assert!(text.contains("loudness: none"), "{text}");
}

#[test]
fn a_missing_file_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let output = aion(dir.path(), &["analyze", "no.wav", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let value = json_of(&output);
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "wav_unreadable");
}
