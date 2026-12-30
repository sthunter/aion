//! What is heard at any moment, for whoever shows it while it plays.
//!
//! The player writes down each bar when it sends it, with the time at which the
//! bar is heard, and [`Timeline::look`] works out the rest from the clock. So
//! nobody has to keep up: a reader that comes late sees where things are now,
//! and what it missed is not stored. This is no output format, unlike the lines
//! of [`crate::play`].
//!
//! It also holds what is wanted of the player, see [`Transport`]. So whoever
//! asks for a pause sees at once that it was asked for.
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

/// Whether the pattern goes on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Playing,
    /// A pause was asked for, but the player goes on to the next step that it
    /// can stop at.
    Pausing,
    /// The player has stopped, and nothing more comes until it is asked to go
    /// on.
    Paused,
}

/// What there is to show at one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Moment {
    /// The bar that is heard, and its step from 0. `None` before the first one.
    /// While paused, and until playing goes on, the step that comes next.
    pub heard: Option<(Bar, u32)>,
    /// The position is the resume target, not a step that has started yet.
    /// This stays true through the scheduling lead time on resume.
    pub is_held: bool,
    pub phase: Phase,
    /// Whether a pause is what was asked for last. If not while paused, the
    /// player is about to go on.
    pub pause_wanted: bool,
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

/// Pauses and resumes the pattern of one playback. Clones share it.
///
/// This only says what is wanted, and the player looks at it often. So of
/// several requests in a short time the last one counts, and none is left over.
#[derive(Debug, Clone)]
pub struct Transport(Timeline);

impl Transport {
    /// Only the player of this timeline looks at it.
    pub fn new(timeline: Timeline) -> Self {
        Self(timeline)
    }

    /// Stops before a step that nothing was sent for yet, and ends all sound
    /// there. A MIDI device is stopped there too, by as much later or earlier as
    /// `midi_offset_ms` says. The timeline says when that has happened.
    pub fn pause(&self) {
        self.0.state().is_pause_wanted = true;
    }

    /// Goes on with the step that it stopped before. A MIDI device is told to
    /// continue, not to start, and has to keep its own position for that.
    pub fn resume(&self) {
        self.0.state().is_pause_wanted = false;
    }

    /// Pauses if the last request was not to pause, and resumes otherwise.
    pub fn toggle(&self) {
        let mut state = self.0.state();
        state.is_pause_wanted = !state.is_pause_wanted;
    }
}

/// The step that a paused pattern goes on with.
#[derive(Debug)]
struct Held {
    bar: Bar,
    step: u32,
    /// When it is heard. `None` while paused.
    until: Option<u64>,
}

