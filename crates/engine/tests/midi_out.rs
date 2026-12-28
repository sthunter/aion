//! MIDI tracks, sent to a virtual port that each test makes for itself, while
//! the sounds play muted: see [`common`].

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aion_engine::live::Preview;
use aion_engine::osc;
use aion_engine::pattern::{Pattern, step_time};
use aion_engine::play::{Change, Line, Reason, Request, prepare};
use aion_engine::report::Error;
use aion_engine::supercollider::{SearchEnv, resolve};
use aion_engine::timeline::Phase;
use common::*;
use coremidi::{Client, VirtualDestination};
use tempfile::TempDir;

/// How far from its time a message may be asked for, in seconds.
const TOLERANCE: f64 = 0.002;

/// How long after its time a message may arrive, in seconds. It arrives that
/// late if it was handed to CoreMIDI after its time, or if this program does not
/// get to run, so there is room for a busy machine.
const LATE: f64 = 0.05;

/// How long to keep asking CoreMIDI for a client that it refuses.
const REFUSED: Duration = Duration::from_secs(10);

const CLOCK: &[u8] = &[0xf8];
const START: &[u8] = &[0xfa];
const CONTINUE: &[u8] = &[0xfb];
const STOP: &[u8] = &[0xfc];

/// A message, and the OSC time that CoreMIDI was asked to send it at. When it
/// arrives depends on what else the machine does, but this does not.
type Received = (u64, Vec<u8>);

// From the C library, which the standard library already links.
unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
}

/// The OSC time that is now, and the one that a packet's timestamp stands for,
/// which is in ticks of the host clock.
fn now_and_time_of(timestamp: u64) -> (u64, u64) {
    let mut timebase = [1, 1];
    // SAFETY: it only writes to `timebase`, a numerator and a denominator.
    unsafe { mach_timebase_info(&mut timebase) };
    let [numerator, denominator] = timebase.map(i128::from);
    // SAFETY: it has no conditions.
    let host_now = || unsafe { mach_absolute_time() };
    // This thread can be interrupted between the clocks, so the reading that
    // took the least time counts.
    let readings = (0..4).map(|_| {
        let before = host_now();
        let now = osc::now();
        let took = host_now() - before;
        (took, now, before + took / 2)
    });
    let (_, now, host) = readings.min().unwrap();
    let nanos = (i128::from(timestamp) - i128::from(host)) * numerator / denominator;
    let time = now.wrapping_add_signed(((nanos << 32) / 1_000_000_000) as i64);
    (now, time)
}

