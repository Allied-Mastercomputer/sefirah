//! The method that changes the settings: every change of one call in one layer's file, checked on the whole
//! configuration before the file is written.

#![allow(clippy::needless_pass_by_value, reason = "every handler has the shape the router calls: params by value")]

use crate::declare::{Layer, Setting};
use crate::{invalid, refused, shape, with, SettingsHost};
use am_host_util::{edit_keys, revision, KeyChange};
use am_remote::host::Router;
use am_remote::WireError;
use am_settings_api::{
    ChangeSettings, SettingChange, SettingRevision, SettingsChangeParams, SettingsChanged, SettingsErrorCode,
};
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::sync::Arc;

pub(crate) fn register(router: Router, host: &Arc<dyn SettingsHost>) -> Router {
    router.on::<ChangeSettings>(with(host, set))
}

/// Why nothing was written.
struct Refusal(WireError);

impl From<io::Error> for Refusal {
    fn from(error: io::Error) -> Refusal {
        Refusal(refused(error.to_string()))
    }
}

fn set(host: &dyn SettingsHost, p: SettingsChangeParams) -> Result<SettingsChanged, WireError> {
    let workspace = p.workspace.as_ref();
    let layers = host.layers(workspace)?;
    let Some(layer) = layers.iter().find(|l| l.id == p.layer) else {
        let known: Vec<&str> = layers.iter().map(|l| l.id.as_str()).collect();
        return Err(invalid(format!("no layer {} here ({})", p.layer, known.join(", "))));
    };
    let Some(path) = layer.path.as_deref().filter(|_| layer.writable) else {
        let why = layer.note.clone().unwrap_or_else(|| "it is not a file".into());
        return Err(refused(format!("the {} layer cannot be written: {why}", layer.id)));
    };
    let settings: Vec<Setting> = host.groups(workspace).into_iter().flat_map(|group| group.settings).collect();
    let changes = checked(&settings, &p.changes, layer, path)?;
    let written = host.edits().edit(path, |text| {
        if revision(text) != p.revision.0 {
            let message = format!("the {} layer changed since it was read; read it again", layer.id);
            return Err(Refusal(SettingsErrorCode::Stale.error(message)));
        }
        let new = edit_keys(text, &changes).map_err(|e| Refusal(refused(format!("{}: {e}", path.display()))))?;
        let before: BTreeSet<String> = host.problems(workspace, None).into_iter().collect();
        let after = host.problems(workspace, Some((layer, &new)));
        let broken: Vec<&str> = after.iter().filter(|line| !before.contains(*line)).map(String::as_str).collect();
        if !broken.is_empty() {
            return Err(Refusal(refused(broken.join("\n"))));
        }
        let revision = SettingRevision(revision(&new));
        Ok((Some(new), SettingsChanged { layer: layer.id.clone(), revision, problems: after }))
    });
    let answer = written.map_err(|Refusal(error)| error)?;
    host.changed(workspace);
    Ok(answer)
}

/// `changes` as the file takes them; the refusal names every one that cannot be made.
fn checked(
    settings: &[Setting],
    changes: &[SettingChange],
    layer: &Layer,
    path: &Path,
) -> Result<Vec<KeyChange>, WireError> {
    let (mut out, mut wrong, mut not_allowed, mut seen) = (Vec::new(), Vec::new(), Vec::new(), BTreeSet::new());
    for SettingChange { key, value } in changes {
        let Some(setting) = settings.iter().find(|s| s.key == *key) else {
            wrong.push(format!("{key}: no such setting here"));
            continue;
        };
        if !seen.insert(key) {
            wrong.push(format!("{key}: named twice"));
        }
        if !setting.writable {
            let why = setting.note.clone().unwrap_or_else(|| "It is changed in the file only".into());
            not_allowed.push(format!("{key}: {why}: {}", path.display()));
        } else if !setting.allows(&layer.id) {
            let places = setting.layers.iter().flatten().cloned().collect::<Vec<_>>().join(", ");
            not_allowed.push(format!("{key}: it is not read from the {} layer, only from {places}", layer.id));
        } else if setting.needs_trust && !layer.trusted && value.is_some() {
            not_allowed.push(format!("{key}: it is read only from a project you trust; trust it first"));
        }
        match value.as_ref().map(|value| shape::write(&setting.shape, value)).transpose() {
            Ok(value) => out.push(KeyChange { key: key.clone(), value }),
            Err(misfit) => wrong.push(format!("{key}: {misfit}")),
        }
    }
    if changes.is_empty() {
        wrong.push("name a setting to change".into());
    }
    match (wrong.is_empty(), not_allowed.is_empty()) {
        (true, true) => Ok(out),
        (false, _) => Err(invalid([wrong, not_allowed].concat().join("\n"))),
        (true, false) => Err(refused(not_allowed.join("\n"))),
    }
}
