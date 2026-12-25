//! One look at the host, compared with the one before.

use crate::{ChangeHost, Stamp};
use am_changes_api::{ChangeParts, HostChange};
use am_host_util::{Entry, Registry};
use am_project_api::ProjectId;
use am_run_api::{RunHead, RunId};
use am_run_serve::RunHost;
use am_session_api::WorkspaceId;
use std::collections::{BTreeMap, HashMap};

/// The changes of a harness.
pub(crate) type Changes<H> = Vec<HostChange<<<H as ChangeHost>::Parts as ChangeParts>::Own>>;

/// What was seen last.
pub(crate) struct Look<H: ChangeHost> {
    workspaces: BTreeMap<String, Workspace>,
    settings: Option<Stamp>,
    projects: Option<(Stamp, BTreeMap<String, Entry>)>,
    own: H::Seen,
    /// Whether there was a look before.
    begun: bool,
}

#[derive(Default)]
struct Workspace {
    settings: Option<Stamp>,
    runs: Option<(Stamp, HashMap<RunId, RunHead>)>,
}

/// Puts `now` in the place of `last`; whether it differs.
fn moved(last: &mut Option<Stamp>, now: Stamp) -> bool {
    let differs = last.as_ref() != Some(&now);
    *last = Some(now);
    differs
}

impl Workspace {
    /// The heads that are new or moved. When the runs cannot be read, what was seen stays and the next look reads them.
    fn heads(&mut self, runs: &impl RunHost, workspace: &WorkspaceId) -> Vec<RunHead> {
        // the stamp is taken first: what moves during the look is seen at the next one
        let stamp = runs.stamp(workspace);
        if self.runs.as_ref().is_some_and(|(last, _)| *last == stamp) {
            return Vec::new();
        }
        let Ok(now) = runs.runs(workspace) else { return Vec::new() };
        let last = self.runs.take().map_or_default(|(_, heads)| heads);
        let heads: HashMap<RunId, RunHead> = now.into_iter().map(|run| (run.head.id.clone(), run.head)).collect();
        let mut told: Vec<RunHead> = heads.values().filter(|head| last.get(&head.id) != Some(head)).cloned().collect();
        told.sort_by(|a, b| (&a.started.0, &a.id.0).cmp(&(&b.started.0, &b.id.0)));
        self.runs = Some((stamp, heads));
        told
    }
}

impl<H: ChangeHost> Look<H> {
    pub(crate) fn new() -> Look<H> {
        Look { workspaces: BTreeMap::new(), settings: None, projects: None, own: H::Seen::default(), begun: false }
    }

    /// Looks at the host; what changed since the last time, nothing the first time.
    pub(crate) fn look(&mut self, host: &H) -> Changes<H> {
        let mut found = Vec::new();
        let served = host.runs().workspaces();
        self.workspaces.retain(|id, _| served.iter().any(|workspace| workspace.0 == *id));
        for workspace in &served {
            let known = self.workspaces.entry(workspace.0.clone()).or_default();
            let heads = known.heads(host.runs(), workspace).into_iter();
            found.extend(heads.map(|head| HostChange::Run { workspace: workspace.clone(), head: Box::new(head) }));
            if moved(&mut known.settings, host.settings(Some(workspace))) {
                found.push(HostChange::Settings { workspace: Some(workspace.clone()) });
            }
        }
        let (projects, trust) = self.projects(&host.registry());
        found.extend(projects.into_iter().map(|project| HostChange::Projects { project: Some(project) }));
        if moved(&mut self.settings, host.settings(None)) || trust {
            // those of every workspace: no need to name each
            found.retain(|change| !matches!(change, HostChange::Settings { .. }));
            found.push(HostChange::Settings { workspace: None });
        }
        found.extend(host.own(&mut self.own).into_iter().map(|(workspace, own)| HostChange::Own { workspace, own }));
        if !std::mem::replace(&mut self.begun, true) {
            found.clear();
        }
        found
    }

    /// The projects that came, went or changed, and whether one is trusted that was not, or the other way round.
    fn projects(&mut self, registry: &Registry) -> (Vec<ProjectId>, bool) {
        let stamp = Stamp::default().file(&registry.file());
        if self.projects.as_ref().is_some_and(|(last, _)| *last == stamp) {
            return (Vec::new(), false);
        }
        let Ok(now) = registry.list() else { return (Vec::new(), false) };
        let now: BTreeMap<String, Entry> = now.into_iter().map(|(id, entry)| (id.as_str().to_owned(), entry)).collect();
        let last = self.projects.take().map_or_default(|(_, entries)| entries);
        let trusted = |entry: Option<&Entry>| entry.is_some_and(|entry| entry.trusted);
        let gone = last.keys().filter(|id| !now.contains_key(*id));
        let ids: Vec<&String> = now.keys().chain(gone).filter(|id| last.get(*id) != now.get(*id)).collect();
        let trust = ids.iter().any(|id| trusted(last.get(*id)) != trusted(now.get(*id)));
        let ids = ids.into_iter().cloned().map(ProjectId).collect();
        self.projects = Some((stamp, now));
        (ids, trust)
    }
}
