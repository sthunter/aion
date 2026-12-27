//! The safety bus, offline with `scsynth -N` and in a live `scsynth`.
//!
//! Nothing here makes sound: [`boot`] is the only way that a test starts live
//! audio, and it sets `AION_SILENT=1` first.

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use aion_engine::config::Config;
use aion_engine::engines::Compiler;
use aion_engine::live::bus::{self, CEILING};
use aion_engine::live::{Event, Levels, Live, Preview, SILENT_VAR};
use aion_engine::osc::{Arg, message, parse};
use aion_engine::pattern::Params;
use aion_engine::report::Error;
use aion_engine::sclang::Limits;
use aion_engine::supercollider::{Installation, SearchEnv, resolve};
use aion_engine::wav::read_float;
use tempfile::TempDir;

/// A sine at the level `amp` plus the constant `dc`, for `length` seconds. The
/// right channel is `right` times the left one.
/// From 0.5 to 0.6 seconds, `fault` replaces it with something harmful.
const TONE: &str = r#"SynthDef(\tone, { |out = 0, amp = 0.3, seed = 0, voice = 0, gate = 1,
	freq = 440, dc = 0, fault = 0, length = 2, right = 1|
	var time = Line.ar(0, length, length, doneAction: 2);
	var sig = SinOsc.ar(freq, 0, amp) + dc;
	var zero = DC.ar(0);
	var faults = [
		sig,
		zero / zero, // NaN
		DC.ar(1) / zero, // infinity
		DC.ar(-1) / zero,
		DC.ar(1e30), // finite, but too large to calculate with
		LFPulse.ar(1000, 0, 0.5, 2, -1) * 3e38,
		LFNoise0.ar(4000) * 1e10
	];
	var during = (time >= 0.5) * (time < 0.6);
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, Select.ar(during * fault, faults) * [1, right]);
}, metadata: (specs: (
	amp: [0, 100], freq: [10, 20000, \exp], dc: [-1, 1], fault: [0, 6], length: [0.1, 60],
	right: [-1, 1]
)))
"#;

const FAULTS: usize = 6;

/// Records the hardware output and the bus that voices play to, for as long as
/// the buffer lasts.
const PROBE: &str = r#"SynthDef(\probe, { |out = 0, amp = 0, seed = 0, voice = 0, gate = 1, voices = 0|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	RecordBuf.ar(In.ar(0, 2) ++ In.ar(voices, 2), 0, loop: 0, doneAction: 2);
	Out.ar(out, Silent.ar ! 2);
}, metadata: (specs: (voices: [0, 1000])))
"#;

/// When it ends, it frees the group that it is in and everything else there.
const GREEDY: &str = r#"SynthDef(\greedy, { |out = 0, amp = 0, seed = 0, voice = 0, gate = 1|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Line.kr(0, 1, 0.1, doneAction: 14);
	Out.ar(out, SinOsc.ar(440, 0, amp) ! 2);
})
"#;

/// A tone and a comb of it 200 seconds long, which takes 64 MB of real-time
/// memory. It ends after `length` seconds.
const LONG: &str = r#"SynthDef(\long, { |out = 0, amp = 0.3, seed = 0, voice = 0, gate = 1, length = 1|
	var sig = SinOsc.ar(440, 0, amp);
	Line.kr(0, 1, length, doneAction: 2);
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, (sig + CombN.ar(sig, 200, 200, 1)) ! 2);
}, metadata: (specs: (amp: [0, 1], length: [0.1, 60])))
"#;

/// White noise for `length` seconds.
const HISS: &str = r#"SynthDef(\hiss, { |out = 0, amp = 0.3, seed = 0, voice = 0, gate = 1, length = 0.25|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Line.kr(0, 1, length, doneAction: 2);
	Out.ar(out, WhiteNoise.ar(amp) * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2) ! 2);
}, metadata: (specs: (length: [0.01, 60])))
"#;

const RATE: usize = 48000;

