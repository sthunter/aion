//! A stand-in for the user's session: a library, and Aion playing from it.
//!
//! Nothing here makes sound: [`Session::start`] is the only way that a test
//! starts live audio, and it sets `AION_SILENT=1` first. Everything that Aion
//! and `scsynth` tell each other goes through a relay that writes it down.

// Each test program uses another part of this.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use aion_engine::live::{Preview, SILENT_VAR, bus};
use aion_engine::osc::{self, Arg, Message, message};
use aion_engine::play::{Line, Reason, Request, prepare};
use aion_engine::supercollider::{SearchEnv, resolve};
use aion_engine::timeline::Timeline;
use aion_engine::wav::read_float;
use tempfile::TempDir;

/// Plays the constant `amp` until its gate goes to 0, so that the level on the
/// bus tells how many voices there are.
pub const HOLD: &str = r#"SynthDef(\hold, { |out = 0, amp = 0.1, seed = 0, voice = 0, gate = 1, id = 0|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, DC.ar(amp) * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2) ! 2);
}, metadata: (specs: (id: [0, 1000])))
"#;

/// The same, but it ignores its gate.
pub const DEAF: &str = r#"SynthDef(\deaf, { |out = 0, amp = 0.1, seed = 0, voice = 0, gate = 1|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Out.ar(out, DC.ar(amp) ! 2);
})
"#;

/// A tone that ends by itself.
pub const BLIP: &str = r#"SynthDef(\blip, { |out = 0, amp = 0.1, seed = 0, voice = 0, gate = 1, length = 0.2|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	Line.kr(0, 1, length, doneAction: 2);
	Out.ar(out, SinOsc.ar(1000, 0, amp) * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2) ! 2);
}, metadata: (specs: (length: [0.01, 10])))
"#;

/// Records the bus of the voices for as long as the buffer lasts.
pub const PROBE: &str = r#"SynthDef(\probe, { |out = 0, amp = 0, seed = 0, voice = 0, gate = 1, voices = 0|
	RandID.ir(voice);
	RandSeed.ir(1, seed);
	RecordBuf.ar(In.ar(voices, 2), 0, loop: 0, doneAction: 2);
	Out.ar(out, Silent.ar ! 2);
}, metadata: (specs: (voices: [0, 1000])))
"#;

/// `aion.json` of a library.
pub const CONFIG: &str = r#"{"sc_version": "3.14.1", "sc_path": "stand-ins"}"#;

pub const RATE: usize = 48000;
/// What `scsynth` calculates at once.
pub const BLOCK: usize = 64;

/// A library with the engines above and the file `main.js`.
pub fn library(js: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    fs::create_dir(dir.path().join("engines")).unwrap();
    write("aion.json", CONFIG);
    write("engines/hold.scd", HOLD);
    write("engines/deaf.scd", DEAF);
    write("engines/blip.scd", BLIP);
    write("engines/probe.scd", PROBE);
    write("main.js", js);

    setup_relay(&dir);
    dir
}

pub fn setup_relay(dir: &TempDir) {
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
given="$(cat "$dir/given")"
rm "$dir/given"
[ "$given" = taken ] && echo "something is already using it" && exit 1
shift 2
echo $$ > "$dir/pid"
exec "$real" -u "$given" "$@""#,
            dir = dir.path().display(),
            scsynth = real.scsynth.display(),
        ),
    );
}

/// A message and when it was relayed, in OSC time.
#[derive(Debug, Clone)]
pub struct Relayed {
    pub at: u64,
    /// The time of the bundle that it was in.
    pub due: Option<u64>,
    pub message: Message,
}

/// The messages in a packet, with the time of their bundle.
pub fn unpack(packet: &[u8]) -> Vec<(Option<u64>, Message)> {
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
pub struct Log(pub Arc<Mutex<Vec<Relayed>>>);

impl Log {
    pub fn add(&self, packet: &[u8]) {
        let at = osc::now();
        let mut log = self.0.lock().unwrap();
        log.extend(
            unpack(packet)
                .into_iter()
                .map(|(due, message)| Relayed { at, due, message }),
        );
    }

    pub fn all(&self) -> Vec<Relayed> {
        self.0.lock().unwrap().clone()
    }

    /// Those to or from this address about this node.
    pub fn about(&self, address: &str, node: i32) -> Vec<Relayed> {
        let mut found = self.all();
        found.retain(|m| m.message.address == address && m.message.args[0].int() == Some(node));
        found
    }
}

/// A voice that Aion started.
#[derive(Debug)]
pub struct Voice {
    pub at: u64,
    pub due: u64,
    pub id: i32,
    pub engine: String,
    pub controls: BTreeMap<String, f64>,
}

/// Aion, playing.
pub struct Session {
    pub lines: Receiver<Line>,
    pub timeline: Timeline,
    pub stop: Arc<AtomicBool>,
    pub player: Option<JoinHandle<Reason>>,
    pub relay: Option<JoinHandle<()>>,
    /// What Aion sent, and what `scsynth` answered.
    pub sent: Log,
    pub heard: Log,
    /// The port of the real `scsynth`.
    pub port: u16,
}

pub fn request(preview: Preview) -> Request<'static> {
    Request {
        file: Path::new("main.js"),
        sound: None,
        once: true,
        preview,
        device: None,
        midi: None,
    }
}

