//! Finding where hits and notes start, from jumps in level.

use std::collections::VecDeque;

use crate::master::Channels;

/// How long the level takes to fall to 37%. It holds the level over the gaps
/// between the peaks of a low tone, so that they are not taken for hits.
const RELEASE_SECONDS: f64 = 0.05;

/// An onset is a level at least twice what it was this long before.
const LOOK_BACK_SECONDS: f64 = 0.01;
const RISE: f64 = 2.0;

/// Onsets closer together than this count as one.
const MIN_GAP_SECONDS: f64 = 0.05;

/// Quieter than this is no onset: -40 dB from the peak of the file, and
/// -60 dBFS.
const RANGE: f64 = 1e-2;
const FLOOR: f64 = 1e-3;

/// The start of every onset, in seconds. A hit that is under 6 dB louder than
/// what still rings, or a slow fade-in, is not one.
pub fn find(channels: &Channels, rate: f64) -> Vec<f64> {
    let gate = (crate::master::peak(channels) * RANGE).max(FLOOR);
    let fall = (-1.0 / (RELEASE_SECONDS * rate)).exp();
    let look_back = (LOOK_BACK_SECONDS * rate).round() as usize;
    let min_gap = (MIN_GAP_SECONDS * rate).round() as usize;

    let frames = channels.first().map_or(0, Vec::len);
    let mut earlier = VecDeque::from(vec![0.0; look_back]);
    let mut level = 0.0f64;
    let mut rising = false;
    let mut last = None;
    let mut onsets = Vec::new();
    for frame in 0..frames {
        let loudest = channels
            .iter()
            .fold(0.0f64, |most, channel| most.max(channel[frame].abs()));
        level = loudest.max(level * fall);
        earlier.push_back(level);
        let before = earlier.pop_front().unwrap_or_default();
        let jumped = level >= gate && level > RISE * before;
        if jumped && !rising && last.is_none_or(|last| frame - last >= min_gap) {
            onsets.push(frame as f64 / rate);
            last = Some(frame);
        }
        rising = jumped;
    }
    onsets
}
