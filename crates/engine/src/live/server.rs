//! One `scsynth` process that plays to the audio device.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, UdpSocket};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use super::{Preview, bus};
use crate::config;
use crate::osc::{self, Arg, Message, message};
use crate::process::{Guarded, Scratch};
use crate::render::MEMORY_KB;
use crate::report::Error;

/// How long `scsynth` may take to open the audio device. Generous because macOS
/// can delay the first launch of a newly installed program.
const STARTUP: Duration = Duration::from_secs(30);
/// How long it may take to answer.
pub(super) const ANSWER: Duration = Duration::from_secs(10);
/// How long it may take to quit by itself.
const QUIT: Duration = Duration::from_secs(2);

/// The longest that [`Server::next`] waits.
const TICK: Duration = Duration::from_millis(20);

/// How often to try another port when something else takes the one that was
/// free.
const PORT_ATTEMPTS: u32 = 5;

/// How many posted lines to keep. Starting up posts one for every device.
const MAX_POSTED: usize = 200;

pub(super) struct Settings {
    pub scsynth: PathBuf,
    /// The default output if `None`.
    pub device: Option<String>,
    pub preview: Preview,
    pub silent: bool,
    /// Set to give up waiting.
    pub stopping: Arc<AtomicBool>,
}

pub(super) struct Server {
    process: Guarded,
    port: u16,
    socket: UdpSocket,
    packet: Vec<u8>,
    lines: Receiver<String>,
    /// The last lines.
    posted: VecDeque<String>,
    /// Holds the SynthDefs to load.
    directory: Scratch,
    /// The number of the last request.
    request: i32,
    stopping: Arc<AtomicBool>,
}

pub(super) enum Heard {
    Message(Message),
    Posted(String),
}

fn failed(reason: impl std::fmt::Display) -> Error {
    Error::new("scsynth_failed", format!("could not start audio: {reason}"))
}

// The nominal rate precedes the measured rate in /status.reply.
fn has_nominal_rate(status: &Message) -> bool {
    status
        .args
        .get(7)
        .and_then(osc::Value::number)
        .is_some_and(|rate| rate.is_finite() && rate > 0.0)
}

impl Server {
    /// Starts `scsynth` with the safety bus and `engines`, and returns once the
    /// bus runs.
    pub fn boot(settings: &Settings, engines: &BTreeMap<String, Vec<u8>>) -> Result<Self, Error> {
        let mut attempts = 1..=PORT_ATTEMPTS;
        let mut server = loop {
            match Self::launch(settings)? {
                Some(server) => break server,
                None if attempts.next().is_some() => {}
                None => return Err(failed("no UDP port stayed free")),
            }
        };
        server.check_device(settings.device.as_deref())?;

        // Asks for the reports of the master synth.
        server.send(&message("/notify", &[Arg::Int(1)]))?;
        server.wait("/done", |_| true)?;
        server.send(&message("/status", &[]))?;
        let mut valid_rate = false;
        server.wait("/status.reply", |status| {
            valid_rate = has_nominal_rate(status);
            true
        })?;
        if !valid_rate {
            return Err(Error::new(
                "audio_rate",
                "scsynth did not report a valid nominal sample rate for the audio device",
            ));
        }

        for message in bus::setup(settings.preview, settings.silent) {
            server.send(&message)?;
            // The SynthDef has to be there before the synth starts.
            let request = server.sync()?;
            server.wait("/synced", |reply| answers(reply, request))?;
        }
        // Shows that the master synth is there and that the device runs.
        server.wait(bus::LEVELS, |_| true)?;
        for synthdef in engines.values() {
            let request = server.load(synthdef)?;
            server.wait("/synced", |reply| answers(reply, request))?;
        }
        Ok(server)
    }

