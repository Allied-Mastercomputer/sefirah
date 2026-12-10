//! The turn thread of a session: it builds the agent (its parts from the maker, put together with the session's
//! approvals, policy, call hooks and cache key), restores the conversation from the journal, then runs each turn it is sent and,
//! after each, what waits (prompts that reached the inbox late, then the queue).

use std::sync::mpsc;
use std::sync::Arc;

use am_agent_loop::{Agent, Conversation, LoopEvent};
use am_backend_proto::Message;
use am_session_proto::{Level, SessionEvent, SessionState};

use super::{lock, Bridge, Live};
use crate::maker::{cache_key, AgentError, AgentMaker, Link};
use crate::map::LoopMap;
use crate::policy::SessionTools;
use crate::ports::CallHook;
use crate::views::Settings;

/// Start the turn thread of `live`, whose model history so far is `messages`.
pub(crate) fn spawn(
    live: &Arc<Live>,
    maker: Arc<dyn AgentMaker>,
    hooks: Vec<Arc<dyn CallHook>>,
    messages: Vec<Message>,
) {
    let (tx, rx) = mpsc::channel::<String>();
    lock(&live.ctl).turns = Some(tx);
    let runner = Arc::clone(live);
    let thread = std::thread::spawn(move || {
        let live = runner;
        let mut built = live.meta().settings;
        let mut agent = match build(&live, maker.as_ref(), &hooks, &built) {
            Ok(agent) => agent,
            Err(e) => {
                live.tell(SessionEvent::Notice { level: Level::Fail, text: e.to_string() });
                live.set_state(SessionState::Ended, None);
                lock(&live.ctl).turns = None;
                return;
            }
        };
        agent.restore(Conversation { messages });
        lock(&live.ctl).inbox = Some(agent.inbox());
        for first in rx {
            let mut next = Some(first);
            while let Some(text) = next {
                let wanted = live.meta().settings;
                if wanted != built {
                    match build(&live, maker.as_ref(), &hooks, &wanted) {
                        Ok(mut fresh) => {
                            fresh.restore(agent.conversation().clone());
                            agent = fresh;
                            lock(&live.ctl).inbox = Some(agent.inbox());
                        }
                        Err(e) => {
                            let text = format!("the new settings did not apply: {e}");
                            live.tell(SessionEvent::Notice { level: Level::Warn, text });
                        }
                    }
                    built = wanted;
                }
                run(&live, &mut agent, &text);
                next = live.after_turn();
            }
        }
    });
    lock(&live.ctl).thread = Some(thread);
}

/// One turn: its loop events told as session events, its messages kept in the journal.
fn run(live: &Arc<Live>, agent: &mut Agent, text: &str) {
    let cancel = live.new_turn();
    live.set_state(SessionState::Running, None);
    let mut map = LoopMap::new(Arc::clone(&live.ids), Arc::clone(&live.profile.pricing));
    agent.run_turn(text, &cancel, &mut |e| {
        match &e {
            LoopEvent::Appended { message } => {
                let calls = matches!(message, Message::Assistant { reply } if !reply.calls.is_empty());
                live.note(message, calls);
            }
            LoopEvent::StepEnded { usage, .. } => {
                live.sent(usage.input + usage.cache_read + usage.cache_write);
            }
            _ => {}
        }
        for event in map.event(e) {
            live.tell(event);
        }
    });
    live.sync();
}

/// The agent of `live` with `settings`: the maker's parts, the session's tools policy, approvals and cache key.
fn build(
    live: &Arc<Live>,
    maker: &dyn AgentMaker,
    hooks: &[Arc<dyn CallHook>],
    settings: &Settings,
) -> Result<Agent, AgentError> {
    let link = Link { id: live.id.clone(), messages: live.messages.clone(), settings: settings.clone() };
    let parts = maker.make(live.workspace.as_deref(), &link)?;
    let mut config = parts.config;
    config.cache_key = Some(cache_key(&live.id));
    if let Some(effort) = settings.effort {
        config.thinking = Some(effort.thinking());
    }
    let tools = SessionTools::new(parts.tools, Arc::clone(live), parts.texts, hooks.to_vec());
    let agent = Agent::new(parts.model, Arc::new(tools), parts.prompt, config)
        .with_approvals(Arc::new(Bridge { live: Arc::clone(live) }));
    Ok(match parts.context {
        Some(context) => agent.with_context(context),
        None => agent,
    })
}
