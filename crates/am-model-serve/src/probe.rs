//! Looking at a runner: whether it can run, which models it has, and one short call through it.

use crate::read::{key, known};
use crate::scope::{invalid, runner_id, Scope};
use crate::Served;
use am_backend_proto::{
    Alias, CallError, Cancel, DriverError, Event, Exit, Instance, InstanceId, Message, ModelRequest, Policy, Request,
    Run,
};
use am_model_api::{
    ModelErrorCode, ModelTestParams, RunnerHealth, RunnerId, RunnerModels, RunnerOffer, RunnerState, RunnerTest,
};
use am_remote::WireError;
use am_routing::Runner;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The prompt of a test call.
const PROMPT: &str = "Reply with the single word: ok";
/// How long a test call may take.
const PATIENCE: Duration = Duration::from_secs(120);

/// The runner a client names.
pub(crate) fn find<'s>(scope: &'s Scope, id: &RunnerId) -> Result<(InstanceId, &'s Runner), WireError> {
    let id = runner_id(id)?;
    let runner =
        scope.merged.runner(&id).ok_or_else(|| ModelErrorCode::RunnerNotFound.error(format!("no runner {id}")))?;
    Ok((id, runner))
}

/// The instance of a runner whose kind has a driver.
fn instance(scope: &Scope, id: &InstanceId, runner: &Runner) -> Option<Result<Arc<dyn Instance>, DriverError>> {
    let driver = scope.registry.get(runner.kind()?)?;
    Some(driver.create(id.clone(), &runner.settings(), &scope.env))
}

pub(crate) fn health(scope: &Scope, id: &InstanceId, runner: &Runner) -> RunnerHealth {
    if runner.is_host() {
        let host = runner.host().unwrap_or("another harness");
        return RunnerHealth { state: RunnerState::OnCall, detail: Some(format!("runs when {host} calls")) };
    }
    let unusable = |detail: String| RunnerHealth { state: RunnerState::Unusable, detail: Some(detail) };
    match instance(scope, id, runner) {
        Some(Ok(instance)) => {
            let health = instance.health();
            let state = if health.usable() { RunnerState::Ready } else { RunnerState::Unusable };
            RunnerHealth { state, detail: health.detail.or(health.version) }
        }
        Some(Err(e)) => unusable(e.to_string()),
        None => {
            let kind = runner.kind().unwrap_or("none");
            let Some(info) = scope.chat.iter().find(|i| i.kind == kind) else {
                let kinds: Vec<&str> = known(&scope.registry.infos(), &scope.chat).iter().map(|i| i.kind).collect();
                return unusable(format!("its kind is {kind}; the kinds here are {}", kinds.join(", ")));
            };
            if let Some(missing) = info.settings.iter().find(|s| s.required && !runner.settings.contains_key(s.key)) {
                return unusable(format!("{} is not set", missing.key));
            }
            match key(info, runner, scope) {
                Some(key) if !key.set => unusable(format!("{} is not set", key.variable)),
                _ => RunnerHealth { state: RunnerState::Ready, detail: None },
            }
        }
    }
}

pub(crate) fn models(scope: &Scope, id: &InstanceId, runner: &Runner) -> RunnerModels {
    let offers = runner.offers();
    let told = instance(scope, id, runner)
        .and_then(Result::ok)
        .filter(|i| i.capabilities().list_models)
        .and_then(|i| i.models().ok())
        // an instance that cannot tell its models gives none
        .filter(|models| !models.is_empty());
    let complete = told.is_some();
    let mut models: Vec<RunnerOffer> = told
        .into_iter()
        .flatten()
        .map(|m| RunnerOffer { routable: offers.contains(&m.id), model: m.id, label: m.label })
        .collect();
    for model in offers {
        if !models.iter().any(|m| m.model == model) {
            models.push(RunnerOffer { model, label: None, routable: true });
        }
    }
    RunnerModels { models, complete }
}

