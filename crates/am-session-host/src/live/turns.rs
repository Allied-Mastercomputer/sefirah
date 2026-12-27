//! The turn thread of a session: it builds the agent (its parts from the maker, put together with the session's
//! approvals, policy, call hooks and cache key), restores the conversation from the journal, then runs each turn it is sent and,
//! after each, what waits (prompts that reached the inbox late, then the queue).

use std::sync::mpsc;
use std::sync::Arc;

use am_agent_claude_code::ClaudeAgent;
use am_agent_loop::{
    compacted_message, Agent, CompactOutcome, Compaction, Conversation, LoopEvent, NoContext, PromptSource, TurnRunner,
};
use am_backend_proto::{Message, Section};
use am_session_proto::{Level, SessionEvent, SessionState};

use am_session_tools::LocalTools;

use super::{lock, Bridge, Live, Work};
use crate::context::{self, REMEMBER};
use crate::maker::{cache_key, AgentError, AgentMaker, Link, Way};
use crate::map::LoopMap;
use crate::policy::SessionTools;
use crate::ports::{CallHook, NoPrices, Pricing};
use crate::skills::{self, Skill, WithSections, SKILL};
use crate::views::Settings;

/// The folder of a session a program runs its turns in, inside the session's own.
const PROGRAM: &str = "program";

/// What runs the turns now, and what its tokens cost.
struct Runner {
    turns: Box<dyn TurnRunner>,
    pricing: Arc<dyn Pricing>,
    /// The skills a prompt's `/name` loads.
    skills: Arc<Vec<Skill>>,
}

/// What a session's runner is built from, besides its settings.
pub(crate) struct Workshop {
    pub(crate) maker: Arc<dyn AgentMaker>,
    pub(crate) hooks: Vec<Arc<dyn CallHook>>,
    pub(crate) tools: LocalTools,
}

/// Start the turn thread of `live`, whose model history so far is `messages`.
pub(crate) fn spawn(live: &Arc<Live>, shop: Workshop, messages: Vec<Message>) {
    let (tx, rx) = mpsc::channel::<Work>();
    lock(&live.ctl).turns = Some(tx);
    let runner = Arc::clone(live);
    let thread = std::thread::spawn(move || {
        let live = runner;
        let mut built = live.meta().settings;
        let mut agent = match build(&live, &shop, &built) {
            Ok(agent) => agent,
            Err(e) => {
                live.tell(SessionEvent::Notice { level: Level::Fail, text: e.to_string() });
                live.set_state(SessionState::Ended, None);
                lock(&live.ctl).turns = None;
                return;
            }
        };
        agent.turns.restore(Conversation { messages }, live.meta().native);
        lock(&live.ctl).inbox = Some(agent.turns.inbox());
        for first in rx {
            let mut next = Some(first);
            while let Some(work) = next {
                let wanted = live.meta().settings;
                if wanted != built {
                    match build(&live, &shop, &wanted) {
                        Ok(mut fresh) => {
                            // the program's session waits in the meta while the other way runs
                            fresh.turns.restore(agent.turns.conversation().clone(), live.meta().native);
                            agent = fresh;
                            lock(&live.ctl).inbox = Some(agent.turns.inbox());
                        }
                        Err(e) => {
                            let text = format!("the new settings did not apply: {e}");
                            live.tell(SessionEvent::Notice { level: Level::Warn, text });
                        }
                    }
                    built = wanted;
                }
                run(&live, &mut agent, &work);
                next = live.after_turn();
            }
        }
    });
    lock(&live.ctl).thread = Some(thread);
}