fn installation() -> Installation {
    Installation {
        binaries: resolve(None, &SearchEnv::from_process()).expect("SuperCollider is installed"),
        sclang_version: "test".to_owned(),
        scsynth_version: "test".to_owned(),
    }
}

/// The compiled test engines.
struct Defs {
    tone: Vec<u8>,
    probe: Vec<u8>,
    greedy: Vec<u8>,
    long: Vec<u8>,
    hiss: Vec<u8>,
    /// For the files of a test.
    dir: TempDir,
}

fn defs() -> Defs {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("engines")).unwrap();
    fs::write(dir.path().join("engines/tone.scd"), TONE).unwrap();
    fs::write(dir.path().join("engines/probe.scd"), PROBE).unwrap();
    fs::write(dir.path().join("engines/greedy.scd"), GREEDY).unwrap();
    fs::write(dir.path().join("engines/long.scd"), LONG).unwrap();
    fs::write(dir.path().join("engines/hiss.scd"), HISS).unwrap();
    let build = Compiler::new(dir.path(), &installation(), Limits::default()).build();
    assert_eq!(build.unwrap().diagnostics, []);
    let compiled = |name: &str| fs::read(dir.path().join(".cache").join(name)).unwrap();
    Defs {
        tone: compiled("tone.scsyndef"),
        probe: compiled("probe.scsyndef"),
        greedy: compiled("greedy.scsyndef"),
        long: compiled("long.scsyndef"),
        hiss: compiled("hiss.scsyndef"),
        dir,
    }
}

fn params(values: &[(&str, f64)]) -> Params {
    let values = values.iter();
    values.map(|(name, x)| ((*name).to_owned(), *x)).collect()
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |peak, x| peak.max(x.abs()))
}

fn mean(samples: &[f32]) -> f64 {
    samples.iter().map(|x| f64::from(*x)).sum::<f64>() / samples.len() as f64
}

/// Two seconds of what the hardware would get from a tone behind the safety
/// bus: one channel, as both must be the same.
fn through_bus(defs: &Defs, silent: bool, tone: &[(&str, f64)]) -> Vec<f32> {
    let [left, right] = both_through_bus(defs, Preview::Stereo, silent, tone);
    for (left, right) in left.iter().zip(&right) {
        assert!(left == right || left.is_nan() && right.is_nan());
    }
    left
}

/// Like [`through_bus`], with the left and the right channel.
fn both_through_bus(
    defs: &Defs,
    preview: Preview,
    silent: bool,
    tone: &[(&str, f64)],
) -> [Vec<f32>; 2] {
    tone_pattern(defs, preview, silent, tone, RATE, &[0])
}

