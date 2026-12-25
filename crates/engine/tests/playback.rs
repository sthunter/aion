//! Playing patterns and sounds with the installed SuperCollider.
//!
//! Nothing here makes sound: [`Session::start`] is the only way that a test
//! starts live audio, and it sets `AION_SILENT=1` first. Everything that Aion
//! and `scsynth` tell each other goes through a relay that writes it down.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use aion_engine::js;
use aion_engine::live::{Preview, SILENT_VAR, bus};
use aion_engine::osc::{self, Arg, Message, message};
use aion_engine::play::{BATCH_LIMIT, Line, Reason, Request, prepare};
use aion_engine::report::Error;
use aion_engine::supercollider::{SearchEnv, resolve};
use aion_engine::wav::read_float;
use tempfile::TempDir;

/// Plays the constant `amp` until its gate goes to 0, so that the level on the
/// bus tells how many voices there are.
const HOLD: &str = r#"SynthDef(\hold, { |out = 0, amp = 0.1, seed = 0, gate = 1, id = 0|
	RandSeed.ir(1, seed);
	Out.ar(out, DC.ar(amp) * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2) ! 2);
}, metadata: (specs: (id: [0, 1000])))
"#;

/// The same, but it ignores its gate.
const DEAF: &str = r#"SynthDef(\deaf, { |out = 0, amp = 0.1, seed = 0, gate = 1|
	RandSeed.ir(1, seed);
	Out.ar(out, DC.ar(amp) ! 2);
})
"#;

/// A tone that ends by itself.
const BLIP: &str = r#"SynthDef(\blip, { |out = 0, amp = 0.1, seed = 0, gate = 1, length = 0.2|
	RandSeed.ir(1, seed);
	Line.kr(0, 1, length, doneAction: 2);
	Out.ar(out, SinOsc.ar(1000, 0, amp) * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2) ! 2);
}, metadata: (specs: (length: [0.01, 10])))
"#;

/// Records the bus of the voices for as long as the buffer lasts.
const PROBE: &str = r#"SynthDef(\probe, { |out = 0, amp = 0, seed = 0, gate = 1, voices = 0|
	RandSeed.ir(1, seed);
	RecordBuf.ar(In.ar(voices, 2), 0, loop: 0, doneAction: 2);
	Out.ar(out, Silent.ar ! 2);
}, metadata: (specs: (voices: [0, 1000])))
"#;

const RATE: usize = 48000;
/// What `scsynth` calculates at once.
const BLOCK: usize = 64;

