//! The stream over a host held in memory, with a registry of projects in a folder of its own.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a failed unwrap is the report")]

use am_changes_api::ChangeParts;
use am_changes_serve::{register, ChangeHost, OwnChange, OwnNews, Stamp};
use am_host_util::{ProjectId, Registry};
use am_remote::host::{Feed, Next, Router};
use am_remote::{Catalog, ErrorCode, Timestamp, WireError};
use am_run_api::{Plain, RunEntry, RunHead, RunId, RunNothing, RunStatus, RunWait, RunWaitKind, View};
use am_run_serve::{Resume, RunHost};
use am_session_api::{WorkRef, WorkspaceId};
use am_session_host::store::Store;
use am_session_host::views::Attached;
use am_session_host::{
    AgentError, AgentMaker, Link, Parts, Ports, Profile, Sessions, SystemClock, VisibleFiles, WholeFiles,
};
use am_session_proto::Tokens;
use am_session_serve::Workspaces;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ts_rs::TS;

const WAIT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(60);

/// A note changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
struct NoteChange {
    /// How often it did.
    note: u64,
}

struct NoteParts;

impl ChangeParts for NoteParts {
    type Own = NoteChange;
    type News = NoteChange;

    fn own() -> Option<NoteChange> {
        Some(NoteChange { note: 1 })
    }

    fn news() -> Option<NoteChange> {
        Some(NoteChange { note: 1 })
    }
}

struct NoteRuns {
    workspaces: Mutex<Vec<WorkspaceId>>,
    entries: Mutex<Vec<RunEntry<RunNothing>>>,
    moved: AtomicU64,
    broken: AtomicBool,
    /// How often the host was looked at: a look asks for the workspaces once.
    looks: AtomicUsize,
}

impl RunHost for NoteRuns {
    type Parts = Plain;

    fn workspaces(&self) -> Vec<WorkspaceId> {
        self.workspaces.lock().unwrap().clone()
    }

    fn runs(&self, workspace: &WorkspaceId) -> Result<Vec<RunEntry<RunNothing>>, WireError> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(WireError::new(ErrorCode::INTERNAL, "half written"));
        }
        let entries = self.entries.lock().unwrap();
        Ok(entries.iter().filter(|entry| entry.workspace == *workspace).cloned().collect())
    }

    fn run(&self, _: &WorkspaceId, _: &RunId) -> Result<Option<View<Plain>>, WireError> {
        Ok(None)
    }

    fn stamp(&self, _: &WorkspaceId) -> Stamp {
        Stamp::default().mark(self.moved.load(Ordering::SeqCst))
    }

    fn cancel(&self, _: &WorkspaceId, _: &RunId) -> Result<RunHead, WireError> {
        Err(WireError::new(ErrorCode::INTERNAL, "not here"))
    }

    fn resume(&self, _: &WorkspaceId, _: &RunId, _: &Resume) -> Result<RunHead, WireError> {
        Err(WireError::new(ErrorCode::INTERNAL, "not here"))
    }
}

struct Notes {
    runs: NoteRuns,
    folder: PathBuf,
    everywhere: AtomicU64,
    garden: AtomicU64,
    note: AtomicU64,
    news: Mutex<Vec<OwnNews<NoteChange>>>,
}

impl ChangeHost for Notes {
    type Parts = NoteParts;
    type Runs = NoteRuns;
    type Seen = u64;

    fn runs(&self) -> &NoteRuns {
        &self.runs
    }

    fn registry(&self) -> Registry {
        Registry::open(&self.folder, ".notes")
    }

    fn settings(&self, workspace: Option<&WorkspaceId>) -> Stamp {
        let stamp = Stamp::default().mark(self.everywhere.load(Ordering::SeqCst));
        match workspace {
            Some(of) if of.0 == "garden" => stamp.mark(self.garden.load(Ordering::SeqCst)),
            _ => stamp,
        }
    }

    fn own(&self, seen: &mut u64) -> Vec<OwnChange<NoteParts>> {
        self.runs.looks.fetch_add(1, Ordering::SeqCst);
        let note = self.note.load(Ordering::SeqCst);
        let moved = std::mem::replace(seen, note) != note;
        moved.then(|| (Some(WorkspaceId("garden".into())), NoteChange { note })).into_iter().collect()
    }

    fn news(&self, _: Option<&Timestamp>, _: Option<&WorkspaceId>) -> Vec<OwnNews<NoteChange>> {
        self.news.lock().unwrap().clone()
    }

