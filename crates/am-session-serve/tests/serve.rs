//! The session methods through a host router, as a server calls them: JSON in, JSON out, over a scripted model.

#![allow(clippy::unwrap_used, clippy::panic, reason = "test code: a failure is the test's report")]

use am_agent_loop::{Gate, LoopConfig, ToolHost, ToolInfo, ToolOutput};
use am_backend_proto::{Cancel, Env, Section, ToolCall};
use am_backend_testkit::{FakeModel, Scripted};
use am_remote::host::{Next, Router};
use am_remote::{Catalog, ErrorCode, WireError};
use am_session_api::{WorkRef, WorkspaceId};
use am_session_host::store::Store;
use am_session_host::views::{Attached, UnitSource};
use am_session_host::{
    AgentError, AgentMaker, Link, McpSource, Parts, Ports, Profile, Sessions, SystemClock, VisibleFiles, Way,
    WholeFiles,
};
use am_session_serve::Workspaces;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct NoTools;

impl ToolHost for NoTools {
    fn tools(&self) -> Vec<ToolInfo> {
        Vec::new()
    }

    fn gate(&self, _: &ToolCall) -> Gate {
        Gate::Run
    }

    fn run(&self, _: &ToolCall, _: &Cancel) -> ToolOutput {
        ToolOutput::ok(String::new())
    }
}

struct Maker(FakeModel);

impl AgentMaker for Maker {
    fn make(&self, _: Option<&Path>, link: &Link) -> Result<Parts, AgentError> {
        let config = LoopConfig::new(link.settings.model.clone().unwrap_or_else(|| "fake".into()));
        Ok(Parts {
            way: Way::Api(Arc::new(self.0.clone())),
            tools: Arc::new(NoTools),
            prompt: Arc::new(vec![Section::new("agent", "a helpful assistant")]),
            context: None,
            config,
            texts: Arc::new(str::to_string),
        })
    }

    /// A workspace keeps a memory and may name tool servers: in `own.json`, the person's, and in `.mcp.json`, the
    /// project's, trusted once a file `trusted` is there. The sessions without a workspace have neither.
    fn profile(&self, workspace: Option<&Path>) -> Profile {
        let memory = workspace.map(|w| w.join("memory.md"));
        let mcp = workspace.map_or_else(Vec::new, |w| {
            let trusted = w.join("trusted").exists();
            vec![McpSource::own(w.join("own.json")), McpSource::project(w.join(".mcp.json"), trusted)]
        });
        let mcp_env = Env::new().var("PATH", std::env::var("PATH").unwrap()).var("KEY", "sk-variable");
        Profile { models: vec!["fake".into()], memory, mcp, mcp_env, ..Profile::default() }
    }
}

/// Workspaces are folders under the root; a `note` unit is a file of its workspace.
struct Folders(PathBuf);

impl Workspaces for Folders {
    fn path(&self, id: &WorkspaceId) -> Result<PathBuf, WireError> {
        let path = self.0.join(&id.0);
        if path.is_dir() {
            Ok(path)
        } else {
            Err(WireError::new(ErrorCode::REQUEST_INVALID, format!("no workspace {}", id.0)))
        }
    }

    fn id(&self, stored: &str) -> WorkspaceId {
        WorkspaceId(stored.to_owned())
    }

    fn attach(&self, unit: &WorkRef) -> Result<Attached, WireError> {
        if unit.kind != "note" {
            return Err(WireError::new(ErrorCode::REQUEST_INVALID, format!("no unit kind {}", unit.kind)));
        }
        let text = std::fs::read_to_string(self.path(&unit.workspace)?.join(&unit.key))
            .map_err(|e| WireError::new(ErrorCode::REQUEST_INVALID, e.to_string()))?;
        let source = UnitSource { kind: unit.kind.clone(), workspace: unit.workspace.0.clone(), key: unit.key.clone() };
        Ok(Attached { label: unit.label.clone(), text, source: Some(source) })
    }

    fn model(&self, model: &str) -> (String, Option<String>) {
        (format!("backend-of-{model}"), None)
    }
}

