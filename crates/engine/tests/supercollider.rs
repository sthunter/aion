//! Resolver and version check, run against mock executables so that they do not
//! depend on an installed SuperCollider.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use aion_engine::config::Config;
use aion_engine::diagnostic::Severity;
use aion_engine::supercollider::{SearchEnv, locate, resolve};
use tempfile::TempDir;

fn mock(path: &Path, script: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A directory holding both binaries, each reporting `version`.
fn mock_dir(dir: &Path, version: &str) {
    for name in ["sclang", "scsynth"] {
        mock(
            &dir.join(name),
            &format!("echo '{name} {version} (Built from tag)'"),
        );
    }
}

fn mock_app(app: &Path, version: &str) {
    for (path, name) in [
        ("Contents/MacOS/sclang", "sclang"),
        ("Contents/Resources/scsynth", "scsynth"),
    ] {
        mock(&app.join(path), &format!("echo '{name} {version}'"));
    }
}

/// An environment in which nothing is installed.
fn empty_env(root: &Path) -> SearchEnv {
    SearchEnv {
        sc_dir: None,
        path: None,
        app: root.join("Missing.app"),
    }
}

fn config(sc_version: &str, sc_path: Option<PathBuf>) -> Config {
    Config {
        sc_version: sc_version.to_owned(),
        headroom_dbfs: -0.5,
        audio_device: None,
        midi_device: None,
        midi_offset_ms: 0.0,
        sc_path,
    }
}

#[test]
fn resolver_searches_the_four_places_in_order() {
    let tmp = TempDir::new().unwrap();
    let [sc_path, sc_dir, on_path, app] =
        ["sc_path", "sc_dir", "bin", "SuperCollider.app"].map(|d| tmp.path().join(d));
    mock_dir(&sc_path, "1.0");
    mock_dir(&sc_dir, "2.0");
    mock_dir(&on_path, "3.0");
    mock_app(&app, "4.0");
    let env = SearchEnv {
        sc_dir: Some(sc_dir.clone()),
        path: Some(std::env::join_paths([tmp.path().join("nothing"), on_path.clone()]).unwrap()),
        app: app.clone(),
    };
    let expect = |sc_path: Option<&Path>, sclang: PathBuf, scsynth: PathBuf| {
        let found = resolve(sc_path, &env).unwrap();
        assert_eq!((found.sclang, found.scsynth), (sclang, scsynth));
    };
    let flat = |dir: &Path| (dir.join("sclang"), dir.join("scsynth"));

    let (a, b) = flat(&sc_path);
    expect(Some(&sc_path), a, b);

    fs::remove_dir_all(&sc_path).unwrap();
    let (a, b) = flat(&sc_dir);
    expect(Some(&sc_path), a, b);

    fs::remove_dir_all(&sc_dir).unwrap();
    let (a, b) = flat(&on_path);
    expect(Some(&sc_path), a, b);

    fs::remove_dir_all(&on_path).unwrap();
    expect(
        Some(&sc_path),
        app.join("Contents/MacOS/sclang"),
        app.join("Contents/Resources/scsynth"),
    );
}

#[test]
fn sc_path_and_aion_sc_dir_accept_an_app_bundle() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("Other.app");
    mock_app(&app, "3.14.1");

    let found = resolve(Some(&app), &empty_env(tmp.path())).unwrap();
    assert_eq!(found.sclang, app.join("Contents/MacOS/sclang"));

    let env = SearchEnv {
        sc_dir: Some(app.clone()),
        ..empty_env(tmp.path())
    };
    let found = resolve(None, &env).unwrap();
    assert_eq!(found.scsynth, app.join("Contents/Resources/scsynth"));
}

#[test]
fn each_binary_is_resolved_on_its_own() {
    let tmp = TempDir::new().unwrap();
    let sc_path = tmp.path().join("partial");
    let app = tmp.path().join("SuperCollider.app");
    mock(&sc_path.join("sclang"), "true");
    mock_app(&app, "3.14.1");
    let env = SearchEnv {
        app: app.clone(),
        ..empty_env(tmp.path())
    };

    let found = resolve(Some(&sc_path), &env).unwrap();
    assert_eq!(found.sclang, sc_path.join("sclang"));
    assert_eq!(found.scsynth, app.join("Contents/Resources/scsynth"));
}

#[test]
fn missing_binaries_give_an_actionable_error() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("dir");
    mock(&dir.join("sclang"), "true");
    // Present but not executable, so it does not count.
    fs::write(dir.join("scsynth"), "").unwrap();

    let error = resolve(Some(&dir), &empty_env(tmp.path())).unwrap_err();
    assert_eq!(error.code, "sc_not_found");
    for expected in [
        "executable scsynth.",
        dir.to_str().unwrap(),
        "AION_SC_DIR (not set)",
        "PATH",
        "Missing.app",
        "brew install --cask supercollider",
    ] {
        assert!(error.message.contains(expected), "{}", error.message);
    }

    let error = resolve(None, &empty_env(tmp.path())).unwrap_err();
    assert!(
        error.message.contains("sclang and scsynth"),
        "{}",
        error.message
    );
}

#[test]
fn matching_version_has_no_warnings() {
    let tmp = TempDir::new().unwrap();
    mock_dir(tmp.path(), "3.14.1");
    let config = config("3.14.1", Some(tmp.path().to_owned()));

    let (installation, warnings) = locate(&config, &empty_env(tmp.path())).unwrap();
    assert_eq!(installation.sclang_version, "3.14.1");
    assert_eq!(installation.scsynth_version, "3.14.1");
    assert_eq!(warnings, []);
}

#[test]
fn version_mismatch_warns_for_each_differing_binary() {
    let tmp = TempDir::new().unwrap();
    mock_dir(tmp.path(), "3.14.1");
    mock(&tmp.path().join("scsynth"), "echo 'scsynth 3.13.0 (Built)'");
    let config = config("3.14.1", Some(tmp.path().to_owned()));

    let (_, warnings) = locate(&config, &empty_env(tmp.path())).unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].severity, Severity::Warning);
    assert_eq!(warnings[0].file.as_deref(), Some("aion.json"));
    assert!(warnings[0].message.starts_with("scsynth at "));
    assert!(warnings[0].message.contains("3.13.0"));
    assert!(warnings[0].message.contains("3.14.1"));
}

#[test]
fn unreadable_version_is_an_error() {
    let tmp = TempDir::new().unwrap();
    for script in ["echo nonsense", "echo 'sclang 3.14.1'; exit 3"] {
        mock_dir(tmp.path(), "3.14.1");
        mock(&tmp.path().join("sclang"), script);
        let config = config("3.14.1", Some(tmp.path().to_owned()));

        let error = locate(&config, &empty_env(tmp.path())).unwrap_err();
        assert_eq!(error.code, "sc_version_unreadable", "{script}");
        assert!(error.message.contains("sclang"), "{}", error.message);
    }
}
