//! A session whose journal cannot be written.

use std::sync::{Arc, Mutex};

use am_session_proto::{Level, SessionEvent};

use super::{Live, Start};
use crate::maker::Profile;
use crate::ports::SystemClock;
use crate::store::{Journal, Meta, Store};
use crate::views::Queued;

/// A session whose journal is a device that is always full.
#[allow(clippy::unwrap_used, reason = "a test helper: a failed setup is the test's failure")]
fn full() -> Live {
    let store = Store::at(&std::env::temp_dir().join("live-tests-unused"));
    let mut meta = Meta::new("s-full", "满了", None, "2026-12-26T00:00:00Z");
    meta.queue.push(Queued { id: 1, text: "排队".into(), attached: Vec::new() });
    Live::new(Start {
        meta,
        workspace: None,
        store,
        clock: Arc::new(SystemClock),
        entries: Vec::new(),
        journal: Some(Journal::open(std::path::Path::new("/dev/full")).unwrap()),
        lock: None,
        profile: Profile::default(),
        notices: Arc::new(Mutex::new(Vec::new())),
    })
}

#[test]
fn a_failed_write_is_told_once_and_nothing_more_is_written() {
    let live = full();
    assert!(!live.unsaved());
    live.tell(SessionEvent::Prompt { text: "在吗".into() });
    assert!(live.unsaved());
    live.tell(SessionEvent::Text { text: "在".into() });
    let events: Vec<SessionEvent> = live.entries(0).into_iter().map(|e| e.event).collect();
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0], SessionEvent::Prompt { text: "在吗".into() });
    assert!(
        matches!(&events[1], SessionEvent::Notice { level: Level::Fail, text } if text.contains("cannot be saved"))
    );
    assert_eq!(events[2], SessionEvent::Text { text: "在".into() });
}

#[test]
fn a_failed_message_write_is_told_too() {
    let live = full();
    live.note(&am_backend_proto::Message::user("在吗"), true);
    assert!(live.unsaved());
    assert!(matches!(live.entries(0)[0].event, SessionEvent::Notice { level: Level::Fail, .. }));
}

#[test]
fn an_unsaved_session_runs_nothing_from_its_queue() {
    let live = full();
    live.tell(SessionEvent::Prompt { text: "在吗".into() });
    assert!(live.unsaved());
    assert_eq!(live.after_turn(), None);
    assert_eq!(live.meta().queue.len(), 1, "the queued prompt waits for the session to open again");
}
