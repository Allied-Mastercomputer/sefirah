//! What a daemon writes down.

use am_host_util::Clock;
use std::fmt::Write as _;
use std::fs::{OpenOptions, Permissions};
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// A log larger than this makes room for a new one when the daemon starts.
const LARGE: u64 = 5 * 1024 * 1024;

/// The log of a daemon. Every clone writes to the same file, from any thread.
#[derive(Debug, Clone)]
pub struct Log(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    path: PathBuf,
    clock: Arc<dyn Clock>,
    /// The token of the daemon, once it has one.
    secret: OnceLock<Secret>,
    /// One note at a time, so that the lines of two never mix.
    writing: Mutex<()>,
}

/// A text that is not shown, whoever prints what holds it.
struct Secret(String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("…")
    }
}

impl Log {
    /// The log at `path`, readable by its owner only; a large one is moved to `<path>.1` first, in place of the one there.
    pub(crate) fn begin(path: PathBuf, clock: Arc<dyn Clock>) -> std::io::Result<Log> {
        if std::fs::metadata(&path).is_ok_and(|now| now.len() > LARGE) {
            let mut older = path.clone().into_os_string();
            older.push(".1");
            std::fs::rename(&path, older)?;
        }
        let file = OpenOptions::new().create(true).append(true).mode(0o600).open(&path)?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        Ok(Log(Arc::new(Inner { path, clock, secret: OnceLock::new(), writing: Mutex::new(()) })))
    }

    pub(crate) fn keep_out(&self, secret: &str) {
        if !secret.is_empty() {
            let _ = self.0.secret.set(Secret(secret.to_owned()));
        }
    }

    /// Its file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// Writes `text` down with the local time before each of its lines. The daemon goes on when the file cannot be written.
    pub fn note(&self, text: &str) {
        let hidden = self.0.secret.get().map(|secret| text.replace(&secret.0, "…"));
        let stamp = self.0.clock.local().iso();
        let mut lines = String::new();
        for line in hidden.as_deref().unwrap_or(text).lines() {
            let _ = writeln!(lines, "{stamp} {line}");
        }
        let _one = self.0.writing.lock().unwrap_or_else(PoisonError::into_inner);
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).mode(0o600).open(&self.0.path) {
            let _ = file.write_all(lines.as_bytes());
        }
    }
}
