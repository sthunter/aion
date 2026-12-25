//! Playing voices live, in an `scsynth` behind a safety bus.
//!
//! A supervisor thread listens to `scsynth` and starts it again if it dies.

pub mod bus;
mod server;

use std::collections::BTreeMap;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::Serialize;

use crate::config::Config;
use crate::osc::{Message, NOW, Value};
use crate::pattern::Params;
use crate::render::problem;
use crate::report::Error;
use crate::supercollider::Installation;
use server::{ANSWER, Heard, Server, Settings, answers, describe_failure};

/// Environment variable that mutes the hardware output, unless it is empty or
/// `0`. Everything else works as usual, the reported levels too.
pub const SILENT_VAR: &str = "AION_SILENT";

/// How long to wait before each attempt to start `scsynth` again. A device that
/// was just unplugged can take a moment to go away.
const RESTARTS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(500),
    Duration::from_secs(2),
];

/// What live audio is meant to sound like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Preview {
    /// In mono, as an export for a Digitakt 1 would be.
    #[default]
    Digitakt,
    Stereo,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Sent 20 times a second.
    Levels(Levels),
    /// The voice with this node ID started. One that `scsynth` has no room for
    /// never does.
    Started(i32),
    /// This voice is gone, however it ended.
    Ended(i32),
    /// This voice was cut off, but it was still there [`bus::CUT_LIMIT`] later
    /// and had to be freed.
    Overdue(i32),
    /// Sent 20 times a second, and at each change of the mark.
    Loudest(Loudest),
    /// Something did not play as asked, such as a voice of an engine that is
    /// not loaded.
    Problem(String),
    /// `scsynth` died, for this reason, and is being started again. All voices
    /// are gone, without an [`Event::Ended`].
    Crashed(String),
    /// `scsynth` runs again, with the same engines.
    Recovered,
    /// `scsynth` could not be started again. This is the last event.
    Failed(Error),
}

/// What leaves the safety bus, before silent mode mutes it. 1.0 is full scale,
/// and each pair is left and right.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Levels {
    /// Falls by 60 dB in 3 seconds. At [`bus::CEILING`], the limiter is at work.
    pub peak: [f32; 2],
    /// Since the last report.
    pub rms: [f32; 2],
}

/// What went into the limiter since the last report.
///
/// `scsynth` works ahead of what is heard, by as much as the audio device
/// needs, so this comes early. The mark tells what it belongs to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudest {
    /// The highest peak of both channels. Above [`bus::CEILING`], it says how
    /// far the limiter had to turn the sound down.
    pub peak: f32,
    /// The number given to [`Live::mark_at`], or 0 before the first one.
    pub mark: i32,
}

impl Loudest {
    fn read(message: &Message) -> Option<Self> {
        if message.address != bus::LOUDEST {
            return None;
        }
        // After the node and reply IDs.
        let value = |at: usize| Some(message.args.get(at)?.number()? as f32);
        Some(Self {
            peak: value(2)?.max(value(3)?),
            mark: value(4)? as i32,
        })
    }
}

impl Levels {
    fn read(message: &Message) -> Option<Self> {
        if message.address != bus::LEVELS {
            return None;
        }
        // After the node and reply IDs, a peak and an RMS for each channel.
        let level = |at: usize| Some(message.args.get(at)?.number()? as f32);
        Some(Self {
            peak: [level(2)?, level(4)?],
            rms: [level(3)?, level(5)?],
        })
    }
}

/// A live `scsynth`. Dropping it stops the sound and the process.
pub struct Live {
    link: Arc<Mutex<Option<Link>>>,
    loader: Loader,
    supervisor: Option<JoinHandle<()>>,
    stopping: Arc<AtomicBool>,
    silent: bool,
    /// The number of voices so far.
    voices: AtomicI32,
}

/// The way to the `scsynth` that runs now.
struct Link {
    socket: UdpSocket,
    pid: u32,
    port: u16,
}

/// Loads engines into the `scsynth` of a [`Live`], from any thread.
#[derive(Clone)]
pub struct Loader(Sender<Load>);

/// An engine to load.
struct Load {
    engine: String,
    synthdef: Vec<u8>,
    reply: Sender<Result<(), Error>>,
}

