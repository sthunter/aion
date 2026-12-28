//! The recent levels of what plays, for whoever shows them while it plays.
//!
//! The safety bus measures what is left of the mix after its limiter and before
//! silent mode mutes it, and reports that every 50 ms, see
//! [`crate::live::Levels`]. A [`Meter`] keeps the last two seconds of a pattern,
//! or all of one sound from its start on. Both are the same row of columns, one
//! for each report. It never holds more than [`COLUMNS`] of them: a longer sound
//! gets fewer and wider ones.
//!
//! This is a coarse envelope. It cannot show single cycles of a wave, or what
//! happens within one report. Reading it takes nothing away, and nobody has to
//! read it. It is no output format, unlike the lines of [`crate::play`].
//!
//! All times are OSC times, see [`crate::osc`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::osc::{after, between};

/// The time between two reports.
pub const INTERVAL: Duration = Duration::from_millis(50);

/// The most columns there can be: two seconds of reports.
pub const COLUMNS: usize = 40;

/// How late a report can be before one counts as missing. `scsynth` works out
/// several blocks at once, so reports do not come evenly.
const TOLERANCE: Duration = Duration::from_millis(75);

/// The most reports that count as missing at once, which is almost an hour.
const MAX_MISSING: u32 = 1 << 16;

/// What a [`Meter`] shows at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    /// The sound that this is the trace of. `None` for the mix of a pattern.
    pub sound: Option<String>,
    /// The highest RMS of both channels in each column, the oldest first. 1.0 is
    /// full scale. `None` where there was no report. For a pattern, the last one
    /// is now, and there are always [`COLUMNS`]. For a sound, the first one is its
    /// start.
    pub levels: Vec<Option<f32>>,
    /// How long each column is.
    pub column: Duration,
    /// Whether more is to come. Otherwise it stays as it is.
    pub is_live: bool,
}

/// A handle to the levels of one playback. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct Meter(Arc<Mutex<Option<History>>>);

#[derive(Debug, Clone)]
struct History {
    /// See [`Reading::sound`].
    sound: Option<String>,
    columns: VecDeque<Option<f32>>,
    /// How many reports go into each column. More than one only for a sound.
    width: u32,
    /// How many of them the last column has.
    filled: u32,
    /// Reports from before this belong to something else.
    from: u64,
    /// When the next report is expected. `None` before the first one.
    due: Option<u64>,
    is_live: bool,
}

impl Meter {
    /// Never held for longer than it takes to read or change a few columns.
    fn history(&self) -> MutexGuard<'_, Option<History>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts afresh with the mix of a pattern, from the reports that come at
    /// `from` or later.
    pub fn follow(&self, from: u64) {
        *self.history() = Some(History::new(None, from));
    }

    /// Starts afresh with a sound that starts now.
    pub fn trace(&self, sound: &str, now: u64) {
        *self.history() = Some(History::new(Some(sound.to_owned()), now));
    }

    /// Keeps what there is as it is, until something else starts.
    pub fn hold(&self, now: u64) {
        if let Some(history) = self.history().as_mut().filter(|history| history.is_live) {
            history.catch_up(now);
            history.is_live = false;
        }
    }

    /// Forgets what there is.
    pub fn clear(&self) {
        *self.history() = None;
    }

    /// Takes in the RMS of both channels, as it was reported at `now`.
    pub fn add(&self, rms: [f32; 2], now: u64) {
        let mut history = self.history();
        let history = history.as_mut().filter(|history| history.is_live);
        if let Some(history) = history.filter(|history| is_past(history.from, now)) {
            history.add(rms, now);
        }
    }

    /// `None` before anything has started.
    pub fn look(&self, now: u64) -> Option<Reading> {
        let mut history = self.history().clone()?;
        if history.is_live {
            history.catch_up(now);
        }
        let blank = match history.sound {
            None => COLUMNS - history.columns.len(),
            Some(_) => 0,
        };
        let levels = std::iter::repeat_n(None, blank).chain(history.columns);
        Some(Reading {
            sound: history.sound,
            levels: levels.collect(),
            column: INTERVAL * history.width,
            is_live: history.is_live,
        })
    }

    /// Whether a report would change anything.
    pub fn is_live(&self) -> bool {
        self.history().as_ref().is_some_and(|h| h.is_live)
    }
}

impl History {
    fn new(sound: Option<String>, from: u64) -> Self {
        Self {
            sound,
            columns: VecDeque::with_capacity(COLUMNS),
            width: 1,
            filled: 0,
            from,
            due: None,
            is_live: true,
        }
    }

    fn add(&mut self, rms: [f32; 2], now: u64) {
        self.catch_up(now);
        // The clock of the audio device is not this one, and reports come in
        // small bursts. So the earliest ones say when the next is due, and late
        // ones move that only a little.
        let due = match self.due {
            Some(due) => after(due, between(due, now) / 8),
            None => now,
        };
        let due = if is_past(now, due) { now } else { due };
        self.due = Some(after(due, INTERVAL));
        // What is no number says nothing about how loud it was.
        let levels = rms.into_iter().filter(|level| level.is_finite());
        self.push(levels.reduce(f32::max));
    }

