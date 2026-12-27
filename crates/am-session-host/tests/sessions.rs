//! Sessions over a scripted model and fake tools, as a frontend sees them: durable, resumable,
//! shared by several clients.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use am_agent_loop::{Compaction, Gate, LoopConfig, ToolHost, ToolInfo, ToolOutput, COMPACTED_PREAMBLE, COMPACT_PROMPT};
use am_backend_proto::{Cancel, Message, Section, ToolCall, ToolSpec, Usage};
use am_backend_testkit::{FakeModel, Scripted};
use am_session_host::store::{Record, Store};
use am_session_host::views::{Effort, Feed, Mode, SessionNewsKind, Settings, Waiting};
use am_session_host::{
    AgentError, AgentMaker, Delivery, Link, Parts, Ports, Pricing, Profile, SessionError, Sessions, SystemClock,
    VisibleFiles, Way, WholeFiles,
};
use am_session_proto::{
    Change, Level, SessionClient, SessionEvent, SessionInput, SessionState, ToolOutcome, TurnOutcome,
};
use serde_json::json;

/// `status` reads; `dump` reads and gives 2,000 lines; `write` asks first and writes `text/001.md`; `ask` and
/// `read_result` are the session's tools.
struct Tools {
    root: PathBuf,
}

impl ToolHost for Tools {
    fn tools(&self) -> Vec<ToolInfo> {
        ["status", "dump", "write", "ask", "read_result", "skill", "remember", "forget"]
            .iter()
            .map(|n| ToolInfo {
                spec: ToolSpec { name: (*n).into(), description: String::new(), schema: json!({}) },
                read_only: *n == "status" || *n == "dump",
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

    #[allow(clippy::unwrap_used, reason = "a fake tool in a test: a failed write is the test's failure")]
    fn run(&self, call: &ToolCall, _: &Cancel) -> ToolOutput {
        if call.name == "write" {
            let text = call.input.get("text").and_then(|v| v.as_str()).unwrap_or("新").to_string();
            std::fs::create_dir_all(self.root.join("text")).unwrap();
            std::fs::write(self.root.join("text/001.md"), text).unwrap();
        }
        if call.name == "dump" {
            return ToolOutput::ok((1..=2_000).fold(String::new(), |mut s, n| {
                let _ = std::fmt::Write::write_fmt(&mut s, format_args!("第{n}行\n"));
                s
            }));
        }
        ToolOutput::ok(format!("{} ok", call.name))
    }
}

/// One input token costs one micro.
struct PerToken;

impl Pricing for PerToken {
    fn micros(&self, _: &str, usage: &Usage) -> Option<u64> {
        Some(usage.input)
    }
}

/// Agents on one shared scripted model (so its requests can be read); `None`: no agent configured.
struct Maker(Option<FakeModel>, fn() -> Profile);

/// What the agents of most tests offer.
fn offers() -> Profile {
    Profile {
        models: vec!["fake".into(), "fake-2".into()],
        pricing: Arc::new(PerToken),
        result_limit: Some(5_000),
        ..Profile::default()
    }
}

impl AgentMaker for Maker {
    #[allow(clippy::expect_used, reason = "every session of these tests has a workspace")]
    fn make(&self, workspace: Option<&Path>, link: &Link) -> Result<Parts, AgentError> {
        let model = self.0.clone().ok_or_else(|| AgentError::NotConfigured("no in-app agent: set [agent]".into()))?;
        let root = workspace.expect("a workspace").to_path_buf();
        let mut config = LoopConfig::new(link.settings.model.clone().unwrap_or_else(|| "fake".into()));
        config.max_steps = 10;
        // what the route of the chat asks for
        config.thinking = Some(am_backend_proto::Effort::Low);
        // compacted once a call holds 99,000 tokens, keeping only the newest message or so
        config.compact = Some(Compaction { window: 100_000, free: 1_000, keep: 12 });
        Ok(Parts {
            way: Way::Api(Arc::new(model)),
            tools: Arc::new(Tools { root }),
            prompt: Arc::new(vec![Section::new("agent", "你是作者的写作助手。")]),
            context: None,
            config,
            texts: Arc::new(str::to_string),
        })
    }

    fn profile(&self, workspace: Option<&Path>) -> Profile {
        Profile {
            skills: vec![root_skills(workspace)],
            instructions: workspace.map(|w| w.join("AGENTS.md")).into_iter().collect(),
            memory: workspace.map(|w| w.join("memory.md")),
            ..self.1()
        }
    }
}

#[allow(clippy::unwrap_used, reason = "a test helper: a failed setup is the test's failure")]
/// A fresh folder: the workspace at `<it>/书`, the sessions at `<it>/.sessions`.
fn folder() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "session-host-tests-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("书")).unwrap();
    dir
}

fn host(root: &Path, model: Option<FakeModel>) -> Sessions {
    host_with(root, model, offers)
}

fn host_with(root: &Path, model: Option<FakeModel>, profile: fn() -> Profile) -> Sessions {
    let ports = Ports {
        clock: Arc::new(SystemClock),
        diff: Arc::new(WholeFiles),
        watched: Arc::new(VisibleFiles::default()),
        hooks: Vec::new(),
    };
    Sessions::new(root, Store::at(&root.join(".sessions")), Arc::new(Maker(model, profile)), ports)
}

fn model(script: Vec<Scripted>) -> FakeModel {
    FakeModel::new(script)
}

/// A host over a fresh folder with one session over its workspace.
#[allow(clippy::unwrap_used, reason = "a test helper: a failed setup is the test's failure")]
fn session(script: Option<Vec<Scripted>>) -> (Sessions, String, PathBuf, Option<FakeModel>) {
    let root = folder();
    let m = script.map(model);
    let s = host(&root, m.clone());
    let id = s.open(Some(&root.join("书")), "火影同人").unwrap().info.id.0;
    (s, id, root, m)
}

/// Events until one matches `done` (included), or panic after a few seconds.
#[allow(clippy::panic, reason = "a test helper: the panic is the test's report")]
fn until(events: &Receiver<SessionEvent>, done: impl Fn(&SessionEvent) -> bool) -> Vec<SessionEvent> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut out = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let e = events.recv_timeout(left).unwrap_or_else(|_| panic!("no matching event; got {out:?}"));
        let stop = done(&e);
        out.push(e);
        if stop {
            return out;
        }
    }
}

