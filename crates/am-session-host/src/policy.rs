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
}

impl SessionTools {
    pub(crate) fn new(
        inner: Arc<dyn ToolHost>,
        live: Arc<Live>,
        texts: Texts,
        hooks: Vec<Arc<dyn CallHook>>,
    ) -> SessionTools {
        let reads = inner.tools().into_iter().filter(|t| t.read_only).map(|t| t.spec.name).collect();
        SessionTools { inner, session: SessionHandle(live), texts, hooks, reads }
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
        if call.name == ASK {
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
        if self.reads.contains(&call.name) {
            return self.inner.run(call, cancel);
        }
        let kept: Vec<_> = self.hooks.iter().map(|h| h.before(&self.session)).collect();
        let out = self.inner.run(call, cancel);
        for (hook, kept) in self.hooks.iter().zip(kept) {
            hook.after(&self.session, call, &out, kept);
        }
        out
    }
}
