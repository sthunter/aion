//! Stopping in an orderly way on Ctrl-C.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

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
const SIGTERM: i32 = 15;

const CLOCK_MONOTONIC: i32 = 6;

#[repr(C)]
struct Timespec {
    seconds: i64,
    nanos: i64,
}

// From the C library, which the standard library already links.
unsafe extern "C" {
    fn signal(signal: i32, handler: extern "C" fn(i32)) -> usize;
    fn clock_gettime(clock: i32, time: *mut Timespec) -> i32;
    fn _exit(status: i32) -> !;
}

/// Sets `stop` when the user presses Ctrl-C, closes the terminal, or asks the
/// process to end. A signal that comes more than a second after the first one
/// ends the process at once, which takes `scsynth` with it.
pub fn stop_on_signal(stop: &Arc<AtomicBool>) {
    if STOP.set(stop.clone()).is_err() {
        return;
    }
    for number in [SIGHUP, SIGINT, SIGTERM] {
        // SAFETY: the handler only does what a signal handler may do.
        unsafe { signal(number, on_signal) };
    }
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
        }
        Err(first) if now.saturating_sub(first) > PATIENCE_NANOS => {
            // SAFETY: `_exit` may be called from a signal handler.
            unsafe { _exit(128 + number) };
        }
        Err(_) => {}
    }
}
