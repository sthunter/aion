//! The spectral centroid, a measure of how bright a sound is.

use std::f64::consts::TAU;

use crate::master::Channels;

/// Samples in one transform. At 48 kHz its bins are 11.7 Hz apart.
const SIZE: usize = 4096;

/// With this step every sample weighs the same in the sum of Hann windows.
const HOP: usize = SIZE / 4;

/// Changes smaller than this, -120 dBFS, are rounding errors.
const SILENCE_LEVEL: f64 = 1e-6;

/// The mean frequency of the power of the whole sound, summed over its
/// channels. `None` if nothing changes.
pub fn centroid(channels: &Channels, rate: f64) -> Option<f64> {
    let window: Vec<f64> = (0..SIZE)
        .map(|n| 0.5 - 0.5 * (TAU * n as f64 / SIZE as f64).cos())
        .collect();
    let mut power = vec![0.0; SIZE / 2 + 1];
    let mut moves = false;
    for channel in channels {
        let mean = super::mean(channel);
        if channel.iter().all(|x| (x - mean).abs() < SILENCE_LEVEL) {
            continue;
        }
        moves = true;
        // Zeros before and after, so that the edges count in full.
        let lead = SIZE - HOP;
        for start in (0..channel.len() + lead).step_by(HOP) {
            let mut real: Vec<f64> = (0..SIZE)
                .map(|n| {
                    let at = (start + n).checked_sub(lead);
                    let sample = at.and_then(|at| channel.get(at));
                    sample.map_or(0.0, |sample| (sample - mean) * window[n])
                })
                .collect();
            let mut imaginary = vec![0.0; SIZE];
            fft(&mut real, &mut imaginary);
            for (bin, power) in power.iter_mut().enumerate() {
                *power += real[bin] * real[bin] + imaginary[bin] * imaginary[bin];
            }
        }
    }
    if !moves {
        return None;
    }
    // Bin 0 is the offset, which is no frequency.
    let bins = power.iter().enumerate().skip(1);
    let (weighted, total) = bins.fold((0.0, 0.0), |(weighted, total), (bin, power)| {
        (weighted + bin as f64 * power, total + power)
    });
    (total > 0.0).then(|| weighted / total * rate / SIZE as f64)
}

/// A radix-2 Fourier transform in place. The length is a power of two.
fn fft(real: &mut [f64], imaginary: &mut [f64]) {
    let size = real.len();
    // Put each value where its index reads backwards in binary.
    let mut to = 0;
    for from in 1..size {
        let mut bit = size / 2;
        while to & bit != 0 {
            to ^= bit;
            bit /= 2;
        }
        to |= bit;
        if from < to {
            real.swap(from, to);
            imaginary.swap(from, to);
        }
    }
    let mut length = 2;
    while length <= size {
        for offset in 0..length / 2 {
            let (sin, cos) = (-TAU * offset as f64 / length as f64).sin_cos();
            for low in (offset..size).step_by(length) {
                let high = low + length / 2;
                let re = real[high] * cos - imaginary[high] * sin;
                let im = real[high] * sin + imaginary[high] * cos;
                real[high] = real[low] - re;
                imaginary[high] = imaginary[low] - im;
                real[low] += re;
                imaginary[low] += im;
            }
        }
        length *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transform_matches_the_sum_that_defines_it() {
        let input: Vec<f64> = (0..16).map(|n| ((n * n) % 7) as f64 - 3.0).collect();
        let mut real = input.clone();
        let mut imaginary = vec![0.0; 16];
        fft(&mut real, &mut imaginary);
        for bin in 0..16 {
            let terms = input.iter().enumerate();
            let (re, im) = terms.fold((0.0, 0.0), |(re, im), (n, x)| {
                let (sin, cos) = (-TAU * (bin * n) as f64 / 16.0).sin_cos();
                (re + x * cos, im + x * sin)
            });
            assert!((real[bin] - re).abs() < 1e-9);
            assert!((imaginary[bin] - im).abs() < 1e-9);
        }
    }
}
