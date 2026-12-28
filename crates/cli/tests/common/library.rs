//! A library to play from, for more than one of these test programs.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use aion_engine::supercollider::{SearchEnv, resolve};
use tempfile::TempDir;

pub const TONE: &str = r#"SynthDef(\tone, { |out = 0, amp = 0.2, seed = 0, voice = 0, gate = 1, freq = 440|
	var sig = SinOsc.ar(freq, 0, amp) * EnvGen.ar(Env.perc(0.001, 0.1), doneAction: 2);
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, sig * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2) ! 2);
}, metadata: (specs: (freq: [20, 2000, \exp, 0, 440, "Hz"])))
"#;

/// Half a second in each bar.
pub const PATTERN: &str = r#"
export const low = sound("tone", { freq: 50 }, { seed: 7 })
export const set = [100, 200].map((freq) => sound("tone", { freq }))
export default pattern({ bpm: 480, bars: 2 }, [low.play("x... x..x")])
"#;

/// A library whose `scsynth` notes its process ID in the file `pids`.
pub fn library(js: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    for name in ["engines", "stand-ins", "temporary"] {
        fs::create_dir(dir.path().join(name)).unwrap();
    }
    write(
        "aion.json",
        r#"{"sc_version": "3.14.1", "sc_path": "stand-ins"}"#,
    );
    write("engines/tone.scd", TONE);
    write("main.js", js);
    let real = resolve(None, &SearchEnv::from_process()).expect("SuperCollider is installed");
    let pids = dir.path().join("pids").display().to_string();
    let note = format!("[ \"$1\" = -v ] || echo $$ >> '{pids}'");
    for (name, note, real) in [
        ("sclang", "", real.sclang),
        ("scsynth", &note, real.scsynth),
    ] {
        let script = format!("#!/bin/sh\n{note}\nexec '{}' \"$@\"\n", real.display());
        let path = dir.path().join("stand-ins").join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir
}

/// The process IDs of every `scsynth` that ran.
pub fn pids(library: &TempDir) -> Vec<u32> {
    let text = fs::read_to_string(library.path().join("pids")).unwrap_or_default();
    text.lines().map(|line| line.parse().unwrap()).collect()
}

pub fn is_running(pid: u32) -> bool {
    let mut kill = Command::new("/bin/sh");
    kill.args(["-c", "kill -0 \"$0\" 2>/dev/null", &pid.to_string()]);
    kill.status().unwrap().success()
}

/// Nothing is left of an `aion play` that ended.
#[track_caller]
pub fn assert_clean(library: &TempDir, count: usize) {
    let pids = pids(library);
    assert_eq!(pids.len(), count);
    for pid in pids {
        assert!(!is_running(pid), "scsynth {pid} is still running");
    }
    let left = fs::read_dir(library.path().join("temporary")).unwrap();
    let left: Vec<_> = left.map(|entry| entry.unwrap().path()).collect();
    assert!(left.is_empty(), "{left:?}");
}
