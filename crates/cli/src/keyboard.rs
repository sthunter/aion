//! Space, while the grid is shown, and the settings of the terminal that this
//! needs.
//!
//! Two things change: typed keys come without Enter, and the terminal does not
//! show them. Ctrl-C, Ctrl-Z and Ctrl-\ still send their signals, see
//! [`crate::signals`]. The settings belong to the terminal, not to this process,
//! so whoever uses it next would have to live with them. That is why they are
//! only changed while this process runs in the foreground, and are given back on
//! every way out that a process can see coming: at the end, before it is
//! suspended, and from a signal handler that ends it at once.
//!
//! A single sound has no use for keys. Then nothing is read or changed, and only
//! Ctrl-Z, `fg` and `bg` are followed, so that what is shown goes away in time.
//!
//! Nothing here waits for the terminal to print, as it may have stopped doing so.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::fs::File;
use std::io::{ErrorKind, PipeReader, PipeWriter, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aion_engine::timeline::Transport;

use crate::monitor::live::Desk;
use crate::presentation::{is_foreground, is_shown_in_foreground};
use crate::signals::{self, JobControl};

/// How long it can go unnoticed that a shell moved this process to the
/// foreground or out of it, which no signal tells.
const POLL: Duration = Duration::from_millis(100);

/// How often to try to get the lock, a millisecond apart. It is held for a few
/// system calls.
const TRIES: usize = 200;

/// `struct termios` of macOS.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Settings {
    input: u64,
    output: u64,
    control: u64,
    local: u64,
    characters: [u8; 20],
    input_speed: u64,
    output_speed: u64,
}

/// Show what is typed.
const ECHO: u64 = 0x8;
/// Hand over whole lines.
const ICANON: u64 = 0x100;
/// The system sets this by itself after lines were asked for again. It is no
/// setting, and gets in the way of comparing them.
const PENDIN: u64 = 0x2000_0000;
/// Which of the characters says how many bytes to wait for, and which how long.
const VMIN: usize = 16;
const VTIME: usize = 17;
/// Change the settings now, without waiting for output to be printed.
const TCSANOW: i32 = 0;

const O_NONBLOCK: i32 = 0x4;
const O_NOCTTY: i32 = 0x2_0000;

#[repr(C)]
struct Poll {
    /// Ignored if negative.
    file: i32,
    events: i16,
    found: i16,
}

const POLLIN: i16 = 0x1;
const POLLOUT: i16 = 0x4;

const SIG_BLOCK: i32 = 1;
const SIG_SETMASK: i32 = 3;

// From the C library, which the standard library already links. A signal handler
// may call all of these.
unsafe extern "C" {
    fn tcgetattr(file: i32, settings: *mut Settings) -> i32;
    fn tcsetattr(file: i32, when: i32, settings: *const Settings) -> i32;
    fn poll(files: *mut Poll, count: u32, milliseconds: i32) -> i32;
    fn write(file: i32, bytes: *const c_void, count: usize) -> isize;
    fn pthread_sigmask(how: i32, signals: *const u32, before: *mut u32) -> i32;
}

/// What this process did to the terminal on stdin.
struct Hold {
    /// The settings to give back, or that were given back last.
    original: Option<Settings>,
    /// Whether they are still to be given back.
    is_held: bool,
    /// Whether the process is about to end, so that nothing may be changed any
    /// more.
    is_closed: bool,
}

/// A lock that a signal handler can take too.
struct Lock {
    is_taken: AtomicBool,
    hold: UnsafeCell<Hold>,
}

// SAFETY: `with` lets only one thread at a time get to what is inside.
unsafe impl Sync for Lock {}

static HOLD: Lock = Lock {
    is_taken: AtomicBool::new(false),
    hold: UnsafeCell::new(Hold {
        original: None,
        is_held: false,
        is_closed: false,
    }),
};

impl Settings {
    /// The same, but keys come one by one and unseen.
    fn with_keys(mut self) -> Self {
        self.local &= !(ICANON | ECHO);
        self.characters[VMIN] = 1;
        self.characters[VTIME] = 0;
        self
    }
}

impl Lock {
    /// `None` if the lock stays taken. While `action` runs, no handler that takes
    /// the lock can interrupt this thread, as it would wait for ever. Changing the
    /// terminal in the background does not stop the process either, so `action`
    /// has to look who has the terminal.
    fn with<T>(&self, action: impl FnOnce(&mut Hold) -> T) -> Option<T> {
        let mut before = 0;
        // SAFETY: both point to a `sigset_t`, which is a `u32` on macOS.
        unsafe { pthread_sigmask(SIG_BLOCK, &signals::HELD_BACK, &mut before) };
        let mut tries = 0..TRIES;
        let is_ours = loop {
            if !self.is_taken.swap(true, Ordering::Acquire) {
                break true;
            }
            if tries.next().is_none() {
                break false;
            }
            wait(&mut [], Duration::from_millis(1));
        };
        let result = is_ours.then(|| {
            // SAFETY: the lock is taken, and nothing in here takes it again.
            let result = action(unsafe { &mut *self.hold.get() });
            self.is_taken.store(false, Ordering::Release);
            result
        });
        // SAFETY: as above.
        unsafe { pthread_sigmask(SIG_SETMASK, &before, std::ptr::null_mut()) };
        result
    }
}

