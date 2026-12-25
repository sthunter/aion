//! What `aion init` does: write a new library with starter engines.

use std::fs;
use std::io::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::config;
use crate::diagnostic::Diagnostic;
use crate::report::Error;
use crate::supercollider::{self, SearchEnv};

/// The files of a new library besides `aion.json`, from its root.
const FILES: [(&str, &str); 7] = [
    (".gitignore", include_str!("init/gitignore")),
    ("AGENTS.md", include_str!("init/library-guide.md")),
    ("engines/bass.scd", include_str!("init/bass.scd")),
    ("engines/hat.scd", include_str!("init/hat.scd")),
    ("engines/kick.scd", include_str!("init/kick.scd")),
    ("engines/snare.scd", include_str!("init/snare.scd")),
    ("patterns/first.js", include_str!("init/first.js")),
];

/// The result of `aion init`.
#[derive(Debug, Serialize)]
pub struct Initialized {
    /// The new library, as it was given.
    pub library: String,
    pub sc_version: String,
    /// What was written, from the library root.
    pub files: Vec<String>,
}

/// Writes a new library into `dir`, which must be empty or not exist yet. The
/// library pins the version of the SuperCollider that is installed.
pub fn init(dir: &Path, env: &SearchEnv) -> Result<(Initialized, Vec<Diagnostic>), Error> {
    if dir.as_os_str().is_empty() {
        return Err(Error::new("target_invalid", "the directory name is empty"));
    }
    // Refused before anything else, so that nothing else can hide the reason.
    if dir.exists() {
        require_empty(dir)?;
    }
    // Before writing, so that a missing SuperCollider leaves nothing behind.
    let (installation, warnings) = supercollider::detect(env)?;
    let sc_version = installation.sclang_version;

    fs::create_dir_all(dir).map_err(|e| unwritable(dir, &e))?;
    // Again, as a path such as `new/..` only leads somewhere once `new` exists.
    require_empty(dir)?;

    let settings = serde_json::json!({ "sc_version": sc_version });
    let settings = format!("{settings:#}\n");
    let mut files = Vec::new();
    for (name, text) in [(config::FILE_NAME, settings.as_str())]
        .into_iter()
        .chain(FILES)
    {
        let path = dir.join(name);
        write_new(&path, text).map_err(|e| unwritable(&path, &e))?;
        files.push(name.to_owned());
    }
    let initialized = Initialized {
        library: dir.display().to_string(),
        sc_version,
        files,
    };
    Ok((initialized, warnings))
}

fn require_empty(dir: &Path) -> Result<(), Error> {
    let unreadable = |e: std::io::Error| {
        Error::new(
            "target_unreadable",
            format!("could not list {}: {e}", dir.display()),
        )
    };
    if !dir.is_dir() {
        return Err(Error::new(
            "target_not_directory",
            format!(
                "{} is not a directory; give a new or empty one",
                dir.display()
            ),
        ));
    }
    match fs::read_dir(dir).map_err(unreadable)?.next() {
        None => Ok(()),
        Some(Ok(_)) => Err(Error::new(
            "target_not_empty",
            format!(
                "{} is not empty (hidden files count); give a new or empty directory",
                dir.display()
            ),
        )),
        Some(Err(e)) => Err(unreadable(e)),
    }
}

/// Never replaces a file.
fn write_new(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::File::create_new(path)?.write_all(text.as_bytes())
}

fn unwritable(path: &Path, e: &std::io::Error) -> Error {
    Error::new(
        "target_unwritable",
        format!("could not write {}: {e}", path.display()),
    )
}
