//! Turning a render into the samples of an export: fold-down, trimming, fades,
//! level and dither. Works on numbers only.

use crate::pattern::splitmix64;
use crate::render::RATE;
use crate::wav::Depth;

/// The tail ends where the export stays below this level, -60 dBFS.
const TAIL_LEVEL: f64 = 1e-3;

/// Sound below this level, -120 dBFS, counts as silence. Raising it to a
/// normal level would only bring up rounding errors.
const SILENCE_LEVEL: f64 = 1e-6;

/// Frames in a silent export, as some devices refuse an empty file.
const SILENT_FRAMES: usize = RATE as usize / 10;

/// The ramp from 0 to a first sample that is not 0. It goes in front of the
/// sound, so the attack stays as it was rendered.
const LEAD_IN_FRAMES: usize = 8;

/// 5 ms, after the last sample that is above [`TAIL_LEVEL`].
const FADE_OUT_FRAMES: usize = RATE as usize / 200;

/// How much power the fold-down may lose. Identical channels lose nothing, and
/// unrelated ones 3 dB. More than that means that they cancel out.
const MAX_FOLD_LOSS_DB: f64 = 4.5;

/// Separate channels of equal length.
pub type Channels = Vec<Vec<f64>>;

pub fn split(samples: &[f32], channels: usize) -> Channels {
    (0..channels)
        .map(|channel| {
            let own = samples.iter().skip(channel).step_by(channels);
            own.map(|sample| f64::from(*sample)).collect()
        })
        .collect()
}

pub fn peak(channels: &Channels) -> f64 {
    let samples = channels.iter().flatten();
    samples.fold(0.0, |peak, sample| peak.max(sample.abs()))
}

pub fn decibels(level: f64) -> f64 {
    20.0 * level.log10()
}

/// The average of the channels, and how many decibels of power that lost if it
/// is too much. The loss is infinite when nothing is left.
pub fn fold_down(channels: &Channels) -> (Channels, Option<f64>) {
    let (mono, loss) = fold(channels);
    (vec![mono], (loss > MAX_FOLD_LOSS_DB).then_some(loss))
}

/// The average of the channels, and how many decibels of power that lost.
pub fn fold(channels: &Channels) -> (Vec<f64>, f64) {
    let count = channels.len() as f64;
    let frames = channels.first().map_or(0, Vec::len);
    let mono: Vec<f64> = (0..frames)
        .map(|frame| channels.iter().map(|channel| channel[frame]).sum::<f64>() / count)
        .collect();
    let power = |samples: &[f64]| samples.iter().map(|x| x * x).sum::<f64>();
    let before = channels.iter().map(|channel| power(channel)).sum::<f64>() / count;
    let after = power(&mono);
    let loss = if before > 0.0 {
        -10.0 * (after / before).log10()
    } else {
        0.0
    };
    (mono, loss)
}

/// Finished samples.
#[derive(Debug, Clone, PartialEq)]
pub struct Mastered {
    /// Interleaved whole numbers at the asked depth.
    pub samples: Vec<i32>,
    pub frames: usize,
    pub silent: bool,
    /// The sound was above the tail level when it stopped.
    pub cut: bool,
}

/// How the start and end of a mix are treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edges {
    /// A loop as long as the channels: nothing is trimmed or faded.
    Loop,
    /// A pattern that starts on its first frame, which therefore gets no
    /// lead-in, and that is at least `frames` long, plus its tail.
    Pattern { frames: usize },
}

