//! Sessions whose turns a program runs, over the real tool server: what a person sees is what the loop shows, and a
//! chat moves between the two ways.
#![allow(clippy::unwrap_used, reason = "test helpers: a failed unwrap is the report")]

mod program;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use am_agent_loop::{Gate, LoopConfig, ToolHost, ToolInfo, ToolOutput};
use am_backend_proto::{Cancel, Env, Message, Section, ToolCall, ToolSpec, Usage};
use am_backend_testkit::{FakeModel, Scripted};
use am_session_host::store::Store;
use am_session_host::views::{Mode, Settings};
use am_session_host::{AgentError, AgentMaker, Delivery, Link, Parts, Ports, Pricing, Profile, Program, Sessions, Way};
use am_session_proto::{SessionEvent, SessionState, ToolOutcome, TurnOutcome};
use program::{Move, Programs};
use serde_json::json;

/// `status` reads; `write` asks first and writes `text/001.md`; `ask` is the session's question tool.
struct Tools(PathBuf);

impl ToolHost for Tools {
    fn tools(&self) -> Vec<ToolInfo> {
        ["status", "write", "ask"]
            .iter()
            .map(|n| ToolInfo {
                spec: ToolSpec { name: (*n).into(), description: String::new(), schema: json!({}) },
                read_only: *n == "status",
            })
            .collect()
    }

    fn gate(&self, call: &ToolCall) -> Gate {
        if call.name == "write" {
            Gate::Ask { summary: "write text/001.md".into() }
        } else {
            Gate::Run
        }
    }

    fn run(&self, call: &ToolCall, _: &Cancel) -> ToolOutput {
        if call.name == "write" {
            std::fs::create_dir_all(self.0.join("text")).unwrap();
            std::fs::write(self.0.join("text/001.md"), "new").unwrap();
        }
        ToolOutput::ok(format!("{} ok", call.name))
    }
}

struct PerToken;

impl Pricing for PerToken {
    fn micros(&self, _: &str, usage: &Usage) -> Option<u64> {
        Some(usage.input)
    }
}

/// The model `api` runs on the loop, any other on the program.
struct Maker {
    model: FakeModel,
    programs: Arc<Programs>,
}

impl AgentMaker for Maker {
    fn make(&self, workspace: Option<&Path>, link: &Link) -> Result<Parts, AgentError> {
        let name = link.settings.model.clone().unwrap_or_else(|| "haiku".into());
        let way = if name == "api" {
            Way::Api(Arc::new(self.model.clone()))
        } else {
            let program = Program::new("claude", "claude".into(), Env::new());
            Way::Program(Program { programs: self.programs.clone(), ..program })
        };
        Ok(Parts {
            way,
            tools: Arc::new(Tools(workspace.unwrap().to_path_buf())),
            prompt: Arc::new(vec![Section::new("agent", "You help.")]),
            context: None,
            config: LoopConfig::new(name),
            texts: Arc::new(str::to_string),
            skills: Vec::new(),
        })
    }

    fn profile(&self, _: Option<&Path>) -> Profile {
        Profile { models: vec!["haiku".into(), "api".into()], pricing: Arc::new(PerToken), ..Profile::default() }
    }
}

struct Chat {
    host: Sessions,
    id: String,
    root: PathBuf,
    model: FakeModel,
    programs: Arc<Programs>,
    requests: AtomicU32,
}

fn host(root: &Path, model: &FakeModel, programs: &Arc<Programs>) -> Sessions {
    let maker = Maker { model: model.clone(), programs: programs.clone() };
    Sessions::new(root, Store::at(&root.join(".sessions")), Arc::new(maker), Ports::default())
}

