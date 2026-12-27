//! Copying the results of `api.js` out of the engine.
//!
//! The copies are outside the engine's memory limit, and JavaScript values can
//! share text that is copied for each of them, so this counts what it copies.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use rquickjs::{Array, Error, FromJs, Object, Result};

use super::locate::{self, Sources};
use super::{Batch, Evaluation, NamedSound, Timer};
use crate::pattern::{Instrument, Midi, Origin, Params, Pattern, Sound, Structure, Track};

/// Roughly what an item takes besides its text.
const ITEM_BYTES: usize = 100;

pub(super) struct Reader<'a> {
    /// How many more bytes may be copied.
    remaining: Cell<usize>,
    timer: &'a Timer,
    sources: &'a Sources,
    /// The sounds copied so far, by the id that `api.js` gave them.
    sounds: RefCell<HashMap<u32, Sound>>,
}

impl<'a> Reader<'a> {
    pub fn new(memory: usize, timer: &'a Timer, sources: &'a Sources) -> Self {
        Self {
            remaining: Cell::new(memory),
            timer,
            sources,
            sounds: RefCell::default(),
        }
    }

    pub fn evaluation(&self, exports: &Object) -> Result<Evaluation> {
        Ok(Evaluation {
            sounds: self.list(exports.get("sounds")?, |sound| self.named_sound(sound))?,
            batches: self.list(exports.get("batches")?, |batch: Object| {
                Ok(Batch {
                    name: self.text(batch.get("name")?)?,
                    sounds: self.list(batch.get("sounds")?, |sound| self.named_sound(sound))?,
                })
            })?,
            pattern: exports
                .get::<_, Option<Object>>("pattern")?
                .map(|pattern| self.pattern(&pattern))
                .transpose()?,
            sources: self.sources.clone(),
        })
    }

    /// Counts bytes about to be kept. Running out reads as a failed
    /// allocation. Running out of time also ends the copy.
    fn count(&self, bytes: usize) -> Result<()> {
        if self.timer.check() {
            return Err(Error::Unknown);
        }
        let remaining = self.remaining.get().checked_sub(bytes);
        self.remaining.set(remaining.ok_or(Error::Allocation)?);
        Ok(())
    }

    fn text(&self, text: String) -> Result<String> {
        self.count(text.len())?;
        Ok(text)
    }

    fn list<'js, T: FromJs<'js>, R>(
        &self,
        array: Array<'js>,
        mut read: impl FnMut(T) -> Result<R>,
    ) -> Result<Vec<R>> {
        array
            .iter::<T>()
            .map(|item| {
                self.count(ITEM_BYTES)?;
                read(item?)
            })
            .collect()
    }

    fn named_sound(&self, named: Object) -> Result<NamedSound> {
        Ok(NamedSound {
            name: self.text(named.get("name")?)?,
            sound: self.sound(&named.get("sound")?)?,
        })
    }

    fn sound(&self, sound: &Object) -> Result<Sound> {
        let id = sound.get::<_, f64>("id")? as u32;
        if let Some(known) = self.sounds.borrow().get(&id) {
            return Ok(known.clone());
        }
        self.count(ITEM_BYTES)?;
        let (params, named_pitch) = self.params(sound.get("params")?)?;
        let read = Sound {
            engine: Arc::from(self.text(sound.get("engine")?)?),
            params,
            named_pitch,
            duration: sound.get("duration")?,
            seed: seed(sound)?,
            vary: sound.get("vary")?,
            origin: self.origin(sound)?,
        };
        self.sounds.borrow_mut().insert(id, read.clone());
        Ok(read)
    }

    fn instrument(&self, track: &Object) -> Result<Instrument> {
        let Some(midi) = track.get::<_, Option<Object>>("midi")? else {
            return Ok(Instrument::Sound(self.sound(&track.get("sound")?)?));
        };
        // `api.js` checks that these are whole numbers in the range of MIDI.
        let number = |name: &str| Ok::<_, Error>(midi.get::<_, f64>(name)? as u8);
        Ok(Instrument::Midi(Midi {
            channel: number("channel")?,
            note: number("note")?,
        }))
    }

    fn pattern(&self, pattern: &Object) -> Result<Pattern> {
        Ok(Pattern::new(Structure {
            bpm: pattern.get("bpm")?,
            // JavaScript arithmetic can leave a whole number stored as a float.
            bars: pattern.get::<_, f64>("bars")? as u32,
            swing: pattern.get("swing")?,
            seed: seed(pattern)?,
            tracks: self.list(pattern.get("tracks")?, |track: Object| {
                let steps = self.list(track.get("steps")?, |step: Option<Array>| match step {
                    None => Ok((None, false)),
                    Some(entries) => {
                        let (params, named) = self.params(entries)?;
                        Ok((Some(params), named))
                    }
                })?;
                let (steps, named_pitches) = steps.into_iter().unzip();
                Ok(Track {
                    instrument: self.instrument(&track)?,
                    steps,
                    named_pitches,
                    ties: self.list(track.get("ties")?, |index: u32| Ok(index as usize))?,
                    origin: self.origin(&track)?,
                })
            })?,
        }))
    }

    /// Where the library called the function that made `object`.
    fn origin(&self, object: &Object) -> Result<Option<Origin>> {
        let stack: String = object.get("stack")?;
        let Some(frame) = locate::innermost_frame(&stack, self.sources) else {
            return Ok(None);
        };
        self.count(frame.file.len())?;
        Ok(frame.line.map(|line| Origin {
            file: Arc::from(frame.file),
            line,
            column: frame.column,
        }))
    }

    fn params(&self, entries: Array) -> Result<(Arc<Params>, bool)> {
        let mut named_pitch = false;
        let entries = self.list(entries, |entry: Array| {
            named_pitch |= entry.len() == 3;
            Ok((self.text(entry.get(0)?)?, entry.get(1)?))
        })?;
        Ok((Arc::new(entries.into_iter().collect()), named_pitch))
    }
}

/// `api.js` checks that seeds are whole numbers that a float holds exactly.
fn seed(object: &Object) -> Result<i64> {
    Ok(object.get::<_, f64>("seed")? as i64)
}
