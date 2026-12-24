//! The settings of a project that need trust, as its files have them now.

use crate::ProjectHost;
use am_host_util::gated_values;
use am_project_api::{GatedSetting, ProjectErrorCode, ProjectRevision};
use am_remote::WireError;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::ErrorKind;
use std::path::Path;

/// What was read of a project's settings files.
pub(crate) struct Gated {
    pub(crate) settings: Vec<GatedSetting>,
    pub(crate) revision: ProjectRevision,
}

/// Reads every layer of the project in `folder`; a file that cannot be read is an error, never an empty list.
pub(crate) fn read(host: &dyn ProjectHost, folder: &Path) -> Result<Gated, WireError> {
    let patterns = host.gated();
    let patterns: Vec<&str> = patterns.iter().map(String::as_str).collect();
    let mut hasher = DefaultHasher::new();
    let mut settings = Vec::new();
    for layer in host.layers(folder) {
        let file = layer.path.display().to_string();
        let unreadable = |e: &dyn std::fmt::Display| ProjectErrorCode::Unreadable.error(format!("{file}: {e}"));
        let text = match std::fs::read_to_string(&layer.path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(e) => return Err(unreadable(&e)),
        };
        (&file, &text).hash(&mut hasher);
        let table: toml::Table = text.parse().map_err(|e: toml::de::Error| unreadable(&e))?;
        settings.extend(gated_values(&table, &patterns).into_iter().map(|(key, value)| GatedSetting {
            skipped: host.skipped(&key),
            key,
            layer: layer.title.clone(),
            file: file.clone(),
            value: value.to_string(),
        }));
    }
    Ok(Gated { settings, revision: ProjectRevision(format!("{:016x}", hasher.finish())) })
}