    fn every(&self) -> Duration {
        Duration::from_millis(5)
    }
}

fn run(workspace: &str, id: &str, status: RunStatus) -> RunEntry<RunNothing> {
    let head = RunHead {
        id: RunId(id.into()),
        title: format!("Write {id}"),
        status,
        started: Timestamp("2026-12-24T08:00:00Z".into()),
        since: None,
        ended: None,
        tokens: Tokens::default(),
        cost_micros: None,
        step: None,
        waits_for: None,
        note: None,
        can_cancel: false,
        can_resume: false,
        continued_by: None,
    };
    RunEntry { workspace: WorkspaceId(workspace.into()), head, own: RunNothing {} }
}

fn folder() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let name = format!("am-changes-serve-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    let folder = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

impl Notes {
    fn new() -> Arc<Notes> {
        let workspaces = ["garden", "kitchen"].map(|id| WorkspaceId(id.into())).to_vec();
        let runs = NoteRuns {
            workspaces: Mutex::new(workspaces),
            entries: Mutex::new(vec![run("garden", "r1", RunStatus::Waiting)]),
            moved: AtomicU64::new(0),
            broken: AtomicBool::new(false),
            looks: AtomicUsize::new(0),
        };
        let zero = || AtomicU64::new(0);
        Arc::new(Notes {
            runs,
            folder: folder(),
            everywhere: zero(),
            garden: zero(),
            note: zero(),
            news: Mutex::default(),
        })
    }

    /// Changes the runs, and the stamp with them.
    fn change(&self, change: impl FnOnce(&mut Vec<RunEntry<RunNothing>>)) {
        change(&mut self.runs.entries.lock().unwrap());
        self.runs.moved.fetch_add(1, Ordering::SeqCst);
    }

    fn wait_for(&self, kind: RunWaitKind) {
        let wait = RunWait { kind, text: "Waits".into(), question: None, limit: None };
        self.change(|runs| runs[0].head.waits_for = Some(wait));
    }

    fn looks(&self) -> usize {
        self.runs.looks.load(Ordering::SeqCst)
    }
}

fn router(notes: &Arc<Notes>) -> Router {
    let catalog = am_changes_api::register::<NoteParts, _>(Catalog::new());
    register(Router::new(&catalog).strict(), Arc::clone(notes), None)
}

fn follow(router: &Router, params: Value) -> Feed<Value> {
    router.open("harness/changes/follow", params).unwrap().items
}

/// The next change, and its mark.
fn next(feed: &Feed<Value>) -> (Value, String) {
    match feed.next(WAIT) {
        Next::Item(item) => (item["change"].clone(), item["mark"].as_str().unwrap().into()),
        other => panic!("{other:?}"),
    }
}

fn quiet(feed: &Feed<Value>) {
    assert_eq!(feed.next(QUIET), Next::Idle);
}

/// A stream over every workspace, after its first item.
fn live(router: &Router) -> Feed<Value> {
    let feed = follow(router, json!({}));
    assert_eq!(next(&feed).0, json!({ "type": "ready" }));
    feed
}

/// Waits until no one is looked for any more.
fn rests(notes: &Notes) {
    let start = Instant::now();
    loop {
        let before = notes.looks();
        std::thread::sleep(Duration::from_millis(40));
        if notes.looks() == before {
            return;
        }
        assert!(start.elapsed() < WAIT, "the watch goes on with no one there");
    }
}

#[test]
fn each_part_that_moves_is_told_once() {
    let notes = Notes::new();
    let feed = live(&router(&notes));
    quiet(&feed);
    notes.wait_for(RunWaitKind::Budget);
    let (change, _) = next(&feed);
    assert_eq!((&change["type"], &change["workspace"]), (&json!("run"), &json!("garden")));
    // its status is the same, what it waits for is not
    notes.wait_for(RunWaitKind::Answer);
    let (change, _) = next(&feed);
    assert_eq!(
        (&change["head"]["status"], &change["head"]["waits_for"]["kind"]),
        (&json!("waiting"), &json!("answer"))
    );
    // a stamp that moves with nothing behind it
    notes.change(|_| {});
    notes.garden.fetch_add(1, Ordering::SeqCst);
    assert_eq!(next(&feed).0, json!({ "type": "settings", "workspace": "garden" }));
    notes.everywhere.fetch_add(1, Ordering::SeqCst);
    assert_eq!(next(&feed).0, json!({ "type": "settings", "workspace": null }));
    notes.note.fetch_add(1, Ordering::SeqCst);
    assert_eq!(next(&feed).0, json!({ "type": "own", "workspace": "garden", "own": { "note": 1 } }));
    quiet(&feed);
}

#[test]
fn a_project_is_told_and_its_trust_with_the_settings() {
    let notes = Notes::new();
    let feed = live(&router(&notes));
    let project = notes.folder.join("roses");
    std::fs::create_dir_all(project.join(".notes")).unwrap();
    let id = ProjectId::parse("0123456789abcdef0123456789abcdef").unwrap();
    notes.registry().note(&id, &project, "Roses", 1).unwrap();
    let told = json!({ "type": "projects", "project": id.as_str() });
    assert_eq!(next(&feed).0, told);
    notes.registry().trust(&id, true).unwrap();
    assert_eq!(next(&feed).0, told);
    assert_eq!(next(&feed).0, json!({ "type": "settings", "workspace": null }));
    notes.registry().pin(&id, true).unwrap();
    assert_eq!(next(&feed).0, told);
    quiet(&feed);
    // a trusted one that leaves takes its trust along
    notes.registry().forget(&id).unwrap();
    assert_eq!(next(&feed).0, told);
    assert_eq!(next(&feed).0["type"], "settings");
}

#[test]
fn a_stream_of_one_workspace_passes_over_the_others() {
    let notes = Notes::new();
    let router = router(&notes);
    let feed = follow(&router, json!({ "workspace": "garden" }));
    next(&feed);
    notes.change(|runs| runs.push(run("kitchen", "r2", RunStatus::Running)));
    quiet(&feed);
    notes.change(|runs| runs.push(run("garden", "r3", RunStatus::Running)));
    assert_eq!(next(&feed).0["head"]["id"], "r3");
    notes.everywhere.fetch_add(1, Ordering::SeqCst);
    assert_eq!(next(&feed).0["type"], "settings");
    let unknown = router.open("harness/changes/follow", json!({ "workspace": "x" })).unwrap_err();
    assert_eq!(unknown.code, ErrorCode::REQUEST_INVALID);
}

#[test]
fn a_workspace_that_comes_later_is_followed() {
    let notes = Notes::new();
    let feed = live(&router(&notes));
    notes.runs.workspaces.lock().unwrap().push(WorkspaceId("cellar".into()));
    assert_eq!(next(&feed).0, json!({ "type": "settings", "workspace": "cellar" }));
    notes.change(|runs| runs.push(run("cellar", "r9", RunStatus::Running)));
    assert_eq!(next(&feed).0["workspace"], "cellar");
}

#[test]
fn all_who_follow_share_one_look_and_no_one_means_none() {
    let notes = Notes::new();
    let router = router(&notes);
    let feeds: Vec<_> = (0..20).map(|_| live(&router)).collect();
    let (from, start) = (notes.looks(), Instant::now());
    std::thread::sleep(Duration::from_millis(100));
    let (looks, most) = (notes.looks() - from, start.elapsed().as_millis() / 5 + 1);
    assert!(looks > 0 && looks as u128 <= most, "{looks} looks, at most {most}");
    notes.wait_for(RunWaitKind::Answer);
    let marks: Vec<String> = feeds.iter().map(|feed| next(feed).1).collect();
    assert!(marks.iter().all(|mark| *mark == marks[0]));
    drop(feeds);
    rests(&notes);
}

#[test]
fn who_comes_back_knows_whether_anything_was_missed() {
    let notes = Notes::new();
    let router = router(&notes);
    let back = |router: &Router| next(&follow(router, json!({}))).1;
    let left = back(&router);
    rests(&notes);
    assert_eq!(back(&router), left);
    rests(&notes);
    notes.wait_for(RunWaitKind::Answer);
    let missed = back(&router);
    assert_ne!(missed, left);
    // while another keeps following, too
    let feed = live(&router);
    notes.note.fetch_add(1, Ordering::SeqCst);
    let (_, told) = next(&feed);
    assert_eq!(back(&router), told);
    assert_ne!(told, missed);
    // and a host that started again never brings an old mark
    let again = self::router(&notes);
    assert!(![left, missed, told].contains(&back(&again)));
}

#[test]
fn a_look_that_fails_loses_nothing() {
    let notes = Notes::new();
    let feed = live(&router(&notes));
    notes.runs.broken.store(true, Ordering::SeqCst);
    notes.wait_for(RunWaitKind::Answer);
    quiet(&feed);
    notes.runs.broken.store(false, Ordering::SeqCst);
    assert_eq!(next(&feed).0["head"]["waits_for"]["kind"], "answer");
    quiet(&feed);
}

fn news(router: &Router, params: Value) -> Value {
    router.call("harness/changes/news", params).unwrap()
}

fn at(time: &str) -> Timestamp {
    Timestamp(format!("2026-12-24T{time}Z"))
}

/// The runs of a list of news, by their ids.
fn runs(list: &Value) -> Vec<&str> {
    list.as_array().unwrap().iter().filter_map(|item| item["what"]["head"]["id"].as_str()).collect()
}

#[test]
fn the_news_of_runs_is_what_waits_and_what_ended_since() {
    let notes = Notes::new();
    let waits = |workspace, id, since, kind| {
        let mut entry = run(workspace, id, RunStatus::Waiting);
        entry.head.since = Some(at(since));
        entry.head.waits_for = Some(RunWait { kind, text: "Waits".into(), question: None, limit: None });
        entry
    };
    let over = |id, status, ended| {
        let mut entry = run("garden", id, status);
        entry.head.ended = Some(at(ended));
        entry
    };
    let mut taken_on = over("taken-on", RunStatus::Lost, "08:50:00");
    taken_on.head.continued_by = Some(RunId("done".into()));
    let mut found = vec![
        waits("garden", "answer", "07:00:00", RunWaitKind::Answer),
        waits("garden", "runner", "06:30:00", RunWaitKind::Runner),
        waits("kitchen", "budget", "06:00:00", RunWaitKind::Budget),
        over("earlier", RunStatus::Failed, "07:59:59"),
        over("edge", RunStatus::Failed, "08:00:00.500"),
        over("done", RunStatus::Done, "08:30:00"),
        over("stopped", RunStatus::Stopped, "08:40:00"),
        run("garden", "lost", RunStatus::Lost),
        run("garden", "going", RunStatus::Running),
        taken_on,
    ];
    notes.change(|entries| std::mem::swap(entries, &mut found));
    let router = router(&notes);
    let since = "2026-12-24T08:00:00Z";
    let told = news(&router, json!({ "since": since }));
    assert_eq!(runs(&told["waiting"]), ["budget", "answer"], "the longest wait first");
    assert_eq!(runs(&told["happened"]), ["stopped", "done", "edge", "lost"], "the newest first");
    let settled: Vec<&Value> = told["happened"].as_array().unwrap().iter().map(|item| &item["settled"]).collect();
    assert_eq!(settled, [true, false, false, false], "a person stopped it");
    assert_eq!((&told["happened"][3]["at"], &told["more"]), (&Value::Null, &json!(false)));

    let cut = news(&router, json!({ "since": since, "limit": 1 }));
    assert_eq!((runs(&cut["happened"]), &cut["more"]), (vec!["stopped"], &json!(true)));
    assert_eq!(runs(&cut["waiting"]).len(), 2, "what waits is not cut");
    let kitchen = news(&router, json!({ "since": since, "workspace": "kitchen" }));
    assert_eq!((runs(&kitchen["waiting"]), runs(&kitchen["happened"])), (vec!["budget"], vec![]));
    let first = news(&router, json!({}));
    assert_eq!((runs(&first["waiting"]).len(), runs(&first["happened"]).len()), (2, 0));
    let next = news(&router, json!({ "since": first["at"] }));
    assert_eq!(runs(&next["happened"]), Vec::<&str>::new(), "nothing since the answer before");

    for refused in [json!({ "workspace": "x" }), json!({ "since": "yesterday" })] {
        let refused = router.call("harness/changes/news", refused).unwrap_err();
        assert_eq!(refused.code, ErrorCode::REQUEST_INVALID);
    }
}

#[test]
fn the_news_of_the_harness_stands_beside_and_outlives_runs_that_cannot_be_read() {
    let notes = Notes::new();
    let own = |note, time, waits| OwnNews {
        at: Some(at(time)),
        workspace: Some(WorkspaceId("garden".into())),
        waits,
        settled: note == 3,
        news: NoteChange { note },
    };
    *notes.news.lock().unwrap() =
        vec![own(1, "06:00:00", true), own(2, "07:00:00", false), own(3, "08:10:00", false), own(4, "08:20:00", false)];
    notes.runs.broken.store(true, Ordering::SeqCst);
    let told = news(&router(&notes), json!({ "since": "2026-12-24T08:00:00Z" }));
    let own = |list: &Value| -> Vec<(u64, bool)> {
        let items = list.as_array().unwrap().iter();
        items.map(|i| (i["what"]["own"]["note"].as_u64().unwrap(), i["settled"].as_bool().unwrap())).collect()
    };
    assert_eq!(own(&told["waiting"]), [(1, false)]);
    assert_eq!(own(&told["happened"]), [(4, false), (3, true)]);
}

/// No agent answers here.
struct NoAgent;

impl AgentMaker for NoAgent {
    fn make(&self, _: Option<&Path>, _: &Link) -> Result<Parts, AgentError> {
        Err(AgentError::NotConfigured("none".into()))
    }

    fn profile(&self, _: Option<&Path>) -> Profile {
        Profile::default()
    }
}

struct Folders;

impl Workspaces for Folders {
    fn path(&self, id: &WorkspaceId) -> Result<PathBuf, WireError> {
        Ok(PathBuf::from(&id.0))
    }

    fn id(&self, stored: &str) -> WorkspaceId {
        WorkspaceId(stored.into())
    }

    fn attach(&self, _: &WorkRef) -> Result<Attached, WireError> {
        Err(WireError::new(ErrorCode::REQUEST_INVALID, "no units"))
    }
}

#[test]
fn a_session_is_told_from_its_start_to_its_end() {
    let notes = Notes::new();
    let ports = Ports {
        clock: Arc::new(SystemClock),
        diff: Arc::new(WholeFiles),
        watched: Arc::new(VisibleFiles::default()),
        hooks: Vec::new(),
    };
    let root = notes.folder.clone();
    let sessions = Sessions::new(&root, Store::at(&root.join(".sessions")), Arc::new(NoAgent), ports);
    let catalog = am_changes_api::register::<NoteParts, _>(Catalog::new());
    let with = Some((sessions.clone(), Arc::new(Folders) as Arc<dyn Workspaces>));
    let router = register(Router::new(&catalog).strict(), Arc::clone(&notes), with);
    let (feed, kitchen) = (live(&router), follow(&router, json!({ "workspace": "kitchen" })));
    next(&kitchen);
    let id = sessions.open(Some(&root.join("garden")), "Roses").unwrap().info.id.0;
    let row = json!({
        "type": "session", "session": id, "workspace": "garden", "state": "idle", "waiting": null, "unread": false
    });
    assert_eq!(next(&feed).0, row);
    sessions.rename(&id, "Tulips").unwrap();
    assert_eq!(next(&feed).0, row);
    // its last turn, as a host that is off by now wrote it
    let turn = [
        json!({ "type": "prompt", "text": "Which roses?" }),
        json!({ "type": "turn_end", "outcome": { "outcome": "done" } }),
    ];
    let line = |(seq, event)| json!({ "kind": "event", "seq": seq, "at": "2026-12-24T08:30:00Z", "event": event });
    let lines: Vec<String> = turn.iter().enumerate().map(|turn| line(turn).to_string()).collect();
    let away = sessions.open(Some(&root.join("garden")), "Away").unwrap().info.id.0;
    std::fs::write(root.join(".sessions").join(&away).join("journal.jsonl"), lines.join("\n") + "\n").unwrap();
    let told = news(&router, json!({ "since": "2026-12-24T08:00:00Z" }));
    let what =
        json!({ "type": "session", "session": away, "title": "Away", "waiting": null, "ended": { "outcome": "done" } });
    let item = json!({ "at": "2026-12-24T08:30:00Z", "workspace": "garden", "settled": true, "what": what });
    assert_eq!(told["happened"], json!([item]));
    let elsewhere = news(&router, json!({ "since": "2026-12-24T08:00:00Z", "workspace": "kitchen" }));
    assert_eq!(elsewhere["happened"], json!([]));
    sessions.delete(&away).unwrap();
    sessions.delete(&id).unwrap();
    let gone = json!({ "type": "session_gone", "session": id, "workspace": "garden" });
    let start = Instant::now();
    while next(&feed).0 != gone {
        assert!(start.elapsed() < WAIT, "the end is not told");
    }
    quiet(&kitchen);
}
