//! The inline grid of a looping pattern, as lines of text.
//!
//! Nothing here reads the clock, the environment or the terminal, or writes to
//! it: the same [`View`], [`Size`] and [`Style`] always give the same lines.
//! Every line is narrower than the terminal, and text from files and devices
//! cannot move the cursor.

use std::ffi::OsString;

use aion_engine::check::{InspectedInstrument, InspectedPattern, InspectedTrack};
use aion_engine::diagnostic::Diagnostic;
use aion_engine::live::Preview;
use aion_engine::pattern::STEPS_PER_BAR;
use aion_engine::play::Start;
use unicode_width::UnicodeWidthChar;

/// Up to this width or height, all that is shown is one line.
const COMPACT_WIDTH: usize = 32;
const COMPACT_HEIGHT: usize = 6;

/// 16 steps and a space between each four of them.
const GRID_WIDTH: usize = 19;

/// The room for names of tracks, unless a longer one needs more.
const NAME_WIDTH: usize = 5;

/// Blue, then the terminal's own color again.
const ACCENT: (&str, &str) = ("\x1b[34m", "\x1b[39m");

/// The size of the terminal, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub width: usize,
    pub height: usize,
}

/// What the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    /// Whether to use symbols and text beyond ASCII.
    pub unicode: bool,
    /// Whether to mark the current position in color too.
    pub color: bool,
}

impl Style {
    /// Reads the locale and `NO_COLOR` through `var`.
    pub fn from_env(var: impl Fn(&str) -> Option<OsString>) -> Self {
        let set = |name| var(name).filter(|value| !value.is_empty());
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"].into_iter().find_map(set);
        let locale = locale.map(|value| value.to_string_lossy().to_ascii_lowercase());
        let unicode = locale.is_some_and(|locale| {
            let is_utf8 = locale.contains("utf-8") || locale.contains("utf8");
            // Terminals for these can draw the symbols two cells wide.
            let is_wide = ["ja", "ko", "zh"].iter().any(|l| locale.starts_with(l));
            is_utf8 && !is_wide
        });
        Self {
            unicode,
            color: set("NO_COLOR").is_none(),
        }
    }
}

/// Where the playhead is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct At {
    /// From 1.
    pub cycle: u64,
    /// From 1, within the cycle.
    pub bar: u32,
    /// From 0, within the bar.
    pub step: u32,
}

/// What one frame shows.
#[derive(Debug, Clone)]
pub struct View<'a> {
    pub file: &'a str,
    /// The pattern that is heard now.
    pub pattern: &'a InspectedPattern,
    /// `None` before the first bar starts.
    pub at: Option<At>,
    pub paused: bool,
    pub muted: bool,
    /// Whether Space pauses and resumes.
    pub keys: bool,
    /// A saved pattern waits for the next bar.
    pub pending: bool,
    /// A save was loaded, such as one that fixes a failure.
    pub reloaded: bool,
    /// How far above what is allowed the sound was.
    pub clipping: Option<f64>,
    /// Why the last save is not what plays.
    pub failure: Option<&'a Diagnostic>,
}

/// What to print once, before the first frame: where audio and MIDI go.
pub fn startup(start: &Start, size: Size, style: Style) -> Vec<String> {
    let text = Text::new(size, style);
    let preview = match start.preview {
        Preview::Digitakt => "digitakt (mono)",
        Preview::Stereo => "stereo",
    };
    let device = start.device.as_deref().unwrap_or("default output");
    let muted = if start.silent { ", muted" } else { "" };
    // What matters most comes first, as the end of a long line is cut off.
    let mut lines = vec![format!("Audio{muted}  {}  {preview}", text.clean(device))];
    if let Some(midi) = &start.midi {
        lines.push(format!("MIDI   {}", text.clean(midi)));
    }
    lines.iter().map(|line| text.cut(line)).collect()
}

/// The lines of one frame, at most one fewer than the terminal is high, so that
/// printing them does not scroll them away.
pub fn frame(view: &View, size: Size, style: Style) -> Vec<String> {
    let text = Text::new(size, style);
    if size.width == 0 || size.height == 0 {
        return Vec::new();
    }
    if size.width <= COMPACT_WIDTH || size.height <= COMPACT_HEIGHT {
        return vec![compact(view, &text)];
    }
    let rows = size.height - 1;
    let tracks = &view.pattern.tracks;

    // The header, the caret and the state always fit, and so do two rows of
    // tracks, one of which can tell how many are hidden.
    let mut messages = messages(view, &text);
    messages.truncate(rows - 3 - tracks.len().min(2));
    let room = rows - 3 - messages.len();
    let shown = if tracks.len() <= room {
        tracks.len()
    } else {
        room - 1
    };

    let digits = tracks.len().to_string().len().max(2);
    let longest = tracks
        .iter()
        .map(|track| width(&text.clean(&name(track))))
        .max();
    // A number, a space, the name, two spaces and the grid.
    let name_width = longest
        .unwrap_or(0)
        .max(NAME_WIDTH)
        .min(text.width.saturating_sub(digits + 3 + GRID_WIDTH));
    let label_width = digits + 3 + name_width;

    let mut lines = vec![header(view, &text)];
    lines.push(match view.at {
        Some(at) => {
            let step = at.step.min(STEPS_PER_BAR - 1) as usize;
            let column = label_width + step + step / 4;
            format!("{}{}", " ".repeat(column), text.accent("^"))
        }
        None => String::new(),
    });
    for (index, track) in tracks.iter().take(shown).enumerate() {
        let name = text.cut_to(&text.clean(&name(track)), name_width);
        let padding = " ".repeat(name_width - width(&name));
        lines.push(format!(
            "{:0digits$} {name}{padding}  {}",
            index + 1,
            grid(view, track, &text)
        ));
    }
    let hidden = tracks.len() - shown;
    if hidden > 0 {
        let plural = if hidden == 1 { "" } else { "s" };
        lines.push(text.cut(&format!("+{hidden} more track{plural}")));
    }
    lines.push(footer(view, &text));
    lines.append(&mut messages);
    lines
}

