//! The inline grid of a looping pattern, and the trace of a sound, as lines of
//! text.
//!
//! Rendering reads no clock, environment or terminal, and writes to none: the
//! same [`View`], [`Size`] and [`Style`] always give the same lines.
//! Every line is narrower than the terminal, and text from files and devices
//! cannot move the cursor.

use std::ffi::OsString;

use aion_engine::check::{InspectedInstrument, InspectedPattern, InspectedTrack};
use aion_engine::diagnostic::Diagnostic;
use aion_engine::live::Preview;
use aion_engine::meter::Reading;
use aion_engine::pattern::STEPS_PER_BAR;
use aion_engine::play::Start;
use unicode_width::UnicodeWidthChar;

pub mod live;
mod strip;
pub mod theme;

use theme::{Palette, Role, Theme};

/// Up to this width or height, all that is shown is one line.
const COMPACT_WIDTH: usize = 32;
const COMPACT_HEIGHT: usize = 6;

/// The gaps before a step within a beat and before a new beat.
#[derive(Clone, Copy)]
struct Spacing {
    step: &'static str,
    beat: &'static str,
}

impl Spacing {
    /// Keep track names intact as long as the tightest grid fits.
    fn fit(room: usize) -> Self {
        [
            Self {
                step: " ",
                beat: "   ",
            },
            Self {
                step: " ",
                beat: "  ",
            },
        ]
        .into_iter()
        .find(|spacing| spacing.width() <= room)
        .unwrap_or(Self {
            step: "",
            beat: " ",
        })
    }

    fn column(self, step: usize) -> usize {
        let beats = step / 4;
        step + beats * self.beat.len() + (step - beats) * self.step.len()
    }

    fn width(self) -> usize {
        self.column(STEPS_PER_BAR as usize - 1) + 1
    }
}

/// The room for names of tracks, unless a longer one needs more.
const NAME_WIDTH: usize = 5;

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
    /// The colors to mark the position and states with, on top of the text.
    pub palette: Palette,
}

impl Style {
    /// Reads the locale and what colors the terminal has through `var`.
    pub fn from_env(theme: Theme, var: impl Fn(&str) -> Option<OsString>) -> Self {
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
            palette: Palette::new(theme, var),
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

/// Whether the pattern goes on, and what was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Playing,
    /// Still playing, but a pause was asked for.
    Pausing,
    /// The player has stopped.
    Paused,
    /// Still stopped, but asked to go on.
    Resuming,
}

impl State {
    fn is_paused(self) -> bool {
        matches!(self, Self::Paused | Self::Resuming)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Playing => "Playing",
            Self::Pausing => "Pausing",
            Self::Paused => "Paused",
            Self::Resuming => "Resuming",
        }
    }
}

/// What one frame shows of a pattern.
#[derive(Debug, Clone)]
pub struct View<'a> {
    pub file: &'a str,
    /// The pattern that is heard now.
    pub pattern: &'a InspectedPattern,
    /// `None` before the first bar starts.
    pub at: Option<At>,
    pub state: State,
    pub muted: bool,
    /// Whether Space pauses and resumes.
    pub keys: bool,
    /// A saved pattern waits for the next bar, or for the end of the pause.
    pub pending: bool,
    /// A save was loaded, such as one that fixes a failure.
    pub reloaded: bool,
    /// How far above what is allowed the sound was.
    pub clipping: Option<f64>,
    /// Why the last save is not what plays.
    pub failure: Option<&'a Diagnostic>,
    /// The levels of the last two seconds.
    pub mix: Option<&'a Reading>,
}

/// What one frame shows of a single sound.
#[derive(Debug, Clone, Default)]
pub struct Audition<'a> {
    /// The levels since the sound started, which stay once it has ended. `None`
    /// before the first one, and for a batch.
    pub trace: Option<&'a Reading>,
    pub muted: bool,
    /// The same as in [`View`].
    pub reloaded: bool,
    pub clipping: Option<f64>,
    pub failure: Option<&'a Diagnostic>,
}

