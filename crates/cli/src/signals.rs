//! Stopping in an orderly way on Ctrl-C, and leaving the terminal in order on
//! Ctrl-Z and Ctrl-\.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::keyboard::{self, Moment};

static STOP: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// When the first signal came, on the monotonic clock in nanoseconds. 0 until
/// then.
static FIRST: AtomicU64 = AtomicU64::new(0);

/// How long after the first signal further ones are ignored, so that the MIDI
/// note-off and stop are still sent. This is well over the largest
/// `midi_offset_ms`.
const PATIENCE_NANOS: u64 = 1_000_000_000;

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGQUIT: i32 = 3;
const SIGTERM: i32 = 15;
const SIGTSTP: i32 = 18;
const SIGCONT: i32 = 19;
const SIGTTIN: i32 = 21;
const SIGTTOU: i32 = 22;

/// What must not interrupt a thread while it changes the settings of the terminal,
/// as a `sigset_t`: the signals whose handlers give them back, and the one for
/// changing them in the background.
pub const HELD_BACK: u32 = set_of(SIGHUP)
    | set_of(SIGINT)
    | set_of(SIGQUIT)
    | set_of(SIGTERM)
    | set_of(SIGTSTP)
    | set_of(SIGTTOU);

/// The signal for reading from a terminal in the background.
pub const BACKGROUND_READ: u32 = set_of(SIGTTIN);

const fn set_of(signal: i32) -> u32 {
    1 << (signal - 1)
}

/// What a signal does if there is no handler, and nothing.
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;

const CLOCK_MONOTONIC: i32 = 6;

#[repr(C)]
struct Timespec {
    seconds: i64,
    nanos: i64,
}

// From the C library, which the standard library already links.
unsafe extern "C" {
    fn signal(signal: i32, handler: usize) -> usize;
    fn raise(signal: i32) -> i32;
    fn __error() -> *mut i32;
    fn clock_gettime(clock: i32, time: *mut Timespec) -> i32;
    fn _exit(status: i32) -> !;
}

/// Sets `stop` when the user presses Ctrl-C, closes the terminal, or asks the
/// process to end. A signal that comes more than a second after the first one
/// ends the process at once, which takes `scsynth` with it. Only the terminal is
/// given back before.
pub fn stop_on_signal(stop: &Arc<AtomicBool>) {
    if STOP.set(stop.clone()).is_err() {
        return;
    }
    for number in [SIGHUP, SIGINT, SIGTERM] {
        // SAFETY: the handler only does what a signal handler may do.
        unsafe { install(number, on_signal) };
    }
}

/// Returns what was there before.
///
/// # Safety
///
/// `handler` may only do what a signal handler may do.
unsafe fn install(number: i32, handler: extern "C" fn(i32)) -> usize {
    // SAFETY: the caller sees to it.
    unsafe { signal(number, handler as usize) }
}

/// Keeps the error code of the C library as it was, for the code that a handler
/// interrupts.
fn keep_error(action: impl FnOnce()) {
    // SAFETY: it points to a number that belongs to this thread.
    let error = unsafe { *__error() };
    action();
    // SAFETY: as above.
    unsafe { *__error() = error };
}

/// Whether Ctrl-Z was pressed and has not been followed yet.
static IS_SUSPENSION_DUE: AtomicBool = AtomicBool::new(false);

/// Whether the process went on after it was stopped, in whatever way.
static WAS_CONTINUED: AtomicBool = AtomicBool::new(false);

pub fn is_suspension_due() -> bool {
    IS_SUSPENSION_DUE.swap(false, Ordering::Relaxed)
}

pub fn was_continued() -> bool {
    WAS_CONTINUED.swap(false, Ordering::Relaxed)
}

/// While this exists, Ctrl-Z and Ctrl-\ give the terminal back at once. Ctrl-Z
/// then waits for [`is_suspension_due`] and [`suspend`].
pub struct JobControl {
    before: [(i32, usize); 3],
}

impl JobControl {
    pub fn take() -> Self {
        let handlers: [(i32, extern "C" fn(i32)); 3] = [
            (SIGQUIT, on_quit),
            (SIGTSTP, on_suspend),
            (SIGCONT, on_continue),
        ];
        let before = handlers.map(|(number, handler)| {
            // SAFETY: the handlers only do what a signal handler may do.
            let before = unsafe { install(number, handler) };
            if before == SIG_IGN {
                // Whoever started this process wants it so.
                // SAFETY: this is no handler.
                unsafe { signal(number, SIG_IGN) };
            }
            (number, before)
        });
        Self { before }
    }
}

impl Drop for JobControl {
    fn drop(&mut self) {
        for (number, before) in self.before {
            // SAFETY: this is what was there before.
            unsafe { signal(number, before) };
        }
        if is_suspension_due() {
            // The keyboard gave the terminal back before it dropped this.
            // SAFETY: it only sends a signal.
            unsafe { raise(SIGTSTP) };
        }
    }
}