    /// Waits until `scsynth` has a port and an audio device. `None` if another
    /// program took the port first.
    fn launch(settings: &Settings) -> Result<Option<Self>, Error> {
        // With port 0, scsynth would choose a free one but not say which.
        let free = |address| UdpSocket::bind((address, 0));
        let port = free(Ipv4Addr::LOCALHOST)
            .and_then(|socket| socket.local_addr())
            .map_err(failed)?
            .port();
        let socket = free(Ipv4Addr::LOCALHOST).map_err(failed)?;
        socket
            .connect((Ipv4Addr::LOCALHOST, port))
            .and_then(|()| socket.set_read_timeout(Some(TICK)))
            .map_err(failed)?;

        let mut command = Command::new(&settings.scsynth);
        command
            .args(["-u", &port.to_string(), "-B", "127.0.0.1"])
            .args(["-i", "0", "-o", "2"])
            .args(["-m", MEMORY_KB])
            .args(["-r", &bus::GENERATORS.to_string()])
            // Clip at full scale whatever else goes wrong.
            .args(["-s", "1"])
            // Load no SynthDefs that the user keeps for other work, and do not
            // announce the server on the network.
            .args(["-D", "0", "-R", "0"]);
        if let Some(device) = &settings.device {
            // Last, as a second name after it would be another device.
            command.args(["-H", device]);
        }
        let (output, input) = std::io::pipe().map_err(failed)?;
        command
            .stdin(Stdio::null())
            .stdout(input.try_clone().map_err(failed)?)
            .stderr(input)
            // Ctrl-C goes to every process of a group. Aion decides itself when
            // to stop scsynth.
            .process_group(0);
        let process = Guarded::spawn(&mut command)
            .map_err(|e| failed(format!("{}: {e}", settings.scsynth.display())))?;
        // It holds the other end of the pipe.
        drop(command);
        let (sender, lines) = channel();
        std::thread::Builder::new()
            .name("aion-scsynth".to_owned())
            .spawn(move || forward(output, &sender))
            .map_err(failed)?;

        let mut server = Self {
            process,
            port,
            socket,
            packet: vec![0; 1 << 16],
            lines,
            posted: VecDeque::new(),
            directory: Scratch::new("live").map_err(failed)?,
            request: 0,
            stopping: settings.stopping.clone(),
        };
        // Nothing is sent before this line: until then, the port could still
        // belong to another server.
        let ready = |heard: &Heard| match heard {
            Heard::Posted(line) => line.contains("server ready"),
            Heard::Message(_) => false,
        };
        match server.wait_until(STARTUP, ready) {
            Ok(()) => Ok(Some(server)),
            Err(_) if server.has_posted("already using it") => Ok(None),
            Err(reason) => {
                let problem = server.posted.iter().find(|line| {
                    let line = line.to_lowercase();
                    line.contains("error") || line.contains("could not")
                });
                Err(match problem {
                    Some(problem) => failed(format!("{reason}; it posted {problem:?}")),
                    None => failed(reason),
                })
            }
        }
    }

    fn has_posted(&self, text: &str) -> bool {
        self.posted.iter().any(|line| line.contains(text))
    }

    /// `scsynth` plays to the default output if it cannot find a device, which
    /// could be loudspeakers instead of headphones.
    fn check_device(&self, wanted: Option<&str>) -> Result<(), Error> {
        let Some(wanted) = wanted else {
            return Ok(());
        };
        if self.has_posted(&format!("\"{wanted}\" Output Device")) {
            return Ok(());
        }
        // As in `   0 : "Mac mini Speakers"`.
        let devices = self.posted.iter().filter_map(|line| {
            let (number, name) = line.split_once(" : ")?;
            number.trim().parse::<u32>().ok()?;
            Some(name.trim())
        });
        let devices: Vec<_> = devices.collect();
        Err(Error::new(
            "audio_device_not_found",
            format!(
                "there is no audio output called {wanted:?}; set --device or audio_device in {} \
                 to the exact name of one of these, or neither to use the default output: {}",
                config::FILE_NAME,
                devices.join(", ")
            ),
        ))
    }

    pub fn pid(&self) -> u32 {
        self.process.id()
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Another handle to send with.
    pub fn socket(&self) -> std::io::Result<UdpSocket> {
        self.socket.try_clone()
    }

    pub fn send(&self, packet: &[u8]) -> Result<(), Error> {
        self.socket.send(packet).map(drop).map_err(failed)
    }

    /// Asks for a reply once everything sent before is done. Returns the number
    /// of the reply, see [`answers`].
    fn sync(&mut self) -> Result<i32, Error> {
        self.request += 1;
        self.send(&message("/sync", &[Arg::Int(self.request)]))?;
        Ok(self.request)
    }

    /// Starts loading a SynthDef. Returns the number of the reply that says it
    /// is done, see [`answers`].
    pub fn load(&mut self, synthdef: &[u8]) -> Result<i32, Error> {
        // In a file, as a message can only hold 9 kB on macOS.
        let name = format!("{}.scsyndef", self.request + 1);
        let path = self.directory.0.join(name);
        std::fs::write(&path, synthdef).map_err(failed)?;
        let path = path
            .to_str()
            .ok_or_else(|| failed("the path of the temporary folder is not valid UTF-8"))?;
        self.send(&message("/d_load", &[Arg::Text(path)]))?;
        self.sync()
    }

    /// Waits a moment for `scsynth` to say something. The error says how it
    /// died.
    pub fn next(&mut self) -> Result<Option<Heard>, String> {
        if let Some(status) = self.process.exited() {
            // What it posted last can explain why.
            while let Ok(line) = self.lines.recv_timeout(TICK) {
                self.keep(line);
            }
            return Err(describe(status));
        }
        if let Ok(line) = self.lines.try_recv() {
            self.keep(line.clone());
            return Ok(Some(Heard::Posted(line)));
        }
        let received = self.socket.recv(&mut self.packet);
        Ok(received
            .ok()
            .and_then(|size| osc::parse(&self.packet[..size]))
            .map(Heard::Message))
    }

    fn keep(&mut self, line: String) {
        if self.posted.len() == MAX_POSTED {
            self.posted.pop_front();
        }
        self.posted.push_back(line);
    }

    fn wait_until(
        &mut self,
        limit: Duration,
        mut done: impl FnMut(&Heard) -> bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if self.stopping.load(Ordering::Relaxed) {
                return Err("it was stopped".to_owned());
            }
            if self.next()?.is_some_and(|heard| done(&heard)) {
                return Ok(());
            }
        }
        let seconds = limit.as_secs();
        Err(format!("scsynth did not answer within {seconds} seconds"))
    }