/// A client of CoreMIDI, which can refuse one for a while.
fn client(name: &str) -> Client {
    let deadline = Instant::now() + REFUSED;
    loop {
        match Client::new(name) {
            Ok(client) => return client,
            Err(status) => assert!(
                Instant::now() < deadline,
                "CoreMIDI still refused a client after {REFUSED:?}: error {status}"
            ),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A MIDI port that writes down what it gets.
struct Port {
    name: String,
    /// Each message, and the OSC time at which it arrived.
    log: Arc<Mutex<Vec<(Received, u64)>>>,
    _port: VirtualDestination,
    _client: Client,
}

impl Port {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("aion-test-{}-{count}", std::process::id());
        let log = Arc::new(Mutex::new(Vec::new()));
        let client = client(&name);
        let received = log.clone();
        let port = client.virtual_destination(&name, move |packets| {
            let mut log = received.lock().unwrap();
            for packet in packets.iter() {
                let (arrived, at) = now_and_time_of(packet.timestamp());
                let mut data = packet.data();
                while let Some(status) = data.first() {
                    let length = if *status >= 0xf8 { 1 } else { 3 };
                    let (message, rest) = data.split_at(length);
                    log.push(((at, message.to_vec()), arrived));
                    data = rest;
                }
            }
        });
        Self {
            name,
            log,
            _port: port.unwrap(),
            _client: client,
        }
    }

    /// What has arrived. None of it may have come much after its time.
    #[track_caller]
    fn all(&self) -> Vec<Received> {
        let log = self.log.lock().unwrap().clone();
        for ((at, message), arrived) in &log {
            let late = apart(*at, *arrived);
            assert!(
                late < LATE,
                "{message:x?} arrived {:.3} ms after its time",
                late * 1000.0
            );
        }
        log.into_iter().map(|(received, _)| received).collect()
    }

    fn last_arrival(&self) -> u64 {
        self.log.lock().unwrap().last().unwrap().1
    }
}

fn configure(library: &TempDir, port: &Port, offset_ms: f64) {
    let config = format!(
        r#"{{"sc_version": "3.14.1", "sc_path": "stand-ins", "midi_device": "{}", "midi_offset_ms": {offset_ms}}}"#,
        port.name
    );
    fs::write(library.path().join("aion.json"), config).unwrap();
}

fn save(library: &TempDir, text: &str) {
    fs::write(library.path().join("main.js"), text).unwrap();
}

fn times(received: &[Received], message: &[u8]) -> Vec<u64> {
    let found = received.iter().filter(|(_, bytes)| bytes == message);
    found.map(|(at, _)| *at).collect()
}

/// The starts of notes: when, on which channel from 1, the note, the velocity.
fn note_ons(received: &[Received]) -> Vec<(u64, u8, u8, u8)> {
    let ons = received.iter().filter(|(_, m)| m[0] & 0xf0 == 0x90);
    ons.map(|(at, m)| (*at, (m[0] & 0x0f) + 1, m[1], m[2]))
        .collect()
}

/// Checks that each note that starts also ends, at the latest with a stop, that
/// nothing comes while the device is stopped, and that a stop comes last.
#[track_caller]
fn assert_nothing_hangs(received: &[Received]) {
    assert_eq!(received.last().unwrap().1, STOP);
    let mut sounding = BTreeSet::new();
    let mut is_running = false;
    for (index, (_, message)) in received.iter().enumerate() {
        let is_start = [START, CONTINUE].contains(&&**message);
        assert_ne!(is_start, is_running, "{index}: {message:x?}");
        is_running = message != STOP;
        if !is_running {
            assert_eq!(sounding, BTreeSet::new(), "{index}");
        }
        match message[..] {
            [status, note, _] if status & 0xf0 == 0x90 => {
                assert!(sounding.insert((status & 0x0f, note)), "{message:?}");
            }
            [status, note, _] => assert!(sounding.remove(&(status & 0x0f, note)), "{message:?}"),
            _ => {}
        }
    }
    assert_eq!(sounding, BTreeSet::new());
}

/// Checks that these came at `start` and then every `interval` seconds.
#[track_caller]
fn assert_even(times: &[u64], start: u64, offset: f64, interval: f64) {
    for (index, time) in times.iter().enumerate() {
        let error = apart(start, *time) - offset - index as f64 * interval;
        assert!(error.abs() < TOLERANCE, "{index}: {:.3} ms", error * 1000.0);
    }
}

/// 2 bars with swing, at an odd tempo so that rounding would add up.
const PATTERN: &str = "
const kick = midi(1)
const tom = midi(16, { note: 36 })
export default pattern({ bpm: 187.3, bars: 2, swing: 60 }, [
    kick.play('x..x'),
    sound('hold').play('x...'),
    tom.play([
        null, null, { velocity: 1 }, { note: 127, velocity: 127 },
        null, null, null, { note: 0 }, {},
        null, null, null, null, null, null, null,
    ]),
])";

/// Plays [`PATTERN`] and checks every message against the audio.
fn check_pattern(offset_ms: f64) {
    const BPM: f64 = 187.3;
    let port = Port::new();
    let library = library(PATTERN);
    configure(&library, &port, offset_ms);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((3, 2));
    let stopped = osc::now();
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());

    // The audio is where it always is, and is sent in time.
    let step = 15.0 / BPM;
    let voices = session.voices();
    let start = voices[0].due;
    for (index, voice) in voices.iter().enumerate() {
        let error = apart(start, voice.due) - index as f64 * 4.0 * step;
        assert!(error.abs() < 1e-6, "{index}: {error}");
        assert!(apart(voice.at, voice.due) > 0.04, "{index}");
    }

    let offset = offset_ms / 1000.0;
    let received = port.all();
    assert_nothing_hangs(&received);
    assert_eq!(times(&received, STOP).len(), 1);
    // It stops with the audio, but cannot stop before it was asked to. With a
    // negative offset the time of the stop can be that of the message before it,
    // which may be earlier, so the arrival tells that.
    let expected = offset.max(0.0);
    let arrived = apart(stopped, port.last_arrival());
    assert!(arrived >= expected, "{arrived}");
    let stop = apart(stopped, received.last().unwrap().0);
    assert!(stop < expected + 0.06, "{stop}");

    // It starts once, just before the first pulse.
    assert_eq!(received[0].1, START);
    assert_eq!(times(&received, START).len(), 1);
    let lead = offset - apart(start, received[0].0);
    assert!((0.0..TOLERANCE).contains(&lead), "{lead}");

    let pulses = times(&received, CLOCK);
    // 5 bars, and what came before the stop.
    assert!(pulses.len() >= 5 * 96, "{}", pulses.len());
    assert_even(&pulses, start, offset, 60.0 / BPM / 24.0);

    let mut expected = Vec::new();
    for at in 0..6 * 16u32 {
        let time = f64::from(at) + if at % 2 == 1 { 0.2 } else { 0.0 };
        if at % 4 == 0 || at % 4 == 3 {
            expected.push((time, 1, 60, 100));
        }
        match at % 16 {
            2 => expected.push((time, 16, 36, 1)),
            3 => expected.push((time, 16, 127, 127)),
            7 => expected.push((time, 16, 0, 100)),
            8 => expected.push((time, 16, 36, 100)),
            _ => {}
        }
    }
    let notes = note_ons(&received);
    assert!(notes.len() >= 5 * 12, "{}", notes.len());
    for (index, (at, channel, note, velocity)) in notes.iter().enumerate() {
        let (time, ..) = expected[index];
        assert_eq!((time, *channel, *note, *velocity), expected[index]);
        let error = apart(start, *at) - offset - time * step;
        assert!(error.abs() < TOLERANCE, "{index}: {:.3} ms", error * 1000.0);
        // It lasts for a 16th, unless the stop ends it, or the same note again.
        let mut later = notes[index + 1..].iter();
        let again = later.find(|next| (next.1, next.2) == (*channel, *note));
        let expected = again.map_or(step, |next| apart(*at, next.0).min(step));
        let off = vec![0x80 | (channel - 1), *note, 0];
        let mut ends = received.iter().filter(|(end, m)| *m == off && end > at);
        let length = apart(*at, ends.next().unwrap().0);
        if apart(*at, received.last().unwrap().0) > step + TOLERANCE {
            assert!((length - expected).abs() < TOLERANCE, "{index}: {length}");
        }
    }
}

#[test]
fn notes_and_clock_are_in_time_with_the_audio() {
    check_pattern(0.0);
}

#[test]
fn a_negative_offset_sends_everything_earlier() {
    check_pattern(-50.0);
}

#[test]
fn a_positive_offset_sends_everything_later() {
    check_pattern(50.0);
}

#[test]
fn the_largest_negative_offset_works_with_the_shortest_bars() {
    // Bars of 240 ms, so more than one is sent ahead.
    let port = Port::new();
    let library = library(
        "export default pattern({ bpm: 1000 }, [
            midi(3).play('x...'), sound('hold').play('x...'),
        ])",
    );
    configure(&library, &port, -200.0);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    let lines = session.wait_for_bar((12, 1));
    let bar = |line: &Line| matches!(line, Line::Bar { .. });
    assert_eq!(lines.iter().filter(|line| bar(line)).count(), 12);
    let printed = osc::now();
    session.finish(Reason::Interrupted);

    let start = session.voices()[0].due;
    // The line is printed when the bar is heard, not when it is sent.
    let late = apart(start, printed) - 11.0 * 0.24;
    assert!((0.0..0.1).contains(&late), "{late}");
    let received = port.all();
    assert_nothing_hangs(&received);
    assert_even(&times(&received, CLOCK), start, -0.2, 0.0025);
    let notes: Vec<_> = note_ons(&received).iter().map(|note| note.0).collect();
    assert!(notes.len() >= 44, "{}", notes.len());
    assert_even(&notes, start, -0.2, 0.06);
}

