//! What a harness declares: its layers, and the settings it lets a person change.

use crate::{shape, SettingsHost};
use am_host_util::key_value;
use am_session_api::WorkspaceId;
use am_settings_api::{SettingChoice, SettingCounts, SettingShape};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// One layer of the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    /// Its name, as the harness's own explain view says it.
    pub id: String,
    /// Its name for people.
    pub title: String,
    /// Its file, which may not exist yet; none for the defaults built into the harness.
    pub path: Option<PathBuf>,
    /// The methods here may write it.
    pub writable: bool,
    /// Whether the settings that need trust are read from it.
    pub trusted: bool,
    /// Something to know about it; for a layer that cannot be written, why.
    pub note: Option<String>,
}

impl Layer {
    /// The defaults, with `note` saying what they are.
    #[must_use]
    pub fn built_in(id: impl Into<String>, title: impl Into<String>, note: impl Into<String>) -> Layer {
        let (id, title) = (id.into(), title.into());
        Layer { id, title, path: None, writable: false, trusted: true, note: Some(note.into()) }
    }

    /// A layer the person can change here, kept in the TOML file at `path`.
    #[must_use]
    pub fn file(id: impl Into<String>, title: impl Into<String>, path: impl Into<PathBuf>) -> Layer {
        let (id, title) = (id.into(), title.into());
        Layer { id, title, path: Some(path.into()), writable: true, trusted: true, note: None }
    }

    /// The same, only read, for the reason `why`.
    #[must_use]
    pub fn read_only(self, why: impl Into<String>) -> Layer {
        Layer { writable: false, note: Some(why.into()), ..self }
    }

    /// The same from a project nobody trusted yet: the settings that need trust are skipped.
    #[must_use]
    pub fn untrusted(self, note: impl Into<String>) -> Layer {
        Layer { trusted: false, note: Some(note.into()), ..self }
    }
}

/// Settings shown together.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// Its name, which stays the same between versions.
    pub id: String,
    /// Its name for people.
    pub title: String,
    /// What its settings are about.
    pub about: String,
    /// The settings, in the order to show them.
    pub settings: Vec<Setting>,
}

/// One setting: a key of the harness's files that holds a plain value or a list of texts.
#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) about: String,
    pub(crate) shape: SettingShape,
    pub(crate) without: Option<String>,
    pub(crate) layers: Option<Vec<String>>,
    pub(crate) writable: bool,
    pub(crate) note: Option<String>,
    pub(crate) needs_trust: bool,
    pub(crate) counts: SettingCounts,
    pub(crate) block: Option<String>,
}

impl Setting {
    /// A setting any file may set, whose change counts from the next run on: its dotted key, its name, what it does and
    /// what it takes.
    #[must_use]
    pub fn new(
        key: impl Into<String>,
        title: impl Into<String>,
        about: impl Into<String>,
        shape: SettingShape,
    ) -> Setting {
        Setting {
            key: key.into(),
            title: title.into(),
            about: about.into(),
            shape,
            without: None,
            layers: None,
            writable: true,
            note: None,
            needs_trust: false,
            counts: SettingCounts::NextRun,
            block: None,
        }
    }

    /// The same, with what holds while nothing sets it, in words.
    #[must_use]
    pub fn without(self, holds: impl Into<String>) -> Setting {
        Setting { without: Some(holds.into()), ..self }
    }

    /// The same, read only from the layers named `ids`: what another one says of it is not shown.
    #[must_use]
    pub fn only_in(self, ids: &[&str]) -> Setting {
        Setting { layers: Some(ids.iter().map(|id| (*id).to_owned()).collect()), ..self }
    }

    /// The same as one that makes the harness start a program: it is shown, changed in the file only, and read from a
    /// project only when the person trusts it.
    #[must_use]
    pub fn starts_program(self) -> Setting {
        let note = Some("It starts a program, so it is changed in the file only".to_owned());
        Setting { writable: false, needs_trust: true, note, ..self }
    }

    /// The same, read from a project only when the person trusts it.
    #[must_use]
    pub fn needs_trust(self) -> Setting {
        Setting { needs_trust: true, ..self }
    }

    /// The same, with something to know about it.
    #[must_use]
    pub fn note(self, note: impl Into<String>) -> Setting {
        Setting { note: Some(note.into()), ..self }
    }

    /// The same, a change of it counting from `counts` on.
    #[must_use]
    pub fn counts(self, counts: SettingCounts) -> Setting {
        Setting { counts, ..self }
    }

    /// The same as part of `block`, whose settings only make sense together.
    #[must_use]
    pub fn block(self, block: impl Into<String>) -> Setting {
        Setting { block: Some(block.into()), ..self }
    }

    /// Whether the layer named `id` may set it.
    pub(crate) fn allows(&self, id: &str) -> bool {
        self.layers.as_ref().is_none_or(|ids| ids.iter().any(|known| known == id))
    }
}

/// A value to pick from, with its name for people.
#[must_use]
pub fn choice(value: impl Into<String>, label: impl Into<String>) -> SettingChoice {
    SettingChoice { value: value.into(), label: label.into() }
}

/// What is wrong with the declarations of `host` for `workspace`, a line each; a harness has one test that it is empty.
/// It reads no settings file.
#[must_use]
pub fn declared(host: &dyn SettingsHost, workspace: Option<&WorkspaceId>) -> Vec<String> {
    let layers = match host.layers(workspace) {
        Ok(layers) => layers,
        Err(e) => return vec![format!("no layers: {}", e.message)],
    };
    let files: BTreeSet<&str> = layers.iter().filter(|l| l.path.is_some()).map(|l| l.id.as_str()).collect();
    let defaults = host.defaults(workspace);
    let (mut found, mut keys, mut ids) = (Vec::new(), BTreeSet::new(), BTreeSet::new());
    for group in host.groups(workspace) {
        if group.title.is_empty() || group.about.is_empty() {
            found.push(format!("group {}: it has no title or no text", group.id));
        }
        for setting in &group.settings {
            let mut wrong = |what: &str| found.push(format!("{}: {what}", setting.key));
            if setting.title.is_empty() || setting.about.is_empty() {
                wrong("it has no title or no text");
            }
            if !keys.insert(setting.key.clone()) {
                wrong("it is declared twice");
            }
            for id in setting.layers.iter().flatten().filter(|id| !files.contains(id.as_str())) {
                wrong(&format!("{id} is not a layer with a file"));
            }
            if let SettingShape::OneOf { choices } | SettingShape::SomeOf { choices } = &setting.shape {
                if choices.is_empty() || choices.iter().any(|c| c.label.is_empty()) {
                    wrong("it has nothing to pick from, or a choice has no label");
                }
            }
            match key_value(&defaults, &setting.key) {
                None if setting.without.is_none() => wrong("it has no default, and nothing says what holds without it"),
                Some(value) if shape::read(&setting.shape, value).is_none() => {
                    wrong(&format!("its default {value} is not of its shape"));
                }
                _ => {}
            }
        }
        if !ids.insert(group.id.clone()) {
            found.push(format!("group {}: it is declared twice", group.id));
        }
    }
    found
}
