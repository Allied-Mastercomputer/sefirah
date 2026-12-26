//! The methods over runs held in memory.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a failed unwrap is the report")]

use am_remote::host::{Feed, Next, Router};
use am_remote::{Catalog, ErrorCode, Timestamp, WireError};
use am_run_api::{
    Plain, RunCount, RunEntry, RunErrorCode, RunHead, RunId, RunLimit, RunNothing, RunParts, RunStatus, RunStep,
    RunStepView, RunUnit, RunWait, RunWaitKind, RunWay, StepStatus, View,
};
use am_run_serve::{register, Resume, RunHost, Stamp};
use am_session_api::WorkspaceId;
use am_session_proto::Tokens;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(5);

/// Runs by workspace, in no order.
#[derive(Default)]
struct Notes {
    runs: Mutex<Vec<View<Plain>>>,
    moved: AtomicU64,
    reads: AtomicUsize,
    broken: Mutex<bool>,
    asked: Mutex<Vec<Resume>>,
}

fn run(workspace: &str, id: &str, started: &str, status: RunStatus) -> View<Plain> {
    let head = RunHead {
        id: RunId(id.into()),
        title: format!("Write {id}"),
        status,
        started: Timestamp(format!("2026-12-24T{started}:00Z")),
        since: None,
        ended: None,
        tokens: Tokens::default(),
        cost_micros: None,
        step: None,
        waits_for: None,
        note: None,
        can_cancel: status == RunStatus::Running,
        can_resume: false,
        continued_by: None,
    };
    View::<Plain> {
        entry: RunEntry { workspace: WorkspaceId(workspace.into()), head, own: RunNothing {} },
        units: vec![RunUnit { id: "a".into(), title: "A".into(), status: StepStatus::Running }],
        steps: vec![step("1", StepStatus::Running)],
        limits: vec![limit("run", true), limit("month", false)],
        ways: Vec::new(),
        own: RunNothing {},
    }
}

fn step(id: &str, status: StepStatus) -> RunStepView<<Plain as RunParts>::Step> {
    let step = RunStep {
        id: id.into(),
        title: "Write".into(),
        status,
        unit: Some("a".into()),
        model: None,
        started: None,
        ended: None,
        tokens: Tokens::default(),
        cost_micros: None,
        note: None,
    };
    RunStepView { step, own: RunNothing {} }
}

fn limit(id: &str, raisable: bool) -> RunLimit {
    let (cap, used) = (Some(100), Some(100));
    RunLimit { id: id.into(), title: id.into(), counts: RunCount::Steps, cap, used, setting: None, raisable }
}

impl Notes {
    fn with(runs: impl IntoIterator<Item = View<Plain>>) -> Arc<Notes> {
        Arc::new(Notes { runs: Mutex::new(runs.into_iter().collect()), ..Notes::default() })
    }

    /// Changes the runs, and the stamp with them.
    fn change(&self, change: impl FnOnce(&mut Vec<View<Plain>>)) {
        change(&mut self.runs.lock().unwrap());
        self.moved.fetch_add(1, Ordering::SeqCst);
    }

    fn head(&self, id: &RunId, change: impl FnOnce(&mut RunHead)) -> RunHead {
        let mut head = None;
        self.change(|runs| {
            let run = runs.iter_mut().find(|run| run.entry.head.id == *id).unwrap();
            change(&mut run.entry.head);
            head = Some(run.entry.head.clone());
        });
        head.unwrap()
    }
}

impl RunHost for Notes {
    type Parts = Plain;

    fn workspaces(&self) -> Vec<WorkspaceId> {
        vec![WorkspaceId("garden".into()), WorkspaceId("kitchen".into())]
    }

    fn runs(&self, workspace: &WorkspaceId) -> Result<Vec<RunEntry<RunNothing>>, WireError> {
        if !self.workspaces().contains(workspace) {
            return Err(WireError::new(ErrorCode::REQUEST_INVALID, format!("no workspace {}", workspace.0)));
        }
        let runs = self.runs.lock().unwrap();
        Ok(runs.iter().map(|run| run.entry.clone()).filter(|entry| entry.workspace == *workspace).collect())
    }

    fn run(&self, workspace: &WorkspaceId, run: &RunId) -> Result<Option<View<Plain>>, WireError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if *self.broken.lock().unwrap() {
            return Err(WireError::new(ErrorCode::INTERNAL, "the journal cannot be read"));
        }
        let runs = self.runs.lock().unwrap();
        Ok(runs.iter().find(|r| r.entry.workspace == *workspace && r.entry.head.id == *run).cloned())
    }

    fn stamp(&self, _: &WorkspaceId) -> Stamp {
        Stamp::default().mark(self.moved.load(Ordering::SeqCst))
    }

    fn cancel(&self, _: &WorkspaceId, run: &RunId) -> Result<RunHead, WireError> {
        Ok(self.head(run, |head| (head.status, head.can_cancel) = (RunStatus::Stopped, false)))
    }

    fn resume(&self, _: &WorkspaceId, run: &RunId, how: &Resume) -> Result<RunHead, WireError> {
        self.asked.lock().unwrap().push(how.clone());
        Ok(self.head(run, |head| (head.status, head.can_resume) = (RunStatus::Queued, false)))
    }

    fn every(&self) -> Duration {
        Duration::from_millis(5)
    }
}

