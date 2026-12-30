//! The block of lines that follows a pattern, or a single sound, while it plays.
//!
//! It stays in the ordinary screen, below whatever the shell printed. Between
//! two frames the cursor rests on the first row of the block. So a terminal that
//! wraps lines anew after a resize takes the cursor along with the block, and
//! nothing above the cursor ever has to be touched. With a pattern, typed keys do
//! not move it, see [`crate::keyboard`]. With a sound they belong to the shell, and
//! the terminal shows them in the block. After Enter, the block goes on a row lower.
//!
//! [`Monitor`] has no clock and no terminal: it is told what happened, and gives
//! the text to print for a time and a size. It only knows the present. Frames
//! that a slow terminal had no time for are never made.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use aion_engine::meter::Meter;
use aion_engine::osc::between;
use aion_engine::pattern::STEPS_PER_BAR;
use aion_engine::play::{Change, Line, Start};
use aion_engine::timeline::{Moment, Phase, Timeline, Transport};

use super::{At, Audition, Size, State, Style, Text, View, audition, frame, startup};

/// The shortest time between two frames: at most 30 in a second.
const FRAME: Duration = Duration::from_nanos(1_000_000_000_u64.div_ceil(30));

/// How long a change of the size can go unnoticed.
const POLL: Duration = Duration::from_millis(100);

/// How long it says that a save was loaded.
const NOTICE: Duration = Duration::from_secs(2);

/// How long the block has to go away before another program gets the terminal,
/// which can be stuck.
const GIVE_WAY: Duration = Duration::from_millis(200);

/// How many errors and warnings wait for a terminal that is slow to print.
const MAX_MESSAGES: usize = 100;

/// What is on the screen, and what is still to be put there.
pub struct Monitor {
    timeline: Timeline,
    /// `None` to show no levels.
    meter: Option<Meter>,
    style: Style,
    /// `None` until audio runs.
    start: Option<Start>,
    /// Whether the start was printed.
    is_announced: bool,
    /// What to print above the block, each once.
    messages: Vec<String>,
    /// How many there was no room for.
    left_out: usize,
    /// When a save was loaded.
    reloaded: Option<u64>,
    /// The pattern that was heard last, see [`aion_engine::timeline::Bar`].
    revision: u64,
    clipping: Clipping,
    /// Where the playhead was last.
    at: Option<At>,
    /// Last position for the stop summary, even if a paused save replaced the grid.
    heard: Option<At>,
    /// Whether something happened since the last frame.
    is_fresh: bool,
    is_over: bool,
    /// What Space goes to. `None` if no keys are read.
    keys: Option<Transport>,
    /// Whether another program has the terminal.
    is_hidden: bool,
    drawn: Option<Drawn>,
}

/// The block on the screen.
struct Drawn {
    lines: Vec<String>,
    size: Size,
    /// When it was made.
    at: u64,
}

/// The engine reports it once in each bar or sound that has it.
#[derive(Default)]
struct Clipping {
    /// What to show, until a whole bar went by without any, or until the next
    /// sound.
    over_db: Option<f64>,
    is_in_this_bar: bool,
    /// How many bars or sounds had it.
    count: u64,
    loudest: f64,
}

impl Monitor {
    pub fn new(timeline: Timeline, style: Style) -> Self {
        Self {
            timeline,
            meter: None,
            style,
            start: None,
            is_announced: false,
            messages: Vec::new(),
            left_out: 0,
            reloaded: None,
            revision: 0,
            clipping: Clipping::default(),
            at: None,
            heard: None,
            is_fresh: false,
            is_over: false,
            keys: None,
            is_hidden: false,
            drawn: None,
        }
    }

    /// Shows the levels too.
    pub fn with_levels(mut self, meter: Meter) -> Self {
        self.meter = Some(meter);
        self
    }

    /// Whether it plays sounds, and not a pattern.
    fn has_sounds(&self) -> bool {
        self.start.as_ref().is_some_and(|s| s.sounds.is_some())
    }