impl Live {
    /// Starts `scsynth` on the output `audio_device`. It is silent if
    /// [`SILENT_VAR`] says so. The events have to be received, or they pile up.
    ///
    /// Setting `stopping` ends the sound at once, also while this still waits
    /// for `scsynth`. Dropping the result sets it too.
    pub fn start(
        config: &Config,
        installation: &Installation,
        preview: Preview,
        stopping: Arc<AtomicBool>,
    ) -> Result<(Self, Receiver<Event>), Error> {
        let silent = std::env::var_os(SILENT_VAR).is_some_and(|v| !v.is_empty() && v != "0");
        let settings = Settings {
            scsynth: installation.binaries.scsynth.clone(),
            device: config.audio_device.clone(),
            preview,
            silent,
            stopping: stopping.clone(),
        };
        let server = Server::boot(&settings, &BTreeMap::new())?;
        let link = Arc::new(Mutex::new(Some(Link::to(&server)?)));
        let (loads, requested) = channel();
        let (events, received) = channel();
        let supervisor = Supervisor {
            settings,
            engines: BTreeMap::new(),
            loads: requested,
            loading: Vec::new(),
            events,
            link: link.clone(),
        };
        let supervisor = std::thread::Builder::new()
            .name("aion-live".to_owned())
            .spawn(move || supervisor.run(server))
            .map_err(|e| Error::new("internal", format!("could not start a thread: {e}")))?;
        let live = Self {
            link,
            loader: Loader(loads),
            supervisor: Some(supervisor),
            stopping,
            silent,
            voices: AtomicI32::new(0),
        };
        Ok((live, received))
    }

    /// See [`Loader::load`].
    pub fn load(&self, engine: &str, synthdef: &[u8]) -> Result<(), Error> {
        self.loader.load(engine, synthdef)
    }

    /// Loading can take a while, so another thread may have to do it.
    pub fn loader(&self) -> Loader {
        self.loader.clone()
    }

    /// Starts a voice now and returns its node ID. `None` while `scsynth` is
    /// being restarted: the voice is left out.
    pub fn play(&self, engine: &str, params: &Params, seed: u32) -> Option<i32> {
        self.play_at(NOW, engine, params, seed)
    }

    /// Like [`Live::play`] for a voice that starts at an OSC time, see
    /// [`crate::osc::now`].
    pub fn play_at(&self, time: u64, engine: &str, params: &Params, seed: u32) -> Option<i32> {
        let id = bus::voice_id(self.voices.fetch_add(1, Ordering::Relaxed));
        self.send(&bus::voice(time, engine, id, seed, params))?;
        Some(id)
    }

    /// Sets the gate of a voice to 0 at an OSC time. How long it still sounds
    /// is up to its engine.
    pub fn release_at(&self, time: u64, voice: i32) {
        self.send(&bus::release(time, voice));
    }

    /// Like [`Live::release_at`], but the voice is freed if it does not end
    /// within [`bus::CUT_LIMIT`]. [`Event::Overdue`] reports that.
    pub fn cut_at(&self, time: u64, voice: i32) {
        self.send(&bus::release(time, voice));
        self.send(&bus::end(time, voice));
    }

    /// Changes parameters of a voice at an OSC time. That can be the time at
    /// which the voice starts, but not an earlier one.
    pub fn set_at(&self, time: u64, voice: i32, params: &Params) {
        self.send(&bus::set(time, voice, params));
    }

    /// Sets the mark at an OSC time, which tells what the reports of
    /// [`Loudest`] belong to. Numbers up to 2^24 are exact.
    pub fn mark_at(&self, time: u64, number: i32) {
        self.send(&bus::mark(time, number));
    }

    /// `None` if `scsynth` is not there.
    fn send(&self, packet: &[u8]) -> Option<()> {
        let link = lock(&self.link);
        link.as_ref()?.socket.send(packet).ok().map(drop)
    }

    /// The process ID of `scsynth`, unless it is being restarted.
    pub fn pid(&self) -> Option<u32> {
        lock(&self.link).as_ref().map(|link| link.pid)
    }

    /// The UDP port of `scsynth`, unless it is being restarted.
    pub fn port(&self) -> Option<u16> {
        lock(&self.link).as_ref().map(|link| link.port)
    }

    /// Whether the hardware output is muted.
    pub fn is_silent(&self) -> bool {
        self.silent
    }
}

impl Loader {
    /// Loads a compiled SynthDef, replacing one with the same name: voices that
    /// start later use it, even if they were sent before. It is loaded again
    /// whenever `scsynth` has to be restarted.
    pub fn load(&self, engine: &str, synthdef: &[u8]) -> Result<(), Error> {
        let (reply, answer) = channel();
        let load = Load {
            engine: engine.to_owned(),
            synthdef: synthdef.to_owned(),
            reply,
        };
        // Either fails if scsynth died or was given up.
        let answer = self.0.send(load).ok().and_then(|()| {
            // It may be restarting.
            answer.recv_timeout(ANSWER * 2).ok()
        });
        answer.unwrap_or_else(|| {
            Err(Error::new(
                "engine_not_loaded",
                format!("scsynth stopped before it had loaded the engine {engine:?}"),
            ))
        })
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
    }
}

