//! The agent loop's events told as session events (`am-session-proto`), so a frontend sees the protocol's types
//! and never the loop's.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use am_agent_loop::{Decision, EndReason, LoopEvent};
use am_backend_proto::{CallError, Event, Message, Usage};
use am_session_proto::{CallId, Level, SessionEvent, Tokens, ToolOutcome, TurnOutcome};
use serde_json::Value;

use super::ports::Pricing;
use super::store::rfc3339;

/// The longest tool result shown on a call's card, in chars.
const RESULT: usize = 2000;

/// The session's numbers for the loop's tool call ids, shared by the map and the approval bridge.
#[derive(Debug, Default)]
pub(crate) struct Ids {
    last: u64,
    by: BTreeMap<String, CallId>,
}

impl Ids {
    /// Numbers that go on after `last` (a resumed session's last call).
    pub(crate) fn after(last: u64) -> Ids {
        Ids { last, by: BTreeMap::new() }
    }

    /// The number of the call `id`, given on first sight.
    pub(crate) fn of(&mut self, id: &str) -> CallId {
        if let Some(call) = self.by.get(id) {
            return *call;
        }
        self.last += 1;
        let call = CallId(self.last);
        self.by.insert(id.to_string(), call);
        call
    }
}

/// One turn's loop events in protocol terms: tool calls numbered, results paired by id, the turn's usage summed.
pub(crate) struct LoopMap {
    ids: Arc<Mutex<Ids>>,
    usage: Usage,
    model: Option<String>,
    denied: BTreeSet<String>,
    pricing: Arc<dyn Pricing>,
    /// The turn's cost so far in micros; none while no step was priced.
    cost: Option<u64>,
}

impl LoopMap {
    /// A turn's map, its steps priced by `pricing`.
    pub(crate) fn new(ids: Arc<Mutex<Ids>>, pricing: Arc<dyn Pricing>) -> LoopMap {
        LoopMap { ids, usage: Usage::default(), model: None, denied: BTreeSet::new(), pricing, cost: None }
    }

    fn call(&self, id: &str) -> CallId {
        self.ids.lock().unwrap_or_else(PoisonError::into_inner).of(id)
    }

    /// The session events `event` tells.
    pub(crate) fn event(&mut self, event: LoopEvent) -> Vec<SessionEvent> {
        match event {
            LoopEvent::Model { event: Event::Text { text } } => vec![SessionEvent::Text { text }],
            LoopEvent::Model { event: Event::Thinking { text } } => vec![SessionEvent::Thinking { text }],
            LoopEvent::Model { event: Event::ToolCall { id, name, input } } => {
                let call = self.call(&id.unwrap_or_default());
                vec![SessionEvent::ToolCall { call, name, detail: detail(&input) }]
            }
            LoopEvent::Model { event: Event::Retry { attempt, of, delay_ms, why } } => {
                let line = Event::retry_line(attempt, of, delay_ms, &why);
                vec![SessionEvent::Notice { level: Level::Warn, text: format!("model request failed; {line}") }]
            }
            LoopEvent::StepEnded { usage, model, .. } => {
                if let Some(c) = self.pricing.micros(&model, &usage) {
                    self.cost = Some(self.cost.unwrap_or(0) + c);
                }
                self.usage = self.usage.plus(usage);
                self.model = Some(model);
                let u = self.usage;
                let tokens =
                    Tokens { input: u.input, output: u.output, cache_read: u.cache_read, cache_write: u.cache_write };
                vec![SessionEvent::Usage { model: self.model.clone(), tokens, cost_micros: self.cost }]
            }
            LoopEvent::ApprovalDecided { id, decision } => {
                let call = self.call(&id);
                match decision {
                    Decision::Allow => vec![SessionEvent::Approved { call, allow: true }],
                    Decision::Reject { .. } => {
                        self.denied.insert(id);
                        vec![SessionEvent::Approved { call, allow: false }]
                    }
                    Decision::Cancelled | Decision::Unavailable => Vec::new(),
                }
            }
            LoopEvent::Appended { message: Message::ToolResult { id, error, text } } => {
                let call = self.call(&id);
                let outcome = if self.denied.contains(&id) {
                    ToolOutcome::Denied
                } else if error {
                    ToolOutcome::Failed
                } else {
                    ToolOutcome::Ok
                };
                vec![SessionEvent::ToolDone { call, outcome, text: cut(&text) }]
            }
            LoopEvent::Notice { text } => vec![SessionEvent::Notice { level: Level::Info, text }],
            LoopEvent::Compacted { before, .. } => {
                vec![SessionEvent::Notice { level: Level::Info, text: LoopEvent::compacted_line(before) }]
            }
            LoopEvent::TurnEnded { end, .. } => {
                let mut out = Vec::new();
                let outcome = match end.reason {
                    EndReason::Done => TurnOutcome::Done,
                    EndReason::Truncated => {
                        let text = "the answer hit the output token limit".to_string();
                        out.push(SessionEvent::Notice { level: Level::Warn, text });
                        TurnOutcome::Done
                    }
                    EndReason::Stopped { why } => {
                        TurnOutcome::Failed { reason: format!("the provider stopped: {why}") }
                    }
                    EndReason::MaxSteps => TurnOutcome::Failed { reason: format!("stopped after {} steps", end.steps) },
                    EndReason::Cancelled => TurnOutcome::Cancelled,
                    EndReason::Failed { error } => TurnOutcome::Failed { reason: why(&error) },
                };
                out.push(SessionEvent::TurnEnd { outcome });
                out
            }
            _ => Vec::new(),
        }
    }
}

/// A failed model call in the person's words; a used-up limit says when it is over.
fn why(error: &CallError) -> String {
    match error {
        CallError::Quota { message, resets_at: Some(at) } => {
            format!("the usage limit is reached ({message}); it resets at {}", rfc3339(*at))
        }
        other => other.to_string(),
    }
}

/// The longest tool detail shown, in chars.
pub const DETAIL: usize = 80;

/// The argument of a tool call worth a card's line: a path, a command, a pattern; else the input, short.
#[must_use]
pub fn detail(input: &Value) -> String {
    let named = ["file_path", "path", "command", "pattern", "query", "url", "description"]
        .iter()
        .find_map(|k| input.get(*k).and_then(Value::as_str));
    let text = match named {
        Some(s) => s.lines().next().unwrap_or_default().to_string(),
        None if input.as_object().is_some_and(serde_json::Map::is_empty) => String::new(),
        None => input.to_string(),
    };
    if text.chars().count() > DETAIL {
        let mut cut: String = text.chars().take(DETAIL - 1).collect();
        cut.push('…');
        cut
    } else {
        text
    }
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(RESULT) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use am_agent_loop::CompactReason;

    use super::*;
    use crate::ports::NoPrices;

    #[test]
    fn a_compaction_is_told_as_a_notice() {
        let mut map = LoopMap::new(Arc::default(), Arc::new(NoPrices));
        let event = LoopEvent::Compacted { reason: CompactReason::Auto, before: Some(160_000), summary: None };
        let text = LoopEvent::compacted_line(Some(160_000));
        assert!(text.contains("160000"), "{text}");
        assert_eq!(map.event(event), [SessionEvent::Notice { level: Level::Info, text }]);
    }
}