#[track_caller]
fn next_reload(session: &Session) -> Change {
    loop {
        match session.next() {
            Line::Reload(reload) => return reload.change,
            Line::Bar { .. } => {}
            line => panic!("{line:?}"),
        }
    }
}

/// The first voice with this value of the control `id`.
fn first_with_id(voices: &[Voice], id: f64) -> &Voice {
    let mut voices = voices.iter();
    voices.find(|v| v.controls.get("id") == Some(&id)).unwrap()
}

#[test]
fn tempo_and_step_changes_reach_midi_at_the_next_bar() {
    let text = |id: u32, bpm: u32, steps: &str| {
        format!(
            "export default pattern({{ bpm: {bpm} }}, [
                sound('hold', {{ id: {id} }}).play('x...'), midi({id}).play('{steps}'),
            ])"
        )
    };
    for offset in [0.0, -120.0] {
        let port = Port::new();
        let library = library(&text(1, 240, "x..."));
        configure(&library, &port, offset);
        let mut session = Session::start(&library, &request(Preview::Digitakt));
        session.wait_for_bar((2, 1));
        save(&library, &text(2, 300, "x.x."));
        assert_eq!(next_reload(&session), Change::Structural);
        session.wait_for_bar((3, 1));
        session.finish(Reason::Interrupted);

        let offset = offset / 1000.0;
        let voices = session.voices();
        let (start, change) = (voices[0].due, first_with_id(&voices, 2.0).due);
        let bars = apart(start, change);
        assert!((bars - bars.round()).abs() < 1e-6, "{bars}");
        assert!((2.0..=4.0).contains(&bars.round()), "{bars}");

        let received = port.all();
        assert_nothing_hangs(&received);
        assert_eq!(times(&received, START).len(), 1);
        // The clock goes over to the new tempo without a gap.
        let pulses = times(&received, CLOCK);
        let (old, new) = pulses.split_at(bars.round() as usize * 96);
        assert_even(old, start, offset, 60.0 / 240.0 / 24.0);
        assert!(new.len() >= 96);
        assert_even(new, change, offset, 60.0 / 300.0 / 24.0);
        // So do the notes. The channel tells which pattern they are from.
        let notes = note_ons(&received);
        let of = |channel: u8| -> Vec<u64> {
            let notes = notes.iter().filter(|note| note.1 == channel);
            notes.map(|note| note.0).collect()
        };
        assert_eq!(of(1).len(), bars.round() as usize * 4);
        assert_even(&of(1), start, offset, 0.25);
        assert!(of(2).len() >= 8);
        assert_even(&of(2), change, offset, 0.1);
    }
}

