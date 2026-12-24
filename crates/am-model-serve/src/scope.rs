//! The settings of one workspace as read now: each layer's text and section, and the layers merged.

use crate::{Layer, ModelConfig, Served, Source};
use am_backend_proto::{DriverInfo, InstanceId};
use am_backend_router::Registry;
use am_model_api::{ModelErrorCode, RunnerId, SettingRevision};
use am_remote::WireError;
use am_routing::{gated_keys, read_section, resolve, Choice, Explain, Layers, Problem, Section, Step};
use am_session_api::WorkspaceId;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::ErrorKind;

/// A layer with what it holds now.
pub(crate) struct Loaded {
    pub(crate) layer: Layer,
    /// The text of its file (empty when there is none yet); empty for a fixed layer.
    pub(crate) text: String,
    /// What is read from it: its section, less what needs a trust it does not have.
    pub(crate) section: Section,
}

impl Loaded {
    pub(crate) fn revision(&self) -> SettingRevision {
        revision(&self.text)
    }

    /// The same with another text.
    pub(crate) fn with_text(&self, text: String, gated: &[String]) -> Result<Loaded, WireError> {
        let section = section(&self.layer, &text, gated)?;
        Ok(Loaded { layer: self.layer.clone(), text, section })
    }
}

/// Everything a method needs of the settings.
pub(crate) struct Scope {
    pub(crate) loaded: Vec<Loaded>,
    pub(crate) merged: Layers,
    pub(crate) steps: Vec<Step>,
    pub(crate) registry: Registry,
    pub(crate) chat: Vec<DriverInfo>,
    pub(crate) env: am_backend_proto::Env,
    pub(crate) choice: Choice,
    pub(crate) gated: Vec<String>,
}

/// The name of a text: the same text has the same one.
pub(crate) fn revision(text: &str) -> SettingRevision {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    SettingRevision(format!("{:016x}", hasher.finish()))
}

pub(crate) fn refused(message: impl Into<String>) -> WireError {
    ModelErrorCode::SettingsRefused.error(message)
}

pub(crate) fn invalid(message: impl Into<String>) -> WireError {
    WireError::new(am_remote::ErrorCode::REQUEST_INVALID, message)
}

/// The id a runner's name makes.
pub(crate) fn runner_id(id: &RunnerId) -> Result<InstanceId, WireError> {
    InstanceId::new(id.0.clone()).map_err(|e| invalid(format!("runner {:?}: {e}", id.0)))
}

/// What `text` of `layer` says, without the gated keys when nobody trusts it.
fn section(layer: &Layer, text: &str, gated: &[String]) -> Result<Section, WireError> {
    let mut section = match &layer.source {
        Source::Fixed(section) => section.as_ref().clone(),
        Source::File { path, .. } => read_section(text).map_err(|e| refused(format!("{}: {e}", path.display())))?,
    };
    if !layer.trusted {
        for row in section.runners.values_mut() {
            row.settings.retain(|key, _| !gated.contains(&format!("runners.*.{key}")));
        }
    }
    Ok(section)
}

fn text(layer: &Layer) -> Result<String, WireError> {
    let Source::File { path, .. } = &layer.source else { return Ok(String::new()) };
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(refused(format!("{}: {e}", path.display()))),
    }
}

/// The layers with the texts they have now and what is wrong with each, for a view that shows a file no one can read.
pub(crate) fn texts(
    served: &Served,
    workspace: Option<&WorkspaceId>,
) -> Result<Vec<(Layer, String, Option<String>)>, WireError> {
    let layers = served.config.layers(workspace)?;
    Ok(layers
        .into_iter()
        .map(|layer| match text(&layer) {
            Ok(text) => {
                let wrong = section(&layer, &text, &[]).err().map(|e| e.message);
                (layer, text, wrong)
            }
            Err(e) => (layer, String::new(), Some(e.message)),
        })
        .collect())
}

impl Scope {
    pub(crate) fn read(config: &dyn ModelConfig, workspace: Option<&WorkspaceId>) -> Result<Scope, WireError> {
        let registry = config.registry();
        let chat = config.chat_kinds();
        let gated = gated_keys(registry.infos().iter().chain(&chat));
        let mut loaded = Vec::new();
        for layer in config.layers(workspace)? {
            let text = text(&layer)?;
            let section = section(&layer, &text, &gated)?;
            loaded.push(Loaded { layer, text, section });
        }
        let merged = merge(&loaded);
        let (steps, env, choice) = (config.steps(), config.env(), config.choice());
        Ok(Scope { loaded, merged, steps, registry, chat, env, choice, gated })
    }

    /// The same settings with `changed` in the place of its layer.
    pub(crate) fn with(self, changed: Loaded) -> Scope {
        let mut changed = Some(changed);
        let loaded: Vec<Loaded> = self
            .loaded
            .into_iter()
            .map(|l| match &changed {
                Some(c) if c.layer.id == l.layer.id => changed.take().unwrap_or(l),
                _ => l,
            })
            .collect();
        Scope { merged: merge(&loaded), loaded, ..self }
    }

    /// The choice that explains `profile`: as its own caller would pick it, when a calling harness has it.
    pub(crate) fn choosing(&self, profile: &str) -> Choice {
        let caller = self.merged.hosts().iter().find(|(_, p)| p.value == profile).map(|(caller, _)| caller.clone());
        Choice { profile: Some(profile.to_string()), caller, ..Choice::default() }
    }

    /// The explain view and the problems of `choice`.
    pub(crate) fn explain(&self, choice: &Choice) -> (Explain, Vec<Problem>) {
        match resolve(&self.merged, choice, &self.steps, &self.registry, &self.env) {
            Ok(resolved) => (resolved.explain().clone(), Vec::new()),
            Err(refused) => (*refused.explain, refused.problems),
        }
    }

    /// Everything wrong with the settings: with the profile in use, and with any other profile except that it leaves
    /// aliases out, which a profile being written does.
    pub(crate) fn problems(&self) -> Vec<Problem> {
        let (_, mut all) = self.explain(&self.choice);
        for profile in self.merged.profiles() {
            let (_, problems) = self.explain(&self.choosing(profile));
            all.extend(problems.into_iter().filter(|p| !matches!(p, Problem::NotRouted { .. })));
        }
        all
    }
}

fn merge(loaded: &[Loaded]) -> Layers {
    loaded.iter().fold(Layers::new(), |layers, l| layers.with(&l.layer.id, l.section.clone()))
}