    /// Adds the reports that should have come by `now` as missing.
    fn catch_up(&mut self, now: u64) {
        let Some(due) = self.due else {
            return;
        };
        let late = between(due, now);
        if late <= TOLERANCE {
            return;
        }
        let missing = (late.as_secs_f64() / INTERVAL.as_secs_f64()).round();
        for _ in 0..(missing as u32).min(MAX_MISSING) {
            self.push(None);
        }
        self.due = Some(now);
    }

    fn push(&mut self, level: Option<f32>) {
        if self.filled < self.width
            && let Some(last) = self.columns.back_mut()
        {
            *last = louder(*last, level);
            self.filled += 1;
            return;
        }
        if self.columns.len() == COLUMNS {
            if self.sound.is_some() {
                self.fold();
            } else {
                self.columns.pop_front();
            }
        }
        self.columns.push_back(level);
        self.filled = 1;
    }

    /// Joins each two columns, which are all full, into one.
    fn fold(&mut self) {
        let columns = self.columns.make_contiguous();
        let pairs = columns.chunks(2);
        self.columns = pairs
            .map(|pair| pair.iter().copied().fold(None, louder))
            .collect();
        self.width = self.width.saturating_mul(2);
    }
}

/// A level is more than none at all.
fn louder(a: Option<f32>, b: Option<f32>) -> Option<f32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        _ => a.or(b),
    }
}

