//! Child processes that never outlive Aion, and folders that do not either.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// Kills the process given as `$0` when its input closes, which happens however
/// this process ends. A child would not notice by itself.
const WATCHDOG: &str = r#"trap "" HUP INT TERM; read -r _; kill -9 "$0""#;

/// A child process that is killed when this is dropped, and also when Aion ends
/// without dropping anything.
pub(crate) struct Guarded {
    child: Child,
    watchdog: Option<Child>,
}

impl Guarded {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let mut process = Self {
            child: command.spawn()?,
            watchdog: None,
        };
        // From here on, returning early kills the child.
        let watchdog = Command::new("/bin/sh")
            .args(["-c", WATCHDOG, &process.child.id().to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("could not start /bin/sh: {e}")))?;
        process.watchdog = Some(watchdog);
        Ok(process)
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    /// How the child ended, if it has.
    pub fn exited(&mut self) -> Option<ExitStatus> {
        let status = self.child.try_wait().ok().flatten()?;
        // The process ID is free now, and another process may get it.
        self.dismiss_watchdog();
        Some(status)
    }

    fn dismiss_watchdog(&mut self) {
        if let Some(mut watchdog) = self.watchdog.take() {
            let _ = watchdog.kill();
            let _ = watchdog.wait();
        }
    }
}

impl Drop for Guarded {
    fn drop(&mut self) {
        // The process ID stays taken until `wait`, so the watchdog has to go
        // first: it must not kill a later process with the same ID.
        let _ = self.child.kill();
        self.dismiss_watchdog();
        let _ = self.child.wait();
    }
}

/// A folder that is deleted when dropped.
pub(crate) struct Scratch(pub PathBuf);

impl Scratch {
    /// `purpose` becomes part of its name.
    pub fn new(purpose: &str) -> std::io::Result<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        loop {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("aion-{purpose}-{}-{count}", std::process::id());
            let path = std::env::temp_dir().join(name);
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                // Left behind by a process that had this ID.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
