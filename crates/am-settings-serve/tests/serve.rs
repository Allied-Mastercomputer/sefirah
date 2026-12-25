//! The methods over a small harness: its defaults, a file of the person's and two of a project, in a folder of the test's
//! own.
#![allow(clippy::unwrap_used, reason = "a failed unwrap is the report")]

use am_host_util::FileEdits;
use am_remote::{host::Router, Catalog, WireError};
use am_session_api::WorkspaceId;
use am_settings_api::{SettingCounts, SettingShape};
use am_settings_serve::{choice, declared, register, Group, Layer, Setting, SettingsHost};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct Notes {
    folder: PathBuf,
    trusted: bool,
    changes: AtomicUsize,
}

impl Notes {
    fn new(name: &str) -> Notes {
        let folder = std::env::temp_dir().join(format!("am-settings-serve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        Notes { folder, trusted: true, changes: AtomicUsize::new(0) }
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.folder.join(file), text).unwrap();
    }

    fn text(&self, file: &str) -> String {
        std::fs::read_to_string(self.folder.join(file)).unwrap_or_default()
    }
}

impl SettingsHost for Notes {
    fn layers(&self, workspace: Option<&WorkspaceId>) -> Result<Vec<Layer>, WireError> {
        let mut layers = vec![
            Layer::built_in("defaults", "Built in", "Part of the program"),
            Layer::file("user", "This machine", self.folder.join("user.toml")),
        ];
        if workspace.is_some() {
            let project = Layer::file("project", "Project", self.folder.join("project.toml"));
            layers.push(if self.trusted { project } else { project.untrusted("not trusted yet") });
            layers.push(Layer::file("old", "Old file", self.folder.join("old.toml")).read_only("an older form"));
        }
        Ok(layers)
    }

    fn groups(&self, _: Option<&WorkspaceId>) -> Vec<Group> {
        let whole = SettingShape::Whole { min: Some(0), max: Some(9), unit: None };
        let cost = SettingShape::Number { min: Some(0.0), max: None, unit: Some("USD".into()) };
        let either = vec![choice("ask", "Ask me"), choice("fail", "Fail")];
        let server = |key: &str| {
            Setting::new(key, key, "The search server.", SettingShape::Text).without("words only").block("search")
        };
        let runs = vec![
            Setting::new("runs.retries", "Tries", "How often.", whole),
            Setting::new("runs.max_cost", "Cost", "The most.", cost).without("no limit"),
            Setting::new("runs.failed", "Failed", "Then.", SettingShape::OneOf { choices: either.clone() }),
            Setting::new("notify.command", "Notify", "Runs it.", SettingShape::Text)
                .without("nothing")
                .starts_program(),
            Setting::new("notify.key_env", "Key", "Its key.", SettingShape::Variable).without("none").needs_trust(),
        ];
        let notes = vec![
            Setting::new("notes.ask", "Ask", "First.", SettingShape::SomeOf { choices: either })
                .only_in(&["project"])
                .counts(SettingCounts::Now),
            Setting::new("notes.skip", "Skip", "Folders.", SettingShape::List),
            server("search.url"),
            server("search.model"),
        ];
        let group = |id: &str, settings| Group { id: id.into(), title: id.into(), about: "Some.".into(), settings };
        vec![group("runs", runs), group("notes", notes)]
    }

    fn defaults(&self, _: Option<&WorkspaceId>) -> toml::Table {
        "runs = { retries = 2, failed = 'ask' }\nnotes = { ask = [], skip = [] }".parse().unwrap()
    }

    fn problems(&self, workspace: Option<&WorkspaceId>, replaced: Option<(&Layer, &str)>) -> Vec<String> {
        let mut found = Vec::new();
        for layer in self.layers(workspace).unwrap() {
            let Some(path) = &layer.path else { continue };
            let text = match replaced {
                Some((changed, text)) if changed.id == layer.id => text.to_owned(),
                _ => std::fs::read_to_string(path).unwrap_or_default(),
            };
            let table: toml::Table = text.parse().unwrap_or_default();
            let search = table.get("search").and_then(|s| s.as_table()).map_or(0, toml::Table::len);
            if search == 1 {
                found.push(format!("{}: [search] needs url and model", layer.id));
            }
            if table.contains_key("wrong") {
                found.push(format!("{}: unknown key wrong", layer.id));
            }
        }
        found
    }

