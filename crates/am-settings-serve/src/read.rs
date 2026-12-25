//! The method that shows the settings.

#![allow(clippy::needless_pass_by_value, reason = "every handler has the shape the router calls: params by value")]

use crate::declare::{Layer, Setting};
use crate::{refused, shape, with, SettingsHost};
use am_host_util::{key_value, revision};
use am_remote::host::Router;
use am_remote::WireError;
use am_settings_api::{
    ReadSettings, SettingGroup, SettingLayer, SettingRevision, SettingRow, SettingSource, SettingsReadParams,
    SettingsView,
};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use toml::Table;

pub(crate) fn register(router: Router, host: &Arc<dyn SettingsHost>) -> Router {
    router.on::<ReadSettings>(with(host, get))
}

fn get(host: &dyn SettingsHost, p: SettingsReadParams) -> Result<SettingsView, WireError> {
    let workspace = p.workspace.as_ref();
    let (mut layers, mut read) = (Vec::new(), Vec::new());
    for layer in host.layers(workspace)? {
        let text = layer.path.as_deref().map_or(Ok(String::new()), text)?;
        let table = layer.path.as_deref().map_or(Ok(Table::new()), |path| table(&text, path))?;
        layers.push(SettingLayer {
            id: layer.id.clone(),
            title: layer.title.clone(),
            path: layer.path.as_ref().map(|p| p.display().to_string()),
            writable: layer.writable && layer.path.is_some(),
            trusted: layer.trusted,
            note: layer.note.clone(),
            revision: SettingRevision(revision(&text)),
        });
        if layer.path.is_some() {
            read.push((layer, table));
        }
    }
    let defaults = host.defaults(workspace);
    let groups = host.groups(workspace).into_iter().map(|group| SettingGroup {
        settings: group.settings.into_iter().map(|setting| row(setting, &defaults, &read)).collect(),
        id: group.id,
        title: group.title,
        about: group.about,
    });
    Ok(SettingsView { layers, groups: groups.collect(), problems: host.problems(workspace, None) })
}

/// The text of the file at `path`, empty when there is none yet.
fn text(path: &Path) -> Result<String, WireError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(refused(format!("{}: {e}", path.display()))),
    }
}

/// What the text of the file at `path` holds.
fn table(text: &str, path: &Path) -> Result<Table, WireError> {
    text.parse().map_err(|e: toml::de::Error| refused(format!("{}: {e}", path.display())))
}

fn row(setting: Setting, defaults: &Table, read: &[(Layer, Table)]) -> SettingRow {
    let allowed: Vec<&(Layer, Table)> = read.iter().filter(|(layer, _)| setting.allows(&layer.id)).collect();
    let sources: Vec<SettingSource> = allowed
        .iter()
        .filter_map(|(layer, table)| {
            let value = key_value(table, &setting.key)?;
            Some(SettingSource {
                layer: layer.id.clone(),
                value: shape::read(&setting.shape, value),
                written: value.to_string(),
                skipped: setting.needs_trust && !layer.trusted,
            })
        })
        .collect();
    let default = key_value(defaults, &setting.key).and_then(|value| shape::read(&setting.shape, value));
    let holds = sources.iter().rfind(|source| !source.skipped);
    let problem = holds
        .filter(|source| source.value.is_none())
        .map(|source| format!("the {} layer sets it to {}, which is not what it takes", source.layer, source.written));
    SettingRow {
        value: holds.map_or_else(|| default.clone(), |source| source.value.clone()),
        layer: holds.map(|source| source.layer.clone()),
        problem,
        default,
        layers: allowed.iter().map(|(layer, _)| layer.id.clone()).collect(),
        sources,
        key: setting.key,
        title: setting.title,
        about: setting.about,
        shape: setting.shape,
        without: setting.without,
        writable: setting.writable,
        note: setting.note,
        needs_trust: setting.needs_trust,
        counts: setting.counts,
        block: setting.block,
    }
}
