//! Sounds, patterns and the timed events of one pattern cycle.
//!
//! Live playback and export both work from these types, and both use
//! [`merge`] for a hit's parameters and [`Event::synth_seed`] for its seed.

use std::collections::BTreeMap;
use std::sync::Arc;

/// Steps are 16th notes.
pub const STEPS_PER_BAR: u32 = 16;

/// The swing setting that leaves the steps evenly spaced.
pub const STRAIGHT_SWING: f64 = 50.0;

/// Synth seeds are whole numbers below this. SuperCollider controls are 32-bit
/// floats, which hold every whole number up to 2^24 exactly.
pub const SYNTH_SEED_LIMIT: u32 = 1 << 24;

pub type Params = BTreeMap<String, f64>;

/// Where a library file made something, as the JavaScript engine counts.
/// [`Evaluation::line`](crate::js::Evaluation::line) gives the line to report.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin {
    pub file: Arc<str>,
    pub(crate) line: u32,
    pub(crate) column: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sound {
    pub engine: Arc<str>,
    pub params: Arc<Params>,
    /// Seconds until release. `None` lets the sound ring until it ends.
    pub duration: Option<f64>,
    pub seed: i64,
    /// Whether the synth seed changes with each pattern cycle.
    pub vary: bool,
    /// The call of `sound`.
    pub origin: Option<Origin>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub sound: Sound,
    /// The steps as written, before repeating to fill the cycle: `None` is a
    /// rest, and a hit holds its parameter overrides.
    pub steps: Vec<Option<Arc<Params>>>,
    /// The call of `play`.
    pub origin: Option<Origin>,
}

/// The settings and tracks of a pattern, as written in the file.
#[derive(Debug, Clone, PartialEq)]
pub struct Structure {
    pub bpm: f64,
    pub bars: u32,
    /// How far into each pair of 16ths the second one starts, in percent:
    /// 50 is straight, and 66 is close to triplets.
    pub swing: f64,
    pub seed: i64,
    /// No track is empty or longer than the cycle.
    pub tracks: Vec<Track>,
}

/// What it takes to get from one sound or pattern to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Difference {
    /// Only parameters of sounds differ, not those of single steps.
    Params,
    /// Anything else, with or without parameters.
    Structure,
}

impl Sound {
    /// How `new` differs, wherever either was made. `None` if they are alike.
    pub fn difference(&self, new: &Sound) -> Option<Difference> {
        // Lists every field, so that a new one cannot be forgotten.
        let Sound {
            engine,
            params,
            duration,
            seed,
            vary,
            origin: _,
        } = self;
        if (engine, duration, seed, vary) != (&new.engine, &new.duration, &new.seed, &new.vary) {
            return Some(Difference::Structure);
        }
        (*params != new.params).then_some(Difference::Params)
    }

    /// The seed to play the sound with outside a pattern. It is that of a hit
    /// on the first step of the first track of a pattern with seed 0. There are
    /// no cycles here for `vary` to count.
    pub fn synth_seed(&self) -> u32 {
        base_seed(0, self.seed, 0, 0)
    }
}

/// One evaluated pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub structure: Structure,
    /// The hits of one cycle, sorted by time and then by track.
    pub events: Vec<Event>,
}

/// One hit.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Seconds from the start of the cycle.
    pub time: f64,
    /// Index into the pattern's tracks.
    pub track: usize,
    /// 0-based step in the cycle.
    pub step: u32,
    pub engine: Arc<str>,
    /// The sound's own parameters.
    pub base: Arc<Params>,
    /// The parameters set by this step. They win over `base`.
    pub overrides: Arc<Params>,
    pub duration: Option<f64>,
    /// The seed before any change per cycle. Send [`Event::synth_seed`].
    pub base_seed: u32,
    pub vary: bool,
}

impl Pattern {
    pub fn new(structure: Structure) -> Self {
        let events = structure.events();
        Self { structure, events }
    }
}

impl Structure {
    /// How `new` differs, wherever either was made. `None` if they are alike.
    pub fn difference(&self, new: &Structure) -> Option<Difference> {
        let Structure {
            bpm,
            bars,
            swing,
            seed,
            tracks,
        } = self;
        if (bpm, bars, swing, seed) != (&new.bpm, &new.bars, &new.swing, &new.seed)
            || tracks.len() != new.tracks.len()
        {
            return Some(Difference::Structure);
        }
        let mut result = None;
        for (old, new) in tracks.iter().zip(&new.tracks) {
            let Track {
                sound,
                steps,
                origin: _,
            } = old;
            if *steps != new.steps {
                return Some(Difference::Structure);
            }
            match sound.difference(&new.sound) {
                None => {}
                Some(Difference::Params) => result = Some(Difference::Params),
                Some(Difference::Structure) => return Some(Difference::Structure),
            }
        }
        result
    }

    /// Steps in one cycle.
    pub fn steps(&self) -> u32 {
        self.bars * STEPS_PER_BAR
    }

    /// Length of one cycle in seconds.
    pub fn cycle_seconds(&self) -> f64 {
        self.seconds(f64::from(self.steps()))
    }

    fn seconds(&self, steps: f64) -> f64 {
        steps * 15.0 / self.bpm
    }

    fn step_time(&self, step: u32) -> f64 {
        let delay = if step % 2 == 1 {
            (self.swing - STRAIGHT_SWING) / STRAIGHT_SWING
        } else {
            0.0
        };
        self.seconds(f64::from(step) + delay)
    }

    fn events(&self) -> Vec<Event> {
        let mut events = Vec::new();
        // Swing is under 100%, so a step never starts after the next one.
        for step in 0..self.steps() {
            for (index, track) in self.tracks.iter().enumerate() {
                let written = track.steps.get(step as usize % track.steps.len().max(1));
                let Some(Some(overrides)) = written else {
                    continue;
                };
                let sound = &track.sound;
                events.push(Event {
                    time: self.step_time(step),
                    track: index,
                    step,
                    engine: sound.engine.clone(),
                    base: sound.params.clone(),
                    overrides: overrides.clone(),
                    duration: sound.duration,
                    base_seed: base_seed(self.seed, sound.seed, index, step),
                    vary: sound.vary,
                });
            }
        }
        events
    }
}

impl Event {
    /// The bar of the cycle that this hit is in, from 0.
    pub fn bar(&self) -> u32 {
        self.step / STEPS_PER_BAR
    }

    /// The parameters to play this hit with.
    pub fn params(&self) -> Params {
        merge(&self.base, &self.overrides)
    }

    /// The seed to play this hit with in the given cycle, counted from 1.
    pub fn synth_seed(&self, cycle: u64) -> u32 {
        if !self.vary {
            return self.base_seed;
        }
        let limit = u64::from(SYNTH_SEED_LIMIT);
        ((u64::from(self.base_seed) + cycle % limit) % limit) as u32
    }
}

/// `base` with `overrides` on top.
pub fn merge(base: &Params, overrides: &Params) -> Params {
    let mut merged = base.clone();
    merged.extend(overrides.iter().map(|(name, value)| (name.clone(), *value)));
    merged
}

/// Mixes everything that identifies a hit into a synth seed. Changing this
/// changes the noise in every exported pattern.
fn base_seed(pattern: i64, sound: i64, track: usize, step: u32) -> u32 {
    let hash = [pattern as u64, sound as u64, track as u64, u64::from(step)]
        .into_iter()
        .fold(0, |hash, part| splitmix64(hash ^ part));
    (hash % u64::from(SYNTH_SEED_LIMIT)) as u32
}

pub(crate) fn splitmix64(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}
