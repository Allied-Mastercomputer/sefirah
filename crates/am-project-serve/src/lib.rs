//! The `harness/project/*` methods of a harness API (`am-project-api`): the projects of this machine, over the
//! harness's own registry (`am-host-util`). [`register`] adds a handler for every method to a host router. What only
//! the harness knows (its project file, its layers, which settings start a program) comes through the [`ProjectHost`]
//! port. The harness asks `Registry::trusted` when it reads a project's settings, so both see one answer.

mod gated;
mod manage;
mod open;
mod row;
mod trust;

use am_host_util::{Clock as _, Marker, ProjectId, Registry, SystemClock};
use am_remote::host::Router;
use am_remote::{ErrorCode, WireError};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// One settings file that comes with a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectLayer {
    /// Its name for people.
    pub title: String,
    /// The file, which may not exist.
    pub path: PathBuf,
}

/// What the harness tells the project methods.
pub trait ProjectHost: Send + Sync {
    /// The harness's registry of projects. A folder the harness serves without an entry there is not in the list and is
    /// never trusted.
    fn registry(&self) -> Registry;

    /// The file that makes a folder a project, and the project's state folder; the registry is opened with the same one.
    fn marker(&self) -> Marker<'_>;

    /// The TOML settings files that come with the project in `folder`, lowest layer first: every one a copied or cloned
    /// folder could bring along, a file of this machine in the project's state folder and the files of the units inside
    /// it included.
    fn layers(&self, folder: &Path) -> Vec<ProjectLayer>;

    /// The settings read only from a trusted project, as dotted patterns (`runners.*.executable`): the same list the
    /// harness skips by when it reads the settings.
    fn gated(&self) -> Vec<String>;

    /// What the harness does while it skips the setting `key`, one sentence for people.
    fn skipped(&self, key: &str) -> String;

    /// The paths in the settings of `folder` that lead out of it, one line each; none by default.
    fn outside(&self, folder: &Path) -> Vec<String> {
        let _ = folder;
        Vec::new()
    }

    /// Now, in Unix seconds.
    fn now(&self) -> i64 {
        SystemClock.now()
    }

    /// Called after the registry's entry of a project changed or left, for the harness to tell its clients and to drop
    /// what it keeps of the old trust.
    fn changed(&self, project: &ProjectId) {
        let _ = project;
    }
}

/// What every handler reads.
pub(crate) struct Served {
    pub(crate) host: Arc<dyn ProjectHost>,
    writing: Mutex<()>,
}

impl Served {
    /// One write at a time, so that what a write checks still holds when it is made.
    pub(crate) fn write(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `router` with every `harness/project/*` method served over `host`.
///
/// # Panics
/// The router's catalog does not list a project method, or a handler already serves one.
#[must_use]
pub fn register(router: Router, host: Arc<dyn ProjectHost>) -> Router {
    let served = Arc::new(Served { host, writing: Mutex::new(()) });
    trust::register(manage::register(open::register(router, &served), &served), &served)
}

/// A handler over `served` for a method whose function is `f`.
pub(crate) fn with<P: 'static, R: 'static>(
    served: &Arc<Served>,
    f: fn(&Served, P) -> Result<R, WireError>,
) -> impl Fn(P) -> Result<R, WireError> + Send + Sync + 'static {
    let served = Arc::clone(served);
    move |params| f(&served, params)
}

pub(crate) fn internal(error: impl std::fmt::Display) -> WireError {
    WireError::new(ErrorCode::INTERNAL, error.to_string())
}

pub(crate) fn invalid(message: impl Into<String>) -> WireError {
    WireError::new(ErrorCode::REQUEST_INVALID, message)
}
