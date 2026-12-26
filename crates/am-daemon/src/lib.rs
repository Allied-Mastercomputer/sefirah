//! The daemon of a harness: the one server of a machine that every client connects to (a web app, a terminal, a phone).
//! [`Daemon::claim`] makes this process the daemon, [`Daemon::announce`] tells the clients of the machine where it is, and
//! [`running`] finds it from another process. [`Log`] is what it writes down, and [`Tail`] follows such a file as it grows.
//!
//! There is one daemon per state folder of a harness, since its files are there. It serves nothing itself: the server is
//! `am-remote-server`.

mod log;
mod tail;

pub use log::Log;
pub use tail::{Last, Tail, Told};

use am_host_util::Clock;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How often a taken lock is tried before it counts as held: a client that looks for the daemon holds it for a moment.
const TRIES: u32 = 10;
const BETWEEN_TRIES: Duration = Duration::from_millis(20);

/// The files of a daemon, all in the state folder of its harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonFiles {
    /// Held while the daemon runs, with its process id inside (`serve.lock`).
    pub lock: PathBuf,
    /// The key that keeps browsers signed in over a restart, made by the server (`serve.key`).
    pub key: PathBuf,
    /// Where the daemon is and the token it takes, for the clients of this user (`serve.json`).
    pub connect: PathBuf,
    /// Its log (`logs/serve.log`).
    pub log: PathBuf,
}

impl DaemonFiles {
    /// The files of the daemon whose harness keeps its state in the folder `state` (`AppDirs::state`); nothing is created.
    #[must_use]
    pub fn of(state: &Path) -> DaemonFiles {
        DaemonFiles {
            lock: state.join("serve.lock"),
            key: state.join("serve.key"),
            connect: state.join("serve.json"),
            log: state.join("logs").join("serve.log"),
        }
    }
}

/// Why this process cannot be the daemon.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DaemonError {
    #[error("the daemon runs already{}", pid.map_or_default(|pid| format!(" (pid {pid})")))]
    Running {
        /// The process that is the daemon, when it wrote its id down.
        pid: Option<u32>,
    },
    #[error("{path}: {source}")]
    File {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Names the file an error is about.
fn at(path: &Path) -> impl FnOnce(std::io::Error) -> DaemonError + '_ {
    |source| DaemonError::File { path: path.to_path_buf(), source }
}

/// This process as the daemon, until it is dropped or the process ends.
#[derive(Debug)]
pub struct Daemon {
    files: DaemonFiles,
    log: Log,
    /// Its lock goes with it.
    _lock: File,
}

impl Daemon {
    /// Makes this process the daemon of the harness that keeps its state in the folder `state`, which is made when missing;
    /// its log takes the time from `clock`.
    ///
    /// # Errors
    /// Another process is the daemon, or a file of the state folder cannot be written.
    pub fn claim(state: &Path, clock: Arc<dyn Clock>) -> Result<Daemon, DaemonError> {
        let files = DaemonFiles::of(state);
        let logs = files.log.parent().unwrap_or(state);
        std::fs::create_dir_all(logs).map_err(at(logs))?;
        let mut lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&files.lock)
            .map_err(at(&files.lock))?;
        let mut tries = 1;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if tries < TRIES => {
                    tries += 1;
                    std::thread::sleep(BETWEEN_TRIES);
                }
                Err(TryLockError::WouldBlock) => return Err(DaemonError::Running { pid: pid_in(&mut lock) }),
                Err(TryLockError::Error(source)) => return Err(at(&files.lock)(source)),
            }
        }
        // one that was killed left it behind
        remove(&files.connect).map_err(at(&files.connect))?;
        lock.set_len(0)
            .and_then(|()| lock.write_all(format!("{}\n", std::process::id()).as_bytes()))
            .map_err(at(&files.lock))?;
        let log = Log::begin(files.log.clone(), clock).map_err(at(&files.log))?;
        Ok(Daemon { files, log, _lock: lock })
    }

    /// Its files.
    #[must_use]
    pub fn files(&self) -> &DaemonFiles {
        &self.files
    }

    /// Its log.
    #[must_use]
    pub fn log(&self) -> &Log {
        &self.log
    }

    /// Tells the clients of the machine that the daemon answers at `url` and takes `token`: call it once the address is
    /// bound. The file is readable by its owner only, and the log keeps the token out from here on.
    ///
    /// # Errors
    /// The file cannot be written.
    pub fn announce(&self, url: &str, token: &str) -> Result<(), DaemonError> {
        self.log.keep_out(token);
        let running = Running { url: url.to_owned(), token: token.to_owned(), pid: std::process::id() };
        let path = &self.files.connect;
        let next = path.with_extension("json.new");
        let written = || {
            remove(&next)?;
            let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&next)?;
            file.write_all(serde_json::to_string(&running)?.as_bytes())?;
            // whole or not at all, for a client that reads meanwhile
            std::fs::rename(&next, path)
        };
        written().map_err(at(path))
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // before the lock goes, so that the file of the next daemon is never the one removed
        let _ = remove(&self.files.connect);
    }
}

/// The daemon as a client of the machine finds it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
    /// Its address, such as `http://127.0.0.1:7000`.
    pub url: String,
    /// What a client sends to be let in.
    pub token: String,
    /// Its process.
    pub pid: u32,
}

impl std::fmt::Debug for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Running").field("url", &self.url).field("pid", &self.pid).finish_non_exhaustive()
    }
}

/// Where the running daemon of the harness that keeps its state in the folder `state` can be reached; none when no process
/// is the daemon, or when it does not answer yet.
#[must_use]
pub fn running(state: &Path) -> Option<Running> {
    let pid = running_pid(state)?;
    let text = std::fs::read_to_string(DaemonFiles::of(state).connect).ok()?;
    serde_json::from_str::<Running>(&text).ok().filter(|told| told.pid == pid)
}

/// The process that is the daemon of the harness that keeps its state in the folder `state`, whether it answers yet or not.
/// The lock says so, never a file that a killed daemon left behind.
#[must_use]
pub fn running_pid(state: &Path) -> Option<u32> {
    let mut lock = File::open(DaemonFiles::of(state).lock).ok()?;
    match lock.try_lock_shared() {
        Err(TryLockError::WouldBlock) => pid_in(&mut lock),
        _ => None,
    }
}

fn pid_in(lock: &mut File) -> Option<u32> {
    let mut text = String::new();
    lock.read_to_string(&mut text).ok()?;
    text.trim().parse().ok()
}

/// Removes `path`, which may be gone already.
fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
