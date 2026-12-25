//! The list: the runs of one workspace or of all, the ones started last first, a page at a time.

#![allow(clippy::needless_pass_by_value, reason = "every handler has the shape the router calls: params by value")]

use crate::{invalid, RunHost};
use am_remote::{Cursor, Page, WireError};
use am_run_api::{RunEntry, RunListParams, RunParts};
use std::cmp::Reverse;

/// The most runs of a page, and how many without a word.
const MOST: u32 = 200;
const USUAL: u32 = 50;

/// A run's place in the list: its start, then its workspace and id for two that started together. A page goes on after the
/// place of the last run of the one before, so a run that starts meanwhile moves nothing.
type Place = (Reverse<String>, String, String);

fn place<R>(entry: &RunEntry<R>) -> Place {
    (Reverse(entry.head.started.0.clone()), entry.workspace.0.clone(), entry.head.id.0.clone())
}

pub(crate) fn list<H: RunHost>(
    host: &H,
    p: RunListParams,
) -> Result<Page<RunEntry<<H::Parts as RunParts>::Row>>, WireError> {
    let after = p.page.cursor.map(|cursor| read(&cursor)).transpose()?;
    let limit = p.page.limit.unwrap_or(USUAL).clamp(1, MOST) as usize;
    let mut found = Vec::new();
    for workspace in p.workspace.map_or_else(|| host.workspaces(), |one| vec![one]) {
        found.extend(host.runs(&workspace)?);
    }
    found.retain(|entry| {
        p.status.is_none_or(|status| entry.head.status == status)
            && after.as_ref().is_none_or(|after| place(entry) > *after)
    });
    found.sort_by_cached_key(place);
    let more = found.len() > limit;
    found.truncate(limit);
    let next = found
        .last()
        .filter(|_| more)
        .map(place)
        .map(|(Reverse(started), workspace, run)| Cursor(serde_json::json!([started, workspace, run]).to_string()));
    Ok(Page { items: found, next })
}

fn read(cursor: &Cursor) -> Result<Place, WireError> {
    let (started, workspace, run) =
        serde_json::from_str(&cursor.0).map_err(|_| invalid(format!("no page starts at {}", cursor.0)))?;
    Ok((Reverse(started), workspace, run))
}
