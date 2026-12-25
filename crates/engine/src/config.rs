//! `aion.json`, the settings file at the root of a library.

use std::path::{Path, PathBuf};

use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

use crate::diagnostic::Diagnostic;
use crate::report::Error;

pub const FILE_NAME: &str = "aion.json";

pub const DEFAULT_HEADROOM_DBFS: f64 = -0.5;

/// How far `midi_offset_ms` can go in either direction.
pub const MAX_MIDI_OFFSET_MS: f64 = 200.0;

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
    /// The name of the MIDI port that MIDI tracks are sent to.
    #[serde(default)]
    pub midi_device: Option<String>,
    /// How much later than the audio everything is sent over MIDI. Earlier if
    /// it is negative.
    #[serde(default, deserialize_with = "midi_offset")]
    pub midi_offset_ms: f64,
    /// A `SuperCollider.app` bundle, or a directory holding `sclang` and
    /// `scsynth`. [`Config::load`] makes a relative path relative to the
    /// library root.
    #[serde(default)]
    pub sc_path: Option<PathBuf>,
}

fn default_headroom_dbfs() -> f64 {
    DEFAULT_HEADROOM_DBFS
}

fn midi_offset<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let offset = f64::deserialize(deserializer)?;
    if offset.abs() > MAX_MIDI_OFFSET_MS {
        return Err(D::Error::custom(format!(
            "midi_offset_ms must be a number from -{MAX_MIDI_OFFSET_MS} to {MAX_MIDI_OFFSET_MS}, \
             got {offset}"
        )));
    }
    Ok(offset)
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
