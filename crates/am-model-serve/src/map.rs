//! The routing types as the contract's.

use am_backend_proto::{DriverInfo, SettingGate, SettingInfo, SettingValue};
use am_model_api::{ModelRoute, ModelTarget, RunnerId, RunnerSettingContent, RunnerSettingInfo, RunnerSettingShape};
use am_remote::WireError;
use am_routing::{RouteRow, RouteTable, TargetRow, TargetTable};
use am_session_api::Effort;
use serde_json::Value;

use crate::scope::runner_id;

pub(crate) fn effort(effort: am_backend_proto::Effort) -> Effort {
    match effort {
        am_backend_proto::Effort::Low => Effort::Low,
        am_backend_proto::Effort::Medium => Effort::Medium,
        am_backend_proto::Effort::High => Effort::High,
    }
}

fn effort_asked(effort: Effort) -> am_backend_proto::Effort {
    match effort {
        Effort::Low => am_backend_proto::Effort::Low,
        Effort::Medium => am_backend_proto::Effort::Medium,
        Effort::High => am_backend_proto::Effort::High,
    }
}

fn target(t: &TargetTable) -> ModelTarget {
    ModelTarget { runner: RunnerId(t.runner.to_string()), model: t.model.clone(), effort: t.effort.map(effort) }
}

/// A route as the contract gives it; a route always has a first target.
pub(crate) fn route(row: &RouteRow) -> Option<ModelRoute> {
    let targets = row.targets();
    let (first, fallback) = targets.split_first()?;
    Some(ModelRoute { first: target(first), fallback: fallback.iter().map(target).collect() })
}

/// The route a client asks for, as the file holds it.
pub(crate) fn asked(route: ModelRoute) -> Result<RouteTable, WireError> {
    let table = |t: ModelTarget| -> Result<TargetTable, WireError> {
        Ok(TargetTable { runner: runner_id(&t.runner)?, model: t.model, effort: t.effort.map(effort_asked) })
    };
    let TargetTable { runner, model, effort } = table(route.first)?;
    let fallback = route.fallback.into_iter().map(|t| table(t).map(TargetRow::Table)).collect::<Result<_, _>>()?;
    Ok(RouteTable { runner, model, effort, fallback })
}

/// Whether a client may write the setting.
pub(crate) fn writable(setting: &SettingInfo) -> bool {
    setting.gate != Some(SettingGate::StartsProgram)
}

pub(crate) fn settings(info: &DriverInfo) -> Vec<RunnerSettingInfo> {
    info.settings
        .iter()
        .map(|s| RunnerSettingInfo {
            key: s.key.into(),
            about: s.about.into(),
            shape: match s.value {
                SettingValue::Text => RunnerSettingShape::Text,
                SettingValue::Path => RunnerSettingShape::Path,
                SettingValue::Variable => RunnerSettingShape::Variable,
                SettingValue::Flag => RunnerSettingShape::Flag,
                SettingValue::List => RunnerSettingShape::List,
                SettingValue::OneOf { words } => {
                    RunnerSettingShape::OneOf { words: words.iter().map(|w| (*w).to_string()).collect() }
                }
            },
            required: s.required,
            writable: writable(s),
            needs_trust: s.gate.is_some(),
        })
        .collect()
}

/// A value of the file; one of no known shape is shown as its text.
pub(crate) fn content(value: &Value) -> RunnerSettingContent {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    match value {
        Value::Bool(on) => RunnerSettingContent::Flag { on: *on },
        Value::Array(items) => RunnerSettingContent::List { items: items.iter().map(text).collect() },
        v => RunnerSettingContent::Text { text: text(v) },
    }
}

/// The value a client sends for `setting`, when it has the shape the setting takes.
pub(crate) fn value(setting: &SettingInfo, content: RunnerSettingContent) -> Option<Value> {
    match (setting.value, content) {
        (SettingValue::Text | SettingValue::Path | SettingValue::Variable, RunnerSettingContent::Text { text }) => {
            (!text.is_empty()).then_some(Value::String(text))
        }
        (SettingValue::OneOf { words }, RunnerSettingContent::Text { text }) => {
            words.contains(&text.as_str()).then_some(Value::String(text))
        }
        (SettingValue::Flag, RunnerSettingContent::Flag { on }) => Some(Value::Bool(on)),
        (SettingValue::List, RunnerSettingContent::List { items }) => {
            Some(Value::Array(items.into_iter().map(Value::String).collect()))
        }
        _ => None,
    }
}