/// Follower entries until one matches `done`.
#[allow(clippy::panic, reason = "a test helper: the panic is the test's report")]
fn feed_until(feed: &Receiver<Feed>, done: impl Fn(&SessionEvent) -> bool) -> Vec<SessionEvent> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut out = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match feed.recv_timeout(left).unwrap_or_else(|_| panic!("no matching entry; got {out:?}")) {
            Feed::Entry(e) => {
                let stop = done(&e.event);
                out.push(e.event);
                if stop {
                    return out;
                }
            }
            Feed::Queue(_) => {}
        }
    }
}

fn turn_end(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::TurnEnd { .. })
}

fn idle(e: &SessionEvent) -> bool {
    *e == SessionEvent::State { state: SessionState::Idle }
}

fn approval(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::Approval { .. })
}

#[test]
fn a_question_calls_a_tool_and_answers() {
    let (s, id, _, _) =
        session(Some(vec![Scripted::call_tool("c1", "status", json!({})), Scripted::say("进度正常。")]));
    let mut c = s.client();
    let at = c.attach(&am_session_proto::SessionId(id.clone())).unwrap();
    assert!(matches!(at.events.recv().unwrap(), SessionEvent::Attached { .. }));
    at.input.send(SessionInput::Prompt { text: "书到哪了？".into() }).unwrap();
    let got = until(&at.events, turn_end);
    assert_eq!(got[0], SessionEvent::Prompt { text: "书到哪了？".into() });
    assert!(got.contains(&SessionEvent::State { state: SessionState::Running }));
    assert!(got
        .iter()
        .any(|e| matches!(e, SessionEvent::ToolDone { outcome: ToolOutcome::Ok, text, .. } if text == "status ok")));
    assert!(got.contains(&SessionEvent::Text { text: "进度正常。".into() }));
    assert_eq!(got.last(), Some(&SessionEvent::TurnEnd { outcome: TurnOutcome::Done }));
    assert_eq!(at.events.recv().unwrap(), SessionEvent::State { state: SessionState::Idle });
    let view = s.get(&id).unwrap();
    assert_eq!(view.info.state, SessionState::Idle);
    assert!(view.unread, "a finished turn is unread");
    assert_eq!(view.workspace.as_deref(), Some("书"));
}

#[test]
fn a_rejected_call_is_denied_and_the_turn_goes_on() {
    let (s, id, _, _) =
        session(Some(vec![Scripted::call_tool("w1", "write", json!({})), Scripted::say("好的，不写。")]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "写第一章", Delivery::Steer, Vec::new()).unwrap();
    let asked = feed_until(&feed, approval);
    let Some(SessionEvent::Approval { call, detail, .. }) = asked.last() else { unreachable!() };
    assert_eq!(detail, "write text/001.md");
    feed_until(&feed, |e| *e == SessionEvent::State { state: SessionState::Waiting });
    assert_eq!(s.get(&id).unwrap().waiting, Some(Waiting::Approval));
    s.approve(&id, *call, false, false).unwrap();
    let got = feed_until(&feed, turn_end);
    assert!(got.contains(&SessionEvent::Approved { call: *call, allow: false }));
    assert!(got.iter().any(|e| matches!(e, SessionEvent::ToolDone { outcome: ToolOutcome::Denied, .. })));
}

#[test]
fn a_cancel_stops_the_turn_and_a_retry_goes_on_without_sending_the_prompt_again() {
    let (s, id, _, m) = session(Some(vec![Scripted::Hang, Scripted::say("想好了")]));
    let m = m.unwrap();
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "慢慢想", Delivery::Steer, Vec::new()).unwrap();
    // the cancel must find the model call hanging, or the retry would get the hang
    let deadline = Instant::now() + Duration::from_secs(5);
    while m.requests().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    s.cancel(&id).unwrap();
    let got = feed_until(&feed, turn_end);
    assert_eq!(got.last(), Some(&SessionEvent::TurnEnd { outcome: TurnOutcome::Cancelled }));
    feed_until(&feed, idle);
    s.retry(&id, "r2").unwrap();
    let again = feed_until(&feed, turn_end);
    assert!(!again.iter().any(|e| matches!(e, SessionEvent::Prompt { .. })), "{again:?}");
    assert_eq!(again.last(), Some(&SessionEvent::TurnEnd { outcome: TurnOutcome::Done }));
    assert_eq!(users(&m.requests()[1].messages), ["慢慢想"]);
}