/// Like [`master`] for the mix of a pattern, whose timing must stay as it is.
pub fn master_pattern(
    mut channels: Channels,
    edges: Edges,
    target: f64,
    depth: Depth,
    seed: u64,
) -> Mastered {
    let rendered = channels.first().map_or(0, Vec::len);
    let length = match edges {
        Edges::Loop => rendered,
        Edges::Pattern { frames } => frames.min(rendered),
    };
    let peak = peak(&channels);
    if peak < SILENCE_LEVEL {
        return Mastered {
            samples: vec![0; length * channels.len()],
            frames: length,
            silent: true,
            cut: false,
        };
    }
    let gain = target / peak;
    let mut cut = false;
    if let Edges::Pattern { .. } = edges {
        let audible = audible_frames(&channels, gain);
        let end = (audible + FADE_OUT_FRAMES).max(length).min(rendered);
        cut = end < audible + FADE_OUT_FRAMES;
        for channel in &mut channels {
            channel.truncate(end);
            fade_out(channel);
            // In place, as anything in front would move the beat.
            if channel.first().is_some_and(|first| *first != 0.0) {
                for (index, sample) in channel.iter_mut().take(LEAD_IN_FRAMES).enumerate() {
                    *sample *= index as f64 / LEAD_IN_FRAMES as f64;
                }
            }
        }
    }
    quantize(&channels, gain, depth, seed, cut)
}

/// The frames up to the last one that is above the tail level.
fn audible_frames(channels: &Channels, gain: f64) -> usize {
    channels
        .iter()
        .filter_map(|channel| channel.iter().rposition(|x| x.abs() * gain >= TAIL_LEVEL))
        .max()
        .map_or(0, |last| last + 1)
}

fn fade_out(channel: &mut [f64]) {
    let end = channel.len();
    let fade = FADE_OUT_FRAMES.min(end);
    for (index, sample) in channel[end - fade..].iter_mut().enumerate() {
        *sample *= (fade - 1 - index) as f64 / fade as f64;
    }
}

/// Trims the tail, smooths the edges, brings the peak to `target` (1.0 is full
/// scale) and rounds with dither. The same input gives the same output.
pub fn master(mut channels: Channels, target: f64, depth: Depth, seed: u64) -> Mastered {
    let peak = peak(&channels);
    if peak < SILENCE_LEVEL {
        return Mastered {
            samples: vec![0; SILENT_FRAMES * channels.len()],
            frames: SILENT_FRAMES,
            silent: true,
            cut: false,
        };
    }
    let gain = target / peak;

    let rendered = channels[0].len();
    let audible = audible_frames(&channels, gain);
    let end = (audible + FADE_OUT_FRAMES).min(rendered);
    let lead_in = channels.iter().any(|channel| channel[0] != 0.0);
    for channel in &mut channels {
        channel.truncate(end);
        fade_out(channel);
        if lead_in {
            let first = channel[0];
            let step = first / LEAD_IN_FRAMES as f64;
            channel.splice(0..0, (0..LEAD_IN_FRAMES).map(|frame| step * frame as f64));
        }
    }

    quantize(
        &channels,
        gain,
        depth,
        seed,
        end < audible + FADE_OUT_FRAMES,
    )
}

fn quantize(channels: &Channels, gain: f64, depth: Depth, seed: u64, cut: bool) -> Mastered {
    let full_scale = f64::from(depth.full_scale());
    let mut dither = Dither::new(seed);
    let frames = channels.first().map_or(0, Vec::len);
    let mut samples = Vec::with_capacity(frames * channels.len());
    for frame in 0..frames {
        for channel in channels {
            let exact = channel[frame] * gain * full_scale;
            let rounded = (exact + dither.next()).round();
            samples.push(rounded.clamp(-full_scale, full_scale - 1.0) as i32);
        }
    }
    Mastered {
        samples,
        frames,
        silent: false,
        cut,
    }
}

/// Noise with a triangular distribution (TPDF) from -1 to 1 steps, which turns
/// the error of rounding into an even hiss.
struct Dither {
    state: u64,
}

impl Dither {
    fn new(seed: u64) -> Self {
        Self {
            state: splitmix64(seed),
        }
    }

    fn uniform(&mut self) -> f64 {
        let value = splitmix64(self.state);
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        (value >> 11) as f64 / (1u64 << 53) as f64
    }