/// What is told below what plays.
struct News<'a> {
    failure: Option<&'a Diagnostic>,
    /// What goes on in spite of the failure.
    kept: &'static str,
    clipping: Option<f64>,
    /// When the pattern that waits starts.
    pending: Option<&'static str>,
    reloaded: bool,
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
    let is_paused = view.state.is_paused();
    let news = News {
        failure: view.failure,
        kept: if is_paused {
            "Keeping last valid pattern"
        } else {
            "Playing last valid pattern"
        },
        clipping: view.clipping,
        pending: view.pending.then_some(if is_paused {
            "starts at bar 1 on resume"
        } else {
            "starts at the next bar"
        }),
        reloaded: view.reloaded,
    };
    let mut messages = messages(&news, &text);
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
    let desired = longest.unwrap_or(0).max(NAME_WIDTH);
    let available_width = text.width.saturating_sub(digits + 3);
    let spacing = Spacing::fit(available_width.saturating_sub(desired));
    let name_width = desired.min(available_width.saturating_sub(spacing.width()));
    let label_width = digits + 3 + name_width;

    let mut lines = vec![header(view, &text)];
    lines.push(match view.at {
        Some(at) => {
            let step = at.step.min(STEPS_PER_BAR - 1) as usize;
            let column = label_width + spacing.column(step);
            let caret = text.paint(Role::Playhead, if style.unicode { "▾" } else { "v" });
            format!("{}{caret}", " ".repeat(column))
        }
        None => String::new(),
    });
    for (index, track) in tracks.iter().take(shown).enumerate() {
        let name = text.cut_to(&text.clean(&name(track)), name_width);
        let padding = " ".repeat(name_width - width(&name));
        lines.push(format!(
            "{:0digits$} {name}{padding}  {}",
            index + 1,
            grid(view, track, &text, spacing)
        ));
    }
    let hidden = tracks.len() - shown;
    if hidden > 0 {
        let plural = if hidden == 1 { "" } else { "s" };
        lines.push(text.cut(&format!("+{hidden} more track{plural}")));
    }
    // Without sounds, there is nothing to measure. It never takes the room of
    // anything else.
    let has_sounds = tracks
        .iter()
        .any(|track| matches!(track.instrument, InspectedInstrument::Sound(_)));
    let mix = view.mix.filter(|_| has_sounds && tracks.len() < room);
    lines.extend(mix.and_then(|mix| strip::row("Mix", mix, &text)));
    // What pressing it does now, which changes as soon as it was pressed.
    let key = match view.state {
        State::Playing | State::Resuming => "Space pause",
        State::Pausing | State::Paused => "Space resume",
    };
    let key = view.keys.then_some(key);
    lines.push(footer(view.state.name(), view.muted, key, &text));
    lines.append(&mut messages);
    lines
}