#[test]
fn a_new_note_applies_to_later_hits_at_once() {
    // Bars of 4 seconds.
    let text = |note: u8| {
        format!(
            "export default pattern({{ bpm: 60 }}, [
                sound('hold').play('x...'),
                midi(1, {{ note: {note} }}).play([{{}}, {{ note: 5 }}]),
            ])"
        )
    };
    let port = Port::new();
    let library = library(&text(60));
    configure(&library, &port, 0.0);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    std::thread::sleep(Duration::from_millis(600));
    let saved = osc::now();
    save(&library, &text(72));
    assert_eq!(next_reload(&session), Change::Parameter);
    std::thread::sleep(Duration::from_millis(1500));
    session.finish(Reason::Interrupted);

    let received = port.all();
    assert_nothing_hangs(&received);
    let notes = note_ons(&received);
    let changed = notes.iter().find(|note| note.2 == 72).unwrap();
    assert!((0.0..0.9).contains(&apart(saved, changed.0)));
    // The steps that set a note keep it, and none is missing.
    assert!(notes.iter().skip(1).step_by(2).all(|note| note.2 == 5));
    let all: Vec<_> = notes.iter().map(|note| note.0).collect();
    assert_even(&all, session.voices()[0].due, 0.0, 0.25);
}

#[test]
fn the_device_starts_and_stops_with_the_midi_tracks() {
    let text = |id: u32, track: &str| {
        format!(
            "export default pattern({{ bpm: 240 }}, [
                sound('hold', {{ id: {id} }}).play('x...'), {track}
            ])"
        )
    };
    const TRACK: &str = "midi(1).play('x')";
    let port = Port::new();
    let library = library(&text(1, ""));
    configure(&library, &port, 30.0);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    for (id, track) in [(2, TRACK), (3, ""), (4, TRACK)] {
        save(&library, &text(id, track));
        assert_eq!(next_reload(&session), Change::Structural);
        session.wait_for_bar((2, 1));
    }
    session.finish(Reason::Interrupted);

    let voices = session.voices();
    let change = |id: f64| first_with_id(&voices, id).due;
    let received = port.all();
    assert_nothing_hangs(&received);
    let starts = times(&received, START);
    assert_eq!(starts.len(), 2);
    for (start, id) in starts.iter().zip([2.0, 4.0]) {
        let lead = 0.03 - apart(change(id), *start);
        assert!((0.0..TOLERANCE).contains(&lead), "{lead}");
    }
    let stops = times(&received, STOP);
    assert_eq!(stops.len(), 2);
    let error = apart(change(3.0), stops[0]) - 0.03;
    assert!(error.abs() < TOLERANCE, "{error}");
    // Nothing at all is sent in between.
    let between = |at: u64| apart(stops[0], at) > 0.0 && apart(at, starts[1]) > 0.0;
    assert!(!received.iter().any(|(at, _)| between(*at)));
}

#[test]
fn stopping_ends_a_note_that_sounds() {
    // Steps of a quarter of a second.
    let port = Port::new();
    let library = library(
        "export default pattern({ bpm: 60 }, [midi(1).play('x'), midi(2, { note: 7 }).play('x')])",
    );
    configure(&library, &port, 0.0);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    std::thread::sleep(Duration::from_millis(100));
    session.finish(Reason::Interrupted);
    let received = port.all();
    assert_nothing_hangs(&received);
    // Both sounded until the stop.
    assert_eq!(note_ons(&received).len(), 2);
    let ends: Vec<_> = received.iter().rev().take(3).collect();
    assert!(ends.iter().all(|(at, _)| apart(*at, ends[0].0) < TOLERANCE));
    assert_eq!(ends[1].1, [0x81, 7, 0]);
    assert_eq!(ends[2].1, [0x80, 60, 0]);
}

