//! The `harness/model/*` methods of a harness API (`am-model-api`): where model work runs, read from the harness's own
//! settings files and written back into them. [`register`] adds a handler for every method to a host router. What only
//! the harness knows (its files, the kinds of work it routes, the drivers it links) comes through the [`ModelConfig`]
//! port. The harness keeps reading its settings itself, with the same crate (`am-routing`), so both see one thing.

mod map;
mod probe;
mod read;
mod scope;
mod write;

use am_backend_proto::{DriverError, DriverInfo, Env, InstanceId, ModelCall, Settings};
use am_backend_router::Registry;
use am_host_util::FileEdits;
use am_model_api::ModelAlias;
use am_remote::host::Router;
use am_remote::WireError;
use am_routing::{Choice, Section, Step};
use am_session_api::WorkspaceId;
use std::path::PathBuf;
use std::sync::Arc;

/// One layer of the settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    /// Its name, as the harness's own explain view says it.
    pub id: String,
    /// Its name for people.
    pub title: String,
    /// Where its values are.
    pub source: Source,
    /// Something to know about it; for a layer that cannot be written, why.
    pub note: Option<String>,
    /// Whether the settings that need trust are read from it.
    pub trusted: bool,
}

/// Where the values of a layer are.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// In a file, which may not exist yet; its routing keys are read and the rest is left alone.
    File {
        /// The file.
        path: PathBuf,
        /// The methods here may write it.
        writable: bool,
    },
    /// Not in a file the methods here can write: the harness's defaults, its environment, or older keys it still reads.
    Fixed(Box<Section>),
}

impl Layer {
    /// A layer the person can change here, kept in the file at `path`.
    #[must_use]
    pub fn file(id: impl Into<String>, title: impl Into<String>, path: impl Into<PathBuf>) -> Layer {
        let source = Source::File { path: path.into(), writable: true };
        Layer { id: id.into(), title: title.into(), source, note: None, trusted: true }
    }

    /// A layer that is only read, with `note` saying what it is.
    #[must_use]
    pub fn fixed(id: impl Into<String>, title: impl Into<String>, section: Section, note: impl Into<String>) -> Layer {
        let source = Source::Fixed(Box::new(section));
        Layer { id: id.into(), title: title.into(), source, note: Some(note.into()), trusted: true }
    }

    /// The same, only read, for the reason `why`.
    #[must_use]
    pub fn read_only(mut self, why: impl Into<String>) -> Layer {
        if let Source::File { writable, .. } = &mut self.source {
            *writable = false;
        }
        self.note = Some(why.into());
        self
    }

    /// The same from a project nobody trusted yet: the settings that need trust are skipped.
    #[must_use]
    pub fn untrusted(mut self, note: impl Into<String>) -> Layer {
        self.trusted = false;
        self.note = Some(note.into());
        self
    }
}

/// What the harness tells the model settings methods.
pub trait ModelConfig: Send + Sync {
    /// The layers of `workspace` (the harness's own without one), lowest first, as its own runs read them;
    /// `request/invalid` when there is no such workspace.
    fn layers(&self, workspace: Option<&WorkspaceId>) -> Result<Vec<Layer>, WireError>;

    /// Every kind of work the harness routes, for people.
    fn aliases(&self) -> Vec<ModelAlias>;

    /// The step table its runs resolve against. A step the harness runs on a default of its own when nothing routes it is
    /// marked so (`Step::runs_unrouted`), or it is told as off.
    fn steps(&self) -> Vec<Step>;

    /// The drivers its steps run on.
    fn registry(&self) -> Registry;

    /// The kinds of runner a chat can go through, besides or as well as the drivers; none by default.
    fn chat_kinds(&self) -> Vec<DriverInfo> {
        Vec::new()
    }

    /// The variables and programs its runs see.
    fn env(&self) -> Env;

    /// What picks the profile of the harness's own runs besides the settings: a flag, a variable. Nothing by default.
    fn choice(&self) -> Choice {
        Choice::default()
    }

    /// A folder for the helper files of a test call.
    fn scratch(&self) -> PathBuf;

    /// The client of a runner whose kind has no driver, for a test call; an error says why it cannot be made. None by
    /// default, and then such a runner cannot be tested.
    fn client(
        &self,
        kind: &str,
        id: &InstanceId,
        settings: &Settings,
    ) -> Option<Result<Arc<dyn ModelCall>, DriverError>> {
        let _ = (kind, id, settings);
        None
    }

    /// The lock its settings files are changed under: the same one for every group of methods that writes them, and for
    /// the harness's own writes.
    fn edits(&self) -> FileEdits;

    /// Called after a layer of `workspace` was written, for the harness to reload and tell its clients.
    fn changed(&self, workspace: Option<&WorkspaceId>) {
        let _ = workspace;
    }
}

/// What every handler reads.
pub(crate) struct Served {
    pub(crate) config: Arc<dyn ModelConfig>,
}

/// `router` with every `harness/model/*` method served over `config`.
///
/// # Panics
/// The router's catalog does not list a model settings method, or a handler already serves one.
#[must_use]
pub fn register(router: Router, config: Arc<dyn ModelConfig>) -> Router {
    let served = Arc::new(Served { config });
    write::register(read::register(router, &served), &served)
}

/// A handler over `served` for a method whose function is `f`.
pub(crate) fn with<P: 'static, R: 'static>(
    served: &Arc<Served>,
    f: fn(&Served, P) -> Result<R, WireError>,
) -> impl Fn(P) -> Result<R, WireError> + Send + Sync + 'static {
    let served = Arc::clone(served);
    move |params| f(&served, params)
}