fn chat(turns: Vec<Vec<Move>>, model: Vec<Scripted>) -> Chat {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("session-host-ways-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("project")).unwrap();
    let (model, programs) = (FakeModel::new(model), Programs::new(turns));
    let host = host(&root, &model, &programs);
    let id = host.open(Some(&root.join("project")), "a chat").unwrap().info.id.0;
    Chat { host, id, root, model, programs, requests: AtomicU32::new(0) }
}

impl Chat {
    fn send(&self, text: &str, when: Delivery) {
        let n = self.requests.fetch_add(1, Ordering::Relaxed);
        self.host.prompt(&self.id, &format!("r{n}"), text, when, Vec::new()).unwrap();
    }

    fn events(&self) -> Vec<SessionEvent> {
        self.host.history(&self.id, 0, 10_000).unwrap().into_iter().map(|e| e.event).collect()
    }

    /// Wait until `done` holds of the events so far.
    fn until(&self, done: impl Fn(&[SessionEvent]) -> bool) -> Vec<SessionEvent> {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let events = self.events();
            if done(&events) {
                return events;
            }
            assert!(Instant::now() < deadline, "it never came; got {events:#?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Wait until the session has ended `turns` turns and is idle.
    fn idle_after(&self, turns: usize) -> Vec<SessionEvent> {
        self.until(|events| {
            events.iter().filter(|e| matches!(e, SessionEvent::TurnEnd { .. })).count() == turns
                && events.last() == Some(&SessionEvent::State { state: SessionState::Idle })
        })
    }

    fn turn(&self, text: &str, nth: usize) -> Vec<SessionEvent> {
        self.send(text, Delivery::Steer);
        self.idle_after(nth)
    }

    fn pick(&self, model: &str) {
        self.host.configure(&self.id, Settings { model: Some(model.into()), ..Settings::default() }).unwrap();
    }

    fn written(&self) -> bool {
        self.root.join("project/text/001.md").exists()
    }
}

fn approval(events: &[SessionEvent]) -> Option<am_session_proto::CallId> {
    events.iter().rev().find_map(|e| if let SessionEvent::Approval { call, .. } = e { Some(*call) } else { None })
}

fn outcomes(events: &[SessionEvent]) -> Vec<ToolOutcome> {
    events
        .iter()
        .filter_map(|e| if let SessionEvent::ToolDone { outcome, .. } = e { Some(*outcome) } else { None })
        .collect()
}

fn last_end(events: &[SessionEvent]) -> TurnOutcome {
    events
        .iter()
        .rev()
        .find_map(|e| if let SessionEvent::TurnEnd { outcome } = e { Some(outcome.clone()) } else { None })
        .unwrap()
}

fn write(id: &'static str) -> Move {
    Move::Call(id, "write", json!({"path": "text/001.md"}))
}

#[test]
fn a_program_reads_and_answers_like_the_loop() {
    let c = chat(vec![vec![Move::Call("t1", "status", json!({})), Move::Say("All well.")]], Vec::new());
    let events = c.turn("How is it going?", 1);
    assert_eq!(last_end(&events), TurnOutcome::Done);
    assert_eq!(outcomes(&events), [ToolOutcome::Ok]);
    assert!(events.contains(&SessionEvent::Text { text: "All well.".into() }));
    let paid = events.iter().any(|e| matches!(e, SessionEvent::Usage { cost_micros: Some(_), .. }));
    assert!(!paid, "a plan has no price per token");
    assert_eq!(c.host.get(&c.id).unwrap().usage.tokens.input, 14);
}

#[test]
fn a_write_waits_for_the_person_and_can_be_undone() {
    let c = chat(vec![vec![write("t1"), Move::Say("Done.")]], Vec::new());
    c.send("Write it.", Delivery::Steer);
    let call = approval(&c.until(|e| approval(e).is_some())).unwrap();
    assert!(!c.written());
    c.host.approve(&c.id, call, true, false).unwrap();
    let events = c.idle_after(1);
    assert_eq!(outcomes(&events), [ToolOutcome::Ok]);
    assert!(events.iter().any(|e| matches!(e, SessionEvent::Diff { path, .. } if path == "text/001.md")));
    assert!(c.written());
    c.host.revert(&c.id, 0).unwrap();
    assert!(!c.written());
}

#[test]
fn a_denied_write_does_not_run() {
    let c = chat(vec![vec![write("t1"), Move::Say("Then not.")]], Vec::new());
    c.send("Write it.", Delivery::Steer);
    let call = approval(&c.until(|e| approval(e).is_some())).unwrap();
    c.host.approve(&c.id, call, false, false).unwrap();
    let events = c.idle_after(1);
    assert_eq!((outcomes(&events), last_end(&events)), (vec![ToolOutcome::Denied], TurnOutcome::Done));
    assert!(!c.written());
}

#[test]
fn plan_mode_refuses_a_write() {
    let c = chat(vec![vec![write("t1"), Move::Say("Here is the plan.")]], Vec::new());
    c.host.configure(&c.id, Settings { mode: Some(Mode::Plan), ..Settings::default() }).unwrap();
    assert_eq!(outcomes(&c.turn("Write it.", 1)), [ToolOutcome::Failed]);
    assert!(!c.written());
}

#[test]
fn the_program_asks_the_person_a_question() {
    let ask = Move::Call("t1", "ask", json!({"question": "Which?", "options": ["A", "B"]}));
    let c = chat(vec![vec![ask, Move::Say("B it is.")]], Vec::new());
    c.send("Go on.", Delivery::Steer);
    let question = |events: &[SessionEvent]| {
        events.iter().find_map(|e| if let SessionEvent::Question { id, .. } = e { Some(*id) } else { None })
    };
    let id = question(&c.until(|e| question(e).is_some())).unwrap();
    c.host.answer(&c.id, id, "B").unwrap();
    let events = c.idle_after(1);
    assert!(events.iter().any(|e| matches!(e, SessionEvent::ToolDone { text, .. } if text == "B")));
}

#[test]
fn a_stop_ends_the_turn_and_the_queue_goes_on() {
    let c = chat(vec![vec![Move::Hang], vec![Move::Say("Next.")]], Vec::new());
    c.send("Tell me a long story.", Delivery::Steer);
    c.until(|e| e.contains(&SessionEvent::State { state: SessionState::Running }));
    c.send("Something else.", Delivery::Queue);
    c.host.cancel(&c.id).unwrap();
    let events = c.idle_after(2);
    assert!(events.contains(&SessionEvent::TurnEnd { outcome: TurnOutcome::Cancelled }));
    assert_eq!(last_end(&events), TurnOutcome::Done);
}

#[test]
fn a_stop_withdraws_an_approval() {
    let c = chat(vec![vec![write("t1"), Move::Say("Never said.")]], Vec::new());
    c.send("Write it.", Delivery::Steer);
    c.until(|e| approval(e).is_some());
    c.host.cancel(&c.id).unwrap();
    let events = c.idle_after(1);
    assert_eq!(last_end(&events), TurnOutcome::Cancelled);
    assert!(!c.written());
}

#[test]
fn a_restarted_host_goes_on_in_the_same_session_of_the_program() {
    let mut c = chat(vec![vec![Move::Say("One.")], vec![Move::Say("Two.")]], Vec::new());
    c.turn("First.", 1);
    let started = c.programs.clone();
    c.host = host(&c.root, &c.model, &started);
    c.turn("Second.", 2);
    assert_eq!((started.flag(0, "--resume"), started.flag(1, "--resume")), (None, Some("native-1".into())));
    assert_eq!(started.heard(1), "Second.", "nothing is told twice");
}

#[test]
fn a_chat_moves_to_the_api_and_back() {
    let c = chat(vec![vec![Move::Say("One.")], vec![Move::Say("Three.")]], vec![Scripted::say("Two.")]);
    c.turn("First.", 1);
    c.pick("api");
    c.turn("Second.", 2);
    let sent = &c.model.requests()[0].messages;
    assert_eq!(sent.len(), 3, "the loop gets the whole history: {sent:?}");
    assert!(matches!(&sent[0], Message::User { text } if text == "First."));
    c.pick("haiku");
    let events = c.turn("Third.", 3);
    assert_eq!(last_end(&events), TurnOutcome::Done);
    assert_eq!(c.programs.flag(1, "--resume").as_deref(), Some("native-1"));
    let told = c.programs.heard(1);
    assert!(told.contains("Second.") && told.contains("Two.") && !told.contains("First."), "{told}");
    assert!(told.ends_with("\n\nThird."));
}

#[test]
fn an_undone_chat_starts_the_program_afresh() {
    let c = chat(vec![vec![Move::Say("One.")], vec![Move::Say("Two.")], vec![Move::Say("Again.")]], Vec::new());
    let first = c.turn("First.", 1).len() as u64;
    c.turn("Second.", 2);
    c.host.revert(&c.id, first - 1).unwrap();
    c.turn("Third.", 2);
    assert_eq!(c.programs.flag(2, "--resume"), None);
    let told = c.programs.heard(2);
    assert!(told.contains("First.") && !told.contains("Second."), "{told}");
}

#[test]
fn a_fork_leaves_the_programs_session_to_the_original() {
    let mut c = chat(vec![vec![Move::Say("One.")], vec![Move::Say("Two.")]], Vec::new());
    c.turn("First.", 1);
    c.id = c.host.fork(&c.id, None, "another").unwrap().info.id.0;
    c.turn("Second.", 2);
    assert_eq!(c.programs.flag(1, "--resume"), None);
    assert!(c.programs.heard(1).contains("One."));
}

#[test]
fn a_lost_session_and_a_used_up_limit_are_told() {
    let c =
        chat(vec![vec![Move::Say("One.")], vec![Move::Lost], vec![Move::Say("Two.")], vec![Move::Limit]], Vec::new());
    c.turn("First.", 1);
    let events = c.turn("Second.", 2);
    assert_eq!(last_end(&events), TurnOutcome::Done);
    assert!(events.iter().any(|e| matches!(e, SessionEvent::Notice { text, .. } if text.contains("new session"))));
    let TurnOutcome::Failed { reason } = last_end(&c.turn("Third.", 3)) else { unreachable!() };
    assert_eq!(reason, "the usage limit is reached (five_hour); it resets at 2027-01-15T08:00:00Z");
}