fn users(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::User { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_retry_after_a_failed_call_keeps_the_attachments_and_runs_no_tool_twice() {
    let fail = Scripted::Fail(am_backend_proto::CallError::Status { code: 500, body: "down".into() });
    let script = vec![Scripted::call_tool("c1", "status", json!({})), fail, Scripted::say("好了")];
    let (s, id, _, m) = session(Some(script));
    let (_, feed) = s.follow(&id, None).unwrap();
    let attached =
        vec![am_session_host::views::Attached { label: "大纲".into(), text: "第一章".into(), source: None }];
    s.prompt(&id, "r1", "看看", Delivery::Steer, attached).unwrap();
    let got = feed_until(&feed, turn_end);
    assert!(matches!(got.last(), Some(SessionEvent::TurnEnd { outcome: TurnOutcome::Failed { .. } })));
    feed_until(&feed, idle);
    s.retry(&id, "r2").unwrap();
    let again = feed_until(&feed, turn_end);
    assert!(!again.iter().any(|e| matches!(e, SessionEvent::ToolCall { .. })), "the call ran once: {again:?}");
    let requests = m.unwrap().requests();
    let sent = &requests[2].messages;
    let asked = users(sent);
    assert_eq!(asked.len(), 1, "the prompt is sent once: {asked:?}");
    assert!(asked[0].contains("看看") && asked[0].contains("第一章"), "the attachment is kept");
    assert!(matches!(sent.last(), Some(Message::ToolResult { .. })));
}

#[test]
fn a_chat_thinks_as_its_route_says_until_the_person_picks() {
    let (s, id, _, m) = session(Some(vec![Scripted::say("好"), Scripted::say("好")]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "在吗", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    s.configure(&id, Settings { effort: Some(Effort::High), ..Settings::default() }).unwrap();
    s.prompt(&id, "r2", "再想想", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, turn_end);
    let efforts: Vec<_> = m.unwrap().requests().iter().map(|r| r.thinking).collect();
    assert_eq!(efforts, [Some(am_backend_proto::Effort::Low), Some(am_backend_proto::Effort::High)]);
}

#[test]
fn a_session_without_an_agent_says_why_and_ends() {
    let (s, id, _, _) = session(None);
    let (snap, feed) = s.follow(&id, None).unwrap();
    let ended = |e: &SessionEvent| matches!(e, SessionEvent::State { state: SessionState::Ended });
    // the session may have ended before the follower came
    let mut got: Vec<SessionEvent> = snap.events.into_iter().map(|e| e.event).collect();
    if !got.iter().any(ended) {
        got.extend(feed_until(&feed, ended));
    }
    assert!(got
        .iter()
        .any(|e| matches!(e, SessionEvent::Notice { level: Level::Fail, text } if text.contains("[agent]"))));
    assert!(matches!(s.prompt(&id, "r1", "在吗", Delivery::Steer, Vec::new()), Err(SessionError::Ended(_))));
}

#[test]
fn a_late_client_gets_the_events_so_far_and_detach_is_per_client() {
    let (s, id, _, _) = session(Some(vec![Scripted::say("你好"), Scripted::say("再见")]));
    let sid = am_session_proto::SessionId(id.clone());
    let (mut a, mut b) = (s.client(), s.client());
    let first = a.attach(&sid).unwrap();
    first.input.send(SessionInput::Prompt { text: "在吗".into() }).unwrap();
    until(&first.events, idle);
    let late = b.attach(&sid).unwrap();
    let got = until(&late.events, turn_end);
    assert!(matches!(got[0], SessionEvent::Attached { .. }));
    assert!(got.contains(&SessionEvent::Text { text: "你好".into() }));
    until(&late.events, idle);
    a.detach(&sid);
    late.input.send(SessionInput::Prompt { text: "走了".into() }).unwrap();
    until(&late.events, turn_end);
    let rest: Vec<SessionEvent> = first.events.try_iter().collect();
    assert!(rest.iter().all(|e| !matches!(e, SessionEvent::Text { text } if text == "再见")), "{rest:?}");
}

#[test]
fn a_restarted_host_lists_resumes_and_restores_the_history() {
    let (s, id, root, _) = session(Some(vec![Scripted::say("第一回答")]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "第一问", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    drop(feed);
    drop(s);

    let m = model(vec![Scripted::say("第二回答")]);
    let again = host(&root, Some(m.clone()));
    let listed = again.list(None, None).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].info.id.0.as_str(), listed[0].info.state), (id.as_str(), SessionState::Idle));
    assert_eq!(again.list(Some("第一问"), None).unwrap().len(), 1, "prompts are searched");
    assert_eq!(again.list(Some("没有"), None).unwrap().len(), 0);
    let (snap, feed) = again.follow(&id, None).unwrap();
    assert!(snap.events.iter().any(|e| e.event == SessionEvent::Text { text: "第一回答".into() }));
    again.prompt(&id, "r2", "第二问", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, turn_end);
    let sent = &m.requests()[0].messages;
    let users: Vec<&str> = sent
        .iter()
        .filter_map(|m| match m {
            Message::User { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(users, ["第一问", "第二问"], "the model got the restored history");
    let history = again.history(&id, 0, 3).unwrap();
    assert_eq!(history.iter().map(|e| e.seq).collect::<Vec<_>>(), [0, 1, 2]);
    assert_eq!(again.history(&id, 2, 100).unwrap()[0].seq, 2);
}

#[test]
fn a_journal_cut_inside_a_turn_is_repaired() {
    let root = folder();
    let s = host(&root, Some(model(Vec::new())));
    let id = s.open(Some(&root.join("书")), "断了").unwrap().info.id.0;
    let journal = root.join(".sessions").join(&id).join("journal.jsonl");
    let mut text = String::new();
    for (seq, event) in [
        SessionEvent::Prompt { text: "写".into() },
        SessionEvent::State { state: SessionState::Running },
        SessionEvent::Text { text: "写到一半".into() },
    ]
    .into_iter()
    .enumerate()
    {
        let r = Record::Event { seq: seq as u64, at: "2026-12-09T00:00:00Z".into(), event };
        text.push_str(&serde_json::to_string(&r).unwrap());
        text.push('\n');
    }
    text.push_str("{\"kind\":\"mess");
    std::fs::write(&journal, text).unwrap();
    let (snap, _) = s.follow(&id, None).unwrap();
    let events: Vec<&SessionEvent> = snap.events.iter().map(|e| &e.event).collect();
    assert!(matches!(events[3], SessionEvent::Notice { level: Level::Warn, .. }));
    assert!(matches!(events[4], SessionEvent::TurnEnd { outcome: TurnOutcome::Failed { .. } }));
    assert_eq!(*events[5], SessionEvent::State { state: SessionState::Idle });
    assert!(!std::fs::read_to_string(&journal).unwrap().contains("\"mess"), "the torn line is cut off");
}

#[test]
fn a_repeated_request_runs_once() {
    let (s, id, _, _) = session(Some(vec![Scripted::say("一"), Scripted::say("二")]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "same", "一次", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    s.prompt(&id, "same", "一次", Delivery::Steer, Vec::new()).unwrap();
    let prompts =
        s.history(&id, 0, 100).unwrap().iter().filter(|e| matches!(e.event, SessionEvent::Prompt { .. })).count();
    assert_eq!(prompts, 1);
}

#[test]
fn prompts_steer_or_queue_and_the_queue_can_be_edited() {
    let (s, id, _, m) = session(Some(vec![
        Scripted::call_tool("w1", "write", json!({"text": "一"})),
        Scripted::say("写好了"),
        Scripted::say("第二件"),
        Scripted::say("第三件"),
    ]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "写", Delivery::Steer, Vec::new()).unwrap();
    let asked = feed_until(&feed, approval);
    let Some(SessionEvent::Approval { call, .. }) = asked.last() else { unreachable!() };
    s.prompt(&id, "r2", "顺便看看", Delivery::Steer, Vec::new()).unwrap();
    s.prompt(&id, "r3", "然后二", Delivery::Queue, Vec::new()).unwrap();
    s.prompt(&id, "r4", "然后三", Delivery::Queue, Vec::new()).unwrap();
    let (snap, _) = s.follow(&id, None).unwrap();
    let ids: Vec<u32> = snap.queue.iter().map(|q| q.id).collect();
    assert_eq!(snap.queue.iter().map(|q| q.text.as_str()).collect::<Vec<_>>(), ["然后二", "然后三"]);
    assert!(s.queue_edit(&id, ids[0], "然后二！").unwrap());
    assert!(s.queue_move(&id, ids[1], Some(ids[0])).unwrap());
    assert!(s.queue_remove(&id, ids[0]).unwrap());
    assert!(!s.queue_remove(&id, 99).unwrap());
    s.approve(&id, *call, true, false).unwrap();
    let got = feed_until(&feed, |e| matches!(e, SessionEvent::Text { text } if text == "第二件"));
    let prompts: Vec<&SessionEvent> = got.iter().filter(|e| matches!(e, SessionEvent::Prompt { .. })).collect();
    assert_eq!(
        prompts,
        [&SessionEvent::Prompt { text: "顺便看看".into() }, &SessionEvent::Prompt { text: "然后三".into() }]
    );
    let steered = m.unwrap().requests()[1]
        .messages
        .iter()
        .any(|m| matches!(m, Message::User { text } if text.contains("顺便看看")));
    assert!(steered, "the steer joined the turn in flight");
}

#[test]
fn approve_always_lets_the_tool_run_for_the_rest_of_the_session() {
    let (s, id, _, _) = session(Some(vec![
        Scripted::call_tool("w1", "write", json!({})),
        Scripted::say("一"),
        Scripted::call_tool("w2", "write", json!({})),
        Scripted::say("二"),
    ]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "写", Delivery::Steer, Vec::new()).unwrap();
    let asked = feed_until(&feed, approval);
    let Some(SessionEvent::Approval { call, .. }) = asked.last() else { unreachable!() };
    s.approve(&id, *call, true, true).unwrap();
    feed_until(&feed, idle);
    s.prompt(&id, "r2", "再写", Delivery::Steer, Vec::new()).unwrap();
    let got = feed_until(&feed, turn_end);
    assert!(!got.iter().any(approval), "{got:?}");
}

/// The profile of an agent whose `write` asks each time, though the configuration lets it run in the `auto` mode.
fn careful() -> Profile {
    let write = || BTreeSet::from(["write".to_string()]);
    Profile { auto_allow: write(), ask_each_time: write(), effort: Some(Effort::Medium), ..offers() }
}

/// Runs `prompt` until its call of `write` asks, and allows it as far as the session lets it.
#[allow(clippy::panic, clippy::unwrap_used, reason = "a test helper: the panic is the test's report")]
fn asks_and_allows(s: &Sessions, id: &str, request: &str) {
    let (_, feed) = s.follow(id, None).unwrap();
    s.prompt(id, request, "写", Delivery::Steer, Vec::new()).unwrap();
    let got = feed_until(&feed, |e| approval(e) || turn_end(e));
    let Some(SessionEvent::Approval { call, always, .. }) = got.last() else { panic!("it did not ask: {got:?}") };
    assert!(!always, "a client may offer to allow this call only");
    s.approve(id, *call, true, true).unwrap();
    let got = feed_until(&feed, idle);
    assert!(got.contains(&SessionEvent::Approved { call: *call, allow: true }), "the call itself is allowed");
}

#[test]
fn a_tool_that_asks_each_time_is_never_allowed_for_longer() {
    let root = folder();
    let turn = || [Scripted::call_tool("w", "write", json!({})), Scripted::say("好")];
    // a session of before the harness named the tool: the person allowed it for good
    let s = host(&root, Some(model(turn().into())));
    let id = s.open(Some(&root.join("书")), "旧").unwrap().info.id.0;
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "写", Delivery::Steer, Vec::new()).unwrap();
    let asked = feed_until(&feed, approval);
    let Some(SessionEvent::Approval { call, always, .. }) = asked.last() else { unreachable!() };
    assert!(always);
    s.approve(&id, *call, true, true).unwrap();
    feed_until(&feed, idle);
    drop(s);

    let script = std::iter::repeat_with(turn).take(4).flatten().collect();
    let s = host_with(&root, Some(model(script)), careful);
    asks_and_allows(&s, &id, "r2");
    asks_and_allows(&s, &id, "r3");
    s.configure(&id, Settings { mode: Some(Mode::Auto), ..Settings::default() }).unwrap();
    asks_and_allows(&s, &id, "r4");
    let fork = s.fork(&id, None, "分支").unwrap();
    assert_eq!(fork.forked.as_ref().map(|(from, _)| from), Some(&id));
    asks_and_allows(&s, &fork.info.id.0, "r5");
}

#[test]
fn a_session_opens_with_the_settings_picked_before_it() {
    let root = folder();
    let s = host_with(&root, Some(model(Vec::new())), careful);
    let folder = root.join("书");
    let picked = Settings { model: Some("fake-2".into()), effort: Some(Effort::High), mode: Some(Mode::Plan) };
    let view = s.open_with(Some(&folder), "新", picked.clone()).unwrap();
    assert_eq!(s.get(&view.info.id.0).unwrap().settings, picked);
    let other = Settings { model: Some("other".into()), ..Settings::default() };
    assert!(matches!(s.open_with(Some(&folder), "不", other), Err(SessionError::Invalid(_))));
    assert_eq!(s.list(None, None).unwrap().len(), 1, "a refused session is not made");
    let choices = s.workspace_choices(Some(&folder));
    assert_eq!(choices, s.choices(&view.info.id.0).unwrap());
    let defaults = Settings { model: Some("fake".into()), effort: Some(Effort::Medium), mode: Some(Mode::Ask) };
    assert_eq!(choices.defaults, defaults);
}

#[test]
fn an_archived_session_is_put_away_until_the_next_prompt() {
    let (s, id, root, _) = session(Some(vec![Scripted::call_tool("w1", "write", json!({})), Scripted::say("好")]));
    let folder = root.join("书");
    s.archive(&id, true).unwrap();
    assert_eq!(s.list(None, None).unwrap().len(), 0);
    assert_ne!(s.workspace_session(&folder, "另一个").unwrap(), id, "the latest session is one of the list");
    drop(s);
    let s = host(&root, Some(model(vec![Scripted::call_tool("w1", "write", json!({})), Scripted::say("好")])));
    let away = s.archived(None, Some(&folder)).unwrap();
    assert_eq!(away.iter().map(|v| (v.info.id.0.as_str(), v.archived)).collect::<Vec<_>>(), [(id.as_str(), true)]);
    s.archive(&id, false).unwrap();
    assert_eq!(s.archived(None, None).unwrap().len(), 0);
    s.archive(&id, true).unwrap();
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "写", Delivery::Steer, Vec::new()).unwrap();
    assert!(!s.get(&id).unwrap().archived, "a prompt takes it back");
    let asked = feed_until(&feed, approval);
    let Some(SessionEvent::Approval { call, .. }) = asked.last() else { unreachable!() };
    assert!(matches!(s.archive(&id, true), Err(SessionError::Busy(_))));
    s.approve(&id, *call, true, false).unwrap();
    feed_until(&feed, idle);
    assert_eq!(s.archived(None, None).unwrap().len(), 0);
}

#[test]
fn compactions_are_counted_and_an_older_journal_loads() {
    let (s, id, root, _) = session(Some(Vec::new()));
    drop(s);
    let events = [
        json!({ "type": "approval", "call": 1, "name": "write", "detail": "", "reason": null }),
        json!({ "type": "compacted", "reason": "auto", "before": 9, "summary": null }),
        json!({ "type": "compacted", "reason": "manual", "before": null, "summary": "前文" }),
    ];
    let lines: Vec<String> = events
        .iter()
        .enumerate()
        .map(|(seq, event)| json!({ "kind": "event", "seq": seq, "at": "t", "event": event }).to_string())
        .collect();
    std::fs::write(root.join(".sessions").join(&id).join("journal.jsonl"), lines.join("\n") + "\n").unwrap();
    let s = host(&root, Some(model(Vec::new())));
    assert_eq!(s.usage(&id).unwrap().compacted, 2);
    assert!(matches!(s.history(&id, 0, 1).unwrap()[0].event, SessionEvent::Approval { always: false, .. }));
}

#[test]
fn plan_mode_refuses_writes() {
    let (s, id, root, _) = session(Some(vec![Scripted::call_tool("w1", "write", json!({})), Scripted::say("只能看")]));
    s.configure(&id, Settings { mode: Some(Mode::Plan), ..Settings::default() }).unwrap();
    assert!(matches!(
        s.configure(&id, Settings { model: Some("other".into()), ..Settings::default() }),
        Err(SessionError::Invalid(_))
    ));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "写", Delivery::Steer, Vec::new()).unwrap();
    let got = feed_until(&feed, turn_end);
    assert!(got.iter().any(
        |e| matches!(e, SessionEvent::ToolDone { outcome: ToolOutcome::Failed, text, .. } if text.contains("mode_plan"))
    ));
    assert!(!root.join("书/text/001.md").exists());
}

#[test]
fn a_question_waits_for_the_first_answer() {
    let (s, id, _, _) = session(Some(vec![
        Scripted::call_tool("q1", "ask", json!({"question": "主角叫什么？", "options": ["阿光", "阿影"]})),
        Scripted::say("好的"),
    ]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "开始", Delivery::Steer, Vec::new()).unwrap();
    let asked = feed_until(&feed, |e| matches!(e, SessionEvent::Question { .. }));
    let Some(SessionEvent::Question { id: q, options, .. }) = asked.last() else { unreachable!() };
    assert_eq!(options, &["阿光", "阿影"]);
    s.answer(&id, *q, "阿光").unwrap();
    s.answer(&id, *q, "阿影").unwrap();
    let got = feed_until(&feed, turn_end);
    assert_eq!(got.iter().filter(|e| matches!(e, SessionEvent::Answered { .. })).count(), 1);
    assert!(got.iter().any(|e| matches!(e, SessionEvent::ToolDone { text, .. } if text == "阿光")));
}

#[test]
fn a_skipped_question_is_told_to_the_agent_as_skipped() {
    let (s, id, _, _) = session(Some(vec![
        Scripted::call_tool("q1", "ask", json!({"question": "主角叫什么？"})),
        Scripted::say("那我先定一个"),
    ]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "开始", Delivery::Steer, Vec::new()).unwrap();
    let asked = feed_until(&feed, |e| matches!(e, SessionEvent::Question { .. }));
    let Some(SessionEvent::Question { id: q, .. }) = asked.last() else { unreachable!() };
    s.answer(&id, *q, "").unwrap();
    let got = feed_until(&feed, turn_end);
    // the test agent's texts read each key as itself
    assert!(got.iter().any(|e| matches!(e, SessionEvent::ToolDone { text, .. } if text == "ask_skipped")), "{got:?}");
}

#[test]
fn a_write_is_shown_as_a_diff_and_a_revert_puts_it_back() {
    let (s, id, root, _) =
        session(Some(vec![Scripted::call_tool("w1", "write", json!({"text": "新的一章"})), Scripted::say("写好了")]));
    let file = root.join("书/text/001.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "旧的一章").unwrap();
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "改第一章", Delivery::Steer, Vec::new()).unwrap();
    let asked = feed_until(&feed, approval);
    let Some(SessionEvent::Approval { call, .. }) = asked.last() else { unreachable!() };
    assert!(matches!(s.revert(&id, 0), Err(SessionError::Busy(_))));
    s.approve(&id, *call, true, false).unwrap();
    let got = feed_until(&feed, idle);
    let diff = got.iter().find_map(|e| match e {
        SessionEvent::Diff { path, lines, .. } => Some((path.clone(), lines.clone())),
        _ => None,
    });
    let (path, lines) = diff.expect("a diff");
    assert_eq!(path, "text/001.md");
    assert!(lines.iter().any(|r| r.change == Change::Added && r.text == "新的一章"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "新的一章");
    s.revert(&id, 0).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "旧的一章");
    let events = s.history(&id, 0, 100).unwrap();
    assert_eq!(events[0].event, SessionEvent::Prompt { text: "改第一章".into() });
    assert!(events
        .iter()
        .any(|e| matches!(&e.event, SessionEvent::Notice { text, .. } if text.contains("text/001.md"))));
    assert!(!events.iter().any(|e| matches!(e.event, SessionEvent::Diff { .. })));
}

#[test]
fn a_fork_holds_the_events_and_history_up_to_its_point() {
    let (s, id, root, _) = session(Some(vec![Scripted::say("一"), Scripted::say("二")]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "第一", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    let cut = s.history(&id, 0, 100).unwrap().iter().find(|e| turn_end(&e.event)).unwrap().seq;
    s.prompt(&id, "r2", "第二", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    let fork = s.fork(&id, Some(cut), "分支").unwrap().info.id.0;
    let forked = s.history(&fork, 0, 100).unwrap();
    assert_eq!(forked.last().unwrap().seq, cut);
    assert!(!forked.iter().any(|e| e.event == SessionEvent::Prompt { text: "第二".into() }));
    assert!(s.history(&id, 0, 100).unwrap().iter().any(|e| e.event == SessionEvent::Prompt { text: "第二".into() }));
    drop(s);
    let m = model(vec![Scripted::say("分支回答")]);
    let again = host(&root, Some(m.clone()));
    let (_, feed) = again.follow(&fork, None).unwrap();
    again.prompt(&fork, "r3", "分支问", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, turn_end);
    let users: Vec<String> = m.requests()[0]
        .messages
        .iter()
        .filter_map(|m| match m {
            Message::User { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(users, ["第一", "分支问"]);
}

#[test]
fn turns_are_priced_counted_and_marked_read() {
    let (s, id, _, _) = session(Some(vec![Scripted::say("一")]));
    let notices = s.notices();
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "算钱", Delivery::Steer, Vec::new()).unwrap();
    let got = feed_until(&feed, idle);
    let cost = got.iter().rev().find_map(|e| match e {
        SessionEvent::Usage { cost_micros, tokens, .. } => Some((*cost_micros, tokens.input)),
        _ => None,
    });
    let (cost, input) = cost.expect("a usage report");
    assert_eq!(cost, Some(input));
    let usage = s.usage(&id).unwrap();
    assert_eq!(usage.turns.len(), 1);
    assert_eq!(usage.totals.cost_micros, Some(input));
    assert!(usage.context_used.is_some());
    assert!(s.get(&id).unwrap().unread);
    s.mark(&id, false).unwrap();
    assert!(!s.get(&id).unwrap().unread);
    s.mark(&id, true).unwrap();
    assert!(s.get(&id).unwrap().unread);
    let seen: Vec<_> = notices.try_iter().collect();
    assert!(seen.iter().any(|n| n.state == SessionState::Running));
    assert_eq!(s.choices(&id).unwrap().models, ["fake", "fake-2"]);
    assert!(s.commands(&id).unwrap().iter().any(|c| c.name == "fork"));
}

#[test]
fn sessions_list_pinned_first_and_can_be_renamed_and_deleted() {
    let root = folder();
    let s = host(&root, Some(model(Vec::new())));
    let notices = s.notices();
    let a = s.open(Some(&root.join("书")), "甲").unwrap().info.id.0;
    let b = s.open(None, "乙").unwrap().info.id.0;
    s.pin(&b, true).unwrap();
    s.rename(&a, "甲二").unwrap();
    let list = s.list(None, None).unwrap();
    assert_eq!(list[0].info.id.0, b);
    let told: Vec<_> = notices.try_iter().map(|n| (n.id, n.workspace, n.gone)).collect();
    let (inside, none) = ((a.clone(), Some("书".to_string()), false), (b.clone(), None, false));
    assert_eq!(told, [inside.clone(), none.clone(), none, inside]);
    assert_eq!(s.list(None, Some(&root.join("书"))).unwrap()[0].info.title, "甲二");
    assert_eq!(s.workspace_session(&root.join("书"), "新").unwrap(), a);
    s.delete(&a).unwrap();
    assert!(notices.try_iter().any(|n| n.id == a && n.gone));
    assert!(matches!(s.get(&a), Err(SessionError::NotFound(_))));
    assert_eq!(s.list(None, None).unwrap().len(), 1);
}

/// An answer whose call held `input` tokens.
fn said(text: &str, input: u64) -> Scripted {
    Scripted::Answer {
        events: vec![am_backend_proto::Event::Text { text: text.into() }],
        end: am_backend_proto::CallEnd {
            reply: am_backend_proto::Reply { text: text.into(), calls: Vec::new() },
            stop: am_backend_proto::Stop::EndTurn,
            usage: Usage { input, output: 5, ..Usage::default() },
            model: "fake".into(),
            provider: None,
        },
    }
}

#[test]
#[allow(clippy::panic, reason = "the panic is the test's report")]
fn a_full_context_is_compacted_and_a_restarted_host_goes_on_from_the_summary() {
    let (s, id, root, _) = session(Some(vec![said("第一回答", 99_500), said("要点", 50), Scripted::say("第二回答")]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "第一问", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    s.prompt(&id, "r2", "第二问", Delivery::Steer, Vec::new()).unwrap();
    let got = feed_until(&feed, turn_end);
    let told = got.iter().find(|e| matches!(e, SessionEvent::Compacted { .. }));
    assert!(
        matches!(told, Some(SessionEvent::Compacted { before: Some(99_505), summary: Some(s), .. }) if s == "要点"),
        "{got:?}"
    );
    feed_until(&feed, idle);
    drop(feed);
    drop(s);

    let m = model(vec![Scripted::say("第三回答")]);
    let again = host(&root, Some(m.clone()));
    let (_, feed) = again.follow(&id, None).unwrap();
    again.prompt(&id, "r3", "第三问", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, turn_end);
    let sent = &m.requests()[0].messages;
    let Message::User { text } = &sent[0] else { panic!("{sent:?}") };
    assert!(text.starts_with(COMPACTED_PREAMBLE) && text.contains("要点"), "{text}");
    assert_eq!(users(&sent[1..]), ["第二问", "第三问"], "the newest message stayed, the rest is the summary");
}

/// Long before any of these tests.
const LONG_AGO: &str = "2000-01-01T00:00:00Z";

#[test]
fn a_session_is_news_once_while_it_waits_or_since_its_last_turn_ended() {
    let (s, id, root, _) =
        session(Some(vec![Scripted::call_tool("w1", "write", json!({})), Scripted::say("一"), Scripted::say("二")]));
    assert_eq!(s.news(Some(LONG_AGO)).len(), 0, "nothing was said yet");
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "写", Delivery::Steer, Vec::new()).unwrap();
    let asked = feed_until(&feed, |e| *e == SessionEvent::State { state: SessionState::Waiting });
    let call = asked.iter().find_map(|e| if let SessionEvent::Approval { call, .. } = e { Some(*call) } else { None });
    let waits = s.news(None);
    assert_eq!(waits.iter().map(|n| &n.what).collect::<Vec<_>>(), [&SessionNewsKind::Waits(Waiting::Approval)]);
    assert_eq!((waits[0].id.as_str(), waits[0].title.as_str(), waits[0].settled), (id.as_str(), "火影同人", false));
    s.approve(&id, call.unwrap(), true, false).unwrap();
    feed_until(&feed, idle);
    s.prompt(&id, "r2", "再说", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);

    assert_eq!(s.news(None).len(), 0, "it waits for nothing");
    assert_eq!(s.news(Some("2999-01-01T00:00:00Z")).len(), 0);
    let ended = s.news(Some(LONG_AGO));
    assert_eq!(ended.len(), 1, "two turns, one piece of news");
    assert_eq!((&ended[0].what, ended[0].settled), (&SessionNewsKind::Ended(TurnOutcome::Done), false));
    drop(feed);
    drop(s);
    let s = host(&root, Some(model(Vec::new())));
    assert_eq!(s.news(Some(LONG_AGO)), ended, "told from the journal by a host that did not run it");
    s.mark(&id, false).unwrap();
    assert!(s.news(Some(LONG_AGO))[0].settled, "read on another client");
    s.archive(&id, true).unwrap();
    assert_eq!(s.news(Some(LONG_AGO)).len(), 0);
}

#[test]
fn a_turn_the_host_stopped_in_is_news_and_its_journal_stays_as_it_is() {
    let (s, id, root, _) = session(Some(Vec::new()));
    drop(s);
    let events = [json!({ "type": "prompt", "text": "写" }), json!({ "type": "state", "state": "running" })];
    let lines: Vec<String> = events
        .iter()
        .enumerate()
        .map(|(seq, e)| json!({ "kind": "event", "seq": seq, "at": "2026-12-24T08:00:01Z", "event": e }).to_string())
        .collect();
    let journal = root.join(".sessions").join(&id).join("journal.jsonl");
    std::fs::write(&journal, lines.join("\n") + "\n").unwrap();
    let before = std::fs::read(&journal).unwrap();
    let s = host(&root, Some(model(Vec::new())));
    let news = s.news(Some("2026-12-24T08:00:00Z"));
    assert_eq!((news.len(), news[0].at.as_str(), news[0].settled), (1, "2026-12-24T08:00:01Z", false));
    assert!(matches!(&news[0].what, SessionNewsKind::Ended(TurnOutcome::Failed { .. })), "{news:?}");
    assert_eq!(s.news(Some("2026-12-24T08:00:02Z")).len(), 0);
    assert_eq!(std::fs::read(&journal).unwrap(), before);
}

#[test]
fn compaction_asked_for_between_turns_summarizes_the_conversation() {
    let (s, id, _, m) = session(Some(vec![Scripted::say("回答"), said("要点", 50)]));
    let m = m.unwrap();
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "问", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    s.compact(&id, "r2").unwrap();
    let got = feed_until(&feed, idle);
    assert!(got.iter().any(|e| matches!(e, SessionEvent::Compacted { .. })), "{got:?}");
    assert_eq!(m.requests()[1].messages.last(), Some(&Message::user(COMPACT_PROMPT)));
}

#[test]
#[allow(clippy::panic, reason = "the panic is the test's report")]
fn a_large_result_is_kept_whole_and_read_back_by_lines() {
    let script = vec![
        Scripted::call_tool("d1", "dump", json!({})),
        Scripted::call_tool("r1", "read_result", json!({"id": "d1", "offset": 900, "limit": 2})),
        Scripted::say("读完了"),
    ];
    let (s, id, _, m) = session(Some(script));
    let m = m.unwrap();
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "看看", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    let requests = m.requests();
    let Some(Message::ToolResult { text, .. }) = requests[1].messages.last() else { panic!("{:?}", requests[1]) };
    assert!(text.chars().count() <= 5_000, "{}", text.chars().count());
    assert!(text.starts_with("第1行\n") && text.contains("第2000行") && text.contains("kept as d1"), "{text}");
    let Some(Message::ToolResult { text, .. }) = requests[2].messages.last() else { panic!("{:?}", requests[2]) };
    assert!(text.starts_with("900\t第900行\n901\t第901行\n"), "{text}");
}

#[test]
fn a_failed_compaction_asked_for_is_told_as_failed_not_as_nothing_to_do() {
    let down = Scripted::Fail(am_backend_proto::CallError::Status { code: 500, body: "down".into() });
    let (s, id, _, _) = session(Some(vec![Scripted::say("回答"), down]));
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "问", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    s.compact(&id, "r2").unwrap();
    let got = feed_until(&feed, idle);
    assert!(got.iter().any(|e| matches!(e, SessionEvent::Compacting { .. })), "{got:?}");
    assert!(
        got.iter().any(|e| matches!(e, SessionEvent::CompactFailed { error, .. } if error.contains("down"))),
        "{got:?}"
    );
    assert!(!got.iter().any(|e| matches!(e, SessionEvent::Notice { .. })), "{got:?}");
}

/// Where the agents of these tests find skills: `skills/` in the workspace.
fn root_skills(workspace: Option<&Path>) -> PathBuf {
    workspace.map_or_else(PathBuf::new, |w| w.join("skills"))
}

#[test]
#[allow(clippy::panic, reason = "the panic is the test's report")]
fn a_skill_is_listed_loaded_by_the_model_and_invoked_by_the_person() {
    let root = folder();
    let dir = root.join("书/skills/outline");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: outline\ndescription: Plan a volume before writing it.\n---\nWrite the beats.\n",
    )
    .unwrap();
    let script = vec![
        Scripted::call_tool("s1", "skill", json!({"name": "outline"})),
        Scripted::say("好"),
        Scripted::say("再好"),
    ];
    let m = model(script);
    let s = host(&root, Some(m.clone()));
    let id = s.open(Some(&root.join("书")), "火影同人").unwrap().info.id.0;
    let (_, feed) = s.follow(&id, None).unwrap();
    s.prompt(&id, "r1", "列提纲", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    s.prompt(&id, "r2", "/outline 第三卷", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    let requests = m.requests();
    let listed = requests[0].system.iter().any(|s| s.text.contains("- `outline`: Plan a volume before writing it."));
    assert!(listed, "{:?}", requests[0].system);
    let Some(Message::ToolResult { text, .. }) = requests[1].messages.last() else { panic!("{:?}", requests[1]) };
    assert!(text.starts_with("<skill_content name=\"outline\">") && text.contains("Write the beats."), "{text}");
    let Some(Message::User { text }) = requests[2].messages.last() else { panic!("{:?}", requests[2]) };
    assert!(text.contains("Write the beats.") && text.ends_with("第三卷"), "{text}");
    let offered = s.commands(&id).unwrap();
    assert!(
        offered.iter().any(|c| c.name == "outline" && c.about == "Plan a volume before writing it."),
        "{offered:?}"
    );
}

#[test]
fn what_the_agent_remembers_holds_in_the_next_session_and_the_person_can_delete_it() {
    let root = folder();
    std::fs::write(root.join("书/AGENTS.md"), "Chapters are 3,000 characters.").unwrap();
    let script = vec![
        Scripted::call_tool("m1", "remember", json!({"text": "The author likes short chapters."})),
        Scripted::say("记住了"),
        Scripted::say("好"),
    ];
    let m = model(script);
    let s = host(&root, Some(m.clone()));
    let first = s.open(Some(&root.join("书")), "一").unwrap().info.id.0;
    let (_, feed) = s.follow(&first, None).unwrap();
    s.prompt(&first, "r1", "记住我喜欢短章", Delivery::Steer, Vec::new()).unwrap();
    let got = feed_until(&feed, idle);
    let told = SessionEvent::Notice { level: Level::Info, text: "Remembered: The author likes short chapters.".into() };
    assert!(got.contains(&told), "{got:?}");
    let second = s.open(Some(&root.join("书")), "二").unwrap().info.id.0;
    let (_, feed) = s.follow(&second, None).unwrap();
    s.prompt(&second, "r2", "开始", Delivery::Steer, Vec::new()).unwrap();
    feed_until(&feed, idle);
    let system: String = m.requests()[2].system.iter().map(|s| s.text.as_str()).collect();
    let kept = s.memory(&second).unwrap().unwrap();
    let [entry] = &kept[..] else { unreachable!("{kept:?}") };
    assert_eq!(
        (entry.text.as_str(), entry.session.as_deref()),
        ("The author likes short chapters.", Some(first.as_str()))
    );
    assert!(entry.at.is_some());
    assert!(system.contains(&format!("[{}] The author likes short chapters.", entry.id)), "{system}");
    assert!(system.contains("Chapters are 3,000 characters."), "{system}");
    let place = root.join("书");
    assert_eq!(s.workspace_memory(Some(&place)), Some(kept.clone()), "listed with no session open");
    assert_eq!(s.workspace_forget(Some(&place), "000000000000").unwrap(), None, "no such entry");
    assert_eq!(s.forget(&second, &entry.id).unwrap(), Some(entry.clone()));
    assert_eq!(s.memory(&second).unwrap(), Some(Vec::new()));
    assert_eq!(s.forget(&second, &entry.id).unwrap(), None);
}

#[test]
fn a_prompt_sent_as_a_turn_ends_is_answered() {
    let (s, id, _root, _m) = session(Some((0..200).map(|_| Scripted::say("好")).collect()));
    let (_, feed) = s.follow(&id, None).unwrap();
    for n in 0..100 {
        s.prompt(&id, &format!("a{n}"), "一", Delivery::Steer, Vec::new()).unwrap();
        feed_until(&feed, turn_end);
        s.prompt(&id, &format!("b{n}"), "二", Delivery::Steer, Vec::new()).unwrap();
        feed_until(&feed, turn_end);
        feed_until(&feed, idle);
    }
}
