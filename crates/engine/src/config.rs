//! `aion.json`, the settings file at the root of a library.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::diagnostic::Diagnostic;
use crate::report::Error;

pub const FILE_NAME: &str = "aion.json";

pub const DEFAULT_HEADROOM_DBFS: f64 = -0.5;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The SuperCollider version the library is pinned to.
    pub sc_version: String,
    /// Peak level that exports are normalized to.
    #[serde(default = "default_headroom_dbfs")]
    pub headroom_dbfs: f64,
    #[serde(default)]
    pub audio_device: Option<String>,
    /// A `SuperCollider.app` bundle, or a directory holding `sclang` and
    /// `scsynth`. [`Config::load`] makes a relative path relative to the
    /// library root.
    #[serde(default)]
    pub sc_path: Option<PathBuf>,
}

fn default_headroom_dbfs() -> f64 {
    DEFAULT_HEADROOM_DBFS
}

impl Config {
    pub fn load(library_root: &Path) -> Result<Self, Error> {
        let file = library_root.join(FILE_NAME);
        let text = std::fs::read_to_string(&file).map_err(|e| {
            let message = if e.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "no {FILE_NAME} in {}; run this from the root of an Aion library",
                    library_root.display()
                )
            } else {
                format!("could not read {}: {e}", file.display())
            };
            Error::new("config_unreadable", message)
                .with_diagnostic(Diagnostic::error(e.to_string()).in_file(FILE_NAME))
        })?;

        let mut config: Config = serde_json::from_str(&text).map_err(|e| {
            let mut diagnostic = Diagnostic::error(e.to_string()).in_file(FILE_NAME);
            if let Ok(line @ 1..) = u32::try_from(e.line()) {
                diagnostic = diagnostic.at_line(line);
            }
            Error::new("config_invalid", format!("invalid {}: {e}", file.display()))
                .with_diagnostic(diagnostic)
        })?;

        config.sc_path = config.sc_path.map(|path| library_root.join(path));
        Ok(config)
    }
}