impl Link {
    fn to(server: &Server) -> Result<Self, Error> {
        let socket = server
            .socket()
            .map_err(|e| Error::new("internal", format!("could not share a socket: {e}")))?;
        Ok(Self {
            socket,
            pid: server.pid(),
            port: server.port(),
        })
    }
}

/// A panic elsewhere does not make the link unusable.
fn lock(link: &Mutex<Option<Link>>) -> MutexGuard<'_, Option<Link>> {
    link.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Supervisor {
    settings: Settings,
    /// What to load after a restart: only engines that loaded before, as
    /// `scsynth` can crash on one that is damaged.
    engines: BTreeMap<String, Vec<u8>>,
    loads: Receiver<Load>,
    /// The engines being loaded, with the number of the request.
    loading: Vec<(i32, Load)>,
    events: Sender<Event>,
    link: Arc<Mutex<Option<Link>>>,
}

impl Supervisor {
    fn run(mut self, mut server: Server) {
        while let Err(reason) = self.serve(&mut server) {
            *lock(&self.link) = None;
            drop(server);
            // Tells whoever waits for these.
            self.loading.clear();
            self.tell(Event::Crashed(reason));
            server = match self.restart() {
                Ok(server) => server,
                Err(_) if self.stopping() => return,
                Err(error) => return self.tell(Event::Failed(error)),
            };
            self.tell(Event::Recovered);
        }
        *lock(&self.link) = None;
        if let Err(problem) = server.quit() {
            self.tell(Event::Problem(problem));
        }
    }

    fn stopping(&self) -> bool {
        self.settings.stopping.load(Ordering::Relaxed)
    }

    fn tell(&self, event: Event) {
        // Nobody has to listen.
        let _ = self.events.send(event);
    }

    /// Returns when it is time to stop. The error says how `scsynth` died.
    fn serve(&mut self, server: &mut Server) -> Result<(), String> {
        while !self.stopping() {
            while let Ok(load) = self.loads.try_recv() {
                match server.load(&load.synthdef) {
                    Ok(request) => self.loading.push((request, load)),
                    Err(error) => drop(load.reply.send(Err(error))),
                }
            }
            match server.next()? {
                Some(Heard::Message(message)) => {
                    if let Some(voice) = bus::ended(&message) {
                        // It fails only if scsynth just died, which the next
                        // round notices.
                        let _ = server.send(&bus::clean_up(voice));
                    }
                    self.hear(&message);
                }
                Some(Heard::Posted(line)) => {
                    if let Some(problem) = problem(&line) {
                        self.tell(Event::Problem(problem.to_owned()));
                    }
                }
                None => {}
            }
        }
        Ok(())
    }

    fn hear(&mut self, message: &Message) {
        if let Some(levels) = Levels::read(message) {
            return self.tell(Event::Levels(levels));
        }
        if let Some(voice) = bus::started(message) {
            return self.tell(Event::Started(voice));
        }
        if let Some(voice) = bus::ended(message) {
            return self.tell(Event::Ended(voice));
        }
        if let Some(loudest) = Loudest::read(message) {
            return self.tell(Event::Loudest(loudest));
        }
        if let Some(voice) = bus::overdue(message) {
            return self.tell(Event::Overdue(voice));
        }
        if message.args.first().and_then(Value::text) == Some("/d_load")
            && let Some(failure) = describe_failure(message)
            && !self.loading.is_empty()
        {
            // They finish in order.
            let (_, load) = self.loading.remove(0);
            let message = format!("scsynth could not load {:?}: {failure}", load.engine);
            let _ = load
                .reply
                .send(Err(Error::new("engine_not_loaded", message)));
        }
        if let Some(at) = self
            .loading
            .iter()
            .position(|(id, _)| answers(message, *id))
        {
            let (_, load) = self.loading.remove(at);
            self.engines.insert(load.engine, load.synthdef);
            let _ = load.reply.send(Ok(()));
        }
    }

    fn restart(&self) -> Result<Server, Error> {
        let mut result = Err(Error::new("internal", "scsynth was not restarted"));
        for wait in RESTARTS {
            std::thread::sleep(wait);
            result = Server::boot(&self.settings, &self.engines).and_then(|server| {
                *lock(&self.link) = Some(Link::to(&server)?);
                Ok(server)
            });
            if result.is_ok() || self.stopping() {
                break;
            }
        }
        result
    }
}