fn tone_pattern(
    defs: &Defs,
    preview: Preview,
    silent: bool,
    tone: &[(&str, f64)],
    rate: usize,
    starts: &[u32],
) -> [Vec<f32>; 2] {
    // A score: bundles of one message, each after its size.
    let mut score = Vec::new();
    let mut add = |seconds: u32, message: Vec<u8>| {
        score.extend((message.len() as i32 + 20).to_be_bytes());
        score.extend(b"#bundle\0");
        score.extend((u64::from(seconds) << 32).to_be_bytes());
        score.extend((message.len() as i32).to_be_bytes());
        score.extend(message);
    };
    for message in bus::setup(preview, silent) {
        add(0, message);
    }
    add(0, message("/d_recv", &[Arg::Blob(&defs.tone)]));
    let mut voice = vec![
        Arg::Text("tone"),
        Arg::Int(1000),
        Arg::Int(0),
        Arg::Int(bus::VOICE_GROUP),
        Arg::Text("out"),
        Arg::Int(bus::VOICE_BUS),
    ];
    for (name, value) in tone {
        voice.extend([Arg::Text(name), Arg::Float(*value as f32)]);
    }
    for &start in starts {
        add(start, message("/s_new", &voice));
    }
    add(2, message("/g_dumpTree", &[Arg::Int(0), Arg::Int(0)]));
    // scsynth 3.14.1 crashes if a limiter still runs when it finishes.
    add(3, message("/g_deepFree", &[Arg::Int(0)]));

    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("score.osc"), score).unwrap();
    let output = Command::new(installation().binaries.scsynth)
        .args([
            "-N",
            "score.osc",
            "_",
            "out.wav",
            &rate.to_string(),
            "WAV",
            "float",
        ])
        .args(["-i", "0", "-o", "2", "-D", "0"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let posted = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{}: {posted}", output.status);
    assert!(posted.contains("aion-master"), "{posted}");
    assert!(!posted.contains("FAILURE"), "{posted}");

    let wav = read_float(&fs::read(dir.path().join("out.wav")).unwrap()).unwrap();
    assert_eq!((wav.rate as usize, wav.channels), (rate, 2));
    let frames = wav.samples.as_chunks::<2>().0;
    assert!(frames.len() >= 2 * rate);
    [0, 1].map(|channel| frames.iter().map(|frame| frame[channel]).collect())
}

#[test]
fn two_beats_at_60_bpm_keep_their_pitch_and_spacing_through_the_live_bus() {
    let defs = defs();
    for rate in [44100, 48000] {
        let [left, _] = tone_pattern(
            &defs,
            Preview::Stereo,
            false,
            &[("freq", 440.0), ("length", 0.75)],
            rate,
            &[0, 1],
        );
        for beat in left.chunks_exact(rate).take(2) {
            // Allow one control block either side of the limiter's 20 ms delay.
            let onset = beat.iter().position(|x| x.abs() > 0.01).unwrap();
            assert!(onset.abs_diff(rate / 50) <= 64, "{rate}: {onset}");
            let half_second = &beat[rate / 10..rate * 6 / 10];
            let cycles = half_second
                .windows(2)
                .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
                .count();
            assert!(cycles.abs_diff(220) <= 1, "{rate}: {cycles}");
        }
    }
}

/// The samples between two times in seconds.
fn between(samples: &[f32], from: f64, to: f64) -> &[f32] {
    &samples[(from * RATE as f64) as usize..(to * RATE as f64) as usize]
}

#[test]
fn offline_bad_values_are_replaced_and_normal_audio_resumes() {
    let defs = defs();
    let clean = through_bus(&defs, false, &[]);
    assert!((peak(between(&clean, 0.1, 2.0)) - 0.3).abs() < 0.001);

    for fault in 1..=FAULTS {
        let output = through_bus(&defs, false, &[("fault", fault as f64)]);
        assert!(output.iter().all(|x| x.is_finite()), "fault {fault}");
        assert!(peak(&output) <= CEILING, "fault {fault}: {}", peak(&output));
        // Up to the fault, and well after it, the tone is as if nothing had
        // happened.
        for (from, to) in [(0.0, 0.5), (1.5, 2.0)] {
            let pairs = between(&output, from, to)
                .iter()
                .zip(between(&clean, from, to));
            let differences: Vec<_> = pairs.map(|(a, b)| a - b).collect();
            let difference = peak(&differences);
            assert!(difference < 0.002, "fault {fault}: {difference}");
        }
        // NaN and infinity become silence, within the bus's delay of 20 ms.
        if fault <= 3 {
            assert!(peak(between(&output, 0.55, 0.6)) < 0.01, "fault {fault}");
            assert!(peak(between(&output, 0.65, 0.75)) > 0.29, "fault {fault}");
        }
    }
}

#[test]
fn offline_dc_is_removed_but_low_notes_are_kept() {
    let defs = defs();
    let output = through_bus(&defs, false, &[("dc", 0.4), ("freq", 40.0)]);
    let settled = between(&output, 1.0, 2.0);
    assert!(mean(settled).abs() < 0.001, "{}", mean(settled));
    // Within 0.1 dB.
    assert!(
        (peak(settled) / 0.3 - 1.0).abs() < 0.0116,
        "{}",
        peak(settled)
    );
}

#[test]
fn offline_peaks_are_held_at_the_ceiling() {
    let defs = defs();
    for amp in [1.0, 4.0, 100.0] {
        let output = through_bus(&defs, false, &[("amp", amp)]);
        assert!(peak(&output) <= CEILING, "{amp}: {}", peak(&output));
        let steady = between(&output, 0.5, 2.0);
        let loud = peak(steady);
        assert!(loud > 0.98 * CEILING, "{amp}: {loud}");
        // Turned down, not clipped: it still has the RMS of a sine.
        let power = steady.iter().map(|x| x * x).sum::<f32>() / steady.len() as f32;
        let shape = power.sqrt() / loud * 2f32.sqrt();
        assert!((shape - 1.0).abs() < 0.01, "{amp}: {shape}");
    }
}

#[test]
fn offline_the_digitakt_preview_is_mono() {
    let defs = defs();
    // The average of the channels, as in an export. Opposite ones cancel out.
    for (right, level) in [(1.0, 0.3), (0.5, 0.225), (0.0, 0.15), (-1.0, 0.0)] {
        // Also while the limiter works.
        for loudness in [1.0, 10.0] {
            let tone = [("amp", 0.3 * loudness), ("right", right)];
            let preview = Preview::Digitakt;
            let [left, right_channel] = both_through_bus(&defs, preview, false, &tone);
            assert!(left == right_channel, "{right}");
            let expected = (level * loudness).min(CEILING.into()) as f32;
            let heard = peak(between(&left, 0.5, 2.0));
            assert!((heard - expected).abs() < 0.01, "{right}: {heard}");
        }
    }
    let tone = [("right", 0.5)];
    let [left, right] = both_through_bus(&defs, Preview::Stereo, false, &tone);
    let levels = [left, right].map(|channel| peak(between(&channel, 0.5, 2.0)));
    assert!((levels[0] - 0.3).abs() < 0.001, "{levels:?}");
    assert!((levels[1] - 0.15).abs() < 0.001, "{levels:?}");
}

#[test]
fn offline_silent_mode_gives_only_zeros() {
    let defs = defs();
    assert!(peak(&through_bus(&defs, false, &[])) > 0.29);
    let muted = through_bus(&defs, true, &[]);
    assert!(muted.iter().all(|x| *x == 0.0));
}

/// Starts live audio, muted.
fn try_boot(
    config: &Config,
    installation: &Installation,
) -> Result<(Live, Receiver<Event>), Error> {
    static MUTE: Once = Once::new();
    // SAFETY: nothing in this program reads the environment other than through
    // the standard library, which locks it.
    MUTE.call_once(|| unsafe { std::env::set_var(SILENT_VAR, "1") });
    let (live, events) = Live::start(config, installation, Preview::Stereo, Arc::default())?;
    assert!(live.is_silent());
    Ok((live, events))
}

fn config(device: Option<&str>) -> Config {
    Config {
        sc_version: "3.14.1".to_owned(),
        headroom_dbfs: -0.5,
        audio_device: device.map(str::to_owned),
        midi_device: None,
        midi_offset_ms: 0.0,
        sc_path: None,
    }
}

fn boot(defs: &Defs) -> (Live, Receiver<Event>) {
    let (live, events) = try_boot(&config(None), &installation()).unwrap();
    live.load("tone", &defs.tone).unwrap();
    live.load("probe", &defs.probe).unwrap();
    live.load("greedy", &defs.greedy).unwrap();
    (live, events)
}

/// The first event that `pick` takes.
#[track_caller]
fn expect<T>(events: &Receiver<Event>, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = events
            .recv_timeout(left)
            .unwrap_or_else(|e| panic!("{e} after {seen:?}"));
        if let Some(found) = pick(&event) {
            return found;
        }
        if !matches!(event, Event::Levels(_) | Event::Loudest(_)) {
            seen.push(event);
        }
    }
}

