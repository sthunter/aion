//! `aion init` with the installed SuperCollider. Engines are rendered offline
//! with `scsynth -N`, and `aion play` is muted, so nothing makes sound.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use aion_engine::supercollider::{SearchEnv, resolve};
use serde_json::{Value, json};
use tempfile::TempDir;

const ENGINES: [&str; 4] = ["bass", "hat", "kick", "snare"];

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

/// A new library in a directory with a space in its name.
fn library() -> (TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let output = aion(dir.path(), &["init", "my library", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let root = dir.path().join("my library");
    (dir, root)
}

/// The names and contents of everything under `root`.
fn contents(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut directories = vec![root.to_owned()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().display().to_string();
            if path.is_dir() {
                directories.push(path);
                found.insert(name, None);
            } else {
                found.insert(name, Some(fs::read(path).unwrap()));
            }
        }
    }
    found
}

#[track_caller]
fn assert_checks(root: &Path, engines: &[&str]) {
    let output = aion(root, &["check", "--json"]);
    let value = json_of(&output);
    assert!(output.status.success(), "{value}");
    assert_eq!(value["diagnostics"], json!([]));
    let found: Vec<_> = value["result"]["engines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|engine| engine["name"].as_str().unwrap())
        .collect();
    assert_eq!(found, engines);
}

#[test]
fn a_new_library_passes_check() {
    let dir = tempfile::tempdir().unwrap();
    let output = aion(dir.path(), &["init", "new/library", "--json"]);
    let value = json_of(&output);
    assert!(output.status.success(), "{value}");
    assert_eq!(value["diagnostics"], json!([]));

    let root = dir.path().join("new/library");
    let files = contents(&root);
    let written: Vec<_> = files
        .iter()
        .filter(|(_, text)| text.is_some())
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        written,
        [
            ".gitignore",
            "AGENTS.md",
            "aion.json",
            "engines/bass.scd",
            "engines/hat.scd",
            "engines/kick.scd",
            "engines/snare.scd",
            "patterns/first.js",
        ]
    );
    assert_eq!(value["result"]["files"].as_array().unwrap().len(), 8);
    assert_eq!(files[".gitignore"], Some(b".cache/\nexports/\n".to_vec()));
    let settings: Value = serde_json::from_slice(files["aion.json"].as_ref().unwrap()).unwrap();
    assert_eq!(
        settings,
        json!({"sc_version": value["result"]["sc_version"]})
    );

    assert_checks(&root, &ENGINES);
}

#[test]
fn an_empty_directory_is_filled() {
    let dir = tempfile::tempdir().unwrap();
    let output = aion(dir.path(), &["init", "."]);
    assert!(output.status.success(), "{output:?}");
    assert!(dir.path().join("patterns/first.js").is_file());
}

#[test]
fn a_directory_with_something_in_it_is_refused() {
    for name in ["notes.txt", ".hidden", "engines/kick.scd"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "mine").unwrap();
        let before = contents(dir.path());

        let output = aion(dir.path(), &["init", ".", "--json"]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(json_of(&output)["error"]["code"], "target_not_empty");
        assert_eq!(contents(dir.path()), before);
    }
}

#[test]
fn a_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("taken"), "mine").unwrap();
    let before = contents(dir.path());
    let output = aion(dir.path(), &["init", "taken", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(json_of(&output)["error"]["code"], "target_not_directory");
    assert_eq!(contents(dir.path()), before);
}

/// Every fenced block of the guide, as its language and what is in it.
#[track_caller]
fn blocks(guide: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    let mut lines = guide.split_inclusive('\n');
    let mut offset = 0;
    while let Some(line) = lines.next() {
        offset += line.len();
        let Some(language) = line.trim().strip_prefix("```") else {
            continue;
        };
        let start = offset;
        let end = lines.by_ref().find_map(|line| {
            offset += line.len();
            (line.trim() == "```").then(|| offset - line.len())
        });
        let end = end.expect("every block of the guide is closed");
        found.push((language, &guide[start..end]));
    }
    found
}

/// Runs `aion play`, muted, until it says that something plays.
#[track_caller]
fn assert_plays(root: &Path, args: &[&str]) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_aion"))
        .args(args)
        .arg("--json")
        .env("AION_SILENT", "1")
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let plays = lines.by_ref().map_while(Result::ok).any(|line| {
        let line: Value = serde_json::from_str(&line).unwrap();
        line["type"] == "bar" || line["type"] == "sound"
    });
    let mut kill = Command::new("/bin/kill");
    kill.args(["-INT", &child.id().to_string()]);
    assert!(kill.status().unwrap().success());
    // Reads the rest, so that it can end.
    lines.for_each(drop);
    assert!(child.wait().unwrap().success(), "{args:?}");
    assert!(plays, "{args:?}");
}