/// Ends the `scsynth` of a session as a crash would.
fn crash(library: &TempDir) {
    let pid = fs::read_to_string(library.path().join("pid")).unwrap();
    let mut kill = Command::new("/bin/kill");
    assert!(kill.args(["-9", pid.trim()]).status().unwrap().success());
}

/// What `scsynth` is from its next start on.
fn replace_scsynth(library: &TempDir, script: &str) {
    let path = library.path().join("stand-ins/scsynth");
    fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
}

const LONG_NOTES: &str = "export default pattern({ bpm: 120 }, [
    sound('hold').play('x...'), midi(1).play('x.'),
])";

#[test]
fn midi_goes_on_while_scsynth_is_restarted() {
    let port = Port::new();
    let library = library(LONG_NOTES);
    configure(&library, &port, 0.0);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    let real = resolve(None, &SearchEnv::from_process()).unwrap().scsynth;
    replace_scsynth(&library, &format!("exec '{}' \"$@\"", real.display()));
    crash(&library);
    loop {
        if let Line::Warning(warning) = session.next()
            && warning.message.contains("runs again")
        {
            break;
        }
    }
    session.wait_for_bar((3, 1));
    session.finish(Reason::Interrupted);

    let received = port.all();
    assert_nothing_hangs(&received);
    assert_eq!(times(&received, START).len(), 1);
    let start = session.voices()[0].due;
    assert_even(&times(&received, CLOCK), start, 0.0, 0.5 / 24.0);
    let notes: Vec<_> = note_ons(&received).iter().map(|note| note.0).collect();
    assert!(notes.len() >= 16);
    assert_even(&notes, start, 0.0, 0.25);
}

#[test]
fn no_note_hangs_if_scsynth_does_not_come_back() {
    let port = Port::new();
    let library = library(LONG_NOTES);
    configure(&library, &port, 0.0);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    replace_scsynth(&library, "exit 1");
    crash(&library);
    session.finish(Reason::Failed);
    assert_nothing_hangs(&port.all());
}

fn refused(library: &TempDir, request: &Request) -> Error {
    let result = prepare(library.path(), &SearchEnv::from_process(), request);
    result.err().expect("it is refused")
}

#[test]
fn a_missing_port_only_matters_to_midi_tracks() {
    const WITHOUT: &str =
        "export default pattern({ bpm: 480 }, [sound('hold', { id: 1 }).play('x...')])";
    let port = Port::new();
    let library = library(PATTERN);
    let request = request(Preview::Digitakt);
    let error = refused(&library, &request);
    assert_eq!(error.code, "no_midi_port");
    assert!(error.message.contains("set midi_device in aion.json"));
    assert!(error.message.contains(&format!("{:?}", port.name)));

    let missing = Request {
        midi: Some("no such port"),
        ..request
    };
    let error = refused(&library, &missing);
    assert_eq!(error.code, "no_midi_port");
    assert!(error.message.contains("no MIDI port \"no such port\""));
    assert!(error.message.contains(&format!("{:?}", port.name)));

    // Without MIDI tracks, it plays. A MIDI track that is saved is refused.
    save(&library, WITHOUT);
    let mut session = Session::start(&library, &missing);
    session.wait_for_bar((2, 1));
    save(&library, PATTERN);
    let error = loop {
        match session.next() {
            Line::Error { code, message, .. } => break (code, message),
            Line::Bar { .. } => {}
            line => panic!("{line:?}"),
        }
    };
    assert_eq!(error.0, "no_midi_port");
    assert!(error.1.ends_with("what played before goes on"), "{error:?}");
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());
    assert!(session.voices().iter().all(|v| v.controls["id"] == 1.0));
    assert_eq!(port.all(), []);
}

#[test]
fn midi_settings_apply_after_a_restart_only() {
    let port = Port::new();
    let library = library(LONG_NOTES);
    configure(&library, &port, 0.0);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    configure(&library, &port, 20.0);
    let lines = session.wait_for_bar((2, 1));
    let warnings = warnings(&lines);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("the change of midi_offset_ms applies when you start aion play"));
    session.finish(Reason::Interrupted);
    let start = session.voices()[0].due;
    assert_even(&times(&port.all(), CLOCK), start, 0.0, 0.5 / 24.0);
}

/// Steps of 125 ms, and each second one is 25 ms late. A note is on every step,
/// so one that a step with swing starts still sounds when the next step comes.
const PAUSED: &str = "
export default pattern({ bpm: 120, bars: 2, swing: 60 }, [
    sound('hold').play('x...'),
    midi(1).play('x'),
    midi(2, { note: 7 }).play('.x.'),
])";