/// The same for a single sound. What the sound is was printed above.
pub fn audition(view: &Audition, size: Size, style: Style) -> Vec<String> {
    let text = Text::new(size, style);
    if size.width == 0 || size.height == 0 {
        return Vec::new();
    }
    let rows = (size.height - 1).max(1);
    // Nothing says when a batch has ended, which a save can make of the sound.
    let state = view.trace.map_or("", |trace| match trace.is_live {
        true => "Playing",
        false => "Ended",
    });
    let mut lines = vec![footer(state, view.muted, None, &text)];
    lines.extend(messages(
        &News {
            failure: view.failure,
            kept: "Keeping last valid sound",
            clipping: view.clipping,
            pending: None,
            reloaded: view.reloaded,
        },
        &text,
    ));
    lines.truncate(rows);
    let trace = view.trace.filter(|_| lines.len() < rows);
    let trace = trace.and_then(|trace| {
        let sound = text.clean(trace.sound.as_deref().unwrap_or_default());
        strip::row(&sound, trace, &text)
    });
    lines.splice(0..0, trace);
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
fn grid(view: &View, track: &InspectedTrack, text: &Text, spacing: Spacing) -> String {
    let [attack, rest, held] = if text.style.unicode {
        text.style.palette.steps()
    } else {
        ["x", ".", "-"]
    };
    let bar = view.at.map_or(0, |at| at.bar.saturating_sub(1));
    let first = bar as usize * STEPS_PER_BAR as usize;
    let mut grid = String::new();
    for step in 0..STEPS_PER_BAR as usize {
        if step > 0 {
            grid.push_str(if step % 4 == 0 {
                spacing.beat
            } else {
                spacing.step
            });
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
            grid.push_str(&text.paint(Role::Playhead, symbol));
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

/// The state, and which keys do something. Whether it is muted is the last to go.
fn footer(state: &str, is_muted: bool, key: Option<&str>, text: &Text) -> String {
    let muted = is_muted.then_some("Muted");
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

/// The lines for the news, the most urgent first.
fn messages(news: &News, text: &Text) -> Vec<String> {
    let mut messages = Vec::new();
    if let Some(failure) = news.failure {
        messages.push(failure_line(failure, news.kept, text));
    }
    if let Some(over_db) = news.clipping {
        let line = text.cut(&format!("Clipping  {over_db:.1} dB too loud, lower amp"));
        messages.push(text.mark(Role::Error, "Clipping", &line));
    }
    if let Some(when) = news.pending {
        messages.push(text.cut(&format!("Reload pending  {when}")));
    }
    if news.reloaded {
        let line = text.cut("Reloaded");
        messages.push(text.mark(Role::Success, "Reloaded", &line));
    }
    messages
}

/// Where and why, and what is kept. A message that does not fit ends
/// with the command that prints all of it. Only the place is in color, or the
/// cause if there is no place.
fn failure_line(failure: &Diagnostic, kept: &str, text: &Text) -> String {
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
    let marked = if place.is_empty() {
        cause.clone()
    } else {
        place.trim_end().to_owned()
    };
    let dot = if text.style.unicode { "·" } else { "-" };
    let whole = format!("{line}  {dot}  {kept}");
    if width(&whole) <= text.width {
        return text.mark(Role::Error, &marked, &whole);
    }
    if width(&line) <= text.width && failure.message.lines().count() <= 1 {
        return text.mark(Role::Error, &marked, &line);
    }
    let route = "  (aion check)";
    let room = text.width.saturating_sub(width(route));
    // A long path gives way, so that some of the cause and the line stay.
    let (line, marked) = if width(&place) > room / 2 {
        let number = failure
            .line
            .map_or(String::new(), |line| format!(":{line}"));
        let file = text.clean(failure.file.as_deref().unwrap_or_default());
        let file = text.cut_to(&file, (room / 2).saturating_sub(width(&number)));
        let place = format!("{file}{number}");
        (format!("{place}  {cause}"), place)
    } else {
        (line, marked)
    };
    let line = text.cut(&format!("{}{route}", text.cut_to(&line, room)));
    text.mark(Role::Error, &marked, &line)
}

/// Everything in one line: the transport, the bar and the step, and whatever
/// else there is room for.
fn compact(view: &View, text: &Text) -> String {
    let bar = view.at.map_or(1, |at| at.bar);
    let step = view
        .at
        .map_or_else(|| "-".to_owned(), |at| (at.step + 1).to_string());
    let bars = view.pattern.bars;
    let state = view.state.name();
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
        let essential = [
            (state, None),
            (muted, None),
            (position, None),
            (failure, Some(Role::Error)),
        ];
        let optional = [
            view.clipping
                .map(|_| ("clipping".to_owned(), Some(Role::Error))),
            view.pending.then(|| ("reload pending".to_owned(), None)),
            view.reloaded
                .then(|| ("reloaded".to_owned(), Some(Role::Success))),
            Some((text.clean(view.file), None)),
        ];
        let mut fields: Vec<_> = essential
            .into_iter()
            .filter(|(field, _)| !field.is_empty())
            .map(|(field, role)| (field.to_owned(), role))
            .collect();
        // Fitted without colors, which take no room.
        let join = |fields: &[(String, Option<Role>)]| {
            let fields: Vec<_> = fields.iter().map(|(field, _)| field.as_str()).collect();
            fields.join(space)
        };
        line = join(&fields);
        if width(&line) > text.width {
            continue;
        }
        for field in optional.into_iter().flatten() {
            fields.push(field);
            if width(&join(&fields)) > text.width {
                fields.pop();
                break;
            }
        }
        let painted: Vec<_> = fields
            .iter()
            .map(|(field, role)| match role {
                Some(role) => text.paint(*role, field),
                None => field.clone(),
            })
            .collect();
        return painted.join(space);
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

    fn paint(&self, role: Role, text: &str) -> String {
        self.style.palette.paint(role, text)
    }

    /// `line`, already cut to fit, with `label` at its start in the color of
    /// `role`. All of it if the cut went through the label.
    fn mark(&self, role: Role, label: &str, line: &str) -> String {
        match line.strip_prefix(label) {
            Some(rest) => format!("{}{rest}", self.paint(role, label)),
            None => self.paint(role, line),
        }
    }
}

/// The cells that clean text takes. Counting by character never counts too few.
fn width(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

#[cfg(test)]
mod tests;