    fn edits(&self) -> FileEdits {
        FileEdits::new(self.folder.join("locks"))
    }

    fn changed(&self, _: Option<&WorkspaceId>) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }
}

fn call(notes: &Arc<Notes>, method: &str, args: &Value) -> Result<Value, (String, String)> {
    let router = register(Router::new(&am_settings_api::register(Catalog::new())), Arc::clone(notes) as _);
    answer(&router, method, args)
}

/// The answer of `router`; every call has a request id of its own, since a repeated one is answered from memory.
fn answer(router: &Router, method: &str, args: &Value) -> Result<Value, (String, String)> {
    static SENT: AtomicUsize = AtomicUsize::new(0);
    let mut args = args.clone();
    if let Some(id) = args.get_mut("request_id") {
        *id = json!(format!("r-{}", SENT.fetch_add(1, Ordering::Relaxed)));
    }
    router.call(method, args).map_err(|e| (e.code.as_str().to_owned(), e.message))
}

fn get(notes: &Arc<Notes>) -> Value {
    call(notes, "harness/settings/get", &json!({ "workspace": "garden" })).unwrap()
}

fn row(view: &Value, key: &str) -> Value {
    let mut rows = view["groups"].as_array().unwrap().iter().flat_map(|g| g["settings"].as_array().unwrap());
    rows.find(|row| row["key"] == key).unwrap().clone()
}

fn revision(view: &Value, layer: &str) -> Value {
    view["layers"].as_array().unwrap().iter().find(|l| l["id"] == layer).unwrap()["revision"].clone()
}

/// Changes `layer` from what the file holds now.
fn set(notes: &Arc<Notes>, layer: &str, changes: &Value) -> Result<Value, (String, String)> {
    let revision = revision(&get(notes), layer);
    let args = json!({
        "request_id": "r", "workspace": "garden", "layer": layer, "revision": revision, "changes": changes,
    });
    call(notes, "harness/settings/set", &args)
}

fn text(value: &str) -> Value {
    json!({ "kind": "text", "text": value })
}

#[test]
fn the_declarations_hold() {
    let notes = Notes::new("declared");
    assert_eq!(declared(&notes, Some(&WorkspaceId("garden".into()))), Vec::<String>::new());
    // without a workspace there is no project layer, and a setting of that layer alone says so
    assert_eq!(declared(&notes, None), ["notes.ask: project is not a layer with a file"]);
}

#[test]
fn each_value_says_where_it_comes_from() {
    let notes = Arc::new(Notes::new("read"));
    notes.write("user.toml", "[runs]\nretries = 3\nmax_cost = 2\n[notes]\nask = ['fail']\n");
    notes.write("project.toml", "[runs]\nretries = 5\nfailed = 'maybe'\n");
    let view = get(&notes);
    let retries = row(&view, "runs.retries");
    assert_eq!((&retries["value"]["number"], &retries["layer"]), (&json!(5), &json!("project")));
    assert_eq!(retries["default"]["number"], 2);
    let said: Vec<&Value> = retries["sources"].as_array().unwrap().iter().map(|s| &s["value"]["number"]).collect();
    assert_eq!(said, [3, 5]);
    assert_eq!(row(&view, "runs.max_cost")["value"], json!({ "kind": "number", "number": 2.0 }));
    let ask = row(&view, "notes.ask");
    assert_eq!((&ask["layer"], &ask["sources"], &ask["layers"]), (&Value::Null, &json!([]), &json!(["project"])));
    let failed = row(&view, "runs.failed");
    assert_eq!((&failed["value"], &failed["layer"]), (&Value::Null, &json!("project")));
    assert!(failed["problem"].as_str().unwrap().contains("maybe"));
    notes.write("user.toml", "[runs\n");
    let (code, message) = call(&notes, "harness/settings/get", &json!({})).unwrap_err();
    assert_eq!(code, "settings/refused");
    assert!(message.contains("user.toml"), "{message}");
}