fn name(track: &InspectedTrack) -> String {
    match &track.instrument {
        InspectedInstrument::Sound(sound) => sound.engine.clone(),
        InspectedInstrument::Midi { midi } => format!("MIDI {}", midi.channel),
    }
}

/// The 16 steps of the current bar. A track that is shorter than the cycle
/// repeats from the start of the cycle, as it does when it plays.
fn grid(view: &View, track: &InspectedTrack, text: &Text) -> String {
    let [attack, rest, held] = if text.style.unicode {
        ["■", "·", "─"]
    } else {
        ["x", ".", "-"]
    };
    let bar = view.at.map_or(0, |at| at.bar.saturating_sub(1));
    let first = bar as usize * STEPS_PER_BAR as usize;
    let mut grid = String::new();
    for step in 0..STEPS_PER_BAR as usize {
        if step > 0 && step % 4 == 0 {
            grid.push(' ');
        }
        let written = (first + step).checked_rem(track.steps.len());
        let symbol = match written {
            Some(index) if track.steps[index].is_some() => attack,
            // A tie follows its hit in the written steps, so it never carries
            // over from one repetition to the next.
            Some(index) if track.ties.binary_search(&index).is_ok() => held,
            _ => rest,
        };
        if view.at.is_some_and(|at| at.step as usize == step) {
            grid.push_str(&text.accent(symbol));
        } else {
            grid.push_str(symbol);
        }
    }
    grid
}

fn header(view: &View, text: &Text) -> String {
    let pattern = view.pattern;
    let at = view.at.unwrap_or(At {
        cycle: 1,
        bar: 1,
        step: 0,
    });
    let file = text.clean(view.file);
    let bpm = format!("{} BPM", pattern.bpm);
    let swing = format!("swing {}%", pattern.swing);
    let bar = format!("bar {}/{}", at.bar, pattern.bars);
    let cycle = format!("loop {}", at.cycle);
    // The higher the number, the sooner a field is left out.
    let fields = [(&file, 1), (&bpm, 3), (&swing, 4), (&bar, 0), (&cycle, 2)];
    for keep in (1..=4).rev() {
        let kept: Vec<_> = fields
            .iter()
            .filter(|(_, rank)| *rank <= keep)
            .map(|(field, _)| field.as_str())
            .collect();
        for space in ["    ", "  "] {
            let line = kept.join(space);
            if width(&line) <= text.width {
                return line;
            }
        }
    }
    // Only the name of the file is long enough for this.
    let file = text.cut_to(&file, text.width.saturating_sub(width(&bar) + 2));
    text.cut(&format!("{file}  {bar}"))
}

fn footer(view: &View, text: &Text) -> String {
    let (state, key) = if view.paused {
        ("Paused", "Space resume")
    } else {
        ("Playing", "Space pause")
    };
    let muted = view.muted.then_some("Muted");
    let key = view.keys.then_some(key);
    let stop = Some("Ctrl-C stop");
    let mut line = String::new();
    for fields in [[muted, key, stop], [muted, key, None], [muted, None, None]] {
        let fields: Vec<_> = fields.into_iter().flatten().collect();
        line = format!("{state:<10}{}", fields.join("    "));
        if width(line.trim_end()) <= text.width {
            break;
        }
    }
    text.cut(line.trim_end())
}

/// What is told below the grid, the most urgent first.
fn messages(view: &View, text: &Text) -> Vec<String> {
    let mut messages = Vec::new();
    if let Some(failure) = view.failure {
        messages.push(failure_line(view, failure, text));
    }
    if let Some(over_db) = view.clipping {
        messages.push(text.cut(&format!("Clipping  {over_db:.1} dB too loud, lower amp")));
    }
    if view.pending {
        messages.push(text.cut("Reload pending  starts at the next bar"));
    }
    if view.reloaded {
        messages.push(text.cut("Reloaded"));
    }
    messages
}

