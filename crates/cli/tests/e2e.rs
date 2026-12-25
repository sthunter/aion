//! The loops of an agent and of a user, from `aion init` on, and what every
//! command answers a program, with the installed SuperCollider.
//!
//! Nothing here makes sound: [`Library::command`] is the only way that a test
//! starts `aion`, and it sets `AION_SILENT=1`. MIDI only goes to a port that
//! the test makes itself.

use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use coremidi::Client;
use serde_json::{Value, json};
use tempfile::TempDir;

/// Set in the environment of every `aion` of one [`Library`], and so of every
/// process that it starts. It is what tells those apart from anyone else's.
const MARK: &str = "AION_E2E_RUN";

/// A directory with a library in `lib`, which `aion init` has yet to make.
struct Library {
    dir: TempDir,
    mark: String,
    /// The process groups of the `aion`s that ran.
    groups: RefCell<Vec<u32>>,
}

impl Library {
    fn empty() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("temporary")).unwrap();
        // It ends in a dot, so that no mark is the start of another.
        let mark = format!("{}-{count}.", std::process::id());
        Self {
            dir,
            mark,
            groups: RefCell::new(Vec::new()),
        }
    }

    /// A new library.
    fn new() -> Self {
        let library = Self::empty();
        let output = library.run_in(library.dir.path().to_owned(), &["init", "lib", "--json"]);
        success(&output);
        library
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("lib")
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.root().join(file)).unwrap()
    }

    /// Saves in one step, as an editor does, so that `aion play` never reads
    /// half a file.
    fn save(&self, file: &str, text: &str) {
        let new = self.dir.path().join("saved");
        fs::write(&new, text).unwrap();
        fs::rename(new, self.root().join(file)).unwrap();
    }

    /// Saves `file` with `from`, which it holds once, replaced by `to`.
    #[track_caller]
    fn edit(&self, file: &str, from: &str, to: &str) {
        let text = self.read(file);
        assert_eq!(text.matches(from).count(), 1, "{from:?} in {file}");
        self.save(file, &text.replace(from, to));
    }

    /// The line of `file` that holds `text`, counted from 1.
    #[track_caller]
    fn line_of(&self, file: &str, text: &str) -> usize {
        let found = self.read(file).lines().position(|l| l.contains(text));
        found.expect(text) + 1
    }

    fn command(&self, directory: PathBuf, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_aion"));
        command
            .args(args)
            .current_dir(directory)
            .env("AION_SILENT", "1")
            .env(MARK, &self.mark)
            .env("TMPDIR", self.dir.path().join("temporary"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // As a shell does it, so that Ctrl-C reaches only this program.
            .process_group(0);
        command
    }

    fn spawn(&self, directory: PathBuf, args: &[&str]) -> Child {
        let child = self.command(directory, args).spawn().unwrap();
        self.groups.borrow_mut().push(child.id());
        child
    }

    /// Runs `aion` to its end. Nothing is to be left of it.
    fn run_in(&self, directory: PathBuf, args: &[&str]) -> Output {
        let output = self.spawn(directory, args).wait_with_output().unwrap();
        self.assert_nothing_left();
        output
    }

    /// Runs `aion` in the library to its end.
    fn run(&self, args: &[&str]) -> Output {
        self.run_in(self.root(), args)
    }

    /// The processes that this library's `aion`s started and that still run,
    /// `aion` among them. A process is one of them if it has the mark, or is in
    /// the group of one of those `aion`s. The system hides the environment of
    /// its own programs, such as `/bin/sh`, so those are found by their group.
    /// `scsynth` has a group of its own, and is found by its mark.
    fn processes(&self) -> Vec<String> {
        let output = Command::new("/bin/ps")
            .args(["-axEww", "-o", "pid=,pgid=,command="])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let mark = format!("{MARK}={}", self.mark);
        let groups = self.groups.borrow();
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| {
                let mut words = line.split_whitespace().skip(1);
                let group: u32 = words.next().unwrap().parse().unwrap();
                groups.contains(&group) || words.any(|word| word == mark)
            })
            // Without the environment, which is long and not the test's to show.
            .map(|line| line.chars().take(160).collect())
            .collect()
    }

    #[track_caller]
    fn assert_nothing_left(&self) {
        let left = self.processes();
        assert!(left.is_empty(), "still running: {left:#?}");
    }
}

/// The JSON of a command that printed one line and nothing else.
#[track_caller]
fn envelope(output: &Output) -> Value {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let value: Value = serde_json::from_str(&text).unwrap();
    for diagnostic in value["diagnostics"].as_array().expect("diagnostics") {
        assert_keys(diagnostic, &["file", "line", "message", "severity"]);
    }
    value
}

#[track_caller]
fn assert_keys(value: &Value, expected: &[&str]) {
    let mut keys: Vec<_> = value.as_object().expect("an object").keys().collect();
    keys.sort();
    assert_eq!(keys, expected, "{value}");
}