/// Stops this process as Ctrl-Z does without a handler, and returns when it goes
/// on. That is at once if no shell is there to let it go on.
pub fn suspend() {
    keyboard::reach(Moment::Leaving);
    // The handler may have run before the settings of the terminal were changed.
    // Only this thread changes them while it watches the keyboard, so they stay as
    // they are now. This comes first, as from the next line on, Ctrl-Z stops the
    // process at once.
    keyboard::give_back();
    // SAFETY: this is no handler.
    unsafe { signal(SIGTSTP, SIG_DFL) };
    // Pressed again until here, it asked for this same stop. It is never dropped
    // later, as after the stop it asks for another one.
    IS_SUSPENSION_DUE.store(false, Ordering::Relaxed);
    // SAFETY: it only sends a signal.
    unsafe { raise(SIGTSTP) };
    keyboard::reach(Moment::Continued);
    // SAFETY: the handler only does what a signal handler may do.
    unsafe { install(SIGTSTP, on_suspend) };
}

extern "C" fn on_suspend(_: i32) {
    keep_error(|| {
        IS_SUSPENSION_DUE.store(true, Ordering::Relaxed);
        // Now, as a shell may take over the terminal any moment, if another
        // process of this job has stopped already.
        keyboard::give_back();
        keyboard::wake();
    });
}

extern "C" fn on_continue(_: i32) {
    keep_error(|| {
        WAS_CONTINUED.store(true, Ordering::Relaxed);
        keyboard::wake();
    });
}

/// Ends the process at once, as the signal does without a handler, but without a
/// crash report of macOS.
extern "C" fn on_quit(number: i32) {
    leave(number);
}

fn leave(number: i32) -> ! {
    keyboard::give_back_for_good();
    // SAFETY: `_exit` may be called from a signal handler.
    unsafe { _exit(128 + number) };
}