/// Waits until something is found at one of the files, or a signal comes.
fn wait(files: &mut [Poll], limit: Duration) {
    // SAFETY: `poll` only writes to the `files` that it is given.
    unsafe {
        poll(
            files.as_mut_ptr(),
            files.len() as u32,
            limit.as_millis() as i32,
        )
    };
}

/// The settings of the terminal on stdin.
fn settings() -> Option<Settings> {
    let mut settings = Settings::default();
    // SAFETY: it writes one `Settings`.
    let is_read = unsafe { tcgetattr(0, &mut settings) } == 0;
    settings.local &= !PENDIN;
    is_read.then_some(settings)
}

fn set(settings: &Settings) -> bool {
    // SAFETY: it reads one `Settings`.
    unsafe { tcsetattr(0, TCSANOW, settings) == 0 }
}

/// Where Ctrl-Z could go wrong. Tests press it at just these moments.
#[derive(Debug, Clone, Copy)]
pub enum Moment {
    /// The settings of the terminal are about to be changed.
    Taking,
    /// Ctrl-Z is being followed, and the process has not stopped yet.
    Leaving,
    /// The process goes on, and has done nothing yet.
    Continued,
}

#[cfg(not(test))]
pub fn reach(_: Moment) {}

#[cfg(test)]
pub use tests::reach;

/// Lets keys come one by one and unseen, if the terminal is this process's to
/// change. Returns whether it is so now.
fn take() -> bool {
    reach(Moment::Taking);
    let taken = HOLD.with(|hold| {
        if hold.is_closed || !is_foreground() {
            return false;
        }
        let Some(current) = settings() else {
            return false;
        };
        // The first ones count if it was stopped without a chance to give them
        // back, and if a shell brought back what it had found while they were
        // changed.
        let is_changed = |original: &Settings| hold.is_held || current == original.with_keys();
        let original = hold.original.filter(is_changed).unwrap_or(current);
        // From here on, a signal gives them back.
        hold.original = Some(original);
        hold.is_held = true;
        // Setting them succeeds if any of them was set.
        let is_set = set(&original.with_keys())
            && settings().is_some_and(|settings| settings.local & (ICANON | ECHO) == 0);
        // A shell can have taken over in between.
        let is_taken = is_set && is_foreground();
        if !is_taken {
            set(&original);
            hold.is_held = false;
        }
        is_taken
    });
    taken.unwrap_or(false)
}

/// Gives the settings back that [`take`] found. Returns whether this process had
/// changed them and is still in the foreground. A signal handler may call it.
pub fn give_back() -> bool {
    let given = HOLD.with(give_back_from);
    given.unwrap_or(false)
}

fn give_back_from(hold: &mut Hold) -> bool {
    let Some(original) = hold.original.filter(|_| hold.is_held) else {
        return false;
    };
    hold.is_held = false;
    let is_foreground = is_foreground();
    // If a shell has the terminal by now, it has put its own settings in place,
    // unless it does not care for them.
    if !is_foreground && settings() != Some(original.with_keys()) {
        return false;
    }
    set(&original) && is_foreground
}

/// Whether something is shown without the keys.
static IS_UNREAD: AtomicBool = AtomicBool::new(false);

/// Like [`give_back`], right before a signal handler ends the process. Nothing
/// changes the terminal after this. If the terminal still prints, it also clears
/// the block of the monitor, at whose first row the cursor rests, so that the
/// shell goes on there.
pub fn give_back_for_good() {
    let given = HOLD.with(|hold| {
        hold.is_closed = true;
        give_back_from(hold)
    });
    let is_unread = IS_UNREAD.load(Ordering::Relaxed) && is_foreground();
    if given != Some(true) && !is_unread {
        return;
    }
    let mut screen = [Poll {
        file: 1,
        events: POLLOUT,
        found: 0,
    }];
    wait(&mut screen, Duration::ZERO);
    if screen[0].found == POLLOUT {
        let text = b"\r\x1b[J";
        // SAFETY: it reads `text`. There is room for it, so it does not wait.
        unsafe { write(1, text.as_ptr().cast(), text.len()) };
    }
}

/// Lets [`Keyboard::watch`] look at once at what has changed. It is never
/// closed, as a signal handler writes to it.
static NEWS: OnceLock<(PipeReader, PipeWriter)> = OnceLock::new();

/// A signal handler may call it.
pub fn wake() {
    if let Some((_, news)) = NEWS.get() {
        // SAFETY: it reads one byte. The pipe has room for thousands.
        unsafe { write(news.as_raw_fd(), b"!".as_ptr().cast(), 1) };
    }
}

