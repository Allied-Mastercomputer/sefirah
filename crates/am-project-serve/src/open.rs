//! Opening a folder, and a copy made a project of its own.

#![allow(
    clippy::needless_pass_by_value,
    reason = "every handler has the shape the router calls: params by value, a result that may fail"
)]

use crate::{internal, invalid, row, with, ProjectHost, Served};
use am_host_util::{ensure_id, locate, new_id, read_id, Located, ProjectError, ProjectId, Seen, Start};
use am_project_api::{
    OpenProject, ProjectErrorCode, ProjectId as WireId, ProjectOpenParams, ProjectOpened, ProjectRekeyParams,
    ProjectRekeyed, RekeyProject,
};
use am_remote::host::Router;
use am_remote::WireError;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) fn register(router: Router, served: &Arc<Served>) -> Router {
    router.on::<OpenProject>(with(served, open)).on::<RekeyProject>(with(served, rekey))
}

/// The folder of the project at `path`, which must hold the project file itself: no walk to a folder above.
fn folder(host: &dyn ProjectHost, path: &str) -> Result<PathBuf, WireError> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err(invalid(format!("{} is not an absolute path", path.display())));
    }
    let marker = host.marker();
    let not = || {
        ProjectErrorCode::NotAProject.error(format!("{} is not a project: no {} there", path.display(), marker.file))
    };
    match locate(&marker, Start { flag: Some(path), ..Start::at(path) }) {
        Ok(Located::Project(found)) => Ok(found.root),
        Ok(Located::Global) | Err(ProjectError::NotProject { .. }) => Err(not()),
        Err(e) => Err(internal(e)),
    }
}

fn name(folder: &Path) -> String {
    folder.file_name().map_or_else(|| folder.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// Notes the project in `folder` as opened now.
fn note(s: &Served, id: &ProjectId, folder: &Path) -> Result<Seen, WireError> {
    let seen = s.host.registry().note(id, folder, &name(folder), s.host.now()).map_err(internal)?;
    if !matches!(seen, Seen::Copied { .. }) {
        s.host.changed(id);
    }
    Ok(seen)
}

fn open(s: &Served, p: ProjectOpenParams) -> Result<ProjectOpened, WireError> {
    let folder = folder(s.host.as_ref(), &p.path)?;
    let state_dir = s.host.marker().state_dir;
    let _one = s.write();
    if let Some(expected) = &p.expect {
        let expected = row::id(expected)?;
        if read_id(&folder, state_dir).map_err(internal)?.as_ref() != Some(&expected) {
            return Err(ProjectErrorCode::Other.error(format!("{} holds another project", folder.display())));
        }
    }
    let id = ensure_id(&folder, state_dir).map_err(internal)?;
    let moved_from = match note(s, &id, &folder)? {
        Seen::Copied { of } => {
            return Ok(ProjectOpened::Copy { of: of.display().to_string(), outside: s.host.outside(&folder) })
        }
        Seen::Moved { from } => Some(from.display().to_string()),
        Seen::New | Seen::Known => None,
    };
    Ok(ProjectOpened::Project { project: row::current(s, &WireId(id.to_string()))?, moved_from })
}

fn rekey(s: &Served, p: ProjectRekeyParams) -> Result<ProjectRekeyed, WireError> {
    let folder = folder(s.host.as_ref(), &p.path)?;
    let _one = s.write();
    if s.host.registry().copy_of(&folder).is_none() {
        let message = format!("{} is not a copy of a known project", folder.display());
        return Err(ProjectErrorCode::NotACopy.error(message));
    }
    let id = new_id(&folder, s.host.marker().state_dir).map_err(internal)?;
    note(s, &id, &folder)?;
    Ok(ProjectRekeyed { project: row::current(s, &WireId(id.to_string()))?, outside: s.host.outside(&folder) })
}