/// A memory of three entries: two from before the time and the session were kept, and one with both.
const NOTED: &str = "- short answers\n- metric units\n- no emoji <!-- at=2026-12-27T08:00:00+07:00 session=s1 -->\n";

fn router(script: Vec<Scripted>) -> Router {
    router_at(script).0
}

/// The router and the folder its workspaces are in.
fn router_at(script: Vec<Scripted>) -> (Router, PathBuf) {
    static N: AtomicU32 = AtomicU32::new(0);
    let root = std::env::temp_dir().join(format!(
        "session-serve-tests-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("ws")).unwrap();
    std::fs::write(root.join("ws/plan.md"), "the plan").unwrap();
    std::fs::create_dir_all(root.join("noted")).unwrap();
    std::fs::write(root.join("noted/memory.md"), NOTED).unwrap();
    let ports = Ports {
        clock: Arc::new(SystemClock),
        diff: Arc::new(WholeFiles),
        watched: Arc::new(VisibleFiles::default()),
        hooks: Vec::new(),
    };
    let sessions =
        Sessions::new(&root, Store::at(&root.join(".sessions")), Arc::new(Maker(FakeModel::new(script))), ports);
    let catalog = am_session_api::register(Catalog::new());
    let router = am_session_serve::register(Router::new(&catalog), sessions, Arc::new(Folders(root.clone()))).strict();
    (router, root)
}

fn call(router: &Router, method: &str, args: Value) -> Value {
    router.call(method, args).unwrap_or_else(|e| panic!("{method}: {e}"))
}

fn open(router: &Router, title: &str) -> String {
    let row = call(router, "harness/session/open", json!({ "request_id": title, "title": title, "workspace": "ws" }));
    assert_eq!(row["workspace"], "ws");
    row["info"]["id"].as_str().unwrap().to_owned()
}

/// Stream items until one matches `done` (included).
fn until(items: &am_remote::host::Feed<Value>, done: impl Fn(&Value) -> bool) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = Vec::new();
    loop {
        match items.next(deadline.saturating_duration_since(Instant::now())) {
            Next::Item(item) => {
                let stop = done(&item);
                seen.push(item);
                if stop {
                    return seen;
                }
            }
            other => panic!("no matching item ({other:?}); got {seen:?}"),
        }
    }
}

fn is_turn_end(item: &Value) -> bool {
    item["type"] == "event" && item["event"]["type"] == "turn_end"
}

#[test]
fn every_session_method_is_served() {
    assert_eq!(router(Vec::new()).unavailable(), Vec::<&str>::new());
}

#[test]
fn sessions_are_opened_listed_paged_and_managed() {
    let r = router(Vec::new());
    let a = open(&r, "first");
    let b = open(&r, "second");
    let page = call(&r, "harness/session/list", json!({ "limit": 1 }));
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let next = page["next"].as_str().unwrap().to_owned();
    let rest = call(&r, "harness/session/list", json!({ "cursor": next }));
    assert_eq!(rest["items"].as_array().unwrap().len(), 1);
    assert!(rest.get("next").is_none());

    call(&r, "harness/session/rename", json!({ "request_id": "r1", "session": a, "title": "renamed" }));
    call(&r, "harness/session/pin", json!({ "request_id": "r2", "session": a, "pinned": true }));
    let rows = call(&r, "harness/session/list", json!({ "workspace": "ws" }));
    assert_eq!(rows["items"][0]["info"]["title"], "renamed");
    assert_eq!(rows["items"][0]["pinned"], true);
    let found = call(&r, "harness/session/list", json!({ "query": "second" }));
    assert_eq!(found["items"][0]["info"]["id"], b.as_str());

    call(&r, "harness/session/delete", json!({ "request_id": "r3", "session": b }));
    let gone = r.call("harness/session/rename", json!({ "request_id": "r4", "session": b, "title": "x" })).unwrap_err();
    assert_eq!(gone.code.as_str(), "session/not-found");
    let bad = r
        .call("harness/session/open", json!({ "request_id": "r5", "title": "t", "workspace": "nowhere" }))
        .unwrap_err();
    assert_eq!(bad.code, ErrorCode::REQUEST_INVALID);
}

#[test]
fn settings_choices_commands_and_usage() {
    let r = router(Vec::new());
    let id = open(&r, "tuned");
    let set = call(
        &r,
        "harness/session/configure",
        json!({ "request_id": "c1", "session": id, "settings": { "model": "fake", "effort": "high", "mode": "plan" } }),
    );
    assert_eq!(set, json!({ "model": "fake", "effort": "high", "mode": "plan" }));
    let choices = call(&r, "harness/session/choices", json!({ "session": id }));
    assert_eq!(choices["models"][0], json!({ "name": "fake", "backend": "backend-of-fake", "summary": null }));
    let commands = call(&r, "harness/session/commands", json!({ "session": id }));
    assert!(commands.as_array().unwrap().iter().any(|c| c["name"] == "retry"));
    let usage = call(&r, "harness/session/usage", json!({ "session": id }));
    assert_eq!(usage["turns"], json!([]));
}

#[test]
fn the_memory_of_a_workspace_is_listed_and_forgotten_by_entry() {
    let r = router(Vec::new());
    let list = || call(&r, "harness/session/memory", json!({ "workspace": "noted" }))["entries"].clone();
    let texts = || list().as_array().unwrap().iter().map(|e| e["text"].clone()).collect::<Vec<_>>();
    let before = list();
    assert_eq!(texts(), ["short answers", "metric units", "no emoji"]);
    assert_eq!((&before[0]["at"], &before[0]["session"]), (&Value::Null, &Value::Null));
    assert_eq!((&before[2]["at"], &before[2]["session"]), (&json!("2026-12-27T08:00:00+07:00"), &json!("s1")));

    // the ids of one listing hold while entries go: the second removes its own entry, not the one now in its place
    let forget = |request: &str, workspace: &str, entry: &Value| {
        r.call("harness/session/forget", json!({ "request_id": request, "workspace": workspace, "entry": entry }))
    };
    assert_eq!(forget("m1", "noted", &before[0]["id"]).unwrap(), json!({ "request_id": "m1" }));
    forget("m2", "noted", &before[1]["id"]).unwrap();
    assert_eq!(texts(), ["no emoji"]);
    assert_eq!(list()[0], before[2]);
    assert_eq!(forget("m3", "noted", &before[0]["id"]).unwrap_err().code.as_str(), "memory/not-found");
    assert_eq!(forget("m4", "nowhere", &before[2]["id"]).unwrap_err().code, ErrorCode::REQUEST_INVALID);

    let empty = call(&r, "harness/session/memory", json!({ "workspace": "ws" }));
    assert_eq!(empty, json!({ "kept": true, "entries": [] }));
    let none = call(&r, "harness/session/memory", json!({}));
    assert_eq!(none, json!({ "kept": false, "entries": [] }));
    let gone = r.call("harness/session/forget", json!({ "request_id": "m5", "entry": before[2]["id"] })).unwrap_err();
    assert_eq!(gone.code.as_str(), "memory/not-found");
    let bad = r.call("harness/session/memory", json!({ "workspace": "nowhere" })).unwrap_err();
    assert_eq!(bad.code, ErrorCode::REQUEST_INVALID);
}

/// A tool server over its standard input: it writes its process id to `$1`, answers what a client asks, and then does
/// `$2` once its input is closed.
const TOY: &str = r#"echo $$ > "$1"
while read -r line; do
  case "$line" in *'"id":'*) ;; *) continue ;; esac
  id=${line#*'"id":'}; id=${id%%[,\}]*}
  case "$line" in
    *'"initialize"'*) body='"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"toy","version":"1"}}' ;;
    *'"tools/list"'*) body='"result":{"tools":[{"name":"look","description":"Looks it up.","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}},{"name":"put","inputSchema":{"type":"object"}}]}' ;;
    *) body='"error":{"code":-32601,"message":"no such method"}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$body"
