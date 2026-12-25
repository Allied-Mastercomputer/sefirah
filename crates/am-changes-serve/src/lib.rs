//! The `harness/changes/follow` stream of a harness API (`am-changes-api`): what changed on the host, so that a client reads
//! again only that. [`register`] adds its handler to a host router. Runs, sessions, settings and projects are watched here;
//! what only the harness has, and where its settings are, comes through the [`ChangeHost`] port.
//!
//! One look at a time serves all who follow, and there is none while no one does. What was seen last is kept, so whoever
//! comes back learns from the mark of the first item whether anything changed meanwhile.

mod look;
mod watch;

pub use am_run_serve::Stamp;

use am_changes_api::{ChangeParts, FollowChanges};
use am_host_util::Registry;
use am_remote::host::Router;
use am_run_serve::RunHost;
use am_session_api::WorkspaceId;
use am_session_host::Sessions;
use am_session_serve::Workspaces;
use std::sync::Arc;
use std::time::Duration;

/// A change of the harness's own, and the workspace it belongs to, if it belongs to one.
pub type OwnChange<P> = (Option<WorkspaceId>, <P as ChangeParts>::Own);

/// What the harness tells the changes stream.
pub trait ChangeHost: Send + Sync + 'static {
    /// The harness's own changes.
    type Parts: ChangeParts;
    /// Its runs, as the run methods serve them.
    type Runs: RunHost;
    /// What [`ChangeHost::own`] keeps from one look to the next.
    type Seen: Default + Send + 'static;

    /// Its runs. Their workspaces are the ones watched, asked for at every look.
    fn runs(&self) -> &Self::Runs;

    /// The registry of projects.
    fn registry(&self) -> Registry;

    /// The files the settings of `workspace` come from (those of every workspace without one), models and routes included.
    fn settings(&self, workspace: Option<&WorkspaceId>) -> Stamp;

    /// What of the harness's own changed since the last look, compared with what `seen` kept of it. The first look finds
    /// `seen` empty, and what it returns is not told. A part that is costly to look at may be passed over at some looks, with
    /// the time of its last one kept in `seen`: its change is told at the look that finds it.
    fn own(&self, seen: &mut Self::Seen) -> Vec<OwnChange<Self::Parts>>;

    /// How often the host is looked at while someone follows.
    fn every(&self) -> Duration {
        Duration::from_secs(1)
    }
}

/// `router` with `harness/changes/follow` served over `host`, and the changes of `sessions` with it, for a harness that has a
/// chat: the sessions and the port their methods are served with.
///
/// # Panics
/// The router's catalog does not list the stream, or a handler already serves it.
#[must_use]
pub fn register<H: ChangeHost>(
    router: Router,
    host: Arc<H>,
    sessions: Option<(Sessions, Arc<dyn Workspaces>)>,
) -> Router {
    let watch = Arc::new(watch::Watch::new(host));
    if let Some((sessions, workspaces)) = sessions {
        watch.hear(sessions.notices(), workspaces);
    }
    router.feed::<FollowChanges<H::Parts>>(move |params, _| watch.follow(params))
}
