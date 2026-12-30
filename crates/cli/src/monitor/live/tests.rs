use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Instant;

use aion_engine::check::{InspectedPattern, InspectedSound, SoundSettings};
use aion_engine::diagnostic::Diagnostic;
use aion_engine::osc::{self, after};
use aion_engine::pattern::Params;
use aion_engine::play::{LOOKAHEAD, Reason, Reload};
use aion_engine::timeline::{Bar, Transport};

use super::super::tests::{ASCII, groove, start, synth};
use super::*;

const WIDE: Size = Size {
    width: 80,
    height: 24,
};

/// When the first bar of each test starts.
const START: u64 = 5000 << 32;

fn at(milliseconds: f64) -> u64 {
    after(START, Duration::from_secs_f64(milliseconds / 1000.0))
}

/// A terminal that understands what the player prints, and nothing else.
struct Screen {
    size: Size,
    /// All rows, with those that were scrolled away. Whether each goes on in the
    /// next one.
    rows: Vec<(String, bool)>,
    /// The first row that can be seen.
    top: usize,
    row: usize,
    column: usize,
}

impl Screen {
    fn new(size: Size, before: &[&str]) -> Self {
        let mut screen = Self {
            size,
            rows: vec![(String::new(), false)],
            top: 0,
            row: 0,
            column: 0,
        };
        for line in before {
            screen.print(&format!("{line}\r\n"));
        }
        screen
    }

