//! The colors of the interactive player: one personal palette for every library,
//! read once when `aion play` starts.
//!
//! This is the only place with color values and color codes. A renderer asks
//! [`Palette::paint`] for a [`Role`].

use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::presentation::Presentation;

/// Far more than a palette needs.
const MAX_BYTES: u64 = 64 * 1024;

/// What a color is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Where the pattern is.
    Playhead,
    /// The history of the levels.
    Visualizer,
    /// Failures and clipping.
    Error,
    /// A save that was loaded.
    Success,
}

/// Every role with its name in the file, in the order of [`Theme`].
const ROLES: [(Role, &str); 4] = [
    (Role::Playhead, "playhead"),
    (Role::Visualizer, "visualizer"),
    (Role::Error, "error"),
    (Role::Success, "success"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rgb(u8, u8, u8);

/// A color for each role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme([Rgb; 4]);

impl Default for Theme {
    fn default() -> Self {
        Self([
            Rgb(0x76, 0xb8, 0xff),
            Rgb(0xc0, 0xb5, 0xff),
            Rgb(0xff, 0x91, 0xc9),
            Rgb(0x60, 0xe5, 0xb9),
        ])
    }
}

impl Theme {
    /// Reads the personal theme if `presentation` is interactive. Otherwise
    /// nothing is looked at. Also returns what to warn about.
    pub fn at_startup(
        presentation: Presentation,
        var: impl Fn(&str) -> Option<OsString>,
    ) -> (Self, Option<String>) {
        match presentation {
            Presentation::Json | Presentation::Plain => (Self::default(), None),
            Presentation::Monitor { .. } => match path(var) {
                Some(path) => Self::load(&path),
                None => (Self::default(), None),
            },
        }
    }

    /// The built-in colors with those of the file at `path` in their place. A
    /// file with anything wrong in it changes nothing and gives a warning, and
    /// a missing file is normal.
    fn load(path: &Path) -> (Self, Option<String>) {
        match read(path).and_then(|text| parse(text.as_deref())) {
            Ok(theme) => (theme, None),
            // Debug formatting escapes whatever could control the terminal.
            Err(issue) => {
                let warning = format!("theme {path:?}: {issue}; using the built-in colors");
                (Self::default(), Some(warning))
            }
        }
    }
}

/// `aion/theme.json` in `$XDG_CONFIG_HOME` if that is an absolute path,
/// otherwise in `~/.config`. `None` without an absolute home either.
fn path(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name| var(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let config = absolute("XDG_CONFIG_HOME").or_else(|| Some(absolute("HOME")?.join(".config")))?;
    Some(config.join("aion").join("theme.json"))
}

/// The text of the file, or `None` if there is none.
fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let unreadable = |e: std::io::Error| format!("cannot be read: {e}");
    match fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unreadable(e)),
        // Reading a pipe or a device could wait forever.
        Ok(metadata) if !metadata.is_file() => return Err("is not a file".to_owned()),
        Ok(_) => {}
    }
    let mut text = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut text))
        .map_err(unreadable)?;
    if text.len() as u64 > MAX_BYTES {
        return Err("is too large".to_owned());
    }
    Ok(Some(text))
}

fn parse(text: Option<&[u8]>) -> Result<Theme, String> {
    let mut theme = Theme::default();
    let Some(text) = text else {
        return Ok(theme);
    };
    let value = serde_json::from_slice(text).map_err(|e| format!("is not valid JSON: {e}"))?;
    let Value::Object(entries) = value else {
        return Err("is not a JSON object".to_owned());
    };
    for (key, value) in entries {
        let Some(index) = ROLES.iter().position(|(_, name)| *name == key) else {
            let start: String = key.chars().take(20).collect();
            return Err(format!("unknown role {start:?}"));
        };
        let color = value.as_str().and_then(hex);
        // The name is one of ours, and the value is not repeated.
        theme.0[index] = color.ok_or_else(|| format!("{key} is not a \"#RRGGBB\" color"))?;
    }
    Ok(theme)
}

