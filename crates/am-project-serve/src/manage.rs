//! The list, its marks, and projects taken off it.

#![allow(
    clippy::needless_pass_by_value,
    reason = "every handler has the shape the router calls: params by value, a result that may fail"
)]

use crate::{internal, invalid, row, with, Served};
use am_host_util::{ProjectId, Registry, RegistryError};
use am_project_api::{
    ArchiveProject, ForgetMissingProjects, ForgetProject, ListProjects, PinProject, ProjectArchiveParams,
    ProjectForgetMissingParams, ProjectForgetParams, ProjectId as WireId, ProjectPinParams, ProjectRow,
    ProjectsForgotten,
};
use am_remote::host::Router;
use am_remote::{Cursor, Page, PageRequest, WireError};
use std::sync::Arc;

/// The items of a page when the client does not say, and the most it can ask for.
const PAGE: u32 = 50;
const MAX_PAGE: u32 = 200;

pub(crate) fn register(router: Router, served: &Arc<Served>) -> Router {
    router
        .on::<ListProjects>(with(served, list))
        .on::<PinProject>(with(served, pin))
        .on::<ArchiveProject>(with(served, archive))
        .on::<ForgetProject>(with(served, forget))
        .on::<ForgetMissingProjects>(with(served, forget_missing))
}

/// The cursor is the place of the page's first project. Only the projects of the page have their settings read.
fn list(s: &Served, p: PageRequest) -> Result<Page<ProjectRow>, WireError> {
    let from = match &p.cursor {
        Some(cursor) => cursor.0.parse().map_err(|_| invalid(format!("no page starts at {}", cursor.0)))?,
        None => 0_usize,
    };
    let limit = p.limit.unwrap_or(PAGE).clamp(1, MAX_PAGE) as usize;
    let all = s.host.registry().list().map_err(internal)?;
    let next = (all.len().saturating_sub(from) > limit).then(|| Cursor((from + limit).to_string()));
    let rows = all.into_iter().skip(from).take(limit);
    Ok(Page { items: rows.map(|(id, entry)| row::row(s.host.as_ref(), &id, entry)).collect(), next })
}

/// Makes `change` on the entry of a project, which answers whether the registry knows it; the project as it is then.
pub(crate) fn mark(
    s: &Served,
    project: &WireId,
    change: impl FnOnce(&Registry, &ProjectId) -> Result<bool, RegistryError>,
) -> Result<ProjectRow, WireError> {
    let id = row::id(project)?;
    if change(&s.host.registry(), &id).map_err(internal)? {
        s.host.changed(&id);
    }
    row::current(s, project)
}

fn pin(s: &Served, p: ProjectPinParams) -> Result<ProjectRow, WireError> {
    let _one = s.write();
    mark(s, &p.project, |registry, id| registry.pin(id, p.pinned))
}

fn archive(s: &Served, p: ProjectArchiveParams) -> Result<ProjectRow, WireError> {
    let _one = s.write();
    mark(s, &p.project, |registry, id| registry.archive(id, p.archived))
}

fn forget(s: &Served, p: ProjectForgetParams) -> Result<ProjectsForgotten, WireError> {
    let _one = s.write();
    let (id, _) = row::entry(s, &p.project)?;
    s.host.registry().forget(&id).map_err(internal)?;
    s.host.changed(&id);
    Ok(ProjectsForgotten { projects: vec![p.project] })
}

fn forget_missing(s: &Served, _: ProjectForgetMissingParams) -> Result<ProjectsForgotten, WireError> {
    let _one = s.write();
    let registry = s.host.registry();
    let mut projects = Vec::new();
    for (id, entry) in registry.list().map_err(internal)? {
        if row::missing(s.host.as_ref(), &id, &entry) && registry.forget(&id).map_err(internal)? {
            s.host.changed(&id);
            projects.push(WireId(id.to_string()));
        }
    }
    Ok(ProjectsForgotten { projects })
}
