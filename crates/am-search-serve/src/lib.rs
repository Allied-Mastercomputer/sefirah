//! The `harness/search/query` method of a harness API (`am-search-api`): what a workspace holds, found by name.
//! [`register`] adds its handler to a host router. What there is to find and how it is ranked comes through the
//! [`SearchHost`] port; the limit, the kinds asked for and the exact name first are here. [`Names`] is a matcher for the
//! lists a harness has no ranking of its own for.
//!
//! A person types while this is asked, and a query that was given up still runs to its end: a host answers from lists it
//! keeps between calls, not from files it reads at each.

mod names;

use am_remote::host::Router;
use am_remote::{ErrorCode, WireError};
use am_search_api::{Query, SearchFound, SearchGroup, SearchHit, SearchKind, SearchParams, SEARCH_MOST, SEARCH_USUAL};
use am_session_api::{WorkRef, WorkspaceId};
use std::sync::Arc;

pub use names::{Names, Rank};

/// What is searched for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask<K> {
    /// Where.
    pub workspace: WorkspaceId,
    /// What the person typed, with no space around it; empty for what the harness offers first.
    pub query: String,
    /// The most hits of a kind that are of use: one more than the client gets, which tells that there are more.
    pub limit: usize,
    kinds: Option<Vec<K>>,
}

impl<K: PartialEq> Ask<K> {
    /// Whether hits of `kind` are asked for: a host leaves out the work for the others.
    pub fn wants(&self, kind: &K) -> bool {
        self.kinds.as_ref().is_none_or(|kinds| kinds.contains(kind))
    }
}

/// One thing the harness found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Which one of its kind, within the workspace.
    pub key: String,
    /// Its name, with no word of the screen.
    pub label: String,
    /// Where it stands, when that helps to tell it from another.
    pub place: Option<String>,
    /// Its day as `YYYY-MM-DD`, when a person knows it by one.
    pub date: Option<String>,
}

impl Hit {
    /// A hit with its name alone.
    #[must_use]
    pub fn new(key: impl Into<String>, label: impl Into<String>) -> Hit {
        Hit { key: key.into(), label: label.into(), place: None, date: None }
    }
}

/// What a harness found: each kind with its hits.
pub type Found<K> = Vec<(K, Vec<Hit>)>;

/// What the harness tells the search.
pub trait SearchHost: Send + Sync + 'static {
    /// The kinds of things it finds.
    type Kind: SearchKind;

    /// What it finds for `ask`: each kind once, in the order they are shown, with its best hits first. A hit whose key is
    /// the query itself is among them whatever the ranking says; it is moved to the front here. A kind without a hit may be
    /// left out or be empty.
    ///
    /// # Errors
    /// `request/invalid` when there is no such workspace; what it holds cannot be read.
    fn search(&self, ask: &Ask<Self::Kind>) -> Result<Found<Self::Kind>, WireError>;
}

/// `router` with `harness/search/query` served over `host`.
///
/// # Panics
/// The router's catalog does not list the method, or a handler already serves it.
#[must_use]
pub fn register<H: SearchHost>(router: Router, host: Arc<H>) -> Router {
    router.on::<Query<H::Kind>>(move |params| search(host.as_ref(), params))
}

fn search<H: SearchHost>(host: &H, p: SearchParams<H::Kind>) -> Result<SearchFound<H::Kind>, WireError> {
    let limit = p.limit.unwrap_or(SEARCH_USUAL).clamp(1, SEARCH_MOST) as usize;
    let ask = Ask {
        workspace: p.workspace,
        query: p.query.trim().to_owned(),
        limit: limit.saturating_add(1),
        kinds: p.kinds,
    };
    let names = Names::new(&ask.query);
    let mut groups = Vec::new();
    for (kind, mut hits) in host.search(&ask)? {
        if hits.is_empty() || !ask.wants(&kind) {
            continue;
        }
        if !ask.query.is_empty() {
            hits.sort_by_key(|hit| names.rank([&hit.key, &hit.label]) != Some(Rank::Exact));
        }
        let more = hits.len() > limit;
        hits.truncate(limit);
        let word = kind
            .word()
            .ok_or_else(|| WireError::new(ErrorCode::INTERNAL, "a kind of hit is not written as one word"))?;
        let hits = hits.into_iter().map(|hit| told(&word, &ask.workspace, hit)).collect();
        groups.push(SearchGroup { kind, hits, more });
    }
    Ok(SearchFound { groups })
}

fn told(kind: &str, workspace: &WorkspaceId, hit: Hit) -> SearchHit {
    let unit = WorkRef { kind: kind.to_owned(), workspace: workspace.clone(), key: hit.key, label: hit.label };
    SearchHit { unit, place: hit.place, date: hit.date }
}
