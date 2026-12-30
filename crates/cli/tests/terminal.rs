//! What `aion play` does to the terminal that it runs in, and what it leaves
//! behind for the shell.
//!
//! Each test makes a pseudo-terminal of its own, with a shell in it that starts
//! `aion` as a job. The shell is `dash`, as it never sets the terminal up for
//! itself: a setting that `aion` leaves behind stays, and is found. Nothing here
//! makes sound, as the shell has `AION_SILENT=1`.

#[path = "common/library.rs"]
mod library;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use library::{PATTERN, assert_clean, is_running, library, pids};
use tempfile::TempDir;

/// How long to wait for anything before a test fails.
const PATIENCE: Duration = Duration::from_secs(30);

/// Bars of four seconds, so that a step takes 250 ms. Each has a hit, which is
/// sent 100 ms before. So a pause can be seen coming.
const SLOW: &str = r#"
const low = sound("tone", { freq: 50 }, { seed: 7 })
export default pattern({ bpm: 60, bars: 2 }, [low.play("xxxx")])
"#;

/// Shown from the first step on.
const CARET: &str = "▾";

const AION: &str = env!("CARGO_BIN_EXE_aion");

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

#[repr(C)]
struct Winsize {
    rows: u16,
    columns: u16,
    width: u16,
    height: u16,
}

const ECHO: u64 = 0x8;
const ICANON: u64 = 0x100;
/// Set by the system while it reads typed text again. Not a setting.
const PENDIN: u64 = 0x2000_0000;
/// An input setting that is off by default: any key lets output go on.
const IXANY: u64 = 0x800;
const VMIN: usize = 16;
const VTIME: usize = 17;

const TIOCSCTTY: u64 = 0x2000_7461;
const TIOCSWINSZ: u64 = 0x8008_7467;

// From the C library, which the standard library already links.
unsafe extern "C" {
    fn openpty(
        master: *mut i32,
        slave: *mut i32,
        name: *mut u8,
        settings: *const Settings,
        size: *const Winsize,
    ) -> i32;
    fn setsid() -> i32;
    fn ioctl(file: i32, request: u64, ...) -> i32;
    fn tcgetattr(file: i32, settings: *mut Settings) -> i32;
    fn tcsetattr(file: i32, when: i32, settings: *const Settings) -> i32;
    fn tcgetpgrp(file: i32) -> i32;
}