#[test]
fn a_change_and_a_reset_keep_the_rest_of_the_file() {
    let notes = Arc::new(Notes::new("write"));
    notes.write("user.toml", "# mine\n[runs]\nretries = 3 # enough\n");
    let changes = json!([
        { "key": "runs.retries", "value": { "kind": "whole", "number": 4 } },
        { "key": "notes.skip", "value": { "kind": "list", "items": ["old", "tmp"] } },
    ]);
    let answer = set(&notes, "user", &changes).unwrap();
    let after = "# mine\n[runs]\nretries = 4 # enough\n\n[notes]\nskip = [\"old\", \"tmp\"]\n";
    assert_eq!(notes.text("user.toml"), after);
    assert_eq!(answer["revision"], revision(&get(&notes), "user"));
    set(&notes, "user", &json!([{ "key": "notes.skip", "value": null }])).unwrap();
    assert_eq!(notes.text("user.toml"), "# mine\n[runs]\nretries = 4 # enough\n");
    set(&notes, "project", &json!([{ "key": "runs.failed", "value": text("fail") }])).unwrap();
    assert_eq!(notes.text("project.toml"), "[runs]\nfailed = \"fail\"\n");
    assert_eq!(notes.changes.load(Ordering::Relaxed), 3);
}

#[test]
fn a_refused_change_writes_nothing() {
    let notes = Arc::new(Notes::new("refused"));
    let before = "[runs]\nretries = 3\n";
    notes.write("user.toml", before);
    let read = revision(&get(&notes), "user");
    notes.write("user.toml", "[runs]\nretries = 6\n");
    let args = json!({
        "request_id": "r", "workspace": "garden", "layer": "user", "revision": read,
        "changes": [{ "key": "runs.retries", "value": null }],
    });
    assert_eq!(call(&notes, "harness/settings/set", &args).unwrap_err().0, "settings/stale");
    notes.write("user.toml", before);
    let refused = |layer: &str, key: &str, value: Value| {
        set(&notes, layer, &json!([{ "key": key, "value": value }])).unwrap_err()
    };
    let whole = |number: i64| json!({ "kind": "whole", "number": number });
    for (key, value, says) in [
        ("runs.retries", whole(10), "at most 9"),
        ("runs.retries", text("3"), "a whole number"),
        ("runs.failed", text("maybe"), "one of ask, fail"),
        ("notify.key_env", text("sk-123"), "the name of an environment variable"),
        ("runs.nothing", whole(1), "no such setting"),
    ] {
        let (code, message) = refused("user", key, value);
        assert_eq!(code, "request/invalid", "{key}");
        assert!(message.starts_with(key) && message.contains(says), "{message}");
    }
    for (layer, key, says) in [
        ("user", "notify.command", "starts a program"),
        ("defaults", "search.url", "cannot be written"),
        ("old", "search.url", "an older form"),
        ("user", "search.url", "needs url and model"),
    ] {
        let (code, message) = refused(layer, key, text("x"));
        assert_eq!(code, "settings/refused", "{key}");
        assert!(message.contains(says), "{message}");
    }
    let (_, message) = refused("user", "notes.ask", json!({ "kind": "list", "items": ["ask"] }));
    assert!(message.contains("only from project"), "{message}");
    assert_eq!(set(&notes, "user", &json!([])).unwrap_err().0, "request/invalid");
    assert_eq!((notes.text("user.toml"), notes.changes.load(Ordering::Relaxed)), (before.to_owned(), 0));
}

#[test]
fn settings_that_belong_together_are_written_together() {
    let notes = Arc::new(Notes::new("block"));
    let both = json!([
        { "key": "search.url", "value": text("http://127.0.0.1") },
        { "key": "search.model", "value": text("small") },
    ]);
    set(&notes, "user", &both).unwrap();
    assert!(set(&notes, "user", &json!([{ "key": "search.url", "value": null }])).is_err());
    set(&notes, "user", &json!([{ "key": "search.url", "value": null }, { "key": "search.model", "value": null }]))
        .unwrap();
    assert_eq!(notes.text("user.toml"), "");
}