/// A port for `scsynth` that no other test takes until it runs. The system gives
/// out ports from 49152 on, so none of these.
fn free_port() -> u16 {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    loop {
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let port = 20000 + ((std::process::id() % 200) * 100 + count) % 20000;
        let port = u16::try_from(port).unwrap();
        if UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return port;
        }
    }
}

impl Session {
    pub fn start(library: &TempDir, request: &Request) -> Self {
        static MUTE: Once = Once::new();
        // SAFETY: nothing in this program reads the environment other than
        // through the standard library, which locks it.
        MUTE.call_once(|| unsafe { std::env::set_var(SILENT_VAR, "1") });

        let (playback, warnings) =
            prepare(library.path(), &SearchEnv::from_process(), request).unwrap();
        assert_eq!(warnings, []);
        let timeline = playback.timeline();
        let (sender, lines) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let player = std::thread::spawn(move || playback.run(stopping, &sender));

        let give = |port: &str| {
            let new = library.path().join("given.new");
            fs::write(&new, port).unwrap();
            fs::rename(new, library.path().join("given")).unwrap();
        };
        let asked = library.path().join("asked");
        let deadline = Instant::now() + Duration::from_secs(30);
        let front = loop {
            assert!(Instant::now() < deadline, "scsynth was not started");
            std::thread::sleep(Duration::from_millis(5));
            let Ok(port) = fs::read_to_string(&asked) else {
                continue;
            };
            fs::remove_file(&asked).unwrap();
            let port: u16 = port.trim().parse().unwrap();
            match UdpSocket::bind((Ipv4Addr::LOCALHOST, port)) {
                Ok(front) => break front,
                // Another test took it since Aion found it free. Aion asks for
                // another one then.
                Err(_) => give("taken"),
            }
        };
        let back = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = free_port();
        back.connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        give(&port.to_string());

        let (sent, heard) = (Log::default(), Log::default());
        let relay = std::thread::spawn({
            let (stop, sent, heard) = (stop.clone(), sent.clone(), heard.clone());
            move || relay(&front, &back, &stop, &sent, &heard)
        });
        let session = Self {
            lines,
            timeline,
            stop,
            player: Some(player),
            relay: Some(relay),
            sent,
            heard,
            port,
        };
        let line = session.next();
        let Line::Start(start) = line else {
            panic!("playing did not start: {line:?}");
        };
        assert!(start.silent);
        assert_eq!(start.preview, request.preview);
        session
    }

    #[track_caller]
    pub fn next(&self) -> Line {
        self.lines.recv_timeout(Duration::from_secs(30)).unwrap()
    }

    /// Waits for the start of this bar, and returns every line up to it.
    #[track_caller]
    pub fn wait_for_bar(&self, wanted: (u64, u32)) -> Vec<Line> {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut lines = Vec::new();
        loop {
            assert!(Instant::now() < deadline, "there was no bar {wanted:?}");
            lines.push(self.next());
            if matches!(lines.last(), Some(Line::Bar { cycle, bar }) if (*cycle, *bar) == wanted) {
                return lines;
            }
        }
    }

    /// The lines that are left, up to the end of playing.
    #[track_caller]
    pub fn finish(&mut self, reason: Reason) -> Vec<Line> {
        if reason == Reason::Interrupted {
            self.stop.store(true, Ordering::Relaxed);
        }
        assert_eq!(self.player.take().unwrap().join().unwrap(), reason);
        let mut lines: Vec<_> = self.lines.iter().collect();
        assert_eq!(lines.pop(), Some(Line::Stop { reason }));
        self.relay.take().unwrap().join().unwrap();
        lines
    }

    pub fn voices(&self) -> Vec<Voice> {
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
    pub fn release_of(&self, voice: &Voice) -> Vec<u64> {
        let messages = self.sent.about("/n_set", voice.id);
        messages.iter().map(|m| m.due.unwrap()).collect()
    }

    /// Records the sum of all voices for a second, as another client of
    /// `scsynth`. One channel, as both are the same.
    pub fn record(&self, library: &TempDir) -> Vec<f32> {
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

pub fn relay(front: &UdpSocket, back: &UdpSocket, stop: &AtomicBool, sent: &Log, heard: &Log) {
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
pub fn apart(from: u64, to: u64) -> f64 {
    to.wrapping_sub(from) as i64 as f64 / (1u64 << 32) as f64
}

pub fn warnings(lines: &[Line]) -> Vec<String> {
    let lines = lines.iter();
    lines
        .filter_map(|line| match line {
            Line::Warning(warning) => Some(warning.to_string()),
            _ => None,
        })
        .collect()
}