/// A library with the engines above and the file `main.js`.
fn library(js: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    fs::create_dir(dir.path().join("engines")).unwrap();
    write(
        "aion.json",
        r#"{"sc_version": "3.14.1", "sc_path": "stand-ins"}"#,
    );
    write("engines/hold.scd", HOLD);
    write("engines/deaf.scd", DEAF);
    write("engines/blip.scd", BLIP);
    write("engines/probe.scd", PROBE);
    write("main.js", js);

    // Stand-ins that become the real programs. `scsynth` first waits for the
    // relay to take its port, and then listens on another one.
    let real = resolve(None, &SearchEnv::from_process()).expect("SuperCollider is installed");
    let executable = |name: &str, script: String| {
        let path = dir.path().join("stand-ins").join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    fs::create_dir(dir.path().join("stand-ins")).unwrap();
    let sclang = real.sclang.display();
    executable("sclang", format!("exec '{sclang}' \"$@\""));
    executable(
        "scsynth",
        format!(
            r#"dir='{dir}'
real='{scsynth}'
[ "$1" = "-u" ] || exec "$real" "$@"
echo "$2" > "$dir/asked.new"
mv "$dir/asked.new" "$dir/asked"
while [ ! -e "$dir/given" ]; do sleep 0.01; done
shift 2
exec "$real" -u "$(cat "$dir/given")" "$@""#,
            dir = dir.path().display(),
            scsynth = real.scsynth.display(),
        ),
    );
    dir
}

/// A message and when it was relayed, in OSC time.
#[derive(Debug, Clone)]
struct Relayed {
    at: u64,
    /// The time of the bundle that it was in.
    due: Option<u64>,
    message: Message,
}

/// The messages in a packet, with the time of their bundle.
fn unpack(packet: &[u8]) -> Vec<(Option<u64>, Message)> {
    let Some(mut rest) = packet.strip_prefix(b"#bundle\0") else {
        // Large ones hold a SynthDef, and the others can be read.
        return vec![(None, osc::parse(packet).unwrap())];
    };
    let time = u64::from_be_bytes(*rest.split_first_chunk().unwrap().0);
    rest = &rest[8..];
    let mut messages = Vec::new();
    while let Some((size, after)) = rest.split_first_chunk() {
        let (message, after) = after.split_at(u32::from_be_bytes(*size) as usize);
        messages.push((Some(time), osc::parse(message).unwrap()));
        rest = after;
    }
    messages
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<Relayed>>>);

impl Log {
    fn add(&self, packet: &[u8]) {
        let at = osc::now();
        let mut log = self.0.lock().unwrap();
        log.extend(
            unpack(packet)
                .into_iter()
                .map(|(due, message)| Relayed { at, due, message }),
        );
    }

    fn all(&self) -> Vec<Relayed> {
        self.0.lock().unwrap().clone()
    }

    /// Those to or from this address about this node.
    fn about(&self, address: &str, node: i32) -> Vec<Relayed> {
        let mut found = self.all();
        found.retain(|m| m.message.address == address && m.message.args[0].int() == Some(node));
        found
    }
}

/// A voice that Aion started.
#[derive(Debug)]
struct Voice {
    at: u64,
    due: u64,
    id: i32,
    engine: String,
    controls: BTreeMap<String, f64>,
}

/// Aion, playing.
struct Session {
    lines: Receiver<Line>,
    stop: Arc<AtomicBool>,
    player: Option<JoinHandle<Reason>>,
    relay: Option<JoinHandle<()>>,
    /// What Aion sent, and what `scsynth` answered.
    sent: Log,
    heard: Log,
    /// The port of the real `scsynth`.
    port: u16,
}

fn request(preview: Preview) -> Request<'static> {
    Request {
        file: Path::new("main.js"),
        sound: None,
        preview,
        device: None,
    }
}

impl Session {
    fn start(library: &TempDir, request: &Request) -> Self {
        static MUTE: Once = Once::new();
        // SAFETY: nothing in this program reads the environment other than
        // through the standard library, which locks it.
        MUTE.call_once(|| unsafe { std::env::set_var(SILENT_VAR, "1") });

        let (playback, warnings) =
            prepare(library.path(), &SearchEnv::from_process(), request).unwrap();
        assert_eq!(warnings, []);
        let (sender, lines) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let player = std::thread::spawn(move || playback.run(stopping, &sender));

        let asked = library.path().join("asked");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !asked.exists() {
            assert!(Instant::now() < deadline, "scsynth was not started");
            std::thread::sleep(Duration::from_millis(5));
        }
        let asked: u16 = fs::read_to_string(asked).unwrap().trim().parse().unwrap();
        let bind = |port| UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
        let front = bind(asked);
        let back = bind(0);
        let port = bind(0).local_addr().unwrap().port();
        back.connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        fs::write(library.path().join("given.new"), port.to_string()).unwrap();
        fs::rename(
            library.path().join("given.new"),
            library.path().join("given"),
        )
        .unwrap();

        let (sent, heard) = (Log::default(), Log::default());
        let relay = std::thread::spawn({
            let (stop, sent, heard) = (stop.clone(), sent.clone(), heard.clone());
            move || relay(&front, &back, &stop, &sent, &heard)
        });
        let session = Self {
            lines,
            stop,
            player: Some(player),
            relay: Some(relay),
            sent,
            heard,
            port,
        };
        let Line::Start(start) = session.next() else {
            panic!("playing did not start");
        };
        assert!(start.silent);
        assert_eq!(start.preview, request.preview);
        session
    }

    #[track_caller]
    fn next(&self) -> Line {
        self.lines.recv_timeout(Duration::from_secs(30)).unwrap()
    }

