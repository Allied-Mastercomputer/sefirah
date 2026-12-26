//! Serves the runs of a small harness that writes notes, to try the methods and the screens on them: `cargo run -p
//! am-run-serve --example runs -- <folder> [address] [assets]`. No model is called: a run takes a step every second and
//! stops at its limit, until it is given a higher one. The folder holds the server's key; the runs are kept in memory.

use am_remote::{host::Router, Catalog, Timestamp, WireError};
use am_remote_server::{register, Config, Server};
use am_run_api::{
    Plain, RunCount, RunEntry, RunErrorCode, RunHead, RunId, RunLimit, RunNothing, RunStatus, RunStep, RunStepView,
    RunUnit, RunWait, RunWaitKind, RunWay, StepStatus, View,
};
use am_run_serve::{Resume, RunHost, Stamp};
use am_session_api::WorkspaceId;
use am_session_proto::Tokens;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// What each unit goes through.
const STEPS: [&str; 2] = ["Write", "Check"];
const UNITS: [&str; 4] = ["Roses", "Tulips", "Pruning", "Compost"];
/// What a step costs, and the limit a run starts with, in millionths.
const COST: u64 = 250_000;
const CAP: u64 = 1_000_000;

/// One run: how many of its steps are done, and how it stands.
struct Notes {
    held: Mutex<Held>,
}

struct Held {
    done: usize,
    cap: u64,
    status: RunStatus,
    moved: u64,
}

fn moment(minute: usize) -> Timestamp {
    Timestamp(format!("2026-12-24T09:{minute:02}:00Z"))
}

impl Held {
    fn total() -> usize {
        STEPS.len() * UNITS.len()
    }

    fn used(&self) -> u64 {
        COST * self.done as u64
    }

    fn turn(&mut self) {
        self.status = match self.status {
            RunStatus::Queued => RunStatus::Running,
            RunStatus::Running if self.used() >= self.cap => RunStatus::Waiting,
            RunStatus::Running => {
                self.done += 1;
                if self.done == Held::total() {
                    RunStatus::Done
                } else {
                    RunStatus::Running
                }
            }
            _ => return,
        };
        self.moved += 1;
    }

    fn step_status(&self, at: usize) -> StepStatus {
        match self.status {
            _ if at < self.done => StepStatus::Done,
            _ if at > self.done => StepStatus::Pending,
            RunStatus::Running => StepStatus::Running,
            RunStatus::Waiting => StepStatus::Waiting,
            _ => StepStatus::Pending,
        }
    }

    fn view(&self, workspace: &WorkspaceId) -> View<Plain> {
        let waits = self.status == RunStatus::Waiting;
        let goes_on = matches!(self.status, RunStatus::Waiting | RunStatus::Stopped);
        let step = |at: usize| {
            let (unit, status) = (at / STEPS.len(), self.step_status(at));
            let done = status == StepStatus::Done;
            let step = RunStep {
                id: format!("{}-{}", unit + 1, STEPS[at % STEPS.len()].to_lowercase()),
                title: STEPS[at % STEPS.len()].into(),
                status,
                unit: Some(UNITS[unit].to_lowercase()),
                model: (status != StepStatus::Pending).then(|| "none".into()),
                started: (status != StepStatus::Pending).then(|| moment(at)),
                ended: done.then(|| moment(at + 1)),
                tokens: Tokens::default(),
                cost_micros: done.then_some(COST),
                note: done.then(|| "done".into()),
            };
            RunStepView { step, own: RunNothing {} }
        };
        let steps: Vec<_> = (0..Held::total()).map(step).collect();
        let unit = |(at, title): (usize, &&str)| {
            let own = &steps[at * STEPS.len()..(at + 1) * STEPS.len()];
            let done = own.iter().filter(|s| s.step.status == StepStatus::Done).count();
            let now = own.iter().map(|s| s.step.status).find(|s| *s != StepStatus::Done);
            let status = match now {
                None => StepStatus::Done,
                Some(StepStatus::Pending) if done > 0 => StepStatus::Running,
                Some(status) => status,
            };
            RunUnit { id: title.to_lowercase(), title: (*title).into(), status }
        };
        let wait = waits.then(|| RunWait {
            kind: RunWaitKind::Budget,
            text: "The limit of this run is reached".into(),
            question: None,
            limit: Some("run".into()),
        });
        let head = RunHead {
            id: RunId("run-1".into()),
            title: format!("Write {} notes", UNITS.len()),
            status: self.status,
            started: moment(0),
            since: Some(moment(self.done)),
            ended: self.status.ended().then(|| moment(self.done)),
            tokens: Tokens::default(),
            cost_micros: Some(self.used()),
            step: steps.get(self.done).filter(|_| !self.status.ended()).map(|s| s.step.id.clone()),
            waits_for: wait,
            note: (self.status == RunStatus::Done).then(|| format!("{} notes written", UNITS.len())),
            can_cancel: matches!(self.status, RunStatus::Queued | RunStatus::Running),
            can_resume: goes_on,
            continued_by: None,
        };
        let way = RunWay {
            id: "go-on".into(),
            title: "Go on".into(),
            about: "Starts at the step the run stopped before.".into(),
        };
        View::<Plain> {
            entry: RunEntry { workspace: workspace.clone(), head, own: RunNothing {} },
            units: UNITS.iter().enumerate().map(unit).collect(),
            steps,
            limits: vec![RunLimit {
                id: "run".into(),
                title: "This run".into(),
                counts: RunCount::MoneyMicros,
                cap: Some(self.cap),
                used: Some(self.used()),
                setting: None,
                raisable: true,
            }],
            ways: if goes_on { vec![way] } else { Vec::new() },
            own: RunNothing {},
        }
    }
}

