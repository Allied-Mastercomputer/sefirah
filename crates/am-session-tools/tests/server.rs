//! The tool server as a program sees it: plain HTTP requests on the loopback address.
#![allow(clippy::unwrap_used, reason = "test helpers: a failed unwrap is the report")]

mod http;

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use am_agent_claude_code::{Endpoint, ToolCalls, ToolServer as _};
use am_agent_loop::{ToolInfo, ToolOutput};
use am_backend_proto::ToolSpec;
use am_session_tools::LocalTools;
use http::{messages, post};
use serde_json::{json, Value};

/// `shelf` answers at once; `label` waits until the test lets it go, or until the turn drops it.
struct Tools {
    seen: Mutex<Vec<(Option<String>, String, Value)>>,
    gate: Mutex<Receiver<()>>,
}

fn tools() -> (Arc<Tools>, Sender<()>) {
    let (go, gate) = mpsc::channel();
    (Arc::new(Tools { seen: Mutex::default(), gate: Mutex::new(gate) }), go)
}

impl ToolCalls for Tools {
    fn tools(&self) -> Vec<ToolInfo> {
        let schema = json!({"type": "object", "properties": {"n": {"type": "integer"}}});
        ["shelf", "label"]
            .iter()
            .map(|n| ToolInfo {
                spec: ToolSpec { name: (*n).into(), description: format!("The {n} tool."), schema: schema.clone() },
                read_only: *n == "shelf",
            })
            .collect()
    }

    fn call(&self, id: Option<String>, name: &str, input: Value) -> ToolOutput {
        self.seen.lock().unwrap().push((id, name.to_string(), input));
        if name == "label" && self.gate.lock().unwrap().recv().is_err() {
            return ToolOutput::failed("dropped");
        }
        ToolOutput::ok(format!("{name} done"))
    }
}

fn call((url, token): (&str, &str), id: &str, name: &str) -> (u16, Option<Value>) {
    let params = json!({"name": name, "arguments": {"n": 3}, "_meta": {"claudecode/toolUseId": id}});
    post(url, token, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}))
}

fn at(turn: &Endpoint) -> (&str, &str) {
    (&turn.url, &turn.token)
}

fn text(answer: Option<Value>) -> String {
    answer.unwrap()["result"]["content"][0]["text"].as_str().unwrap().to_string()
}

#[test]
fn the_tools_are_listed_with_what_they_do() {
    let server = LocalTools::new();
    let turn = server.open(tools().0).unwrap();
    assert!(turn.url.starts_with("http://127.0.0.1:"));
    let (status, answer) =
        post(&turn.url, &turn.token, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}));
    assert_eq!(status, 200);
    let listed = answer.unwrap()["result"]["tools"].clone();
    assert_eq!((listed[0]["name"].as_str(), listed[1]["name"].as_str()), (Some("shelf"), Some("label")));
    assert_eq!(listed[0]["annotations"]["readOnlyHint"], true);
    assert_eq!(listed[1]["annotations"]["readOnlyHint"], false);
    assert_eq!(listed[0]["inputSchema"]["properties"]["n"]["type"], "integer");
}

#[test]
fn a_call_reaches_the_turn_with_the_models_id() {
    let (tools, _go) = tools();
    let turn = LocalTools::new().open(tools.clone()).unwrap();
    let (status, answer) = call(at(&turn), "toolu_1", "shelf");
    assert_eq!((status, text(answer).as_str()), (200, "shelf done"));
    assert_eq!(*tools.seen.lock().unwrap(), [(Some("toolu_1".into()), "shelf".into(), json!({"n": 3}))]);
}

#[test]
fn a_stranger_gets_nothing() {
    let server = LocalTools::new();
    let (first, second) = (server.open(tools().0).unwrap(), server.open(tools().0).unwrap());
    let ask = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}});
    assert_eq!(post(&first.url, "", &ask), (401, None));
    assert_eq!(post(&first.url, &second.token, &ask), (401, None), "one turn's token opens no other");
    let base = first.url.rsplit_once('/').unwrap().0.to_string();
    assert_eq!(post(&format!("{base}/nothing"), &first.token, &ask), (401, None));
    let (url, token) = (first.url.clone(), first.token.clone());
    drop(first);
    assert_eq!(post(&url, &token, &ask), (401, None), "an ended turn is gone");
    assert_eq!(post(&second.url, &second.token, &ask).0, 200);
}

#[test]
fn a_call_that_waits_holds_up_no_other() {
    let (tools, go) = tools();
    let server = LocalTools::new();
    let turn = server.open(tools.clone()).unwrap();
    let (url, token) = (turn.url.clone(), turn.token.clone());
    let waiting = thread::spawn(move || call((&url, &token), "a", "label"));
    while tools.seen.lock().unwrap().is_empty() {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(text(call(at(&turn), "b", "shelf").1), "shelf done");
    assert!(!waiting.is_finished());
    go.send(()).unwrap();
    assert_eq!(text(waiting.join().unwrap().1), "label done");
}

#[test]
fn a_call_that_waits_shows_that_it_is_alive() {
    let (tools, go) = tools();
    let server = LocalTools::new();
    let turn = server.open(tools).unwrap();
    let params = json!({"name": "label", "arguments": {}, "_meta": {"progressToken": 7}});
    let ask = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
    let start = Instant::now();
    let (status, mut messages) = messages(&turn.url, &turn.token, &ask);
    let sign = messages.next().unwrap();
    assert!(start.elapsed() < Duration::from_secs(5), "the program gives up an answer that does not begin");
    assert_eq!((status, sign["method"].as_str()), (200, Some("notifications/progress")));
    assert_eq!(sign["params"]["progressToken"], 7);
    go.send(()).unwrap();
    assert_eq!(text(messages.last()), "label done");
}

#[test]
fn a_turn_that_ends_lets_its_waiting_calls_go() {
    let (tools, go) = tools();
    let server = LocalTools::new();
    let turn = server.open(tools.clone()).unwrap();
    let (url, token) = (turn.url.clone(), turn.token.clone());
    let waiting = thread::spawn(move || {
        let params = json!({"name": "label", "arguments": {}});
        post(&url, &token, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}))
    });
    while tools.seen.lock().unwrap().is_empty() {
        thread::sleep(Duration::from_millis(5));
    }
    let start = Instant::now();
    drop(turn);
    drop(go);
    let _ = waiting.join().unwrap();
    assert!(start.elapsed() < Duration::from_secs(5), "the program is not left waiting");
    drop(server);
}
