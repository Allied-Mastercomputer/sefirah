//! The methods that change the settings: one change to one layer's file, checked on the merged settings before it is
//! saved.

#![allow(clippy::needless_pass_by_value, reason = "every handler has the shape the router calls: params by value")]

use crate::read::known;
use crate::scope::{invalid, refused, runner_id, Scope};
use crate::{map, with, Served, Source};
use am_backend_proto::{Alias, SettingInfo, Settings};
use am_model_api::{
    ModelChanged, ModelErrorCode, ModelRemoveProfileParams, ModelRemoveRouteParams, ModelRemoveRunnerParams,
    ModelSetRouteParams, ModelSetRunnerParams, ModelUseProfileParams, RemoveProfile, RemoveRoute, RemoveRunner,
    RunnerChange, SetRoute, SetRunner, SettingRevision, UseProfile,
};
use am_remote::host::Router;
use am_remote::WireError;
use am_routing::{apply, Change, Problem, Runner};
use am_session_api::WorkspaceId;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

pub(crate) fn register(router: Router, served: &Arc<Served>) -> Router {
    router
        .on::<SetRunner>(with(served, set_runner))
        .on::<RemoveRunner>(with(served, remove_runner))
        .on::<SetRoute>(with(served, set_route))
        .on::<RemoveRoute>(with(served, remove_route))
        .on::<UseProfile>(with(served, use_profile))
        .on::<RemoveProfile>(with(served, remove_profile))
}

/// Which file to change, as the client read it.
struct Aim {
    workspace: Option<WorkspaceId>,
    layer: String,
    revision: SettingRevision,
}

fn set_runner(s: &Served, p: ModelSetRunnerParams) -> Result<ModelChanged, WireError> {
    let id = runner_id(&p.runner)?;
    let aim = Aim { workspace: p.workspace, layer: p.layer, revision: p.revision };
    write(s, aim, |scope, trusted, path| {
        let keys = keys(scope, scope.merged.runner(&id), p.change, trusted, &format!("runners.{id}"), path)?;
        Ok(Change::SetRunner { id, keys })
    })
}

fn remove_runner(s: &Served, p: ModelRemoveRunnerParams) -> Result<ModelChanged, WireError> {
    let id = runner_id(&p.runner)?;
    let aim = Aim { workspace: p.workspace, layer: p.layer, revision: p.revision };
    write(s, aim, |_, _, _| Ok(Change::RemoveRunner { id }))
}

fn set_route(s: &Served, p: ModelSetRouteParams) -> Result<ModelChanged, WireError> {
    let aliases = s.config.aliases();
    if !aliases.iter().any(|a| a.alias == p.alias) {
        let known: Vec<String> = aliases.into_iter().map(|a| a.alias).collect();
        return Err(invalid(format!("no alias {} here ({})", p.alias, known.join(", "))));
    }
    let (profile, alias, route) = (profile(p.profile)?, alias(p.alias)?, map::asked(p.route)?);
    let aim = Aim { workspace: p.workspace, layer: p.layer, revision: p.revision };
    write(s, aim, |_, _, _| Ok(Change::SetRoute { profile, alias, route }))
}

fn remove_route(s: &Served, p: ModelRemoveRouteParams) -> Result<ModelChanged, WireError> {
    let alias = alias(p.alias)?;
    let aim = Aim { workspace: p.workspace, layer: p.layer, revision: p.revision };
    write(s, aim, |_, _, _| Ok(Change::RemoveRoute { profile: p.profile, alias }))
}

fn use_profile(s: &Served, p: ModelUseProfileParams) -> Result<ModelChanged, WireError> {
    let aim = Aim { workspace: p.workspace, layer: p.layer, revision: p.revision };
    write(s, aim, |scope, _, _| match p.profile {
        Some(name) if scope.merged.routes(&name).is_none() => {
            let known: Vec<&str> = scope.merged.profiles().collect();
            Err(refused(format!("profile {name} is not defined (profiles: {})", known.join(", "))))
        }
        profile => Ok(Change::UseProfile { profile }),
    })
}

fn remove_profile(s: &Served, p: ModelRemoveProfileParams) -> Result<ModelChanged, WireError> {
    let aim = Aim { workspace: p.workspace, layer: p.layer, revision: p.revision };
    write(s, aim, |_, _, _| Ok(Change::RemoveProfile { profile: p.profile }))
}

fn alias(name: String) -> Result<Alias, WireError> {
    Alias::new(name.clone()).map_err(|e| invalid(format!("alias {name:?}: {e}")))
}

/// A profile's name: some text a person can type after a flag.
fn profile(name: String) -> Result<String, WireError> {
    let fits = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c));
    if fits {
        Ok(name)
    } else {
        Err(invalid(format!("profile {name:?}: a name is letters, digits, '-', '_' and '.'")))
    }
}

/// Make the change `make` gives for the layer `aim` names. The settings may already be broken; a change is refused only
/// for what it breaks itself, so that a broken setting can be put right one change at a time.
fn write(
    s: &Served,
    aim: Aim,
    make: impl FnOnce(&Scope, bool, &Path) -> Result<Change, WireError>,
) -> Result<ModelChanged, WireError> {
    let layers = s.config.layers(aim.workspace.as_ref())?;
    let Some(layer) = layers.iter().find(|l| l.id == aim.layer) else {
        let known: Vec<&str> = layers.iter().map(|l| l.id.as_str()).collect();
        return Err(invalid(format!("no layer {} here ({})", aim.layer, known.join(", "))));
    };
    let Source::File { path, writable: true } = &layer.source else {
        let why = layer.note.clone().unwrap_or_else(|| "it is not a file".into());
        return Err(refused(format!("the {} layer cannot be written: {why}", aim.layer)));
    };
    let written = s.config.edits().edit(path, |_| changed(s, &aim, path, make).map_err(Refusal));
    let changed = written.map_err(|Refusal(error)| error)?;
    s.config.changed(aim.workspace.as_ref());
    Ok(changed)
}