/// One turn: its loop events told as session events, its messages kept in the journal.
fn run(live: &Arc<Live>, agent: &mut Runner, work: &Work) {
    let cancel = live.new_turn();
    live.set_state(SessionState::Running, None);
    let mut map = LoopMap::new(Arc::clone(&live.ids), Arc::clone(&agent.pricing));
    let mut sink = |e: LoopEvent| {
        match &e {
            LoopEvent::Appended { message } => {
                let calls = matches!(message, Message::Assistant { reply } if !reply.calls.is_empty());
                live.note(message, calls);
            }
            LoopEvent::StepEnded { usage, .. } => {
                live.sent(usage.input + usage.cache_read + usage.cache_write);
            }
            LoopEvent::Compacted { summary: Some(summary), kept: Some(kept), .. } => {
                live.compacted(compacted_message(summary), *kept);
            }
            _ => {}
        }
        for event in map.event(e) {
            live.tell(event);
        }
        if live.unsaved() {
            // nothing more of this turn would be kept
            cancel.cancel();
        }
    };
    match work {
        Work::Prompt(text) => {
            let text = skills::expand(&agent.skills, text).unwrap_or_else(|| text.clone());
            agent.turns.run_turn(&text, &cancel, &mut sink);
        }
        Work::Resume => {
            agent.turns.resume(&cancel, &mut sink);
        }
        Work::Compact => {
            let text = match agent.turns.compact(&cancel, &mut sink) {
                CompactOutcome::Nothing => Some("There was nothing to compact."),
                CompactOutcome::Unsupported => Some("This way of running the agent cannot compact on request."),
                CompactOutcome::Compacted | CompactOutcome::Failed | CompactOutcome::Cancelled => None,
            };
            if let Some(text) = text {
                live.tell(SessionEvent::Notice { level: Level::Info, text: text.to_string() });
            }
        }
    }
    if let Some(native) = agent.turns.native() {
        if let Err(e) = live.update(|meta| meta.native = Some(native)) {
            // the next turn then hands the history over instead
            tracing::warn!(session = %live.id, "the program's session was not kept: {e}");
        }
    }
    live.sync();
}

/// What runs the turns of `live` with `settings`: the maker's parts, the session's tools policy, approvals and cache key.
fn build(live: &Arc<Live>, shop: &Workshop, settings: &Settings) -> Result<Runner, AgentError> {
    let link = Link { id: live.id.clone(), messages: live.messages.clone(), settings: settings.clone() };
    let mut parts = shop.maker.make(live.workspace.as_deref(), &link)?;
    parts.tools = crate::mcp::attach(live, parts.tools);
    let mut config = parts.config;
    config.cache_key = Some(cache_key(&live.id));
    if let Some(effort) = settings.effort {
        config.thinking = Some(effort.thinking());
    }
    let offered = parts.tools.tools();
    let offers = |name: &str| offered.iter().any(|t| t.spec.name == name);
    let skills = Arc::new(skills::discover(&live.profile.skills));
    let profile = &live.profile;
    let extra: Vec<Section> = [
        context::instructions(&profile.instructions, context::INSTRUCTIONS_LIMIT, &parts.texts),
        profile
            .memory
            .as_deref()
            .filter(|_| offers(REMEMBER))
            .and_then(|m| context::memory(m, context::MEMORY_LIMIT, &parts.texts)),
        offers(SKILL).then(|| skills::catalog(&skills, &parts.texts)).flatten(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let prompt: Arc<dyn PromptSource> =
        if extra.is_empty() { parts.prompt } else { Arc::new(WithSections { inner: parts.prompt, extra }) };
    let tools = SessionTools::new(parts.tools, Arc::clone(live), parts.texts, shop.hooks.clone(), Arc::clone(&skills));
    let approvals = Arc::new(Bridge { live: Arc::clone(live) });
    let context = parts.context.unwrap_or_else(|| Arc::new(NoContext));
    Ok(match parts.way {
        Way::Api(model) => {
            if config.compact.is_none() {
                config.compact = live.profile.context_window.map(Compaction::for_window);
            }
            let agent = Agent::new(model, Arc::new(tools), prompt, config);
            let turns = Box::new(agent.with_approvals(approvals).with_context(context));
            Runner { turns, pricing: Arc::clone(&live.profile.pricing), skills }
        }
        Way::Program(program) => {
            let settings = am_agent_claude_code::Settings {
                runner: program.runner,
                exe: program.exe,
                env: program.env,
                model: config.model,
                effort: config.thinking,
                max_steps: config.max_steps,
                folder: live.folder().join(PROGRAM),
            };
            let agent = ClaudeAgent::new(settings, Arc::new(shop.tools.clone()), Arc::new(tools), prompt);
            let agent = agent.with_programs(program.programs).with_approvals(approvals).with_context(context);
            // the person's plan pays, not a price per token
            Runner { turns: Box::new(agent), pricing: Arc::new(NoPrices), skills }
        }
    })
}