/// The envelope of a command that worked.
#[track_caller]
fn success(output: &Output) -> Value {
    let value = envelope(output);
    assert_eq!(output.status.code(), Some(0), "{value}");
    assert_keys(&value, &["diagnostics", "ok", "result"]);
    assert_eq!(value["ok"], true);
    value
}

/// The envelope of a command that failed with this exit code and error code.
/// `partly` is whether it has a result as well.
#[track_caller]
fn failure(output: &Output, exit: i32, code: &str, partly: bool) -> Value {
    let value = envelope(output);
    assert_eq!(output.status.code(), Some(exit), "{value}");
    let keys: &[&str] = if partly {
        &["diagnostics", "error", "ok", "result"]
    } else {
        &["diagnostics", "error", "ok"]
    };
    assert_keys(&value, keys);
    assert_eq!(value["ok"], false);
    assert_keys(&value["error"], &["code", "message"]);
    assert_eq!(value["error"]["code"], code, "{value}");
    value
}

/// The lines of an `aion play --json` that ended.
#[track_caller]
fn play_lines(output: &Output, exit: i32) -> Vec<Value> {
    assert_eq!(output.status.code(), Some(exit), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(lines.iter().all(|l| l["type"].is_string()), "{text}");
    lines
}

/// The engine that the library's `AGENTS.md` shows how to write.
fn example_engine(library: &Library) -> String {
    let guide = library.read("AGENTS.md");
    let (_, rest) = guide.split_once("```supercollider\n").unwrap();
    rest.split_once("```").unwrap().0.to_owned()
}

const TOMS: &str = r#"const random = rng(1)
export const toms = Array.from({ length: 4 }, () =>
  sound("tom", { freq: 80 + 120 * random(), decay: 0.1 + 0.3 * random() }),
)
"#;

#[test]
fn an_agent_adds_an_engine_exports_a_batch_and_mends_what_it_broke() {
    let library = Library::new();
    success(&library.run(&["check", "--json"]));

    let engine = example_engine(&library);
    library.save("engines/tom.scd", &engine);
    library.save("patterns/toms.js", TOMS);
    let checked = success(&library.run(&["check", "--json"]));
    let tom = json!({"name": "tom", "status": "compiled"});
    let engines = checked["result"]["engines"].as_array().unwrap();
    assert!(engines.contains(&tom), "{checked}");
    success(&library.run(&["inspect", "--json"]));

    let args = ["export", "patterns/toms.js", "--sound", "toms", "--json"];
    let exported = success(&library.run(&args));
    let sounds = exported["result"]["sounds"].as_array().unwrap();
    assert_eq!(sounds.len(), 4);
    for (index, sound) in sounds.iter().enumerate() {
        let path = sound["path"].as_str().unwrap();
        assert_eq!(path, format!("exports/toms-{}.wav", index + 1));
        assert_eq!(sound["warnings"], json!([]));
        let analysis = success(&library.run(&["analyze", path, "--json"]));
        assert_eq!(analysis["result"]["channels"], 1);
        assert_eq!(analysis["result"]["duration"], sound["duration"]);
        assert!(analysis["result"]["peak_dbfs"].as_f64().unwrap() > -1.0);
    }

    // A name that does not exist, and a parenthesis too many.
    for (from, to, problem) in [
        ("LFTri.ar(pitch)", "LFTri.ar(pich)", "'pich' not defined"),
        ("LFTri.ar(pitch);", "LFTri.ar(pitch));", "Parse error"),
    ] {
        let line = library.line_of("engines/tom.scd", from);
        library.edit("engines/tom.scd", from, to);

        let output = library.run(&["check", "--json"]);
        let checked = failure(&output, 1, "check_failed", false);
        let diagnostics = checked["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 1, "{checked}");
        assert_eq!(diagnostics[0]["file"], "engines/tom.scd");
        assert_eq!(diagnostics[0]["line"], line, "{checked}");
        assert_eq!(diagnostics[0]["severity"], "error");
        let message = diagnostics[0]["message"].as_str().unwrap();
        assert!(message.contains(problem), "{message}");

        let output = library.run(&["check"]);
        assert_eq!(output.status.code(), Some(1));
        let errors = String::from_utf8(output.stderr).unwrap();
        let place = format!("engines/tom.scd:{line}: error: ");
        assert!(errors.starts_with(&place), "{errors}");

        library.save("engines/tom.scd", &engine);
        success(&library.run(&["check", "--json"]));
    }
}

#[test]
fn every_command_answers_a_program_the_same_way() {
    let library = Library::new();
    let outside = library.dir.path().to_owned();

    // What works, in text and as JSON.
    for args in [
        &["check"][..],
        &["inspect"],
        &["export", "patterns/first.js"],
        &["export", "patterns/first.js", "--pattern"],
        &["analyze", "exports/kick.wav"],
        &["--help"],
        &["--version"],
        &["help"],
        &["help", "export"],
        &["export", "--help"],
    ] {
        let output = library.run(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        assert!(!output.stdout.is_empty(), "{args:?}");
        success(&library.run(&[args, &["--json"]].concat()));
        success(&library.run(&[&["--json"], args].concat()));
    }
    let output = library.run_in(outside.clone(), &["init", "other", "--json"]);
    success(&output);

    // What fails, with its error code.
    library.save(
        "patterns/wrong.js",
        "export const low = sound('kick', { freq: 1 })",
    );
    for (args, code, partly) in [
        (&["init", "."][..], "target_not_empty", false),
        (&["check"], "check_failed", false),
        (&["export", "none.js"], "js_unreadable", false),
        (
            &["export", "patterns/first.js", "--sound", "none"],
            "sound_not_found",
            false,
        ),
        (&["export", "patterns/wrong.js"], "export_failed", true),
        (
            &["export", "patterns/wrong.js", "--pattern"],
            "no_pattern",
            false,
        ),
        (&["analyze", "none.wav"], "wav_unreadable", false),
    ] {
        let output = library.run(args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(
            errors.contains("\naion: ") || errors.starts_with("aion: "),
            "{errors}"
        );
        failure(&library.run(&[args, &["--json"]].concat()), 1, code, partly);
    }
    let kick = library.read("engines/kick.scd");
    library.save("engines/kick.scd", "SinOsc.ar(");
    failure(
        &library.run(&["inspect", "--json"]),
        1,
        "inspect_failed",
        false,
    );
    for args in [&["check"][..], &["inspect"], &["export", "a.js"]] {
        let output = library.run_in(outside.clone(), &[args, &["--json"]].concat());
        failure(&output, 1, "config_unreadable", false);
    }

    library.save("engines/kick.scd", &kick);

    // A command line that is wrong.
    for args in [
        &["init"][..],
        &["check", "more"],
        &["inspect", "--more"],
        &["export"],
        &["export", "patterns/first.js", "--cycles", "2"],
        &["analyze"],
        &["nothing"],
        &["help", "nothing"],
    ] {
        let output = library.run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
        failure(
            &library.run(&[args, &["--json"]].concat()),
            2,
            "usage",
            false,
        );
    }

    // `play` prints lines instead, for its help and its errors too.
    for args in [
        &["play", "--help", "--json"][..],
        &["help", "play", "--json"],
        &["--json", "help", "play"],
    ] {
        let lines = play_lines(&library.run(args), 0);
        assert_eq!(lines.len(), 1, "{args:?}");
        assert_eq!(lines[0]["type"], "help", "{args:?}");
    }
    for (args, exit, code) in [
        (&["play", "--json"][..], 2, "usage"),
        (&["play", "none.js", "--json"], 1, "js_unreadable"),
        (&["play", "patterns/wrong.js", "--json"], 1, "no_pattern"),
    ] {
        let lines = play_lines(&library.run(args), exit);
        assert_eq!(lines.len(), 1, "{args:?}");
        assert_eq!(lines[0]["type"], "error", "{args:?}");
        assert_eq!(lines[0]["code"], code, "{args:?}");
    }
    let args = ["play", "patterns/wrong.js", "--sound", "low", "--json"];
    let lines = play_lines(&library.run(&args), 1);
    assert_eq!(lines[0]["code"], "play_failed", "{lines:?}");
    assert_eq!(lines[0]["diagnostics"][0]["file"], "patterns/wrong.js");
}

/// `aion play --json` while it runs.
struct Playing<'a> {
    library: &'a Library,
    child: Child,
    lines: Receiver<String>,
}

impl<'a> Playing<'a> {
    fn start(library: &'a Library, args: &[&str]) -> Self {
        let mut child = library.spawn(library.root(), args);
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            library,
            child,
            lines,
        }
    }

    /// The next line of this type. Fails on an error line on the way there.
    #[track_caller]
    fn next_of(&mut self, kind: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).expect(kind);
            let line: Value = serde_json::from_str(&line).unwrap();
            assert_ne!(line["type"], "error", "{line}");
            if line["type"] == kind {
                return line;
            }
        }
    }

    /// Presses Ctrl-C, and checks that it ends as it should.
    #[track_caller]
    fn stop(mut self) {
        let group = format!("-{}", self.child.id());
        let mut kill = Command::new("/bin/kill");
        kill.args(["-INT", "--", &group]);
        assert!(kill.status().unwrap().success());
        let stop = self.next_of("stop");
        assert_eq!(stop, json!({"type": "stop", "reason": "interrupted"}));
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "aion is still running");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(status.code(), Some(0));
        let mut errors = String::new();
        let mut stderr = self.child.stderr.take().unwrap();
        stderr.read_to_string(&mut errors).unwrap();
        assert_eq!(errors, "");
        self.library.assert_nothing_left();
    }
}