/// Why nothing was written.
struct Refusal(WireError);

impl From<std::io::Error> for Refusal {
    fn from(error: std::io::Error) -> Refusal {
        Refusal(refused(error.to_string()))
    }
}

/// The new text of the file at `path`, which no one else changes meanwhile, and the answer to the client.
fn changed(
    s: &Served,
    aim: &Aim,
    path: &Path,
    make: impl FnOnce(&Scope, bool, &Path) -> Result<Change, WireError>,
) -> Result<(Option<String>, ModelChanged), WireError> {
    let scope = Scope::read(s.config.as_ref(), aim.workspace.as_ref())?;
    let Some(loaded) = scope.loaded.iter().find(|l| l.layer.id == aim.layer) else {
        return Err(invalid(format!("no layer {} here", aim.layer)));
    };
    if loaded.revision() != aim.revision {
        let message = format!("the {} layer changed since it was read; read it again", aim.layer);
        return Err(ModelErrorCode::SettingsStale.error(message));
    }
    let change = make(&scope, loaded.layer.trusted, path)?;
    let text = apply(&loaded.text, &change).map_err(|e| refused(e.to_string()))?;
    let changed = loaded.with_text(text.clone(), &scope.gated)?;
    let revision = changed.revision();
    let before: Vec<Problem> = scope.problems().into_iter().map(plain).collect();
    let after = scope.with(changed);
    let mut broken: Vec<String> =
        after.problems().into_iter().filter(|p| !before.contains(&plain(p.clone()))).map(|p| p.to_string()).collect();
    broken.dedup();
    if !broken.is_empty() {
        return Err(refused(broken.join("; ")));
    }
    let (explain, _) = after.explain(&after.choice);
    Ok((Some(text), ModelChanged { layer: aim.layer.clone(), revision, warnings: explain.warnings }))
}

/// A problem without the lists of what else there is, which change with every edit.
fn plain(problem: Problem) -> Problem {
    let mut problem = problem;
    match &mut problem {
        Problem::UnknownProfile { known, .. }
        | Problem::UnknownRunner { known, .. }
        | Problem::NoKind { known, .. }
        | Problem::NoDriver { known, .. }
        | Problem::NotOffered { offers: known, .. } => known.clear(),
        _ => {}
    }
    problem
}

/// The keys of a runner's table that `change` sets, and as null the ones it takes out.
fn keys(
    scope: &Scope,
    runner: Option<&Runner>,
    change: RunnerChange,
    trusted: bool,
    at: &str,
    path: &Path,
) -> Result<Settings, WireError> {
    let kinds = known(&scope.registry.infos(), &scope.chat);
    let mut keys = Settings::new();
    if let Some(kind) = &change.kind {
        if !kinds.iter().any(|i| i.kind == kind) {
            let known: Vec<&str> = kinds.iter().map(|i| i.kind).collect();
            return Err(invalid(format!("no kind of runner {kind} here ({})", known.join(", "))));
        }
        keys.insert("kind".into(), json!(kind));
    }
    let kind = change.kind.as_deref().or_else(|| runner.and_then(Runner::kind));
    let settings: &[SettingInfo] = kinds.iter().find(|i| Some(i.kind) == kind).map_or(&[], |i| i.settings);
    let setting = |key: &str| -> Result<&SettingInfo, WireError> {
        let Some(info) = settings.iter().find(|s| s.key == key) else {
            let known: Vec<&str> = settings.iter().map(|s| s.key).collect();
            return Err(invalid(format!("{at}.{key}: not a setting of its kind ({})", known.join(", "))));
        };
        if !map::writable(info) {
            return Err(refused(format!("{at}.{key} starts a program; change it in {}", path.display())));
        }
        if info.gate.is_some() && !trusted {
            return Err(refused(format!("{at}.{key} is read only from a project you trust; trust it first")));
        }
        Ok(info)
    };
    if let Some(offers) = change.offers {
        keys.insert("offers".into(), json!(offers));
    }
    match change.max_concurrent {
        Some(0) => return Err(invalid(format!("{at}.max_concurrent: at least 1"))),
        Some(n) => {
            keys.insert("max_concurrent".into(), json!(n));
        }
        None => {}
    }
    let mut models = Settings::new();
    for pick in change.models {
        models.insert(alias(pick.alias)?.to_string(), json!(pick.model));
    }
    for pick in change.settings {
        let info = setting(&pick.key)?;
        let value = map::value(info, pick.value)
            .ok_or_else(|| invalid(format!("{at}.{}: the value does not fit the setting", pick.key)))?;
        keys.insert(pick.key, value);
    }
    for key in change.reset {
        if let Some(alias) = key.strip_prefix("models.") {
            models.insert(alias.to_string(), Value::Null);
        } else {
            if key != "offers" && key != "max_concurrent" {
                setting(&key)?;
            }
            keys.insert(key, Value::Null);
        }
    }
    if !models.is_empty() {
        keys.insert("models".into(), Value::Object(models));
    }
    Ok(keys)
}
