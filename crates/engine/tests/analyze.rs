//! `analyze` on signals made here, whose measurements are known, and on exports
//! of the installed SuperCollider. Exports are rendered offline, so nothing
//! makes sound.

use std::f64::consts::{SQRT_2, TAU};
use std::fs;
use std::path::Path;

use aion_engine::analyze::{Analysis, MAX_MONO_LOSS_DB, analyze};
use aion_engine::export::{Profile, export};
use aion_engine::report::Error;
use aion_engine::supercollider::SearchEnv;
use aion_engine::wav::{Depth, write_pcm};

const RATE: u32 = 48_000;

/// A WAV of 32-bit floats.
fn float_wav(rate: u32, channels: &[Vec<f64>]) -> Vec<u8> {
    let count = channels.len() as u16;
    let size = (channels[0].len() * channels.len() * 4) as u32;
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + size).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(3u16.to_le_bytes());
    wav.extend(count.to_le_bytes());
    wav.extend(rate.to_le_bytes());
    wav.extend((rate * u32::from(count) * 4).to_le_bytes());
    wav.extend((count * 4).to_le_bytes());
    wav.extend(32u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(size.to_le_bytes());
    for frame in 0..channels[0].len() {
        for channel in channels {
            wav.extend((channel[frame] as f32).to_le_bytes());
        }
    }
    wav
}

fn try_analyze(bytes: &[u8]) -> Result<Analysis, Error> {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("in.wav"), bytes).unwrap();
    analyze(dir.path(), Path::new("in.wav"))
}

#[track_caller]
fn measure(channels: &[Vec<f64>]) -> Analysis {
    try_analyze(&float_wav(RATE, channels)).unwrap()
}

/// `value` of `seconds`, at [`RATE`].
fn signal(seconds: f64, value: impl Fn(f64) -> f64) -> Vec<f64> {
    let frames = (seconds * f64::from(RATE)).round() as usize;
    (0..frames)
        .map(|n| value(n as f64 / f64::from(RATE)))
        .collect()
}

fn sine(seconds: f64, frequency: f64, level: f64) -> Vec<f64> {
    signal(seconds, |t| level * (TAU * frequency * t).sin())
}

fn level(decibels: f64) -> f64 {
    10f64.powf(decibels / 20.0)
}

#[track_caller]
fn close(value: Option<f64>, expected: f64, tolerance: f64) {
    let value = value.expect("a measurement");
    assert!(
        (value - expected).abs() <= tolerance,
        "{value} is not {expected} within {tolerance}"
    );
}

#[test]
fn a_sine_has_known_levels_and_brightness() {
    let result = measure(&[sine(2.0, 997.0, 0.5)]);
    assert_eq!(
        (result.sample_rate, result.channels, result.bits),
        (RATE, 1, 32)
    );
    assert_eq!(result.duration, 2.0);
    // 0.01 dB for peak and RMS, 0.1 LU, 1 Hz.
    close(result.peak_dbfs, -6.0206, 0.01);
    close(result.rms_dbfs, -9.0309, 0.01);
    close(result.lufs, -9.03, 0.1);
    close(result.spectral_centroid_hz, 997.0, 1.0);
    assert_eq!(result.onsets.len(), 1, "{:?}", result.onsets);
    assert!(result.onsets[0] < 0.001);
    assert!(result.dc_offset.abs() < 1e-4);
    close(result.tail_seconds, 2.0, 0.002);
    assert_eq!(result.mono_loss_db, None);
}

#[test]
fn loudness_follows_bs_1770() {
    // The 997 Hz full-scale sine of the standard reads -3.01 in one channel.
    close(measure(&[sine(3.0, 997.0, 1.0)]).lufs, -3.01, 0.1);
    // EBU Tech 3341, case 1: stereo at -23 dBFS reads -23 LUFS.
    let tone = sine(3.0, 1000.0, level(-23.0));
    close(measure(&[tone.clone(), tone.clone()]).lufs, -23.0, 0.1);
    let at_44 = (0..3 * 44_100)
        .map(|n| level(-20.0) * (TAU * 997.0 * f64::from(n) / 44_100.0).sin())
        .collect();
    let result = try_analyze(&float_wav(44_100, &[at_44])).unwrap();
    close(result.lufs, -23.01, 0.1);
    // K-weighting cuts lows and lifts highs.
    let low = measure(&[sine(3.0, 40.0, 0.5)]).lufs.unwrap();
    let high = measure(&[sine(3.0, 8000.0, 0.5)]).lufs.unwrap();
    assert!(low < -13.0 && high > -6.5, "{low} {high}");
}

