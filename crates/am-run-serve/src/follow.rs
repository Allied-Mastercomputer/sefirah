//! Following a run: one look at a time for all who follow the same one, and only when something may have moved.

use crate::changes::changes;
use crate::{read, RunHost, Stamp};
use am_remote::host::{Feed, Feeder};
use am_remote::WireError;
use am_run_api::{Item, RunFollowItem, RunFollowParams, RunId, View};
use am_session_api::WorkspaceId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// How many looks in a row may fail before those who follow are told: a file may be half written.
const PATIENCE: u32 = 5;

/// What is followed: a run, or whichever of the workspace started last.
type Key = (String, Option<String>);

/// A followed run and who follows it.
struct Watch<H: RunHost> {
    last: Option<View<H::Parts>>,
    feeders: Vec<Feeder<Item<H::Parts>>>,
}

/// Every followed run.
pub(crate) struct Watches<H: RunHost> {
    host: Arc<H>,
    open: Arc<Mutex<HashMap<Key, Watch<H>>>>,
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn snapshot<H: RunHost>(run: Option<&View<H::Parts>>) -> Item<H::Parts> {
    RunFollowItem::Snapshot { run: run.cloned().map(Box::new) }
}

/// The run `run`, or the newest one; none when the workspace has none.
fn look<H: RunHost>(
    host: &H,
    workspace: &WorkspaceId,
    run: Option<&RunId>,
) -> Result<Option<View<H::Parts>>, WireError> {
    match run {
        Some(run) => host.run(workspace, run),
        None => host.newest(workspace)?.map_or(Ok(None), |newest| host.run(workspace, &newest)),
    }
}

impl<H: RunHost> Watches<H> {
    pub(crate) fn new(host: Arc<H>) -> Watches<H> {
        Watches { host, open: Arc::new(Mutex::new(HashMap::new())) }
    }

    pub(crate) fn follow(&self, p: RunFollowParams) -> Result<Feed<Item<H::Parts>>, WireError> {
        let key = (p.workspace.0.clone(), p.run.as_ref().map(|run| run.0.clone()));
        if let Some(watch) = lock(&self.open).get_mut(&key) {
            return Ok(join(watch));
        }
        // the stamp is taken first: what moves during the look is seen at the next one
        let stamp = self.host.stamp(&p.workspace);
        let now = match &p.run {
            Some(run) => Some(read(self.host.as_ref(), &p.workspace, run)?),
            None => look(self.host.as_ref(), &p.workspace, None)?,
        };
        let mut open = lock(&self.open);
        let mut first = false;
        let watch = open.entry(key.clone()).or_insert_with(|| {
            first = true;
            Watch { last: now, feeders: Vec::new() }
        });
        let feed = join(watch);
        drop(open);
        if first {
            let (host, open) = (Arc::clone(&self.host), Arc::clone(&self.open));
            std::thread::spawn(move || keep(host.as_ref(), &open, &key, &p, stamp));
        }
        Ok(feed)
    }
}

/// One more who follows `watch`, from where it stands.
fn join<H: RunHost>(watch: &mut Watch<H>) -> Feed<Item<H::Parts>> {
    let (feeder, feed) = Feed::start(snapshot::<H>(watch.last.as_ref()));
    watch.feeders.push(feeder);
    feed
}

/// Looks at what `key` names until no one follows it.
fn keep<H: RunHost>(host: &H, open: &Mutex<HashMap<Key, Watch<H>>>, key: &Key, p: &RunFollowParams, mut stamp: Stamp) {
    let mut failed = 0;
    loop {
        std::thread::sleep(host.every());
        {
            let mut open = lock(open);
            let Some(watch) = open.get_mut(key) else { return };
            watch.feeders.retain(|feeder| !feeder.closed());
            if watch.feeders.is_empty() {
                open.remove(key);
                return;
            }
        }
        let seen = host.stamp(&p.workspace);
        if seen == stamp {
            continue;
        }
        match look(host, &p.workspace, p.run.as_ref()) {
            Ok(now) => {
                (stamp, failed) = (seen, 0);
                let mut open = lock(open);
                let Some(watch) = open.get_mut(key) else { return };
                let items = changes::<H::Parts>(watch.last.as_ref(), now.as_ref());
                watch.feeders.retain(|feeder| items.iter().all(|item| feeder.send(item.clone())));
                watch.last = now;
            }
            Err(error) => {
                failed += 1;
                if failed == PATIENCE {
                    let gone = lock(open).remove(key);
                    gone.into_iter().flat_map(|watch| watch.feeders).for_each(|feeder| feeder.fail(error.clone()));
                    return;
                }
            }
        }
    }
}
