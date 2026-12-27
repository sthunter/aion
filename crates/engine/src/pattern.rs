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

/// The velocity of the MIDI steps that do not set one.
pub const DEFAULT_VELOCITY: u8 = 100;

/// Synth seeds are whole numbers below this. SuperCollider controls are 32-bit
/// floats, which hold every whole number up to 2^24 exactly.
pub const SYNTH_SEED_LIMIT: u32 = 1 << 24;

/// Times of the same moment that were calculated in different ways are this
/// close, in seconds. Two steps, or a step and a clock pulse, never are unless
/// they are the same moment.
pub(crate) const SAME_TIME: f64 = 1e-6;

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
    pub(crate) named_pitch: bool,
    /// Seconds until release. `None` lets the sound ring until it ends.
    pub duration: Option<f64>,
    pub seed: i64,
    /// Whether the synth seed changes with each pattern cycle.
    pub vary: bool,
    /// The call of `sound`.
    pub origin: Option<Origin>,
}

/// What a track sends over MIDI.
#[derive(Debug, Clone, PartialEq)]
pub struct Midi {
    /// From 1 to 16.
    pub channel: u8,
    /// The note of the steps that do not set another one.
    pub note: u8,
}

/// What a track plays.
#[derive(Debug, Clone, PartialEq)]
pub enum Instrument {
    Sound(Sound),
    Midi(Midi),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub instrument: Instrument,
    /// The steps as written, before repeating to fill the cycle: `None` is a
    /// rest or tie, and a hit holds its overrides: sound parameters and gate, or `note`
    /// and `velocity` as whole numbers in the range of MIDI.
    pub steps: Vec<Option<Arc<Params>>>,
    /// Sorted zero-based positions of dashes in the written steps.
    pub(crate) ties: Vec<usize>,
    /// Whether each step used a note name, for engine validation only.
    pub(crate) named_pitches: Vec<bool>,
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
    /// Only parameters of sounds or the notes of MIDI voices differ, not those
    /// of single steps.
    Params,
    /// Anything else, with or without parameters.
    Structure,
}

impl Track {
    /// `None` for a MIDI track.
    pub fn sound(&self) -> Option<&Sound> {
        match &self.instrument {
            Instrument::Sound(sound) => Some(sound),
            Instrument::Midi(_) => None,
        }
    }
}

impl Instrument {
    /// How `new` differs. `None` if they are alike.
    fn difference(&self, new: &Instrument) -> Option<Difference> {
        match (self, new) {
            (Instrument::Sound(old), Instrument::Sound(new)) => old.difference(new),
            (Instrument::Midi(old), Instrument::Midi(new)) => {
                let Midi { channel, note } = old;
                if *channel != new.channel {
                    return Some(Difference::Structure);
                }
                (*note != new.note).then_some(Difference::Params)
            }
            _ => Some(Difference::Structure),
        }
    }
}

