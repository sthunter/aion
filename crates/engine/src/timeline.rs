//! What is heard at any moment, for whoever shows it while it plays.
//!
//! The player writes down each bar when it sends it, with the time at which the
//! bar is heard, and [`Timeline::look`] works out the rest from the clock. So
//! nobody has to keep up: a reader that comes late sees where things are now,
//! and what it missed is not stored. This is no output format, unlike the lines
//! of [`crate::play`].
//!
//! All times are OSC times, see [`crate::osc`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::check::InspectedPattern;
use crate::diagnostic::Diagnostic;
use crate::osc::{after, between};
use crate::pattern::{STEPS_PER_BAR, step_time};
use crate::play::LOOKAHEAD;

/// A bar that was sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    /// When it starts to be heard.
    pub at: u64,
    /// From 1.
    pub cycle: u64,
    /// From 1, within the cycle.
    pub bar: u32,
    /// Counts the patterns that took over at a bar line. New parameters are no
    /// new revision.
    pub revision: u64,
    pub pattern: Arc<InspectedPattern>,
}

impl Bar {
    /// When a step is heard, counted from 0 in the bar, whether or not anything
    /// plays on it. The step after the last one is the end of the bar.
    pub fn time_of(&self, step: u32) -> u64 {
        let InspectedPattern { bpm, swing, .. } = *self.pattern;
        // Each bar has an even number of steps, so all of them swing alike.
        after(
            self.at,
            Duration::from_secs_f64(step_time(bpm, swing, step)),
        )
    }
}

/// What there is to show at one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Moment {
    /// The bar that is heard, and its step from 0. `None` before the first one.
    pub heard: Option<(Bar, u32)>,
    /// Whether a saved pattern is still to take over.
    pub pending: bool,
    /// Why the last save is not what plays.
    pub failure: Option<Diagnostic>,
    /// When `heard` changes next, if that is known.
    pub next: Option<u64>,
}

/// A handle to what one playback tells about itself. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct Timeline(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
    /// The bar that is heard and those that were sent since, which is never
    /// more than what fits into the time that things are sent ahead.
    bars: VecDeque<Bar>,
    /// A pattern waits for the next bar line that is sent.
    is_waiting: bool,
    failure: Option<Diagnostic>,
    /// When the player last had all under control.
    vouched: u64,
}

impl Timeline {
    /// Never held for longer than it takes to read or change a few fields.
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a bar, which starts after those before it. If a pattern waited, the
    /// bar is its first one.
    pub fn add(&self, bar: Bar, now: u64) {
        let mut state = self.state();
        while state.bars.get(1).is_some_and(|next| is_past(next.at, now)) {
            state.bars.pop_front();
        }
        state.bars.push_back(bar);
        state.is_waiting = false;
        state.vouched = now;
    }

    /// Says that the player is on time. Until it says so again, the position
    /// goes on for as long as the player would make up for, and then stays
    /// where it was, as nobody knows yet where playing goes on.
    pub fn vouch(&self, now: u64) {
        self.state().vouched = now;
    }

    /// Moves what the current pattern still has to play, after playing was held
    /// up until `now`.
    pub fn hold_up(&self, by: Duration, now: u64) {
        let mut state = self.state();
        state.vouched = now;
        let Some(revision) = state.bars.back().map(|bar| bar.revision) else {
            return;
        };
        let bars = state.bars.iter_mut();
        for bar in bars.filter(|bar| bar.revision == revision) {
            bar.at = after(bar.at, by);
        }
    }

    /// Says whether a pattern waits for the next bar line that is sent.
    pub fn wait(&self, is_waiting: bool) {
        self.state().is_waiting = is_waiting;
    }

    /// Says why the last save is not what plays, or that all is well again.
    pub fn fail(&self, failure: Option<Diagnostic>) {
        self.state().failure = failure;
    }