    /// Waits for the start of this bar, and returns every line up to it.
    #[track_caller]
    fn wait_for_bar(&self, wanted: (u64, u32)) -> Vec<Line> {
        let mut lines = Vec::new();
        loop {
            lines.push(self.next());
            if matches!(lines.last(), Some(Line::Bar { cycle, bar }) if (*cycle, *bar) == wanted) {
                return lines;
            }
        }
    }

    /// The lines that are left, up to the end of playing.
    #[track_caller]
    fn finish(&mut self, reason: Reason) -> Vec<Line> {
        if reason == Reason::Interrupted {
            self.stop.store(true, Ordering::Relaxed);
        }
        assert_eq!(self.player.take().unwrap().join().unwrap(), reason);
        let mut lines: Vec<_> = self.lines.iter().collect();
        assert_eq!(lines.pop(), Some(Line::Stop { reason }));
        self.relay.take().unwrap().join().unwrap();
        lines
    }

    fn voices(&self) -> Vec<Voice> {
        let mut voices = Vec::new();
        for Relayed { at, due, message } in self.sent.all() {
            if message.address != "/s_new" || message.args[0].text() == Some("aion-master") {
                continue;
            }
            let args = &message.args;
            assert_eq!(args[3].int(), Some(bus::VOICE_GROUP));
            let controls = args[4..].as_chunks::<2>().0.iter().map(|[name, value]| {
                let number = value.number().or(value.int().map(f64::from));
                (name.text().unwrap().to_owned(), number.unwrap())
            });
            voices.push(Voice {
                at,
                due: due.unwrap(),
                id: args[1].int().unwrap(),
                engine: args[0].text().unwrap().to_owned(),
                controls: controls.collect(),
            });
        }
        voices
    }

    /// When the gate of a voice was set to 0.
    fn release_of(&self, voice: &Voice) -> Vec<u64> {
        let messages = self.sent.about("/n_set", voice.id);
        messages.iter().map(|m| m.due.unwrap()).collect()
    }

    /// Records the sum of all voices for a second, as another client of
    /// `scsynth`. One channel, as both are the same.
    fn record(&self, library: &TempDir) -> Vec<f32> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let send = |address: &str, args: &[Arg]| {
            socket.send(&message(address, args)).unwrap();
        };
        let wait = |address: &str, node: Option<i32>| {
            let mut packet = [0; 4096];
            loop {
                let size = socket.recv(&mut packet).expect(address);
                let reply = osc::parse(&packet[..size]).unwrap();
                assert_ne!(reply.address, "/fail", "{reply:?}");
                if reply.address == address && (node.is_none() || reply.args[0].int() == node) {
                    return;
                }
            }
        };
        const NODE: i32 = 900;
        let probe = fs::read(library.path().join(".cache/probe.scsyndef")).unwrap();
        send("/notify", &[Arg::Int(1)]);
        wait("/done", None);
        send("/d_recv", &[Arg::Blob(&probe)]);
        wait("/done", None);
        let frames = Arg::Int(RATE as i32);
        send("/b_alloc", &[Arg::Int(0), frames, Arg::Int(2)]);
        wait("/done", None);
        let controls = [
            Arg::Text("probe"),
            Arg::Int(NODE),
            // After everything else.
            Arg::Int(1),
            Arg::Int(0),
            Arg::Text("out"),
            Arg::Int(200),
            Arg::Text("voices"),
            Arg::Int(bus::VOICE_BUS),
        ];
        send("/s_new", &controls);
        wait("/n_end", Some(NODE));
        let path = library.path().join("recorded.wav");
        let file = Arg::Text(path.to_str().unwrap());
        let kind = [Arg::Text("wav"), Arg::Text("float")];
        send("/b_write", &[Arg::Int(0), file, kind[0], kind[1]]);
        wait("/done", None);
        send("/notify", &[Arg::Int(0)]);
        let wav = read_float(&fs::read(path).unwrap()).unwrap();
        assert_eq!((wav.samples.len(), wav.channels), (2 * RATE, 2));
        let frames = wav.samples.as_chunks::<2>().0.iter();
        frames
            .map(|[left, right]| {
                assert_eq!(left, right);
                *left
            })
            .collect()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // After a failed test, so that nothing keeps running.
        self.stop.store(true, Ordering::Relaxed);
        if let Some(player) = self.player.take() {
            let _ = player.join();
        }
    }
}

