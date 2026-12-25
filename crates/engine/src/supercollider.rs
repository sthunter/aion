//! Finding the local `sclang` and `scsynth`, and checking their version.

use std::ffi::OsString;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::{self, Config};
use crate::diagnostic::Diagnostic;
use crate::report::Error;

/// Environment variable naming a SuperCollider directory.
pub const SC_DIR_VAR: &str = "AION_SC_DIR";

pub const DEFAULT_APP: &str = "/Applications/SuperCollider.app";

/// How long a binary may take to print its version. Generous because macOS can
/// delay the first launch of a newly installed program.
const VERSION_TIMEOUT: Duration = Duration::from_secs(30);

/// The places searched outside `aion.json`.
#[derive(Debug, Clone)]
pub struct SearchEnv {
    /// Value of `AION_SC_DIR`.
    pub sc_dir: Option<PathBuf>,
    /// Value of `PATH`.
    pub path: Option<OsString>,
    /// The installed application bundle.
    pub app: PathBuf,
}

impl SearchEnv {
    pub fn from_process() -> Self {
        Self {
            sc_dir: std::env::var_os(SC_DIR_VAR)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            path: std::env::var_os("PATH"),
            app: PathBuf::from(DEFAULT_APP),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Binary {
    Sclang,
    Scsynth,
}

impl Binary {
    fn name(self) -> &'static str {
        match self {
            Binary::Sclang => "sclang",
            Binary::Scsynth => "scsynth",
        }
    }

    /// Where the binary may sit under a SuperCollider directory: directly in
    /// it, or at its place inside a macOS application bundle.
    fn candidates(self, dir: &Path) -> [PathBuf; 2] {
        let bundled = match self {
            Binary::Sclang => "Contents/MacOS",
            Binary::Scsynth => "Contents/Resources",
        };
        [dir.join(self.name()), dir.join(bundled).join(self.name())]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Binaries {
    pub sclang: PathBuf,
    pub scsynth: PathBuf,
}

/// A located installation. The versions are what each binary reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Installation {
    pub binaries: Binaries,
    pub sclang_version: String,
    pub scsynth_version: String,
}

/// Finds both binaries. Each is looked up on its own in `sc_path`,
/// `AION_SC_DIR`, `PATH` and the application bundle, in that order.
pub fn resolve(sc_path: Option<&Path>, env: &SearchEnv) -> Result<Binaries, Error> {
    let sclang = find(Binary::Sclang, sc_path, env);
    let scsynth = find(Binary::Scsynth, sc_path, env);
    match (sclang, scsynth) {
        (Some(sclang), Some(scsynth)) => Ok(Binaries { sclang, scsynth }),
        (sclang, scsynth) => {
            let missing = [(Binary::Sclang, sclang), (Binary::Scsynth, scsynth)]
                .into_iter()
                .filter(|(_, found)| found.is_none())
                .map(|(binary, _)| binary.name())
                .collect::<Vec<_>>()
                .join(" and ");
            Err(not_found(&missing, sc_path, env))
        }
    }
}

fn find(binary: Binary, sc_path: Option<&Path>, env: &SearchEnv) -> Option<PathBuf> {
    let in_dir = |dir: &Path| {
        binary
            .candidates(dir)
            .into_iter()
            .find(|p| is_executable(p))
    };
    sc_path
        .and_then(in_dir)
        .or_else(|| env.sc_dir.as_deref().and_then(in_dir))
        .or_else(|| {
            std::env::split_paths(env.path.as_ref()?)
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(|dir| dir.join(binary.name()))
                .find(|p| is_executable(p))
        })
        .or_else(|| in_dir(&env.app))
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn not_found(missing: &str, sc_path: Option<&Path>, env: &SearchEnv) -> Error {
    let show = |dir: Option<&Path>| match dir {
        Some(dir) => dir.display().to_string(),
        None => "not set".to_owned(),
    };
    Error::new(
        "sc_not_found",
        format!(
            "could not find an executable {missing}. Searched sc_path in {file} ({sc_path}), \
             {SC_DIR_VAR} ({sc_dir}), PATH, and {app}. Install SuperCollider with \
             `brew install --cask supercollider`, or set sc_path or {SC_DIR_VAR} to the \
             directory that holds it.",
            file = config::FILE_NAME,
            sc_path = show(sc_path),
            sc_dir = show(env.sc_dir.as_deref()),
            app = env.app.display(),
        ),
    )
}

/// Resolves the binaries for `config` and reads their versions. A version other
/// than the pinned one is a warning, not an error.
pub fn locate(config: &Config, env: &SearchEnv) -> Result<(Installation, Vec<Diagnostic>), Error> {
    let installation = installed(config.sc_path.as_deref(), env)?;
    let warnings = version_warnings(&config.sc_version, &installation);
    Ok((installation, warnings))
}

/// Like [`locate`] for a new library, which pins the version of `sclang`. A
/// different `scsynth` version is a warning.
pub fn detect(env: &SearchEnv) -> Result<(Installation, Vec<Diagnostic>), Error> {
    let installation = installed(None, env)?;
    let warnings = version_warnings(&installation.sclang_version, &installation);
    Ok((installation, warnings))
}

fn installed(sc_path: Option<&Path>, env: &SearchEnv) -> Result<Installation, Error> {
    let binaries = resolve(sc_path, env)?;
    Ok(Installation {
        sclang_version: read_version(Binary::Sclang, &binaries.sclang)?,
        scsynth_version: read_version(Binary::Scsynth, &binaries.scsynth)?,
        binaries,
    })
}

fn version_warnings(pinned: &str, installation: &Installation) -> Vec<Diagnostic> {
    [
        (
            Binary::Sclang,
            &installation.binaries.sclang,
            &installation.sclang_version,
        ),
        (
            Binary::Scsynth,
            &installation.binaries.scsynth,
            &installation.scsynth_version,
        ),
    ]
    .into_iter()
    .filter(|(_, _, found)| *found != pinned)
    .map(|(binary, path, found)| {
        Diagnostic::warning(format!(
            "{} at {} is version {found}, but this library pins sc_version {pinned}; \
             exports may not be byte-identical",
            binary.name(),
            path.display(),
        ))
        .in_file(config::FILE_NAME)
    })
    .collect()
}

/// Runs `<binary> -v`, which prints e.g. `scsynth 3.14.1 (Built from ...)`.
fn read_version(binary: Binary, path: &Path) -> Result<String, Error> {
    let fail = |reason: String| {
        Error::new(
            "sc_version_unreadable",
            format!(
                "could not read the version of {}: {reason}. Check that `{} -v` works, or \
                 reinstall SuperCollider.",
                path.display(),
                path.display(),
            ),
        )
    };

    let child = Command::new(path)
        .arg("-v")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| fail(e.to_string()))?;
    let output = output_within(child, VERSION_TIMEOUT).map_err(&fail)?;

    parse_version(binary.name(), &output)
        .ok_or_else(|| fail(format!("unexpected output {:?}", output.trim())))
}

/// The child's stdout, if it exits successfully in time. Otherwise the child is
/// killed.
fn output_within(mut child: Child, timeout: Duration) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    // Read on another thread: a process started by the child can hold the pipe
    // open after the child is killed.
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = stdout.read_to_end(&mut bytes).map(|_| bytes);
        let _ = sender.send(read);
    });

    let timed_out = || format!("no answer within {} seconds", timeout.as_secs());
    let result = (|| {
        let bytes = receiver
            .recv_timeout(timeout)
            .map_err(|_| timed_out())?
            .map_err(|e| e.to_string())?;
        loop {
            match child.try_wait().map_err(|e| e.to_string())? {
                Some(status) if status.success() => {
                    return Ok(String::from_utf8_lossy(&bytes).into_owned());
                }
                Some(status) => return Err(format!("it failed with {status}")),
                None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                None => return Err(timed_out()),
            }
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn parse_version(name: &str, output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next() == Some(name))
            .then(|| words.next())
            .flatten()
            .filter(|version| version.starts_with(|c: char| c.is_ascii_digit()))
            .map(str::to_owned)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Child {
        Command::new("/bin/sh")
            .args(["-c", script])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }

    #[test]
    fn a_hung_binary_times_out() {
        let started = Instant::now();
        let error = output_within(shell("sleep 5"), Duration::from_millis(100)).unwrap_err();
        assert!(error.contains("no answer"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}