#[test]
fn loudness_leaves_out_quiet_parts() {
    // Only the loud half counts: silence is under the absolute gate, and 30 dB
    // down is under the relative one. The blocks over the change count in part.
    let half = |quiet: f64| {
        signal(20.0, |t| {
            let gain = if t < 10.0 { level(-20.0) } else { quiet };
            gain * (TAU * 997.0 * t).sin()
        })
    };
    close(measure(&[half(0.0)]).lufs, -23.01, 0.1);
    close(measure(&[half(level(-50.0))]).lufs, -23.01, 0.1);
}

#[test]
fn loudness_needs_a_whole_block() {
    assert_eq!(measure(&[sine(0.399, 997.0, 0.5)]).lufs, None);
    close(measure(&[sine(0.4, 997.0, 0.5)]).lufs, -9.03, 0.1);
    assert_eq!(measure(&[sine(1.0, 997.0, level(-80.0))]).lufs, None);
}

#[test]
fn a_dc_biased_tone_shows_its_offset_and_keeps_its_brightness() {
    let biased: Vec<f64> = sine(1.0, 1000.0, 0.25).iter().map(|x| x - 0.2).collect();
    let result = measure(std::slice::from_ref(&biased));
    assert!(
        (result.dc_offset + 0.2).abs() < 1e-6,
        "{}",
        result.dc_offset
    );
    close(result.peak_dbfs, 20.0 * 0.45f64.log10(), 0.01);
    close(
        result.rms_dbfs,
        10.0 * (0.04f64 + 0.25 * 0.25 / 2.0).log10(),
        0.01,
    );
    close(result.spectral_centroid_hz, 1000.0, 2.0);
    // The channel furthest from 0 is reported, with its sign.
    let other = vec![0.1; biased.len()];
    let result = measure(&[other, biased]);
    assert!(
        (result.dc_offset + 0.2).abs() < 1e-6,
        "{}",
        result.dc_offset
    );

    let flat = measure(&[vec![0.3; 4800]]);
    assert!((flat.dc_offset - 0.3).abs() < 1e-6);
    assert_eq!(flat.spectral_centroid_hz, None);
}

#[test]
fn the_centroid_weighs_frequencies_by_power() {
    let (low, high) = (sine(1.0, 500.0, 0.6), sine(1.0, 5000.0, 0.3));
    let both: Vec<f64> = low.iter().zip(&high).map(|(a, b)| a + b).collect();
    // (4 * 500 + 1 * 5000) / 5
    close(measure(&[both]).spectral_centroid_hz, 1400.0, 5.0);
    close(measure(&[low, high]).spectral_centroid_hz, 1400.0, 5.0);
}

#[test]
fn impulses_are_each_an_onset() {
    let times = [0.0, 0.25, 0.5, 0.56, 1.0];
    let mut clicks = vec![0.0; 72_000];
    for time in times {
        clicks[(time * f64::from(RATE)) as usize] = 0.8;
    }
    let result = measure(&[clicks]);
    assert_eq!(result.onsets.len(), times.len(), "{:?}", result.onsets);
    for (onset, time) in result.onsets.iter().zip(times) {
        // Within 1 ms.
        assert!((onset - time).abs() <= 0.001, "{onset} {time}");
    }
    // From the first of the equal peaks to the last one.
    close(result.tail_seconds, 1.0, 0.001);
}

#[test]
fn one_impulse_is_bright_and_has_no_tail() {
    let mut click = vec![0.0; 24_000];
    click[12_000] = 1.0;
    let result = measure(&[click]);
    close(result.peak_dbfs, 0.0, 0.001);
    // A flat spectrum: half way to half the sample rate.
    close(result.spectral_centroid_hz, 12_000.0, 50.0);
    close(result.tail_seconds, 0.0, 0.001);
    assert_eq!(result.onsets, [0.25]);
    assert_eq!(result.lufs.map(|lufs| lufs.is_finite()), Some(true));
}