const OFFSETS: [f64; 3] = [-200.0, 0.0, 200.0];

/// Asks for a pause just in time for this step of [`PAUSED`], counted over all
/// cycles: about 45 ms before it has to be sent. Returns when it is heard.
#[track_caller]
fn pause_before(session: &Session, step: u64, offset_ms: f64) -> u64 {
    let ahead = 0.1 + (-offset_ms / 1000.0).max(0.0);
    let time = step_time(120.0, 60.0, step as u32);
    let steps = (time - ahead - 0.045) / 0.125;
    session.wait_for_step(steps as u64 / 16, steps % 16.0);
    session.transport().pause();
    let (next, bar) = session.wait_for_pause();
    assert_eq!(next, step);
    bar.time_of((step % 16) as u32)
}

/// Lets a paused session go on, and waits until the player knows.
#[track_caller]
fn go_on(session: &Session) {
    session.transport().resume();
    let asked = Instant::now();
    while session.phase() != Phase::Playing {
        assert!(asked.elapsed() < Duration::from_secs(1));
        sleep(1);
    }
}

/// Checks all messages of a pattern that was paused before some steps, and stood
/// still for so many seconds at each.
#[track_caller]
fn assert_paused(
    received: &[Received],
    pattern: &Pattern,
    start: u64,
    offset: f64,
    (steps, waits): (&[u64], &[f64]),
) {
    let structure = &pattern.structure;
    let time_of = |step: u64| step_time(structure.bpm, structure.swing, step as u32);
    // How far from its time something is, if it is this far into the pattern.
    // What is right at a pause comes after it.
    let error = |at: u64, time: f64, is_stop: bool| {
        let pauses = steps.iter().zip(waits);
        let over = pauses.filter(|(step, _)| {
            let pause = time_of(**step);
            pause < time - 1e-6 || (!is_stop && pause < time + 1e-6)
        });
        apart(start, at) - offset - time - over.map(|(_, wait)| wait).sum::<f64>()
    };

    assert_nothing_hangs(received);
    assert_eq!(times(received, START).len(), 1);
    assert_eq!(received[0].1, START);
    for (index, at) in times(received, CLOCK).into_iter().enumerate() {
        let error = error(at, index as f64 * structure.step_seconds() / 6.0, false);
        assert!(error.abs() < TOLERANCE, "pulse {index}: {error}");
    }
    let notes = note_ons(received);
    for (index, (at, channel, note, velocity)) in notes.iter().enumerate() {
        let cycle = index / pattern.notes.len();
        let expected = &pattern.notes[index % pattern.notes.len()];
        let found = (*channel, *note, *velocity);
        assert_eq!(found, (expected.channel, expected.note, expected.velocity));
        let time = cycle as f64 * structure.cycle_seconds() + expected.time;
        let error = error(*at, time, false);
        assert!(error.abs() < TOLERANCE, "note {index}: {error}");
    }

    let stops = times(received, STOP);
    let resumed = times(received, CONTINUE);
    // The last one is the end.
    assert_eq!((stops.len(), resumed.len()), (steps.len() + 1, steps.len()));
    for (index, step) in steps.iter().enumerate() {
        let error = error(stops[index], time_of(*step), true);
        assert!(error.abs() < TOLERANCE, "stop {index}: {error}");
        let lead = waits[index] - apart(stops[index], resumed[index]);
        assert!((-1e-4..TOLERANCE).contains(&lead), "{index}: {lead}");
    }
}

#[test]
fn a_pause_stops_the_device_and_it_continues_with_the_next_pulse() {
    // Before a step while the note of the last one sounds, before one with swing,
    // and on the lines of a cycle and of a bar.
    const STEPS: [u64; 5] = [6, 13, 32, 48, 53];
    for offset in OFFSETS {
        let port = Port::new();
        let library = library(PAUSED);
        configure(&library, &port, offset);
        let pattern = evaluated(&library);
        let mut session = Session::start(&library, &request(Preview::Digitakt));
        for (index, step) in STEPS.into_iter().enumerate() {
            let stop = pause_before(&session, step, offset);
            sleep(300);
            // Everything is over, and stays so for longer than any offset.
            let received = port.all();
            assert_nothing_hangs(&received);
            let error = apart(stop, received.last().unwrap().0) - offset / 1000.0;
            assert!(error.abs() < TOLERANCE, "{offset}, step {step}: {error}");
            // The note of the step before ended early.
            if step % 2 == 0 {
                let off = (received.last().unwrap().0, vec![0x80, 60, 0]);
                assert!(received.contains(&off), "{offset}, step {step}");
            }
            sleep(if index == 0 { 1500 } else { 100 });
            assert_eq!(port.all().len(), received.len(), "{offset}, step {step}");
            go_on(&session);
        }
        session.wait_for_step(3, 13.5);
        session.finish(Reason::Interrupted);
        let voices = session.voices();
        let waits = assert_continues(&voices, &pattern, &STEPS);
        assert_paused(
            &port.all(),
            &pattern,
            voices[0].due,
            offset / 1000.0,
            (&STEPS, &waits),
        );
    }
}