#[test]
fn an_untrusted_project_is_shown_and_not_read() {
    let mut notes = Notes::new("trust");
    notes.trusted = false;
    let notes = Arc::new(notes);
    notes.write("user.toml", "[notify]\nkey_env = 'MINE'\n");
    notes.write("project.toml", "[notify]\nkey_env = 'THEIRS'\ncommand = 'run'\n");
    let view = get(&notes);
    let key = row(&view, "notify.key_env");
    assert_eq!((&key["value"]["text"], &key["layer"]), (&json!("MINE"), &json!("user")));
    assert_eq!(key["sources"][1]["skipped"], true);
    assert_eq!(row(&view, "notify.command")["value"], Value::Null);
    let (_, message) = set(&notes, "project", &json!([{ "key": "notify.key_env", "value": text("X") }])).unwrap_err();
    assert!(message.contains("trust it first"), "{message}");
    set(&notes, "project", &json!([{ "key": "notify.key_env", "value": null }])).unwrap();
}

#[test]
fn what_was_wrong_before_does_not_stop_a_change() {
    let notes = Arc::new(Notes::new("broken"));
    notes.write("user.toml", "wrong = 1\n[search]\nurl = 'x'\n");
    assert_eq!(get(&notes)["problems"].as_array().unwrap().len(), 2);
    let changed = set(&notes, "user", &json!([{ "key": "search.model", "value": text("small") }])).unwrap();
    assert_eq!(changed["problems"], json!(["user: unknown key wrong"]));
}

/// The model settings of the same harness, in the same files.
struct Models(Arc<Notes>);

impl am_model_serve::ModelConfig for Models {
    fn layers(&self, _: Option<&WorkspaceId>) -> Result<Vec<am_model_serve::Layer>, WireError> {
        let runner = json!({ "runners": { "local": { "kind": "fake", "models": { "main": "medium" } } } });
        let defaults = serde_json::from_value(runner).unwrap();
        Ok(vec![
            am_model_serve::Layer::fixed("defaults", "Built in", defaults, "part of the program"),
            am_model_serve::Layer::file("user", "This machine", self.0.folder.join("user.toml")),
        ])
    }

    fn aliases(&self) -> Vec<am_model_api::ModelAlias> {
        Vec::new()
    }

    fn steps(&self) -> Vec<am_routing::Step> {
        Vec::new()
    }

    fn registry(&self) -> am_backend_router::Registry {
        am_backend_router::Registry::new().with(am_backend_testkit::FakeDriver::new())
    }

    fn env(&self) -> am_backend_proto::Env {
        am_backend_proto::Env::new()
    }

    fn scratch(&self) -> PathBuf {
        self.0.folder.join("scratch")
    }

    fn edits(&self) -> FileEdits {
        self.0.edits()
    }
}

#[test]
fn the_model_group_and_this_one_share_the_revision_of_a_file() {
    let notes = Arc::new(Notes::new("shared"));
    notes.write("user.toml", "[runs]\nretries = 3\n");
    let catalog = am_model_api::register(am_settings_api::register(Catalog::new()));
    let router = register(Router::new(&catalog), Arc::clone(&notes) as _);
    let router = am_model_serve::register(router, Arc::new(Models(Arc::clone(&notes))));
    let read = answer(&router, "harness/settings/get", &json!({})).unwrap();
    let first = revision(&read, "user");
    let runner = |revision: &Value| {
        let change = json!({ "max_concurrent": 2 });
        let args = json!({
            "request_id": "r", "layer": "user", "revision": revision, "runner": "local", "change": change,
        });
        answer(&router, "harness/model/set-runner", &args)
    };
    let second = runner(&first).unwrap()["revision"].clone();
    let retries = |revision: &Value| {
        let changes = json!([{ "key": "runs.retries", "value": null }]);
        let args = json!({ "request_id": "r", "layer": "user", "revision": revision, "changes": changes });
        answer(&router, "harness/settings/set", &args)
    };
    assert_eq!(retries(&first).unwrap_err().0, "settings/stale");
    retries(&second).unwrap();
    assert_eq!(runner(&second).unwrap_err().0, "settings/stale");
    assert_eq!(notes.text("user.toml").trim_start(), "[runners.local]\nmax_concurrent = 2\n");
}