/// Waits until the meter shows a tone at the level 0.3.
#[track_caller]
fn expect_tone(events: &Receiver<Event>) {
    expect(events, |event| match event {
        Event::Levels(Levels { peak, rms }) => {
            let near = |x: f32, level: f32| (x - level).abs() < 0.01;
            let both = peak.iter().all(|x| near(*x, 0.3)) && rms.iter().all(|x| near(*x, 0.212));
            both.then_some(())
        }
        _ => None,
    });
}

/// Waits until every voice but `left` of them has ended, together with
/// everything that was made for it.
#[track_caller]
fn expect_voices(live: &Live, left: i32) {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket
        .connect((Ipv4Addr::LOCALHOST, live.port().unwrap()))
        .unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        socket.send(&message("/status", &[])).unwrap();
        let mut packet = [0; 4096];
        let size = socket.recv(&mut packet).unwrap();
        let status = parse(&packet[..size]).unwrap();
        let count = |at: usize| status.args[at].int().unwrap();
        // Besides the voices, there are the master synth, the root group and
        // the group of all voices.
        let (synths, groups) = (count(2) - 1, count(3) - 2);
        if (synths, groups) == (left, left) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{synths} synths and {groups} groups, not {left}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Stops the server. It must have had nothing to report but levels and the
/// starts and ends of voices.
#[track_caller]
fn assert_no_problems(live: Live, events: &Receiver<Event>) {
    drop(live);
    let rest: Vec<_> = events
        .iter()
        .filter(|event| {
            !matches!(
                event,
                Event::Levels(_) | Event::Loudest(_) | Event::Started(_) | Event::Ended(_)
            )
        })
        .collect();
    assert_eq!(rest, []);
}

/// The node ID of [`PROBE`].
const PROBE_ID: i32 = 900;

/// Records half a second of the hardware output and of the voices, as another
/// client of the server.
fn record(live: &Live, defs: &Defs) -> [Vec<f32>; 2] {
    record_while(live, defs, || {})
}

/// Like [`record`], and calls `play` once the recording runs.
fn record_while(live: &Live, defs: &Defs, play: impl FnOnce()) -> [Vec<f32>; 2] {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket
        .connect((Ipv4Addr::LOCALHOST, live.port().unwrap()))
        .unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let send = |address: &str, args: &[Arg]| {
        socket.send(&message(address, args)).unwrap();
    };
    let wait = |address: &str| {
        let mut packet = [0; 4096];
        loop {
            let size = socket.recv(&mut packet).expect(address);
            let reply = parse(&packet[..size]).unwrap();
            assert_ne!(reply.address, "/fail", "{reply:?}");
            // Voices start and end as well.
            let other = address.starts_with("/n_") && reply.args[0].int() != Some(PROBE_ID);
            if reply.address == address && !other {
                return reply;
            }
        }
    };

    send("/notify", &[Arg::Int(1)]);
    wait("/done");
    send("/status", &[]);
    let rate = wait("/status.reply").args[7].number().unwrap();
    let frames = (rate / 2.0).round() as i32;
    send("/b_alloc", &[Arg::Int(0), Arg::Int(frames), Arg::Int(4)]);
    wait("/done");
    let probe = [
        Arg::Text("probe"),
        Arg::Int(PROBE_ID),
        // After everything else, so also after the master synth.
        Arg::Int(1),
        Arg::Int(0),
        Arg::Text("out"),
        Arg::Int(200),
        Arg::Text("voices"),
        Arg::Int(bus::VOICE_BUS),
    ];
    send("/s_new", &probe);
    wait("/n_go");
    play();
    // The recording ends with the probe.
    wait("/n_end");
    let path = defs.dir.path().join("recorded.wav");
    let file = Arg::Text(path.to_str().unwrap());
    let kind = [Arg::Text("wav"), Arg::Text("float")];
    send("/b_write", &[Arg::Int(0), file, kind[0], kind[1]]);
    wait("/done");
    send("/notify", &[Arg::Int(0)]);

    let wav = read_float(&fs::read(path).unwrap()).unwrap();
    assert_eq!((wav.samples.len(), wav.channels), (4 * frames as usize, 4));
    let (hardware, voices) = wav.samples.as_chunks::<4>().0.iter().fold(
        (Vec::new(), Vec::new()),
        |(mut hardware, mut voices), [a, b, c, d]| {
            hardware.extend([*a, *b]);
            voices.extend([*c, *d]);
            (hardware, voices)
        },
    );
    [hardware, voices]
}

fn is_running(pid: u32) -> bool {
    let mut kill = Command::new("/bin/sh");
    kill.args(["-c", "kill -0 \"$0\" 2>/dev/null", &pid.to_string()]);
    kill.status().unwrap().success()
}

/// Ends a process that this test started as a crash would.
#[track_caller]
fn kill(pid: u32) {
    let mut kill = Command::new("/bin/kill");
    kill.args(["-9", &pid.to_string()]);
    assert!(kill.status().unwrap().success());
}

/// Writes a shell script that stands in for `scsynth`.
fn executable(dir: &Path, script: &str) -> PathBuf {
    let path = dir.join("scsynth");
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[track_caller]
fn assert_ends(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while is_running(pid) {
        assert!(Instant::now() < deadline, "scsynth {pid} is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[track_caller]
fn assert_muted(live: &Live, defs: &Defs) {
    let [hardware, voices] = record(live, defs);
    assert!((peak(&voices) - 0.3).abs() < 0.001, "{}", peak(&voices));
    assert!(hardware.iter().all(|x| *x == 0.0), "{}", peak(&hardware));
}

#[test]
fn silent_mode_mutes_the_hardware_but_not_the_meter() {
    let defs = defs();
    let (live, events) = boot(&defs);
    // The hardware's bus is 0, which a voice must not be able to choose.
    let tone = params(&[("length", 60.0), ("out", 0.0)]);
    live.play("tone", &tone, 0).unwrap();
    expect_tone(&events);
    assert_muted(&live, &defs);
}

#[test]
fn a_voice_that_cannot_play_is_reported() {
    let defs = defs();
    let (live, events) = boot(&defs);
    live.play("nothing", &Params::new(), 0).unwrap();
    let problem = expect(&events, |event| match event {
        Event::Problem(problem) => Some(problem.clone()),
        _ => None,
    });
    assert!(problem.contains("not found"), "{problem}");
    // Nothing is left of it, and nothing else is reported: scsynth has a second
    // line about the missing SynthDef.
    expect_voices(&live, 0);
    drop(live);
    for event in events {
        let about_synthdef =
            matches!(&event, Event::Problem(problem) if problem.contains("SynthDef"));
        assert!(
            about_synthdef || matches!(event, Event::Levels(_) | Event::Loudest(_)),
            "{event:?}"
        );
    }
}

#[test]
fn a_crash_is_reported_and_the_server_comes_back() {
    let defs = defs();
    let (live, events) = boot(&defs);
    let first = live.pid().unwrap();
    kill(first);

    let reason = expect(&events, |event| match event {
        Event::Crashed(reason) => Some(reason.clone()),
        _ => None,
    });
    assert!(reason.contains("signal 9"), "{reason}");
    expect(&events, |event| (*event == Event::Recovered).then_some(()));
    assert!(!is_running(first));
    let second = live.pid().unwrap();
    assert_ne!(first, second);

    // The master synth and the engines are back, and it is still silent.
    live.play("tone", &params(&[("length", 60.0)]), 0).unwrap();
    expect_tone(&events);
    assert_muted(&live, &defs);

    // It quits by itself, with its voice and the master synth still running.
    assert_no_problems(live, &events);
    assert!(!is_running(second));
}

#[test]
fn a_voice_that_frees_its_group_affects_no_other_voice() {
    let defs = defs();
    let (live, events) = boot(&defs);
    let tone = params(&[("length", 60.0)]);
    live.play("tone", &tone, 0).unwrap();
    live.play("greedy", &Params::new(), 0).unwrap();
    // The voice that was already there still sounds.
    expect_voices(&live, 1);
    assert_muted(&live, &defs);
    // Later voices play as well.
    live.play("tone", &tone, 0).unwrap();
    expect_voices(&live, 2);
    assert_no_problems(live, &events);
}

/// One voice at a time. All of them together would not fit in the memory, so
/// each also has to give back what it had.
#[test]
fn voices_with_a_200_second_delay_play_without_running_out_of_memory() {
    let defs = defs();
    let (live, events) = boot(&defs);
    live.load("long", &defs.long).unwrap();
    for _ in 0..6 {
        let voice = live.play("long", &Params::new(), 0).unwrap();
        // A unit without its memory is posted as a problem, and plays on.
        expect(&events, |event| {
            assert!(!matches!(event, Event::Problem(_)), "{event:?}");
            (*event == Event::Ended(voice)).then_some(())
        });
    }
    assert_no_problems(live, &events);
}

/// The value of a control of a voice that sounds now.
fn control(live: &Live, voice: i32, name: &str) -> f64 {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket
        .connect((Ipv4Addr::LOCALHOST, live.port().unwrap()))
        .unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let ask = [Arg::Int(voice), Arg::Text(name)];
    socket.send(&message("/s_get", &ask)).unwrap();
    let mut packet = [0; 4096];
    let size = socket.recv(&mut packet).unwrap();
    let reply = parse(&packet[..size]).unwrap();
    assert_eq!(reply.address, "/n_set", "{reply:?}");
    reply.args[2].number().unwrap()
}

#[test]
fn a_live_voice_keeps_its_noise_while_others_start() {
    let defs = defs();
    let (live, events) = boot(&defs);
    live.load("hiss", &defs.hiss).unwrap();
    let silent = |length| params(&[("amp", 0.0), ("length", length)]);
    let started = |voice| expect(&events, |e| (*e == Event::Started(voice)).then_some(()));

    let numbers = [(); 3].map(|()| {
        // A sound cannot choose the number.
        let held = params(&[("amp", 0.0), ("length", 60.0), ("voice", 9.0)]);
        let voice = live.play("hiss", &held, 0).unwrap();
        started(voice);
        control(&live, voice, "voice")
    });
    assert_eq!(numbers, [0.0, 1.0, 2.0]);

    // From here on, the numbers are above the 64 generators that scsynth has by
    // default. It ignores a higher one, so the voices would share a generator.
    for _ in 0..100 {
        live.play("hiss", &silent(0.01), 0).unwrap();
    }
    expect_voices(&live, 3);

    let noise = |others: usize| {
        let mut last = None;
        let [_, voices] = record_while(&live, &defs, || {
            live.play("hiss", &Params::new(), 5).unwrap();
            for _ in 0..others {
                std::thread::sleep(Duration::from_millis(20));
                last = live.play("hiss", &silent(0.25), 5);
            }
        });
        if let Some(last) = last {
            started(last);
        }
        let start = voices.iter().position(|x| *x != 0.0).unwrap();
        // Compare 0.2 seconds of the 0.25 second voice in a half-second recording.
        voices[start..][..voices.len() * 2 / 5].to_vec()
    };
    let alone = noise(0);
    assert!(peak(&alone) > 0.29, "{}", peak(&alone));
    assert!(noise(0) == alone);
    assert!(noise(4) == alone);
    assert_no_problems(live, &events);
}

#[test]
fn voices_leave_nothing_behind() {
    let defs = defs();
    let (live, events) = boot(&defs);
    for _ in 0..50 {
        live.play("tone", &params(&[("length", 0.1)]), 0).unwrap();
        live.play("greedy", &Params::new(), 0).unwrap();
    }
    expect_voices(&live, 0);
    assert_no_problems(live, &events);
}

#[test]
fn a_server_that_cannot_come_back_is_given_up() {
    let dir = tempfile::tempdir().unwrap();
    let mut installation = installation();
    let real = installation.binaries.scsynth.display().to_string();
    let script = format!("exec '{real}' \"$@\"");
    installation.binaries.scsynth = executable(dir.path(), &script);
    let (live, events) = try_boot(&config(None), &installation).unwrap();

    fs::remove_file(&installation.binaries.scsynth).unwrap();
    kill(live.pid().unwrap());
    let error = expect(&events, |event| match event {
        Event::Failed(error) => Some(error.clone()),
        _ => None,
    });
    assert_eq!(error.code, "scsynth_failed");
    assert_eq!(live.pid(), None);
    assert_eq!(live.play("tone", &Params::new(), 0), None);
    let error = live.load("tone", &[]).unwrap_err();
    assert_eq!(error.code, "engine_not_loaded");
}

/// Set for a copy of this program that a test runs and kills.
const VICTIM_VAR: &str = "AION_TEST_VICTIM";

/// Not a test by itself, see [`no_scsynth_outlives_a_killed_aion`].
#[test]
fn victim() {
    if std::env::var_os(VICTIM_VAR).is_some() {
        let (live, _events) = try_boot(&config(None), &installation()).unwrap();
        println!("\nscsynth={}", live.pid().unwrap());
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[test]
fn no_scsynth_outlives_a_killed_aion() {
    // It cannot clean up its temporary folder.
    let dir = tempfile::tempdir().unwrap();
    let mut victim = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "victim", "--nocapture"])
        .env(VICTIM_VAR, "1")
        .env(SILENT_VAR, "1")
        .env("TMPDIR", dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = BufReader::new(victim.stdout.take().unwrap()).lines();
    let pid = lines
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("scsynth=")?.parse().ok());
    let running = pid.is_some_and(is_running);
    victim.kill().unwrap();
    victim.wait().unwrap();
    assert!(running, "{pid:?}");
    assert_ends(pid.unwrap());
}

#[test]
fn an_unknown_device_is_an_error() {
    let config = config(Some("No Such Device"));
    let error = try_boot(&config, &installation()).map(drop).unwrap_err();
    assert_eq!(error.code, "audio_device_not_found");
    assert!(error.message.contains("No Such Device"), "{error}");
}

/// With a stand-in for `scsynth` that only notes how it was started.
#[test]
fn the_command_line_sets_channels_and_device_but_leaves_the_rate_to_the_output() {
    let dir = tempfile::tempdir().unwrap();
    let mut installation = installation();
    let arguments = dir.path().join("arguments");
    let script = format!(
        "printf '%s\\n' \"$@\" > '{}'\necho 'ERROR: this is a stand-in'\nexit 3",
        arguments.display()
    );
    installation.binaries.scsynth = executable(dir.path(), &script);

    let started = |device| {
        let error = try_boot(&config(device), &installation)
            .map(drop)
            .unwrap_err();
        assert_eq!(error.code, "scsynth_failed");
        assert!(error.message.contains("this is a stand-in"), "{error}");
        let text = fs::read_to_string(&arguments).unwrap();
        text.lines().map(str::to_owned).collect::<Vec<_>>()
    };
    let has = |arguments: &[String], pair: [&str; 2]| arguments.windows(2).any(|w| w == pair);
    let given = started(Some("My Headphones"));
    for pair in [["-i", "0"], ["-o", "2"], ["-r", "8192"]] {
        assert!(has(&given, pair), "{given:?}");
    }
    assert!(given.ends_with(&["-H".to_owned(), "My Headphones".to_owned()]));
    let port = given.iter().skip_while(|a| *a != "-u").nth(1).unwrap();
    assert_ne!(port.parse::<u16>().unwrap(), 0);
    let default = started(None);
    assert!(!default.contains(&"-H".to_owned()));
    for args in [given, default] {
        assert!(!args.contains(&"-S".to_owned()), "{args:?}");
    }
}

#[test]
fn the_ceiling_is_1_db_below_full_scale() {
    assert!((20.0 * CEILING.log10() + 1.0).abs() < 1e-6);
}