fn is_past(time: u64, now: u64) -> bool {
    between(now, time).is_zero()
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: u64 = 1000 << 32;

    fn at(milliseconds: u64) -> u64 {
        after(START, Duration::from_millis(milliseconds))
    }

    /// Both channels alike.
    fn add(meter: &Meter, level: f32, milliseconds: u64) {
        meter.add([level; 2], at(milliseconds));
    }

    #[track_caller]
    fn levels(meter: &Meter, milliseconds: u64) -> Vec<Option<f32>> {
        meter.look(at(milliseconds)).unwrap().levels
    }

    /// What is not blank at the end of the mix.
    #[track_caller]
    fn newest(meter: &Meter, milliseconds: u64) -> Vec<Option<f32>> {
        let levels = levels(meter, milliseconds);
        assert_eq!(levels.len(), COLUMNS);
        let blank = levels.iter().take_while(|level| level.is_none()).count();
        levels[blank..].to_vec()
    }

    #[test]
    fn the_mix_is_that_of_the_last_two_seconds() {
        let meter = Meter::default();
        assert_eq!(meter.look(at(0)), None);
        assert!(!meter.is_live());
        // Without anyone who shows something.
        add(&meter, 0.5, 0);
        assert_eq!(meter.look(at(0)), None);

        meter.follow(at(0));
        assert_eq!(levels(&meter, 0), [None; COLUMNS]);
        for index in 0..100 {
            add(&meter, index as f32, index * 50);
            let first = index.saturating_sub(COLUMNS as u64 - 1);
            let expected: Vec<_> = (first..=index).map(|i| Some(i as f32)).collect();
            assert_eq!(newest(&meter, index * 50), expected);
        }
        let reading = meter.look(at(4950)).unwrap();
        assert_eq!(reading.column * COLUMNS as u32, Duration::from_secs(2));
        assert_eq!((reading.sound, reading.is_live), (None, true));
    }

    #[test]
    fn a_column_has_the_louder_channel_and_no_number_is_no_level() {
        let meter = Meter::default();
        meter.follow(at(0));
        let (nan, infinity) = (f32::NAN, f32::INFINITY);
        let reports = [
            ([0.5, 0.0], Some(0.5)),
            ([0.0, 0.25], Some(0.25)),
            ([nan, 0.125], Some(0.125)),
            ([0.125, -infinity], Some(0.125)),
            ([nan, infinity], None),
            ([0.0, 0.0], Some(0.0)),
        ];
        for (index, (rms, _)) in reports.iter().enumerate() {
            meter.add(*rms, at(index as u64 * 50));
        }
        assert_eq!(newest(&meter, 250), reports.map(|(_, level)| level));
    }

    /// As `scsynth` sends them: up to a buffer of the audio device late, and by a
    /// clock that is a little faster or slower than ours.
    #[test]
    fn uneven_reports_leave_no_holes() {
        for interval in [49.9, 50.0, 50.1] {
            for buffer in [1, 11, 21, 43] {
                let meter = Meter::default();
                meter.follow(at(0));
                for index in 0..10_000 {
                    let time = (f64::from(index) * interval) as u64;
                    let time = time.next_multiple_of(buffer);
                    add(&meter, index as f32, time);
                    let last = Some(index as f32);
                    // Until the next one comes.
                    for later in [0, 40] {
                        let levels = levels(&meter, time + later);
                        assert_eq!(levels.last(), Some(&last), "{interval} {buffer} {index}");
                    }
                    if index >= 40 {
                        let levels = levels(&meter, time);
                        assert_eq!(levels[0], Some((index - 39) as f32));
                    }
                }
            }
        }
    }

    #[test]
    fn missing_reports_leave_a_hole_as_long_as_they_would_have_been() {
        let meter = Meter::default();
        meter.follow(at(0));
        add(&meter, 0.1, 0);
        add(&meter, 0.2, 50);
        // Those at 100, 150 and 200 never come. It shows as soon as it is sure.
        assert_eq!(newest(&meter, 170), [Some(0.1), Some(0.2)]);
        assert_eq!(
            newest(&meter, 210),
            [Some(0.1), Some(0.2), None, None],
            "nothing is made up for them"
        );
        // Looking does not change anything.
        assert_eq!(newest(&meter, 170), [Some(0.1), Some(0.2)]);
        add(&meter, 0.3, 250);
        add(&meter, 0.4, 300);
        let expected = [Some(0.1), Some(0.2), None, None, None, Some(0.3), Some(0.4)];
        assert_eq!(newest(&meter, 300), expected);
        // After two seconds without any, nothing is left.
        assert_eq!(levels(&meter, 2400), [None; COLUMNS]);

        // Nor does it matter how long that takes, or that the clock is set back.
        add(&meter, 0.5, 100_000_000_000);
        assert_eq!(newest(&meter, 100_000_000_000), [Some(0.5)]);
        add(&meter, 0.6, 500);
        assert_eq!(newest(&meter, 500), [Some(0.5), Some(0.6)]);
    }

    #[test]
    fn holding_keeps_it_and_going_on_starts_afresh() {
        let meter = Meter::default();
        meter.follow(at(0));
        add(&meter, 0.1, 0);
        add(&meter, 0.2, 50);
        meter.hold(at(60));
        let held = meter.look(at(60)).unwrap();
        assert!(!held.is_live);
        // Nothing gets in any more, and no time goes by.
        add(&meter, 0.9, 100);
        meter.hold(at(5000));
        assert_eq!(meter.look(at(60_000)), Some(held));

        // What is reported before the first step is from the pause.
        meter.follow(at(9000));
        assert_eq!(levels(&meter, 8950), [None; COLUMNS]);
        add(&meter, 0.9, 8990);
        assert_eq!(levels(&meter, 8990), [None; COLUMNS]);
        add(&meter, 0.3, 9040);
        assert_eq!(newest(&meter, 9040), [Some(0.3)]);
    }

    #[test]
    fn a_trace_starts_with_its_sound_and_is_replaced_by_the_next() {
        let meter = Meter::default();
        meter.trace("kick", at(0));
        assert_eq!(levels(&meter, 0), []);
        for (index, level) in [0.8, 0.4, 0.2].into_iter().enumerate() {
            add(&meter, level, 20 + index as u64 * 50);
        }
        meter.hold(at(130));
        let reading = meter.look(at(90_000)).unwrap();
        assert_eq!(reading.sound.as_deref(), Some("kick"));
        assert_eq!(reading.levels, [Some(0.8), Some(0.4), Some(0.2)]);
        assert_eq!((reading.column, reading.is_live), (INTERVAL, false));

        meter.trace("snare", at(90_000));
        let reading = meter.look(at(90_000)).unwrap();
        assert_eq!(reading.sound.as_deref(), Some("snare"));
        assert_eq!(reading.levels, []);
        meter.clear();
        assert_eq!(meter.look(at(90_000)), None);
    }

    /// Ten hours of it.
    #[test]
    fn a_long_sound_folds_and_keeps_its_transients() {
        let meter = Meter::default();
        meter.trace("drone", at(0));
        const LOUD: [u64; 3] = [0, 1003, 500_000];
        for index in 0..720_000_u64 {
            let level = if LOUD.contains(&index) { 0.9 } else { 0.1 };
            add(&meter, level, index * 50);
            let history = meter.history();
            let History { columns, width, .. } = history.as_ref().unwrap();
            assert!(columns.len() <= COLUMNS && columns.capacity() <= 2 * COLUMNS);
            // Each column covers as much time, and the last one may be part full.
            let count = columns.len() as u64 * u64::from(*width);
            assert!((index + 1..index + 1 + u64::from(*width)).contains(&count));
        }
        let reading = meter.look(at(720_000 * 50 - 50)).unwrap();
        // Half of that would only be enough for nine hours.
        let width = reading.column.as_millis() as u64 / 50;
        assert_eq!(width, 32_768);
        for (index, level) in reading.levels.iter().enumerate() {
            let is_loud = LOUD.iter().any(|loud| loud / width == index as u64);
            assert_eq!(*level, Some(if is_loud { 0.9 } else { 0.1 }), "{index}");
        }
    }
}
