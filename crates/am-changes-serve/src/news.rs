//! The news for a client that was away, read from the runs and the sessions as they are kept.

use crate::ChangeHost;
use am_changes_api::{ChangeParts, News, NewsItem, NewsParams, NewsWhat};
use am_remote::{ErrorCode, Timestamp, WireError};
use am_run_api::{RunHead, RunStatus, RunWaitKind};
use am_run_serve::RunHost;
use am_session_api::WorkspaceId;
use am_session_host::store::rfc3339;
use am_session_host::views::{SessionNews, SessionNewsKind};
use am_session_host::Sessions;
use am_session_proto::SessionId;
use am_session_serve::{waiting, Workspaces};
use std::cmp::Reverse;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// The most of what happened that is told, and how much without a word.
const MOST: u32 = 200;
const USUAL: u32 = 100;

/// A piece of news of the harness's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnNews<N> {
    /// Since when it waits, or when it happened (UTC); none when that was not recorded.
    pub at: Option<Timestamp>,
    /// Where; none when it belongs to no workspace.
    pub workspace: Option<WorkspaceId>,
    /// Whether it waits for the person now. What waits is told however old it is.
    pub waits: bool,
    /// Whether the person has dealt with it already.
    pub settled: bool,
    pub news: N,
}

type Item<H> = NewsItem<<<H as ChangeHost>::Parts as ChangeParts>::News>;

/// A moment to the second, so that one written with fractions compares with one without.
fn second(at: &str) -> &str {
    at.get(..19).unwrap_or(at)
}

/// Whether `at` is written as the host writes a moment: `2026-12-24T08:51:00Z`, with or without a fraction.
fn is_moment(at: &str) -> bool {
    let shape = b"0000-00-00T00:00:00";
    let fits = |(byte, like): (u8, &u8)| if *like == b'0' { byte.is_ascii_digit() } else { byte == *like };
    at.len() > shape.len() && at.ends_with('Z') && at.bytes().zip(shape).all(fits)
}

fn invalid(message: String) -> WireError {
    WireError::new(ErrorCode::REQUEST_INVALID, message)
}

/// What is told so far: what waits, and what happened since.
struct Told<N> {
    since: Option<Timestamp>,
    waiting: Vec<NewsItem<N>>,
    happened: Vec<NewsItem<N>>,
}

impl<N> Told<N> {
    /// Whether `at` is not before the moment asked for.
    fn recent(&self, at: &Timestamp) -> bool {
        self.since.as_ref().is_some_and(|since| second(&at.0) >= second(&since.0))
    }

    /// A run waits when a person can make it go on. One that another took on is told as that one; one that is over at no
    /// known moment is told when it started since.
    fn run(&mut self, workspace: &WorkspaceId, head: RunHead) {
        let kind = head.waits_for.as_ref().map(|wait| wait.kind);
        let waits = head.status == RunStatus::Waiting
            && matches!(kind, Some(RunWaitKind::Answer | RunWaitKind::Budget | RunWaitKind::Check));
        let over = head.status.ended().then(|| head.ended.clone().or_else(|| head.since.clone()));
        let recent = over.as_ref().is_some_and(|at| self.recent(at.as_ref().unwrap_or(&head.started)));
        if head.continued_by.is_some() || !(waits || recent) {
            return;
        }
        let (at, settled) = (over.unwrap_or_else(|| head.since.clone()), head.status == RunStatus::Stopped);
        let to = if waits { &mut self.waiting } else { &mut self.happened };
        to.push(NewsItem {
            at,
            workspace: Some(workspace.clone()),
            settled,
            what: NewsWhat::Run { head: Box::new(head) },
        });
    }