#[test]
fn everything_the_guide_shows_works() {
    let (_dir, root) = library();
    let guide = fs::read_to_string(root.join("AGENTS.md")).unwrap();

    // Each block is tried below, according to its language. One that is new to
    // this test must not go by untried.
    let all = blocks(&guide);
    for (language, block) in &all {
        match *language {
            "js" | "sh" | "supercollider" | "text" => {}
            // The list of the library's files is the only thing not to try.
            "" => assert!(block.starts_with("aion.json "), "{block}"),
            _ => panic!("untried {language} block: {block}"),
        }
    }
    let of = |wanted: &str| -> Vec<&str> {
        let matching = all.iter().filter(|(language, _)| *language == wanted);
        matching.map(|(_, block)| *block).collect()
    };

    let examples = of("supercollider");
    assert_eq!(examples.len(), 1);
    fs::write(root.join("engines/tom.scd"), examples[0]).unwrap();
    let scripts = of("js");
    assert!(!scripts.is_empty());
    for (index, script) in scripts.iter().enumerate() {
        fs::write(root.join(format!("patterns/guide{index}.js")), script).unwrap();
    }
    assert_checks(&root, &["bass", "hat", "kick", "snare", "tom"]);

    let commands: Vec<_> = of("sh")
        .iter()
        .flat_map(|block| block.lines())
        .map(str::trim)
        .collect();
    for command in &commands {
        let args: Vec<_> = command.split_whitespace().collect();
        assert_eq!(args[0], "aion", "{command}");
        if args[1] == "play" {
            assert_plays(&root, &args[1..]);
            continue;
        }
        let output = aion(&root, &args[1..]);
        assert!(output.status.success(), "{command}: {output:?}");
    }
    // These set the variable themselves, and are said to end by themselves.
    for command in of("text").iter().flat_map(|block| block.lines()) {
        let args = command.strip_prefix("AION_SILENT=1 aion ").expect(command);
        let args: Vec<_> = args.split_whitespace().collect();
        // Without it the command would not end.
        assert!(args.contains(&"--once"), "{command}");
        let output = Command::new(env!("CARGO_BIN_EXE_aion"))
            .args(args)
            .env("AION_SILENT", "1")
            .current_dir(&root)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{command}: {output:?}");
    }
    // Commands named in the text are among those.
    for mention in guide.split('`').filter(|text| text.starts_with("aion ")) {
        assert!(commands.contains(&mention), "{mention}");
    }
}

const RATE: u32 = 48000;
/// When the gate goes to 0, while every engine is still sounding.
const RELEASE: f64 = 0.03;
/// 5 ms of fade, and one block of 64 samples on each side of it.
const SILENT_AFTER: f64 = RELEASE + 0.005 + 128.0 / RATE as f64;
/// When to ask whether the voice is still there: before the hat would end by
/// itself.
const LOOK: f64 = 0.045;
const END: f64 = 0.1;

fn padded(mut bytes: Vec<u8>) -> Vec<u8> {
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes
}

