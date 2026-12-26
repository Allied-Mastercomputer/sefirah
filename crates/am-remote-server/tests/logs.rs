//! The logs of a harness through its router: what a follower is told, and what is refused.

#![allow(clippy::unwrap_used, clippy::panic, reason = "test code: a failure is the test's report")]

use am_remote::host::{Feed, Next, Router};
use am_remote::{Catalog, ErrorCode};
use am_remote_server::{register_logs, LogHost, LogRefusal};
use am_session_api::WorkspaceId;
use am_system_api::LogKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The logs of a harness for notes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
enum NotesLog {
    /// What the daemon wrote.
    Daemon,
    /// What the work on a notebook wrote.
    Work,
    /// A log whose place is not known.
    Lost,
}

impl LogKind for NotesLog {
    fn daemon() -> NotesLog {
        NotesLog::Daemon
    }

    fn of_workspace() -> Option<NotesLog> {
        Some(NotesLog::Work)
    }
}

struct Notes(PathBuf);

impl LogHost for Notes {
    type Log = NotesLog;

    fn file(&self, log: &NotesLog, workspace: Option<&WorkspaceId>) -> Result<PathBuf, LogRefusal> {
        match (log, workspace) {
            (NotesLog::Daemon, _) => Ok(self.0.join("daemon.log")),
            (NotesLog::Work, None) => Err(LogRefusal::NeedsWorkspace),
            (NotesLog::Work, Some(of)) if of.0 == "garden" => Ok(self.0.join("garden.log")),
            (NotesLog::Work, Some(of)) => Err(LogRefusal::NoWorkspace(of.clone())),
            (NotesLog::Lost, _) => Err(LogRefusal::Failed("no state folder".into())),
        }
    }

    fn every(&self) -> Duration {
        Duration::from_millis(20)
    }
}

fn host() -> (PathBuf, Router) {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("remote-server-logs-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let router = Router::new(&am_system_api::register_logs::<NotesLog, _>(Catalog::new()));
    let router = register_logs(router, Arc::new(Notes(dir.clone())));
    (dir, router)
}

const WAIT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(120);

fn follow(router: &Router, params: Value) -> Feed<Value> {
    router.open("harness/system/logs", params).unwrap().items
}

fn next(feed: &Feed<Value>) -> Value {
    match feed.next(WAIT) {
        Next::Item(item) => item,
        other => panic!("no item: {other:?}"),
    }
}

fn add(path: &Path, text: &str) {
    OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

#[test]
fn a_log_is_told_from_its_last_lines_on() {
    let (dir, router) = host();
    let file = dir.join("daemon.log");
    add(&file, "one\ntwo\nthree\n");
    let two = follow(&router, json!({ "log": "daemon", "lines": 2 }));
    assert_eq!(next(&two), json!({ "type": "snapshot", "lines": ["two", "three"], "more": true }));
    let all = follow(&router, json!({ "log": "daemon", "workspace": "any" }));
    assert_eq!(next(&all), json!({ "type": "snapshot", "lines": ["one", "two", "three"], "more": false }));
    add(&file, "four\nfive\n");
    for feed in [&two, &all] {
        assert_eq!(next(feed), json!({ "type": "lines", "lines": ["four", "five"] }));
        assert_eq!(feed.next(QUIET), Next::Idle);
    }
    std::fs::rename(&file, dir.join("daemon.log.1")).unwrap();
    add(&file, "anew\n");
    assert_eq!(next(&two), json!({ "type": "snapshot", "lines": ["anew"], "more": false }));
}

#[test]
fn a_log_that_is_not_written_yet_begins_empty() {
    let (dir, router) = host();
    let feed = follow(&router, json!({ "log": "work", "workspace": "garden" }));
    assert_eq!(next(&feed), json!({ "type": "snapshot", "lines": [], "more": false }));
    assert_eq!(feed.next(QUIET), Next::Idle);
    add(&dir.join("garden.log"), "job 1 started\n");
    assert_eq!(next(&feed), json!({ "type": "lines", "lines": ["job 1 started"] }));
}

#[test]
fn no_more_lines_are_told_than_the_contract_says() {
    let (dir, router) = host();
    let many = "one more\n".repeat(1200);
    add(&dir.join("daemon.log"), &many);
    let count = |params| next(&follow(&router, params))["lines"].as_array().unwrap().len();
    assert_eq!(count(json!({ "log": "daemon" })), 200);
    assert_eq!(count(json!({ "log": "daemon", "lines": 5000 })), 1000);
    assert_eq!(count(json!({ "log": "daemon", "lines": 0 })), 0);
    add(&dir.join("daemon.log"), &format!("{}\n", "x".repeat(10_000)));
    let last = next(&follow(&router, json!({ "log": "daemon", "lines": 1 })));
    assert_eq!(last["lines"][0].as_str().unwrap().chars().count(), 4097);
}

#[test]
fn what_cannot_be_followed_is_refused() {
    let (_, router) = host();
    let refused = |params: Value| router.open("harness/system/logs", params).unwrap_err();
    let nameless = refused(json!({ "log": "work" }));
    assert_eq!((nameless.code, nameless.message.contains("name one")), (ErrorCode::REQUEST_INVALID, true));
    let unknown = refused(json!({ "log": "work", "workspace": "orchard" }));
    assert_eq!((unknown.code, unknown.message.as_str()), (ErrorCode::REQUEST_INVALID, "no workspace orchard"));
    assert_eq!(refused(json!({ "log": "other" })).code, ErrorCode::REQUEST_INVALID);
    assert_eq!(refused(json!({ "log": "lost" })).code, ErrorCode::INTERNAL);
}