#[test]
fn a_decay_has_a_known_tail_and_one_onset() {
    // It falls 60 dB in 6.9 times the time it takes to fall to 37%.
    for (frequency, time) in [(1000.0, 0.1), (50.0, 0.15), (200.0, 0.01)] {
        let decay = signal(2.0, |t| {
            0.9 * (-t / time).exp() * (TAU * frequency * t).sin()
        });
        let result = measure(&[decay]);
        // Within one period and 5 ms.
        let tolerance = 1.0 / frequency + 0.005;
        close(result.tail_seconds, time * 1000f64.ln(), tolerance);
        assert_eq!(result.onsets.len(), 1, "{frequency}: {:?}", result.onsets);
        assert!(result.onsets[0] < 0.005);
    }
}

#[test]
fn hits_over_a_ringing_sound_are_onsets() {
    let hits = [0.1, 0.4, 0.7];
    let ringing = signal(1.2, |t| {
        let since = hits.iter().rev().find(|hit| t >= **hit);
        since.map_or(0.0, |hit| {
            0.8 * (-(t - hit) / 0.1).exp() * (TAU * 150.0 * (t - hit)).sin()
        })
    });
    let result = measure(&[ringing]);
    assert_eq!(result.onsets.len(), 3, "{:?}", result.onsets);
    for (onset, hit) in result.onsets.iter().zip(hits) {
        assert!((onset - hit).abs() <= 0.005, "{onset} {hit}");
    }
}

#[test]
fn a_steady_low_tone_is_one_onset() {
    for frequency in [20.0, 40.0, 100.0] {
        let result = measure(&[sine(1.0, frequency, 0.5)]);
        assert_eq!(result.onsets.len(), 1, "{frequency}: {:?}", result.onsets);
    }
}

#[test]
fn mono_loss_tells_how_the_channels_agree() {
    let tone = sine(1.0, 440.0, 0.5);
    let inverse: Vec<f64> = tone.iter().map(|x| -x).collect();
    let quarter = signal(1.0, |t| 0.5 * (TAU * 440.0 * t).cos());
    let silence = vec![0.0; tone.len()];
    for (right, loss) in [
        (&tone, 0.0),
        // Unrelated channels, and one side only, lose half the power.
        (&quarter, 3.0103),
        (&silence, 3.0103),
        (&inverse, MAX_MONO_LOSS_DB),
    ] {
        let result = measure(&[tone.clone(), right.clone()]);
        assert_eq!(result.channels, 2);
        close(result.mono_loss_db, loss, 0.01);
    }
    // Anti-phase channels are still measured, not folded away.
    let result = measure(&[tone, inverse]);
    close(result.rms_dbfs, 20.0 * (0.5 / SQRT_2).log10(), 0.01);
    close(result.spectral_centroid_hz, 440.0, 1.0);
}

#[test]
fn whole_numbers_of_16_and_24_bits_read_the_same() {
    for (depth, bits) in [(Depth::Sixteen, 16), (Depth::TwentyFour, 24)] {
        let full = f64::from(depth.full_scale());
        let samples: Vec<i32> = sine(1.0, 997.0, 0.5)
            .iter()
            .flat_map(|x| {
                let whole = (x * full).round() as i32;
                [whole, -whole]
            })
            .collect();
        let wav = write_pcm(RATE, 2, depth, &samples).unwrap();
        let result = try_analyze(&wav).unwrap();
        assert_eq!((result.bits, result.channels), (bits, 2));
        close(result.peak_dbfs, -6.0206, 0.01);
        close(result.rms_dbfs, -9.0309, 0.01);
        close(result.spectral_centroid_hz, 997.0, 1.0);
        close(result.mono_loss_db, MAX_MONO_LOSS_DB, 0.0);
    }
}

#[test]
fn silence_and_an_empty_file_have_no_levels() {
    for frames in [0, 1, 48_000] {
        let result = measure(&[vec![0.0; frames], vec![0.0; frames]]);
        assert_eq!(
            (result.peak_dbfs, result.rms_dbfs, result.lufs),
            (None, None, None)
        );
        assert_eq!(result.spectral_centroid_hz, None);
        assert_eq!(result.tail_seconds, None);
        assert_eq!(result.onsets, [0.0; 0]);
        assert_eq!(result.dc_offset, 0.0);
        assert_eq!(result.mono_loss_db, Some(0.0));
        assert_json_safe(&result);
    }
}

