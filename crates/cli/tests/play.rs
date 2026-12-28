//! `aion play` as a user or a program runs it, with the installed
//! SuperCollider.
//!
//! Nothing here makes sound: [`command`] is the only way that a test starts
//! `aion`, and it sets `AION_SILENT=1`. Only a pattern of nothing but MIDI
//! tracks, which has no voices to hear, is also played with `AION_SILENT=0`.

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use aion_engine::supercollider::{SearchEnv, resolve};
use serde_json::{Value, json};
use tempfile::TempDir;

const TONE: &str = r#"SynthDef(\tone, { |out = 0, amp = 0.2, seed = 0, voice = 0, gate = 1, freq = 440|
	var sig = SinOsc.ar(freq, 0, amp) * EnvGen.ar(Env.perc(0.001, 0.1), doneAction: 2);
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, sig * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2) ! 2);
}, metadata: (specs: (freq: [20, 2000, \exp, 0, 440, "Hz"])))
"#;

/// Half a second in each bar.
const PATTERN: &str = r#"
export const low = sound("tone", { freq: 50 }, { seed: 7 })
export const set = [100, 200].map((freq) => sound("tone", { freq }))
export default pattern({ bpm: 480, bars: 2 }, [low.play("x... x..x")])
"#;

/// A library whose `scsynth` notes its process ID in the file `pids`.
fn library(js: &str) -> TempDir {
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
fn pids(library: &TempDir) -> Vec<u32> {
    let text = fs::read_to_string(library.path().join("pids")).unwrap_or_default();
    text.lines().map(|line| line.parse().unwrap()).collect()
}

fn command(library: &TempDir, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aion"));
    command
        .args(args)
        .current_dir(library.path())
        .env("AION_SILENT", "1")
        // Never the theme of whoever runs the tests.
        .env("XDG_CONFIG_HOME", library.path().join("config"))
        .env("TMPDIR", library.path().join("temporary"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // As a shell does it, so that Ctrl-C reaches only this program.
        .process_group(0);
    command
}

/// `aion play` while it runs.
struct Playing {
    child: Child,
    /// `None` once it is closed.
    lines: Option<Lines>,
}

type Lines = Box<dyn Iterator<Item = std::io::Result<String>> + Send>;

impl Playing {
    fn start(library: &TempDir, args: &[&str]) -> Self {
        Self::spawn(&mut command(library, args))
    }

    fn spawn(command: &mut Command) -> Self {
        let mut child = command.spawn().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            child,
            lines: Some(Box::new(lines)),
        }
    }

    /// Lets the test fail if it still waits for a line after so long, whether
    /// others keep coming or not. The lines are then read as they come, so this is
    /// not for a test that leaves them unread.
    fn limit(&mut self, limit: Duration) {
        let lines = self.lines.take().unwrap();
        let (sender, received) = mpsc::channel();
        std::thread::spawn(move || {
            for line in lines {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let deadline = Instant::now() + limit;
        let mut seen = Vec::new();
        self.lines = Some(Box::new(std::iter::from_fn(move || {
            let left = deadline.saturating_duration_since(Instant::now());
            match received.recv_timeout(left) {
                Ok(line) => {
                    seen.extend(line.as_ref().ok().cloned());
                    Some(line)
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let is_bar = |line: &String| line.starts_with(r#"{"type":"bar""#);
                    let bars = seen.iter().filter(|line| is_bar(line)).count();
                    seen.retain(|line| !is_bar(line));
                    panic!(
                        "after {limit:?}, the line that comes next in the test is still missing; \
                         there were {bars} bars and these lines:\n{}",
                        seen.join("\n")
                    )
                }
            }
        })));
    }

    fn line(&mut self) -> Option<String> {
        self.lines.as_mut()?.next().map(Result::unwrap)
    }

    /// The next line, which has to be JSON on its own.
    #[track_caller]
    fn next(&mut self) -> Value {
        let line = self.line().expect("there is no other line");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"))
    }

    #[track_caller]
    fn next_of(&mut self, kind: &str) -> Value {
        loop {
            let line = self.next();
            if line["type"] == kind {
                return line;
            }
        }
    }

    /// Sends a signal to the whole process group, as a terminal does.
    fn signal(&self, name: &str) {
        let mut kill = Command::new("/bin/kill");
        kill.args([&format!("-{name}"), "--", &format!("-{}", self.child.id())]);
        assert!(kill.status().unwrap().success());
    }

    fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "aion is still running");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn errors(&mut self) -> String {
        let mut text = String::new();
        let mut errors = self.child.stderr.take().unwrap();
        errors.read_to_string(&mut text).unwrap();
        text
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        // After a failed test. This ends its scsynth too.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn is_running(pid: u32) -> bool {
    let mut kill = Command::new("/bin/sh");
    kill.args(["-c", "kill -0 \"$0\" 2>/dev/null", &pid.to_string()]);
    kill.status().unwrap().success()
}

/// Nothing is left of an `aion play` that ended.
#[track_caller]
fn assert_clean(library: &TempDir, count: usize) {
    let pids = pids(library);
    assert_eq!(pids.len(), count);
    for pid in pids {
        assert!(!is_running(pid), "scsynth {pid} is still running");
    }
    let left = fs::read_dir(library.path().join("temporary")).unwrap();
    let left: Vec<_> = left.map(|entry| entry.unwrap().path()).collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn json_lines_arrive_while_it_plays_until_ctrl_c() {
    let library = library(PATTERN);
    let mut aion = Playing::start(&library, &["play", "main.js", "--json"]);
    let start = aion.next();
    assert_eq!(start["type"], "start");
    assert_eq!(start["file"], "main.js");
    assert_eq!(start["preview"], "digitakt");
    assert_eq!(start["device"], Value::Null);
    assert_eq!(start["silent"], true);
    assert_eq!(start["sounds"], Value::Null);
    assert_eq!(start["pattern"]["bpm"], 480.0);
    assert_eq!(start["pattern"]["tracks"][0]["engine"], "tone");
    let pid = pids(&library)[0];

    let mut times = Vec::new();
    for (cycle, bar) in [(1, 1), (1, 2), (2, 1), (2, 2), (3, 1)] {
        let line = aion.next();
        times.push(Instant::now());
        assert_eq!(line, json!({"type": "bar", "cycle": cycle, "bar": bar}));
    }
    // They come one at a time, as each bar starts.
    for pair in times.windows(2) {
        let bar = (pair[1] - pair[0]).as_secs_f64();
        assert!((0.3..0.7).contains(&bar), "{bar}");
    }
    assert!(is_running(pid));

    aion.signal("INT");
    let interrupted = Instant::now();
    let stop = aion.next_of("stop");
    assert_eq!(stop, json!({"type": "stop", "reason": "interrupted"}));
    assert_eq!(aion.line(), None);
    assert_eq!(aion.wait().code(), Some(0));
    assert!(interrupted.elapsed() < Duration::from_secs(2));
    assert_eq!(aion.errors(), "");
    assert_clean(&library, 1);
}

#[test]
fn a_crash_of_scsynth_does_not_end_the_pattern() {
    let library = library(PATTERN);
    let mut aion = Playing::start(&library, &["play", "main.js", "--json"]);
    aion.next_of("bar");
    let first = pids(&library)[0];
    let kill = Command::new("/bin/kill")
        .args(["-9", &first.to_string()])
        .status();
    assert!(kill.unwrap().success());
    let warning = aion.next_of("warning");
    let message = warning["message"].as_str().unwrap();
    assert!(message.contains("signal 9"), "{message}");
    let warning = aion.next_of("warning");
    assert_eq!(warning["message"], "scsynth runs again");
    aion.next_of("bar");
    aion.next_of("bar");
    aion.signal("INT");
    let mut line = aion.next();
    while line["type"] == "bar" {
        line = aion.next();
    }
    assert_eq!(line, json!({"type": "stop", "reason": "interrupted"}));
    assert_eq!(aion.wait().code(), Some(0));
    assert_clean(&library, 2);
}

#[test]
fn the_pattern_goes_on_where_it_was_after_being_suspended() {
    let library = library(PATTERN);
    let mut aion = Playing::start(&library, &["play", "main.js", "--json"]);
    aion.next_of("bar");
    aion.signal("STOP");
    std::thread::sleep(Duration::from_secs(2));
    aion.signal("CONT");
    let warning = aion.next();
    assert_eq!(warning["type"], "warning");
    let message = warning["message"].as_str().unwrap();
    assert!(message.contains("held up for"), "{message}");
    let resumed = Instant::now();
    // Not all at once, although their time has passed.
    for (cycle, bar) in [(1, 2), (2, 1), (2, 2)] {
        let line = json!({"type": "bar", "cycle": cycle, "bar": bar});
        assert_eq!(aion.next(), line);
    }
    assert!(resumed.elapsed() > Duration::from_millis(900));
    aion.signal("INT");
    assert_eq!(aion.next_of("stop")["reason"], "interrupted");
    assert_eq!(aion.wait().code(), Some(0));
    assert_clean(&library, 1);
}

#[test]
fn a_batch_names_each_sound_and_exits() {
    let library = library(PATTERN);
    let args = ["play", "main.js", "--sound", "set", "--once", "--json"];
    let mut aion = Playing::start(&library, &args);
    assert_eq!(aion.next()["sounds"], json!(["set-1", "set-2"]));
    for (name, freq) in [("set-1", 100.0), ("set-2", 200.0)] {
        let sound = json!({
            "type": "sound", "name": name, "engine": "tone", "params": {"freq": freq},
            "duration": null, "seed": 0, "vary": false,
        });
        assert_eq!(aion.next(), sound);
    }
    assert_eq!(aion.next(), json!({"type": "stop", "reason": "finished"}));
    assert_eq!(aion.wait().code(), Some(0));
    assert_clean(&library, 1);
}

#[test]
fn check_and_export_work_while_it_plays_and_saves_change_what_plays() {
    let library = library(PATTERN);
    let save = |file: &str, text: &str| fs::write(library.path().join(file), text).unwrap();
    let mut aion = Playing::start(&library, &["play", "main.js", "--json"]);
    aion.next_of("bar");
    let run = |args: &[&str]| -> Value {
        let output = command(&library, args).output().unwrap();
        serde_json::from_slice(&output.stdout).unwrap()
    };

    // Each compiles or finds the changed engine, whoever is first.
    for round in 0..3 {
        save(
            "engines/tone.scd",
            &TONE.replace("0.1)", &format!("0.2{round})")),
        );
        let checked = run(&["check", "--json"]);
        assert_eq!(checked["ok"], true, "{checked}");
        let exported = run(&["export", "main.js", "--json"]);
        assert_eq!(exported["ok"], true, "{exported}");
        assert_eq!(exported["result"]["sounds"].as_array().unwrap().len(), 3);
        let reload = aion.next_of("reload");
        let expected = json!({
            "type": "reload", "change": "engine", "engines": ["tone"], "pattern": null,
        });
        assert_eq!(reload, expected);
    }

    // The others report a problem in their own way, and playing goes on.
    save("main.js", &PATTERN.replace("[low.", "[\nlow,"));
    let error = aion.next_of("error");
    assert_eq!(error["code"], "js_failed");
    assert_eq!(error["diagnostics"][0]["file"], "main.js");
    assert_eq!(run(&["check", "--json"])["ok"], false);
    save("main.js", &PATTERN.replace("freq: 50", "freq: 60"));
    let reload = aion.next_of("reload");
    assert_eq!(reload["change"], "parameter");
    assert_eq!(reload["pattern"]["tracks"][0]["params"]["freq"], 60.0);
    save("main.js", &PATTERN.replace("bars: 2", "bars: 1"));
    let reload = aion.next_of("reload");
    assert_eq!(reload["change"], "structural");
    assert_eq!(reload["pattern"]["bars"], 1);
    // The hits of the next bar may have been sent already.
    let first = json!({"type": "bar", "cycle": 1, "bar": 1});
    assert!(aion.next_of("bar") == first || aion.next_of("bar") == first);
    aion.signal("INT");
    assert_eq!(aion.next_of("stop")["reason"], "interrupted");
    assert_eq!(aion.wait().code(), Some(0));
    // Each of the 9 exports ran one too.
    assert_clean(&library, 1 + 9);
}

#[test]
fn a_sound_stays_open_and_plays_again_after_a_save() {
    let library = library(PATTERN);
    let args = ["play", "main.js", "--sound", "low"];
    let mut aion = Playing::start(&library, &args);
    assert_eq!(aion.line().unwrap(), "playing main.js: low");
    aion.line();
    assert_eq!(aion.line().unwrap(), "low: tone { freq: 50 }, seed 7");
    // Longer than the sound.
    std::thread::sleep(Duration::from_millis(500));
    fs::write(library.path().join("main.js"), "oops(").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let text = PATTERN.replace("freq: 50", "freq: 70");
    fs::write(library.path().join("main.js"), text).unwrap();
    assert_eq!(aion.line().unwrap(), "reloaded: new parameters");
    assert_eq!(aion.line().unwrap(), "low: tone { freq: 70 }, seed 7");
    aion.signal("INT");
    assert_eq!(aion.line().unwrap(), "stopped");
    assert_eq!(aion.wait().code(), Some(0));
    let errors = aion.errors();
    let errors: Vec<_> = errors.lines().collect();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors[0].starts_with("main.js:1: error: "), "{errors:?}");
    assert_eq!(
        errors[1],
        "aion: could not evaluate main.js; what played before goes on"
    );
    assert_clean(&library, 1);
}

#[test]
fn text_shows_the_pattern_tempo_and_bars() {
    let library = library(PATTERN);
    let mut aion = Playing::start(&library, &["play", "main.js", "--preview", "stereo"]);
    let mut text = Vec::new();
    while text.last().is_none_or(|line| line != "cycle 2, bar 1") {
        text.push(aion.line().unwrap());
    }
    let save = |text: &str| fs::write(library.path().join("main.js"), text).unwrap();
    save(&PATTERN.replace("x..x", "xx.x"));
    let reload = [
        "reloaded: new pattern from the next bar",
        "  pattern: 480 bpm, bars 2, swing 50, seed 0",
        "    track 1: x...xx.x  tone { freq: 50 }, seed 7",
    ];
    let mut line = aion.line().unwrap();
    while line.starts_with("cycle") {
        line = aion.line().unwrap();
    }
    assert_eq!(line, reload[0]);
    assert_eq!(aion.line().unwrap(), reload[1]);
    assert_eq!(aion.line().unwrap(), reload[2]);
    while aion.line().unwrap() != "cycle 1, bar 1" {}
    aion.signal("INT");
    let expected = [
        "playing main.js",
        "  preview stereo, to the default output, muted by AION_SILENT",
        "  pattern: 480 bpm, bars 2, swing 50, seed 0",
        "    track 1: x...x..x  tone { freq: 50 }, seed 7",
        "cycle 1, bar 1",
        "cycle 1, bar 2",
        "cycle 2, bar 1",
    ];
    assert_eq!(text, expected);
    assert_eq!(aion.line().unwrap(), "stopped");
    assert_eq!(aion.wait().code(), Some(0));

    let mut aion = Playing::start(&library, &["play", "main.js", "--sound", "low", "--once"]);
    let text: Vec<_> = std::iter::from_fn(|| aion.line()).collect();
    assert_eq!(text[0], "playing main.js: low");
    assert_eq!(text[2..], ["low: tone { freq: 50 }, seed 7", "stopped"]);
    assert_eq!(aion.wait().code(), Some(0));
}

#[test]
fn it_ends_when_nobody_reads_its_output() {
    let library = library(PATTERN);
    for (run, flag) in ["--json", "--plain"].into_iter().enumerate() {
        let mut aion = Playing::start(&library, &["play", "main.js", flag]);
        // Both print the start first, and then each bar.
        aion.line().unwrap();
        aion.lines = None;
        assert_eq!(aion.wait().code(), Some(1), "{flag}");
        assert_clean(&library, run + 1);
    }
}

/// Stdin is a file, so that what was read from it shows in its position.
#[test]
fn line_logs_and_json_read_no_input_and_write_no_control_codes() {
    let library = library(PATTERN);
    let input = library.path().join("input");
    fs::write(&input, " q\n \n").unwrap();
    let runs: [(&[&str], &str); 6] = [
        (&[], "cycle 1, bar 2"),
        (&["--plain"], "cycle 1, bar 2"),
        (&["--json"], r#""bar":2"#),
        (&["--json", "--plain"], r#""bar":2"#),
        (&["--sound", "low"], "low: tone"),
        (&["--sound", "low", "--plain"], "low: tone"),
    ];
    for (run, (flags, awaited)) in runs.into_iter().enumerate() {
        let mut input = fs::File::open(&input).unwrap();
        let args = [&["play", "main.js"][..], flags].concat();
        let mut command = command(&library, &args);
        command
            .env("TERM", "xterm-256color")
            .stdin(input.try_clone().unwrap());
        let mut aion = Playing::spawn(&mut command);
        let mut output = String::new();
        while !output.contains(awaited) {
            output += &(aion.line().unwrap() + "\n");
        }
        aion.signal("INT");
        while let Some(line) = aion.line() {
            output += &(line + "\n");
        }
        assert_eq!(aion.wait().code(), Some(0), "{flags:?}");
        output += &aion.errors();

        let last = output.lines().last().unwrap();
        if flags.contains(&"--json") {
            for line in output.lines() {
                let line: Value = serde_json::from_str(line).unwrap();
                assert!(line["type"].is_string(), "{line}");
            }
            assert_eq!(last, r#"{"type":"stop","reason":"interrupted"}"#);
        } else {
            assert!(output.starts_with("playing main.js"), "{output}");
            assert_eq!(last, "stopped");
        }
        let is_control = |c: char| c.is_control() && c != '\n';
        assert!(!output.contains(is_control), "{output:?}");
        assert_eq!(input.stream_position().unwrap(), 0, "{flags:?}");
        assert_clean(&library, run + 1);
    }
}

/// `aion play` in a terminal of its own, which `script` makes.
fn terminal(library: &TempDir, config: &std::path::Path, flags: &[&str]) -> Playing {
    let mut command = Command::new("/usr/bin/script");
    command
        .args(["-q", "/dev/null", env!("CARGO_BIN_EXE_aion")])
        .args(["play", "main.js"])
        .args(flags)
        .current_dir(library.path())
        .env("AION_SILENT", "1")
        .env("TERM", "xterm-256color")
        .env("XDG_CONFIG_HOME", config)
        .env("TMPDIR", library.path().join("temporary"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Playing::spawn(&mut command)
}

/// Reads what it shows until it has said `text`.
fn read_until(aion: &mut Playing, output: &mut String, text: &str) {
    let start = output.len();
    while !output[start..].contains(text) {
        let line = aion.line();
        *output += &(line.unwrap_or_else(|| panic!("{text:?}: {output}")) + "\n");
    }
}

/// Types Ctrl-C into the terminal, and reads the rest.
fn stop_in_terminal(aion: &mut Playing, output: &mut String) {
    let input = aion.child.stdin.as_mut().unwrap();
    input.write_all(b"\x03").unwrap();
    while let Some(line) = aion.line() {
        *output += &(line + "\n");
    }
    assert!(aion.wait().success(), "{output}");
}

/// All that a run into the second bar shows, up to Ctrl-C.
fn in_a_terminal(library: &TempDir, config: &std::path::Path, flags: &[&str]) -> String {
    let mut aion = terminal(library, config, flags);
    let mut output = String::new();
    let second_bar = match flags {
        [] => "bar 2/2",
        ["--json"] => r#""bar":2"#,
        _ => "cycle 1, bar 2",
    };
    read_until(&mut aion, &mut output, second_bar);
    stop_in_terminal(&mut aion, &mut output);
    output
}

#[test]
fn a_terminal_shows_one_grid_that_follows_saves_and_goes_away() {
    let library = library(PATTERN);
    let config = library.path().join("config");
    let save = |text: &str| fs::write(library.path().join("main.js"), text).unwrap();
    let mut aion = terminal(&library, &config, &[]);
    let mut output = String::new();
    read_until(&mut aion, &mut output, "loop 2");
    assert!(output.contains("Audio, muted  "), "{output}");
    assert!(output.contains("480 BPM    swing 50%    bar 1/2    loop 1"));
    save("oops(");
    read_until(&mut aion, &mut output, "last valid pattern");
    save(&PATTERN.replace("bpm: 480", "bpm: 240"));
    read_until(&mut aion, &mut output, "240 BPM");
    read_until(&mut aion, &mut output, "Reloaded");
    // Taken from what is on the screen at the end: the block is gone.
    stop_in_terminal(&mut aion, &mut output);
    let last = output.trim_end().lines().last().unwrap();
    let last = last.rsplit(['\r', 'K']).next().unwrap();
    assert!(last.starts_with("stopped main.js in loop 1, "), "{last:?}");
    assert_eq!(output.matches("stopped").count(), 1, "{output}");
    let full = "aion: could not evaluate main.js; what played before goes on";
    assert_eq!(output.matches(full).count(), 1, "{output}");
    assert_eq!(output.matches("main.js:1: error: ").count(), 1, "{output}");
    // No line log, no modes of the terminal, and nothing that does not work yet.
    for absent in ["cycle ", "\x1b[?", "Space"] {
        assert!(!output.contains(absent), "{absent:?}: {output}");
    }
    assert_clean(&library, 1);

    // A sound has no grid.
    let mut aion = terminal(&library, &config, &["--sound", "low"]);
    let mut output = String::new();
    read_until(&mut aion, &mut output, "low: tone { freq: 50 }, seed 7");
    stop_in_terminal(&mut aion, &mut output);
    assert!(output.ends_with("stopped\n"), "{output:?}");
    assert!(!output.contains('\x1b'), "{output:?}");
}

/// Nobody reads what the terminal shows, until its buffers are full and `aion`
/// cannot print any more.
#[test]
fn a_terminal_that_takes_nothing_does_not_hold_up_a_dense_pattern() {
    let name = format!("aion-cli-stalled-{}", std::process::id());
    let (sender, received) = mpsc::channel();
    let client = common::client(&name);
    let _port = client
        .virtual_destination(&name, move |packets| {
            let now = Instant::now();
            for packet in packets.iter() {
                let _ = sender.send((now, packet.data().to_vec()));
            }
        })
        .unwrap();
    // A step takes 62.5 ms, with a note on each track.
    const STEP: f64 = 0.0625;
    let library = library(
        "export default pattern({ bpm: 240 }, Array.from({ length: 16 }, (_, index) =>
            midi(index + 1).play('xxxx')))",
    );
    let config = library.path().join("config");
    let mut aion = terminal(&library, &config, &["--midi", &name]);
    // The notes of the first channel.
    let mut times = Vec::new();
    while times.len() < 160 {
        let (time, bytes) = received.recv_timeout(Duration::from_secs(30)).unwrap();
        let notes = bytes.iter().filter(|byte| **byte == 0x90).count();
        times.extend(std::iter::repeat_n(time, notes));
    }
    for (index, time) in times.iter().enumerate() {
        let expected = index as f64 * STEP;
        let error = (*time - times[0]).as_secs_f64() - expected;
        assert!(error.abs() < 0.05, "step {index}: {error}");
    }
    let mut output = String::new();
    stop_in_terminal(&mut aion, &mut output);
    assert!(!output.contains("held up"), "{output}");
    // It was stuck for most of the time, and did not catch up.
    let frames = output.matches("Ctrl-C stop").count();
    assert!(frames < times.len() / 2, "{frames}");
    assert_eq!(output.matches("stopped main.js").count(), 1, "{output}");
    assert_clean(&library, 1);
}

#[test]
fn only_an_interactive_start_reads_the_theme_that_all_libraries_share() {
    let config = tempfile::tempdir().unwrap();
    let theme = config.path().join("aion/theme.json");
    fs::create_dir(theme.parent().unwrap()).unwrap();
    let libraries = [library(PATTERN), library(PATTERN)];
    let warnings = |output: &str| output.matches("aion: theme ").count();

    fs::write(&theme, r#"{"accent": "red"}"#).unwrap();
    for library in &libraries {
        let output = in_a_terminal(library, config.path(), &[]);
        assert_eq!(warnings(&output), 1, "{output}");
        assert!(output.contains(r#"unknown role "accent""#), "{output}");
        // And it plays on.
        assert!(output.contains("stopped main.js"), "{output}");
    }
    let [library, _] = &libraries;
    for flag in ["--plain", "--json"] {
        let output = in_a_terminal(library, config.path(), &[flag]);
        assert_eq!(warnings(&output), 0, "{flag}: {output}");
    }
    // Pipes, with the same broken file.
    let mut command = command(library, &["play", "main.js", "--sound", "low"]);
    command
        .env("TERM", "xterm-256color")
        .env("XDG_CONFIG_HOME", config.path());
    let mut aion = Playing::spawn(&mut command);
    while !aion.line().unwrap().starts_with("low: ") {}
    aion.signal("INT");
    assert_eq!(aion.wait().code(), Some(0));
    assert_eq!(aion.errors(), "");

    // The next start sees the mended file.
    fs::write(&theme, r##"{"error": "#ff0000"}"##).unwrap();
    for library in &libraries {
        let output = in_a_terminal(library, config.path(), &[]);
        assert_eq!(warnings(&output), 0, "{output}");
    }
}

#[test]
fn clipping_shows_in_a_line_log_and_in_json() {
    let library = library(PATTERN);
    let loud = TONE.replace("0, amp)", "0, amp * 20)");
    fs::write(library.path().join("engines/tone.scd"), loud).unwrap();
    let run = |flag: &str| {
        let args = ["play", "main.js", "--sound", "low", "--once", flag];
        let output = command(&library, &args).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{text}{errors}");
        String::from_utf8(output.stdout).unwrap()
    };
    let text = run("--plain");
    assert!(text.contains("\nclipping: "), "{text}");
    assert!(text.ends_with("\nstopped\n"), "{text}");
    let text = run("--json");
    assert!(text.contains(r#"{"type":"clip","over_db":"#), "{text}");
}

#[test]
fn wrong_usage_is_a_line_too() {
    let library = library(PATTERN);
    let run = |args: &[&str]| -> (Option<i32>, Value) {
        let output = command(&library, args).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        (output.status.code(), serde_json::from_str(&text).unwrap())
    };
    for (args, problem) in [
        (&["play", "--json"][..], "<FILE>"),
        (&["--json", "play"], "<FILE>"),
        (&["play", "main.js", "--preview", "foo", "--json"], "'foo'"),
        (&["play", "main.js", "--loud", "--json"], "'--loud'"),
        (&["play", "main.js", "--once", "--json"], "--sound <SOUND>"),
    ] {
        let (code, line) = run(args);
        assert_eq!(code, Some(2), "{args:?}");
        assert_eq!(line["type"], "error", "{line}");
        assert_eq!(line["code"], "usage", "{line}");
        assert_eq!(line["diagnostics"], json!([]), "{line}");
        assert!(
            line["message"].as_str().unwrap().contains(problem),
            "{line}"
        );
    }
    let (code, line) = run(&["play", "--help", "--json"]);
    assert_eq!((code, &line["type"]), (Some(0), &json!("help")));

    // Other commands keep their envelope, whatever their arguments are called.
    for args in [&["export", "--json"][..], &["check", "play", "--json"]] {
        let (code, line) = run(args);
        assert_eq!(code, Some(2), "{args:?}");
        assert_eq!(line["ok"], false, "{line}");
        assert_eq!(line["error"]["code"], "usage", "{line}");
        assert_eq!(line["type"], Value::Null, "{line}");
    }
}

#[test]
fn errors_are_lines_too() {
    let library = library(r#"export const wild = sound("tone", { freq: 1 })"#);
    let run = |args: &[&str]| {
        let output = command(&library, args).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let text = String::from_utf8(output.stdout).unwrap();
        let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
        lines.collect::<Vec<Value>>()
    };

    let lines = run(&["play", "main.js", "--sound", "wild", "--json"]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["type"], "error");
    assert_eq!(lines[0]["code"], "play_failed");
    assert_eq!(lines[0]["diagnostics"][0]["file"], "main.js");
    assert_eq!(lines[0]["diagnostics"][0]["line"], 1);
    // Nothing was started for it.
    assert_clean(&library, 0);

    fs::write(library.path().join("main.js"), PATTERN).unwrap();
    let lines = run(&["play", "main.js", "--device", "No Such Device", "--json"]);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["code"], "audio_device_not_found");
    let message = lines[0]["message"].as_str().unwrap();
    assert!(message.contains("\"No Such Device\""), "{message}");
    assert_eq!(lines[1], json!({"type": "stop", "reason": "failed"}));
    assert_clean(&library, 1);
}

/// The port belongs to another process than `aion`, as a device does.
#[test]
fn a_midi_port_that_appears_while_it_plays_can_be_used() {
    let name = format!("aion-cli-test-{}", std::process::id());
    let library = library(PATTERN);
    let args = ["play", "main.js", "--json", "--midi", &name];
    let mut aion = Playing::start(&library, &args);
    // Without the port, there would be bars and nothing else for ever.
    aion.limit(Duration::from_secs(60));
    assert_eq!(aion.next()["midi"], Value::Null);
    aion.next_of("bar");
    let with_midi = PATTERN.replace("[low.", "[midi(5).play('x...'), low.");
    let save = |text: &str| fs::write(library.path().join("main.js"), text).unwrap();
    save(&with_midi);
    let error = aion.next_of("error");
    assert_eq!(error["code"], "no_midi_port");
    assert!(error["message"].as_str().unwrap().contains(&name));

    let (sender, received) = mpsc::channel();
    let client = common::client(&name);
    let port = client.virtual_destination(&name, move |packets| {
        for packet in packets.iter() {
            let _ = sender.send(packet.data().to_vec());
        }
    });
    let port = port.unwrap();
    std::thread::sleep(Duration::from_millis(500));
    save(&format!("{with_midi} "));
    let reload = aion.next_of("reload");
    assert_eq!(reload["change"], "structural");
    let midi = json!({"channel": 5, "note": 60});
    assert_eq!(reload["pattern"]["tracks"][0]["midi"], midi);
    for _ in 0..3 {
        aion.next_of("bar");
    }
    aion.signal("INT");
    assert_eq!(aion.next_of("stop")["reason"], "interrupted");
    assert_eq!(aion.wait().code(), Some(0));
    assert_clean(&library, 1);

    std::thread::sleep(Duration::from_millis(100));
    drop(port);
    let bytes: Vec<u8> = received.try_iter().flatten().collect();
    assert_eq!(bytes.first(), Some(&0xfa));
    assert_eq!(bytes.last(), Some(&0xfc));
    let count = |status: u8| bytes.iter().filter(|byte| **byte == status).count();
    assert!(count(0x94) > 0);
    assert_eq!(count(0x94), count(0x84));
}

#[test]
fn midi_shows_in_text_and_needs_a_port() {
    let name = format!("aion-cli-text-{}", std::process::id());
    let client = common::client(&name);
    let _port = client.virtual_destination(&name, |_| {}).unwrap();
    let library = library("export default pattern({ bpm: 480 }, [midi(5).play('x...')])");
    let output = command(&library, &["play", "main.js"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(errors.contains("set midi_device in aion.json or use --midi <name>"));
    assert!(errors.contains(&format!("{name:?}")), "{errors}");

    let mut aion = Playing::start(&library, &["play", "main.js", "--midi", &name]);
    let mut text = String::new();
    for _ in 0..5 {
        text += &(aion.line().unwrap() + "\n");
    }
    assert!(text.contains(&format!("  MIDI to {name}\n")), "{text}");
    assert!(
        text.contains("    track 1: x...  MIDI channel 5, note 60\n"),
        "{text}"
    );
    aion.signal("INT");
    assert_eq!(aion.wait().code(), Some(0));

    let output = command(&library, &["inspect", "--json"]).output().unwrap();
    let inspected: Value = serde_json::from_slice(&output.stdout).unwrap();
    let track = &inspected["result"]["files"][0]["pattern"]["tracks"][0];
    let midi = json!({"midi": {"channel": 5, "note": 60}, "steps": [{}, null, null, null]});
    assert_eq!(*track, midi);
}

/// With an offset, the note-off and the stop are still to be sent for a while
/// after the first signal. A second one must not end the program before then.
#[test]
fn a_second_signal_soon_after_the_first_still_ends_the_note() {
    let name = format!("aion-cli-twice-{}", std::process::id());
    let (sender, received) = mpsc::channel();
    let client = common::client(&name);
    let _port = client
        .virtual_destination(&name, move |packets| {
            for packet in packets.iter() {
                let _ = sender.send(packet.data().to_vec());
            }
        })
        .unwrap();
    // A note that lasts half a second.
    let library = library("export default pattern({ bpm: 30 }, [midi(5).play('x...')])");
    fs::write(
        library.path().join("aion.json"),
        r#"{"sc_version": "3.14.1", "sc_path": "stand-ins", "midi_offset_ms": 150}"#,
    )
    .unwrap();

    let pairs = [("INT", "INT"), ("HUP", "TERM"), ("TERM", "HUP")];
    for (run, (first, second)) in pairs.into_iter().enumerate() {
        let args = ["play", "main.js", "--json", "--midi", &name];
        let mut aion = Playing::start(&library, &args);
        let mut bytes = Vec::new();
        while !bytes.contains(&0x94) {
            bytes.extend(received.recv_timeout(Duration::from_secs(30)).unwrap());
        }
        aion.signal(first);
        std::thread::sleep(Duration::from_millis(80));
        aion.signal(second);
        assert_eq!(aion.next_of("stop")["reason"], "interrupted", "{first}");
        assert_eq!(aion.wait().code(), Some(0), "{first} then {second}");
        assert_eq!(aion.errors(), "");
        assert_clean(&library, run + 1);

        std::thread::sleep(Duration::from_millis(100));
        bytes.extend(received.try_iter().flatten());
        assert_eq!(bytes.last(), Some(&0xfc), "{first}: {bytes:x?}");
        let count = |status: u8| bytes.iter().filter(|byte| **byte == status).count();
        assert_eq!(count(0x94), count(0x84), "{first}: {bytes:x?}");
    }
}

/// Stopping hangs here because nobody takes the first line, which is too long
/// for the pipe.
#[test]
fn a_signal_a_second_after_the_first_ends_a_stop_that_hangs() {
    // The names of its sounds make 300 kB.
    let many = "many".repeat(75);
    let library = library(&format!(
        "export const {many} = Array.from({{ length: 1000 }}, () => sound('tone', {{ freq: 100 }}))"
    ));
    for (run, (name, number)) in [("HUP", 1), ("INT", 2), ("TERM", 15)]
        .into_iter()
        .enumerate()
    {
        let args = ["play", "main.js", "--sound", &many, "--json"];
        let mut child = command(&library, &args).spawn().unwrap();
        // Once one byte is here it is printing, and it stays at that.
        let mut output = child.stdout.take().unwrap();
        output.read_exact(&mut [0]).unwrap();
        let mut aion = Playing { child, lines: None };
        let pid = pids(&library)[run];
        aion.signal(name);
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(aion.child.try_wait().unwrap(), None, "{name}");
        aion.signal(name);
        assert_eq!(aion.wait().code(), Some(128 + number), "{name}");
        // The watchdog needs a moment.
        let deadline = Instant::now() + Duration::from_secs(5);
        while is_running(pid) {
            assert!(Instant::now() < deadline, "scsynth {pid} is still running");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Muting is about the audio only: MIDI is sent the same way with and without
/// `AION_SILENT`, whatever the output looks like.
#[test]
fn muting_changes_neither_the_midi_nor_the_output_format() {
    let name = format!("aion-cli-muted-{}", std::process::id());
    let (sender, received) = mpsc::channel();
    let client = common::client(&name);
    let _port = client
        .virtual_destination(&name, move |packets| {
            for packet in packets.iter() {
                let _ = sender.send(packet.data().to_vec());
            }
        })
        .unwrap();
    let library = library("export default pattern({ bpm: 480 }, [midi(5).play('x...')])");

    let mut starts = Vec::new();
    let runs = [
        ("1", "--json"),
        ("0", "--json"),
        ("1", "--plain"),
        ("0", "--plain"),
    ];
    for (run, (silent, flag)) in runs.into_iter().enumerate() {
        let args = ["play", "main.js", flag, "--midi", &name];
        let mut command = command(&library, &args);
        command.env("AION_SILENT", silent);
        let mut aion = Playing::spawn(&mut command);
        let is_muted = silent == "1";
        if flag == "--json" {
            let start = aion.next();
            assert_eq!(start["silent"], is_muted, "{start}");
            assert_eq!(start["midi"], name.as_str());
            while aion.next_of("bar")["cycle"] != 3 {}
        } else {
            assert_eq!(aion.line().unwrap(), "playing main.js");
            let line = aion.line().unwrap();
            assert_eq!(line.ends_with(", muted by AION_SILENT"), is_muted, "{line}");
            while aion.line().unwrap() != "cycle 3, bar 1" {}
        }
        aion.signal("INT");
        assert_eq!(aion.wait().code(), Some(0));
        assert_clean(&library, run + 1);

        std::thread::sleep(Duration::from_millis(100));
        let bytes: Vec<u8> = received.try_iter().flatten().collect();
        assert_eq!(bytes.first(), Some(&0xfa), "{silent} {flag}");
        assert_eq!(bytes.last(), Some(&0xfc), "{silent} {flag}");
        let count = |status: u8| bytes.iter().filter(|byte| **byte == status).count();
        assert!(count(0x94) >= 2, "{bytes:x?}");
        assert_eq!(count(0x94), count(0x84), "{bytes:x?}");
        // Start, the clock and the notes of the first bar.
        starts.push(bytes[..100].to_vec());
    }
    for start in &starts {
        assert_eq!(start, &starts[0]);
    }
}