fn router(notes: &Arc<Notes>) -> Router {
    register(Router::new(&am_run_api::register::<Plain, _>(Catalog::new())).strict(), Arc::clone(notes))
}

fn refused(router: &Router, method: &str, args: Value) -> (ErrorCode, String) {
    let error = router.call(method, args).unwrap_err();
    (error.code, error.message)
}

/// The next item, and its kind.
fn next(feed: &Feed<Value>) -> (String, Value) {
    match feed.next(WAIT) {
        Next::Item(item) => (item["type"].as_str().unwrap().into(), item),
        other => panic!("{other:?}"),
    }
}

fn follow(router: &Router, run: Option<&str>) -> Feed<Value> {
    let mut params = json!({ "workspace": "garden" });
    if let Some(run) = run {
        params["run"] = json!(run);
    }
    router.open("harness/run/follow", params).unwrap().items
}

fn until(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < WAIT, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_list_goes_over_every_workspace_and_its_pages() {
    let notes = Notes::with([
        run("garden", "r1", "08:00", RunStatus::Done),
        run("kitchen", "r2", "09:00", RunStatus::Running),
        run("garden", "r3", "10:00", RunStatus::Running),
        run("garden", "r4", "08:00", RunStatus::Failed),
    ]);
    let router = router(&notes);
    let ids = |args: Value| -> (Vec<String>, Value) {
        let page = router.call("harness/run/list", args).unwrap();
        let items = page["items"].as_array().unwrap().iter();
        (items.map(|i| i["head"]["id"].as_str().unwrap().into()).collect(), page["next"].clone())
    };
    assert_eq!(ids(json!({})), (vec!["r3".into(), "r2".into(), "r1".into(), "r4".into()], Value::Null));
    assert_eq!(ids(json!({ "workspace": "garden", "status": "running" })).0, ["r3"]);
    let (first, cursor) = ids(json!({ "limit": 3 }));
    assert_eq!(first, ["r3", "r2", "r1"]);
    // one that starts between two pages moves nothing
    notes.change(|runs| runs.push(run("kitchen", "r5", "11:00", RunStatus::Running)));
    assert_eq!(ids(json!({ "limit": 3, "cursor": cursor })), (vec!["r4".into()], Value::Null));
    assert_eq!(refused(&router, "harness/run/list", json!({ "cursor": "x" })).0, ErrorCode::REQUEST_INVALID);
    assert_eq!(refused(&router, "harness/run/list", json!({ "workspace": "x" })).0, ErrorCode::REQUEST_INVALID);
}

#[test]
fn a_followed_run_tells_each_change_once_and_its_head_last() {
    let notes = Notes::with([run("garden", "r1", "08:00", RunStatus::Running)]);
    let router = router(&notes);
    let feed = follow(&router, Some("r1"));
    let second = follow(&router, Some("r1"));
    assert_eq!(next(&feed).1["run"]["entry"]["head"]["id"], "r1");
    assert_eq!(next(&second).0, "snapshot");
    notes.change(|runs| {
        let run = &mut runs[0];
        run.steps[0].step.status = StepStatus::Done;
        run.steps.push(step("2", StepStatus::Waiting));
        run.units[0].status = StepStatus::Waiting;
        run.limits[0].used = Some(3);
        run.ways.push(RunWay { id: "on".into(), title: "Go on".into(), about: "Goes on.".into() });
        run.entry.head.status = RunStatus::Waiting;
    });
    for feed in [&feed, &second] {
        let kinds: Vec<String> = (0..6).map(|_| next(feed).0).collect();
        assert_eq!(kinds, ["step", "step", "unit", "limits", "ways", "head"]);
    }
    // a step put between two others cannot be told as a change
    notes.change(|runs| runs[0].steps.insert(1, step("1b", StepStatus::Done)));
    assert_eq!(next(&feed).1["run"]["steps"].as_array().unwrap().len(), 3);
    assert_eq!(feed.next(Duration::from_millis(50)), Next::Idle);
}

#[test]
fn a_run_is_read_only_when_something_moved_and_someone_follows() {
    let notes = Notes::with([run("garden", "r1", "08:00", RunStatus::Waiting)]);
    let router = router(&notes);
    let feed = follow(&router, Some("r1"));
    next(&feed);
    let reads = || notes.reads.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(reads(), 1);
    drop(feed);
    until("the watch ends", || {
        notes.change(|_| {});
        let before = reads();
        std::thread::sleep(Duration::from_millis(40));
        reads() == before
    });
    // and one who comes later begins anew
    assert_eq!(next(&follow(&router, Some("r1"))).0, "snapshot");
}

#[test]
fn the_newest_run_is_followed_into_the_next_one() {
    let notes = Notes::with([]);
    let router = router(&notes);
    let feed = follow(&router, None);
    assert_eq!(next(&feed).1["run"], Value::Null);
    for (id, started) in [("r1", "08:00"), ("r2", "09:00")] {
        notes.change(|runs| runs.push(run("garden", id, started, RunStatus::Running)));
        assert_eq!(next(&feed).1["run"]["entry"]["head"]["id"], id);
    }
    let unknown = router.open("harness/run/follow", json!({ "workspace": "garden", "run": "r9" })).unwrap_err();
    assert_eq!(unknown.code, RunErrorCode::NotFound.code());
}

#[test]
fn a_run_that_cannot_be_read_for_long_ends_the_stream() {
    let notes = Notes::with([run("garden", "r1", "08:00", RunStatus::Running)]);
    let router = router(&notes);
    let feed = follow(&router, Some("r1"));
    next(&feed);
    *notes.broken.lock().unwrap() = true;
    notes.change(|_| {});
    assert!(matches!(feed.next(WAIT), Next::Error(error) if error.code == ErrorCode::INTERNAL));
}

#[test]
fn a_command_is_checked_against_what_the_run_says() {
    let mut stopped = run("garden", "stopped", "08:00", RunStatus::Stopped);
    stopped.entry.head.can_resume = true;
    let way = |id: &str| RunWay { id: id.into(), title: id.into(), about: "Goes on.".into() };
    stopped.ways = vec![way("on"), way("afresh")];
    let mut asks = run("garden", "asks", "08:00", RunStatus::Waiting);
    let (kind, text) = (RunWaitKind::Answer, "Which?".into());
    asks.entry.head.waits_for = Some(RunWait { kind, text, question: Some("q1".into()), limit: None });
    let mut stubborn = run("garden", "stubborn", "08:00", RunStatus::Running);
    stubborn.entry.head.can_cancel = false;
    let works = run("garden", "works", "08:00", RunStatus::Running);
    let notes = Notes::with([stopped, asks, stubborn, works, run("garden", "done", "08:00", RunStatus::Done)]);
    let router = router(&notes);
    let sent = AtomicUsize::new(0);
    let args = |run: &str, more: Value| {
        let id = format!("q-{}", sent.fetch_add(1, Ordering::Relaxed));
        let mut args = json!({ "request_id": id, "workspace": "garden", "run": run });
        args.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        args
    };
    let code = |method: &str, run: &str, more: Value| refused(&router, method, args(run, more)).0;
    let (cancel, resume) = ("harness/run/cancel", "harness/run/resume");
    for (method, run, want) in [
        (cancel, "none", RunErrorCode::NotFound),
        (cancel, "asks", RunErrorCode::Waiting),
        (cancel, "done", RunErrorCode::Over),
        (cancel, "stubborn", RunErrorCode::Refused),
        (resume, "none", RunErrorCode::NotFound),
        (resume, "asks", RunErrorCode::Waiting),
        (resume, "done", RunErrorCode::Over),
        (resume, "works", RunErrorCode::Busy),
    ] {
        assert_eq!(code(method, run, json!({})), want.code(), "{method} {run}");
    }
    let caps = |limit: &str, cap: u64| json!({ "caps": [{ "limit": limit, "cap": cap }] });
    assert_eq!(code(resume, "stopped", caps("run", 100)), RunErrorCode::Refused.code());
    assert_eq!(code(resume, "stopped", caps("month", 200)), RunErrorCode::Refused.code());
    assert_eq!(code(resume, "stopped", caps("none", 200)), ErrorCode::REQUEST_INVALID);
    assert_eq!(code(resume, "stopped", json!({ "way": "none" })), ErrorCode::REQUEST_INVALID);
    assert!(notes.asked.lock().unwrap().is_empty());
    let head = router.call(resume, args("stopped", caps("run", 200))).unwrap();
    assert_eq!((&head["status"], &head["can_resume"]), (&json!("queued"), &json!(false)));
    let asked = notes.asked.lock().unwrap()[0].clone();
    assert_eq!((asked.way.as_deref(), asked.caps[0].cap), (Some("on"), 200));
    assert_eq!(router.call(cancel, args("works", json!({}))).unwrap()["status"], "stopped");
}
