//! Measuring a WAV file, so that a sound can be checked without listening.
//!
//! Levels are in decibels of full scale (dBFS). A measurement that does not
//! exist, such as the level of silence, is `None`, so every number is finite
//! and can be written as JSON.

mod loudness;
mod onsets;
mod spectrum;

use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::master::{self, Channels};
use crate::report::Error;
use crate::wav;

/// The tail ends where the sound stays this far below its peak, -60 dB.
const TAIL_RANGE: f64 = 1e-3;

/// A sample this close to the peak, within 0.1 dB, counts as reaching it.
const AT_PEAK: f64 = 0.989;

/// The mono loss of channels that cancel out entirely, which is infinite.
pub const MAX_MONO_LOSS_DB: f64 = 120.0;

/// Below this the K-weighting filter does not fit under half the sample rate.
const MIN_RATE: u32 = 8_000;
const MAX_RATE: u32 = 768_000;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Analysis {
    /// As it was asked for.
    pub file: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits: u16,
    /// Length in seconds.
    pub duration: f64,
    /// The largest sample (not the true peak between samples). `None` for
    /// silence.
    pub peak_dbfs: Option<f64>,
    /// Over all samples of all channels, so a full-scale sine is -3.01. `None`
    /// for silence.
    pub rms_dbfs: Option<f64>,
    /// Integrated loudness by ITU-R BS.1770. `None` if the file is shorter than
    /// 400 ms, or has no part above -70 LUFS.
    pub lufs: Option<f64>,
    /// The power-weighted mean frequency, leaving out any offset from zero.
    /// `None` if nothing changes.
    pub spectral_centroid_hz: Option<f64>,
    /// Where the level jumps up, in seconds from the start.
    pub onsets: Vec<f64>,
    /// The mean sample, where 1.0 is full scale, of the channel where it is
    /// furthest from 0.
    pub dc_offset: f64,
    /// Seconds from where the sound first comes within 0.1 dB of its peak to the
    /// last sample within 60 dB of it. `None` for silence.
    pub tail_seconds: Option<f64>,
    /// Decibels of power lost by averaging the channels, at most
    /// [`MAX_MONO_LOSS_DB`]. `None` for a mono file.
    pub mono_loss_db: Option<f64>,
}

/// Analyzes `file`, a path from `dir` or an absolute one.
pub fn analyze(dir: &Path, file: &Path) -> Result<Analysis, Error> {
    let name = file.display().to_string();
    let bytes = fs::read(dir.join(file))
        .map_err(|e| Error::new("wav_unreadable", format!("could not read {name}: {e}")))?;
    let unsupported = |why: String| {
        Error::new(
            "wav_unsupported",
            format!("could not analyze {name}: {why}"),
        )
    };
    let wav = wav::read(&bytes).map_err(unsupported)?;
    if wav.channels > 2 {
        return Err(unsupported(format!(
            "it has {} channels, and only mono and stereo can be analyzed",
            wav.channels
        )));
    }
    if !(MIN_RATE..=MAX_RATE).contains(&wav.rate) {
        return Err(unsupported(format!(
            "its sample rate is {} Hz, outside {MIN_RATE} to {MAX_RATE}",
            wav.rate
        )));
    }
    if wav.samples.iter().any(|sample| !sample.is_finite()) {
        let message = format!("could not analyze {name}: it holds NaN or infinite samples");
        return Err(Error::new("wav_not_finite", message));
    }

    let channels = master::split(&wav.samples, usize::from(wav.channels));
    let rate = f64::from(wav.rate);
    let frames = channels[0].len();
    let peak = master::peak(&channels);
    let level = |level: f64| (level > 0.0).then(|| master::decibels(level));
    Ok(Analysis {
        file: name,
        sample_rate: wav.rate,
        channels: wav.channels,
        bits: wav.encoding.bits(),
        duration: frames as f64 / rate,
        peak_dbfs: level(peak),
        rms_dbfs: level(rms(&channels)),
        lufs: loudness::integrated(&channels, rate),
        spectral_centroid_hz: spectrum::centroid(&channels, rate),
        onsets: onsets::find(&channels, rate),
        dc_offset: dc_offset(&channels),
        tail_seconds: tail(&channels, peak).map(|frames| frames as f64 / rate),
        mono_loss_db: (channels.len() > 1).then(|| mono_loss(&channels)),
    })
}

fn rms(channels: &Channels) -> f64 {
    let count = channels.iter().map(Vec::len).sum::<usize>();
    if count == 0 {
        return 0.0;
    }
    let power: f64 = channels.iter().flatten().map(|x| x * x).sum();
    (power / count as f64).sqrt()
}

fn mean(samples: &[f64]) -> f64 {
    samples.iter().sum::<f64>() / samples.len().max(1) as f64
}

fn dc_offset(channels: &Channels) -> f64 {
    let means = channels.iter().map(|channel| mean(channel));
    means.fold(
        0.0,
        |most, mean| {
            if mean.abs() > most.abs() { mean } else { most }
        },
    )
}

/// Frames from where the sound first reaches its peak to the last sample within
/// [`TAIL_RANGE`] of it.
fn tail(channels: &Channels, peak: f64) -> Option<usize> {
    if peak == 0.0 {
        return None;
    }
    // Not the very largest sample, which in a steady tone can come anywhere.
    let at_peak = |x: &f64| x.abs() >= peak * AT_PEAK;
    let audible = |x: &f64| x.abs() >= peak * TAIL_RANGE;
    let from = channels
        .iter()
        .filter_map(|c| c.iter().position(at_peak))
        .min()?;
    let to = channels
        .iter()
        .filter_map(|c| c.iter().rposition(audible))
        .max()?;
    Some(to - from)
}

fn mono_loss(channels: &Channels) -> f64 {
    // Adding 0 turns the -0 of no loss into 0.
    master::fold(channels).1.min(MAX_MONO_LOSS_DB) + 0.0
}