    /// What there is to show at `now`.
    pub fn look(&self, now: u64) -> Moment {
        let state = self.state();
        let is_held = between(state.vouched, now) > LOOKAHEAD;
        let now = if is_held { state.vouched } else { now };
        let current = state.bars.iter().rposition(|bar| is_past(bar.at, now));
        let ahead = state.bars.get(current.map_or(0, |index| index + 1));
        let heard = current.map(|index| {
            let bar = &state.bars[index];
            let step = (1..STEPS_PER_BAR).rfind(|step| is_past(bar.time_of(*step), now));
            (bar.clone(), step.unwrap_or(0))
        });
        let shown = heard.as_ref().map(|(bar, _)| bar).or(ahead);
        let is_replaced = shown
            .zip(state.bars.back())
            .is_some_and(|(shown, last)| shown.revision != last.revision);
        let step_ahead = heard
            .as_ref()
            .filter(|(_, step)| step + 1 < STEPS_PER_BAR)
            .map(|(bar, step)| bar.time_of(step + 1));
        Moment {
            pending: state.is_waiting || is_replaced,
            failure: state.failure.clone(),
            next: step_ahead.or(ahead.map(|bar| bar.at)).filter(|_| !is_held),
            heard,
        }
    }

    #[cfg(test)]
    fn stored(&self) -> usize {
        self.state().bars.len()
    }
}

fn is_past(time: u64, now: u64) -> bool {
    between(now, time).is_zero()
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: u64 = 1000 << 32;

    /// Steps of 125 ms.
    fn pattern(swing: f64) -> Arc<InspectedPattern> {
        Arc::new(InspectedPattern {
            bpm: 120.0,
            bars: 2,
            swing,
            seed: 0,
            tracks: Vec::new(),
        })
    }

    fn at(milliseconds: u64) -> u64 {
        after(START, Duration::from_millis(milliseconds))
    }

    fn bar(milliseconds: u64, number: u32, revision: u64) -> Bar {
        Bar {
            at: at(milliseconds),
            cycle: 1,
            bar: number,
            revision,
            pattern: pattern(50.0),
        }
    }

    /// The bar, its revision and the step at a time that the player vouches for.
    #[track_caller]
    fn heard(timeline: &Timeline, milliseconds: u64) -> (u32, u64, u32) {
        timeline.vouch(at(milliseconds));
        let (bar, step) = timeline.look(at(milliseconds)).heard.unwrap();
        (bar.bar, bar.revision, step)
    }

    #[test]
    fn steps_start_when_the_player_plays_them() {
        // Every second step is late by 0.4 steps.
        for (swing, odd) in [(50.0, 125), (70.0, 175)] {
            let timeline = Timeline::default();
            let mut first = bar(100, 1, 0);
            first.pattern = pattern(swing);
            timeline.add(first, at(0));
            assert_eq!(timeline.look(at(99)).heard, None);
            assert_eq!(timeline.look(at(99)).next, Some(at(100)));
            assert_eq!(heard(&timeline, 100), (1, 0, 0));
            assert_eq!(heard(&timeline, 100 + odd - 1), (1, 0, 0));
            let next = timeline.look(at(100)).next.unwrap();
            assert!(between(next, at(101 + odd)) <= Duration::from_micros(1001));
            assert_eq!(heard(&timeline, 101 + odd), (1, 0, 1));
            assert_eq!(heard(&timeline, 351), (1, 0, 2));
        }
    }

    #[test]
    fn a_new_pattern_shows_from_its_bar_line_and_not_from_when_it_was_sent() {
        let timeline = Timeline::default();
        timeline.add(bar(0, 1, 0), at(0));
        timeline.wait(true);
        assert!(timeline.look(at(10)).pending);
        timeline.add(bar(2000, 1, 1), at(1900));
        assert_eq!(heard(&timeline, 1999), (1, 0, 15));
        assert!(timeline.look(at(1999)).pending);
        assert_eq!(heard(&timeline, 2000), (1, 1, 0));
        assert!(!timeline.look(at(2000)).pending);
    }

    #[test]
    fn being_held_up_moves_what_is_left_and_shows_nothing_early() {
        let timeline = Timeline::default();
        timeline.add(bar(0, 1, 0), at(0));
        // The second pattern was sent, and then everything stood still.
        timeline.add(bar(2000, 1, 1), at(1900));
        timeline.vouch(at(1950));
        let held = timeline.look(at(9000));
        assert_eq!(held.heard, timeline.look(at(1950)).heard);
        assert_eq!((held.pending, held.next), (true, None));
        timeline.hold_up(Duration::from_millis(7100), at(9000));
        assert_eq!(heard(&timeline, 9000), (1, 0, 15));
        assert_eq!(heard(&timeline, 9100), (1, 1, 0));
    }

    #[test]
    fn bars_that_are_over_are_forgotten() {
        let timeline = Timeline::default();
        for index in 0..1000 {
            let start = index * 2000;
            timeline.add(bar(start + 100, 1, index), at(start));
            assert!(timeline.stored() <= 2);
        }
    }
}