    /// Takes in what the player told at `now`.
    pub fn hear(&mut self, line: Line, now: u64) {
        self.is_fresh = true;
        match line {
            Line::Start(start) => self.start = Some(start),
            // The timeline says where the bars are.
            Line::Bar { .. } => {
                if !std::mem::take(&mut self.clipping.is_in_this_bar) {
                    self.clipping.over_db = None;
                }
            }
            Line::Clip { over_db } => {
                let clipping = &mut self.clipping;
                clipping.over_db = Some(over_db);
                clipping.is_in_this_bar = true;
                clipping.count += 1;
                clipping.loudest = clipping.loudest.max(over_db);
            }
            // A new pattern is only there once it is heard.
            Line::Reload(reload) if reload.change == Change::Structural && !self.has_sounds() => {}
            Line::Reload(_) => self.reloaded = Some(now),
            Line::Warning(warning) => self.say(&warning.to_string()),
            Line::Error {
                message,
                diagnostics,
                ..
            } => {
                self.reloaded = None;
                let mut text = String::new();
                for diagnostic in diagnostics {
                    text.push_str(&format!("{diagnostic}\n"));
                }
                self.say(&format!("{text}aion: {message}"));
            }
            Line::Stop { .. } => self.is_over = true,
            Line::Sound(sound) => {
                self.clipping.over_db = None;
                self.say(&crate::show_sound(&sound));
            }
        }
    }

    /// Pauses or resumes. Before the block is there, it does not say that Space
    /// does this, so then it does nothing.
    fn press_space(&mut self) {
        let is_shown = self.start.is_some() && !self.is_over && !self.is_hidden;
        if let Some(keys) = self.keys.as_ref().filter(|_| is_shown) {
            keys.toggle();
            self.is_fresh = true;
        }
    }

    /// Lets the next frame draw all of the block at the cursor, wherever that is
    /// by now. `keys` is what Space goes to, if keys are read.
    fn show(&mut self, keys: Option<Transport>) {
        self.keys = keys;
        self.is_hidden = false;
        self.is_fresh = true;
        if let Some(drawn) = &mut self.drawn {
            drawn.lines.fill(String::new());
        }
    }

    /// Lets the next frame take the block away, and draws nothing after that.
    /// Errors and warnings wait. If something else was printed since the last
    /// frame, the block `is_lost`, and stays where it is.
    fn hide(&mut self, is_lost: bool) {
        self.is_hidden = true;
        if is_lost {
            self.drawn = None;
        }
    }

    /// Prints `text` above the block with the next frame.
    fn say(&mut self, text: &str) {
        if self.messages.len() < MAX_MESSAGES {
            self.messages.push(printable(text, self.style));
        } else {
            self.left_out += 1;
        }
    }

    /// The text that brings the terminal up to date, if it is not. Once playing
    /// is over, it takes the block away and says so.
    pub fn draw(&mut self, now: u64, size: Size) -> Option<String> {
        if self.is_hidden && !self.is_over {
            let old = self.drawn.take()?;
            return Some(format!("\r{}", erased(&old, size)));
        }
        if !self.is_over && !self.time_to_frame(now).is_zero() {
            return None;
        }
        self.is_fresh = false;
        let moment = self.timeline.look(now);
        self.follow(&moment, now);
        let lines = if self.is_over {
            Vec::new()
        } else {
            self.lines(&moment, now, size)
        };

        let mut above = String::new();
        if let Some(start) = self.start.as_ref().filter(|_| !self.is_announced) {
            self.is_announced = true;
            for line in startup(start, size, self.style) {
                above += &format!("{line}\r\n");
            }
        }
        for message in self.messages.drain(..) {
            above += &message;
        }
        if self.left_out > 0 {
            let count = std::mem::take(&mut self.left_out);
            above += &format!("({count} more messages while the terminal was too slow)\r\n");
        }
        if self.is_over {
            above += &format!("{}\r\n", self.summary());
        }

        let old = self.drawn.take();
        let is_same = old
            .as_ref()
            .is_some_and(|old| old.lines == lines && old.size == size);
        if above.is_empty() && (is_same || old.is_none() && lines.is_empty()) {
            self.drawn = old;
            return None;
        }
        let mut text = "\r".to_owned();
        let mut rows = 0;
        if let Some(old) = old {
            if old.size != size || !above.is_empty() {
                text += &erased(&old, size);
            } else {
                rows = old.lines.len();
            }
        }
        text += &above;
        text += &block(&lines, rows);
        self.drawn = Some(Drawn {
            lines,
            size,
            at: now,
        });
        Some(text)
    }

    /// Notes where the pattern is, and whether a new one was just heard.
    fn follow(&mut self, moment: &Moment, now: u64) {
        self.at = position(moment);
        let Some((bar, _)) = &moment.heard else {
            return;
        };
        // A paused save previews a new pattern that hasn't played yet.
        if self.at.is_none() {
            return;
        }
        self.heard = self.at;
        if bar.revision != self.revision {
            self.revision = bar.revision;
            self.reloaded = Some(now);
        }
    }