fn hex(text: &str) -> Option<Rgb> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, red, green, blue] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
    Some(Rgb(red, green, blue))
}

/// How many colors the terminal has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Depth {
    None,
    Ansi16,
    Ansi256,
    TrueColor,
}

impl Depth {
    fn from_env(var: impl Fn(&str) -> Option<OsString>) -> Self {
        let get = |name| {
            var(name)
                .map(|value| value.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default()
        };
        let (colorterm, term) = (get("COLORTERM"), get("TERM"));
        if !get("NO_COLOR").is_empty() {
            Self::None
        } else if colorterm == "truecolor" || colorterm == "24bit" || term.ends_with("-direct") {
            Self::TrueColor
        } else if term.contains("256color") {
            Self::Ansi256
        } else {
            Self::Ansi16
        }
    }
}

/// A [`Theme`] as one terminal can show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    theme: Theme,
    depth: Depth,
}

impl Palette {
    /// Reads `NO_COLOR`, `COLORTERM` and `TERM` through `var`.
    pub fn new(theme: Theme, var: impl Fn(&str) -> Option<OsString>) -> Self {
        Self {
            theme,
            depth: Depth::from_env(var),
        }
    }

    /// Hit, rest and tie. Reset only intensity so the playhead keeps its color.
    pub fn steps(&self) -> [&'static str; 3] {
        match self.depth {
            Depth::None => ["•", "·", "─"],
            _ => ["\x1b[1m•\x1b[22m", "\x1b[2m·\x1b[22m", "─"],
        }
    }

    /// `text` in the color of `role`, then in the terminal's own color again.
    /// Without colors it is `text` as it is.
    pub fn paint(&self, role: Role, text: &str) -> String {
        let Rgb(r, g, b) = self.theme.0[role as usize];
        let code = match self.depth {
            Depth::None => return text.to_owned(),
            Depth::TrueColor => format!("38;2;{r};{g};{b}"),
            Depth::Ansi256 => format!("38;5;{}", nearest_256(Rgb(r, g, b))),
            Depth::Ansi16 => nearest_16(Rgb(r, g, b)).to_string(),
        };
        format!("\x1b[{code}m{text}\x1b[39m")
    }
}

/// The closest of the color cube and the grays. The first 16 colors are left
/// out, as each terminal has its own.
fn nearest_256(Rgb(r, g, b): Rgb) -> u8 {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let distance = |other: [u8; 3]| -> u32 {
        [r, g, b]
            .iter()
            .zip(other)
            .map(|(a, b)| u32::from(a.abs_diff(b)).pow(2))
            .sum()
    };
    let cube = (0..216u8).map(|i| {
        let [r, g, b] = [i / 36, i / 6 % 6, i % 6].map(|c| LEVELS[usize::from(c)]);
        (16 + i, [r, g, b])
    });
    let grays = (0..24u8).map(|i| (232 + i, [8 + 10 * i; 3]));
    cube.chain(grays)
        .min_by_key(|(_, color)| distance(*color))
        .map_or(0, |(index, _)| index)
}

/// The foreground code of the basic color with the closest hue. Distance in RGB
/// would turn every pale color into white.
fn nearest_16(Rgb(r, g, b): Rgb) -> u8 {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let chroma = f32::from(max - min);
    if chroma < 32.0 {
        // Black, bright black, white and bright white.
        return match max {
            0..64 => 30,
            64..160 => 90,
            160..224 => 37,
            _ => 97,
        };
    }
    let [r, g, b] = [r, g, b].map(f32::from);
    // In sixths of the color circle, from red.
    let hue = if max as f32 == r {
        ((g - b) / chroma).rem_euclid(6.0)
    } else if max as f32 == g {
        (b - r) / chroma + 2.0
    } else {
        (r - g) / chroma + 4.0
    };
    // Red, yellow, green, cyan, blue, magenta.
    [31, 33, 32, 36, 34, 35][hue.round() as usize % 6]
}

#[cfg(test)]
mod tests;
