//! Ctrl-Z at the moments that a test cannot hit from outside. The program that is
//! suspended is the test program itself, as a job of a shell in a pseudo-terminal
//! of its own. The shell is `dash`, as it leaves the terminal as it finds it.
//! Nothing here plays anything.

use std::collections::VecDeque;
use std::io::Write;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use aion_engine::osc;
use aion_engine::timeline::Timeline;

use super::*;
use crate::monitor::Style;
use crate::monitor::live::Monitor;
use crate::monitor::theme::Theme;

/// Tells the program below when to press Ctrl-Z, one moment after the other.
const PRESSES_VAR: &str = "AION_TEST_PRESSES";
/// Tells it to end without watching the keyboard.
const UNWATCHED_VAR: &str = "AION_TEST_UNWATCHED";

/// The last that the program prints.
const PASSED: &str = "test result: ok. 1 passed";

const PATIENCE: Duration = Duration::from_secs(30);

const SIGTSTP: i32 = 18;
const TIOCSCTTY: u64 = 0x2000_7461;

unsafe extern "C" {
    fn openpty(
        master: *mut i32,
        slave: *mut i32,
        name: *mut u8,
        settings: *const Settings,
        size: *const c_void,
    ) -> i32;
    fn setsid() -> i32;
    fn ioctl(file: i32, request: u64, ...) -> i32;
    fn tcgetpgrp(file: i32) -> i32;
    fn raise(signal: i32) -> i32;
}

static PRESSES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Says so, and presses Ctrl-Z if this is the next moment for it. The handler has
/// run when this returns, if there is one.
pub fn reach(moment: Moment) {
    let name = format!("{moment:?}");
    // Past what the test runner holds back.
    let _ = writeln!(std::io::stdout(), "\nreached {name}.");
    let is_next = {
        let mut presses = PRESSES.lock().unwrap();
        presses.pop_front_if(|next| *next == name).is_some()
    };
    if is_next {
        // SAFETY: it only sends a signal.
        unsafe { raise(SIGTSTP) };
    }
}

/// Not a test of its own: the ones below run it as a program.
#[test]
#[ignore = "other tests run it"]
fn watches_until_a_signal() {
    let Ok(presses) = std::env::var(PRESSES_VAR) else {
        return;
    };
    *PRESSES.lock().unwrap() = presses.split_whitespace().map(str::to_owned).collect();
    let stop = Arc::new(AtomicBool::new(false));
    signals::stop_on_signal(&stop);
    let keyboard = Keyboard::acquire().unwrap();
    if std::env::var_os(UNWATCHED_VAR).is_some() {
        return;
    }
    let timeline = Timeline::default();
    let transport = Transport::new(timeline.clone());
    let style = Style::from_env(Theme::default(), |_| None);
    let desk = Desk::new(Monitor::new(timeline, style), osc::now);
    std::thread::scope(|scope| {
        let _watched = keyboard.watched();
        scope.spawn(|| keyboard.watch(&desk, Some(&transport), &stop));
        let deadline = Instant::now() + 2 * PATIENCE;
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    });
}

struct Shell {
    child: Child,
    master: File,
    terminal: File,
    text: Arc<Mutex<String>>,
    /// What the terminal is like without the program.
    original: Settings,
}

impl Shell {
    /// Starts the program above in a shell.
    fn start(presses: &str, is_watched: bool) -> Self {
        let (mut master, mut slave) = (-1, -1);
        let (name, settings, size) = (std::ptr::null_mut(), std::ptr::null(), std::ptr::null());
        // SAFETY: it writes two numbers.
        let made = unsafe { openpty(&mut master, &mut slave, name, settings, size) };
        assert_eq!(made, 0, "{}", std::io::Error::last_os_error());
        // SAFETY: both were just opened, and nobody else has them.
        let own = |file| File::from(unsafe { OwnedFd::from_raw_fd(file) });
        let (master, terminal) = (own(master), own(slave));

        let end = || Stdio::from(terminal.try_clone().unwrap());
        let mut command = Command::new("/bin/dash");
        command
            .arg("-i")
            .env("PS1", "$ ")
            .env_remove("ENV")
            .env(PRESSES_VAR, presses)
            .env_remove(UNWATCHED_VAR)
            .stdin(end())
            .stdout(end())
            .stderr(end());
        if !is_watched {
            command.env(UNWATCHED_VAR, "1");
        }
        // SAFETY: both are allowed between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if setsid() == -1 || ioctl(0, TIOCSCTTY, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        let text = Arc::new(Mutex::new(String::new()));
        let (shown, mut output) = (text.clone(), master.try_clone().unwrap());
        std::thread::spawn(move || {
            let mut buffer = [0; 1024];
            while let Ok(count @ 1..) = output.read(&mut buffer) {
                let more = String::from_utf8_lossy(&buffer[..count]);
                shown.lock().unwrap().push_str(&more);
            }
        });
        let original = settings_of(&terminal);
        assert_ne!(original.local & ECHO, 0);
        assert_ne!(original.local & ICANON, 0);
        let shell = Self {
            child,
            master,
            terminal,
            text,
            original,
        };
        let program = std::env::current_exe().unwrap();
        let program = program.to_str().unwrap();
        shell.keys(&format!(
            "'{program}' --exact keyboard::tests::watches_until_a_signal --ignored --nocapture\n"
        ));
        shell
    }