fn relay(front: &UdpSocket, back: &UdpSocket, stop: &AtomicBool, sent: &Log, heard: &Log) {
    let tick = Some(Duration::from_millis(20));
    front.set_read_timeout(tick).unwrap();
    back.set_read_timeout(tick).unwrap();
    let client: Mutex<Option<SocketAddr>> = Mutex::new(None);
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut packet = vec![0; 1 << 16];
            while !over.load(Ordering::Relaxed) {
                if let Ok(size) = back.recv(&mut packet) {
                    heard.add(&packet[..size]);
                    if let Some(client) = *client.lock().unwrap() {
                        let _ = front.send_to(&packet[..size], client);
                    }
                }
            }
        });
        let mut packet = vec![0; 1 << 16];
        let mut stopped = None;
        loop {
            if let Ok((size, from)) = front.recv_from(&mut packet) {
                *client.lock().unwrap() = Some(from);
                sent.add(&packet[..size]);
                let _ = back.send(&packet[..size]);
            }
            if stop.load(Ordering::Relaxed) {
                // It still has to pass on the request to quit.
                let stopped = *stopped.get_or_insert_with(Instant::now);
                if stopped.elapsed() > Duration::from_millis(500) {
                    break;
                }
            }
        }
        over.store(true, Ordering::Relaxed);
    });
}

/// The seconds from one OSC time to another, which can be earlier.
fn apart(from: u64, to: u64) -> f64 {
    to.wrapping_sub(from) as i64 as f64 / (1u64 << 32) as f64
}

