//! The methods that show the settings.

#![allow(
    clippy::needless_pass_by_value,
    clippy::unnecessary_wraps,
    reason = "every handler has the shape the router calls: params by value, a result that may fail"
)]

use crate::scope::{revision, texts, Scope};
use crate::{map, probe, with, Served, Source};
use am_backend_proto::{DriverInfo, SettingValue};
use am_model_api::{
    ExplainRoutes, ListKinds, ListLayers, ListProfiles, ListRunners, ModelCaller, ModelErrorCode, ModelExplain,
    ModelExplainParams, ModelExplainRow, ModelKindsParams, ModelLayer, ModelLayersParams, ModelModelsParams,
    ModelProfile, ModelProfiles, ModelProfilesParams, ModelRouteRow, ModelRunnersParams, RunnerId, RunnerKey,
    RunnerKind, RunnerModel, RunnerModels, RunnerModelsOf, RunnerRow, RunnerSetting, RunnerUse, TestRunner,
};
use am_remote::host::Router;
use am_remote::WireError;
use am_routing::Runner;
use std::sync::Arc;

pub(crate) fn register(router: Router, served: &Arc<Served>) -> Router {
    router
        .on::<ListLayers>(with(served, layers))
        .on::<ListKinds>(with(served, kinds))
        .on::<ListRunners>(with(served, runners))
        .on::<RunnerModelsOf>(with(served, models))
        .on::<ListProfiles>(with(served, profiles))
        .on::<ExplainRoutes>(with(served, explain))
        .on::<TestRunner>(with(served, probe::test))
}

fn layers(s: &Served, p: ModelLayersParams) -> Result<Vec<ModelLayer>, WireError> {
    let read = texts(s, p.workspace.as_ref())?;
    Ok(read
        .into_iter()
        .map(|(layer, text, wrong)| {
            let (path, writable) = match layer.source {
                Source::File { path, writable } => (Some(path.display().to_string()), writable && wrong.is_none()),
                Source::Fixed(_) => (None, false),
            };
            ModelLayer {
                id: layer.id,
                title: layer.title,
                path,
                writable,
                note: wrong.or(layer.note),
                revision: revision(&text),
            }
        })
        .collect())
}

fn kinds(s: &Served, _: ModelKindsParams) -> Result<Vec<RunnerKind>, WireError> {
    let (drivers, chat) = (s.config.registry().infos(), s.config.chat_kinds());
    Ok(known(&drivers, &chat)
        .into_iter()
        .map(|info| RunnerKind {
            kind: info.kind.into(),
            title: info.title.into(),
            about: info.about.into(),
            effort: info.effort,
            uses: uses(info.kind, &drivers, &chat),
            settings: map::settings(&info),
        })
        .collect())
}

/// Every kind of runner, once each: the drivers, then what only a chat goes through.
pub(crate) fn known(drivers: &[DriverInfo], chat: &[DriverInfo]) -> Vec<DriverInfo> {
    let mut all = drivers.to_vec();
    all.extend(chat.iter().filter(|c| !drivers.iter().any(|d| d.kind == c.kind)));
    all
}

fn uses(kind: &str, drivers: &[DriverInfo], chat: &[DriverInfo]) -> Vec<RunnerUse> {
    let steps = drivers.iter().any(|d| d.kind == kind).then_some(RunnerUse::Steps);
    let chats = chat.iter().any(|d| d.kind == kind).then_some(RunnerUse::Chat);
    steps.into_iter().chain(chats).collect()
}

