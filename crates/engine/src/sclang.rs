//! A long-running `sclang` that evaluates engine files one at a time.
//!
//! Starting `sclang` compiles its class library, so one process serves many
//! compiles. It reads code from its standard input and posts everything to its
//! standard output, where a marker sets a reply apart from other text.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::report::Error;

pub(crate) const COMPILE: &str = include_str!("sclang/compile.scd");

/// Tells `sclang` to run what it has read so far.
const RUN: char = '\u{1b}';

/// Kills the process given as `$0` when its input closes, which happens however
/// this process ends. A hung `sclang` would not notice by itself.
const WATCHDOG: &str = r#"trap "" HUP INT TERM; read -r _; kill -9 "$0""#;

/// How much posted text to keep from one request.
const MAX_POSTED: usize = 64 << 10;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Generous because macOS can delay the first launch of a newly installed
    /// program.
    pub startup: Duration,
    /// For each engine.
    pub compile: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            startup: Duration::from_secs(60),
            compile: Duration::from_secs(10),
        }
    }
}

/// What `sclang/compile.scd` says about an engine file.
#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum Reply {
    Ok(Description),
    /// The file does not parse. The reason is in the posted text.
    Syntax,
    /// Evaluating the file threw an error.
    Failed {
        message: String,
        /// The message that the engine's own code sent to something that does
        /// not understand it.
        selector: Option<String>,
    },
    /// The file evaluated to an instance of another class.
    NoSynthdef {
        found: String,
    },
}

