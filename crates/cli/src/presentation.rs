//! How `aion play` shows what happens. It is chosen once, before anything
//! touches the terminal, and it depends on where the output goes, never on
//! whether the audio is muted.

use std::ffi::OsString;
use std::io::IsTerminal;

use aion_engine::play::Material;

use crate::monitor::Size;

/// How `aion play` shows what happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presentation {
    /// One JSON object per line.
    Json,
    /// An ordinary line log, which reads no input and has no control codes.
    Plain,
    /// An interactive terminal, where a pattern gets a grid that follows it. A
    /// sound still gets the same lines as with [`Presentation::Plain`].
    Monitor {
        /// Whether the monitor may read keys. It may for a pattern only.
        keys: bool,
    },
}

/// What is known about the terminal.
#[derive(Debug, Clone)]
pub struct Terminal {
    /// Whether stdin is a terminal.
    pub stdin: bool,
    /// Whether stdout is a terminal.
    pub stdout: bool,
    /// Whether this process is in the foreground of the terminal on stdin.
    pub foreground: bool,
    /// The `TERM` variable.
    pub term: Option<OsString>,
}

// From the C library, which the standard library already links.
unsafe extern "C" {
    fn tcgetpgrp(fd: i32) -> i32;
    fn getpgrp() -> i32;
    fn ioctl(fd: i32, request: u64, ...) -> i32;
}

/// The request for the size of a terminal on macOS.
const TIOCGWINSZ: u64 = 0x4008_7468;

/// What it fills in, in cells and in pixels.
#[repr(C)]
#[derive(Default)]
struct Winsize {
    rows: u16,
    columns: u16,
    width: u16,
    height: u16,
}

/// The size of the terminal on stdout now, or a common one if it does not say.
pub fn size() -> Size {
    let mut size = Winsize::default();
    // SAFETY: the request writes one `Winsize`, and nothing if it fails.
    unsafe { ioctl(1, TIOCGWINSZ, &raw mut size) };
    match (size.columns, size.rows) {
        (0, _) | (_, 0) => Size {
            width: 80,
            height: 24,
        },
        (width, height) => Size {
            width: width.into(),
            height: height.into(),
        },
    }
}

/// Whether this process is in the foreground of the terminal on stdin, which
/// then is the one that controls it. A signal handler may call it.
pub fn is_foreground() -> bool {
    // SAFETY: both only return a number. `tcgetpgrp` returns -1 if 0 is not the
    // terminal that controls this process.
    unsafe { tcgetpgrp(0) == getpgrp() }
}

/// The same for the terminal on stdout.
pub fn is_shown_in_foreground() -> bool {
    // SAFETY: as above.
    unsafe { tcgetpgrp(1) == getpgrp() }
}

impl Terminal {
    /// Looks at the terminal without reading from it or changing it.
    pub fn detect() -> Self {
        let stdin = std::io::stdin().is_terminal();
        Self {
            stdin,
            stdout: std::io::stdout().is_terminal(),
            foreground: stdin && is_foreground(),
            term: std::env::var_os("TERM"),
        }
    }

    /// Whether a monitor could draw in it and read from it.
    fn is_usable(&self) -> bool {
        let is_known = self
            .term
            .as_ref()
            .is_some_and(|term| !term.is_empty() && term != "dumb" && term != "unknown");
        self.stdin && self.stdout && self.foreground && is_known
    }
}

/// What the user asked for.
#[derive(Debug, Clone, Copy)]
pub struct Wanted {
    /// `--json`, which comes before all else.
    pub json: bool,
    /// `--plain`.
    pub plain: bool,
    /// `--once`.
    pub once: bool,
}

pub fn choose(wanted: Wanted, material: Material, terminal: &Terminal) -> Presentation {
    if wanted.json {
        return Presentation::Json;
    }
    if wanted.plain || wanted.once || !terminal.is_usable() {
        return Presentation::Plain;
    }
    match material {
        Material::Loop => Presentation::Monitor { keys: true },
        Material::Sound => Presentation::Monitor { keys: false },
        Material::Batch => Presentation::Plain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MATERIALS: [Material; 3] = [Material::Loop, Material::Sound, Material::Batch];

    fn interactive() -> Terminal {
        Terminal {
            stdin: true,
            stdout: true,
            foreground: true,
            term: Some("xterm-256color".into()),
        }
    }

    fn wanted() -> Wanted {
        Wanted {
            json: false,
            plain: false,
            once: false,
        }
    }

    #[test]
    fn a_usable_terminal_gets_a_monitor_and_only_a_loop_gets_keys() {
        let chosen = MATERIALS.map(|material| choose(wanted(), material, &interactive()));
        assert_eq!(
            chosen,
            [
                Presentation::Monitor { keys: true },
                Presentation::Monitor { keys: false },
                Presentation::Plain,
            ]
        );
    }

    #[test]
    fn json_comes_first_and_plain_and_once_are_plain() {
        for material in MATERIALS {
            for (plain, once) in [(false, false), (true, false), (false, true), (true, true)] {
                let json = Wanted {
                    json: true,
                    plain,
                    once,
                };
                for terminal in [interactive(), piped()] {
                    assert_eq!(choose(json, material, &terminal), Presentation::Json);
                }
            }
            for (plain, once) in [(true, false), (false, true)] {
                let wanted = Wanted {
                    plain,
                    once,
                    ..wanted()
                };
                let chosen = choose(wanted, material, &interactive());
                assert_eq!(chosen, Presentation::Plain);
            }
        }
    }

    fn piped() -> Terminal {
        Terminal {
            stdin: false,
            stdout: false,
            foreground: false,
            term: Some("xterm-256color".into()),
        }
    }

    #[test]
    fn anything_short_of_a_usable_terminal_is_plain() {
        let without = |change: fn(&mut Terminal)| {
            let mut terminal = interactive();
            change(&mut terminal);
            terminal
        };
        let terminals = [
            piped(),
            without(|t| t.stdin = false),
            without(|t| t.stdout = false),
            without(|t| t.foreground = false),
            without(|t| t.term = None),
            without(|t| t.term = Some("".into())),
            without(|t| t.term = Some("dumb".into())),
            without(|t| t.term = Some("unknown".into())),
        ];
        for terminal in terminals {
            for material in MATERIALS {
                let chosen = choose(wanted(), material, &terminal);
                assert_eq!(chosen, Presentation::Plain, "{terminal:?}");
            }
        }
    }
}