/// Where and why, and that playing goes on. A message that does not fit ends
/// with the command that prints all of it.
fn failure_line(view: &View, failure: &Diagnostic, text: &Text) -> String {
    let mut place = String::new();
    if let Some(file) = &failure.file {
        place = text.clean(file);
        if let Some(line) = failure.line {
            place = format!("{place}:{line}");
        }
        place.push_str("  ");
    }
    let cause = text.clean(failure.message.lines().next().unwrap_or_default());
    let line = format!("{place}{cause}");
    let state = if view.paused { "Keeping" } else { "Playing" };
    let dot = if text.style.unicode { "·" } else { "-" };
    let whole = format!("{line}  {dot}  {state} last valid pattern");
    if width(&whole) <= text.width {
        return whole;
    }
    if width(&line) <= text.width && failure.message.lines().count() <= 1 {
        return line;
    }
    let route = "  (aion check)";
    let room = text.width.saturating_sub(width(route));
    // A long path gives way, so that some of the cause and the line stay.
    let line = if width(&place) > room / 2 {
        let number = failure
            .line
            .map_or(String::new(), |line| format!(":{line}"));
        let file = text.clean(failure.file.as_deref().unwrap_or_default());
        let file = text.cut_to(&file, (room / 2).saturating_sub(width(&number)));
        format!("{file}{number}  {cause}")
    } else {
        line
    };
    text.cut(&format!("{}{route}", text.cut_to(&line, room)))
}

/// Everything in one line: the transport, the bar and the step, and whatever
/// else there is room for.
fn compact(view: &View, text: &Text) -> String {
    let at = view.at.unwrap_or(At {
        cycle: 1,
        bar: 1,
        step: 0,
    });
    let (bar, step, bars) = (at.bar, at.step + 1, view.pattern.bars);
    let state = if view.paused { "Paused" } else { "Playing" };
    let muted = if view.muted { "muted" } else { "" };
    let failed = view.failure.is_some();
    // From the fullest to the shortest. `aion check` prints all of a failure.
    let forms = [
        (
            format!("bar {bar}/{bars}  step {step}"),
            "error: aion check",
            "  ",
        ),
        (format!("bar {bar} step {step}"), "aion check", " "),
        (format!("{bar}:{step}"), "aion check", " "),
    ];
    let mut line = String::new();
    for (position, failure, space) in &forms {
        let failure = if failed { failure } else { "" };
        let essential = [state, muted, position, failure];
        let optional = [
            view.clipping.map(|_| "clipping".to_owned()),
            view.pending.then(|| "reload pending".to_owned()),
            view.reloaded.then(|| "reloaded".to_owned()),
            Some(text.clean(view.file)),
        ];
        let mut fields: Vec<_> = essential
            .iter()
            .filter(|field| !field.is_empty())
            .map(|field| (*field).to_owned())
            .collect();
        line = fields.join(space);
        if width(&line) > text.width {
            continue;
        }
        for field in optional.into_iter().flatten() {
            fields.push(field);
            let longer = fields.join(space);
            if width(&longer) > text.width {
                break;
            }
            line = longer;
        }
        return line;
    }
    text.cut(&line)
}

/// How text is fitted into the terminal.
struct Text {
    /// The widest that a line can be. The last column stays free, as some
    /// terminals wrap when it is written to.
    width: usize,
    style: Style,
}

impl Text {
    fn new(size: Size, style: Style) -> Self {
        Self {
            width: size.width.saturating_sub(1),
            style,
        }
    }

    /// Text from outside, made safe to print: nothing in it moves the cursor,
    /// and each character is as wide as [`width`] says.
    fn clean(&self, text: &str) -> String {
        text.chars()
            .filter(|c| {
                // Invisible characters that join, reorder or restyle others.
                !matches!(c,
                    '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
                    | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
            })
            .map(|c| {
                if c.is_control() || !(c.is_ascii() || self.style.unicode) {
                    '?'
                } else {
                    c
                }
            })
            .collect()
    }

    /// `text`, which is clean, in at most `room` cells.
    fn cut_to(&self, text: &str, room: usize) -> String {
        if width(text) <= room {
            return text.to_owned();
        }
        let mark = if self.style.unicode { "…" } else { "~" };
        let Some(room) = room.checked_sub(1) else {
            return String::new();
        };
        let mut used = 0;
        let mut cut: String = text
            .chars()
            .take_while(|c| {
                used += c.width().unwrap_or(0);
                used <= room
            })
            .collect();
        cut.push_str(mark);
        cut
    }

    /// `text`, which is clean, in at most one line.
    fn cut(&self, text: &str) -> String {
        self.cut_to(text, self.width)
    }

    fn accent(&self, symbol: &str) -> String {
        if self.style.color {
            format!("{}{symbol}{}", ACCENT.0, ACCENT.1)
        } else {
            symbol.to_owned()
        }
    }
}

/// The cells that clean text takes. Counting by character never counts too few.
fn width(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

#[cfg(test)]
mod tests;