/// A SynthDef.
#[derive(Debug, Deserialize)]
pub(crate) struct Description {
    pub name: String,
    pub controls: Vec<Control>,
    /// The names that `metadata` has specs for.
    pub specs: Vec<String>,
    pub outputs: Vec<Output>,
    /// Whether the `seed` control feeds `RandSeed.ir`.
    pub seeded: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Control {
    pub name: String,
    pub channels: u32,
    pub default: Number,
    pub spec: Option<GivenSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum GivenSpec {
    Valid(SpecFields),
    /// Something that `sclang` cannot turn into a `ControlSpec`.
    Invalid(#[allow(dead_code)] String),
}

#[derive(Debug, Deserialize)]
pub(crate) struct SpecFields {
    pub min: Number,
    pub max: Number,
    /// The name of the warp, or its curve.
    pub warp: Number,
    pub units: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub(crate) enum Number {
    Finite(f64),
    /// How SuperCollider shows an infinite number, or something that is not a
    /// number.
    Other(String),
}

impl std::fmt::Display for Number {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Number::Finite(number) => number.fmt(f),
            Number::Other(text) => text.fmt(f),
        }
    }
}

/// A UGen that writes to a bus.
#[derive(Debug, Deserialize)]
pub(crate) struct Output {
    pub ugen: String,
    pub audio: bool,
    pub channels: u32,
    pub to_out: bool,
}

/// Why a compile gave no reply. The process is gone in each case.
#[derive(Debug)]
pub(crate) enum Lost {
    TimedOut,
    Quit,
}

pub(crate) struct Worker {
    sclang: PathBuf,
    limits: Limits,
    process: Option<Process>,
}

impl Worker {
    /// Does not start `sclang` yet.
    pub fn new(sclang: &Path, limits: Limits) -> Self {
        Self {
            sclang: sclang.to_owned(),
            limits,
            process: None,
        }
    }

    /// The process ID of `sclang` while it runs.
    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(|process| process.child.id())
    }

    /// Evaluates the engine file at `path` and writes its SynthDef to
    /// `def_path`. Also returns the text posted meanwhile. Starts `sclang` if
    /// it is not running. The outer error means that `sclang` does not work.
    pub fn compile(
        &mut self,
        path: &Path,
        def_path: &Path,
    ) -> Result<Result<(Reply, String), Lost>, Error> {
        let arguments = [literal(path)?, literal(def_path)?];
        let mut process = match self.process.take() {
            Some(process) => process,
            None => Process::start(&self.sclang, self.limits.startup)?,
        };

        let marker = process.next_marker();
        let [path, def_path] = arguments;
        let code = format!("{COMPILE}.value({path}, {def_path}, \"{marker}\");");
        // A process that is not put back is killed.
        let (reply, posted) = match process.request(&code, &marker, self.limits.compile) {
            Ok(answer) => answer,
            Err((lost, _)) => return Ok(Err(lost)),
        };
        let reply = serde_json::from_str(&reply).map_err(|e| {
            Error::new(
                "internal",
                format!("could not read the reply of sclang: {e}: {reply}"),
            )
        })?;
        self.process = Some(process);
        Ok(Ok((reply, posted)))
    }
}

/// A path as a SuperCollider string.
fn literal(path: &Path) -> Result<String, Error> {
    let usable = path.to_str().filter(|p| !p.contains(char::is_control));
    let Some(text) = usable else {
        return Err(Error::new(
            "path_unsupported",
            format!(
                "sclang cannot open {}: rename it to use valid UTF-8 without control characters",
                path.display()
            ),
        ));
    };
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

/// A running `sclang`, killed when dropped.
struct Process {
    child: Child,
    watchdog: Option<Child>,
    stdin: ChildStdin,
    /// What `sclang` posts, in the pieces it arrives in.
    posted: Receiver<Vec<u8>>,
    requests: u64,
}

impl Process {
    fn start(sclang: &Path, limit: Duration) -> Result<Self, Error> {
        let fail = |reason: String| {
            Error::new(
                "sclang_failed",
                format!("could not start {}: {reason}", sclang.display()),
            )
        };
        let mut child = Command::new(sclang)
            // Without an IDE name, sclang expects a terminal.
            .args(["-i", "aion"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| fail(e.to_string()))?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
            unreachable!("both are piped");
        };
        let (sender, posted) = sync_channel(64);
        let mut process = Self {
            child,
            watchdog: None,
            stdin,
            posted,
            requests: 0,
        };
        // From here on, returning early kills the child.
        let watchdog = Command::new("/bin/sh")
            .args(["-c", WATCHDOG, &process.child.id().to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| fail(format!("could not start /bin/sh: {e}")))?;
        process.watchdog = Some(watchdog);
        std::thread::Builder::new()
            .name("aion-sclang".to_owned())
            .spawn(move || forward(stdout, sender))
            .map_err(|e| fail(e.to_string()))?;

        let marker = process.next_marker();
        let ready = format!("Post << \"\\n\" << \"{marker}\" << \"\\n\";");
        process
            .request(&ready, &marker, limit)
            .map_err(|(lost, posted)| {
                let reason = match lost {
                    Lost::TimedOut => {
                        format!("it was not ready within {} seconds", limit.as_secs())
                    }
                    Lost::Quit => "it quit".to_owned(),
                };
                let errors: Vec<_> = posted.lines().filter(|l| l.contains("ERROR")).collect();
                let detail = match errors.first() {
                    Some(first) => format!("; it posted {first:?}"),
                    None => String::new(),
                };
                fail(format!(
                    "{reason}{detail}. Check that SuperCollider starts and that its extensions \
                     compile"
                ))
            })?;
        Ok(process)
    }

    /// Text that nothing else posts.
    fn next_marker(&mut self) -> String {
        self.requests += 1;
        format!("@aion-{}-{}@", std::process::id(), self.requests)
    }

    /// Runs `code` and waits for a line that starts with `marker`. Returns the
    /// rest of that line and the text posted before it. On failure, returns the
    /// text posted so far.
    fn request(
        &mut self,
        code: &str,
        marker: &str,
        limit: Duration,
    ) -> Result<(String, String), (Lost, String)> {
        let deadline = Instant::now() + limit;
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let sent = write!(self.stdin, "{code}{RUN}").and_then(|()| self.stdin.flush());
        if sent.is_err() {
            return Err((Lost::Quit, String::new()));
        }

        let mut posted = Vec::new();
        let mut line = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err((Lost::TimedOut, text(&posted)));
            }
            let bytes = match self.posted.recv_timeout(left) {
                Ok(bytes) => bytes,
                Err(RecvTimeoutError::Timeout) => return Err((Lost::TimedOut, text(&posted))),
                Err(RecvTimeoutError::Disconnected) => return Err((Lost::Quit, text(&posted))),
            };
            for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
                line.extend_from_slice(piece);
                if !line.ends_with(b"\n") {
                    let is_reply = line.starts_with(marker.as_bytes());
                    if line.len() > MAX_POSTED && !is_reply {
                        line.clear();
                    }
                    continue;
                }
                if let Some(reply) = line.strip_prefix(marker.as_bytes()) {
                    return Ok((text(reply.trim_ascii_end()), text(&posted)));
                }
                if posted.len() + line.len() <= MAX_POSTED {
                    posted.append(&mut line);
                }
                line.clear();
            }
        }
    }
}

/// Passes on what `sclang` posts until it or the receiver is gone.
fn forward(mut stdout: impl Read, sender: SyncSender<Vec<u8>>) {
    let mut buffer = [0; 8192];
    while let Ok(count @ 1..) = stdout.read(&mut buffer) {
        if sender.send(buffer[..count].to_vec()).is_err() {
            return;
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // The process ID stays taken until `wait`, so the watchdog has to go
        // first: it must not kill a later process with the same ID.
        let _ = self.child.kill();
        if let Some(watchdog) = &mut self.watchdog {
            let _ = watchdog.kill();
            let _ = watchdog.wait();
        }
        let _ = self.child.wait();
    }
}