/// The keyboard of the terminal, until this is dropped.
pub struct Keyboard {
    /// Opened anew, as reading must never wait, and on stdin that setting would
    /// be shared with the shell. `None` to leave the keys to the shell.
    input: Option<File>,
    is_over: AtomicBool,
    /// Dropped last, so that no signal finds the terminal unguarded.
    _job_control: JobControl,
}

/// Ends [`Keyboard::watch`] when dropped.
pub struct Watched<'a>(&'a Keyboard);

impl Keyboard {
    /// `None` if the terminal is not for this process to read from, or cannot be
    /// set up for it. Then it is as it was before.
    pub fn acquire() -> Option<Self> {
        let input = File::options()
            .read(true)
            .custom_flags(O_NONBLOCK | O_NOCTTY)
            .open("/dev/tty")
            .ok()?;
        let keyboard = Self::new(Some(input))?;
        take().then_some(keyboard)
    }

    /// Reads no keys and leaves the settings of the terminal alone. `None` if the
    /// terminal is not for this process to show anything in.
    pub fn unread() -> Option<Self> {
        let keyboard = Self::new(None)?;
        IS_UNREAD.store(true, Ordering::Relaxed);
        Some(keyboard)
    }

    fn new(input: Option<File>) -> Option<Self> {
        if !is_foreground() || !is_shown_in_foreground() {
            return None;
        }
        if NEWS.get().is_none() {
            let _ = NEWS.set(std::io::pipe().ok()?);
        }
        Some(Self {
            input,
            is_over: AtomicBool::new(false),
            _job_control: JobControl::take(),
        })
    }

    /// Whoever holds the result keeps [`Keyboard::watch`] going.
    pub fn watched(&self) -> Watched<'_> {
        Watched(self)
    }

    /// Passes Space on to the monitor until `stop` is set, and suspends this
    /// process when asked to until it is no longer watched. While another program
    /// has the terminal, it reads nothing and the monitor shows nothing. Without a
    /// `transport`, there is nothing for Space to do.
    pub fn watch(&self, desk: &Desk, transport: Option<&Transport>, stop: &AtomicBool) {
        // Reading in the background then fails, and does not stop the process.
        // SAFETY: as in `Lock::with`.
        unsafe { pthread_sigmask(SIG_BLOCK, &signals::BACKGROUND_READ, std::ptr::null_mut()) };
        let mut has_keys = self.input.is_some();
        // Whether the terminal may have been another program's since the last look,
        // and whether the monitor knows.
        let mut is_away = false;
        let mut is_hidden = false;
        while !self.is_over.load(Ordering::Relaxed) {
            if signals::is_suspension_due() {
                // The handler gave the settings back. A shell that was faster has
                // printed something since, and then the block is not to be found.
                desk.hide(is_foreground());
                is_hidden = true;
                signals::suspend();
                is_away = true;
            }
            // Also after a stop that nobody announced.
            is_away |= signals::was_continued();
            if !is_foreground() {
                is_away = true;
                if !is_hidden {
                    desk.hide(false);
                    is_hidden = true;
                }
            } else if is_away {
                let is_taken = has_keys && take();
                // Otherwise, a shell took over in between, and it is still away.
                if is_taken || is_foreground() {
                    has_keys = is_taken;
                    desk.show(transport.filter(|_| has_keys).cloned());
                    is_away = false;
                    is_hidden = false;
                }
            }

            // What is typed after Ctrl-C is for the shell.
            let reads = has_keys && !is_away && !stop.load(Ordering::Relaxed);
            match self.wait_for_keys(reads) {
                Some(spaces) => (0..spaces).for_each(|_| desk.press_space()),
                None => {
                    // The terminal is gone. A signal says so too, but not if this
                    // process ignores it.
                    has_keys = false;
                    desk.show(None);
                }
            }
        }
    }

    /// How many times Space was pressed. Returns soon, and at once if anything
    /// has happened. `None` if there is nothing to read from any more.
    fn wait_for_keys(&self, reads: bool) -> Option<usize> {
        let (news, _) = NEWS.get()?;
        let look = |file| Poll {
            file,
            events: POLLIN,
            found: 0,
        };
        let mut files = [look(if reads { 0 } else { -1 }), look(news.as_raw_fd())];
        wait(&mut files, POLL);
        let mut bytes = [0; 64];
        if files[1].found != 0 {
            let _ = { news }.read(&mut bytes);
            // It may be about who has the terminal.
            return Some(0);
        }
        if files[0].found == 0 {
            return Some(0);
        }
        match self.input.as_ref()?.read(&mut bytes) {
            Ok(0) => None,
            Ok(count) => Some(bytes[..count].iter().filter(|byte| **byte == b' ').count()),
            Err(e) if e.kind() == ErrorKind::Interrupted => Some(0),
            Err(e) if e.kind() == ErrorKind::WouldBlock && files[0].found == POLLIN => Some(0),
            // It was just moved to the background.
            Err(_) if !is_foreground() => Some(0),
            Err(_) => None,
        }
    }
}

impl Drop for Watched<'_> {
    fn drop(&mut self) {
        self.0.is_over.store(true, Ordering::Relaxed);
        wake();
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        give_back();
        IS_UNREAD.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests;