    fn next(&mut self) -> f64 {
        self.uniform() - self.uniform()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frames: usize, level: f64) -> Vec<f64> {
        (0..frames)
            .map(|n| level * (n as f64 * 0.1).sin())
            .collect()
    }

    #[test]
    fn dither_is_triangular_and_centred() {
        let mut dither = Dither::new(3);
        let values: Vec<f64> = (0..200_000).map(|_| dither.next()).collect();
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let variance = values.iter().map(|x| x * x).sum::<f64>() / values.len() as f64;
        assert!(values.iter().all(|x| x.abs() <= 1.0));
        assert!(mean.abs() < 0.005, "{mean}");
        // Two uniform numbers of one step: 2 * 1/12.
        assert!((variance - 1.0 / 6.0).abs() < 0.002, "{variance}");
        // Half the values of a triangle lie in the middle 58.6% of it.
        let middle = values.iter().filter(|x| x.abs() < 0.292_893).count();
        assert!((99_000..101_000).contains(&middle), "{middle}");
    }

    #[test]
    fn dither_differs_between_channels() {
        let quiet = vec![1e-5; 1000];
        let mut loud = quiet.clone();
        loud[0] = 1.0;
        let result = master(vec![loud.clone(), loud], 0.5, Depth::Sixteen, 0);
        let (frames, _) = result.samples.as_chunks::<2>();
        assert!(frames.iter().any(|[left, right]| left != right));
    }

    #[test]
    fn folding_reports_only_cancelling_channels() {
        let left = sine(4800, 0.5);
        let inverse: Vec<f64> = left.iter().map(|x| -x).collect();
        let quarter: Vec<f64> = (0..4800).map(|n| 0.5 * (n as f64 * 0.1).cos()).collect();
        let silence = vec![0.0; 4800];
        for (right, warns) in [
            (&left, false),
            (&quarter, false),
            (&silence, false),
            (&inverse, true),
        ] {
            let (mono, loss) = fold_down(&vec![left.clone(), right.clone()]);
            assert_eq!(loss.is_some(), warns);
            assert_eq!(mono.len(), 1);
        }
        assert_eq!(fold_down(&vec![silence.clone(), silence]).1, None);
        let (mono, _) = fold_down(&vec![left.clone(), left.clone()]);
        assert_eq!(mono[0], left);
    }

    #[test]
    fn the_tail_is_measured_at_the_exported_level() {
        // Quiet, so that all of it is under -60 dBFS before normalizing.
        let mut sound = vec![0.0005; 1000];
        sound.extend(vec![0.000_000_4; 1000]);
        let result = master(vec![sound], 1.0, Depth::Sixteen, 0);
        assert_eq!(result.frames, LEAD_IN_FRAMES + 1000 + FADE_OUT_FRAMES);
        assert!(!result.cut);
    }

    #[test]
    fn the_attack_keeps_its_samples() {
        let mut sound = vec![0.0; 2000];
        sound[0] = 1.0;
        sound[500] = -0.5;
        let result = master(vec![sound], 0.5, Depth::TwentyFour, 0);
        let at = |frame: usize| f64::from(result.samples[frame]) / 8_388_608.0;
        assert!((at(LEAD_IN_FRAMES) - 0.5).abs() < 1e-6);
        assert!((at(LEAD_IN_FRAMES + 500) + 0.25).abs() < 1e-6);
        assert!(at(0).abs() < 1e-6);
    }

    #[test]
    fn full_scale_does_not_wrap_around() {
        let result = master(vec![vec![1.0; 1000]], 1.0, Depth::Sixteen, 0);
        assert!(result.cut);
        assert!(result.samples.iter().all(|x| *x >= -1));
        assert_eq!(result.samples.iter().max(), Some(&32767));
    }

    #[test]
    fn rounding_errors_are_not_made_loud() {
        let result = master(vec![vec![1e-8; 100]], 0.9, Depth::Sixteen, 0);
        assert!(result.silent);
        assert_eq!(result.samples, vec![0; SILENT_FRAMES]);
    }
}
