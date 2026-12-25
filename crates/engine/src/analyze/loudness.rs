//! Integrated loudness by ITU-R BS.1770-4.

use crate::master::Channels;

/// Blocks quieter than this never count.
const ABSOLUTE_GATE: f64 = -70.0;

/// Nor do blocks this far below the mean of the others.
const RELATIVE_GATE: f64 = -10.0;

/// A second-order filter, `a0` being 1.
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    fn run(self, samples: &mut [f64]) {
        let [mut z1, mut z2] = [0.0; 2];
        for sample in samples {
            let x = *sample;
            let y = self.b[0] * x + z1;
            z1 = self.b[1] * x - self.a[0] * y + z2;
            z2 = self.b[2] * x - self.a[1] * y;
            *sample = y;
        }
    }
}

/// The K-weighting of the standard: a high shelf, then a high-pass. The
/// standard gives coefficients for 48 kHz only; these formulas give those, and
/// the same filter at other rates.
fn k_weighting(rate: f64) -> [Biquad; 2] {
    let warp = |frequency: f64| (std::f64::consts::PI * frequency / rate).tan();

    let k = warp(1_681.974_450_955_533);
    let q = 0.707_175_236_955_419_6;
    let high = 10f64.powf(3.999_843_853_973_347 / 20.0);
    let band = high.powf(0.499_666_774_154_541_6);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Biquad {
        b: [
            (high + band * k / q + k * k) / a0,
            2.0 * (k * k - high) / a0,
            (high - band * k / q + k * k) / a0,
        ],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
    };

    let k = warp(38.135_470_876_024_44);
    let q = 0.500_327_037_323_877_3;
    let a0 = 1.0 + k / q + k * k;
    let high_pass = Biquad {
        b: [1.0, -2.0, 1.0],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
    };
    [shelf, high_pass]
}

fn loudness(power: f64) -> f64 {
    -0.691 + 10.0 * power.log10()
}

/// The loudness of mono or stereo sound, both channels weighing 1. `None` if
/// there is not one whole block of 400 ms above the absolute gate.
pub fn integrated(channels: &Channels, rate: f64) -> Option<f64> {
    let block = (0.4 * rate).round() as usize;
    let hop = (0.1 * rate).round() as usize;
    let frames = channels.first().map_or(0, Vec::len);
    if frames < block {
        return None;
    }

    // The power of every block, summed over the channels.
    let mut blocks = vec![0.0; (frames - block) / hop + 1];
    for channel in channels {
        let mut weighted = channel.clone();
        for filter in k_weighting(rate) {
            filter.run(&mut weighted);
        }
        for (index, power) in blocks.iter_mut().enumerate() {
            let samples = &weighted[index * hop..][..block];
            *power += samples.iter().map(|x| x * x).sum::<f64>() / block as f64;
        }
    }

    let mean_above = |gate: f64| {
        let loud = blocks.iter().filter(|power| loudness(**power) > gate);
        let (sum, count) = loud.fold((0.0, 0), |(sum, count), power| (sum + power, count + 1));
        (count > 0).then(|| sum / f64::from(count))
    };
    let ungated = mean_above(ABSOLUTE_GATE)?;
    let gate = ABSOLUTE_GATE.max(loudness(ungated) + RELATIVE_GATE);
    mean_above(gate).map(loudness)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_at_48_khz_is_the_one_in_the_standard() {
        let [shelf, high_pass] = k_weighting(48_000.0);
        let close = |ours: &[f64], theirs: &[f64]| {
            for (ours, theirs) in ours.iter().zip(theirs) {
                assert!((ours - theirs).abs() < 1e-9, "{ours} {theirs}");
            }
        };
        close(
            &shelf.b,
            &[
                1.535_124_859_586_97,
                -2.691_696_189_406_38,
                1.198_392_810_852_85,
            ],
        );
        close(&shelf.a, &[-1.690_659_293_182_41, 0.732_480_774_215_85]);
        close(&high_pass.b, &[1.0, -2.0, 1.0]);
        close(&high_pass.a, &[-1.990_047_454_833_98, 0.990_072_250_366_21]);
    }
}
