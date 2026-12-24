//! A scripted Claude Code: it speaks the program's lines, and calls the session's real tool server as the program does,
//! at the address and with the token of the file it was given.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test helpers: a failed unwrap is the report")]

#[path = "../../../am-session-tools/tests/http/mod.rs"]
mod http;

use std::collections::VecDeque;
use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use am_backend_process::{Cmd, Duplex, DuplexRunner, Received};
use am_backend_proto::Exit;
use serde_json::{json, Value};

/// What the program does next in a turn.
#[derive(Clone)]
pub enum Move {
    Say(&'static str),
    Call(&'static str, &'static str, Value),
    /// Goes on until it is stopped.
    Hang,
    /// It knows no such session.
    Lost,
    /// The account's limit is used up.
    Limit,
}

/// Plays one script per process, in order.
#[derive(Default)]
pub struct Programs {
    scripts: Mutex<VecDeque<Vec<Move>>>,
    pub commands: Mutex<Vec<Vec<String>>>,
    /// The text of every message it was sent.
    pub heard: Arc<Mutex<Vec<String>>>,
}

impl std::fmt::Debug for Programs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Programs").finish_non_exhaustive()
    }
}

impl Programs {
    pub fn new(scripts: Vec<Vec<Move>>) -> Arc<Programs> {
        Arc::new(Programs { scripts: Mutex::new(scripts.into()), ..Programs::default() })
    }

    /// The value after `flag` in the command of process `n`.
    pub fn flag(&self, n: usize, flag: &str) -> Option<String> {
        let commands = self.commands.lock().unwrap();
        let at = commands[n].iter().position(|a| a == flag)?;
        commands[n].get(at + 1).cloned()
    }

    pub fn heard(&self, n: usize) -> String {
        self.heard.lock().unwrap()[n].clone()
    }
}

impl DuplexRunner for Programs {
    fn spawn_duplex(&self, cmd: &Cmd) -> io::Result<Box<dyn Duplex>> {
        self.commands.lock().unwrap().push(cmd.argv());
        let n = self.commands.lock().unwrap().len();
        let tools: Value =
            serde_json::from_str(&std::fs::read_to_string(self.flag(n - 1, "--mcp-config").unwrap()).unwrap()).unwrap();
        let host = &tools["mcpServers"]["host"];
        let token = host["headers"]["Authorization"].as_str().unwrap().strip_prefix("Bearer ").unwrap();
        Ok(Box::new(Playing {
            moves: self.scripts.lock().unwrap().pop_front().expect("one more script").into(),
            server: (host["url"].as_str().unwrap().to_string(), token.to_string()),
            session: self.flag(n - 1, "--resume").unwrap_or_else(|| format!("native-{n}")),
            out: VecDeque::new(),
            answers: mpsc::channel(),
            waiting: false,
            started: false,
            done: false,
            closed: false,
            heard: Arc::clone(&self.heard),
        }))
    }
}

type Answer = (String, Value);

#[allow(clippy::struct_excessive_bools, reason = "a scripted program: each flag is one thing that happened to it")]
struct Playing {
    moves: VecDeque<Move>,
    server: (String, String),
    session: String,
    out: VecDeque<Value>,
    answers: (Sender<Answer>, Receiver<Answer>),
    waiting: bool,
    started: bool,
    done: bool,
    closed: bool,
    heard: Arc<Mutex<Vec<String>>>,
}

impl Playing {
    fn message(&mut self, block: &Value, stop: &str) {
        let event = |e: Value| json!({"type": "stream_event", "event": e});
        self.out.extend([
            event(json!({"type": "message_start", "message": {"model": "haiku"}})),
            json!({"type": "assistant", "message": {"content": [block]}}),
            event(json!({"type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"input_tokens": 7, "output_tokens": 3}})),
            event(json!({"type": "message_stop"})),
        ]);
    }

    fn end(&mut self, error: bool, subtype: &str, text: &str) {
        self.done = true;
        self.out.push_back(json!({"type": "result", "subtype": subtype, "is_error": error, "result": text}));
    }

    fn next(&mut self) {
        match self.moves.pop_front() {
            Some(Move::Say(text)) => {
                let delta = json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": text}});
                self.out.push_back(json!({"type": "stream_event", "event": delta}));
                self.message(&json!({"type": "text", "text": text}), "end_turn");
            }
            Some(Move::Call(id, name, input)) => {
                let named = format!("mcp__host__{name}");
                self.message(&json!({"type": "tool_use", "id": id, "name": named, "input": input}), "tool_use");
                self.waiting = true;
                let ((url, token), tx) = (self.server.clone(), self.answers.0.clone());
                let params = json!({"name": name, "arguments": input, "_meta": {"claudecode/toolUseId": id}});
                thread::spawn(move || {
                    let ask = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
                    let (status, answer) = http::post(&url, &token, &ask);
                    assert_eq!(status, 200);
                    let _ = tx.send((id.to_string(), answer.unwrap_or_default()));
                });
            }
            Some(Move::Lost) => self.end(true, "error_during_execution", "No conversation found with session ID: x"),
            Some(Move::Limit) => {
                let info = json!({"status": "rejected", "resetsAt": 1_800_000_000, "rateLimitType": "five_hour"});
                self.out.push_back(json!({"type": "rate_limit_event", "rate_limit_info": info}));
                self.out.push_back(json!({"type": "assistant", "error": "rate_limit", "message": {"content": []}}));
                self.end(true, "success", "limit");
            }
            Some(Move::Hang) => {
                self.moves.push_front(Move::Hang);
                thread::sleep(Duration::from_millis(2));
            }
            None => self.end(false, "success", ""),
        }
    }
}

impl Duplex for Playing {
    fn send(&mut self, line: &str) -> io::Result<()> {
        let line: Value = serde_json::from_str(line).unwrap();
        self.heard.lock().unwrap().push(line["message"]["content"].as_str().unwrap().to_string());
        if !matches!(self.moves.front(), Some(Move::Lost)) {
            self.out.push_back(json!({"type": "system", "subtype": "init", "session_id": self.session}));
            self.out.push_back(json!({"type": "user", "isReplay": true, "uuid": line["uuid"]}));
        }
        self.started = true;
        Ok(())
    }

    fn receive(&mut self, _: Duration) -> Received {
        if let Some(line) = self.out.pop_front() {
            return Received::Line(line.to_string());
        }
        if self.closed && self.done {
            return Received::Closed;
        }
        if let Ok((id, answer)) = self.answers.1.try_recv() {
            self.waiting = false;
            let result = &answer["result"];
            let block = json!({"type": "tool_result", "tool_use_id": id, "content": result["content"], "is_error": result["isError"]});
            self.out.push_back(json!({"type": "user", "message": {"content": [block]}}));
        } else if self.started && !self.done && !self.waiting {
            self.next();
        } else {
            thread::sleep(Duration::from_millis(2));
        }
        Received::Nothing
    }

    fn close_input(&mut self) {
        self.closed = true;
        self.done = true;
    }

    fn interrupt(&mut self) {
        self.waiting = false;
        self.moves.clear();
        self.end(true, "error_during_execution", "");
    }

    fn kill(&mut self) {
        self.close_input();
    }

    fn finish(&mut self) -> io::Result<(Exit, String)> {
        Ok((Exit::Code(0), String::new()))
    }
}
