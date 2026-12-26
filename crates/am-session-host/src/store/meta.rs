//! A session's meta: what the list shows and what the session keeps between turns, rewritten whole on each change.

use std::collections::BTreeSet;
use std::path::Path;

use am_agent_loop::Native;
use serde::{Deserialize, Serialize};

use super::StoreError;
use crate::views::{Queued, Settings, Totals};

/// How many request ids a session remembers, so a resent command runs once.
pub const REQUESTS: usize = 64;

/// What a session keeps besides its journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    pub id: String,
    pub title: String,
    /// The workspace folder the session works in, relative to the host's root when inside it; none without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    /// Put away by the person: left out of the list unless it is asked for.
    #[serde(default)]
    pub archived: bool,
    pub created: String,
    /// When the session last changed.
    pub updated: String,
    #[serde(default)]
    pub settings: Settings,
    /// Prompts waiting for the turn in flight, oldest first.
    #[serde(default)]
    pub queue: Vec<Queued>,
    /// The id the next queued prompt gets.
    #[serde(default)]
    pub next_queue: u32,
    #[serde(default)]
    pub usage: Totals,
    /// The seq of the last `TurnEnd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_end: Option<u64>,
    /// The last seq the author has read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<u64>,
    /// The latest request ids, oldest first, at most [`REQUESTS`].
    #[serde(default)]
    pub requests: Vec<String>,
    /// Tools the author allowed for the rest of the session.
    #[serde(default)]
    pub allowed: BTreeSet<String>,
    /// The session and seq this one was forked from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked: Option<(String, u64)>,
    /// The session a program keeps of this one, to go on from; the journal stays the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<Native>,
}

impl Meta {
    /// A new session's meta.
    #[must_use]
    pub fn new(id: &str, title: &str, workspace: Option<String>, now: &str) -> Meta {
        Meta {
            id: id.to_string(),
            title: title.to_string(),
            workspace,
            pinned: false,
            archived: false,
            created: now.to_string(),
            updated: now.to_string(),
            settings: Settings::default(),
            queue: Vec::new(),
            next_queue: 1,
            usage: Totals::default(),
            last_end: None,
            read: None,
            requests: Vec::new(),
            allowed: BTreeSet::new(),
            forked: None,
            native: None,
        }
    }

    /// Whether a turn ended after the last seq the author read.
    #[must_use]
    pub fn unread(&self) -> bool {
        match (self.last_end, self.read) {
            (Some(end), Some(read)) => end > read,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    /// Remember `request`; false when it was seen already.
    pub fn first_request(&mut self, request: &str) -> bool {
        if self.requests.iter().any(|r| r == request) {
            return false;
        }
        self.requests.push(request.to_string());
        let over = self.requests.len().saturating_sub(REQUESTS);
        self.requests.drain(..over);
        true
    }
}

pub(super) fn read(path: &Path) -> Result<Meta, StoreError> {
    let text = std::fs::read_to_string(path).map_err(|e| StoreError::io(path, e))?;
    serde_json::from_str(&text).map_err(|e| StoreError::Corrupt {
        path: path.to_path_buf(),
        line: e.line(),
        why: e.to_string(),
    })
}

pub(super) fn write(path: &Path, meta: &Meta) -> Result<(), StoreError> {
    let text = serde_json::to_string_pretty(meta).unwrap_or_default();
    replace(path, text.as_bytes())
}

/// Write `data` to `path` through a temporary file renamed over it, so a reader sees the old or the new file whole.
pub(crate) fn replace(path: &Path, data: &[u8]) -> Result<(), StoreError> {
    use std::io::Write as _;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).map_err(|e| StoreError::io(&tmp, e))?;
    f.write_all(data).and_then(|()| f.sync_data()).map_err(|e| StoreError::io(&tmp, e))?;
    std::fs::rename(&tmp, path).map_err(|e| StoreError::io(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_follows_the_last_turn_end() {
        let mut m = Meta::new("s", "t", None, "now");
        assert!(!m.unread());
        m.last_end = Some(7);
        assert!(m.unread());
        m.read = Some(7);
        assert!(!m.unread());
        m.last_end = Some(12);
        assert!(m.unread());
    }

    #[test]
    fn request_ids_are_remembered_in_a_window() {
        let mut m = Meta::new("s", "t", None, "now");
        assert!(m.first_request("r0"));
        assert!(!m.first_request("r0"));
        for i in 1..=REQUESTS {
            assert!(m.first_request(&format!("r{i}")));
        }
        assert_eq!(m.requests.len(), REQUESTS);
        assert!(m.first_request("r0"), "the oldest id left the window");
    }

    #[test]
    fn meta_round_trips_through_its_file() {
        let dir = super::super::tests::tempdir();
        let path = dir.join("meta.json");
        let mut m = Meta::new("s", "标题", Some("work".into()), "now");
        m.allowed.insert("focus".into());
        write(&path, &m).unwrap();
        assert_eq!(read(&path).unwrap(), m);
        assert!(!path.with_extension("tmp").exists());
    }

    #[test]
    fn a_meta_without_the_later_fields_loads() {
        let dir = super::super::tests::tempdir();
        let path = dir.join("meta.json");
        std::fs::write(&path, r#"{ "id": "s", "title": "t", "created": "now", "updated": "now" }"#).unwrap();
        let read = read(&path).unwrap();
        assert!(!read.archived && !read.pinned && read.forked.is_none());
    }
}
