//! The compiled engines in `.cache/`.
//!
//! Each engine has two files that belong together. Both are written under
//! temporary names and renamed while holding a lock, and the specs name the
//! SynthDef they were made with, so a pair that does not match is never used.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::{CACHE_DIRECTORY, Specs};
use crate::report::Error;

const LOCK_FILE: &str = "lock";

pub(super) struct Cache {
    directory: PathBuf,
}

/// The contents of `<engine>.specs.json`.
#[derive(Serialize, Deserialize)]
struct Stored<S> {
    /// See [`key`].
    key: String,
    /// Hash of `<engine>.scsyndef`.
    synthdef: String,
    specs: S,
}

/// Identifies everything that a compiled engine depends on.
pub(super) fn key(parts: &[&[u8]]) -> String {
    // 64-bit FNV-1a, with the length of each part mixed in.
    let hash = parts.iter().fold(0xcbf2_9ce4_8422_2325, |hash, part| {
        let length = (part.len() as u64).to_le_bytes();
        length.iter().chain(*part).fold(hash, |hash: u64, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        })
    });
    format!("{hash:016x}")
}

impl Cache {
    pub fn open(root: &Path) -> Result<Self, Error> {
        let directory = root.join(CACHE_DIRECTORY);
        std::fs::create_dir_all(&directory).map_err(|e| failed(&directory, &e))?;
        Ok(Self { directory })
    }

    fn file(&self, name: &str, extension: &str) -> PathBuf {
        self.directory.join(format!("{name}.{extension}"))
    }

    /// Held until dropped. The system releases it if this process dies.
    fn lock(&self) -> Result<File, Error> {
        let path = self.directory.join(LOCK_FILE);
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .and_then(|file| file.lock().map(|()| file))
            .map_err(|e| failed(&path, &e))
    }

    /// The specs and the SynthDef of the compiled engine, if it was made from
    /// `key`.
    pub fn load(&self, name: &str, key: &str) -> Result<Option<(Specs, Vec<u8>)>, Error> {
        let _lock = self.lock()?;
        let Ok(text) = std::fs::read(self.file(name, "specs.json")) else {
            return Ok(None);
        };
        let Ok(synthdef) = std::fs::read(self.file(name, "scsyndef")) else {
            return Ok(None);
        };
        Ok(serde_json::from_slice::<Stored<Specs>>(&text)
            .ok()
            .filter(|stored| stored.key == key && stored.synthdef == self::key(&[&synthdef]))
            .map(|stored| (stored.specs, synthdef)))
    }

    /// Replaces the compiled engine. Returns its SynthDef.
    pub fn store(
        &self,
        name: &str,
        key: &str,
        synthdef: Temporary,
        specs: &Specs,
    ) -> Result<Vec<u8>, Error> {
        let bytes = std::fs::read(&synthdef.0).map_err(|e| failed(&synthdef.0, &e))?;
        let stored = Stored {
            key: key.to_owned(),
            synthdef: self::key(&[&bytes]),
            specs,
        };
        let mut text = serde_json::to_string_pretty(&stored)
            .map_err(|e| Error::new("internal", format!("could not encode the specs: {e}")))?;
        text.push('\n');
        let written = self.temporary(name, "specs.json")?;
        std::fs::write(&written.0, text).map_err(|e| failed(&written.0, &e))?;

        let _lock = self.lock()?;
        for (temporary, extension) in [(&synthdef, "scsyndef"), (&written, "specs.json")] {
            let path = self.file(name, extension);
            std::fs::rename(&temporary.0, &path).map_err(|e| failed(&path, &e))?;
        }
        Ok(bytes)
    }

    /// A path in the cache that no other compile uses, not even in another
    /// process.
    pub fn temporary(&self, name: &str, extension: &str) -> Result<Temporary, Error> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        loop {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let process = std::process::id();
            let path = self.file(name, &format!("{process}-{count}.{extension}.tmp"));
            // Creating it fails if a process that had this ID left one behind.
            match File::create_new(&path) {
                Ok(_) => return Ok(Temporary(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(failed(&path, &e)),
            }
        }
    }
}

/// A file that is deleted when dropped, unless it was renamed.
pub(super) struct Temporary(PathBuf);

impl Temporary {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn failed(path: &Path, error: &std::io::Error) -> Error {
    Error::new(
        "cache_failed",
        format!("could not use {}: {error}", path.display()),
    )
}