/// Why a test call came to nothing; the client reads the text.
#[derive(Debug, thiserror::Error)]
enum Silence {
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Call(#[from] CallError),
    #[error("{folder}: {source}")]
    Folder { folder: String, source: std::io::Error },
    #[error("no answer after {} s", PATIENCE.as_secs())]
    TimedOut,
    #[error("{0}")]
    Ended(String),
}

pub(crate) fn test(s: &Served, p: ModelTestParams) -> Result<RunnerTest, WireError> {
    let scope = Scope::read(s.config.as_ref(), p.workspace.as_ref())?;
    let (id, runner) = find(&scope, &p.runner)?;
    if runner.is_host() {
        return Err(invalid(format!(
            "runner {id} runs only when another harness calls; it cannot be tested from here"
        )));
    }
    let offers = runner.offers();
    let model = match p.model {
        Some(model) if offers.contains(&model) => model,
        Some(model) => return Err(invalid(format!("runner {id} does not offer {model} ({})", offers.join(", ")))),
        None => offers.into_iter().next().ok_or_else(|| invalid(format!("runner {id} offers no model")))?,
    };
    let started = Instant::now();
    let said = match instance(&scope, &id, runner) {
        Some(Ok(instance)) => through(s, instance.as_ref(), &id, &model),
        Some(Err(e)) => Err(e.into()),
        None => match s.config.client(runner.kind().unwrap_or_default(), &id, &runner.settings()) {
            Some(Ok(client)) => {
                let mut request = ModelRequest::new(model.clone());
                request.messages.push(Message::User { text: PROMPT.into() });
                client.call(&request, &Cancel::new(), &mut |_| {}).map(|end| end.reply.text).map_err(Silence::from)
            }
            Some(Err(e)) => Err(e.into()),
            None => {
                let why = health(&scope, &id, runner).detail;
                Err(Silence::Ended(why.unwrap_or_else(|| "this host cannot call it".into())))
            }
        },
    };
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (reply, error) = match said {
        Ok(text) => (Some(text.trim().to_string()).filter(|t| !t.is_empty()), None),
        Err(e) => (None, Some(e.to_string())),
    };
    Ok(RunnerTest { ok: error.is_none(), model, latency_ms, reply, error })
}

/// One run with no tools on `instance`.
fn through(s: &Served, instance: &dyn Instance, id: &InstanceId, model: &str) -> Result<String, Silence> {
    let folder = s.config.scratch();
    std::fs::create_dir_all(&folder)
        .map_err(|source| Silence::Folder { folder: folder.display().to_string(), source })?;
    let alias = Alias::new("test").map_err(|e| Silence::Ended(e.to_string()))?;
    let helper = folder.join(format!("model-test-{id}"));
    let mut request = Request::new(PROMPT, alias, folder, helper.clone());
    // a program that cannot cap its turns is asked anyway: the prompt gives it nothing to go on with
    let max_turns = instance.capabilities().turn_cap.then_some(1);
    request.policy = Policy { max_turns, ..Policy::default() };
    request.timeout = Some(PATIENCE);
    request.label = "model.test".into();
    let mut text = String::new();
    let ran = instance.run(&Run { request: &request, instance: id, model, effort: None }, &Cancel::new(), &mut |e| {
        if let Event::Text { text: t } = e {
            text.push_str(&t);
        }
    });
    let _ = std::fs::remove_dir_all(helper);
    match ran {
        Ok(report) => match (report.error, report.exit) {
            (None, Exit::Code(0)) => Ok(text),
            (Some(why), _) | (None, Exit::Crashed(why)) => Err(Silence::Ended(why)),
            (None, Exit::TimedOut) => Err(Silence::TimedOut),
            (None, exit) => Err(Silence::Ended(format!("the program ended badly ({exit:?})"))),
        },
        Err(e) => Err(e.into()),
    }
}