/// A pseudo-terminal: the side of whoever looks at it and types, and that of the
/// programs in it. Holding the second one keeps it alive.
fn pseudo_terminal() -> (File, File) {
    let (mut master, mut slave) = (-1, -1);
    let size = Winsize {
        rows: 24,
        columns: 80,
        width: 0,
        height: 0,
    };
    let (name, settings) = (std::ptr::null_mut(), std::ptr::null());
    // SAFETY: it writes two numbers and reads one `Winsize`.
    let made = unsafe { openpty(&mut master, &mut slave, name, settings, &size) };
    assert_eq!(made, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: both were just opened, and nobody else has them.
    let own = |file| File::from(unsafe { OwnedFd::from_raw_fd(file) });
    (own(master), own(slave))
}

fn settings_of(terminal: &File) -> Settings {
    let mut settings = Settings::default();
    // SAFETY: it writes one `Settings`.
    let read = unsafe { tcgetattr(terminal.as_raw_fd(), &mut settings) };
    assert_eq!(read, 0, "{}", std::io::Error::last_os_error());
    settings.local &= !PENDIN;
    settings
}

fn set(terminal: &File, settings: &Settings) {
    // SAFETY: it reads one `Settings`.
    let set = unsafe { tcsetattr(terminal.as_raw_fd(), 0, settings) };
    assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
}

/// What a terminal showed so far.
#[derive(Default)]
struct Shown {
    text: Mutex<String>,
    more: Condvar,
    /// Whether nobody takes what is printed any more.
    is_stuck: AtomicBool,
}

impl Shown {
    fn read(&self, mut master: File) {
        let mut buffer = [0; 4096];
        let mut rest = Vec::new();
        loop {
            while self.is_stuck.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let count = match master.read(&mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(count) => count,
            };
            rest.extend(&buffer[..count]);
            append_output(&mut self.text.lock().unwrap(), &mut rest);
            self.more.notify_all();
        }
    }
}

// A character can span reads. A forced exit can also cut it off for good.
// In that case keep the replacement character and the shell output after it.
fn append_output(text: &mut String, rest: &mut Vec<u8>) {
    let mut bytes = rest.as_slice();
    while let Err(error) = std::str::from_utf8(bytes) {
        let (valid, tail) = bytes.split_at(error.valid_up_to());
        text.push_str(std::str::from_utf8(valid).unwrap());
        let Some(len) = error.error_len() else {
            rest.drain(..rest.len() - tail.len());
            return;
        };
        text.push(char::REPLACEMENT_CHARACTER);
        bytes = &tail[len..];
    }
    text.push_str(std::str::from_utf8(bytes).unwrap());
    rest.clear();
}

#[test]
fn a_split_or_interrupted_marker_does_not_hide_the_prompt() {
    let mut text = String::new();
    let mut bytes = "▾".as_bytes()[..2].to_vec();
    append_output(&mut text, &mut bytes);
    assert!(text.is_empty());
    bytes.push("▾".as_bytes()[2]);
    bytes.extend_from_slice(&"⣷".as_bytes()[..2]);
    append_output(&mut text, &mut bytes);
    assert_eq!(text, "▾");
    bytes.extend_from_slice(b"ended 130\r\n$ ");
    append_output(&mut text, &mut bytes);
    assert_eq!(text, "▾�ended 130\r\n$ ");
    assert!(bytes.is_empty());
}

struct Shell {
    child: Child,
    master: File,
    /// The side of the shell, and its path.
    terminal: File,
    name: String,
    shown: Arc<Shown>,
    /// The settings that `aion` has to leave as they were.
    settings: Settings,
}

impl Shell {
    fn start(library: &TempDir) -> Self {
        let (master, terminal) = pseudo_terminal();
        // Not what every terminal has, so that a set of common ones is no match.
        let mut settings = settings_of(&terminal);
        settings.input ^= IXANY;
        settings.characters[VMIN] = 3;
        settings.characters[VTIME] = 7;
        set(&terminal, &settings);

        let end = || Stdio::from(terminal.try_clone().unwrap());
        let mut command = Command::new("/bin/dash");
        command
            .arg("-i")
            .current_dir(library.path())
            .env("AION_SILENT", "1")
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .env("NO_COLOR", "1")
            .env("PS1", "$ ")
            .env_remove("ENV")
            .env_remove("LC_ALL")
            .env_remove("LC_CTYPE")
            // Never the theme of whoever runs the tests.
            .env("XDG_CONFIG_HOME", library.path().join("config"))
            .env("TMPDIR", library.path().join("temporary"))
            .stdin(end())
            .stdout(end())
            .stderr(end());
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
        let shown = Arc::new(Shown::default());
        let (reader, input) = (shown.clone(), master.try_clone().unwrap());
        std::thread::spawn(move || reader.read(input));
        let shell = Self {
            child,
            name: name_of(&terminal),
            master,
            terminal,
            shown,
            settings,
        };
        shell.wait_for("$ ", 0);
        shell
    }

    fn text(&self) -> String {
        self.shown.text.lock().unwrap().clone()
    }

    /// Where the text that comes from now on starts.
    fn mark(&self) -> usize {
        self.shown.text.lock().unwrap().len()
    }

    fn keys(&self, keys: &str) {
        (&self.master).write_all(keys.as_bytes()).unwrap();
    }

    /// Waits until the terminal has shown `wanted` after `mark`. Returns when.
    #[track_caller]
    fn wait_for(&self, wanted: &str, mark: usize) -> Instant {
        let deadline = Instant::now() + PATIENCE;
        let mut text = self.shown.text.lock().unwrap();
        while !text[mark..].contains(wanted) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "no {wanted:?} in:\n{}\nafter:\n{}",
                &text[mark..],
                &text[..mark]
            );
            text = self.shown.more.wait_timeout(text, left).unwrap().0;
        }
        Instant::now()
    }

    /// Types a command, and waits for what it shows. The echo of the command
    /// does not count.
    #[track_caller]
    fn run(&self, command: &str, wanted: &str) -> usize {
        let mark = self.mark();
        self.keys(&format!("{command}\n"));
        self.wait_for("\n", mark);
        let mark = mark + self.text()[mark..].find('\n').unwrap();
        self.wait_for(wanted, mark);
        mark
    }

    /// Starts `aion` on the pattern and waits for its grid.
    #[track_caller]
    fn play(&self) -> usize {
        let mark = self.run(&format!("{AION} play main.js"), CARET);
        self.assert_taken();
        mark
    }

    /// The process group in the foreground, whose number is that of its first
    /// process.
    fn job(&self) -> u32 {
        // SAFETY: it only returns a number.
        let group = unsafe { tcgetpgrp(self.master.as_raw_fd()) };
        u32::try_from(group).unwrap()
    }

    /// Every `aion` in this terminal, and its process group.
    fn players(&self) -> Vec<(u32, u32)> {
        let list = Command::new("/bin/ps")
            .args(["-t", &self.name, "-o", "pid=,pgid=,command="])
            .output()
            .unwrap();
        let list = String::from_utf8_lossy(&list.stdout).into_owned();
        let mut players = Vec::new();
        for line in list.lines() {
            let mut fields = line.split_whitespace();
            let (pid, group, command) = (fields.next(), fields.next(), fields.next());
            if command == Some(AION) {
                let number = |field: Option<&str>| field.unwrap().parse().unwrap();
                players.push((number(pid), number(group)));
            }
        }
        players
    }

    fn is_shell_in_foreground(&self) -> bool {
        self.job() == self.child.id()
    }

    #[track_caller]
    fn wait_for_shell(&self) {
        let deadline = Instant::now() + PATIENCE;
        while !self.is_shell_in_foreground() {
            assert!(Instant::now() < deadline, "{}", self.text());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Keys come at once and are not shown. Nothing else is different.
    fn taken(&self) -> Settings {
        let mut settings = self.settings;
        settings.local &= !(ICANON | ECHO);
        settings.characters[VMIN] = 1;
        settings.characters[VTIME] = 0;
        settings
    }

    #[track_caller]
    fn assert_taken(&self) {
        assert_eq!(settings_of(&self.terminal), self.taken());
    }

    #[track_caller]
    fn assert_given_back(&self) {
        assert_eq!(settings_of(&self.terminal), self.settings);
        assert_ne!(self.settings.local & ICANON, 0);
        assert_ne!(self.settings.local & ECHO, 0);
    }

    /// For when the shell does not wait for `aion` itself.
    #[track_caller]
    fn wait_until_given_back(&self) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while settings_of(&self.terminal) != self.settings && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.assert_given_back();
    }

    /// The shell gets what is typed as before, and shows it once.
    #[track_caller]
    fn assert_usable(&self) {
        self.wait_for_shell();
        self.assert_given_back();
        // The shell has the terminal a moment before it prints its prompt. A line
        // of `aion` can have come after that, so it may not be the last text.
        let deadline = Instant::now() + Duration::from_millis(500);
        while !self.text().ends_with("$ ") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let mark = self.mark();
        self.keys("echo typed-$((1+1))\n");
        self.wait_for("typed-2", mark);
        self.wait_for("$ ", mark + "echo typed-$((1+1))".len());
        let text = self.text();
        assert!(
            text[mark..].starts_with("echo typed-$((1+1))\r\ntyped-2\r\n"),
            "{:?}",
            &text[mark..]
        );
    }

    /// What is on the screen of all that came after `mark`.
    fn screen(&self, mark: usize) -> Vec<String> {
        screen(&self.text()[mark..])
    }

    fn resize(&self, columns: u16, rows: u16) {
        let size = Winsize {
            rows,
            columns,
            width: 0,
            height: 0,
        };
        // SAFETY: it reads one `Winsize`.
        let set = unsafe { ioctl(self.master.as_raw_fd(), TIOCSWINSZ, &raw const size) };
        assert_eq!(set, 0);
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.shown.is_stuck.store(false, Ordering::SeqCst);
        // After a failed test, `aion` may still run, also in the background. This
        // ends its scsynth too.
        let groups: Vec<_> = self.players().into_iter().map(|(_, group)| group).collect();
        for (pid, _) in self.players() {
            kill("KILL", pid);
        }
        // What `aion` started notices that, unless it was suspended with it.
        for group in groups {
            let mut kill = Command::new("/bin/kill");
            let _ = kill.args(["-CONT", "--", &format!("-{group}")]).output();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The path of a terminal.
fn name_of(terminal: &File) -> String {
    let tty = Command::new("/usr/bin/tty")
        .stdin(terminal.try_clone().unwrap())
        .output()
        .unwrap();
    String::from_utf8(tty.stdout).unwrap().trim().to_owned()
}

/// Nothing is left that could sound. After a forced end, that takes a moment.
#[track_caller]
fn assert_no_scsynth(library: &TempDir) {
    let deadline = Instant::now() + Duration::from_secs(5);
    for pid in pids(library) {
        while is_running(pid) {
            assert!(Instant::now() < deadline, "scsynth {pid} is still running");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn kill(signal: &str, pid: u32) {
    let mut kill = Command::new("/bin/kill");
    kill.args([&format!("-{signal}"), &pid.to_string()]);
    assert!(kill.status().unwrap().success());
}

/// The rows that a terminal shows for `text`, without the empty ones at the end.
/// It knows what the monitor prints and nothing else, so anything that hides the
/// cursor or leaves the ordinary screen fails here.
#[track_caller]
fn screen(text: &str) -> Vec<String> {
    let mut rows: Vec<Vec<char>> = vec![Vec::new()];
    let (mut row, mut column) = (0, 0);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\r' => column = 0,
            '\n' => {
                row += 1;
                rows.resize(rows.len().max(row + 1), Vec::new());
            }
            '\x1b' => {
                let mut code = String::new();
                while !code.ends_with(|c: char| c.is_ascii_alphabetic()) {
                    code.push(chars.next().unwrap());
                }
                match code.as_str() {
                    "[K" => rows[row].truncate(column),
                    "[J" => {
                        rows[row].truncate(column);
                        rows.truncate(row + 1);
                    }
                    _ => {
                        let up = code.strip_prefix('[').and_then(|c| c.strip_suffix('A'));
                        let up = up.and_then(|up| up.parse::<usize>().ok());
                        row -= up.unwrap_or_else(|| panic!("{code:?} in {text:?}"));
                    }
                }
            }
            c => {
                assert!(!c.is_control(), "{c:?} in {text:?}");
                let cells = &mut rows[row];
                cells.resize(cells.len().max(column + 1), ' ');
                cells[column] = c;
                column += 1;
            }
        }
    }
    let mut rows: Vec<String> = rows.into_iter().map(String::from_iter).collect();
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    rows
}

/// The last strip of levels in what a terminal showed, from its label on.
fn last_strip(text: &str) -> Option<&str> {
    let line = text.split(['\r', '\n']).rev();
    let mut strips = line.filter_map(|line| line.strip_suffix(" s\x1b[K"));
    strips.next()
}

/// Whether there is any level in a strip.
fn has_level(strip: &str) -> bool {
    strip.contains(|c| ('\u{2801}'..='\u{28ff}').contains(&c))
}

#[test]
fn space_pauses_and_resumes_and_ctrl_c_stops_without_enter() {
    let library = library(SLOW);
    let shell = Shell::start(&library);
    let start = shell.play();
    shell.wait_for("Playing   Muted    Space pause    Ctrl-C stop", start);

    // Nothing is heard, but the levels show.
    let deadline = Instant::now() + PATIENCE;
    while !last_strip(&shell.text()[start..]).is_some_and(has_level) {
        assert!(Instant::now() < deadline, "{}", shell.text());
        std::thread::sleep(Duration::from_millis(5));
    }
    let strip = last_strip(&shell.text()).unwrap().to_owned();
    assert!(strip.starts_with("Mix       "), "{strip:?}");

    let mut waits = Vec::new();
    for _ in 0..5 {
        let mark = shell.mark();
        let pressed = Instant::now();
        shell.keys(" ");
        let shown = shell.wait_for("Pausing   Muted    Space resume    Ctrl-C stop", mark);
        waits.push(shown - pressed);
        // The player stops before a step that it has sent nothing for.
        let paused = shell.wait_for("Paused    Muted    Space resume    Ctrl-C stop", mark);
        assert!(paused - pressed > Duration::from_millis(80));
        let text = shell.text()[mark..].to_owned();
        assert!(text.find("Pausing") < text.find("Paused"), "{text}");

        // It stays there, and other keys do nothing.
        let mark = shell.mark();
        shell.keys("\nqx\t\x1b[A");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(shell.text()[mark..], *"");

        shell.keys(" ");
        shell.wait_for("Playing   Muted    Space pause    Ctrl-C stop", mark);
    }
    // A clock that the test sets is what tells this exactly, see the unit tests
    // of the monitor. Here, a busy computer may slow some of them down.
    waits.sort();
    assert!(
        waits[waits.len() / 2] < Duration::from_millis(75),
        "{waits:?}"
    );

    // A resize shows without a key, also while paused.
    let mark = shell.mark();
    shell.keys(" ");
    shell.wait_for("Paused", mark);
    let mark = shell.mark();
    shell.resize(44, 12);
    shell.wait_for("main.js  60 BPM  swing 50%  bar ", mark);
    shell.wait_for("Paused    Muted    Space resume", mark);
    shell.resize(30, 5);
    shell.wait_for("Paused muted bar 1 step ", mark);
    shell.resize(80, 24);
    shell.wait_for("Paused    Muted    Space resume    Ctrl-C stop", mark);
    let mark = shell.mark();
    shell.keys(" ");
    shell.wait_for("Playing", mark);

    shell.keys("\x03");
    shell.wait_for("stopped main.js in loop 1, bar ", mark);
    shell.wait_for_shell();
    shell.assert_usable();
    assert_clean(&library, 1);
}

/// All that is left on the screen is what the shell showed, and one or two lines
/// of `aion`. The prompt is right below them.
#[test]
fn every_end_leaves_the_terminal_as_it_was() {
    enum End {
        Keys(&'static str),
        Signal(&'static str),
        /// `scsynth` crashes and cannot be started again.
        Crash,
        /// The audio device does not exist.
        NeverStarts,
    }
    let ends = [
        (End::Keys("\x03"), 0, "stopped main.js in loop 1, bar 1"),
        // While it is paused.
        (End::Keys(" \x03"), 0, "stopped main.js in loop 1, bar 1"),
        (End::Signal("INT"), 0, "stopped main.js in loop 1, bar 1"),
        (End::Signal("TERM"), 0, "stopped main.js in loop 1, bar 1"),
        (End::Signal("HUP"), 0, "stopped main.js in loop 1, bar 1"),
        (End::Crash, 1, "stopped main.js in loop 1, bar 1"),
        (End::NeverStarts, 1, "stopped"),
        // To `aion` alone. Ctrl-\ would also reach the programs that it has
        // started, and macOS shows a crash report for each that it ends.
        (End::Signal("QUIT"), 128 + 3, ""),
    ];
    for (end, status, last) in ends {
        let library = library(SLOW);
        let shell = Shell::start(&library);
        let mark = shell.mark();
        let device = match end {
            End::NeverStarts => " --device 'No Such Device'",
            _ => "",
        };
        shell.keys(&format!("{AION} play main.js{device}; echo ended $?\n"));
        if !matches!(end, End::NeverStarts) {
            shell.wait_for(CARET, mark);
            shell.assert_taken();
        }
        match end {
            End::Keys(keys) => {
                for key in keys.chars() {
                    shell.keys(&key.to_string());
                    if key == ' ' {
                        shell.wait_for("Paused", mark);
                    }
                }
            }
            End::Signal(name) => kill(name, shell.job()),
            End::Crash => {
                let broken = "#!/bin/sh\nexit 1\n";
                fs::write(library.path().join("stand-ins/scsynth"), broken).unwrap();
                kill("KILL", pids(&library)[0]);
            }
            End::NeverStarts => {}
        }
        shell.wait_for(&format!("ended {status}\r\n$ "), mark);
        shell.wait_for_shell();
        shell.assert_given_back();

        let screen = shell.screen(mark);
        let is_block = |line: &String| {
            let parts = ["Space ", "BPM", "Mix "];
            parts.iter().any(|part| line.contains(part))
        };
        assert!(!screen.iter().any(is_block), "{screen:#?}");
        let after: Vec<_> = screen.iter().rev().take(3).rev().collect();
        if !last.is_empty() {
            assert_eq!(after, [last, &format!("ended {status}"), "$ "]);
        }
        shell.assert_usable();
        assert_no_scsynth(&library);
    }
}

/// The second signal ends `aion` at once, while something hangs.
#[test]
fn a_forced_exit_leaves_the_terminal_as_it_was() {
    for is_stuck in [false, true] {
        let library = library(SLOW);
        let shell = Shell::start(&library);
        let mark = shell.mark();
        shell.keys(&format!("{AION} play main.js; echo ended $?\n"));
        shell.wait_for(CARET, mark);
        shell.assert_taken();
        let aion = shell.job();
        if is_stuck {
            // Nobody takes what it prints, until it has to wait.
            shell.shown.is_stuck.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_secs(5));
        } else {
            // It waits for scsynth to end, for up to two seconds.
            kill("STOP", pids(&library)[0]);
        }
        kill("INT", aion);
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(shell.job(), aion, "it has ended already");
        shell.assert_taken();
        kill("INT", aion);
        shell.wait_for_shell();
        shell.assert_given_back();
        shell.shown.is_stuck.store(false, Ordering::SeqCst);
        shell.wait_for("ended 130\r\n$ ", mark);
        if !is_stuck {
            let screen = shell.screen(mark);
            assert_eq!(screen[screen.len() - 2..], ["ended 130", "$ "]);
            assert!(
                !screen.iter().any(|line| line.contains("BPM")),
                "{screen:#?}"
            );
        }
        shell.assert_usable();
        assert_no_scsynth(&library);
    }
}

#[test]
fn a_suspended_player_gives_the_terminal_away_and_takes_it_back_in_the_foreground() {
    let library = library(PATTERN);
    let shell = Shell::start(&library);
    let mark = shell.play();
    let aion = shell.job();

    // Ctrl-Z.
    shell.keys("\x1a");
    shell.wait_for_shell();
    shell.assert_usable();
    let screen = shell.screen(mark);
    assert!(
        !screen.iter().any(|line| line.contains("BPM")),
        "{screen:#?}"
    );

    let mark = shell.run("fg", "Space pause");
    assert_eq!(shell.job(), aion);
    shell.assert_taken();
    shell.keys(" ");
    shell.wait_for("Paused", mark);
    let mark = shell.mark();
    shell.keys(" ");
    shell.wait_for("Playing", mark);

    // In the background it goes on, but leaves the terminal alone.
    shell.keys("\x1a");
    shell.wait_for_shell();
    shell.run("bg", "$ ");
    let mark = shell.mark();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(shell.text()[mark..], *"");
    shell.assert_usable();
    // Spaces are the shell's.
    let mark = shell.run("  echo  a  $((2+3))", "a 5");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(shell.screen(mark), ["", "a 5", "$ "]);

    // No signal comes with this one, as it runs already.
    shell.run("fg", "Space pause");
    assert_eq!(shell.job(), aion);
    shell.assert_taken();

    // Nothing can be given back before this. It is made up for later.
    kill("STOP", aion);
    shell.wait_for_shell();
    set(&shell.terminal, &shell.settings);
    let mark = shell.run("fg", "Space pause");
    shell.wait_for("bar ", mark);
    shell.assert_taken();
    shell.keys(" ");
    shell.wait_for("Paused", mark);

    // Some shells bring back what a job had set, if they saw it before it was
    // gone. That is not what the terminal was like before the job.
    shell.keys("\x1a");
    shell.wait_for_shell();
    set(&shell.terminal, &shell.taken());
    let mark = shell.mark();
    shell.keys("fg\n");
    shell.wait_for("Space resume", mark);
    shell.assert_taken();

    // Ended as a stopped job, when the terminal is the shell's.
    shell.keys("\x1a");
    shell.wait_for_shell();
    let mark = shell.mark();
    shell.keys("kill %1\n");
    shell.keys("bg\n");
    shell.wait_for("stopped main.js", mark);
    shell.assert_usable();
    assert_clean(&library, 1);
}

/// `sh` stops as soon as Ctrl-Z is pressed, and the outer shell can have the
/// terminal back before `aion` has done anything.
#[test]
fn a_player_in_a_script_gives_the_terminal_back_in_the_background_too() {
    let library = library(PATTERN);
    let shell = Shell::start(&library);
    shell.run(&format!("/bin/sh -c '{AION} play main.js; true'"), CARET);
    for _ in 0..10 {
        shell.assert_taken();
        shell.keys("\x1a");
        shell.wait_for_shell();
        shell.wait_until_given_back();
        shell.assert_usable();
        shell.run("fg", "Space pause");
    }

    // Stopped without a warning, and then in the background, where it prints
    // nothing either.
    let script = shell.job();
    let (aion, _) = shell.players()[0];
    let stop = || {
        kill("STOP", aion);
        kill("STOP", script);
        shell.wait_for_shell();
        shell.run("bg", "$ ");
        std::thread::sleep(Duration::from_millis(300));
        let mark = shell.mark();
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(shell.text()[mark..], *"");
        mark
    };
    for _ in 0..5 {
        stop();
        shell.run("fg", "Space pause");
        shell.assert_taken();
    }
    let mark = stop();
    kill("TERM", aion);
    shell.wait_for("stopped main.js", mark);
    shell.wait_until_given_back();
    shell.assert_usable();
    assert_clean(&library, 1);
}

/// The window is closed: the shell ends, and the terminal is gone.
#[test]
fn a_player_whose_terminal_is_gone_ends() {
    let library = library(PATTERN);
    let shell = Shell::start(&library);
    shell.play();
    let aion = shell.job();
    kill("KILL", shell.child.id());
    let deadline = Instant::now() + Duration::from_secs(10);
    while is_running(aion) {
        assert!(Instant::now() < deadline, "aion is still running");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_clean(&library, 1);
}

/// The input is still there for the shell once `aion` has ended.
#[test]
fn line_logs_and_json_leave_the_keyboard_alone() {
    let library = library(PATTERN);
    let runs = [
        ("--json", r#""cycle":2"#, r#"{"type":"stop""#),
        ("--plain", "cycle 2, bar 1", "stopped"),
        ("--sound low --plain", "low: tone", "stopped"),
        // A batch.
        ("--sound set", "set-2: tone", "stopped"),
    ];
    for (flags, awaited, last) in runs {
        let shell = Shell::start(&library);
        let mark = shell.run(&format!("{AION} play main.js {flags}"), awaited);
        shell.assert_given_back();
        let aion = shell.job();
        shell.keys(" ");
        std::thread::sleep(Duration::from_millis(300));
        shell.keys("echo kept-$((1+1))\n");
        std::thread::sleep(Duration::from_millis(700));
        shell.assert_given_back();
        assert_eq!(shell.job(), aion);
        // Ctrl-C would throw the input away.
        kill("INT", aion);
        shell.wait_for(last, mark);
        shell.wait_for("kept-2\r\n", mark);
        let text = shell.text()[mark..].to_owned();
        assert!(!text.contains('\x1b'), "{text:?}");
        assert_eq!(last_strip(&text), None);
        assert!(!has_level(&text), "{text}");
        for word in ["Paus", "pause", "BPM", "Ended"] {
            assert!(!text.contains(word), "{text}");
        }
        shell.assert_usable();
    }
}

/// The trace of a sound that has ended, by the name of the sound.
#[track_caller]
fn trace(shell: &Shell, mark: usize) -> String {
    shell.wait_for("Ended     Muted    Ctrl-C stop", mark);
    let strip = last_strip(&shell.text()).unwrap().to_owned();
    assert!(strip.starts_with("low       "), "{strip:?}");
    assert!(strip.ends_with("   2"), "{strip:?}");
    assert!(has_level(&strip), "{strip:?}");
    strip
}

/// The rows of the block, which are all below the last line that stays.
fn trace_rows(screen: &[String]) -> usize {
    let parts = ["low    ", "Ended ", "Playing ", "Keeping "];
    let is_block = |line: &&String| parts.iter().any(|part| line.contains(part));
    screen.iter().filter(is_block).count()
}

#[test]
fn a_sound_holds_its_trace_and_leaves_the_keyboard_alone() {
    let library = library(PATTERN);
    let save = |text: &str| fs::write(library.path().join("main.js"), text).unwrap();
    let shell = Shell::start(&library);
    let start = shell.run(&format!("{AION} play main.js --sound low"), "low: tone");
    let short = trace(&shell, start);
    shell.assert_given_back();
    let screen = shell.screen(start);
    assert_eq!(screen[screen.len() - 1], "Ended     Muted    Ctrl-C stop");
    assert_eq!(screen[screen.len() - 2], format!("{short} s"));

    // Held, without a single frame.
    std::thread::sleep(Duration::from_millis(200));
    let mark = shell.mark();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(shell.text()[mark..], *"");

    // A save that cannot be used keeps it.
    save("oops(");
    shell.wait_for("Keeping last valid sound", mark);
    assert_eq!(last_strip(&shell.text()), Some(&*short));

    // The next one replaces it. This one takes longer.
    let mark = shell.mark();
    let engine = fs::read_to_string(library.path().join("engines/tone.scd")).unwrap();
    let engine = engine.replace("0.1)", "0.9)");
    fs::write(library.path().join("engines/tone.scd"), engine).unwrap();
    save(&PATTERN.replace("freq: 50", "freq: 60"));
    shell.wait_for("low: tone { freq: 60 }, seed 7", mark);
    // The engine can come later than the file, and then it plays twice. So this
    // goes by what is on the screen, and not by an end that was printed before.
    let deadline = Instant::now() + PATIENCE;
    let dots = |strip: &str| strip.chars().filter(|c| has_level(&c.to_string())).count();
    let long = loop {
        let screen = shell.screen(start);
        if let [.., strip, state] = &screen[..]
            && state == "Ended     Muted    Ctrl-C stop"
            && dots(strip) > dots(&short)
        {
            break strip.strip_suffix(" s").unwrap().to_owned();
        }
        assert!(Instant::now() < deadline, "{short:?} {screen:#?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        trace_rows(&shell.screen(start)),
        2,
        "{:#?}",
        shell.screen(start)
    );

    // Ctrl-Z takes it away, and `fg` brings it back as it was.
    let aion = shell.job();
    let long = last_strip(&shell.text()).unwrap_or(&long).to_owned();
    shell.keys("\x1a");
    shell.wait_for_shell();
    shell.assert_usable();
    assert_eq!(trace_rows(&shell.screen(start)), 0);
    let mark = shell.run("fg", "Ended     Muted");
    assert_eq!(shell.job(), aion);
    assert_eq!(last_strip(&shell.text()[mark..]), Some(&*long));
    shell.assert_given_back();

    // In the background it prints nothing.
    shell.keys("\x1a");
    shell.wait_for_shell();
    shell.run("bg", "$ ");
    let mark = shell.mark();
    save(PATTERN);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(shell.text()[mark..], *"");
    shell.assert_usable();
    let mark = shell.run("fg", "low: tone { freq: 50 }, seed 7");
    shell.wait_for("Ended     Muted", mark);

    // What was typed is still there for the shell.
    shell.keys("echo kept-$((1+1))\n");
    std::thread::sleep(Duration::from_millis(300));
    shell.assert_given_back();
    let mark = shell.mark();
    kill("INT", aion);
    shell.wait_for("stopped main.js", mark);
    shell.wait_for("kept-2\r\n", mark);
    shell.assert_usable();
    assert_clean(&library, 1);
}

#[test]
fn every_end_takes_the_trace_away() {
    for (signals, status) in [(&["INT"][..], 0), (&["QUIT"], 128 + 3), (&["INT"; 2], 130)] {
        let library = library(PATTERN);
        let shell = Shell::start(&library);
        let mark = shell.mark();
        shell.keys(&format!("{AION} play main.js --sound low; echo ended $?\n"));
        trace(&shell, mark);
        let aion = shell.job();
        if signals.len() > 1 {
            // It waits for scsynth to end, until the second signal.
            kill("STOP", pids(&library)[0]);
        }
        for (index, signal) in signals.iter().enumerate() {
            if index > 0 {
                std::thread::sleep(Duration::from_millis(1200));
            }
            kill(signal, aion);
        }
        shell.wait_for(&format!("ended {status}\r\n$ "), mark);
        let screen = shell.screen(mark);
        assert_eq!(trace_rows(&screen), 0, "{screen:#?}");
        assert_eq!(
            screen[screen.len() - 2..],
            [&format!("ended {status}"), "$ "]
        );
        shell.assert_usable();
        assert_no_scsynth(&library);
    }
}

/// The keys would come from one terminal, and the grid would show in another.
#[test]
fn a_terminal_that_cannot_be_read_from_gets_a_line_log() {
    let library = library(PATTERN);
    let shell = Shell::start(&library);
    let (master, other) = pseudo_terminal();
    let shown = Arc::new(Shown::default());
    let reader = shown.clone();
    std::thread::spawn(move || reader.read(master));
    let before = settings_of(&other);
    let name = name_of(&other);
    let mark = shell.mark();
    shell.keys(&format!("{AION} play main.js > {name}\n"));
    let deadline = Instant::now() + PATIENCE;
    while !shown.text.lock().unwrap().contains("cycle 2, bar 1") {
        assert!(Instant::now() < deadline, "{}", shell.text());
        std::thread::sleep(Duration::from_millis(5));
    }
    shell.assert_given_back();
    assert_eq!(settings_of(&other), before);
    shell.keys("\x03");
    shell.wait_for("$ ", mark);
    shell.assert_usable();
    let text = shown.text.lock().unwrap().clone();
    assert!(text.starts_with("playing main.js"), "{text}");
    assert!(text.ends_with("stopped\r\n"), "{text}");
    assert!(!text.contains('\x1b'), "{text:?}");
}

/// The command that the documentation gives to programs and agents.
#[test]
fn an_audition_ends_by_itself_with_nobody_there() {
    let library = library(PATTERN);
    let args = ["play", "main.js", "--sound", "low", "--once", "--json"];
    let mut command = Command::new(AION);
    command
        .args(args)
        .current_dir(library.path())
        .env("AION_SILENT", "1")
        .env("XDG_CONFIG_HOME", library.path().join("config"))
        .env("TMPDIR", library.path().join("temporary"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Without any terminal, not even that of whoever runs the tests.
    // SAFETY: it is allowed between fork and exec.
    unsafe {
        command.pre_exec(|| {
            setsid();
            Ok(())
        });
    }
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout).unwrap();
    let last = text.lines().last().unwrap();
    assert_eq!(last, r#"{"type":"stop","reason":"finished"}"#);
    assert!(!text.contains('\x1b'), "{text:?}");
    assert!(output.stderr.is_empty());
    assert_clean(&library, 1);

    // The same in a terminal, where nobody presses a key, also as text.
    let shell = Shell::start(&library);
    for (count, last) in [
        (5, "stopped"),
        (6, r#"{"type":"stop","reason":"finished"}"#),
    ] {
        let command = format!("{AION} {}; echo ended $?", args[..count].join(" "));
        let mark = shell.run(&command, "ended 0\r\n$ ");
        let text = shell.text()[mark..].to_owned();
        assert!(text.contains(last), "{text}");
        assert!(!text.contains('\x1b'), "{text:?}");
        assert!(!has_level(&text), "{text}");
        shell.assert_usable();
        assert_clean(&library, count - 3);
    }
}