    fn keys(&self, keys: &str) {
        (&self.master).write_all(keys.as_bytes()).unwrap();
    }

    fn text(&self) -> String {
        self.text.lock().unwrap().clone()
    }

    #[track_caller]
    fn wait_until(&self, what: &str, has_come: impl Fn() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !has_come() {
            assert!(Instant::now() < deadline, "not {what}:\n{}", self.text());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The moments that the program has reached, once there are `count`. The same
    /// one twice in a row counts once: the handler of SIGCONT can run late, and
    /// then what is taken already is taken once more.
    #[track_caller]
    fn moments(&self, count: usize) -> Vec<String> {
        let moments = || -> Vec<String> {
            let text = self.text();
            let lines = text
                .lines()
                .filter_map(|line| line.strip_prefix("reached "));
            let moments = lines.filter_map(|line| line.strip_suffix('.'));
            let mut moments: Vec<_> = moments.map(str::to_owned).collect();
            moments.dedup();
            moments
        };
        self.wait_until("that far", || moments().len() >= count);
        moments()
    }

    /// Waits until the program is stopped, and looks at what it left behind.
    #[track_caller]
    fn assert_suspended(&self) {
        self.assert_given_back();
        assert!(!self.text().contains(PASSED), "{}", self.text());
    }

    /// Waits until the shell has the terminal.
    #[track_caller]
    fn assert_given_back(&self) {
        // SAFETY: it only returns a number.
        let foreground = || unsafe { tcgetpgrp(self.master.as_raw_fd()) };
        self.wait_until("the shell's turn", || {
            u32::try_from(foreground()) == Ok(self.child.id())
        });
        assert_eq!(settings_of(&self.terminal), self.original);
    }

    #[track_caller]
    fn wait_for_keys(&self) {
        let taken = self.original.with_keys();
        self.wait_until("taken", || settings_of(&self.terminal) == taken);
    }

    /// Ends the program in the foreground. This fails if it is still to follow a
    /// Ctrl-Z, as it stops for that before it ends.
    #[track_caller]
    fn end(&self) {
        self.wait_for_keys();
        self.keys("\x03");
        self.assert_ended();
    }

    #[track_caller]
    fn assert_ended(&self) {
        self.wait_until("ended", || self.text().contains(PASSED));
        self.assert_given_back();
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // This also ends the program, which stops on SIGHUP.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn settings_of(terminal: &File) -> Settings {
    let mut settings = Settings::default();
    // SAFETY: it writes one `Settings`.
    let read = unsafe { tcgetattr(terminal.as_raw_fd(), &mut settings) };
    assert_eq!(read, 0, "{}", std::io::Error::last_os_error());
    settings.local &= !PENDIN;
    settings
}

/// Then the handler has nothing to give back yet, and the settings are changed
/// after it.
#[test]
fn ctrl_z_right_before_the_keys_are_taken_still_gives_them_back() {
    // At the start, and when it comes back.
    let shell = Shell::start("Taking Taking", true);
    assert_eq!(shell.moments(2), ["Taking", "Leaving"]);
    shell.assert_suspended();
    shell.keys("fg\n");
    let expected = ["Taking", "Leaving", "Continued", "Taking", "Leaving"];
    assert_eq!(shell.moments(5), expected);
    shell.assert_suspended();
    shell.keys("fg\n");
    assert_eq!(shell.moments(7)[5..], ["Continued", "Taking"]);
    shell.end();

    // It ends before it has looked whether Ctrl-Z was pressed.
    let shell = Shell::start("Taking", false);
    assert_eq!(shell.moments(1), ["Taking"]);
    shell.assert_suspended();
    shell.keys("fg\n");
    shell.assert_ended();
}

/// A key that is held down is one request, until `fg`. After that, it is another.
#[test]
fn ctrl_z_twice_suspends_once_but_again_after_fg() {
    let shell = Shell::start("Leaving", true);
    shell.wait_for_keys();
    shell.keys("\x1a");
    assert_eq!(shell.moments(2), ["Taking", "Leaving"]);
    shell.assert_suspended();
    shell.keys("fg\n");
    // It goes on, and does not leave once more.
    assert_eq!(shell.moments(4)[2..], ["Continued", "Taking"]);
    shell.end();

    // Before anything else is done after `fg`. The test above does it later.
    let shell = Shell::start("Continued", true);
    shell.wait_for_keys();
    shell.keys("\x1a");
    assert_eq!(shell.moments(2), ["Taking", "Leaving"]);
    shell.assert_suspended();
    shell.keys("fg\n");
    assert_eq!(shell.moments(3)[2..], ["Continued"]);
    shell.assert_suspended();
    assert_eq!(shell.moments(3).len(), 3);
    shell.keys("fg\n");
    assert_eq!(shell.moments(4)[3..], ["Taking"]);
    shell.end();
}
