//! `harness/system/logs`: the logs a harness names, followed as they grow.

use am_daemon::{Tail, Told};
use am_remote::host::{Feed, Router};
use am_remote::{ErrorCode, WireError};
use am_session_api::WorkspaceId;
use am_system_api::{FollowLog, LogItem, LogKind, LogParams, LOG_ITEM_BYTES, LOG_LINE_BYTES, LOG_MOST, LOG_USUAL};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Where the logs of a harness are.
pub trait LogHost: Send + Sync + 'static {
    /// The logs it has.
    type Log: LogKind;

    /// The file of `log`, which may not be there yet. `workspace` is the one a client named, if it named one; a log that is
    /// not of a workspace passes over it.
    fn file(&self, log: &Self::Log, workspace: Option<&WorkspaceId>) -> Result<PathBuf, LogRefusal>;

    /// How often a followed log is looked at.
    fn every(&self) -> Duration {
        Duration::from_millis(500)
    }
}

/// Why a log cannot be followed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LogRefusal {
    #[error("each workspace has a log of its own: name one")]
    NeedsWorkspace,
    #[error("no workspace {}", .0 .0)]
    NoWorkspace(WorkspaceId),
    /// The harness cannot tell where the log is.
    #[error("{0}")]
    Failed(String),
}

impl From<LogRefusal> for WireError {
    fn from(why: LogRefusal) -> WireError {
        let code = match why {
            LogRefusal::NeedsWorkspace | LogRefusal::NoWorkspace(_) => ErrorCode::REQUEST_INVALID,
            LogRefusal::Failed(_) => ErrorCode::INTERNAL,
        };
        WireError::new(code, why.to_string())
    }
}

/// `router` with `harness/system/logs` served over the logs of `host`. A log is read only while someone follows it.
///
/// # Panics
/// The router's catalog does not list the stream, or a handler already serves it.
#[must_use]
pub fn register_logs<H: LogHost>(router: Router, host: Arc<H>) -> Router {
    router.feed::<FollowLog<H::Log>>(move |params, _| follow(&*host, &params))
}

fn follow<H: LogHost>(host: &H, p: &LogParams<H::Log>) -> Result<Feed<LogItem>, WireError> {
    let file = host.file(&p.log, p.workspace.as_ref())?;
    let count = p.lines.unwrap_or(LOG_USUAL).min(LOG_MOST) as usize;
    let mut tail = Tail::new(file, LOG_ITEM_BYTES, LOG_LINE_BYTES);
    let last = tail.last(count);
    let (feeder, feed) = Feed::start(LogItem::Snapshot { lines: last.lines, more: last.more });
    let every = host.every();
    std::thread::spawn(move || loop {
        std::thread::sleep(every);
        if feeder.closed() {
            return;
        }
        while let Some(told) = tail.next(count) {
            let item = match told {
                Told::Added(lines) => LogItem::Lines { lines },
                Told::Again(last) => LogItem::Snapshot { lines: last.lines, more: last.more },
            };
            if !feeder.send(item) {
                return;
            }
        }
    });
    Ok(feed)
}
