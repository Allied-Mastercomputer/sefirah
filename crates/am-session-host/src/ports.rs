//! What a harness supplies the session host: the clock, how a file change is shown, which files of a workspace a
//! call may change, the price of a model, and the hooks run around a call that may write. Each has a plain default,
//! so a harness supplies only what it has.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use am_agent_loop::ToolOutput;
use am_backend_proto::{ToolCall, Usage};
use am_session_proto::{CallId, Change, DiffRow, SessionEvent};

use super::live::{lock, Live};

/// The time now.
pub trait Clock: Send + Sync {
    /// Seconds since the Unix epoch.
    fn now_secs(&self) -> i64;
}

/// The machine's clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_secs(&self) -> i64 {
        let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
    }
}

/// A file change as diff rows.
pub trait Diff: Send + Sync {
    /// The rows that turn `old` into `new` (empty text for a file that did not exist or no longer does).
    fn rows(&self, old: &str, new: &str) -> Vec<DiffRow>;
}

/// Every old line removed and every new line added: the diff of a harness with no line differ.
#[derive(Debug, Clone, Copy, Default)]
pub struct WholeFiles;

impl Diff for WholeFiles {
    fn rows(&self, old: &str, new: &str) -> Vec<DiffRow> {
        let removed = old.lines().map(|l| DiffRow::new(Change::Removed, l));
        removed.chain(new.lines().map(|l| DiffRow::new(Change::Added, l))).collect()
    }
}

/// Which files of a workspace a call that may write is watched for.
pub trait Watched: Send + Sync {
    /// Whether the file at `rel` (relative to the workspace), `len` bytes long, is watched.
    fn watched(&self, rel: &Path, len: u64) -> bool;
}

/// Files outside hidden folders, up to a size.
#[derive(Debug, Clone, Copy)]
pub struct VisibleFiles {
    /// The largest file watched, in bytes.
    pub max: u64,
}

impl Default for VisibleFiles {
    fn default() -> VisibleFiles {
        VisibleFiles { max: 1 << 20 }
    }
}

impl Watched for VisibleFiles {
    fn watched(&self, rel: &Path, len: u64) -> bool {
        len <= self.max && !rel.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
    }
}

/// What a model call cost.
pub trait Pricing: Send + Sync {
    /// The cost of one call on `model` in millionths of the account's currency; none when the model is not priced.
    fn micros(&self, model: &str, usage: &Usage) -> Option<u64>;
}

/// No model is priced.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPrices;

impl Pricing for NoPrices {
    fn micros(&self, _: &str, _: &Usage) -> Option<u64> {
        None
    }
}

/// What a hook keeps from before a call for after it.
pub type Kept = Box<dyn Any + Send>;

/// Work done around a call that may write (a read-only call runs bare).
pub trait CallHook: Send + Sync {
    /// Before the call runs.
    fn before(&self, _session: &SessionHandle) -> Option<Kept> {
        None
    }

    /// After it ran, with what `before` kept.
    fn after(&self, session: &SessionHandle, call: &ToolCall, out: &ToolOutput, kept: Option<Kept>);
}

/// A hook's hold on its session.
#[derive(Clone)]
pub struct SessionHandle(pub(crate) Arc<Live>);

impl std::fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SessionHandle").field(&self.0.id).finish()
    }
}

impl SessionHandle {
    /// The session's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.0.id
    }

    /// The session's workspace folder, if it has one.
    #[must_use]
    pub fn workspace(&self) -> Option<&Path> {
        self.0.workspace.as_deref()
    }

    /// The session's own folder in the sessions store.
    #[must_use]
    pub fn folder(&self) -> PathBuf {
        self.0.folder()
    }

    /// The seq the next event gets.
    #[must_use]
    pub fn next_seq(&self) -> u64 {
        self.0.next_seq()
    }

    /// Tell `event` to the session's clients.
    pub fn tell(&self, event: SessionEvent) {
        self.0.tell(event);
    }

    /// The session's number of the call the model named `id`.
    #[must_use]
    pub fn call(&self, id: &str) -> CallId {
        lock(&self.0.ids).of(id)
    }

    /// A job a call started: the session counts as busy until [`SessionHandle::job_done`].
    pub fn job_started(&self, job: &str) {
        self.0.job_started(job);
    }

    pub fn job_done(&self, job: &str) {
        self.0.job_done(job);
    }

    /// Whether this process still drives the session.
    #[must_use]
    pub fn writable(&self) -> bool {
        self.0.writable()
    }
}

/// Everything a harness supplies the session host besides its agents.
#[derive(Clone)]
pub struct Ports {
    pub clock: Arc<dyn Clock>,
    pub diff: Arc<dyn Diff>,
    pub watched: Arc<dyn Watched>,
    /// Hooks run around each call that may write, after the host's own (file pre-images and diffs).
    pub hooks: Vec<Arc<dyn CallHook>>,
}

impl Default for Ports {
    fn default() -> Ports {
        Ports {
            clock: Arc::new(SystemClock),
            diff: Arc::new(WholeFiles),
            watched: Arc::new(VisibleFiles::default()),
            hooks: Vec::new(),
        }
    }
}

impl std::fmt::Debug for Ports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ports").field("hooks", &self.hooks.len()).finish_non_exhaustive()
    }
}
