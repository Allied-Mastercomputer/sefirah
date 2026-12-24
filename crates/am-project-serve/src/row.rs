//! A registry entry as the methods show it.

use crate::{gated, internal, ProjectHost, Served};
use am_host_util::{read_id, Civil, Entry, ProjectId};
use am_project_api::{ProjectErrorCode, ProjectId as WireId, ProjectRow};
use am_remote::{Timestamp, WireError};

/// The id a client sent; one that is no id is a project nobody knows.
pub(crate) fn id(sent: &WireId) -> Result<ProjectId, WireError> {
    ProjectId::parse(&sent.0).ok_or_else(|| unknown(sent))
}

fn unknown(sent: &WireId) -> WireError {
    ProjectErrorCode::NotFound.error(format!("no project {}", sent.0))
}

/// The entry of the project a client named.
pub(crate) fn entry(s: &Served, sent: &WireId) -> Result<(ProjectId, Entry), WireError> {
    let id = id(sent)?;
    let entry = s.host.registry().get(&id).map_err(internal)?.ok_or_else(|| unknown(sent))?;
    Ok((id, entry))
}

/// Whether the folder of `entry` is gone or holds another project now. A relative path (an older registry) names no
/// folder.
pub(crate) fn missing(host: &dyn ProjectHost, id: &ProjectId, entry: &Entry) -> bool {
    !entry.path.is_absolute() || read_id(&entry.path, host.marker().state_dir).ok().flatten().as_ref() != Some(id)
}

pub(crate) fn row(host: &dyn ProjectHost, id: &ProjectId, entry: Entry) -> ProjectRow {
    let missing = missing(host, id, &entry);
    let (skipped, problem) = if missing {
        (0, None)
    } else {
        match gated::read(host, &entry.path) {
            Ok(_) if entry.trusted => (0, None),
            Ok(gated) => (u32::try_from(gated.settings.len()).unwrap_or(u32::MAX), None),
            Err(e) => (0, Some(e.message)),
        }
    };
    ProjectRow {
        id: WireId(id.to_string()),
        name: entry.name,
        path: entry.path.display().to_string(),
        opened: Timestamp(format!("{}+00:00", Civil::utc(entry.opened).iso())),
        pinned: entry.pinned,
        archived: entry.archived,
        missing,
        trusted: entry.trusted,
        skipped,
        problem,
    }
}

/// The project a client named, as it is now.
pub(crate) fn current(s: &Served, sent: &WireId) -> Result<ProjectRow, WireError> {
    let (id, entry) = entry(s, sent)?;
    Ok(row(s.host.as_ref(), &id, entry))
}