enum Arg<'a> {
    Int(i32),
    Float(f32),
    Text(&'a str),
    Blob(&'a [u8]),
}

fn message(address: &str, args: &[Arg]) -> Vec<u8> {
    let text = |text: &str| padded([text.as_bytes(), &[0]].concat());
    let mut tags = ",".to_owned();
    let mut data = Vec::new();
    for arg in args {
        match arg {
            Arg::Int(value) => {
                tags.push('i');
                data.extend(value.to_be_bytes());
            }
            Arg::Float(value) => {
                tags.push('f');
                data.extend(value.to_be_bytes());
            }
            Arg::Text(value) => {
                tags.push('s');
                data.extend(text(value));
            }
            Arg::Blob(value) => {
                tags.push('b');
                data.extend((value.len() as i32).to_be_bytes());
                data.extend(padded(value.to_vec()));
            }
        }
    }
    [text(address), text(&tags), data].concat()
}

/// One entry of a score for `scsynth -N`.
fn bundle(seconds: f64, message: Vec<u8>) -> Vec<u8> {
    let time = (seconds * (1u64 << 32) as f64) as u64;
    let mut body = b"#bundle\0".to_vec();
    body.extend(time.to_be_bytes());
    body.extend((message.len() as i32).to_be_bytes());
    body.extend(message);
    let mut entry = (body.len() as i32).to_be_bytes().to_vec();
    entry.extend(body);
    entry
}

/// The samples of a WAV file of 32-bit floats.
fn samples(wav: &[u8]) -> Vec<f32> {
    let mut chunk = 12;
    loop {
        let size = u32::from_le_bytes(wav[chunk + 4..chunk + 8].try_into().unwrap()) as usize;
        if &wav[chunk..chunk + 4] == b"data" {
            let data = &wav[chunk + 8..chunk + 8 + size];
            let (samples, _) = data.as_chunks();
            return samples.iter().copied().map(f32::from_le_bytes).collect();
        }
        chunk += 8 + size.next_multiple_of(2);
    }
}

struct Render {
    /// Interleaved stereo.
    samples: Vec<f32>,
    /// What `scsynth` printed, including the node tree.
    posted: String,
}

impl Render {
    fn peak(&self, from: f64, to: f64) -> f32 {
        let at = |seconds: f64| (seconds * f64::from(RATE)) as usize * 2;
        let part = &self.samples[at(from)..at(to)];
        part.iter().fold(0.0, |peak, x| peak.max(x.abs()))
    }

    /// Whether the synth was still there when the node tree was printed.
    fn has_voice(&self, engine: &str) -> bool {
        assert!(self.posted.contains("NODE TREE"), "{}", self.posted);
        self.posted.contains(&format!("1000 {engine}"))
    }
}

/// Plays one synth with the engine's defaults, offline.
fn render(root: &Path, engine: &str, release: Option<f64>, look: f64, end: f64) -> Render {
    let scsynth = resolve(None, &SearchEnv::from_process())
        .expect("SuperCollider is installed")
        .scsynth;
    let definition = fs::read(root.join(format!(".cache/{engine}.scsyndef"))).unwrap();
    let voice = [
        Arg::Text(engine),
        Arg::Int(1000),
        Arg::Int(0),
        Arg::Int(0),
        Arg::Text("seed"),
        Arg::Int(1),
    ];
    let mut score = [
        bundle(0.0, message("/d_recv", &[Arg::Blob(&definition)])),
        bundle(0.0, message("/s_new", &voice)),
    ]
    .concat();
    if let Some(time) = release {
        let args = [Arg::Int(1000), Arg::Text("gate"), Arg::Float(0.0)];
        score.extend(bundle(time, message("/n_set", &args)));
    }
    let tree = [Arg::Int(0), Arg::Int(0)];
    score.extend(bundle(look, message("/g_dumpTree", &tree)));
    score.extend(bundle(end, message("/c_set", &tree)));

    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("score.osc"), score).unwrap();
    let output = Command::new(scsynth)
        .args(["-N", "score.osc", "_", "out.wav", &RATE.to_string()])
        .args(["WAV", "float", "-o", "2", "-D", "0"])
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let posted = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{output:?}");
    assert!(!posted.contains("FAILURE"), "{posted}");
    let samples = samples(&fs::read(dir.path().join("out.wav")).unwrap());
    Render { samples, posted }
}

#[test]
fn releasing_the_gate_silences_each_engine_and_frees_it() {
    let (_dir, root) = library();
    assert_checks(&root, &ENGINES);
    for engine in ENGINES {
        let held = render(&root, engine, None, LOOK, END);
        assert!(held.has_voice(engine), "{engine}: {}", held.posted);
        // Otherwise silence after the release would prove nothing.
        let level = held.peak(SILENT_AFTER, SILENT_AFTER + 0.02);
        assert!(level > 0.01, "{engine}: {level}");

        let released = render(&root, engine, Some(RELEASE), LOOK, END);
        assert!(released.peak(0.0, RELEASE) > 0.05, "{engine}");
        let level = released.peak(SILENT_AFTER, END - 0.001);
        assert_eq!(level, 0.0, "{engine}");
        assert!(!released.has_voice(engine), "{engine}: {}", released.posted);
    }
}

#[test]
fn each_engine_ends_by_itself_without_clipping() {
    let (_dir, root) = library();
    assert_checks(&root, &ENGINES);
    for engine in ENGINES {
        let rendered = render(&root, engine, None, 0.995, 1.0);
        let peak = rendered.peak(0.0, 0.999);
        assert!((0.1..=1.0).contains(&peak), "{engine}: {peak}");
        println!("{engine}: peak {peak}");
        assert!(!rendered.has_voice(engine), "{engine}: {}", rendered.posted);
    }
}
