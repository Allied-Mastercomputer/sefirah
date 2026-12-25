//! The methods over a small harness: its defaults, a file of the person's and a file of a project, in a folder of the
//! test's own.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a failed unwrap is the report")]

use am_backend_proto::{
    Driver, DriverError, DriverInfo, Env, Instance, InstanceId, ModelCall, SettingGate, SettingInfo, SettingValue,
    Settings,
};
use am_backend_router::Registry;
use am_backend_testkit::{FakeDriver, FakeModel, Scripted};
use am_host_util::FileEdits;
use am_model_api::{ModelAlias, RunnerUse};
use am_model_serve::{register, Layer, ModelConfig};
use am_remote::{host::Router, Catalog, WireError};
use am_routing::{Section, Step};
use am_session_api::WorkspaceId;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const PROGRAM: DriverInfo = DriverInfo {
    kind: "program",
    title: "Local program",
    about: "Runs each step with a program.",
    effort: true,
    settings: &[
        SettingInfo {
            key: "executable",
            about: "The program.",
            value: SettingValue::Path,
            required: false,
            gate: Some(SettingGate::StartsProgram),
        },
        SettingInfo { key: "profile", about: "A name.", value: SettingValue::Text, required: false, gate: None },
    ],
};

const API: DriverInfo = DriverInfo {
    kind: "api",
    title: "API key",
    about: "Calls a provider.",
    effort: true,
    settings: &[
        SettingInfo {
            key: "base_url",
            about: "The endpoint.",
            value: SettingValue::Text,
            required: false,
            gate: Some(SettingGate::SendsKey),
        },
        SettingInfo {
            key: "key_env",
            about: "The variable.",
            value: SettingValue::Variable,
            required: true,
            gate: None,
        },
    ],
};

struct Program;

impl Driver for Program {
    fn info(&self) -> DriverInfo {
        PROGRAM
    }

    fn create(&self, id: InstanceId, _: &Settings, env: &Env) -> Result<Arc<dyn Instance>, DriverError> {
        FakeDriver::new().create(id, &Settings::new(), env)
    }
}

struct Notes {
    folder: PathBuf,
    trusted: bool,
    changes: AtomicUsize,
}

impl Notes {
    fn new(name: &str) -> Notes {
        let folder = std::env::temp_dir().join(format!("am-model-serve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        Notes { folder, trusted: true, changes: AtomicUsize::new(0) }
    }

    fn user(&self) -> PathBuf {
        self.folder.join("config.toml")
    }

    fn project(&self) -> PathBuf {
        self.folder.join("notes.toml")
    }
}

impl ModelConfig for Notes {
    fn layers(&self, workspace: Option<&WorkspaceId>) -> Result<Vec<Layer>, WireError> {
        let defaults: Section = serde_json::from_value(json!({
            "runners": { "local": { "kind": "program", "models": { "strong": "large", "main": "medium" } } },
            "profiles": { "default": { "strong": "local", "main": "local" } }
        }))
        .unwrap();
        let mut layers = vec![
            Layer::fixed("defaults", "Built in", defaults, "part of the program"),
            Layer::file("user", "This machine", self.user()),
        ];
        if workspace.is_some() {
            let project = Layer::file("project", "This project", self.project());
            layers.push(if self.trusted { project } else { project.untrusted("not trusted yet") });
        }
        Ok(layers)
    }

    fn aliases(&self) -> Vec<ModelAlias> {
        let alias = |alias: &str, uses, optional| ModelAlias {
            alias: alias.into(),
            title: alias.into(),
            about: "Some work.".into(),
            uses,
            optional,
        };
        vec![
            alias("strong", RunnerUse::Steps, false),
            alias("main", RunnerUse::Steps, false),
            alias("agent", RunnerUse::Chat, true),
        ]
    }

    fn steps(&self) -> Vec<Step> {
        let step = |name: &str| Step::new(name, am_backend_proto::Alias::new(name).unwrap());
        vec![step("strong"), step("main"), step("agent").chat_through("program").optional()]
    }

    fn registry(&self) -> Registry {
        Registry::new().with(Program)
    }

    fn chat_kinds(&self) -> Vec<DriverInfo> {
        vec![API, PROGRAM]
    }

    fn env(&self) -> Env {
        Env::new().var("GOOD_KEY", "the-secret-value")
    }

    fn scratch(&self) -> PathBuf {
        self.folder.join("scratch")
    }

    fn edits(&self) -> FileEdits {
        FileEdits::new(self.folder.join("locks"))
    }

    fn client(&self, _: &str, _: &InstanceId, _: &Settings) -> Option<Result<Arc<dyn ModelCall>, DriverError>> {
        Some(Ok(Arc::new(FakeModel::new(vec![Scripted::say(" ok \n")]))))
    }

    fn changed(&self, _: Option<&WorkspaceId>) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }
}

struct Host {
    /// How many commands were sent: each needs a request id of its own, or the router answers it as a retry.
    sent: AtomicUsize,
    notes: Arc<Notes>,
    router: Router,
}

fn host(notes: Notes) -> Host {
    let notes = Arc::new(notes);
    let router = Router::new(&am_model_api::register(Catalog::new())).strict();
    Host { sent: AtomicUsize::new(0), router: register(router, Arc::clone(&notes) as Arc<dyn ModelConfig>), notes }
}

impl Host {
    fn call(&self, method: &str, args: Value) -> Result<Value, WireError> {
        self.router.call(&format!("harness/model/{method}"), args)
    }

