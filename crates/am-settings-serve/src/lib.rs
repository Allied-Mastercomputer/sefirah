//! The `harness/settings/*` methods of a harness API (`am-settings-api`): the settings a harness declares, read from its
//! own files and written back into them. [`register`] adds a handler for every method to a host router. What only the
//! harness knows (its files, the settings a person may change, whether its configuration holds) comes through the
//! [`SettingsHost`] port. The harness keeps reading its settings itself; a value here is the one its merge gives: the last
//! layer that sets the key, else the default.

mod change;
mod declare;
mod read;
mod shape;

pub use declare::{choice, declared, Group, Layer, Setting};

use am_host_util::FileEdits;
use am_remote::host::Router;
use am_remote::{ErrorCode, WireError};
use am_session_api::WorkspaceId;
use am_settings_api::SettingsErrorCode;
use std::sync::Arc;

/// What the harness tells the settings methods.
pub trait SettingsHost: Send + Sync {
    /// The layers of `workspace` (the harness's own without one), lowest first, as its own runs read them;
    /// `request/invalid` when there is no such workspace.
    ///
    /// # Errors
    /// The workspace is not known, or its settings are in a form that cannot be shown.
    fn layers(&self, workspace: Option<&WorkspaceId>) -> Result<Vec<Layer>, WireError>;

    /// The settings a person may see and change here, in the groups and the order to show them. [`declared`] checks them.
    fn groups(&self, workspace: Option<&WorkspaceId>) -> Vec<Group>;

    /// The values built into the harness, by the same keys as its files.
    fn defaults(&self, workspace: Option<&WorkspaceId>) -> toml::Table;

    /// What is wrong with the whole configuration of `workspace`, a line each, as its own runs would find it; with
    /// `replaced`, as if the file of that layer held that text. It reads files only, and is called while the file of the
    /// layer is locked.
    fn problems(&self, workspace: Option<&WorkspaceId>, replaced: Option<(&Layer, &str)>) -> Vec<String>;

    /// The lock its settings files are changed under: the same one for every group of methods that writes them, and for
    /// the harness's own writes.
    fn edits(&self) -> FileEdits;

    /// Called after a layer of `workspace` was written, for the harness to reload and tell its clients.
    fn changed(&self, workspace: Option<&WorkspaceId>) {
        let _ = workspace;
    }
}

/// `router` with every `harness/settings/*` method served over `host`.
///
/// # Panics
/// The router's catalog does not list a settings method, or a handler already serves one.
#[must_use]
#[allow(clippy::needless_pass_by_value, reason = "the harness hands its host over, as to the other groups")]
pub fn register(router: Router, host: Arc<dyn SettingsHost>) -> Router {
    change::register(read::register(router, &host), &host)
}

/// A handler over `host` for a method whose function is `f`.
pub(crate) fn with<P: 'static, R: 'static>(
    host: &Arc<dyn SettingsHost>,
    f: fn(&dyn SettingsHost, P) -> Result<R, WireError>,
) -> impl Fn(P) -> Result<R, WireError> + Send + Sync + 'static {
    let host = Arc::clone(host);
    move |params| f(host.as_ref(), params)
}

pub(crate) fn refused(message: impl Into<String>) -> WireError {
    SettingsErrorCode::Refused.error(message)
}

pub(crate) fn invalid(message: impl Into<String>) -> WireError {
    WireError::new(ErrorCode::REQUEST_INVALID, message)
}
