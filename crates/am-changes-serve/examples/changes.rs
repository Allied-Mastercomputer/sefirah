//! Serves the changes and the news of a small harness, to try them and the pages that show them: `cargo run -p am-changes-serve
//! --example changes -- <folder> [address] [assets]`. Its one run takes a step every three seconds and starts anew when it
//! is done. Everything else changes from outside: edit `<folder>/settings.toml` or `<folder>/garden.toml` for the settings,
//! `<folder>/projects.toml` for the projects, `<folder>/note.md` for the harness's own. The folder holds the server's key.

use am_changes_api::ChangeParts;
use am_changes_serve::{ChangeHost, OwnChange, OwnNews, Stamp};
use am_host_util::Registry;
use am_remote::{host::Router, Catalog, ErrorCode, Timestamp, WireError};
use am_remote_server::{register, Config, Server};
use am_run_api::{Plain, RunEntry, RunHead, RunId, RunNothing, RunStatus, View};
use am_run_serve::{Resume, RunHost};
use am_session_api::WorkspaceId;
use am_session_host::store::rfc3339;
use am_session_proto::Tokens;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use ts_rs::TS;

/// How many steps a run has.
const STEPS: u64 = 4;

/// A change of what only this harness has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
enum NoteChange {
    /// The note was written.
    Note {
        /// Its file.
        file: String,
    },
}

/// News of what only this harness has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
enum NoteNews {
    /// The note was written while the client was away.
    Written {
        /// Its file.
        file: String,
    },
}

struct NoteParts;

impl ChangeParts for NoteParts {
    type Own = NoteChange;
    type News = NoteNews;

    fn own() -> Option<NoteChange> {
        Some(NoteChange::Note { file: "note.md".into() })
    }

    fn news() -> Option<NoteNews> {
        Some(NoteNews::Written { file: "note.md".into() })
    }
}

/// The runs: one after the other, by how many steps were taken in all.
struct NoteRuns {
    steps: AtomicU64,
}

struct Notes {
    runs: NoteRuns,
    folder: PathBuf,
}

fn garden() -> WorkspaceId {
    WorkspaceId("garden".into())
}

impl RunHost for NoteRuns {
    type Parts = Plain;

    fn workspaces(&self) -> Vec<WorkspaceId> {
        vec![garden()]
    }

    fn runs(&self, _: &WorkspaceId) -> Result<Vec<RunEntry<RunNothing>>, WireError> {
        let steps = self.steps.load(Ordering::Relaxed);
        let (run, step) = (steps / (STEPS + 1) + 1, steps % (STEPS + 1));
        let done = step == STEPS;
        let moment = |n: u64| Timestamp(format!("2026-12-24T{:02}:{:02}:00Z", n / 60 % 24, n % 60));
        let head = RunHead {
            id: RunId(format!("run-{run}")),
            title: format!("Write {STEPS} notes"),
            status: if done { RunStatus::Done } else { RunStatus::Running },
            started: moment(run * (STEPS + 1)),
            since: done.then(|| moment(steps + STEPS + 1)),
            ended: done.then(|| moment(steps + STEPS + 1)),
            tokens: Tokens::default(),
            cost_micros: None,
            step: (!done).then(|| format!("note-{}", step + 1)),
            waits_for: None,
            note: done.then(|| format!("{STEPS} notes written")),
            can_cancel: false,
            can_resume: false,
            continued_by: None,
        };
        Ok(vec![RunEntry { workspace: garden(), head, own: RunNothing {} }])
    }

    fn run(&self, _: &WorkspaceId, _: &RunId) -> Result<Option<View<Plain>>, WireError> {
        Ok(None)
    }

    fn stamp(&self, _: &WorkspaceId) -> Stamp {
        Stamp::default().mark(self.steps.load(Ordering::Relaxed))
    }

    fn cancel(&self, _: &WorkspaceId, _: &RunId) -> Result<RunHead, WireError> {
        Err(WireError::new(ErrorCode::METHOD_UNAVAILABLE, "the example serves the changes alone"))
    }

    fn resume(&self, _: &WorkspaceId, _: &RunId, _: &Resume) -> Result<RunHead, WireError> {
        Err(WireError::new(ErrorCode::METHOD_UNAVAILABLE, "the example serves the changes alone"))
    }
}

impl ChangeHost for Notes {
    type Parts = NoteParts;
    type Runs = NoteRuns;
    type Seen = Stamp;

    fn runs(&self) -> &NoteRuns {
        &self.runs
    }

    fn registry(&self) -> Registry {
        Registry::open(&self.folder, ".notes")
    }

    fn settings(&self, workspace: Option<&WorkspaceId>) -> Stamp {
        let stamp = Stamp::default().file(&self.folder.join("settings.toml"));
        match workspace {
            Some(workspace) => stamp.file(&self.folder.join(format!("{}.toml", workspace.0))),
            None => stamp,
        }
    }

    fn own(&self, seen: &mut Stamp) -> Vec<OwnChange<NoteParts>> {
        let file = "note.md";
        let now = Stamp::default().file(&self.folder.join(file));
        let moved = *seen != now;
        *seen = now;
        moved.then(|| (Some(garden()), NoteChange::Note { file: file.into() })).into_iter().collect()
    }

    fn news(&self, _: Option<&Timestamp>, _: Option<&WorkspaceId>) -> Vec<OwnNews<NoteNews>> {
        let file = "note.md";
        let written = std::fs::metadata(self.folder.join(file)).and_then(|file| file.modified()).ok();
        let at = written.and_then(|at| at.duration_since(UNIX_EPOCH).ok()).map(|at| at.as_secs());
        let at = at.and_then(|at| i64::try_from(at).ok()).map(|at| Timestamp(rfc3339(at)));
        let news = NoteNews::Written { file: file.into() };
        at.map(|at| OwnNews { at: Some(at), workspace: Some(garden()), waits: false, settled: false, news })
            .into_iter()
            .collect()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let folder = PathBuf::from(args.next().ok_or("name a folder for the server's key and the files to change")?);
    let catalog = am_changes_api::register::<NoteParts, _>(am_system_api::register(Catalog::new()));
    let version = env!("CARGO_PKG_VERSION");
    let config = Config {
        addr: args.next().unwrap_or_else(|| "127.0.0.1:0".into()).parse()?,
        assets: args.next().map(PathBuf::from),
        key_file: folder.join("key"),
        title: "Changes".into(),
        version: version.into(),
    };
    std::fs::create_dir_all(&folder)?;
    let notes = Arc::new(Notes { runs: NoteRuns { steps: AtomicU64::new(0) }, folder });
    let clock = Arc::clone(&notes);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(3));
        clock.runs.steps.fetch_add(1, Ordering::Relaxed);
    });
    let router = am_changes_serve::register(register(Router::new(&catalog), "notes", version), notes, None);
    let server = Server::start(config, Arc::new(router), &catalog)?;
    println!("sign the browser in: {}", server.connect_url());
    server.wait()?;
    Ok(())
}
