//! The `harness/run/*` methods of a harness API (`am-run-api`): the runs of a harness listed, read, followed as they go,
//! stopped and resumed. [`register`] adds a handler for every method to a host router. What only the harness knows (its
//! runs, how to stop one and make it go on) comes through the [`RunHost`] port; paging, what changed since the last look
//! and the checks before a command are here.

mod changes;
mod command;
mod follow;
mod list;
mod stamp;

pub use stamp::Stamp;

use am_remote::host::Router;
use am_remote::{ErrorCode, WireError};
use am_run_api::{
    CancelRun, FollowRun, GetRun, ListRuns, ResumeRun, RunCap, RunEntry, RunErrorCode, RunGetParams, RunHead, RunId,
    RunParts, View,
};
use am_session_api::WorkspaceId;
use std::sync::Arc;
use std::time::Duration;

/// How a run goes on, checked against what the run offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resume {
    /// The way, one of the run's; none when it names none.
    pub way: Option<String>,
    /// Higher limits for this run only, each of a limit of the run that can be raised and above what is used.
    pub caps: Vec<RunCap>,
}

/// What the harness tells the run methods. Moments are told with one offset (UTC), so that they compare as text.
pub trait RunHost: Send + Sync + 'static {
    /// The harness's own parts of a run.
    type Parts: RunParts;

    /// Every workspace whose runs a list without one shows.
    fn workspaces(&self) -> Vec<WorkspaceId>;

    /// The runs of `workspace`.
    ///
    /// # Errors
    /// `request/invalid` when there is no such workspace; its runs cannot be read.
    fn runs(&self, workspace: &WorkspaceId) -> Result<Vec<RunEntry<<Self::Parts as RunParts>::Row>>, WireError>;

    /// The run `run` of `workspace`, whole; none when there is none of that id.
    ///
    /// # Errors
    /// `request/invalid` when there is no such workspace; the run cannot be read.
    fn run(&self, workspace: &WorkspaceId, run: &RunId) -> Result<Option<View<Self::Parts>>, WireError>;

    /// The run of `workspace` that started last.
    ///
    /// # Errors
    /// As [`RunHost::runs`].
    fn newest(&self, workspace: &WorkspaceId) -> Result<Option<RunId>, WireError> {
        let runs = self.runs(workspace)?;
        Ok(runs.into_iter().max_by(|a, b| a.head.started.0.cmp(&b.head.started.0)).map(|entry| entry.head.id))
    }

    /// What changes whenever a run of `workspace` may have moved, told without reading the runs: a followed run is read
    /// again only then.
    fn stamp(&self, workspace: &WorkspaceId) -> Stamp;

    /// Stops `run`, whose head said it can be; the head as it is then.
    ///
    /// # Errors
    /// The run moved on meanwhile (an error of the group), or it would not stop.
    fn cancel(&self, workspace: &WorkspaceId, run: &RunId) -> Result<RunHead, WireError>;

    /// Makes `run`, whose head said it can, go on as `how` says; the head as it is then. It does not wait for the run.
    ///
    /// # Errors
    /// The run moved on meanwhile (an error of the group), or it cannot go on now.
    fn resume(&self, workspace: &WorkspaceId, run: &RunId, how: &Resume) -> Result<RunHead, WireError>;

    /// How often a followed run is looked at.
    fn every(&self) -> Duration {
        Duration::from_secs(1)
    }
}

/// `router` with every `harness/run/*` method served over `host`.
///
/// # Panics
/// The router's catalog does not list a run method, or a handler already serves one.
#[must_use]
#[allow(clippy::needless_pass_by_value, reason = "the harness hands its host over, as to the other groups")]
pub fn register<H: RunHost>(router: Router, host: Arc<H>) -> Router {
    let watches = follow::Watches::new(Arc::clone(&host));
    router
        .on::<ListRuns<H::Parts>>(with(&host, list::list))
        .on::<GetRun<H::Parts>>(with(&host, get))
        .feed::<FollowRun<H::Parts>>(move |params, _| watches.follow(params))
        .on::<CancelRun<H::Parts>>(with(&host, command::cancel))
        .on::<ResumeRun<H::Parts>>(with(&host, command::resume))
}

/// A handler over `host` for a method whose function is `f`.
fn with<H: RunHost, P: 'static, R: 'static>(
    host: &Arc<H>,
    f: fn(&H, P) -> Result<R, WireError>,
) -> impl Fn(P) -> Result<R, WireError> + Send + Sync + 'static {
    let host = Arc::clone(host);
    move |params| f(&host, params)
}

#[allow(clippy::needless_pass_by_value, reason = "every handler has the shape the router calls: params by value")]
fn get<H: RunHost>(host: &H, p: RunGetParams) -> Result<View<H::Parts>, WireError> {
    read(host, &p.workspace, &p.run)
}

/// The run, or the refusal that there is none.
fn read<H: RunHost>(host: &H, workspace: &WorkspaceId, run: &RunId) -> Result<View<H::Parts>, WireError> {
    let found = host.run(workspace, run)?;
    found.ok_or_else(|| RunErrorCode::NotFound.error(format!("no run {} in {}", run.0, workspace.0)))
}

fn invalid(message: impl Into<String>) -> WireError {
    WireError::new(ErrorCode::REQUEST_INVALID, message)
}