#[test]
fn files_that_cannot_be_analyzed_are_refused() {
    let nan = float_wav(RATE, &[vec![0.0, f64::NAN]]);
    assert_eq!(try_analyze(&nan).unwrap_err().code, "wav_not_finite");
    let surround = float_wav(RATE, &vec![vec![0.0]; 6]);
    assert_eq!(try_analyze(&surround).unwrap_err().code, "wav_unsupported");
    let slow = float_wav(100, &[vec![0.0]]);
    assert_eq!(try_analyze(&slow).unwrap_err().code, "wav_unsupported");
    let text = try_analyze(b"not audio").unwrap_err();
    assert_eq!(text.code, "wav_unsupported");
    let missing = analyze(Path::new("."), Path::new("missing.wav")).unwrap_err();
    assert_eq!(missing.code, "wav_unreadable");
}

/// Every number is there as a number: JSON has no NaN or infinity, and they
/// would be written as `null`.
#[track_caller]
fn assert_json_safe(result: &Analysis) {
    let numbers = [
        Some(result.duration),
        result.peak_dbfs,
        result.rms_dbfs,
        result.lufs,
        result.spectral_centroid_hz,
        Some(result.dc_offset),
        result.tail_seconds,
        result.mono_loss_db,
    ];
    let numbers = numbers.into_iter().flatten().chain(result.onsets.clone());
    for number in numbers {
        assert!(number.is_finite(), "{result:?}");
    }
}

#[test]
fn exports_give_finite_results() {
    let engine = r#"SynthDef(\hit, { |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1,
	freq = 440, noise = 0, right = 1|
	var sig;
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	sig = SinOsc.ar(freq) + (WhiteNoise.ar * noise);
	sig = sig * EnvGen.ar(Env.perc(0.001, 0.6), doneAction: 2);
	Out.ar(out, sig * amp * [1, right]);
}, metadata: (specs: (freq: [20, 20000, \exp], noise: [0, 1], right: [-1, 1])))
"#;
    let js = r#"
export const tone = sound("hit")
export const noisy = sound("hit", { noise: 1, amp: 1 })
export const silent = sound("hit", { amp: 0 })
export const wide = sound("hit", { right: -1, noise: 0.2 })
"#;
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    fs::create_dir(dir.path().join("engines")).unwrap();
    write("aion.json", r#"{"sc_version": "3.14.1"}"#);
    write("engines/hit.scd", engine);
    write("main.js", js);

    for (profile, channels, bits) in [(Profile::Digitakt1, 1, 16), (Profile::Stereo, 2, 24)] {
        let env = SearchEnv::from_process();
        let (exported, diagnostics) =
            export(dir.path(), &env, Path::new("main.js"), None, profile).unwrap();
        assert_eq!(exported.sounds.len(), 4, "{diagnostics:?}");
        for sound in &exported.sounds {
            let result = analyze(dir.path(), Path::new(&sound.path)).unwrap();
            assert_json_safe(&result);
            assert_eq!((result.channels, result.bits), (channels, bits));
            assert_eq!(result.duration, sound.duration);
            // Opposite channels leave nothing in the mono export.
            if sound.name == "silent" || (sound.name == "wide" && channels == 1) {
                assert_eq!(result.peak_dbfs, None);
                continue;
            }
            if sound.name == "wide" {
                // Not quite opposite, as each channel has its own dither.
                assert!(result.mono_loss_db.unwrap() > 60.0, "{result:?}");
            }
            // Exports are normalized to -0.5 dBFS.
            close(result.peak_dbfs, -0.5, 0.01);
            assert!(result.rms_dbfs.is_some() && result.lufs.is_some());
            assert!(result.tail_seconds.unwrap() > 0.1, "{result:?}");
            assert_eq!(result.onsets.len(), 1, "{}: {result:?}", sound.name);
            assert_eq!(result.mono_loss_db.is_some(), channels == 2);
        }
    }
}