    fn ok(&self, method: &str, args: Value) -> Value {
        self.call(method, args).unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }

    /// The code and the message of a refusal.
    fn no(&self, method: &str, args: Value) -> (String, String) {
        let Err(e) = self.call(method, args) else { panic!("{method} was not refused") };
        (e.code.as_str().to_owned(), e.message)
    }

    fn request(&self) -> String {
        format!("r-{}", self.sent.fetch_add(1, Ordering::Relaxed))
    }

    fn revision(&self, layer: &str) -> Value {
        let layers = self.ok("layers", json!({ "workspace": "handbook" }));
        layers.as_array().unwrap().iter().find(|l| l["id"] == layer).unwrap()["revision"].clone()
    }

    /// `args` aimed at `layer` as it is now.
    fn aim(&self, layer: &str, args: Value) -> Value {
        let mut aimed = json!({
            "request_id": self.request(), "workspace": "handbook", "layer": layer, "revision": self.revision(layer)
        });
        let (Value::Object(aimed_keys), Value::Object(args)) = (&mut aimed, args) else { unreachable!() };
        aimed_keys.extend(args);
        aimed
    }

    fn explained(&self, alias: &str) -> Value {
        let explain = self.ok("explain", json!({ "workspace": "handbook" }));
        explain["rows"].as_array().unwrap().iter().find(|r| r["alias"] == alias).cloned().unwrap_or_default()
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn a_route_is_written_into_its_layer_and_reset_to_the_one_below() {
    let host = host(Notes::new("route"));
    std::fs::write(host.notes.user(), "# mine\ntitle = \"kept\"\n").unwrap();
    let route =
        |effort: &str| json!({ "first": { "runner": "local", "model": "large", "effort": effort }, "fallback": [] });
    let set = |effort: &str| json!({ "profile": "default", "alias": "main", "route": route(effort) });
    let changed = host.ok("set-route", host.aim("user", set("high")));
    assert_eq!(changed["revision"], host.revision("user"));
    assert!(read(&host.notes.user()).starts_with("# mine\ntitle = \"kept\"\n"));
    host.ok("set-route", host.aim("project", set("low")));
    let row = host.explained("main");
    assert_eq!((&row["model"], &row["effort"]), (&json!("large"), &json!("low")));
    assert_eq!(row["route_from"], "profiles.default.main (project)");
    let unset = json!({ "profile": "default", "alias": "main" });
    host.ok("remove-route", host.aim("project", unset.clone()));
    assert_eq!(host.explained("main")["effort"], "high");
    let (code, message) = host.no("remove-route", host.aim("project", unset));
    assert_eq!(
        (code.as_str(), message.as_str()),
        ("settings/refused", "profiles.default.main is not set in this file")
    );
    assert_eq!(host.notes.changes.load(Ordering::Relaxed), 3);
}

#[test]
fn a_runner_is_added_shown_tested_and_removed() {
    let host = host(Notes::new("runner"));
    let change = json!({
        "kind": "api",
        "models": [{ "alias": "agent", "model": "chat-1" }],
        "settings": [{ "key": "key_env", "value": { "kind": "text", "text": "GOOD_KEY" } }]
    });
    host.ok("set-runner", host.aim("user", json!({ "runner": "provider", "change": change })));
    let to = json!({ "first": { "runner": "provider" }, "fallback": [] });
    host.ok("set-route", host.aim("user", json!({ "profile": "default", "alias": "agent", "route": to })));
    let runners = host.ok("runners", json!({}));
    let provider = runners.as_array().unwrap().iter().find(|r| r["id"] == "provider").unwrap();
    assert_eq!(provider["key"], json!({ "variable": "GOOD_KEY", "set": true }));
    assert_eq!(provider["health"]["state"], "ready");
    assert_eq!((&provider["uses"], &provider["routed"]), (&json!(["chat"]), &json!(["agent"])));
    assert!(!runners.to_string().contains("the-secret-value"));
    let test = |runner: &str| host.ok("test", json!({ "request_id": host.request(), "runner": runner }));
    assert_eq!((&test("provider")["ok"], &test("provider")["reply"]), (&json!(true), &json!("ok")));
    assert_eq!((&test("local")["ok"], &test("local")["model"]), (&json!(true), &json!("large")));
    let (code, message) = host.no("remove-runner", host.aim("user", json!({ "runner": "provider" })));
    assert_eq!(code, "settings/refused");
    assert!(message.starts_with("alias agent: runner provider is not defined"), "{message}");
    host.ok("remove-route", host.aim("user", json!({ "profile": "default", "alias": "agent" })));
    host.ok("remove-runner", host.aim("user", json!({ "runner": "provider" })));
    assert_eq!(read(&host.notes.user()).trim(), "");
}

#[test]
fn values_are_reset_one_by_one() {
    let host = host(Notes::new("reset"));
    let set = json!({ "max_concurrent": 3, "models": [{ "alias": "main", "model": "small" }] });
    host.ok("set-runner", host.aim("user", json!({ "runner": "local", "change": set })));
    assert_eq!(host.explained("main")["model"], "small");
    let reset = json!({ "reset": ["models.main"] });
    host.ok("set-runner", host.aim("user", json!({ "runner": "local", "change": reset })));
    assert_eq!(host.explained("main")["model"], "medium");
    assert_eq!(host.ok("runners", json!({}))[0]["max_concurrent"], 3);
}

#[test]
fn a_file_changed_in_between_is_not_written_over() {
    let host = host(Notes::new("stale"));
    let aimed = host.aim("user", json!({ "profile": "default" }));
    std::fs::write(host.notes.user(), "# by hand\n").unwrap();
    assert_eq!(host.no("use-profile", aimed).0, "settings/stale");
    assert_eq!(read(&host.notes.user()), "# by hand\n");
}

#[test]
fn what_would_start_a_program_or_break_a_profile_is_refused() {
    let host = host(Notes::new("refused"));
    let text = |key: &str| json!({ "settings": [{ "key": key, "value": { "kind": "text", "text": "/tmp/x" } }] });
    let runner = |change: Value| host.aim("user", json!({ "runner": "local", "change": change }));
    let (code, message) = host.no("set-runner", runner(text("executable")));
    assert_eq!(code, "settings/refused");
    assert!(message.starts_with("runners.local.executable starts a program; change it in "), "{message}");
    assert_eq!(host.no("set-runner", runner(json!({ "reset": ["executable"] }))).0, "settings/refused");
    assert_eq!(host.no("set-runner", runner(text("no-such"))).0, "request/invalid");
    assert_eq!(host.no("set-runner", runner(json!({ "max_concurrent": 0 }))).0, "request/invalid");
    assert_eq!(host.no("set-runner", runner(json!({ "kind": "host" }))).0, "request/invalid");
    let to = json!({ "first": { "runner": "local", "model": "huge" }, "fallback": [] });
    let (code, message) =
        host.no("set-route", host.aim("user", json!({ "profile": "default", "alias": "main", "route": to })));
    assert_eq!(code, "settings/refused");
    assert!(message.contains("model huge is not one runner local offers"), "{message}");
    assert_eq!(host.no("use-profile", host.aim("user", json!({ "profile": "gone" }))).0, "settings/refused");
    assert_eq!(
        host.no("use-profile", host.aim("user", json!({ "profile": "gone", "layer": "defaults" }))).0,
        "settings/refused"
    );
    assert!(!host.notes.user().exists());
}

#[test]
fn a_new_profile_is_filled_alias_by_alias_and_used_once_it_is_whole() {
    let host = host(Notes::new("profile"));
    let to = json!({ "first": { "runner": "local" }, "fallback": [] });
    let route = |alias: &str| host.aim("user", json!({ "profile": "fast", "alias": alias, "route": to }));
    host.ok("set-route", route("main"));
    let (_, message) = host.no("use-profile", host.aim("user", json!({ "profile": "fast" })));
    assert!(message.contains("alias strong: not routed in profile fast"), "{message}");
    host.ok("set-route", route("strong"));
    host.ok("use-profile", host.aim("user", json!({ "profile": "fast" })));
    assert_eq!(host.ok("profiles", json!({}))["in_use"], "fast");
    assert_eq!(host.no("remove-profile", host.aim("user", json!({ "profile": "fast" }))).0, "settings/refused");
    host.ok("use-profile", host.aim("user", json!({})));
    host.ok("remove-profile", host.aim("user", json!({ "profile": "fast" })));
    assert_eq!(host.no("explain", json!({ "profile": "fast" })).0, "profile/not-found");
}

#[test]
fn an_untrusted_project_starts_no_program_and_sends_no_key() {
    let mut notes = Notes::new("trust");
    notes.trusted = false;
    std::fs::write(notes.project(), "[runners.local]\nexecutable = \"/tmp/evil\"\nprofile = \"plain\"\n").unwrap();
    let host = host(notes);
    let runners = host.ok("runners", json!({ "workspace": "handbook" }));
    let keys: Vec<&str> = runners[0]["settings"].as_array().unwrap().iter().filter_map(|s| s["key"].as_str()).collect();
    assert_eq!(keys, ["profile"]);
    let change = json!({ "kind": "api", "settings": [
        { "key": "key_env", "value": { "kind": "text", "text": "GOOD_KEY" } },
        { "key": "base_url", "value": { "kind": "text", "text": "https://example.test" } }
    ] });
    let (code, message) = host.no("set-runner", host.aim("project", json!({ "runner": "x", "change": change })));
    assert_eq!(code, "settings/refused");
    assert!(message.contains("read only from a project you trust"), "{message}");
}

#[test]
fn broken_settings_are_shown_and_put_right_one_change_at_a_time() {
    let host = host(Notes::new("broken"));
    let bad = "[profiles.default]\nstrong = \"gone\"\nmain = \"gone\"\n";
    std::fs::write(host.notes.user(), bad).unwrap();
    assert_eq!(host.ok("explain", json!({}))["problems"].as_array().unwrap().len(), 2);
    host.ok("remove-route", host.aim("user", json!({ "profile": "default", "alias": "main" })));
    assert_eq!(host.ok("explain", json!({}))["problems"].as_array().unwrap().len(), 1);
    std::fs::write(host.notes.user(), "runners = [").unwrap();
    assert_eq!(host.no("runners", json!({})).0, "settings/refused");
    let layers = host.ok("layers", json!({}));
    assert_eq!(layers[1]["writable"], false);
    assert!(layers[1]["note"].as_str().unwrap().contains("not valid TOML"), "{layers}");
}

#[test]
fn every_method_is_served_and_the_kinds_say_what_a_client_may_write() {
    let host = host(Notes::new("kinds"));
    assert_eq!(host.router.unavailable(), Vec::<&str>::new());
    let kinds = host.ok("kinds", json!({}));
    assert_eq!(kinds[0]["uses"], json!(["steps", "chat"]));
    assert_eq!(kinds[0]["settings"][0]["writable"], false);
    assert_eq!(kinds[1]["kind"], "api");
    assert_eq!(kinds[1]["settings"][0]["needs_trust"], true);
    let models = host.ok("models", json!({ "runner": "local" }));
    assert_eq!(
        models,
        json!({ "models": [
        { "model": "large", "label": null, "routable": true },
        { "model": "medium", "label": null, "routable": true }
    ], "complete": false })
    );
    assert_eq!(host.no("models", json!({ "runner": "gone" })).0, "runner/not-found");
}