impl Sound {
    /// How `new` differs, wherever either was made. `None` if they are alike.
    pub fn difference(&self, new: &Sound) -> Option<Difference> {
        // Lists every field, so that a new one cannot be forgotten.
        let Sound {
            engine,
            params,
            named_pitch: _,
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
    /// The hits of the sounds in one cycle, sorted by time and then by track.
    pub events: Vec<Event>,
    /// The hits of the MIDI tracks, in the same order.
    pub notes: Vec<Note>,
}

/// One hit of a MIDI track.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    /// Seconds from the start of the cycle.
    pub time: f64,
    /// Index into the pattern's tracks.
    pub track: usize,
    /// 0-based step in the cycle.
    pub step: u32,
    /// From 1 to 16.
    pub channel: u8,
    pub note: u8,
    /// From 1 to 127.
    pub velocity: u8,
}

/// One hit of a sound.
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
        let (events, notes) = structure.events();
        let mut pattern = Self {
            structure,
            events,
            notes,
        };
        // Without compiled specs, duration is shorthand for a gate.
        pattern.resolve_durations(|_| false);
        pattern
    }

    /// Resolve from the written steps so reloading an engine can change the
    /// meaning of duration. Repeated hits share the same stripped controls.
    pub(crate) fn resolve_durations(&mut self, native: impl Fn(&str) -> bool) {
        let mut hits = BTreeMap::new();
        for (index, track) in self.structure.tracks.iter().enumerate() {
            let Some(sound) = track.sound() else { continue };
            let native_duration = native(&sound.engine);
            for (step, params) in track.steps.iter().enumerate() {
                let Some(params) = params else { continue };
                if !params.contains_key("duration") && !params.contains_key("gate") {
                    continue;
                }
                let mut controls = (**params).clone();
                let gate = controls.remove("gate");
                let duration = if native_duration {
                    None
                } else {
                    controls.remove("duration")
                };
                hits.insert(
                    (index, step),
                    (Arc::new(controls), gate.or(duration).or(sound.duration)),
                );
            }
        }
        for event in &mut self.events {
            let track = &self.structure.tracks[event.track];
            let step = event.step as usize % track.steps.len();
            if let Some(hit) = hits.get(&(event.track, step)) {
                (event.overrides, event.duration) = hit.clone();
            }
            // An odd-length track can repeat on the opposite side of a swing pair.
            let mut end = event.step + 1;
            let mut next = step + 1;
            while end < self.structure.steps() && track.ties.binary_search(&next).is_ok() {
                end += 1;
                next += 1;
            }
            if end > event.step + 1 {
                event.duration = Some(self.structure.step_time(end) - event.time);
            }
        }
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
                instrument,
                steps,
                ties,
                named_pitches: _,
                origin: _,
            } = old;
            if *steps != new.steps || *ties != new.ties {
                return Some(Difference::Structure);
            }
            match instrument.difference(&new.instrument) {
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

    /// Length of a 16th note in seconds, without swing.
    pub fn step_seconds(&self) -> f64 {
        self.seconds(1.0)
    }

    /// Whether any track goes out over MIDI.
    pub fn has_midi(&self) -> bool {
        self.tracks.iter().any(|track| track.sound().is_none())
    }

    fn seconds(&self, steps: f64) -> f64 {
        steps_to_seconds(self.bpm, steps)
    }

    fn step_time(&self, step: u32) -> f64 {
        step_time(self.bpm, self.swing, step)
    }

    /// When a step starts, in seconds from the start of the first cycle. The
    /// steps count over all cycles, from 0.
    pub(crate) fn time_of(&self, step: u64) -> f64 {
        let steps = u64::from(self.steps());
        // The same sum as for the hits.
        (step / steps) as f64 * self.cycle_seconds() + self.step_time((step % steps) as u32)
    }

    /// The first step that starts after a time, both as in
    /// [`Structure::time_of`].
    pub(crate) fn step_after(&self, time: f64) -> u64 {
        // Swing delays a step by less than its length, so no step before this
        // one can still be to come.
        let mut step = ((time / self.step_seconds()) as u64).saturating_sub(1);
        while self.time_of(step) <= time + SAME_TIME {
            step += 1;
        }
        step
    }

    fn events(&self) -> (Vec<Event>, Vec<Note>) {
        let mut events = Vec::new();
        let mut notes = Vec::new();
        // Swing is under 100%, so a step never starts after the next one.
        for step in 0..self.steps() {
            for (index, track) in self.tracks.iter().enumerate() {
                let written = track.steps.get(step as usize % track.steps.len().max(1));
                let Some(Some(overrides)) = written else {
                    continue;
                };
                let sound = match &track.instrument {
                    Instrument::Sound(sound) => sound,
                    Instrument::Midi(midi) => {
                        let set = |name| overrides.get(name).map(|value| *value as u8);
                        notes.push(Note {
                            time: self.step_time(step),
                            track: index,
                            step,
                            channel: midi.channel,
                            note: set("note").unwrap_or(midi.note),
                            velocity: set("velocity").unwrap_or(DEFAULT_VELOCITY),
                        });
                        continue;
                    }
                };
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
        (events, notes)
    }
}

impl Note {
    /// The bar of the cycle that this hit is in, from 0.
    pub fn bar(&self) -> u32 {
        self.step / STEPS_PER_BAR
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

/// When a step starts, in seconds from the first one.
pub fn step_time(bpm: f64, swing: f64, step: u32) -> f64 {
    let delay = if step % 2 == 1 {
        (swing - STRAIGHT_SWING) / STRAIGHT_SWING
    } else {
        0.0
    };
    steps_to_seconds(bpm, f64::from(step) + delay)
}

fn steps_to_seconds(bpm: f64, steps: f64) -> f64 {
    steps * 15.0 / bpm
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