    fn print(&mut self, text: &str) {
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            match c {
                '\r' => self.column = 0,
                '\n' => self.down(),
                '\x1b' => {
                    assert_eq!(chars.next(), Some('['));
                    let mut number = String::new();
                    let code = loop {
                        match chars.next().unwrap() {
                            digit @ '0'..='9' => number.push(digit),
                            code => break code,
                        }
                    };
                    match (code, number.as_str()) {
                        ('K', "") => self.cut(self.row),
                        ('J', "") => {
                            self.cut(self.row);
                            self.rows.truncate(self.row + 1);
                        }
                        ('A', rows) => {
                            let rows: usize = rows.parse().unwrap();
                            assert!(self.row - rows >= self.top, "above the screen");
                            self.row -= rows;
                        }
                        other => panic!("{other:?}"),
                    }
                }
                c => {
                    assert!(!c.is_control(), "{c:?}");
                    if self.column == self.size.width {
                        self.rows[self.row].1 = true;
                        self.down();
                        self.column = 0;
                    }
                    let row = &mut self.rows[self.row].0;
                    let mut cells: Vec<_> = row.chars().collect();
                    cells.resize(cells.len().max(self.column + 1), ' ');
                    cells[self.column] = c;
                    *row = cells.into_iter().collect();
                    self.column += 1;
                }
            }
        }
    }

    fn cut(&mut self, row: usize) {
        let kept = self.rows[row].0.chars().take(self.column).collect();
        self.rows[row] = (kept, false);
    }

    fn down(&mut self) {
        self.row += 1;
        if self.row == self.rows.len() {
            self.rows.push((String::new(), false));
        }
        self.top = self
            .top
            .max((self.row + 1).saturating_sub(self.size.height));
    }

    /// Wraps all lines anew, as most terminals do, and takes the cursor along.
    fn resize(&mut self, size: Size) {
        assert_eq!(self.column, 0, "the cursor rests at the start of a row");
        let mut rows = Vec::new();
        let mut line = String::new();
        let mut cursor = 0;
        for (index, (row, goes_on)) in std::mem::take(&mut self.rows).into_iter().enumerate() {
            if index == self.row {
                assert!(line.is_empty());
                cursor = rows.len();
            }
            line += &row;
            if !goes_on {
                let cells: Vec<_> = line.trim_end().chars().collect();
                let count = cells.len().div_ceil(size.width).max(1);
                for part in 0..count {
                    let cells = cells.iter().skip(part * size.width).take(size.width);
                    rows.push((cells.collect(), part + 1 < count));
                }
                line.clear();
            }
        }
        self.size = size;
        self.row = cursor;
        self.top = rows.len().saturating_sub(size.height).min(cursor);
        // What does not fit below the cursor is lost.
        rows.truncate(self.top + size.height);
        self.rows = rows;
    }

    /// All that was printed, as lines without the breaks of the terminal.
    fn text(&self) -> Vec<String> {
        let mut lines = vec![String::new()];
        for (row, goes_on) in &self.rows {
            lines.last_mut().unwrap().push_str(row);
            if !goes_on {
                lines.push(String::new());
            }
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    #[track_caller]
    fn assert_shows(&self, text: &str) {
        let lines = self.text();
        assert!(
            lines.iter().any(|line| line.contains(text)),
            "{text:?}: {lines:#?}"
        );
    }

    #[track_caller]
    fn assert_hides(&self, text: &str) {
        let lines = self.text();
        assert!(
            !lines.iter().any(|line| line.contains(text)),
            "{text:?}: {lines:#?}"
        );
    }

    /// The column of the caret, if there is one.
    fn caret(&self) -> Option<usize> {
        let lines = self.text();
        let caret = lines.iter().rfind(|line| line.trim() == "v")?;
        Some(caret.len() - 1)
    }
}

/// A player with a clock that the test sets.
struct Fake {
    monitor: Monitor,
    timeline: Timeline,
    screen: Screen,
    /// Nothing is shown of it until it is told to follow something.
    meter: Meter,
    /// In milliseconds from the first bar.
    now: f64,
    /// The size of each text that was printed.
    printed: Vec<usize>,
}

impl Fake {
    /// Audio runs, and nothing was sent so far.
    fn new(pattern: &InspectedPattern) -> Self {
        let (timeline, meter) = (Timeline::default(), Meter::default());
        let mut fake = Self {
            monitor: Monitor::new(timeline.clone(), *ASCII).with_levels(meter.clone()),
            timeline,
            meter,
            screen: Screen::new(WIDE, &["$ ls", "relay.js", "$ aion play relay.js"]),
            now: -100.0,
            printed: Vec::new(),
        };
        fake.timeline.vouch(at(0.0));
        fake.hear(Line::Start(Start {
            pattern: Some(pattern.clone()),
            ..start()
        }));
        fake
    }

    fn time(&self) -> u64 {
        if self.now < 0.0 {
            START - (after(0, Duration::from_secs_f64(-self.now / 1000.0)))
        } else {
            at(self.now)
        }
    }

    fn hear(&mut self, line: Line) {
        self.monitor.hear(line, self.time());
    }

    /// The level is reported for both channels.
    fn level(&self, level: f32) {
        self.meter.add([level; 2], self.time());
    }

    /// The strip and its label, without the time span.
    #[track_caller]
    fn strip(&self) -> String {
        let lines = self.screen.text();
        let strip = lines.iter().find_map(|line| line.strip_suffix(" s"));
        let strip = strip.unwrap_or_else(|| panic!("{lines:#?}"));
        strip[..30].to_owned()
    }

    /// Sends the bar that is heard from `milliseconds` on.
    fn bar(&mut self, pattern: &InspectedPattern, milliseconds: f64, bar: (u64, u32), rev: u64) {
        let sent = Bar {
            at: at(milliseconds),
            cycle: bar.0,
            bar: bar.1,
            revision: rev,
            pattern: Arc::new(pattern.clone()),
        };
        self.timeline.add(sent, self.time());
    }

    /// Goes to a time at which the player is well, and draws if that is due.
    fn go(&mut self, milliseconds: f64) -> bool {
        self.now = milliseconds;
        self.timeline.vouch(self.time());
        self.draw()
    }

    fn draw(&mut self) -> bool {
        let text = self.monitor.draw(self.time(), self.screen.size);
        if let Some(text) = &text {
            self.printed.push(text.len());
            self.screen.print(text);
        }
        text.is_some()
    }

    /// Lets the clock run as [`Desk`] does. Returns when each frame was made,
    /// and the column of its caret.
    fn run_until(&mut self, end: f64) -> Vec<(f64, usize)> {
        let mut frames = Vec::new();
        while self.now < end {
            self.timeline.vouch(self.time());
            if self.draw() {
                frames.push((self.now, self.screen.caret().unwrap()));
            }
            let wait = self.monitor.wait(self.time()).as_secs_f64() * 1000.0;
            // As precise as a clock is.
            self.now += wait.max(0.01);
        }
        frames
    }
}

/// Bars of two seconds, so each step takes 125 ms.
fn slow(swing: f64, steps: &str) -> InspectedPattern {
    InspectedPattern {
        bpm: 120.0,
        bars: 1,
        swing,
        seed: 0,
        tracks: vec![synth("kick", steps)],
    }
}

fn reload(change: Change) -> Line {
    Line::Reload(Reload {
        change,
        engines: Vec::new(),
        pattern: None,
    })
}

fn failure() -> Diagnostic {
    Diagnostic::error("Unknown step \"?\"\nuse x, - or .")
        .in_file("relay.js")
        .at_line(18)
}

/// The column of the caret for a step from 0.
fn column(step: usize) -> usize {
    10 + 2 * step + 2 * (step / 4)
}

#[test]
fn the_caret_moves_when_each_step_is_heard_straight_and_swung() {
    // Only one step of 16 has a hit.
    for swing in [50.0, 66.0] {
        let pattern = slow(swing, "x... .... .... ....");
        let mut fake = Fake::new(&pattern);
        fake.bar(&pattern, 0.0, (1, 1), 0);
        fake.bar(&pattern, 2000.0, (2, 1), 0);
        fake.now = 0.0;
        let frames = fake.run_until(2100.0);
        assert_eq!(frames.len(), 17, "{frames:?}");
        for (index, (time, caret)) in frames.into_iter().enumerate() {
            let late = if index % 2 == 1 {
                (swing - 50.0) / 50.0
            } else {
                0.0
            };
            let expected = (index as f64 + late) * 125.0;
            assert!((time - expected).abs() < 0.1, "{index}: {time}");
            assert_eq!(caret, column(index % 16), "{index}");
        }
        // The cycle wrapped.
        fake.screen.assert_shows("bar 1/1    loop 2");
        fake.screen.assert_hides("loop 1");
    }
}

#[test]
fn a_late_frame_shows_the_present_and_none_of_what_was_missed() {
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    fake.bar(&pattern, 0.0, (1, 1), 0);
    assert!(fake.go(0.0));
    // It printed for over a second. The next frame does not wait for a step.
    fake.now = 1130.0;
    fake.timeline.vouch(at(1130.0));
    assert_eq!(fake.monitor.wait(at(1130.0)), Duration::ZERO);
    assert!(fake.draw());
    assert_eq!(fake.screen.caret(), Some(column(9)));
    // And there is nothing else to catch up with.
    assert!(!fake.go(1130.1));
    assert!(!fake.go(1240.0));
    assert!(fake.go(1251.0));
    assert_eq!(fake.screen.caret(), Some(column(10)));
}

#[test]
fn after_sleep_the_caret_goes_on_from_where_playing_does() {
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    fake.bar(&pattern, 0.0, (1, 1), 0);
    fake.go(510.0);
    assert_eq!(fake.screen.caret(), Some(column(4)));
    // Awake before the player, which has not noticed yet.
    fake.now = 60_000.0;
    assert!(!fake.draw());
    assert_eq!(fake.screen.caret(), Some(column(4)));
    // The next hit is that on step 8, 100 ms from now.
    let by = Duration::from_millis(60_000 + 100 - 1000);
    fake.timeline.hold_up(by, at(60_000.0));
    fake.go(60_040.0);
    assert_eq!(fake.screen.caret(), Some(column(7)));
    fake.go(60_101.0);
    assert_eq!(fake.screen.caret(), Some(column(8)));
}

#[test]
fn there_are_at_most_30_frames_a_second_and_none_without_a_change() {
    // Steps of 15 ms.
    let fast = InspectedPattern {
        bpm: 1000.0,
        ..slow(50.0, "xxxx")
    };
    let mut fake = Fake::new(&fast);
    for bar in 0..5_u32 {
        fake.bar(&fast, f64::from(bar) * 240.0, (u64::from(bar) + 1, 1), 0);
    }
    fake.now = 0.0;
    let frames = fake.run_until(1000.0);
    assert!((25..=30).contains(&frames.len()), "{}", frames.len());
    for pair in frames.windows(2) {
        assert!(pair[1].0 - pair[0].0 > 33.3, "{pair:?}");
    }

    // Many lines in a moment make no more frames, and are not lost.
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    fake.bar(&pattern, 0.0, (1, 1), 0);
    assert!(fake.go(0.0));
    for index in 0..10 {
        fake.hear(Line::Warning(Diagnostic::warning(format!(
            "number {index}"
        ))));
        assert!(!fake.go(f64::from(index)));
    }
    assert!(fake.go(34.0));
    fake.screen.assert_shows("warning: number 0");
    fake.screen.assert_shows("warning: number 9");
    assert_eq!(fake.printed.len(), 2);
}

#[test]
fn a_parameter_shows_as_loaded_and_the_grid_goes_on() {
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    fake.bar(&pattern, 0.0, (1, 1), 0);
    fake.bar(&pattern, 2000.0, (2, 1), 0);
    fake.bar(&pattern, 4000.0, (3, 1), 0);
    fake.go(0.0);
    fake.hear(reload(Change::Parameter));
    fake.go(300.0);
    fake.screen.assert_shows("Reloaded");
    fake.screen.assert_hides("pending");
    fake.screen.assert_shows("01 kick   x . . .   x . . .");
    fake.go(1900.0);
    fake.screen.assert_shows("Reloaded");
    // Its end is a reason to draw, too.
    fake.run_until(2100.0);
    fake.screen.assert_hides("Reloaded");
}

#[test]
fn a_new_pattern_is_pending_until_it_is_heard() {
    let [old, first, second] = ["x...", "xx..", "xxx."].map(|steps| slow(50.0, steps));
    let row = |steps: &str| format!("01 kick   {steps}   {steps}");
    let mut fake = Fake::new(&old);
    fake.bar(&old, 0.0, (1, 1), 0);
    fake.go(0.0);

    // Two saves soon after each other: only the second one is ever sent.
    for time in [100.0, 200.0] {
        fake.timeline.wait(true);
        fake.hear(reload(Change::Structural));
        fake.go(time);
        fake.screen.assert_shows("Reload pending");
        fake.screen.assert_hides("Reloaded");
        fake.screen.assert_shows(&row("x . . ."));
    }
    fake.go(1900.0);
    fake.bar(&second, 2000.0, (1, 1), 1);
    // Sent, but not heard.
    fake.go(1999.0);
    fake.screen.assert_shows("Reload pending");
    fake.screen.assert_shows(&row("x . . ."));
    assert_eq!(fake.screen.caret(), Some(column(15)));
    fake.run_until(2050.0);
    fake.screen.assert_hides("pending");
    fake.screen.assert_shows("Reloaded");
    fake.screen.assert_shows(&row("x x x ."));

    // Undone before it was sent.
    fake.timeline.wait(true);
    fake.hear(reload(Change::Structural));
    fake.go(2500.0);
    fake.screen.assert_shows("Reload pending");
    fake.timeline.wait(false);
    fake.hear(reload(Change::None));
    fake.go(2600.0);
    fake.screen.assert_hides("pending");
    fake.screen.assert_shows(&row("x x x ."));

    // Another save after the next pattern was sent has to wait for its turn.
    fake.timeline.wait(true);
    fake.go(3900.0);
    fake.bar(&first, 4000.0, (1, 1), 2);
    fake.go(3950.0);
    fake.timeline.wait(true);
    fake.go(3990.0);
    fake.screen.assert_shows(&row("x x x ."));
    fake.go(4040.0);
    fake.screen.assert_shows(&row("x x . ."));
    fake.screen.assert_shows("Reload pending");
    fake.go(5900.0);
    fake.bar(&old, 6000.0, (1, 1), 3);
    fake.go(6000.0);
    fake.screen.assert_hides("pending");
    fake.screen.assert_shows(&row("x . . ."));
}

#[test]
fn a_pause_holds_the_last_step_until_the_next_is_due() {
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    fake.bar(&pattern, 0.0, (1, 1), 0);
    fake.go(0.0);
    let transport = Transport::new(fake.timeline.clone());
    transport.pause();
    fake.go(150.0);
    fake.screen.assert_shows("Pausing");
    assert_eq!(fake.screen.caret(), Some(column(1)));

    // A slow terminal missed the last step, which was a rest.
    let bar = Bar {
        at: at(0.0),
        cycle: 1,
        bar: 1,
        revision: 0,
        pattern: Arc::new(pattern),
    };
    fake.timeline.hold(bar.clone(), 3);
    fake.go(400.0);
    assert_eq!(fake.screen.caret(), Some(column(2)));
    fake.screen.assert_shows("Paused");
    assert_eq!(fake.monitor.wait(fake.time()), POLL);
    transport.resume();
    fake.go(800.0);
    fake.screen.assert_shows("Resuming");
    assert_eq!(fake.screen.caret(), Some(column(2)));
    fake.timeline.resume(
        Bar {
            at: at(525.0),
            ..bar
        },
        3,
        at(800.0),
    );
    fake.go(899.0);
    assert_eq!(fake.screen.caret(), Some(column(2)));
    fake.go(900.0);
    fake.screen.assert_shows("Playing");
    assert_eq!(fake.screen.caret(), Some(column(3)));
}

#[test]
fn a_pause_at_a_bar_line_keeps_the_bar_that_ended() {
    let pattern = groove();
    for (cycle, bar, previous) in [(2, 3, "bar 2/4    loop 2"), (3, 1, "bar 4/4    loop 2")] {
        let mut fake = Fake::new(&pattern);
        Transport::new(fake.timeline.clone()).pause();
        let next = Bar {
            at: at(1000.0),
            cycle,
            bar,
            revision: 0,
            pattern: Arc::new(pattern.clone()),
        };
        fake.timeline.hold(next.clone(), 0);
        fake.go(1000.0);
        fake.screen.assert_shows(previous);
        // The MIDI label in this pattern is one column longer.
        assert_eq!(fake.screen.caret(), Some(column(15) + 1));
        fake.screen.resize(Size {
            width: 45,
            height: 1,
        });
        fake.go(1200.0);
        fake.screen.assert_shows("step 16");
        fake.screen.resize(WIDE);
        Transport::new(fake.timeline.clone()).resume();
        let moved = Bar {
            at: at(1500.0),
            ..next
        };
        fake.timeline.resume(moved.clone(), 0, at(1400.0));
        fake.timeline.add(moved, at(1400.0));
        fake.go(1450.0);
        fake.screen.assert_shows(previous);
        assert_eq!(fake.screen.caret(), Some(column(15) + 1));
        fake.go(1500.0);
        fake.screen
            .assert_shows(&format!("bar {bar}/4    loop {cycle}"));
        assert_eq!(fake.screen.caret(), Some(column(0) + 1));
    }
}

#[test]
fn a_pause_keeps_the_last_step_and_a_new_grid_waits_for_its_first() {
    let [old, new] = ["x...", "xx.."].map(|steps| slow(50.0, steps));
    let bar = |pattern: &InspectedPattern, milliseconds: f64, revision: u64| Bar {
        at: at(milliseconds),
        cycle: 1,
        bar: 1,
        revision,
        pattern: Arc::new(pattern.clone()),
    };
    let mut fake = Fake::new(&old);
    fake.bar(&old, 0.0, (1, 1), 0);
    fake.go(260.0);
    fake.screen.assert_shows("Playing");
    let transport = Transport::new(fake.timeline.clone());
    transport.pause();
    fake.timeline.hold(bar(&old, 0.0, 0), 3);
    fake.go(400.0);
    fake.screen.assert_shows("Paused");
    assert_eq!(fake.screen.caret(), Some(column(2)));
    assert!(!fake.go(3000.0));

    // It was not heard, so it does not count as loaded.
    fake.timeline.wait(true);
    fake.timeline.hold(bar(&new, 0.0, 1), 0);
    fake.hear(reload(Change::Structural));
    fake.go(3100.0);
    fake.screen
        .assert_shows("Reload pending  starts at bar 1 on resume");
    fake.screen.assert_shows("01 kick   x x . .   x x . .");
    fake.screen.assert_hides("Reloaded");
    assert_eq!(fake.screen.caret(), None);

    transport.resume();
    fake.timeline.resume(bar(&new, 5000.0, 1), 0, at(4900.0));
    fake.bar(&new, 5000.0, (1, 1), 1);
    fake.go(4950.0);
    fake.screen.assert_shows("Resuming");
    assert_eq!(fake.screen.caret(), None);
    fake.go(5001.0);
    assert_eq!(fake.screen.caret(), Some(column(0)));
    fake.screen.assert_shows("Playing");
    fake.screen.assert_shows("Reloaded");
    fake.screen.assert_hides("pending");
}

/// The last line names what was heard last, not what would have come next.
#[test]
fn stopping_while_paused_names_the_bar_that_was_played() {
    let [old, new] = ["x...", "xx.."].map(|steps| slow(50.0, steps));
    let bar = |pattern: &InspectedPattern, start: f64, cycle: u64, revision: u64| Bar {
        at: at(start),
        cycle,
        bar: 1,
        revision,
        pattern: Arc::new(pattern.clone()),
    };
    let stopped = |fake: &mut Fake, time: f64| {
        fake.hear(Line::Stop {
            reason: Reason::Interrupted,
        });
        fake.go(time);
        fake.screen.text().last().unwrap().clone()
    };
    let paused = |held: Bar| {
        let mut fake = Fake::new(&old);
        fake.bar(&old, 4000.0, (3, 1), 0);
        fake.go(5900.0);
        Transport::new(fake.timeline.clone()).pause();
        fake.timeline.hold(held, 0);
        fake.go(6010.0);
        fake.screen.assert_shows("Paused");
        fake
    };
    // The bar after it, and a pattern that waits.
    for held in [bar(&old, 6000.0, 4, 0), bar(&new, 6000.0, 1, 1)] {
        let mut fake = paused(held.clone());
        assert_eq!(
            stopped(&mut fake, 7000.0),
            "stopped relay.js in loop 3, bar 1"
        );

        // Playing goes on, but nothing is heard yet.
        let mut fake = paused(held.clone());
        let moved = Bar {
            at: at(8000.0),
            ..held
        };
        Transport::new(fake.timeline.clone()).resume();
        fake.timeline.resume(moved.clone(), 0, at(7900.0));
        fake.timeline.add(moved, at(7900.0));
        fake.go(7950.0);
        fake.screen.assert_shows("Resuming");
        fake.screen.assert_hides("Reloaded");
        assert_eq!(
            stopped(&mut fake, 7960.0),
            "stopped relay.js in loop 3, bar 1"
        );
    }

    // Paused before anything was heard.
    let mut fake = Fake::new(&old);
    fake.timeline.hold(bar(&old, 0.0, 1, 0), 0);
    fake.go(10.0);
    assert_eq!(fake.screen.caret(), None);
    assert_eq!(stopped(&mut fake, 20.0), "stopped relay.js");
}

#[test]
fn a_failure_stays_until_the_recovery_and_is_printed_in_full_once() {
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    fake.bar(&pattern, 0.0, (1, 1), 0);
    fake.go(0.0);
    fake.timeline.fail(Some(failure()));
    fake.hear(Line::Error {
        code: "js_failed",
        message: "could not evaluate relay.js; what played before goes on".to_owned(),
        diagnostics: vec![failure(), Diagnostic::warning("a\ttab \x1b[2J and more")],
    });
    fake.hear(Line::Warning(Diagnostic::warning("a cable is loose")));
    for time in [300.0, 600.0, 900.0] {
        assert!(fake.go(time));
        let expected = [
            "$ ls",
            "relay.js",
            "$ aion play relay.js",
            "Audio  default output  digitakt (mono)",
            "relay.js:18: error: Unknown step \"?\"",
            "use x, - or .",
            "warning: a    tab ?[2J and more",
            "aion: could not evaluate relay.js; what played before goes on",
            "warning: a cable is loose",
            "relay.js    120 BPM    swing 50%    bar 1/1    loop 1",
        ];
        let text = fake.screen.text();
        assert_eq!(text[..expected.len()], expected);
        assert_eq!(
            text.last().unwrap(),
            "relay.js:18  Unknown step \"?\"  -  Playing last valid pattern"
        );
        assert!(text.contains(&"01 kick   x . . .   x . . .   x . . .   x . . .".to_owned()));
    }
    // Something else is loaded, but this is as broken as before.
    fake.hear(reload(Change::Engine));
    fake.go(1200.0);
    fake.screen.assert_shows("Playing last valid pattern");
    fake.timeline.fail(None);
    fake.hear(reload(Change::None));
    fake.go(1500.0);
    fake.screen.assert_hides("last valid pattern");
    assert_eq!(fake.screen.text().last().unwrap(), "Reloaded");
}

#[test]
fn clipping_in_every_bar_scrolls_nothing_and_is_summed_up() {
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    let bar = |fake: &mut Fake, cycle: u64| {
        let start = (cycle - 1) as f64 * 2000.0;
        fake.bar(&pattern, start, (cycle, 1), 0);
        fake.go(start);
        fake.hear(Line::Bar { cycle, bar: 1 });
        start
    };
    let mut rows = 0;
    for cycle in 1..=50 {
        let start = bar(&mut fake, cycle);
        // It does not flicker from one bar to the next.
        fake.go(start + 50.0);
        assert_eq!(cycle > 1, fake.screen.text().join("").contains("Clipping"));
        let over_db = if cycle == 7 { 6.0 } else { 3.0 };
        fake.hear(Line::Clip { over_db });
        fake.go(start + 500.0);
        fake.screen
            .assert_shows(&format!("Clipping  {over_db:.1} dB too loud"));
        if cycle == 1 {
            rows = fake.screen.rows.len();
        }
        assert_eq!(fake.screen.rows.len(), rows);
    }
    let start = bar(&mut fake, 51);
    fake.go(start + 500.0);
    fake.screen.assert_shows("Clipping");
    let start = bar(&mut fake, 52);
    fake.go(start + 500.0);
    fake.screen.assert_hides("Clipping");
    fake.hear(Line::Stop {
        reason: Reason::Interrupted,
    });
    fake.go(start + 510.0);
    assert_eq!(
        fake.screen.text()[4..],
        ["stopped relay.js in loop 52, bar 1; clipped in 50 bars, up to 6.0 dB too loud"]
    );
}

/// Many cycles with resizes in between, in a terminal that wraps lines anew.
#[test]
fn resizing_and_stopping_leave_the_scrollback_alone() {
    let pattern = groove();
    let long = "a line of the shell that is longer than any of the terminals here, ".repeat(3);
    let before: Vec<String> = (0..40).map(|index| format!("{index} {long}")).collect();
    let before: Vec<_> = before.iter().map(|line| line.trim_end()).collect();
    let mut fake = Fake::new(&pattern);
    fake.screen = Screen::new(WIDE, &before);
    let sizes = [
        (80, 24),
        (48, 12),
        (30, 24),
        (120, 7),
        (33, 9),
        (200, 60),
        (80, 5),
        (20, 3),
        (80, 24),
    ];
    let seconds = 16.0 * 15.0 / pattern.bpm;
    for index in 0..200_u32 {
        let start = f64::from(index) * seconds * 1000.0;
        let bar = (u64::from(index / 4) + 1, index % 4 + 1);
        fake.bar(&pattern, start, bar, 0);
        fake.go(start);
        if index % 5 == 4 {
            let (width, height) = sizes[index as usize / 5 % sizes.len()];
            fake.screen.resize(Size { width, height });
        }
        fake.go(start + 700.0);
        let text = fake.screen.text();
        assert_eq!(text[..40], before, "bar {index}");
        assert_eq!(text[40], "Audio  default output  digitakt (mono)");
        // Only one block, and all of it.
        let lines = frame_now(&fake);
        assert_eq!(text[41..], lines, "bar {index} at {:?}", fake.screen.size);
    }
    // Ctrl-C right after a resize, and the terminal echoed it.
    fake.screen.resize(Size {
        width: 40,
        height: 10,
    });
    fake.screen.print("^C");
    fake.hear(Line::Stop {
        reason: Reason::Interrupted,
    });
    assert!(fake.draw());
    let text = fake.screen.text();
    assert_eq!(text[..40], before);
    assert_eq!(text[41..], ["stopped relay.js in loop 50, bar 4"]);
    // The next prompt goes below it.
    assert_eq!(fake.screen.column, 0);
    assert_eq!(fake.screen.row + 1, fake.screen.rows.len());
}

fn frame_now(fake: &Fake) -> Vec<String> {
    let moment = fake.timeline.look(fake.time());
    fake.monitor.lines(&moment, fake.time(), fake.screen.size)
}

#[test]
fn a_block_that_gets_shorter_leaves_nothing_behind_and_nothing_else_changes() {
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    fake.bar(&pattern, 0.0, (1, 1), 0);
    fake.go(0.0);
    let rows = fake.screen.text().len();
    // Something below the block that is not its own.
    fake.screen.rows.push((String::new(), false));
    fake.screen.rows.push(("not ours".to_owned(), false));
    fake.timeline.wait(true);
    fake.go(130.0);
    fake.screen.assert_shows("Reload pending");
    fake.timeline.wait(false);
    fake.go(260.0);
    let text = fake.screen.text();
    assert_eq!(text[rows - 1], "Playing   Ctrl-C stop");
    assert_eq!(text[rows..], ["", "not ours"]);
    fake.hear(Line::Stop {
        reason: Reason::Interrupted,
    });
    fake.go(300.0);
    fake.screen.assert_shows("not ours");
    fake.screen.assert_hides("Playing");
}

/// Whenever it is pressed, and whatever the player does meanwhile.
#[test]
fn space_shows_within_50_ms_what_was_asked_for() {
    // Steps of 125 ms, of 21 ms, and of 5 s.
    for bpm in [120.0, 700.0, 3.0] {
        let pattern = InspectedPattern {
            bpm,
            ..slow(50.0, "x...")
        };
        let held = Bar {
            at: at(0.0),
            cycle: 1,
            bar: 1,
            revision: 0,
            pattern: Arc::new(pattern.clone()),
        };
        // From the frame before it.
        for delay in [0.0, 0.1, 5.0, 20.0, 33.0, 34.0, 60.0, 99.0] {
            let mut fake = Fake::new(&pattern);
            let transport = Transport::new(fake.timeline.clone());
            fake.monitor.show(Some(transport));
            fake.bar(&pattern, 0.0, (1, 1), 0);
            fake.go(0.0);
            fake.screen
                .assert_shows("Playing   Space pause    Ctrl-C stop");

            // As [`Desk`] does it, which looks again when a key was pressed.
            let wait = |fake: &Fake| fake.monitor.wait(fake.time()).as_secs_f64() * 1000.0;
            let see = |fake: &mut Fake, shown: &str| {
                let since = fake.now;
                loop {
                    fake.go(fake.now);
                    let late = fake.now - since;
                    assert!(late <= 50.0, "{shown:?} after {late} ms at {bpm} BPM");
                    if fake.screen.text().iter().any(|line| line == shown) {
                        break;
                    }
                    fake.now += wait(fake).max(0.01);
                }
            };
            let go_on = |fake: &mut Fake, milliseconds: f64| {
                let end = fake.now + milliseconds;
                while fake.now < end {
                    fake.go(fake.now);
                    fake.now = (fake.now + wait(fake).max(0.01)).min(end);
                }
            };
            let press = |fake: &mut Fake, shown: &str| {
                go_on(fake, delay);
                fake.monitor.press_space();
                see(fake, shown);
            };

            press(&mut fake, "Pausing   Space resume    Ctrl-C stop");
            // Taken back, and asked for again.
            press(&mut fake, "Playing   Space pause    Ctrl-C stop");
            press(&mut fake, "Pausing   Space resume    Ctrl-C stop");
            // However long the player takes, it is not paused before it says so.
            go_on(&mut fake, 500.0);
            fake.screen
                .assert_shows("Pausing   Space resume    Ctrl-C stop");
            fake.timeline.hold(held.clone(), 3);
            go_on(&mut fake, 0.1);
            see(&mut fake, "Paused    Space resume    Ctrl-C stop");
            // Nor does it play before that.
            go_on(&mut fake, 3000.0);
            press(&mut fake, "Resuming  Space pause    Ctrl-C stop");
            press(&mut fake, "Paused    Space resume    Ctrl-C stop");
            press(&mut fake, "Resuming  Space pause    Ctrl-C stop");
            go_on(&mut fake, 500.0);
            fake.screen
                .assert_shows("Resuming  Space pause    Ctrl-C stop");
            let time = fake.time();
            let mut resumed = held.clone();
            resumed.at = aion_engine::osc::earlier(time, between(held.at, held.time_of(3)));
            fake.timeline.resume(resumed, 3, time);
            see(&mut fake, "Playing   Space pause    Ctrl-C stop");
        }
    }
}

#[test]
fn space_does_nothing_where_it_is_not_offered() {
    let pattern = groove();
    let mut fake = Fake::new(&pattern);
    let press = |fake: &mut Fake| {
        fake.monitor.press_space();
        fake.timeline.look(at(0.0)).pause_wanted
    };
    fake.bar(&pattern, 0.0, (1, 1), 0);
    fake.go(0.0);
    fake.screen.assert_shows("Playing   Ctrl-C stop");
    assert!(!press(&mut fake));
    let keys = || Some(Transport::new(fake.timeline.clone()));
    let (keys, again) = (keys(), keys());
    fake.monitor.show(keys);
    fake.monitor.hide(false);
    assert!(!press(&mut fake));
    fake.monitor.show(again);
    fake.go(40.0);
    fake.screen
        .assert_shows("Playing   Space pause    Ctrl-C stop");
    assert!(press(&mut fake));
    assert!(!press(&mut fake));
    // Before audio runs, and after the end.
    fake.monitor.start = None;
    assert!(!press(&mut fake));
    fake.monitor.start = Some(start());
    fake.hear(Line::Stop {
        reason: Reason::Interrupted,
    });
    assert!(!press(&mut fake));
}

#[test]
fn while_another_program_has_the_terminal_nothing_is_printed() {
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    fake.bar(&pattern, 0.0, (1, 1), 0);
    fake.bar(&pattern, 2000.0, (2, 1), 0);
    fake.go(0.0);
    let before = fake.screen.text()[..4].to_vec();

    // Suspended. It does not wait for the next frame.
    fake.monitor.hide(false);
    assert_eq!(fake.monitor.wait(at(1.0)), Duration::ZERO);
    assert!(fake.go(1.0));
    assert_eq!(fake.screen.text(), before);
    fake.screen.print("$ ls\r\nrelay.js\r\n$ fg\r\n");
    let mut shell = fake.screen.text();
    fake.hear(Line::Warning(Diagnostic::warning("first")));
    assert!(!fake.go(300.0));
    // And it does not keep looking.
    assert_eq!(fake.monitor.wait(at(300.0)), POLL);

    // What was told meanwhile comes once it is back.
    fake.monitor.show(None);
    assert!(fake.go(510.0));
    shell.push("warning: first".to_owned());
    let text = fake.screen.text();
    assert_eq!(text[..shell.len()], shell);
    assert_eq!(text[shell.len()..], frame_now(&fake));

    // Stopped without a warning, so the block stays where it is.
    fake.monitor.hide(true);
    assert!(!fake.go(600.0));
    let mut shell = fake.screen.text();
    fake.screen.print(&"\r\n".repeat(frame_now(&fake).len()));
    fake.screen.print("$ fg\r\n");
    shell.push("$ fg".to_owned());
    fake.monitor.show(None);
    assert!(fake.go(700.0));
    let text = fake.screen.text();
    assert_eq!(text[..shell.len()], shell);
    assert_eq!(text[shell.len()..], frame_now(&fake));

    // The same place, but nobody knows what is there now.
    fake.monitor.show(None);
    assert!(fake.go(740.0));
    assert_eq!(fake.screen.text(), text);

    // The end is told in any case.
    fake.monitor.hide(false);
    fake.go(900.0);
    fake.hear(Line::Stop {
        reason: Reason::Interrupted,
    });
    assert!(fake.go(901.0));
    shell.push("stopped relay.js in loop 1, bar 1".to_owned());
    assert_eq!(fake.screen.text(), shell);
}

/// Whoever hides the block hands the terminal over next.
#[test]
fn hiding_waits_until_the_block_is_gone_unless_the_terminal_is_stuck() {
    let pattern = slow(50.0, "x...");
    for is_stuck in [false, true] {
        let desk = Desk::new(Monitor::new(Timeline::default(), *ASCII), osc::now);
        let (sender, lines) = mpsc::channel();
        let (go_on, gate) = mpsc::channel::<()>();
        let began = Arc::new(AtomicBool::new(false));
        let writes = Arc::new(Mutex::new(Vec::new()));
        let mut terminal = Stalled {
            is_stuck: began.clone(),
            go_on: gate,
            writes: writes.clone(),
        };
        // The terminal takes everything as soon as this is gone.
        let go_on = is_stuck.then_some(go_on);
        std::thread::scope(|scope| {
            scope.spawn(|| desk.listen(lines));
            scope.spawn(|| desk.draw(&mut terminal, || WIDE));
            sender
                .send(Line::Start(Start {
                    pattern: Some(pattern.clone()),
                    ..start()
                }))
                .unwrap();
            while !began.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let asked = Instant::now();
            desk.hide(true);
            if is_stuck {
                assert!(asked.elapsed() >= GIVE_WAY);
                assert!(writes.lock().unwrap().is_empty());
            } else {
                assert!(asked.elapsed() < GIVE_WAY);
                let writes = writes.lock().unwrap();
                assert!(!writes.last().unwrap().contains("BPM"), "{writes:?}");
            }
            assert!(asked.elapsed() < 5 * GIVE_WAY);
            drop((go_on, sender));
        });
    }
}

#[test]
fn a_playback_that_never_started_only_says_why() {
    let mut fake = Fake::new(&groove());
    fake.monitor = Monitor::new(fake.timeline.clone(), *ASCII);
    assert!(!fake.go(0.0));
    fake.hear(Line::Error {
        code: "audio_device_not_found",
        message: "there is no such device".to_owned(),
        diagnostics: Vec::new(),
    });
    fake.hear(Line::Stop {
        reason: Reason::Failed,
    });
    fake.go(10.0);
    let text = fake.screen.text();
    assert_eq!(text[3..], ["aion: there is no such device", "stopped"]);
}

/// Stands for a terminal that takes nothing until it is told to go on.
struct Stalled {
    is_stuck: Arc<AtomicBool>,
    go_on: mpsc::Receiver<()>,
    writes: Arc<Mutex<Vec<String>>>,
}

impl Write for Stalled {
    fn write(&mut self, text: &[u8]) -> std::io::Result<usize> {
        self.is_stuck.store(true, Ordering::SeqCst);
        // An error once the other end is gone, so that it goes on for good.
        let _ = self.go_on.recv();
        let text = String::from_utf8(text.to_vec()).unwrap();
        self.writes.lock().unwrap().push(text.clone());
        Ok(text.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_stalled_terminal_holds_up_nothing_and_no_frames_pile_up() {
    // Steps of 15 ms on all of 12 tracks.
    let dense = InspectedPattern {
        bpm: 1000.0,
        tracks: vec![synth("kick", "xxxx"); 12],
        ..slow(50.0, "x")
    };
    let timeline = Timeline::default();
    let desk = Desk::new(Monitor::new(timeline.clone(), *ASCII), osc::now);
    let (sender, lines) = mpsc::channel();
    let is_stuck = Arc::new(AtomicBool::new(false));
    let (go_on, gate) = mpsc::channel();
    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut terminal = Stalled {
        is_stuck: is_stuck.clone(),
        go_on: gate,
        writes: writes.clone(),
    };
    std::thread::scope(|scope| {
        scope.spawn(|| desk.listen(lines));
        let drawing = scope.spawn(|| desk.draw(&mut terminal, || WIDE));
        sender
            .send(Line::Start(Start {
                pattern: Some(dense.clone()),
                ..start()
            }))
            .unwrap();
        let began = Instant::now();
        while !is_stuck.load(Ordering::SeqCst) {
            assert!(began.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
        }

        // The player's part: five hours of bars, with a warning in each.
        let pattern = Arc::new(dense.clone());
        let mut slowest = Duration::ZERO;
        let start = osc::now();
        const BARS: u64 = 75_000;
        for index in 0..BARS {
            let sent = Instant::now();
            let bar = Bar {
                at: start,
                cycle: index + 1,
                bar: 1,
                revision: 0,
                pattern: pattern.clone(),
            };
            timeline.add(bar, osc::now());
            sender
                .send(Line::Bar {
                    cycle: index + 1,
                    bar: 1,
                })
                .unwrap();
            let warning = Diagnostic::warning(format!("number {index}"));
            sender.send(Line::Warning(warning)).unwrap();
            slowest = slowest.max(sent.elapsed());
        }
        assert!(slowest < LOOKAHEAD, "{slowest:?}");
        // All of the lines were taken in, although nothing was printed.
        let count = || {
            let monitor = desk.monitor();
            (monitor.messages.len(), monitor.left_out)
        };
        while count().0 + count().1 < BARS as usize {
            assert!(began.elapsed() < Duration::from_secs(60), "{:?}", count());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(count().0, MAX_MESSAGES);
        assert!(writes.lock().unwrap().is_empty());

        sender
            .send(Line::Stop {
                reason: Reason::Interrupted,
            })
            .unwrap();
        drop(sender);
        while !desk.monitor().is_over {
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(go_on);
        assert!(drawing.join().unwrap());
    });
    let writes = writes.lock().unwrap();
    // The frame that was stuck, and the end.
    assert_eq!(writes.len(), 2, "{}", writes.len());
    let last = &writes[1];
    assert_eq!(last.matches("warning: number").count(), MAX_MESSAGES);
    assert!(last.contains("(74900 more messages while the terminal was too slow)"));
    assert!(last.ends_with("stopped relay.js in loop 75000, bar 1\r\n"));
    assert!(last.len() < 10_000, "{}", last.len());
}

#[test]
fn the_mix_moves_with_the_clock_and_a_pause_freezes_it() {
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    fake.bar(&pattern, 0.0, (1, 1), 0);
    fake.bar(&pattern, 2000.0, (2, 1), 0);
    fake.meter.follow(at(0.0));
    let blank = |label: &str| format!("{label:<10}{}", " ".repeat(20));
    fake.go(0.0);
    assert_eq!(fake.strip(), blank("Mix"));

    // A loud report among silent ones. It is the 20th.
    for index in 0..40 {
        fake.now = f64::from(index) * 50.0 + 1.0;
        fake.level(if index == 19 { 0.5 } else { 0.0 });
        // As [`Desk`] does it, which nobody wakes for a level.
        let end = fake.now + 49.0;
        fake.run_until(end);
        let strip = fake.strip();
        let shown = strip.find('#').map(|at| at - 10);
        // Two columns share a cell, and the newest is on the right.
        let expected = (index >= 19).then(|| (39 - (index as usize - 19)) / 2);
        assert_eq!(shown, expected, "{index}: {strip:?}");
        assert_eq!(strip.matches('#').count(), usize::from(index >= 19));
    }
    // Every report makes a frame at most, and so does every step.
    assert!(fake.printed.len() <= 40 + 16 + 1, "{}", fake.printed.len());

    let transport = Transport::new(fake.timeline.clone());
    transport.pause();
    fake.go(2040.0);
    fake.screen.assert_shows("Pausing");
    let held = Bar {
        at: at(2000.0),
        cycle: 2,
        bar: 1,
        revision: 0,
        pattern: Arc::new(pattern.clone()),
    };
    fake.meter.hold(at(2050.0));
    fake.timeline.hold(held.clone(), 1);
    fake.go(2080.0);
    fake.screen.assert_shows("Paused");
    let frozen = fake.strip();
    assert!(frozen.contains('#'));
    // However long it takes, and whatever is still reported.
    let frames = fake.printed.len();
    for index in 0..100 {
        fake.now = 2100.0 + f64::from(index) * 50.0;
        fake.level(0.9);
        fake.run_until(fake.now + 50.0);
    }
    assert_eq!(fake.printed.len(), frames);
    assert_eq!(fake.strip(), frozen);
    // It does not keep looking for more either.
    assert_eq!(fake.monitor.wait(fake.time()), POLL);

    // Another size is a reason to draw, but not to go on.
    for (width, is_shown) in [(33, false), (60, true)] {
        fake.screen.resize(Size { width, height: 24 });
        assert!(fake.go(fake.now + 50.0));
        let text = fake.screen.text();
        assert_eq!(text.iter().any(|line| line.starts_with("Mix ")), is_shown);
    }
    assert_eq!(fake.strip(), frozen);

    transport.resume();
    fake.meter.follow(at(fake.now + 50.0));
    let time = fake.time();
    fake.timeline.resume(
        Bar {
            at: at(fake.now),
            ..held
        },
        1,
        time,
    );
    fake.go(fake.now + 40.0);
    fake.screen.assert_shows("Resuming");
    assert_eq!(fake.strip(), blank("Mix"));
    fake.now += 85.0;
    fake.level(0.5);
    fake.go(fake.now);
    fake.screen.assert_shows("Playing");
    assert_eq!(fake.strip(), format!("{}#", &blank("Mix")[..29]));
}

#[test]
fn missing_levels_leave_a_hole_that_moves_on() {
    let pattern = slow(50.0, "x...");
    let mut fake = Fake::new(&pattern);
    fake.bar(&pattern, 0.0, (1, 1), 0);
    fake.meter.follow(at(0.0));
    for index in 0..10 {
        fake.now = f64::from(index) * 50.0;
        fake.level(0.5);
    }
    fake.go(460.0);
    assert!(fake.strip().ends_with(" #####"), "{:?}", fake.strip());
    // No more of them come, but time goes on.
    fake.run_until(850.0);
    fake.go(900.0);
    assert!(fake.strip().ends_with(" #####    "), "{:?}", fake.strip());
    fake.level(0.5);
    fake.go(940.0);
    assert!(fake.strip().ends_with("######   #"), "{:?}", fake.strip());
}

fn sound(freq: f64) -> Line {
    Line::Sound(InspectedSound {
        name: "low".to_owned(),
        settings: SoundSettings {
            engine: "tone".to_owned(),
            params: Params::from([("freq".to_owned(), freq)]),
            duration: None,
            seed: 7,
            vary: false,
        },
    })
}

#[test]
fn a_sound_leaves_its_trace_until_the_next_one_starts() {
    let mut fake = Fake::new(&slow(50.0, ""));
    fake.hear(Line::Start(Start {
        silent: true,
        sounds: Some(vec!["low".to_owned()]),
        ..start()
    }));
    fake.go(0.0);
    let play = |fake: &mut Fake, start: f64, freq: f64, levels: &[f32]| {
        fake.now = start;
        fake.meter.trace("low", at(start));
        fake.now += 15.0;
        fake.hear(sound(freq));
        for level in levels {
            fake.level(*level);
            let end = fake.now + 50.0;
            while fake.now < end {
                fake.go(fake.now);
                fake.now += fake.monitor.wait(fake.time()).as_secs_f64() * 1000.0 + 0.01;
            }
        }
        fake.screen.assert_shows("Playing   Muted    Ctrl-C stop");
        fake.meter.hold(fake.time());
        let later = fake.now + 40.0;
        fake.go(later);
    };
    play(&mut fake, 100.0, 50.0, &[0.5, 0.1, 0.01, 0.0]);
    let expected = [
        "$ ls",
        "relay.js",
        "$ aion play relay.js",
        "Audio, muted  default output  digitakt (mono)",
        "low: tone { freq: 50 }, seed 7",
        "low       #:                     2 s",
        "Ended     Muted    Ctrl-C stop",
    ];
    assert_eq!(fake.screen.text(), expected);
    // It stays without another frame.
    let frames = fake.printed.len();
    fake.go(60_000.0);
    assert_eq!(fake.printed.len(), frames);
    assert_eq!(fake.monitor.wait(fake.time()), POLL);

    // A save that cannot be used changes nothing about it.
    fake.timeline.fail(Some(failure()));
    fake.hear(Line::Error {
        code: "js_failed",
        message: "could not evaluate relay.js; what played before goes on".to_owned(),
        diagnostics: vec![failure()],
    });
    fake.go(61_000.0);
    let text = fake.screen.text();
    assert_eq!(text[text.len() - 3..][..2], expected[5..]);
    assert_eq!(
        text.last().unwrap(),
        "relay.js:18  Unknown step \"?\"  -  Keeping last valid sound"
    );

    // The next one replaces it, and its clipping is told in words.
    fake.timeline.fail(None);
    fake.hear(reload(Change::Structural));
    play(&mut fake, 62_000.0, 70.0, &[0.8, 0.8, 0.8]);
    fake.hear(Line::Clip { over_db: 3.0 });
    fake.go(fake.now + 40.0);
    let text = fake.screen.text();
    let block = text.iter().position(|line| line.contains("freq: 70"));
    let expected = [
        "low: tone { freq: 70 }, seed 7",
        "low       ##                     2 s",
        "Ended     Muted    Ctrl-C stop",
        "Clipping  3.0 dB too loud, lower amp",
        "Reloaded",
    ];
    assert_eq!(text[block.unwrap()..], expected);
    assert_eq!(text.iter().filter(|line| line.ends_with("2 s")).count(), 1);
    play(&mut fake, 70_000.0, 70.0, &[0.1]);
    fake.screen.assert_hides("Clipping");

    // A batch, which a save can make of it, has no trace.
    fake.meter.clear();
    fake.go(71_000.0);
    fake.screen.assert_hides(" 2 s");
    fake.screen.assert_hides("Ended");
    fake.hear(Line::Stop {
        reason: Reason::Interrupted,
    });
    fake.go(72_000.0);
    assert_eq!(
        fake.screen.text().last().unwrap(),
        "stopped relay.js; clipped in 1 sound, up to 3.0 dB too loud"
    );
}

/// The levels of ten hours, while the terminal takes nothing.
#[test]
fn a_stalled_terminal_piles_up_no_levels() {
    let pattern = slow(50.0, "x...");
    let (timeline, meter) = (Timeline::default(), Meter::default());
    let monitor = Monitor::new(timeline, *ASCII).with_levels(meter.clone());
    let desk = Desk::new(monitor, osc::now);
    let (sender, lines) = mpsc::channel();
    let is_stuck = Arc::new(AtomicBool::new(false));
    let (go_on, gate) = mpsc::channel();
    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut terminal = Stalled {
        is_stuck: is_stuck.clone(),
        go_on: gate,
        writes: writes.clone(),
    };
    std::thread::scope(|scope| {
        scope.spawn(|| desk.listen(lines));
        scope.spawn(|| desk.draw(&mut terminal, || WIDE));
        meter.follow(osc::now());
        sender
            .send(Line::Start(Start {
                pattern: Some(pattern.clone()),
                ..start()
            }))
            .unwrap();
        let began = Instant::now();
        while !is_stuck.load(Ordering::SeqCst) {
            assert!(began.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
        }
        // The player's part, which waits for nobody.
        let mut slowest = Duration::ZERO;
        for _ in 0..720_000 {
            let sent = Instant::now();
            meter.add([0.5; 2], osc::now());
            slowest = slowest.max(sent.elapsed());
        }
        assert!(slowest < LOOKAHEAD, "{slowest:?}");
        assert_eq!(meter.look(osc::now()).unwrap().levels.len(), 40);
        assert!(writes.lock().unwrap().is_empty());
        // The terminal goes on, and shows how it is now.
        go_on.send(()).unwrap();
        go_on.send(()).unwrap();
        while writes.lock().unwrap().len() < 2 {
            assert!(began.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(1));
        }
        drop((go_on, sender));
    });
    let writes = writes.lock().unwrap();
    assert!(!writes[0].contains('#'), "{writes:?}");
    assert!(writes[1].contains(&"#".repeat(10)), "{writes:?}");
    assert!(writes.iter().all(|text| text.len() < 1000));
}

#[test]
fn it_ends_when_the_terminal_is_gone() {
    struct Gone;
    impl Write for Gone {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut monitor = Monitor::new(Timeline::default(), *ASCII);
    monitor.hear(Line::Start(start()), osc::now());
    assert!(!Desk::new(monitor, osc::now).draw(&mut Gone, || WIDE));
}