done
eval "$2"
"#;

/// A server that never answers and does not stop when its input is closed.
const DEAF: &str = r#"echo $$ > "$1"; while :; do sleep 1; done"#;

/// The entry of a server that runs `script`, kept beside `pid`, which holds its process id.
fn sh(script: &str, pid: &Path, then: &str) -> Value {
    let file = pid.with_extension("sh");
    std::fs::write(&file, script).unwrap();
    json!({ "command": "sh", "args": [file, pid, then] })
}

fn write_servers(file: &Path, servers: &Value) {
    std::fs::write(file, json!({ "mcpServers": servers }).to_string()).unwrap();
}

/// Whether the process whose id is in `pid` is gone, given a little time to go (one that only waits to be reaped is).
fn gone(pid: &Path) -> bool {
    let id = std::fs::read_to_string(pid).unwrap();
    let running = || {
        std::fs::read_to_string(format!("/proc/{}/stat", id.trim()))
            .is_ok_and(|stat| !stat.rsplit(')').next().unwrap().trim_start().starts_with('Z'))
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    while running() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    !running()
}

fn check(r: &Router, name: &str, file: &Path) -> Result<Value, WireError> {
    /// A request id sent again gets the first answer again, so each check has its own.
    static N: AtomicU32 = AtomicU32::new(0);
    let id = format!("check-{}", N.fetch_add(1, Ordering::Relaxed));
    let args = json!({ "request_id": id, "workspace": "ws", "name": name, "file": file });
    r.call("harness/session/server-check", args)
}

#[test]
fn the_tool_servers_of_a_workspace_and_a_session_are_listed_with_what_they_do() {
    let (r, root) = router_at(vec![Scripted::say("hello")]);
    let (own, project) = (root.join("ws/own.json"), root.join("ws/.mcp.json"));
    let pid = |name: &str| root.join(format!("{name}.pid"));
    write_servers(
        &own,
        &json!({
            "toy": sh(TOY, &pid("toy"), ":"),
            "off": { "command": "sh", "disabled": true },
            "unset": { "command": "sh", "args": ["${NOWHERE}"] },
            "missing": { "command": "/nowhere/no-such-program" },
        }),
    );
    write_servers(&project, &json!({ "toy": sh(TOY, &pid("theirs"), ":") }));

    let states = |listed: &Value| {
        let row = |s: &Value| {
            let own = s["file"] == json!(own);
            (s["name"].as_str().unwrap().to_owned(), own, s["state"]["type"].as_str().unwrap().to_owned())
        };
        listed["servers"].as_array().unwrap().iter().map(row).collect::<Vec<_>>()
    };
    let want = |toy: &str, missing: &str| {
        [
            ("missing", true, missing),
            ("off", true, "off"),
            ("toy", false, "untrusted"),
            ("toy", true, toy),
            ("unset", true, "invalid"),
        ]
        .map(|(name, own, state)| (name.to_owned(), own, state.to_owned()))
    };
    let before = call(&r, "harness/session/servers", json!({ "workspace": "ws" }));
    assert_eq!(states(&before), want("idle", "idle"));
    assert_eq!(before["unreadable"], json!([]));
    assert!(!pid("toy").exists(), "a listing starts nothing");

    let id = open(&r, "with tools");
    assert_eq!(states(&call(&r, "harness/session/servers", json!({ "session": id }))), want("idle", "idle"));
    let feed = r.open("harness/session/follow", json!({ "session": id })).unwrap();
    let sent = json!({ "request_id": "p1", "session": id, "text": "hi", "when": "queue", "attachments": [] });
    call(&r, "harness/session/prompt", sent);
    until(&feed.items, is_turn_end);
    let after = call(&r, "harness/session/servers", json!({ "session": id }));
    assert_eq!(states(&after), want("ready", "failed"));
    let toy = &after["servers"][3];
    assert_eq!((&toy["kind"], &toy["target"]), (&json!("stdio"), &json!("sh")));
    let tools = json!([
        { "name": "look", "summary": "Looks it up.", "read_only": true },
        { "name": "put", "summary": "", "read_only": false },
    ]);
    assert_eq!(toy["tools"], tools);
    assert!(!pid("theirs").exists(), "a server of a project not trusted never ran");

    std::fs::write(root.join("ws/trusted"), "").unwrap();
    let trusted = call(&r, "harness/session/servers", json!({ "workspace": "ws" }));
    let toys: Vec<_> = states(&trusted).into_iter().filter(|(name, ..)| name == "toy").collect();
    assert_eq!(toys, [("toy".to_owned(), false, "idle".to_owned())], "the project's replaces the person's");

    std::fs::write(&project, "{ not json").unwrap();
    let broken = call(&r, "harness/session/servers", json!({ "workspace": "ws" }));
    assert_eq!(broken["unreadable"][0]["file"], json!(project));
    let none = call(&r, "harness/session/servers", json!({}));
    assert_eq!(none, json!({ "servers": [], "unreadable": [] }));
    for (args, code) in [
        (json!({ "session": id, "workspace": "ws" }), "request/invalid"),
        (json!({ "workspace": "nowhere" }), "request/invalid"),
        (json!({ "session": "nowhere" }), "session/not-found"),
    ] {
        assert_eq!(r.call("harness/session/servers", args).unwrap_err().code.as_str(), code);
    }
}

#[test]
fn a_tool_server_is_checked_without_a_session_and_stopped_again() {
    let (r, root) = router_at(Vec::new());
    let (own, project) = (root.join("ws/own.json"), root.join("ws/.mcp.json"));
    let pid = |name: &str| root.join(format!("{name}.pid"));
    write_servers(
        &own,
        &json!({
            "toy": sh(TOY, &pid("toy"), ":"),
            "stubborn": sh(TOY, &pid("stubborn"), "trap '' TERM; while :; do sleep 1; done"),
            "quits": sh(r#"echo $$ > "$1""#, &pid("quits"), ":"),
            "missing": { "command": "/nowhere/no-such-program" },
            "off": { "command": "sh", "disabled": true },
        }),
    );
    write_servers(&project, &json!({ "theirs": sh(TOY, &pid("theirs"), ":") }));

    let toy = check(&r, "toy", &own).unwrap();
    assert_eq!(toy["state"], json!({ "type": "ready" }));
    assert_eq!(toy["tools"].as_array().unwrap().len(), 2);
    assert!(gone(&pid("toy")));
    assert_eq!(check(&r, "stubborn", &own).unwrap()["state"]["type"], "ready");
    assert!(gone(&pid("stubborn")), "a server that goes on after its input is closed is stopped");
    assert_eq!(check(&r, "quits", &own).unwrap()["state"]["type"], "failed");
    assert_eq!(check(&r, "missing", &own).unwrap()["state"]["type"], "failed");
    assert_eq!(check(&r, "off", &own).unwrap()["state"]["type"], "off");

    assert_eq!(check(&r, "theirs", &project).unwrap_err().code.as_str(), "server/untrusted");
    assert!(!pid("theirs").exists(), "a check starts no server of a project not trusted");
    assert_eq!(check(&r, "theirs", &own).unwrap_err().code.as_str(), "server/not-found");
    assert_eq!(check(&r, "nobody", &own).unwrap_err().code.as_str(), "server/not-found");
}

#[test]
fn a_tool_server_too_slow_to_start_is_told_and_stopped() {
    let (r, root) = router_at(Vec::new());
    let (own, pid) = (root.join("ws/own.json"), root.join("deaf.pid"));
    write_servers(&own, &json!({ "deaf": sh(DEAF, &pid, ":") }));
    assert_eq!(check(&r, "deaf", &own).unwrap()["state"]["type"], "failed");
    assert!(gone(&pid));
}

#[test]
fn no_answer_about_a_tool_server_holds_a_key() {
    let (r, root) = router_at(Vec::new());
    let own = root.join("ws/own.json");
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    write_servers(
        &own,
        &json!({
            "local": { "command": "/nowhere/search", "args": ["--key", "sk-argument"], "env": { "A": "${KEY}", "B": "sk-plain" } },
            "line": { "command": "/nowhere/search --key sk-line" },
            "remote": {
                "url": format!("http://me:sk-user@{closed}/sk-path?key=sk-query"),
                "headers": { "Authorization": "Bearer sk-header", "X-Key": "${KEY}" },
            },
        }),
    );
    let mut told = call(&r, "harness/session/servers", json!({ "workspace": "ws" })).to_string();
    for name in ["local", "line", "remote"] {
        let checked = check(&r, name, &own).unwrap();
        assert_eq!(checked["state"]["type"], "failed", "{checked}");
        told += &checked.to_string();
    }
    assert!(!told.contains("sk-"), "{told}");
}

#[test]
fn a_session_is_opened_with_settings_picked_before_it() {
    let r = router(Vec::new());
    let choices = call(&r, "harness/session/choices", json!({ "workspace": "ws" }));
    assert_eq!(choices["defaults"], json!({ "model": "fake", "effort": null, "mode": "ask" }));
    assert_eq!(call(&r, "harness/session/choices", json!({}))["models"], choices["models"]);
    let picked = json!({ "model": "fake", "effort": "low", "mode": "plan" });
    let args = |request: &str, settings: &Value| json!({ "request_id": request, "title": "t", "workspace": "ws", "settings": settings });
    let row = call(&r, "harness/session/open", args("o1", &picked));
    assert_eq!(row["settings"], picked);
    let id = row["info"]["id"].clone();
    for (method, refused) in [
        ("harness/session/open", args("o2", &json!({ "model": "other", "effort": null, "mode": null }))),
        ("harness/session/choices", json!({ "workspace": "nowhere" })),
        ("harness/session/choices", json!({ "workspace": "ws", "session": id })),
    ] {
        assert_eq!(r.call(method, refused).unwrap_err().code, ErrorCode::REQUEST_INVALID, "{method}");
    }
    assert_eq!(call(&r, "harness/session/list", json!({}))["items"].as_array().unwrap().len(), 1);
}

#[test]
fn an_archived_session_is_listed_apart_and_a_fork_names_its_origin() {
    let r = router(Vec::new());
    let id = open(&r, "old");
    let fork = call(&r, "harness/session/fork", json!({ "request_id": "f1", "session": id, "title": "branch" }));
    assert_eq!(fork["forked"], json!({ "session": id, "at": 0 }));
    call(&r, "harness/session/archive", json!({ "request_id": "a1", "session": id, "archived": true }));
    let ids = |args: Value| {
        let rows = call(&r, "harness/session/list", args)["items"].as_array().unwrap().clone();
        rows.iter().map(|row| row["info"]["id"].clone()).collect::<Vec<_>>()
    };
    assert_eq!(ids(json!({})), [fork["info"]["id"].clone()]);
    assert_eq!(ids(json!({ "archived": false })), [fork["info"]["id"].clone()]);
    assert_eq!(ids(json!({ "archived": true, "workspace": "ws" })), [json!(id)]);
    call(&r, "harness/session/archive", json!({ "request_id": "a2", "session": id, "archived": false }));
    assert_eq!(ids(json!({})).len(), 2);
}

#[test]
fn a_followed_prompt_shows_its_turn_and_its_history() {
    let r = router(vec![Scripted::say("hello there")]);
    let id = open(&r, "talk");
    let follow = r.open("harness/session/follow", json!({ "session": id })).unwrap();
    let first = until(&follow.items, |_| true);
    assert_eq!(first[0]["type"], "snapshot");
    assert_eq!(first[0]["row"]["info"]["id"], id.as_str());

    let args = json!({ "request_id": "p1", "session": id, "text": "hi", "when": "steer", "attachments": [] });
    call(&r, "harness/session/prompt", args.clone());
    let turn = until(&follow.items, is_turn_end);
    assert!(turn.iter().any(|i| i["event"] == json!({ "type": "text", "text": "hello there" })));
    assert!(turn.iter().all(|i| i["at"].is_string()));
    call(&r, "harness/session/prompt", args);

    let history = call(&r, "harness/session/history", json!({ "session": id, "limit": 2 }));
    assert_eq!(history["items"].as_array().unwrap().len(), 2);
    assert_eq!(history["items"][0]["seq"], 0, "a session's events are numbered from 0");
    let prompts = call(&r, "harness/session/history", json!({ "session": id, "limit": 200 }))["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["event"]["type"] == "prompt")
        .count();
    assert_eq!(prompts, 1, "a repeated request id runs once");
}

#[test]
fn a_session_is_compacted_at_the_persons_word() {
    let r = router(vec![Scripted::say("hello there"), Scripted::say("they said hello"), Scripted::Hang]);
    let id = open(&r, "long");
    let compact = |request: &str, session: &str| {
        r.call("harness/session/compact", json!({ "request_id": request, "session": session }))
    };
    let prompt = |request: &str| {
        let args = json!({ "request_id": request, "session": id, "text": "hi", "when": "steer", "attachments": [] });
        call(&r, "harness/session/prompt", args)
    };
    let idle = |item: &Value| item["event"] == json!({ "type": "state", "state": "idle" });
    let follow = r.open("harness/session/follow", json!({ "session": id })).unwrap();
    until(&follow.items, |_| true);
    compact("c1", &id).unwrap();
    let told = until(&follow.items, idle);
    assert!(told.iter().any(|item| item["event"]["type"] == "notice"), "nothing to compact is told: {told:?}");
    prompt("p1");
    until(&follow.items, idle);
    compact("c2", &id).unwrap();
    let told = until(&follow.items, idle);
    assert!(told.iter().any(|item| item["event"]["reason"] == "manual"), "{told:?}");
    assert_eq!(call(&r, "harness/session/usage", json!({ "session": id }))["compacted"], 1);

    prompt("p2");
    until(&follow.items, |item| item["event"] == json!({ "type": "state", "state": "running" }));
    assert_eq!(compact("c3", &id).unwrap_err().code.as_str(), "session/busy");
    assert_eq!(compact("c4", "s-none").unwrap_err().code.as_str(), "session/not-found");
    call(&r, "harness/session/cancel", json!({ "request_id": "x1", "session": id }));
    until(&follow.items, is_turn_end);
}

#[test]
fn a_queued_prompt_keeps_its_attachment_and_can_be_edited_and_removed() {
    let r = router(vec![Scripted::Hang]);
    let id = open(&r, "busy");
    let follow = r.open("harness/session/follow", json!({ "session": id })).unwrap();
    until(&follow.items, |_| true);
    call(
        &r,
        "harness/session/prompt",
        json!({ "request_id": "p1", "session": id, "text": "think", "when": "steer", "attachments": [] }),
    );
    until(&follow.items, |i| i["event"] == json!({ "type": "state", "state": "running" }));

    let unit = json!({ "kind": "note", "workspace": "ws", "key": "plan.md", "label": "Plan" });
    let attachments = json!([{ "type": "unit", "unit": unit }]);
    call(
        &r,
        "harness/session/prompt",
        json!({ "request_id": "p2", "session": id, "text": "later", "when": "queue", "attachments": attachments }),
    );
    let queue = until(&follow.items, |i| i["type"] == "queue");
    let items = &queue.last().unwrap()["items"];
    assert_eq!(items[0]["text"], "later");
    assert_eq!(items[0]["attachments"], attachments);
    let qid = items[0]["id"].clone();

    call(&r, "harness/session/queue-edit", json!({ "request_id": "q1", "session": id, "id": qid, "text": "sooner" }));
    call(&r, "harness/session/queue-remove", json!({ "request_id": "q2", "session": id, "id": qid }));
    let missing =
        r.call("harness/session/queue-remove", json!({ "request_id": "q3", "session": id, "id": qid })).unwrap_err();
    assert_eq!(missing.code.as_str(), "queue/not-found");

    let unknown = json!([{ "type": "unit", "unit": { "kind": "map", "workspace": "ws", "key": "x", "label": "x" } }]);
    let refused = r
        .call(
            "harness/session/prompt",
            json!({ "request_id": "p3", "session": id, "text": "x", "when": "queue", "attachments": unknown }),
        )
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::REQUEST_INVALID);
    let image = json!([{ "type": "image", "media_type": "image/png", "data": "" }]);
    let refused = r
        .call(
            "harness/session/prompt",
            json!({ "request_id": "p4", "session": id, "text": "x", "when": "queue", "attachments": image }),
        )
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::REQUEST_INVALID);

    call(&r, "harness/session/cancel", json!({ "request_id": "c1", "session": id }));
    until(&follow.items, is_turn_end);
}