    fn lines(&self, moment: &Moment, now: u64, size: Size) -> Vec<String> {
        let Some(start) = &self.start else {
            return Vec::new();
        };
        let levels = self.meter.as_ref().and_then(|meter| meter.look(now));
        let reloaded = !self.notice_left(now).is_zero();
        if self.has_sounds() {
            let view = Audition {
                trace: levels.as_ref(),
                muted: start.silent,
                reloaded,
                clipping: self.clipping.over_db,
                failure: moment.failure.as_ref(),
            };
            return audition(&view, size, self.style);
        }
        let heard = moment.heard.as_ref().map(|(bar, _)| &*bar.pattern);
        let Some(pattern) = heard.or(start.pattern.as_ref()) else {
            return Vec::new();
        };
        let view = View {
            file: &start.file,
            pattern,
            at: self.at,
            state: match (moment.phase, moment.pause_wanted) {
                (Phase::Playing, _) if moment.is_held => State::Resuming,
                (Phase::Playing, _) => State::Playing,
                (Phase::Pausing, _) => State::Pausing,
                (Phase::Paused, true) => State::Paused,
                (Phase::Paused, false) => State::Resuming,
            },
            muted: start.silent,
            keys: self.keys.is_some(),
            pending: moment.pending,
            reloaded,
            clipping: self.clipping.over_db,
            failure: moment.failure.as_ref(),
            mix: levels.as_ref(),
        };
        frame(&view, size, self.style)
    }

    fn summary(&self) -> String {
        let mut text = "stopped".to_owned();
        if let Some(start) = &self.start {
            text += &format!(" {}", start.file);
        }
        if let Some(At { cycle, bar, .. }) = self.heard {
            text += &format!(" in loop {cycle}, bar {bar}");
        }
        let Clipping { count, loudest, .. } = self.clipping;
        if count > 0 {
            let unit = if self.has_sounds() { "sound" } else { "bar" };
            let plural = if count == 1 { "" } else { "s" };
            text += &format!("; clipped in {count} {unit}{plural}, up to {loudest:.1} dB too loud");
        }
        Text::new(UNCUT, self.style).clean(&text)
    }

    /// How long until the next look at the clock can change anything.
    pub fn wait(&self, now: u64) -> Duration {
        if self.is_hidden {
            let is_gone = self.drawn.is_none();
            return if is_gone { POLL } else { Duration::ZERO };
        }
        let mut wait = POLL;
        let moment = self.timeline.look(now);
        // Printing can take so long that the last frame is old by now.
        let is_old = position(&moment).is_some_and(|at| self.at != Some(at));
        if self.is_fresh || is_old {
            wait = Duration::ZERO;
        }
        if let Some(next) = moment.next {
            wait = wait.min(between(now, next));
        }
        // Nothing tells when the player follows a request, or when there is another
        // level.
        let is_measured = self.meter.as_ref().is_some_and(Meter::is_live);
        if (moment.phase == Phase::Paused) != moment.pause_wanted || is_measured {
            wait = wait.min(FRAME);
        }
        let notice = self.notice_left(now);
        if !notice.is_zero() {
            wait = wait.min(notice);
        }
        wait.max(self.time_to_frame(now))
    }

    fn time_to_frame(&self, now: u64) -> Duration {
        self.drawn
            .as_ref()
            .map_or(Duration::ZERO, |drawn| left(FRAME, drawn.at, now))
    }

    fn notice_left(&self, now: u64) -> Duration {
        self.reloaded
            .map_or(Duration::ZERO, |since| left(NOTICE, since, now))
    }
}

/// During a hold the transport points just past the last played step. Derive
/// that step from the boundary even if a slow terminal missed the last frame.
fn position(moment: &Moment) -> Option<At> {
    let (bar, step) = moment.heard.as_ref()?;
    let mut at = At {
        cycle: bar.cycle,
        bar: bar.bar,
        step: *step,
    };
    if !moment.is_held {
        return Some(at);
    }
    if at.step > 0 {
        at.step -= 1;
    } else if at.bar > 1 {
        at.bar -= 1;
        at.step = STEPS_PER_BAR - 1;
    } else if at.cycle > 1 {
        at.cycle -= 1;
        at.bar = bar.pattern.bars;
        at.step = STEPS_PER_BAR - 1;
    } else {
        return None;
    }
    Some(at)
}

/// What is left at `now` of a time that began at `since`. Nothing if the clock
/// was set back since.
fn left(time: Duration, since: u64, now: u64) -> Duration {
    if between(now, since).is_zero() {
        time.saturating_sub(between(since, now))
    } else {
        Duration::ZERO
    }
}