impl Drop for Playing<'_> {
    fn drop(&mut self) {
        // After a failed test. This ends its scsynth too.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const FIRST: &str = "patterns/first.js";

/// While the starter pattern plays: edits a parameter, edits steps, and exports
/// the sound that was edited.
#[track_caller]
fn edit_and_export(library: &Library, aion: &mut Playing) {
    aion.next_of("bar");
    // Or finding nothing left at the end would prove nothing.
    let running = library.processes();
    for program in ["aion play", "scsynth -u"] {
        assert!(running.iter().any(|p| p.contains(program)), "{running:#?}");
    }

    library.edit(FIRST, "freq: 55,", "freq: 49,");
    let reload = aion.next_of("reload");
    assert_eq!(reload["change"], "parameter", "{reload}");
    assert_eq!(reload["pattern"]["tracks"][3]["params"]["freq"], 49.0);

    library.edit(FIRST, "x... .... x.x. ....", "x... x... x... x...");
    let reload = aion.next_of("reload");
    assert_eq!(reload["change"], "structural", "{reload}");
    let steps = &reload["pattern"]["tracks"][0]["steps"];
    assert_eq!(steps[4], json!({}), "{reload}");
    aion.next_of("bar");

    let args = ["export", FIRST, "--sound", "bass", "--json"];
    // `aion play` still runs, so `stop` looks for what this leaves behind.
    let export = library.spawn(library.root(), &args);
    let output = export.wait_with_output().unwrap();
    let exported = success(&output);
    let bass = &exported["result"]["sounds"][0];
    assert_eq!(bass["params"]["freq"], 49.0);
    assert!(library.root().join("exports/bass.wav").is_file());
    // It still plays.
    aion.next_of("bar");
    aion.next_of("bar");
}

#[test]
fn a_user_plays_edits_exports_and_stops() {
    let library = Library::new();
    let mut aion = Playing::start(&library, &["play", FIRST, "--json"]);
    let start = aion.next_of("start");
    assert_eq!(start["silent"], true);
    assert_eq!(start["midi"], Value::Null);
    edit_and_export(&library, &mut aion);
    aion.stop();
}

#[test]
fn a_user_does_the_same_with_a_midi_track() {
    let library = Library::new();
    let name = format!("aion-e2e-{}", std::process::id());
    let (sender, received) = mpsc::channel();
    let client = Client::new(&name).unwrap();
    let port = client
        .virtual_destination(&name, move |packets| {
            for packet in packets.iter() {
                let _ = sender.send(packet.data().to_vec());
            }
        })
        .unwrap();
    // Last, so that the seeds of the sounds stay as they are.
    library.edit(
        FIRST,
        "\n  ]),\n])",
        "\n  ]),\n  midi(1).play(\"x...\"),\n])",
    );

    let mut aion = Playing::start(&library, &["play", FIRST, "--json", "--midi", &name]);
    let start = aion.next_of("start");
    assert_eq!(start["silent"], true);
    assert_eq!(start["midi"], *name);
    edit_and_export(&library, &mut aion);

    library.edit(FIRST, "midi(1)", "midi(1, { note: 62 })");
    let reload = aion.next_of("reload");
    assert_eq!(reload["change"], "parameter", "{reload}");
    library.edit(FIRST, "play(\"x...\")", "play(\"x.x.\")");
    let reload = aion.next_of("reload");
    assert_eq!(reload["change"], "structural", "{reload}");
    for _ in 0..3 {
        aion.next_of("bar");
    }
    let args = ["export", FIRST, "--pattern", "--json"];
    // `aion play` still runs, so `stop` looks for what this leaves behind.
    let export = library.spawn(library.root(), &args);
    let output = export.wait_with_output().unwrap();
    let exported = success(&output);
    let warnings = exported["result"]["warnings"].to_string();
    assert!(warnings.contains("MIDI"), "{warnings}");
    aion.next_of("bar");
    aion.stop();

    std::thread::sleep(Duration::from_millis(200));
    drop(port);
    // CoreMIDI can put messages for the same time into one packet.
    let bytes: Vec<u8> = received.try_iter().flatten().collect();
    assert_eq!(bytes.first(), Some(&0xfa), "no start");
    assert_eq!(bytes.last(), Some(&0xfc), "no stop");
    let notes = |status: u8, note: u8| {
        let messages = bytes.windows(2);
        messages.filter(|m| m == &[status, note]).count()
    };
    for note in [60, 62] {
        assert!(notes(0x90, note) > 0, "no note {note}");
        assert_eq!(notes(0x90, note), notes(0x80, note), "note {note} hangs");
    }
}