    /// Waits for a message to `address` that is `done`. Any failure that
    /// `scsynth` reports in the meantime is an error.
    fn wait(&mut self, address: &str, mut done: impl FnMut(&Message) -> bool) -> Result<(), Error> {
        let mut failure = None;
        let result = self.wait_until(ANSWER, |heard| {
            let Heard::Message(message) = heard else {
                return false;
            };
            failure = describe_failure(message);
            failure.is_some() || (message.address == address && done(message))
        });
        match failure {
            Some(failure) => Err(failed(format!("scsynth reported: {failure}"))),
            None => result.map_err(failed),
        }
    }

    /// Stops the sound and lets `scsynth` close the audio device by itself. The
    /// error says why it had to be killed, or how it crashed.
    pub fn quit(mut self) -> Result<(), String> {
        // As it quits, scsynth 3.14.1 crashes if a synth still runs: it cannot
        // clean up a limiter, and it unloads the code of the others too early.
        // Voices that are still to come would start after the rest was freed.
        let sent = self
            .send(&message("/clearSched", &[]))
            .and_then(|()| self.send(&message("/g_deepFree", &[Arg::Int(0)])))
            .and_then(|()| self.send(&message("/quit", &[])));
        sent.map_err(|e| e.message)?;
        let deadline = Instant::now() + QUIT;
        while Instant::now() < deadline {
            if let Some(status) = self.process.exited() {
                return if status.success() {
                    Ok(())
                } else {
                    Err(describe(status))
                };
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(format!(
            "scsynth did not quit within {} seconds",
            QUIT.as_secs()
        ))
    }
}

/// Whether `reply` says that the request with this number is done.
pub(super) fn answers(reply: &Message, request: i32) -> bool {
    reply.address == "/synced" && reply.args.first().and_then(osc::Value::int) == Some(request)
}

/// What a `/fail` message says.
pub(super) fn describe_failure(message: &Message) -> Option<String> {
    (message.address == "/fail").then(|| {
        let parts: Vec<_> = message.args.iter().filter_map(osc::Value::text).collect();
        parts.join(": ")
    })
}

fn describe(status: ExitStatus) -> String {
    match status.signal() {
        Some(signal) => format!("scsynth crashed (signal {signal})"),
        None => format!("scsynth quit ({status})"),
    }
}

/// Passes on the lines that `scsynth` posts until it is gone. Never waits for
/// the receiver, as that would make `scsynth` wait too.
fn forward(output: impl Read, sender: &Sender<String>) {
    let mut output = BufReader::new(output);
    let mut line = Vec::new();
    while let Ok(1..) = output.read_until(b'\n', &mut line) {
        let text = String::from_utf8_lossy(&line).trim_end().to_owned();
        line.clear();
        if !text.is_empty() && sender.send(text).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osc::Value::Number;

    #[test]
    fn status_requires_a_positive_finite_nominal_rate() {
        let mut status = Message {
            address: "/status.reply".into(),
            args: vec![Number(1.0); 7],
        };
        assert!(!has_nominal_rate(&status));
        status.args.extend([Number(0.0), Number(48000.0)]);
        for rate in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            status.args[7] = Number(rate);
            assert!(!has_nominal_rate(&status));
        }
        for rate in [44100.0, 48000.0] {
            status.args[7] = Number(rate);
            assert!(has_nominal_rate(&status));
        }
    }
}
