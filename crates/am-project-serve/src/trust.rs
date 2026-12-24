//! The review of what a project starts, and trust given and taken back.

#![allow(
    clippy::needless_pass_by_value,
    reason = "every handler has the shape the router calls: params by value, a result that may fail"
)]

use crate::gated::{self, Gated};
use crate::manage::mark;
use crate::{row, with, Served};
use am_host_util::{Entry, ProjectId};
use am_project_api::{
    ProjectErrorCode, ProjectId as WireId, ProjectRow, ProjectTrustParams, ProjectTrustReview,
    ProjectTrustReviewParams, ProjectUntrustParams, ReviewTrust, TrustProject, UntrustProject,
};
use am_remote::host::Router;
use am_remote::WireError;
use std::sync::Arc;

pub(crate) fn register(router: Router, served: &Arc<Served>) -> Router {
    router
        .on::<ReviewTrust>(with(served, review))
        .on::<TrustProject>(with(served, trust))
        .on::<UntrustProject>(with(served, untrust))
}

/// The project a client named with its settings read, which needs its folder.
fn read(s: &Served, project: &WireId) -> Result<(ProjectId, Entry, Gated), WireError> {
    let (id, entry) = row::entry(s, project)?;
    if row::missing(s.host.as_ref(), &id, &entry) {
        let message = format!("{} no longer holds the project {}", entry.path.display(), entry.name);
        return Err(ProjectErrorCode::Missing.error(message));
    }
    let gated = gated::read(s.host.as_ref(), &entry.path)?;
    Ok((id, entry, gated))
}

fn review(s: &Served, p: ProjectTrustReviewParams) -> Result<ProjectTrustReview, WireError> {
    let (id, entry, gated) = read(s, &p.project)?;
    let project = row::row(s.host.as_ref(), &id, entry);
    Ok(ProjectTrustReview { project, settings: gated.settings, revision: gated.revision })
}

fn trust(s: &Served, p: ProjectTrustParams) -> Result<ProjectRow, WireError> {
    let _one = s.write();
    let (_, entry, gated) = read(s, &p.project)?;
    if gated.revision != p.revision {
        let message = format!("the settings of {} changed since they were reviewed", entry.name);
        return Err(ProjectErrorCode::Stale.error(message));
    }
    mark(s, &p.project, |registry, id| registry.trust(id, true))
}

fn untrust(s: &Served, p: ProjectUntrustParams) -> Result<ProjectRow, WireError> {
    let _one = s.write();
    mark(s, &p.project, |registry, id| registry.trust(id, false))
}
