//! A sessions folder: one folder per session (`<root>/<id>/`), holding the session's journal
//! (`journal.jsonl`, the one source of its events and of the model's history), its meta (`meta.json`), the
//! pre-images of files its tools changed (`undo/`) and the lock of the process that drives it (`lock`).
//!
//! Listing reads the meta files only, so a cold session is never woken to be shown.

mod journal;
mod lock;
mod meta;

use std::path::{Path, PathBuf};

pub(crate) use journal::{cut, load, rewrite, Journal};
pub use journal::{Loaded, Record};
pub(crate) use lock::Lock;
pub use meta::{Meta, REQUESTS};

/// Why the sessions folder could not be read or written.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{path}:{line}: {why}")]
    Corrupt { path: PathBuf, line: usize, why: String },
}

impl StoreError {
    pub(crate) fn io(path: &Path, source: std::io::Error) -> StoreError {
        StoreError::Io { path: path.to_path_buf(), source }
    }
}

/// A sessions folder.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

/// What a session's folder holds.
pub(crate) const JOURNAL: &str = "journal.jsonl";
const META: &str = "meta.json";
const LOCK: &str = "lock";
pub(crate) const UNDO: &str = "undo";

impl Store {
    /// The sessions kept in `root`.
    #[must_use]
    pub fn at(root: &Path) -> Store {
        Store { root: root.to_path_buf() }
    }

    /// The folder of session `id`.
    #[must_use]
    pub fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    pub(crate) fn journal_path(&self, id: &str) -> PathBuf {
        self.dir(id).join(JOURNAL)
    }

    /// Whether session `id` exists.
    #[must_use]
    pub fn exists(&self, id: &str) -> bool {
        self.dir(id).join(META).is_file()
    }

    /// A new session's folder with its meta and an empty journal.
    ///
    /// # Errors
    /// The folder or its files cannot be written.
    pub fn create(&self, meta: &Meta) -> Result<(), StoreError> {
        let dir = self.dir(&meta.id);
        std::fs::create_dir_all(&dir).map_err(|e| StoreError::io(&dir, e))?;
        let journal = dir.join(JOURNAL);
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&journal)
            .map_err(|e| StoreError::io(&journal, e))?;
        self.save(meta)
    }

    /// Session `id`'s meta.
    ///
    /// # Errors
    /// It cannot be read or does not parse.
    pub fn meta(&self, id: &str) -> Result<Meta, StoreError> {
        meta::read(&self.dir(id).join(META))
    }

    /// Write `meta` whole (a temporary file renamed over the old one).
    ///
    /// # Errors
    /// It cannot be written.
    pub fn save(&self, meta: &Meta) -> Result<(), StoreError> {
        meta::write(&self.dir(&meta.id).join(META), meta)
    }

    /// Every session's meta; folders whose meta cannot be read are left out.
    #[must_use]
    pub fn metas(&self) -> Vec<Meta> {
        let Ok(dirs) = std::fs::read_dir(&self.root) else { return Vec::new() };
        let mut out: Vec<Meta> = dirs
            .filter_map(Result::ok)
            .filter(|d| d.path().is_dir())
            .filter_map(|d| meta::read(&d.path().join(META)).ok())
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// When session `id`'s journal was last written (RFC 3339); none when that cannot be told.
    pub(crate) fn written(&self, id: &str) -> Option<String> {
        let at = std::fs::metadata(self.journal_path(id)).and_then(|m| m.modified()).ok()?;
        let secs = at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        i64::try_from(secs).ok().map(rfc3339)
    }

    /// Remove session `id`'s folder.
    ///
    /// # Errors
    /// It cannot be removed.
    pub fn delete(&self, id: &str) -> Result<(), StoreError> {
        let dir = self.dir(id);
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(StoreError::io(&dir, e)),
            _ => Ok(()),
        }
    }

    /// The lock of session `id`: `None` while another process holds it.
    ///
    /// # Errors
    /// The lock file cannot be opened.
    pub(crate) fn lock(&self, id: &str) -> Result<Option<Lock>, StoreError> {
        Lock::take(&self.dir(id).join(LOCK))
    }
}

/// An RFC 3339 time in UTC (`2026-12-09T16:09:49Z`) of `secs` since the Unix epoch.
#[must_use]
pub fn rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// The (year, month, day) of a day count since 1970-01-01 (the proleptic Gregorian calendar).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn times_are_utc_rfc3339() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_796_833_789), "2026-12-09T16:29:49Z");
        assert_eq!(rfc3339(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn a_created_session_is_listed_and_deleted() {
        let tmp = tempdir();
        let store = Store::at(&tmp);
        let meta = Meta::new("s-1", "第一次", None, "2026-12-09T00:00:00Z");
        store.create(&meta).unwrap();
        assert!(store.exists("s-1"));
        assert_eq!(store.metas(), vec![meta]);
        store.delete("s-1").unwrap();
        assert_eq!(store.metas().len(), 0);
        store.delete("s-1").unwrap();
    }

    pub(crate) fn tempdir() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "session-store-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