extern "C" fn on_signal(number: i32) {
    let mut time = Timespec {
        seconds: 0,
        nanos: 0,
    };
    // SAFETY: `clock_gettime` may be called from a signal handler, and only
    // writes to `time`.
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut time) };
    let now = time.seconds as u64 * 1_000_000_000 + time.nanos as u64;
    // Atomics, and reading a cell that is set, take no lock.
    match FIRST.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => {
            if let Some(stop) = STOP.get() {
                stop.store(true, Ordering::Relaxed);
            }
            keep_error(keyboard::wake);
        }
        Err(first) if now.saturating_sub(first) > PATIENCE_NANOS => {
            leave(number);
        }
        Err(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use aion_engine::live::{Preview, SILENT_VAR};
    use aion_engine::osc;
    use aion_engine::play::{Reason, Request, prepare};
    use aion_engine::supercollider::SearchEnv;
    use aion_engine::timeline::Phase;
    use coremidi::Client;

    use super::*;

    /// The library and the port that the program below plays with.
    const LIBRARY_VAR: &str = "AION_TEST_LIBRARY";
    const PORT_VAR: &str = "AION_TEST_PORT";

    const OFFSET: Duration = Duration::from_millis(200);

    /// How long the program waits for playback to get anywhere.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// How long the test waits for a line of the program. It is longer, so that
    /// the program can say what is wrong.
    const SILENCE: Duration = Duration::from_secs(60);

    /// How long to keep asking CoreMIDI for a client that it refuses.
    const REFUSED: Duration = Duration::from_secs(10);

    /// Not a test of its own: the next one runs it as a program, as signals reach
    /// a whole process. It pauses a pattern and says so.
    #[test]
    #[ignore = "another test runs it"]
    fn pauses_until_a_signal() {
        let (Ok(library), Ok(port)) = (std::env::var(LIBRARY_VAR), std::env::var(PORT_VAR)) else {
            return;
        };
        assert_eq!(std::env::var(SILENT_VAR).as_deref(), Ok("1"));
        let request = Request {
            file: Path::new("main.js"),
            sound: None,
            once: false,
            preview: Preview::Digitakt,
            device: None,
            midi: Some(&port),
        };
        let (playback, _) =
            prepare(Path::new(&library), &SearchEnv::from_process(), &request).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        stop_on_signal(&stop);
        let (timeline, transport) = (playback.timeline(), playback.transport().unwrap());
        let (sender, lines) = mpsc::channel();
        let player = std::thread::spawn(move || playback.run(stop, &sender));
        let wait_for = |what: &str, has_come: &dyn Fn() -> bool| {
            let deadline = Instant::now() + PATIENCE;
            while !has_come() {
                let problem = if player.is_finished() {
                    "playback ended"
                } else if Instant::now() > deadline {
                    "nothing happened"
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                };
                let lines: Vec<_> = lines.try_iter().collect();
                panic!("{problem} before {what}: {lines:#?}");
            }
        };
        wait_for("the first bar", &|| {
            timeline.look(osc::now()).heard.is_some()
        });
        // The first note sounds now, or does so soon.
        transport.pause();
        wait_for("the pause", &|| {
            timeline.look(osc::now()).phase == Phase::Paused
        });
        // Past what the test runner holds back.
        writeln!(std::io::stdout(), "\npaused").unwrap();
        assert_eq!(player.join().unwrap(), Reason::Interrupted);
        writeln!(std::io::stdout(), "\nended").unwrap();
    }

    struct Program {
        child: Child,
        /// Of both its outputs, which end once it is gone.
        lines: mpsc::Receiver<String>,
    }

    impl Program {
        fn spawn(command: &mut Command) -> Self {
            let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = command.spawn().unwrap();
            let (sender, lines) = mpsc::channel();
            let outputs: [Box<dyn Read + Send>; 2] = [
                Box::new(child.stdout.take().unwrap()),
                Box::new(child.stderr.take().unwrap()),
            ];
            for output in outputs {
                let sender = sender.clone();
                std::thread::spawn(move || {
                    for line in BufReader::new(output).lines().map_while(Result::ok) {
                        let _ = sender.send(line);
                    }
                });
            }
            Self { child, lines }
        }

        /// Waits until it prints this line. Fails with all that it printed instead
        /// if it ends, or takes too long.
        #[track_caller]
        fn wait_for(&self, wanted: &str) {
            let deadline = Instant::now() + SILENCE;
            let mut printed = String::new();
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match self.lines.recv_timeout(left) {
                    Ok(line) if line == wanted => return,
                    Ok(line) => printed += &(line + "\n"),
                    Err(e) => panic!("the program did not print {wanted:?} ({e}):\n{printed}"),
                }
            }
        }
    }

    impl Drop for Program {
        fn drop(&mut self) {
            // After a failed test. This ends its scsynth too.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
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

    /// With an offset, the stop of a pause is still to be sent for a while after
    /// the pattern has paused, and the second signal must not get in its way.
    #[test]
    fn two_signals_while_paused_leave_the_device_stopped() {
        let library = tempfile::tempdir().unwrap();
        std::fs::create_dir(library.path().join("engines")).unwrap();
        let write = |name: &str, text: &str| {
            std::fs::write(library.path().join(name), text).unwrap();
        };
        // Steps of half a second.
        write(
            "main.js",
            "export default pattern({ bpm: 30 }, [midi(5).play('x')])",
        );
        write(
            "aion.json",
            &format!(
                r#"{{"sc_version": "3.14.1", "midi_offset_ms": {}}}"#,
                OFFSET.as_millis()
            ),
        );
        let name = format!("aion-cli-paused-{}", std::process::id());
        let (sender, received) = mpsc::channel();
        let client = client(&name);
        let _port = client
            .virtual_destination(&name, move |packets| {
                for packet in packets.iter() {
                    let _ = sender.send(packet.data().to_vec());
                }
            })
            .unwrap();

        // While the stop is still to come, and long after it.
        for wait in [Duration::ZERO, 3 * OFFSET] {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "signals::tests::pauses_until_a_signal"])
                .args(["--ignored", "--nocapture"])
                .env(LIBRARY_VAR, library.path())
                .env(PORT_VAR, &name)
                .env(SILENT_VAR, "1")
                .env("XDG_CONFIG_HOME", library.path().join("config"))
                .stdin(Stdio::null())
                // As a shell does it, so that Ctrl-C reaches only this program.
                .process_group(0);
            let mut program = Program::spawn(&mut command);
            program.wait_for("paused");
            std::thread::sleep(wait);
            let interrupt = || {
                let group = format!("-{}", program.child.id());
                let mut kill = Command::new("/bin/kill");
                assert!(
                    kill.args(["-INT", "--", &group])
                        .status()
                        .unwrap()
                        .success()
                );
            };
            interrupt();
            std::thread::sleep(Duration::from_millis(80));
            interrupt();
            // In order, and not by the second signal.
            program.wait_for("ended");
            let deadline = Instant::now() + Duration::from_secs(10);
            let status = loop {
                if let Some(status) = program.child.try_wait().unwrap() {
                    break status;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            };
            assert!(status.success(), "{wait:?}: {status}");

            std::thread::sleep(Duration::from_millis(100));
            let bytes: Vec<u8> = received.try_iter().flatten().collect();
            let count = |status: u8| bytes.iter().filter(|byte| **byte == status).count();
            assert_eq!(bytes.first(), Some(&0xfa), "{bytes:x?}");
            assert_eq!(bytes.last(), Some(&0xfc), "{bytes:x?}");
            assert_eq!((count(0xfa), count(0xfb), count(0xfc)), (1, 0, 1));
            assert!(count(0x94) > 0, "{bytes:x?}");
            assert_eq!(count(0x94), count(0x84), "{bytes:x?}");
        }
    }
}