    fn session(&mut self, news: SessionNews, workspace: Option<WorkspaceId>) {
        let (waits, ended) = match news.what {
            SessionNewsKind::Waits(what) => (Some(waiting(what)), None),
            SessionNewsKind::Ended(outcome) => (None, Some(outcome)),
        };
        let to = if waits.is_some() { &mut self.waiting } else { &mut self.happened };
        to.push(NewsItem {
            at: Some(Timestamp(news.at)),
            workspace,
            settled: news.settled,
            what: NewsWhat::Session { session: SessionId(news.id), title: news.title, waiting: waits, ended },
        });
    }

    fn own(&mut self, own: OwnNews<N>) {
        let recent = own.at.as_ref().is_some_and(|at| self.recent(at));
        let item = NewsItem {
            at: own.at,
            workspace: own.workspace,
            settled: own.settled && !own.waits,
            what: NewsWhat::Own { own: own.news },
        };
        if own.waits {
            self.waiting.push(item);
        } else if recent {
            self.happened.push(item);
        }
    }
}

pub(crate) fn news<H: ChangeHost>(
    host: &H,
    sessions: Option<&(Sessions, Arc<dyn Workspaces>)>,
    p: NewsParams,
) -> Result<News<<H::Parts as ChangeParts>::News>, WireError> {
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_secs());
    let at = Timestamp(rfc3339(i64::try_from(at).unwrap_or(i64::MAX)));
    if let Some(since) = p.since.as_ref().filter(|since| !is_moment(&since.0)) {
        return Err(invalid(format!("{} is no moment of this host's", since.0)));
    }
    let served = host.runs().workspaces();
    if let Some(of) = p.workspace.as_ref().filter(|of| !served.contains(of)) {
        return Err(invalid(format!("no workspace {}", of.0)));
    }
    let only = p.workspace.as_ref();
    let mut told = Told { since: p.since, waiting: Vec::new(), happened: Vec::new() };
    for workspace in served.iter().filter(|workspace| only.is_none_or(|only| only == *workspace)) {
        // runs that cannot be read hide no other news; their own list tells what is wrong with them
        for run in host.runs().runs(workspace).unwrap_or_default() {
            told.run(workspace, run.head);
        }
    }
    if let Some((sessions, workspaces)) = sessions {
        for news in sessions.news(told.since.as_ref().map(|since| since.0.as_str())) {
            let workspace = news.workspace.as_deref().map(|stored| workspaces.id(stored));
            if only.is_none() || workspace.is_none() || workspace.as_ref() == only {
                told.session(news, workspace);
            }
        }
    }
    for own in host.news(told.since.as_ref(), only) {
        told.own(own);
    }
    Ok(sorted::<H>(at, told.waiting, told.happened, p.limit))
}

/// The longest wait first, the newest that happened first and cut at `limit`; what has no moment comes last.
fn sorted<H: ChangeHost>(
    at: Timestamp,
    mut waiting: Vec<Item<H>>,
    mut happened: Vec<Item<H>>,
    limit: Option<u32>,
) -> News<<H::Parts as ChangeParts>::News> {
    waiting.sort_by_cached_key(|item| (item.at.is_none(), item.at.as_ref().map(|at| at.0.clone())));
    happened.sort_by_cached_key(|item| Reverse(item.at.as_ref().map(|at| at.0.clone())));
    let limit = limit.unwrap_or(USUAL).clamp(1, MOST) as usize;
    let more = happened.len() > limit;
    happened.truncate(limit);
    News { at, waiting, happened, more }
}

#[cfg(test)]
mod tests {
    use super::{is_moment, second};

    #[test]
    fn moments_are_utc_and_compare_by_the_second() {
        assert!(is_moment("2026-12-24T08:51:00Z") && is_moment("2026-12-24T08:51:00.250Z"));
        for other in ["", "yesterday", "2026-12-24", "2026-12-24T08:51:00", "2026-12-24T08:51:00+07:00"] {
            assert!(!is_moment(other), "{other}");
        }
        assert_eq!(second("2026-12-24T08:51:00.250Z"), second("2026-12-24T08:51:00Z"));
    }
}