/// However the requests fall, the device gets each pulse and note once and in
/// order, so it is always where the pattern is.
#[test]
fn many_pauses_lose_and_repeat_no_pulse_or_note() {
    // Steps of 31 ms. The note tells the step.
    let library = library(
        "const steps = Array.from({ length: 32 }, (_, note) => note % 5 == 3 ? null : { note })
        export default pattern({ bpm: 480, bars: 2, swing: 60 }, [
            midi(1).play(steps), sound('blip', { length: 0.02 }).play('x..'),
        ])",
    );
    let pattern = evaluated(&library);
    for offset in OFFSETS {
        let port = Port::new();
        configure(&library, &port, offset);
        let mut session = Session::start(&library, &request(Preview::Digitakt));
        session.wait_for_bar((1, 1));
        for round in 0..80_u64 {
            session.transport().toggle();
            // From much shorter than a look at the requests to longer than it
            // takes to pause.
            std::thread::sleep(Duration::from_micros(round * round * 7919 % 400_000));
        }
        // Several that go back and forth as soon as each has happened.
        for _ in 0..10 {
            session.transport().pause();
            session.wait_for_pause();
            go_on(&session);
        }
        session.wait_for_bar((1, 2));
        session.finish(Reason::Interrupted);

        let received = port.all();
        assert_nothing_hangs(&received);
        assert_eq!(times(&received, START).len(), 1);
        let (mut pulses, mut notes) = (0, 0);
        let mut stops = 0;
        for (index, (at, message)) in received.iter().enumerate() {
            match message[..] {
                [0xf8] => {
                    pulses += 1;
                    // The clock is even unless the device is stopped.
                    let before = received[..index].iter().rev();
                    let mut before = before.take_while(|(_, m)| m != STOP);
                    if let Some((last, _)) = before.find(|(_, m)| m == CLOCK) {
                        let error = apart(*last, *at) - 0.03125 / 6.0;
                        assert!(error.abs() < TOLERANCE, "pulse {pulses}: {error}");
                    }
                }
                [0x90, note, _] => {
                    let expected = &pattern.notes[notes % pattern.notes.len()];
                    assert_eq!(note, expected.note, "{offset}: note {notes}");
                    let step = notes / pattern.notes.len() * 32 + expected.step as usize;
                    // Swing is late by 1.2 pulses.
                    let before = step * 6 + 1 + step % 2;
                    assert_eq!(pulses, before, "{offset}: note {notes}");
                    notes += 1;
                }
                [0xfc] => stops += 1,
                _ => {}
            }
        }
        println!("{offset}: {stops} stops, {notes} notes");
        assert!(stops > 15, "{stops}");
    }
}

#[test]
fn stopping_wins_over_a_pause_and_starts_nothing() {
    // Steps of half a second. The voice sounds until the pause ends it.
    let library = library(
        "export default pattern({ bpm: 30 }, [
            sound('hold').play('x--- ---- ---- ----'), midi(1).play('x'),
        ])",
    );
    for offset in OFFSETS {
        for case in 0..5 {
            let port = Port::new();
            configure(&library, &port, offset);
            let mut session = Session::start(&library, &request(Preview::Digitakt));
            session.wait_for_step(0, 1.1);
            session.transport().pause();
            let voice = &session.voices()[0];
            let released = || session.release_of(voice).first().copied();
            let mut stop = None;
            match case {
                // Nothing was told to end yet.
                0 => assert_eq!(released(), None),
                // The stop is still to come.
                1 => {
                    while stop.is_none() {
                        sleep(1);
                        stop = released();
                    }
                    assert_eq!(session.phase(), Phase::Pausing);
                }
                // It has just paused. With an offset, the stop is still to come.
                2 => stop = Some(session.wait_for_pause().1.time_of(2)),
                // The device was stopped long ago.
                3 => {
                    stop = Some(session.wait_for_pause().1.time_of(2));
                    sleep(400);
                }
                // It is just to continue.
                _ => {
                    stop = Some(session.wait_for_pause().1.time_of(2));
                    sleep(400);
                    go_on(&session);
                }
            }
            let before = port.all().len();
            let stopped = osc::now();
            session.finish(Reason::Interrupted);
            sleep(300);
            let received = port.all();
            let what = format!("{offset}, case {case}: {received:x?}");
            assert_nothing_hangs(&received);
            let count = |message| times(&received, message).len();
            assert_eq!(
                (count(START), count(CONTINUE), count(STOP)),
                (1, 0, 1),
                "{what}"
            );
            let offset = offset / 1000.0;
            let at = received.last().unwrap().0;
            assert!(
                apart(stopped, at) < offset.max(0.0) + 0.06,
                "{offset}: {what}"
            );
            if let Some(stop) = stop {
                let error = apart(stop, at) - offset;
                // Earlier than the pause wanted it, or just then.
                if case == 1 {
                    assert!(error < -0.01, "{error}: {what}");
                } else {
                    assert!(error.abs() < TOLERANCE, "{error}: {what}");
                }
            }
            if case >= 3 {
                assert_eq!(received.len(), before, "{what}");
            }
        }
    }
}

