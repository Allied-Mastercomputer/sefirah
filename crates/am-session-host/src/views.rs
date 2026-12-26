//! What the sessions service returns: engine views that a frontend or the API host maps to its own shapes.

use am_session_proto::{SessionEvent, SessionInfo, Tokens};
use serde::{Deserialize, Serialize};

/// How much the model thinks before it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
}

impl Effort {
    /// Every effort, least first.
    pub const ALL: [Effort; 3] = [Effort::Low, Effort::Medium, Effort::High];

    pub(crate) const fn thinking(self) -> am_backend_proto::Effort {
        match self {
            Effort::Low => am_backend_proto::Effort::Low,
            Effort::Medium => am_backend_proto::Effort::Medium,
            Effort::High => am_backend_proto::Effort::High,
        }
    }
}

/// How far the agent goes on its own: `ask` asks before every write, `plan` only reads and proposes, `auto` writes
/// the tools allowed for the session without asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Ask,
    Plan,
    Auto,
}

impl Mode {
    /// Every mode.
    pub const ALL: [Mode; 3] = [Mode::Ask, Mode::Plan, Mode::Auto];
}

/// The model, effort and mode a session runs with; none means the configured default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
}

/// A prompt that waits for the turn in flight to end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queued {
    pub id: u32,
    pub text: String,
    /// Texts sent along (units the host read), appended to the prompt the model gets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached: Vec<Attached>,
}

/// A text sent along with a prompt (a unit of the workspace the harness read), with the label the model sees it under
/// and the unit it was read from, so a client listing the queue can point at it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attached {
    pub label: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<UnitSource>,
}

/// The unit of a workspace an attached text was read from, as the harness names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitSource {
    pub kind: String,
    pub workspace: String,
    pub key: String,
}

/// Tokens and cost added up over turns.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub tokens: Tokens,
    /// In millionths of the account's currency; none while no turn was priced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micros: Option<u64>,
}

impl Totals {
    /// These totals with one more turn's.
    #[must_use]
    pub fn plus(&self, tokens: Tokens, cost_micros: Option<u64>) -> Totals {
        let cost = match (self.cost_micros, cost_micros) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
        };
        Totals { tokens: self.tokens.plus(tokens), cost_micros: cost }
    }
}

/// What a session waits for from the author.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Waiting {
    Approval,
    Question,
}

/// A session as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionView {
    pub info: SessionInfo,
    /// The workspace, relative to the host's root when inside it.
    pub workspace: Option<String>,
    pub pinned: bool,
    pub archived: bool,
    /// The session it was forked from, and the last event it took over.
    pub forked: Option<(String, u64)>,
    /// When it last changed (RFC 3339).
    pub updated: String,
    pub waiting: Option<Waiting>,
    pub settings: Settings,
    pub usage: Totals,
    pub unread: bool,
}

/// One event of a session with its place and time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    /// When it was told (RFC 3339).
    pub at: String,
    pub event: SessionEvent,
}

/// A session as a follower first sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub view: SessionView,
    /// The events from the place asked for.
    pub events: Vec<Entry>,
    pub queue: Vec<Queued>,
}

/// What a follower receives after the snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Feed {
    Entry(Entry),
    /// The whole queue, after it changed.
    Queue(Vec<Queued>),
}

/// What a session may pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices {
    pub models: Vec<String>,
    pub efforts: Vec<Effort>,
    pub modes: Vec<Mode>,
    /// What holds where a session picks nothing; none for what the harness does not tell.
    pub defaults: Settings,
}

/// A command the composer offers in a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// Typed after the slash.
    pub name: &'static str,
    pub about: &'static str,
}

/// One turn's usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnUsage {
    /// The seq of the turn's end.
    pub seq: u64,
    pub model: Option<String>,
    pub tokens: Tokens,
    pub cost_micros: Option<u64>,
}

/// A session's usage: per turn, in total, and how full the model's context is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageView {
    pub turns: Vec<TurnUsage>,
    pub totals: Totals,
    /// Tokens the last request sent.
    pub context_used: Option<u64>,
    /// The model's window, when configured.
    pub context_window: Option<u64>,
    /// How many times the conversation was compacted.
    pub compacted: u32,
}

/// What a client that was away should know of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNews {
    pub id: String,
    pub title: String,
    /// The workspace, relative to the host's root when inside it.
    pub workspace: Option<String>,
    /// Since when it waits, or when its last turn ended (RFC 3339, UTC).
    pub at: String,
    /// The person has read it, or ended the turn themselves.
    pub settled: bool,
    pub what: SessionNewsKind,
}

/// How a session stands for a client that was away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionNewsKind {
    /// It waits for the person.
    Waits(Waiting),
    /// Its last turn ended this way.
    Ended(am_session_proto::TurnOutcome),
}

/// A change of a session the change feed reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNotice {
    pub id: String,
    /// The workspace, relative to the host's root when inside it.
    pub workspace: Option<String>,
    /// The session was deleted; the rest is what it was last.
    pub gone: bool,
    pub state: am_session_proto::SessionState,
    pub waiting: Option<Waiting>,
    pub unread: bool,
}