fn runners(s: &Served, p: ModelRunnersParams) -> Result<Vec<RunnerRow>, WireError> {
    let scope = Scope::read(s.config.as_ref(), p.workspace.as_ref())?;
    let drivers = scope.registry.infos();
    let (now, _) = scope.explain(&scope.choice);
    Ok(scope
        .merged
        .runners()
        .iter()
        .map(|(id, runner)| {
            let kind = runner.kind();
            let info = known(&drivers, &scope.chat).into_iter().find(|i| Some(i.kind) == kind);
            let mut routed: Vec<String> =
                now.rows.iter().filter(|r| r.runner == *id).map(|r| r.alias.to_string()).collect();
            routed.dedup();
            RunnerRow {
                id: RunnerId(id.to_string()),
                kind: kind.map(str::to_string),
                layers: scope
                    .loaded
                    .iter()
                    .filter(|l| l.section.runners.contains_key(id))
                    .map(|l| l.layer.id.clone())
                    .collect(),
                models: runner
                    .models()
                    .into_iter()
                    .map(|(alias, m)| RunnerModel { alias: alias.to_string(), model: m.value, layer: m.layer })
                    .collect(),
                offers: runner.offers(),
                max_concurrent: runner.max_concurrent.as_ref().map(|n| u32::try_from(n.value).unwrap_or(u32::MAX)),
                settings: runner
                    .settings
                    .iter()
                    .map(|(key, v)| RunnerSetting {
                        key: key.clone(),
                        value: map::content(&v.value),
                        layer: v.layer.clone(),
                    })
                    .collect(),
                key: info.and_then(|i| key(&i, runner, &scope)),
                uses: if runner.is_host() {
                    vec![RunnerUse::Steps]
                } else {
                    uses(kind.unwrap_or_default(), &drivers, &scope.chat)
                },
                health: probe::health(&scope, id, runner),
                routed,
            }
        })
        .collect())
}

/// The variable a runner's key comes from.
pub(crate) fn key(info: &DriverInfo, runner: &Runner, scope: &Scope) -> Option<RunnerKey> {
    let setting = info.settings.iter().find(|s| s.value == SettingValue::Variable)?;
    let variable = runner.text(setting.key)?.to_string();
    let set = scope.env.get(&variable).is_some();
    Some(RunnerKey { variable, set })
}

fn models(s: &Served, p: ModelModelsParams) -> Result<RunnerModels, WireError> {
    let scope = Scope::read(s.config.as_ref(), p.workspace.as_ref())?;
    let (id, runner) = probe::find(&scope, &p.runner)?;
    Ok(probe::models(&scope, &id, runner))
}

fn profiles(s: &Served, p: ModelProfilesParams) -> Result<ModelProfiles, WireError> {
    let scope = Scope::read(s.config.as_ref(), p.workspace.as_ref())?;
    let (now, _) = scope.explain(&scope.choice);
    let profiles = scope
        .merged
        .profiles()
        .map(|name| ModelProfile {
            name: name.to_string(),
            routes: scope
                .merged
                .routes(name)
                .into_iter()
                .flatten()
                .filter_map(|(alias, row)| {
                    let route = map::route(&row.value)?;
                    Some(ModelRouteRow { alias: alias.to_string(), route, layer: row.layer.clone() })
                })
                .collect(),
        })
        .collect();
    let callers = scope
        .merged
        .hosts()
        .iter()
        .map(|(caller, p)| ModelCaller { caller: caller.clone(), profile: p.value.clone(), layer: p.layer.clone() })
        .collect();
    Ok(ModelProfiles { profiles, in_use: now.profile, because: now.rule, callers, aliases: s.config.aliases() })
}

fn explain(s: &Served, p: ModelExplainParams) -> Result<ModelExplain, WireError> {
    let scope = Scope::read(s.config.as_ref(), p.workspace.as_ref())?;
    let choice = match &p.profile {
        None => scope.choice.clone(),
        Some(profile) if scope.merged.routes(profile).is_some() => scope.choosing(profile),
        Some(profile) => return Err(ModelErrorCode::ProfileNotFound.error(format!("no profile {profile}"))),
    };
    let (explain, _) = scope.explain(&choice);
    let rows = explain
        .rows
        .into_iter()
        .map(|r| ModelExplainRow {
            alias: r.alias.to_string(),
            fallback: u32::try_from(r.fallback).unwrap_or(u32::MAX),
            runner: RunnerId(r.runner.to_string()),
            runs_on: r.runs_on,
            model: r.model,
            effort: r.effort.map(map::effort),
            route_from: r.route_from,
            model_from: r.model_from,
        })
        .collect();
    Ok(ModelExplain {
        profile: explain.profile,
        because: explain.rule,
        rows,
        problems: explain.problems,
        warnings: explain.warnings,
    })
}
