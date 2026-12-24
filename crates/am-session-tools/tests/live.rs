//! The real program over the real server. It uses the signed-in account and a small model, so it runs only when asked:
//! `cargo test -p am-session-tools --test live -- --ignored --nocapture`; `LIVE_WAIT` is how many seconds the
//! approval takes.
#![allow(clippy::unwrap_used, reason = "test helpers: a failed unwrap is the report")]

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use am_agent_claude_code::{ClaudeAgent, Settings};
use am_agent_loop::{ApprovalRequest, Approvals, Decision, EndReason, LoopEvent, TurnRunner as _};
use am_backend_proto::{Cancel, Effort, Env, Message, Section};
use am_backend_testkit::Library;
use am_session_tools::LocalTools;

struct Slow(Duration);

impl Approvals for Slow {
    fn ask(&self, _: &ApprovalRequest, _: &Cancel) -> Decision {
        thread::sleep(self.0);
        Decision::Allow
    }
}

#[test]
#[ignore = "runs the real program on the signed-in account"]
fn a_chat_on_the_real_program() {
    let wait = std::env::var("LIVE_WAIT").ok().and_then(|s| s.parse().ok()).unwrap_or(2);
    let env = std::env::vars().fold(Env::new(), |env, (k, v)| env.var(k, v));
    let exe = am_backend_process::find_executable(&env, "claude").unwrap();
    let folder = std::env::temp_dir().join(format!("am-session-tools-live-{}", std::process::id()));
    let settings = Settings {
        runner: "claude".into(),
        exe,
        env,
        model: "haiku".into(),
        effort: Some(Effort::Low),
        max_steps: 10,
        folder: folder.clone(),
    };
    let tools = Arc::new(Library::default());
    let prompt =
        vec![Section::new("role", "You are the clerk of a toy library. Use the tools. Answer in one short sentence.")];
    let mut agent = ClaudeAgent::new(settings, Arc::new(LocalTools::new()), tools.clone(), Arc::new(prompt))
        .with_approvals(Arc::new(Slow(Duration::from_secs(wait))));
    for input in ["Read shelves 1 and 2, then label shelf 2 with n=2.", "Which shelf did you label? Use no tool."] {
        let end = agent.run_turn(input, &Cancel::new(), &mut |e| {
            if let LoopEvent::Appended { message } = e {
                println!("{message:?}");
            }
        });
        println!("{end:?}");
        assert_eq!(end.reason, EndReason::Done);
    }
    let ran = tools.ran();
    assert_eq!(ran.iter().filter(|n| *n == "label").count(), 1, "{ran:?}");
    let Some(Message::Assistant { reply }) = agent.conversation().messages.last() else { unreachable!() };
    assert!(reply.text.contains('2'), "{}", reply.text);
    let _ = std::fs::remove_dir_all(folder);
}