#[derive(Debug, Default)]
struct State {
    /// The bar that is heard and those that were sent since, which is never
    /// more than what fits into the time that things are sent ahead.
    bars: VecDeque<Bar>,
    /// Once releases have been sent, the clock must not advance the display
    /// beyond the last step, even if the monitor wakes before the player.
    last_before_pause: Option<u64>,
    /// Shown instead of what the bars say.
    held: Option<Held>,
    is_pause_wanted: bool,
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
        let mut state = self.state();
        state.vouched = now;
        let until = state.held.as_ref().and_then(|held| held.until);
        if until.is_some_and(|until| is_past(until, now)) {
            state.held = None;
        }
    }

    pub(crate) fn is_pause_wanted(&self) -> bool {
        self.state().is_pause_wanted
    }

    /// The pause is committed, but the last scheduled steps can still play.
    pub(crate) fn pause_after(&self, last: u64) {
        self.state().last_before_pause = Some(last);
    }

    /// Says that the player has paused, and with which step of which bar it goes
    /// on. When that bar starts does not matter yet.
    pub fn hold(&self, bar: Bar, step: u32) {
        let mut state = self.state();
        state.bars.clear();
        state.last_before_pause = None;
        state.held = Some(Held {
            bar,
            step,
            until: None,
        });
    }

    /// Says that the player goes on with a step, at the time that the bar gives
    /// for it. If it is the first one, the bar is still to be added.
    pub fn resume(&self, bar: Bar, step: u32, now: u64) {
        let mut state = self.state();
        state.vouched = now;
        state.is_waiting = false;
        if step > 0 {
            state.bars.push_back(bar.clone());
        }
        state.held = Some(Held {
            until: Some(bar.time_of(step)),
            bar,
            step,
        });
    }

    /// Moves what the current pattern still has to play, after playing was held
    /// up until `now`.
    pub fn hold_up(&self, by: Duration, now: u64) {
        let mut state = self.state();
        state.vouched = now;
        if let Some(until) = state.held.as_mut().and_then(|held| held.until.as_mut()) {
            *until = after(*until, by);
        }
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
        let is_late = state.last_before_pause.is_none() && between(state.vouched, now) > LOOKAHEAD;
        let now = match state.last_before_pause {
            Some(last) if is_past(last, now) => last,
            _ if is_late => state.vouched,
            _ => now,
        };
        let current = state.bars.iter().rposition(|bar| is_past(bar.at, now));
        let ahead = state.bars.get(current.map_or(0, |index| index + 1));
        let held = state.held.as_ref();
        let held = held.filter(|held| held.until.is_none_or(|until| !is_past(until, now)));
        let phase = match held {
            Some(Held { until: None, .. }) => Phase::Paused,
            _ if state.is_pause_wanted => Phase::Pausing,
            _ => Phase::Playing,
        };
        let (heard, next) = if let Some(Held { bar, step, until }) = held {
            (Some((bar.clone(), *step)), *until)
        } else if let Some(index) = current {
            let bar = &state.bars[index];
            let step = (1..STEPS_PER_BAR).rfind(|step| is_past(bar.time_of(*step), now));
            let step = step.unwrap_or(0);
            let step_ahead = (step + 1 < STEPS_PER_BAR).then(|| bar.time_of(step + 1));
            let next = step_ahead.or(ahead.map(|bar| bar.at));
            (Some((bar.clone(), step)), next)
        } else {
            (None, ahead.map(|bar| bar.at))
        };
        let shown = heard.as_ref().map(|(bar, _)| bar).or(ahead);
        let is_replaced = shown
            .zip(state.bars.back())
            .is_some_and(|(shown, last)| shown.revision != last.revision);
        Moment {
            phase,
            is_held: held.is_some(),
            pause_wanted: state.is_pause_wanted,
            pending: state.is_waiting || is_replaced,
            failure: state.failure.clone(),
            next: next.filter(|&time| {
                !is_late
                    && state
                        .last_before_pause
                        .is_none_or(|last| is_past(time, last))
            }),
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

    #[test]
    fn a_request_shows_at_once_and_a_pause_once_the_player_has_paused() {
        let timeline = Timeline::default();
        let transport = Transport::new(timeline.clone());
        let phase = |milliseconds| timeline.look(at(milliseconds)).phase;
        timeline.add(bar(0, 1, 0), at(0));
        assert_eq!(phase(10), Phase::Playing);
        transport.toggle();
        assert_eq!(phase(10), Phase::Pausing);
        transport.toggle();
        assert_eq!(phase(10), Phase::Playing);
        transport.pause();
        transport.pause();
        // The steps go on until then.
        assert_eq!(heard(&timeline, 260), (1, 0, 2));
        timeline.hold(bar(0, 1, 0), 3);
        // Wherever the clock is, and even if nobody says that all is well.
        for time in [375, 5000, 60_000] {
            let moment = timeline.look(at(time));
            assert_eq!(moment.phase, Phase::Paused);
            assert_eq!(moment.heard, Some((bar(0, 1, 0), 3)));
            assert_eq!(moment.next, None);
        }
        // Only the player knows when it goes on.
        assert!(timeline.look(at(5000)).pause_wanted);
        transport.resume();
        assert_eq!(phase(5000), Phase::Paused);
        assert!(!timeline.look(at(5000)).pause_wanted);
    }

    #[test]
    fn the_display_cannot_run_past_a_committed_pause() {
        let timeline = Timeline::default();
        let transport = Transport::new(timeline.clone());
        let first = bar(0, 1, 0);
        timeline.add(first.clone(), at(0));
        transport.pause();
        timeline.vouch(at(240));
        timeline.pause_after(first.time_of(2));
        // The last scheduled step still comes due.
        assert_eq!(timeline.look(at(245)).next, Some(first.time_of(2)));
        // Even if the monitor wakes before the player acknowledges the stop,
        // it never paints step 3 and then jumps back to step 2.
        for time in [250, 375, 400] {
            let moment = timeline.look(at(time));
            assert_eq!(moment.phase, Phase::Pausing);
            assert!(!moment.is_held);
            assert_eq!(moment.heard, Some((first.clone(), 2)));
            assert_eq!(moment.next, None);
        }
        timeline.hold(first, 3);
        assert!(timeline.look(at(500)).is_held);
        transport.resume();
        timeline.resume(bar(625, 1, 0), 3, at(900));
        assert!(timeline.look(at(999)).is_held);
        assert!(!timeline.look(at(1000)).is_held);
        assert_eq!(heard(&timeline, 1126), (1, 0, 4));
    }

    #[test]
    fn after_a_pause_the_step_stays_until_it_is_heard() {
        let timeline = Timeline::default();
        timeline.add(bar(0, 1, 0), at(0));
        timeline.hold(bar(0, 1, 0), 3);
        // Step 3 is heard at 9000.
        let moved = bar(9000 - 375, 1, 0);
        timeline.resume(moved.clone(), 3, at(8900));
        for time in [8900, 8999] {
            assert_eq!(heard(&timeline, time), (1, 0, 3));
            let moment = timeline.look(at(time));
            assert_eq!(moment.phase, Phase::Playing);
            assert_eq!(moment.next, Some(moved.time_of(3)));
        }
        assert_eq!(heard(&timeline, 9000), (1, 0, 3));
        assert_eq!(heard(&timeline, 9126), (1, 0, 4));

        // At a bar line, the bar is only sent then.
        timeline.hold(bar(0, 2, 0), 0);
        timeline.resume(bar(20_000, 2, 0), 0, at(19_900));
        assert_eq!(heard(&timeline, 19_950), (2, 0, 0));
        timeline.add(bar(20_000, 2, 0), at(19_950));
        assert_eq!(timeline.stored(), 1);
        assert_eq!(heard(&timeline, 19_999), (2, 0, 0));
        assert_eq!(heard(&timeline, 20_126), (2, 0, 1));
    }

    #[test]
    fn being_held_up_after_a_pause_moves_its_step_too() {
        let timeline = Timeline::default();
        timeline.hold(bar(0, 1, 0), 3);
        timeline.resume(bar(9000 - 375, 1, 0), 3, at(8900));
        timeline.hold_up(Duration::from_millis(5000), at(13_900));
        assert_eq!(heard(&timeline, 13_950), (1, 0, 3));
        assert_eq!(heard(&timeline, 14_001), (1, 0, 3));
        assert_eq!(heard(&timeline, 14_126), (1, 0, 4));
    }

    #[test]
    fn a_pattern_waits_until_the_pause_is_over() {
        let timeline = Timeline::default();
        timeline.add(bar(0, 1, 0), at(0));
        timeline.hold(bar(0, 1, 0), 3);
        timeline.wait(true);
        timeline.hold(bar(500, 1, 1), 0);
        let moment = timeline.look(at(500));
        assert_eq!((moment.phase, moment.pending), (Phase::Paused, true));
        timeline.resume(bar(1000, 1, 1), 0, at(900));
        assert!(!timeline.look(at(900)).pending);
        assert_eq!(heard(&timeline, 900), (1, 1, 0));
    }
}