/// For text that goes into the scrollback, where the terminal wraps it.
const UNCUT: Size = Size {
    width: usize::MAX,
    height: usize::MAX,
};

/// All of a message, without anything that would move the cursor elsewhere.
fn printable(message: &str, style: Style) -> String {
    let text = Text::new(UNCUT, style);
    let lines = message.lines();
    lines
        .map(|line| format!("{}\r\n", text.clean(&line.replace('\t', "    "))))
        .collect()
}

/// Clears the block from its first row on, and goes back there.
fn erased(old: &Drawn, size: Size) -> String {
    if old.lines.is_empty() {
        String::new()
    } else if old.size == size {
        block(&[], old.lines.len())
    } else {
        // The rows may have been wrapped or cut, so nobody knows how many there
        // are. But they start here, and they are the last ones.
        "\x1b[J".to_owned()
    }
}

/// Writes `lines` from the row of the cursor on, clears what is left of the
/// `rows` that were there, and goes back to the first row.
fn block(lines: &[String], rows: usize) -> String {
    let rows = rows.max(lines.len());
    let mut text = String::new();
    for row in 0..rows {
        if row > 0 {
            text.push_str("\r\n");
        }
        text.push_str(lines.get(row).map_or("", String::as_str));
        text.push_str("\x1b[K");
    }
    if rows > 1 {
        text.push_str(&format!("\x1b[{}A", rows - 1));
    }
    if rows > 0 {
        text.push('\r');
    }
    text
}

/// Where the lines of the player meet the terminal. They come in on one thread
/// and are drawn on another, which alone waits for a terminal that is slow.
pub struct Desk {
    monitor: Mutex<Monitor>,
    news: Condvar,
    /// Whether something is being printed. Only changes while `monitor` is held.
    is_printing: AtomicBool,
    printed: Condvar,
    now: fn() -> u64,
}

impl Desk {
    /// `now` is the clock that the player goes by.
    pub fn new(monitor: Monitor, now: fn() -> u64) -> Self {
        Self {
            monitor: Mutex::new(monitor),
            news: Condvar::new(),
            is_printing: AtomicBool::new(false),
            printed: Condvar::new(),
            now,
        }
    }

    /// Never held while anything is printed.
    fn monitor(&self) -> MutexGuard<'_, Monitor> {
        self.monitor.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes in the lines until there are no more.
    pub fn listen(&self, lines: Receiver<Line>) {
        for line in lines {
            self.monitor().hear(line, (self.now)());
            self.news.notify_one();
        }
        // Also if the player went without a last line.
        self.monitor().is_over = true;
        self.news.notify_one();
    }

    pub fn press_space(&self) {
        self.monitor().press_space();
        self.news.notify_one();
    }

    /// Shows the block again from where the cursor is now. `keys` is what Space
    /// goes to, if keys are read.
    pub fn show(&self, keys: Option<Transport>) {
        self.monitor().show(keys);
        self.news.notify_one();
    }

    /// Prints nothing from now on, until [`Desk::show`] or the end. If this
    /// process still has the terminal, `is_ours`, it takes the block away first.
    /// Returns once that is done, unless the terminal is stuck.
    pub fn hide(&self, is_ours: bool) {
        let mut monitor = self.monitor();
        monitor.hide(!is_ours);
        self.news.notify_one();
        let is_busy = |monitor: &mut Monitor| {
            let is_shown = monitor.drawn.is_some() && !monitor.is_over;
            is_shown || self.is_printing.load(Ordering::Relaxed)
        };
        let _ = self.printed.wait_timeout_while(monitor, GIVE_WAY, is_busy);
    }

    /// Draws until playing is over. Returns whether everything was printed, and
    /// stops at once if something was not.
    pub fn draw(&self, output: &mut impl Write, size: impl Fn() -> Size) -> bool {
        let mut monitor = self.monitor();
        loop {
            let text = monitor.draw((self.now)(), size());
            let is_over = monitor.is_over;
            if let Some(text) = text {
                self.is_printing.store(true, Ordering::Relaxed);
                drop(monitor);
                let printed = output.write_all(text.as_bytes());
                let printed = printed.and_then(|()| output.flush());
                monitor = self.monitor();
                self.is_printing.store(false, Ordering::Relaxed);
                self.printed.notify_all();
                if printed.is_err() {
                    return false;
                }
            }
            if is_over {
                return true;
            }
            if monitor.is_over {
                continue;
            }
            let wait = monitor.wait((self.now)());
            let waited = self.news.wait_timeout(monitor, wait);
            monitor = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

#[cfg(test)]
mod tests;
