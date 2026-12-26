//! The session's side of the tools: the mode and the tools the author allowed decide what runs without asking, the
//! `ask` tool asks the author through the session, and the call hooks run around each call that may write.

use std::collections::BTreeSet;
use std::sync::Arc;

use am_agent_loop::{Gate, ToolHost, ToolInfo, ToolOutput};
use am_backend_proto::{Cancel, ToolCall};
use serde_json::Value;

use super::live::Live;
use super::maker::Texts;
use super::ports::{CallHook, SessionHandle};
use super::results::{self, READ_RESULT};
use super::skills::{self, Skill, SKILL};
use super::views::Mode;

/// The tool the agent asks the author with; its spec (and texts) are the maker's.
pub const ASK: &str = "ask";

/// A session's tools: the maker's, under the session's policy.
pub(crate) struct SessionTools {
    inner: Arc<dyn ToolHost>,
    session: SessionHandle,
    texts: Texts,
    hooks: Vec<Arc<dyn CallHook>>,
    reads: BTreeSet<String>,
    /// The maker offers [`READ_RESULT`], so a result over the limit is kept whole.
    keeps: bool,
    /// The skills the `skill` tool loads.
    skills: Arc<Vec<Skill>>,
}

impl SessionTools {
    pub(crate) fn new(
        inner: Arc<dyn ToolHost>,
        live: Arc<Live>,
        texts: Texts,
        hooks: Vec<Arc<dyn CallHook>>,
        skills: Arc<Vec<Skill>>,
    ) -> SessionTools {
        let offered = inner.tools();
        let keeps = offered.iter().any(|t| t.spec.name == READ_RESULT);
        let reads = offered.into_iter().filter(|t| t.read_only).map(|t| t.spec.name).collect();
        SessionTools { inner, session: SessionHandle(live), texts, hooks, reads, keeps, skills }
    }

    /// `out`, the result of `call`, as the model gets it: kept whole and shown by its head and tail when it is over
    /// the limit; as it is when it cannot be kept.
    fn bounded(&self, call: &ToolCall, out: ToolOutput) -> ToolOutput {
        let live = &self.session.0;
        let limit = live.profile.result_limit.unwrap_or(results::RESULT_LIMIT);
        if !self.keeps || out.text.chars().count() <= limit {
            return out;
        }
        if let Err(e) = results::keep(&live.folder(), &call.id, &out.text) {
            tracing::warn!(session = %live.id, "a large result was not kept: {e}");
            return out;
        }
        ToolOutput { text: results::preview(&out.text, &call.id, limit, &self.texts), ..out }
    }

    fn ask(&self, call: &ToolCall, cancel: &Cancel) -> ToolOutput {
        let text = call.input.get("question").and_then(Value::as_str).unwrap_or_default().trim().to_string();
        if text.is_empty() {
            return ToolOutput::failed((self.texts)("ask_empty"));
        }
        let options = call
            .input
            .get("options")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_str).map(str::to_string).collect());
        match self.session.0.ask(&text, options, cancel) {
            // an empty answer is the person's skip, told apart from an answer that was lost
            Some(answer) if answer.trim().is_empty() => ToolOutput::ok((self.texts)("ask_skipped")),
            Some(answer) => ToolOutput::ok(answer),
            None => ToolOutput::failed((self.texts)("ask_cancelled")),
        }
    }
}

impl ToolHost for SessionTools {
    fn tools(&self) -> Vec<ToolInfo> {
        self.inner.tools()
    }

    fn gate(&self, call: &ToolCall) -> Gate {
        if call.name == ASK || call.name == READ_RESULT || call.name == SKILL {
            return Gate::Run;
        }
        let gate = self.inner.gate(call);
        let (mode, allowed) = self.session.0.policy();
        match gate {
            Gate::Refuse { .. } => gate,
            _ if mode == Mode::Plan && !self.reads.contains(&call.name) => {
                Gate::Refuse { reason: (self.texts)("mode_plan") }
            }
            Gate::Ask { .. } if allowed.contains(&call.name) => Gate::Run,
            _ => gate,
        }
    }

    fn run(&self, call: &ToolCall, cancel: &Cancel) -> ToolOutput {
        if call.name == ASK {
            return self.ask(call, cancel);
        }
        if call.name == READ_RESULT {
            return results::read(&self.session.0.folder(), &call.input, &self.texts);
        }
        if call.name == SKILL {
            return skills::load(&self.skills, &call.input, &self.texts);
        }
        if self.reads.contains(&call.name) {
            return self.bounded(call, self.inner.run(call, cancel));
        }
        let kept: Vec<_> = self.hooks.iter().map(|h| h.before(&self.session)).collect();
        let out = self.inner.run(call, cancel);
        for (hook, kept) in self.hooks.iter().zip(kept) {
            hook.after(&self.session, call, &out, kept);
        }
        self.bounded(call, out)
    }
}
