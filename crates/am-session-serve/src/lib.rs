//! The `harness/session/*` methods of a harness API (`am-session-api`), served by the session host (`am-session-host`):
//! [`register`] adds a handler for every session method and the `harness/session/follow` stream to a host router. What
//! only the harness knows (where a workspace is, how to read a unit a prompt points at, which backend serves a model)
//! comes through the [`Workspaces`] port.

mod handlers;
mod map;

use am_remote::host::Router;
use am_remote::WireError;
use am_session_api::{WorkRef, WorkspaceId};
use am_session_host::views::Attached;
use am_session_host::Sessions;
use std::path::PathBuf;
use std::sync::Arc;

pub use map::{error, waiting};

/// What the harness tells the session methods about its workspaces.
pub trait Workspaces: Send + Sync {
    /// The folder of workspace `id`; `request/invalid` when the harness has none of that name.
    fn path(&self, id: &WorkspaceId) -> Result<PathBuf, WireError>;

    /// The id of a workspace as the session host stores it (relative to the host's root when inside it).
    fn id(&self, stored: &str) -> WorkspaceId;

    /// The text of the unit `unit` points at, read now, with the label the model sees it under and the unit as its
    /// source; `request/invalid` for a kind or key the harness does not know.
    fn attach(&self, unit: &WorkRef) -> Result<Attached, WireError>;

    /// The backend that serves `model` and a line about it, for the model picker; none known by default.
    fn model(&self, model: &str) -> (String, Option<String>) {
        let _ = model;
        (String::new(), None)
    }
}

/// What every handler reads: the sessions and the harness's port.
pub(crate) struct Served {
    pub(crate) sessions: Sessions,
    pub(crate) workspaces: Arc<dyn Workspaces>,
}

/// `router` with every `harness/session/*` method and the `harness/session/follow` stream served by `sessions`.
///
/// # Panics
/// The router's catalog does not list a session method, or a handler already serves one.
#[must_use]
pub fn register(router: Router, sessions: Sessions, workspaces: Arc<dyn Workspaces>) -> Router {
    handlers::register(router, &Arc::new(Served { sessions, workspaces }))
}
