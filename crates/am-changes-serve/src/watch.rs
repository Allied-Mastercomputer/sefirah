//! Who follows, and the looks made for them.

use crate::look::Look;
use crate::ChangeHost;
use am_changes_api::{ChangeItem, ChangeMark, ChangeParts, ChangesFollowParams, HostChange, Item};
use am_remote::host::{Feed, Feeder};
use am_remote::{ErrorCode, WireError};
use am_run_serve::RunHost;
use am_session_api::WorkspaceId;
use am_session_host::views::SessionNotice;
use am_session_proto::SessionId;
use am_session_serve::{waiting, Workspaces};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What was told, and to whom.
struct Told<O> {
    /// Another at every start of the host.
    start: String,
    /// The changes told since then, to anyone or to no one.
    count: u64,
    /// Whether a thread looks at the host.
    watched: bool,
    /// Each with the workspace it is about, when it is about one.
    feeders: Vec<(Option<WorkspaceId>, Feeder<ChangeItem<O>>)>,
}

impl<O: Clone> Told<O> {
    fn item(&self, change: HostChange<O>) -> ChangeItem<O> {
        ChangeItem { mark: ChangeMark(format!("{}-{}", self.start, self.count)), change }
    }

    fn tell(&mut self, change: HostChange<O>) {
        self.count += 1;
        let item = self.item(change);
        let of = item.change.workspace();
        self.feeders.retain(|(only, feeder)| match (only, of) {
            (Some(only), Some(of)) if only != of => !feeder.closed(),
            _ => feeder.send(item.clone()),
        });
    }

    fn join(&mut self, only: Option<WorkspaceId>) -> Feed<ChangeItem<O>> {
        let (feeder, feed) = Feed::start(self.item(HostChange::Ready));
        self.feeders.push((only, feeder));
        feed
    }
}

/// The host watched for all who follow it.
pub(crate) struct Watch<H: ChangeHost> {
    host: Arc<H>,
    /// Taken before `told` where both are.
    look: Mutex<Look<H>>,
    told: Arc<Mutex<Told<<H::Parts as ChangeParts>::Own>>>,
}

impl<H: ChangeHost> Watch<H> {
    pub(crate) fn new(host: Arc<H>) -> Watch<H> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos());
        let told = Told { start: format!("{now:x}"), count: 0, watched: false, feeders: Vec::new() };
        Watch { host, look: Mutex::new(Look::new()), told: Arc::new(Mutex::new(told)) }
    }

    /// Tells the changes of sessions as they come, until the sessions or the watch are gone.
    pub(crate) fn hear(&self, notices: Receiver<SessionNotice>, workspaces: Arc<dyn Workspaces>) {
        let told = Arc::downgrade(&self.told);
        std::thread::spawn(move || {
            for notice in notices {
                let Some(told) = told.upgrade() else { return };
                let session = SessionId(notice.id);
                let workspace = notice.workspace.as_deref().map(|stored| workspaces.id(stored));
                let (state, unread) = (notice.state, notice.unread);
                lock(&told).tell(if notice.gone {
                    HostChange::SessionGone { session, workspace }
                } else {
                    HostChange::Session { session, workspace, state, waiting: notice.waiting.map(waiting), unread }
                });
            }
        });
    }

    pub(crate) fn follow(self: &Arc<Self>, p: ChangesFollowParams) -> Result<Feed<Item<H::Parts>>, WireError> {
        let only = p.workspace;
        if let Some(of) = only.as_ref().filter(|of| !self.host.runs().workspaces().contains(of)) {
            return Err(WireError::new(ErrorCode::REQUEST_INVALID, format!("no workspace {}", of.0)));
        }
        if let Some(feed) = self.join_watched(only.as_ref()) {
            return Ok(feed);
        }
        let mut look = lock(&self.look);
        // another may have come first while this one waited
        if let Some(feed) = self.join_watched(only.as_ref()) {
            return Ok(feed);
        }
        let missed = look.look(&self.host);
        let mut told = lock(&self.told);
        for change in missed {
            told.tell(change);
        }
        told.watched = true;
        let feed = told.join(only);
        drop((told, look));
        let watch = Arc::clone(self);
        std::thread::spawn(move || watch.keep());
        Ok(feed)
    }

    /// One more who follows, when the host is watched already.
    fn join_watched(&self, only: Option<&WorkspaceId>) -> Option<Feed<Item<H::Parts>>> {
        let mut told = lock(&self.told);
        told.watched.then(|| told.join(only.cloned()))
    }

    /// Looks at the host until no one follows.
    fn keep(&self) {
        loop {
            std::thread::sleep(self.host.every());
            {
                let mut told = lock(&self.told);
                told.feeders.retain(|(_, feeder)| !feeder.closed());
                if told.feeders.is_empty() {
                    told.watched = false;
                    return;
                }
            }
            let found = lock(&self.look).look(&self.host);
            let mut told = lock(&self.told);
            for change in found {
                told.tell(change);
            }
        }
    }
}
