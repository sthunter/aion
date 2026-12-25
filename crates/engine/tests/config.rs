use std::fs;
use std::path::PathBuf;

use aion_engine::config::Config;
use tempfile::TempDir;

fn library(json: &str) -> TempDir {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("aion.json"), json).unwrap();
    tmp
}

#[test]
fn optional_fields_have_defaults() {
    let tmp = library(r#"{"sc_version": "3.14.1"}"#);
    let config = Config::load(tmp.path()).unwrap();
    assert_eq!(
        config,
        Config {
            sc_version: "3.14.1".to_owned(),
            headroom_dbfs: -0.5,
            audio_device: None,
            midi_device: None,
            midi_offset_ms: 0.0,
            sc_path: None,
        }
    );
}

#[test]
fn all_fields_are_read_and_sc_path_is_relative_to_the_library() {
    let tmp = library(
        r#"{"sc_version": "3.14.1", "headroom_dbfs": -3, "audio_device": "Digitakt",
            "sc_path": "vendor/sc"}"#,
    );
    let config = Config::load(tmp.path()).unwrap();
    assert_eq!(config.headroom_dbfs, -3.0);
    assert_eq!(config.audio_device.as_deref(), Some("Digitakt"));
    assert_eq!(config.sc_path, Some(tmp.path().join("vendor/sc")));

    let tmp = library(r#"{"sc_version": "3.14.1", "sc_path": "/opt/sc"}"#);
    let config = Config::load(tmp.path()).unwrap();
    assert_eq!(config.sc_path, Some(PathBuf::from("/opt/sc")));
}

#[test]
fn missing_file_says_where_to_run() {
    let tmp = TempDir::new().unwrap();
    let error = Config::load(tmp.path()).unwrap_err();
    assert_eq!(error.code, "config_unreadable");
    assert!(error.message.contains("root of an Aion library"));
}

#[test]
fn invalid_file_reports_file_and_line() {
    for json in [
        "{\n  \"sc_version\": 3\n}",
        "{\"sc_version\": \"3.14.1\",\n  \"headroom\": -1\n}",
    ] {
        let tmp = library(json);
        let error = Config::load(tmp.path()).unwrap_err();
        assert_eq!(error.code, "config_invalid");
        let diagnostic = &error.diagnostics[0];
        assert_eq!(diagnostic.line, Some(2), "{diagnostic}");
        assert_eq!(diagnostic.file.as_deref(), Some("aion.json"));
    }
}

#[test]
fn midi_settings_are_read_and_the_offset_has_limits() {
    let with = |offset: &str| {
        library(&format!(
            "{{\"sc_version\": \"3.14.1\", \"midi_device\": \"Digitakt\",\n  \"midi_offset_ms\": {offset}}}"
        ))
    };
    for (text, value) in [("-200", -200.0), ("200", 200.0), ("-12.5", -12.5)] {
        let config = Config::load(with(text).path()).unwrap();
        assert_eq!(config.midi_offset_ms, value);
        assert_eq!(config.midi_device.as_deref(), Some("Digitakt"));
    }
    for text in ["-200.1", "201", "1e300"] {
        let error = Config::load(with(text).path()).unwrap_err();
        assert_eq!(error.code, "config_invalid");
        assert!(
            error
                .message
                .contains("midi_offset_ms must be a number from -200 to 200"),
            "{error}"
        );
        assert_eq!(error.diagnostics[0].line, Some(2));
    }
    for text in ["null", "\"20\""] {
        let error = Config::load(with(text).path()).unwrap_err();
        assert_eq!(error.code, "config_invalid");
    }
}