fn warnings(lines: &[Line]) -> Vec<String> {
    let lines = lines.iter();
    lines
        .filter_map(|line| match line {
            Line::Warning(warning) => Some(warning.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn hits_keep_the_beat_over_many_bars() {
    // An odd tempo, so that rounding would add up.
    const BPM: f64 = 487.3;
    const SWING: f64 = 62.0;
    let library = library(
        "const blip = sound('blip', { length: 0.02 })
        export default pattern({ bpm: 487.3, bars: 2, swing: 62 }, [
            blip.play('xx.x x..x'),
            blip.play('x...'),
            blip.play('.... .... .... .... .... .... .... ...x'),
        ])",
    );
    // The steps of one cycle with a hit, once for each hit.
    let first = (0..32).filter(|step| [0, 1, 3, 4, 7].contains(&(step % 8)));
    let mut steps: Vec<u32> = first.chain((0..32).step_by(4)).chain([31]).collect();
    steps.sort();

    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((15, 1));
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());

    let voices = session.voices();
    assert!(voices.len() >= 14 * steps.len());
    let start = voices[0].due;
    let mut early = f64::INFINITY;
    for (index, voice) in voices.iter().enumerate() {
        let step = steps[index % steps.len()];
        let swing = if step % 2 == 1 {
            (SWING - 50.0) / 50.0
        } else {
            0.0
        };
        let steps_before = (index / steps.len() * 32) as f64 + f64::from(step) + swing;
        let expected = steps_before * 60.0 / BPM / 4.0;
        let error = apart(start, voice.due) - expected;
        // A thousandth of what is allowed.
        assert!(error.abs() < 1e-6, "hit {index}: {error}");
        early = early.min(apart(voice.at, voice.due));
    }
    // `scsynth` had each of them in time: it works up to 30 ms ahead.
    assert!(early > 0.04, "{early}");
}

/// The stretches of a recording where the level is above `level`, as where they
/// start and how long they are.
fn stretches(recorded: &[f32], level: f32) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut start = None;
    for (at, sample) in recorded.iter().enumerate() {
        match (sample > &level, start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                found.push((from, at - from));
                start = None;
            }
            _ => {}
        }
    }
    found
}

fn loudest(recorded: &[f32]) -> f32 {
    recorded.iter().copied().fold(0.0, f32::max)
}

fn quietest(recorded: &[f32]) -> f32 {
    recorded.iter().copied().fold(f32::INFINITY, f32::min)
}

#[test]
fn a_hit_cuts_off_the_last_one_on_its_track_only() {
    // A hit every 62.5 ms, over a voice that holds for the whole bar.
    let library = library(
        "const hold = sound('hold')
        export default pattern({ bpm: 240 }, [
            sound('hold', { amp: 0.5 }).play('x... .... .... ....'),
            hold.play('x'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((2, 1));
    let recorded = session.record(&library);
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());

    // Always both tracks, and never more than one voice that is fading on each.
    assert!(quietest(&recorded) > 0.599, "{}", quietest(&recorded));
    let overlaps = stretches(&recorded, 0.601);
    assert!((14..=17).contains(&overlaps.len()), "{overlaps:?}");
    for (start, length) in &overlaps {
        let longest = RATE * 5 / 1000 + 2 * BLOCK;
        assert!(*length <= longest, "{start}: {length}");
    }
    // The start of a bar cuts both.
    assert!(loudest(&recorded) < 1.201, "{}", loudest(&recorded));
    let bar = stretches(&recorded, 0.71);
    assert!(bar.len() <= 1, "{bar:?}");

    // The voices start on the beat in the audio too, to within a block and the
    // jitter of the device's clock.
    for pair in overlaps.windows(2) {
        let step = pair[1].0 - pair[0].0;
        assert!(step.abs_diff(RATE / 16) <= 2 * BLOCK, "{step}");
    }
    // Each hit is told to end exactly when the next one starts.
    let voices = session.voices();
    let track: Vec<_> = voices.iter().filter(|v| v.controls.len() == 3).collect();
    assert!(track.len() > 20);
    for pair in track.windows(2) {
        assert_eq!(session.release_of(pair[0]), [pair[1].due]);
    }
}

#[test]
fn a_voice_that_ignores_its_gate_is_cut_off_with_one_warning() {
    let library = library(
        "export default pattern({ bpm: 240 }, [
            sound('deaf').play('x'),
            sound('hold').play('x'),
            sound('deaf').play('x.'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    let mut lines = session.wait_for_bar((2, 1));
    let recorded = session.record(&library);
    lines.extend(session.finish(Reason::Interrupted));

    let warnings = warnings(&lines);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with("engines/deaf.scd: warning: the engine \"deaf\" does not end"),
        "{warnings:?}"
    );
    // One voice on each track, and for 50 ms after a hit the ones before: first
    // three for 5 ms, then the two that are deaf.
    assert!(quietest(&recorded) > 0.299, "{}", quietest(&recorded));
    assert!(loudest(&recorded) < 0.601, "{}", loudest(&recorded));
    let overlaps = stretches(&recorded, 0.301);
    assert!((14..=17).contains(&overlaps.len()), "{overlaps:?}");
    for (start, length) in overlaps {
        let longest = RATE * 50 / 1000 + 2 * BLOCK;
        assert!(length <= longest, "{start}: {length}");
    }
}

#[test]
fn stereo_preview_lets_tails_overlap() {
    // Four hits long.
    let library = library(
        "export default pattern({ bpm: 240 }, [
            sound('hold', {}, { duration: 0.25 }).play('x'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Stereo));
    session.wait_for_bar((2, 1));
    let recorded = session.record(&library);
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());
    assert!(quietest(&recorded) > 0.399, "{}", quietest(&recorded));
    assert!(loudest(&recorded) < 0.501, "{}", loudest(&recorded));

    // Only the duration ends a voice.
    let voices = session.voices();
    let released = &voices[..voices.len() - 8];
    assert!(released.len() > 16);
    for voice in released {
        let [release] = session.release_of(voice)[..] else {
            panic!("{voice:?}");
        };
        assert!((apart(voice.due, release) - 0.25).abs() < 1e-6);
        assert!(session.sent.about("/n_free", voice.id).is_empty());
    }
}

#[test]
fn stereo_preview_ends_voices_that_would_never_end() {
    // Bars of a second. Neither ends by itself, and one ignores its gate too.
    let library = library(
        "export default pattern({ bpm: 240 }, [
            sound('hold', { amp: 0.01 }).play('x...'),
            sound('deaf', { amp: 0.001 }, { duration: 0.25 }).play('x... .... .... ....'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Stereo));
    let mut lines = session.wait_for_bar((13, 1));
    let recorded = session.record(&library);
    lines.extend(session.finish(Reason::Interrupted));

    // The hits of the last 10 seconds all sound, and no others: 40 and 11, and
    // up to 2 more while they are cut off.
    assert!(quietest(&recorded) > 0.408, "{}", quietest(&recorded));
    assert!(loudest(&recorded) < 0.424, "{}", loudest(&recorded));

    let warnings = warnings(&lines);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    for (warning, engine, since) in [
        (&warnings[0], "hold", "start"),
        (&warnings[1], "deaf", "release"),
    ] {
        let expected = format!(
            "engines/{engine}.scd: warning: the engine \"{engine}\" still sounds 10 seconds after \
             its {since}"
        );
        assert!(warning.starts_with(&expected), "{warning}");
    }

    let voices = session.voices();
    let end = voices.last().unwrap().due;
    for (engine, releases, count) in [("hold", vec![10.0], 8), ("deaf", vec![0.25, 10.25], 2)] {
        let old = voices
            .iter()
            .filter(|v| v.engine == engine && apart(v.due, end) > 11.0);
        let old: Vec<_> = old.collect();
        assert!(old.len() >= count, "{engine}: {}", old.len());
        for voice in old {
            let released = session.release_of(voice);
            assert_eq!(released.len(), releases.len(), "{voice:?}");
            for (released, expected) in released.iter().zip(&releases) {
                assert!((apart(voice.due, *released) - expected).abs() < 1e-6);
            }
            assert_eq!(session.heard.about("/n_end", voice.id).len(), 1);
        }
    }
}

/// More voices than `scsynth` has room for do not get the wrong engine blamed.
#[test]
fn a_voice_that_there_is_no_room_for_is_not_said_to_go_on() {
    // 267 voices a second that stay, so `scsynth` is full after 2 seconds.
    let library = library(
        "const hold = sound('hold', { amp: 0.0001 })
        const blip = sound('blip', { amp: 0.0001, length: 0.02 })
        export default pattern({ bpm: 1000 }, [
            blip.play('x...'),
            hold.play('x'), hold.play('x'), hold.play('x'), hold.play('x'),
        ])",
    );
    let mut session = Session::start(&library, &request(Preview::Stereo));
    // 13 seconds.
    let mut lines = session.wait_for_bar((55, 1));
    lines.extend(session.finish(Reason::Interrupted));
    let warnings = warnings(&lines);
    let (full, others): (Vec<_>, Vec<_>) = warnings
        .iter()
        .partition(|warning| warning.contains("too many nodes"));
    assert!(!full.is_empty());
    assert_eq!(others.len(), 1, "{others:?}");
    assert!(others[0].contains("\"hold\""), "{others:?}");
    // There is room again once the first ones were cut off.
    let voices = session.voices();
    let blips = voices.iter().filter(|v| v.engine == "blip");
    let late = blips.filter(|v| apart(voices[0].due, v.due) > 10.2);
    let played = late.filter(|v| !session.heard.about("/n_go", v.id).is_empty());
    assert!(played.count() > 0);
}

#[test]
fn the_preview_sets_the_output_to_mono_or_stereo() {
    for (preview, mono) in [(Preview::Digitakt, 1), (Preview::Stereo, 0)] {
        let library = library("export const one = sound('blip')");
        let request = Request {
            sound: Some("one"),
            ..request(preview)
        };
        let mut session = Session::start(&library, &request);
        session.finish(Reason::Finished);
        let sent = session.sent.all();
        let master = sent
            .iter()
            .find(|m| m.message.args.first().and_then(|a| a.text()) == Some("aion-master"));
        let args = &master.unwrap().message.args;
        let at = args.iter().position(|a| a.text() == Some("mono")).unwrap();
        assert_eq!(args[at + 1].int(), Some(mono));
    }
}

fn names(lines: &[Line]) -> Vec<&str> {
    let lines = lines.iter();
    lines
        .filter_map(|line| match line {
            Line::Sound(sound) => Some(sound.name.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_batch_plays_each_sound_once_and_in_order() {
    let library = library(
        "const blip = (length) => sound('blip', { length })
        const hold = (id, options) => sound('hold', { id }, options)
        // Ends, is cut off, ends when it is released, is cut off, is cut off.
        export const set = [
            blip(0.2), hold(1), hold(2, { duration: 0.3 }), sound('deaf'), hold(3),
        ]",
    );
    let request = Request {
        sound: Some("set"),
        ..request(Preview::Digitakt)
    };
    let mut session = Session::start(&library, &request);
    let mut lines = Vec::new();
    // Each name comes while its sound plays.
    for count in 1..=5 {
        lines.push(session.next());
        assert_eq!(names(&lines).len(), count, "{lines:?}");
        let voice = &session.voices()[count - 1];
        let since = apart(voice.due, osc::now());
        assert!((0.0..0.1).contains(&since), "{count}: {since}");
    }
    assert_eq!(names(&lines), ["set-1", "set-2", "set-3", "set-4", "set-5"]);
    let rest = session.finish(Reason::Finished);
    let warnings = warnings(&rest);
    assert_eq!((rest.len(), warnings.len()), (1, 1), "{rest:?}");
    assert!(warnings[0].contains("\"deaf\""), "{warnings:?}");

    let voices = session.voices();
    let engines: Vec<_> = voices.iter().map(|v| v.engine.as_str()).collect();
    assert_eq!(engines, ["blip", "hold", "hold", "deaf", "hold"]);
    let ids: Vec<_> = voices.iter().filter_map(|v| v.controls.get("id")).collect();
    assert_eq!(ids, [&1.0, &2.0, &3.0]);
    for (index, pair) in voices.windows(2).enumerate() {
        let [before, next] = pair else { unreachable!() };
        let gap = apart(before.due, next.due);
        let ended = session.heard.about("/n_end", before.id)[0].at;
        if [1, 3].contains(&index) {
            // Cut off after the longest time, exactly when the next one starts.
            assert!((gap - BATCH_LIMIT.as_secs_f64()).abs() < 1e-6, "{gap}");
            assert_eq!(session.release_of(before), [next.due]);
            assert!(apart(next.due, ended) < 0.2);
        } else {
            // The next one only started after it had ended.
            assert!(apart(ended, next.due) > 0.0, "{index}");
            assert!(gap < 1.0, "{index}: {gap}");
        }
    }
    let last = &voices[4];
    let [release] = session.release_of(last)[..] else {
        panic!("the last sound was not cut off");
    };
    assert!((apart(last.due, release) - 3.0).abs() < 1e-6);
}

#[test]
fn one_sound_plays_to_its_end_and_not_in_a_loop() {
    // Longer than a sound of a batch may take.
    let library = library("export const long = [sound('hold', {}, { duration: 3.5 })]");
    let request = Request {
        sound: Some("long-1"),
        ..request(Preview::Digitakt)
    };
    let mut session = Session::start(&library, &request);
    let lines = session.finish(Reason::Finished);
    assert_eq!(names(&lines), ["long-1"]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let [voice] = &session.voices()[..] else {
        panic!("it played more than once");
    };
    let [release] = session.release_of(voice)[..] else {
        panic!("it was not released once");
    };
    assert!((apart(voice.due, release) - 3.5).abs() < 1e-6);
}

#[test]
fn only_a_vary_sound_gets_a_new_seed_each_cycle() {
    let library = library(
        "const sounds = [false, true].map((vary) =>
            sound('blip', { length: 0.02 }, { seed: 5, vary }))
        export default pattern({ bpm: 960, seed: 3 }, sounds.map((s) => s.play('x.......')))",
    );
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((7, 1));
    session.finish(Reason::Interrupted);

    let evaluation = js::evaluate(library.path(), Path::new("main.js")).unwrap();
    let events = evaluation.pattern.unwrap().events;
    assert_eq!(events.len(), 4);
    let seeds: Vec<_> = session
        .voices()
        .iter()
        .map(|voice| voice.controls["seed"] as u32)
        .collect();
    assert!(seeds.len() >= 6 * 4);
    for (index, seed) in seeds.iter().enumerate() {
        let cycle = index as u64 / 4 + 1;
        assert_eq!(*seed, events[index % 4].synth_seed(cycle), "{index}");
    }
    let distinct = |event: usize| {
        let seeds = seeds.iter().skip(event).step_by(4).take(6);
        seeds.collect::<BTreeSet<_>>().len()
    };
    // Tracks take turns, and only the second one varies.
    assert_eq!([0, 1, 2, 3].map(distinct), [1, 6, 1, 6]);
}

#[test]
fn clipping_is_reported_once_in_each_bar_that_has_it() {
    // Only the first bar is too loud, from its start. The meter reports every
    // 50 ms and a cycle takes 626 ms, so that bar starts at another moment
    // between two reports each time.
    let library = library(
        "const loud = sound('blip', { amp: 0.89125 * 2, length: 0.02 })
        const fine = sound('blip', { amp: 0.8, length: 0.02 })
        export default pattern({ bpm: 480 / 0.626, bars: 2 }, [
            loud.play('x.x. .... .... .... .... .... .... ....'),
            fine.play('.... .... x... .... x... .... x... ....'),
        ])",
    );
    fs::write(
        library.path().join("engines/blip.scd"),
        BLIP.replace("specs: (", "specs: (amp: [0, 4], "),
    )
    .unwrap();
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    let mut lines = session.wait_for_bar((21, 1));
    lines.extend(session.finish(Reason::Interrupted));
    let mut bars = Vec::new();
    let mut highest = 0.0f64;
    for line in &lines {
        match line {
            Line::Bar { cycle, bar } => bars.push((*cycle, *bar, 0)),
            Line::Clip { over_db } => {
                // The first report can come before the loudest moment.
                assert!((0.0..6.2).contains(over_db), "{over_db}");
                highest = highest.max(*over_db);
                bars.last_mut().expect("a bar comes first").2 += 1;
            }
            line => panic!("{line:?}"),
        }
    }
    let cycles = (1..=20).flat_map(|cycle| [(cycle, 1, 1), (cycle, 2, 0)]);
    assert_eq!(bars[..40], cycles.collect::<Vec<_>>());
    assert!((highest - 6.02).abs() < 0.1, "{highest}");
}

#[test]
fn a_file_that_cannot_play_is_refused_before_there_is_sound() {
    let library = library(
        "export const wild = sound('hold', { id: 2000 })
        export const fine = [sound('hold')]
        export const broken = sound('broken')
        export default pattern({ bpm: 120 }, [fine[0].play([{ id: -1 }, { nothing: 1 }])])",
    );
    fs::write(
        library.path().join("engines/broken.scd"),
        "SynthDef(\\broken, {\n\tSinOsc.ar(;\n})",
    )
    .unwrap();
    fs::write(library.path().join("empty.js"), "").unwrap();
    let refused = |file: &str, sound: Option<&str>| -> Error {
        let request = Request {
            file: Path::new(file),
            sound,
            ..request(Preview::Digitakt)
        };
        let result = prepare(library.path(), &SearchEnv::from_process(), &request);
        result.map(drop).unwrap_err()
    };
    let problems = |error: &Error| -> Vec<String> {
        let diagnostics = error.diagnostics.iter();
        diagnostics.map(ToString::to_string).collect()
    };

    let error = refused("main.js", None);
    assert_eq!(error.code, "play_failed");
    let found = problems(&error);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(
        found[0].starts_with("main.js:4: error: track 1, step 1: id is -1"),
        "{found:?}"
    );
    assert!(found[1].contains("track 1, step 2"), "{found:?}");

    let found = problems(&refused("main.js", Some("wild")));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("main.js:1: error: wild: id is 2000"),
        "{found:?}"
    );

    let found = problems(&refused("main.js", Some("broken")));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("engines/broken.scd:2: error: "),
        "{found:?}"
    );

    let error = refused("main.js", Some("nothing"));
    assert_eq!(error.code, "sound_not_found");
    assert!(error.message.contains("fine (a batch of 1)"), "{error}");
    let error = refused("empty.js", None);
    assert_eq!(error.code, "no_pattern");
    assert!(error.message.contains("--sound"), "{error}");
}