impl Notes {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts the run into `status`, when it is in one of `from`.
    fn put(&self, from: &[RunStatus], status: RunStatus, workspace: &WorkspaceId) -> Result<RunHead, WireError> {
        let mut held = self.held();
        if !from.contains(&held.status) {
            return Err(RunErrorCode::Refused.error("the run moved on meanwhile"));
        }
        held.status = status;
        held.moved += 1;
        Ok(held.view(workspace).entry.head)
    }
}

impl RunHost for Notes {
    type Parts = Plain;

    fn workspaces(&self) -> Vec<WorkspaceId> {
        vec![WorkspaceId("garden".into())]
    }

    fn runs(&self, workspace: &WorkspaceId) -> Result<Vec<RunEntry<RunNothing>>, WireError> {
        Ok(vec![self.held().view(workspace).entry])
    }

    fn run(&self, workspace: &WorkspaceId, run: &RunId) -> Result<Option<View<Plain>>, WireError> {
        Ok((run.0 == "run-1").then(|| self.held().view(workspace)))
    }

    fn stamp(&self, _: &WorkspaceId) -> Stamp {
        Stamp::default().mark(self.held().moved)
    }

    fn cancel(&self, workspace: &WorkspaceId, _: &RunId) -> Result<RunHead, WireError> {
        self.put(&[RunStatus::Queued, RunStatus::Running], RunStatus::Stopped, workspace)
    }

    fn resume(&self, workspace: &WorkspaceId, _: &RunId, how: &Resume) -> Result<RunHead, WireError> {
        if let Some(cap) = how.caps.first() {
            self.held().cap = cap.cap;
        }
        self.put(&[RunStatus::Waiting, RunStatus::Stopped], RunStatus::Queued, workspace)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let folder = PathBuf::from(args.next().ok_or("name a folder for the server's key")?);
    let catalog = am_run_api::register::<Plain, _>(am_system_api::register(Catalog::new()));
    let version = env!("CARGO_PKG_VERSION");
    let config = Config {
        addr: args.next().unwrap_or_else(|| "127.0.0.1:0".into()).parse()?,
        assets: args.next().map(PathBuf::from),
        key_file: folder.join("key"),
        title: "Runs".into(),
        version: version.into(),
    };
    std::fs::create_dir_all(&folder)?;
    let held = Held { done: 0, cap: CAP, status: RunStatus::Queued, moved: 0 };
    let notes = Arc::new(Notes { held: Mutex::new(held) });
    let clock = Arc::clone(&notes);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        clock.held().turn();
    });
    let router = am_run_serve::register(register(Router::new(&catalog), "notes", version), notes);
    let server = Server::start(config, Arc::new(router), &catalog)?;
    println!("sign the browser in: {}", server.connect_url());
    server.wait()?;
    Ok(())
}
