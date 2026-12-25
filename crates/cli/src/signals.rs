//! Stopping in an orderly way on Ctrl-C.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

static STOP: OnceLock<Arc<AtomicBool>> = OnceLock::new();

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

// From the C library, which the standard library already links.
unsafe extern "C" {
    fn signal(signal: i32, handler: extern "C" fn(i32)) -> usize;
    fn _exit(status: i32) -> !;
}

/// Sets `stop` when the user presses Ctrl-C, closes the terminal, or asks the
/// process to end. If it was set already, the process ends at once, which takes
/// `scsynth` with it.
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
    // Reading a cell that is set, and an atomic, take no lock.
    if let Some(stop) = STOP.get()
        && stop.swap(true, Ordering::Relaxed)
    {
        // SAFETY: `_exit` may be called from a signal handler.
        unsafe { _exit(128 + number) };
    }
}