/// Saves while paused. The tempo tells the patterns apart.
#[test]
fn a_pattern_that_is_saved_while_paused_brings_its_own_transport() {
    // Hits and notes twice in a beat.
    let text = |id: u32, bpm: u32, track: &str| {
        format!(
            "export default pattern({{ bpm: {bpm} }}, [
                sound('hold', {{ id: {id} }}).play('x.'), {track}
            ])"
        )
    };
    const MIDI: &str = "midi(1).play('x.')";
    for offset_ms in OFFSETS {
        let offset = offset_ms / 1000.0;
        let port = Port::new();
        let library = library(&text(1, 120, ""));
        configure(&library, &port, offset_ms);
        let mut session = Session::start(&library, &request(Preview::Digitakt));
        // Pauses, and returns all messages once nothing more can come.
        let pause = |session: &Session| {
            session.transport().pause();
            let next = session.wait_for_pause().0;
            sleep(300);
            (next, port.all())
        };
        let change = |id: u32, bpm: u32, track: &str| {
            let before = port.all().len();
            save(&library, &text(id, bpm, track));
            assert_eq!(next_reload(&session), Change::Structural);
            // Neither the port nor the pattern starts anything yet.
            sleep(400);
            assert_eq!(port.all().len(), before, "{offset}: {id}");
        };
        let voice = |id: u32| first_with_id(&session.voices(), f64::from(id)).due;
        let check_start = |messages: &[Received], id: u32, bpm: f64| {
            assert_nothing_hangs(messages);
            assert_eq!(messages[0].1, START);
            let lead = offset - apart(voice(id), messages[0].0);
            assert!((0.0..TOLERANCE).contains(&lead), "{offset}: {lead}");
            let pulses = times(messages, CLOCK);
            assert_even(&pulses, voice(id), offset, 60.0 / bpm / 24.0);
            let notes: Vec<_> = note_ons(messages).iter().map(|note| note.0).collect();
            assert!(notes.len() > 1);
            assert_even(&notes, voice(id), offset, 30.0 / bpm);
        };

        // The first MIDI track comes during a pause.
        session.wait_for_step(0, 5.5);
        assert_eq!(pause(&session).1, []);
        change(2, 150, MIDI);
        go_on(&session);
        session.wait_for_step(0, 9.5);
        let (_, first) = pause(&session);
        check_start(&first, 2, 150.0);
        assert_eq!(times(&first, START).len(), 1);

        // Another pattern starts afresh, and does not continue.
        change(3, 180, MIDI);
        go_on(&session);
        session.wait_for_step(0, 9.5);
        let (_, all) = pause(&session);
        let second = &all[first.len()..];
        check_start(second, 3, 180.0);
        assert_eq!(times(second, CONTINUE).len(), 0);

        // One that is undone leaves the device where it is.
        change(4, 200, "");
        save(&library, &text(3, 180, MIDI));
        assert_eq!(next_reload(&session), Change::None);
        let count = all.len();
        go_on(&session);
        sleep(800);
        let (_, all) = pause(&session);
        assert_nothing_hangs(&all);
        assert_eq!(all[count].1, CONTINUE);
        assert_eq!(times(&all, START).len(), 2);

        // Without MIDI tracks, the device stays stopped, also after more pauses.
        change(5, 210, "");
        go_on(&session);
        for bar in 0..2 {
            session.wait_for_step(bar, 9.5);
            let (_, now) = pause(&session);
            assert_eq!(now, all, "{offset}");
            go_on(&session);
        }
        session.finish(Reason::Interrupted);
        assert_eq!(port.all(), all, "{offset}");
    }
}
