//! The seam a harness builds its agents through: the maker hands back an agent's parts; the session puts them together
//! with its own approvals, questions, policy and prompt-cache key.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use am_agent_loop::{LoopConfig, PromptSource, ToolHost, TurnContext};
use am_backend_process::{DuplexRunner, SystemRunner};
use am_backend_proto::{Env, ModelCall};

use super::digest::hex64;
use super::ports::{NoPrices, Pricing};
use super::views::{Effort, Settings};

/// Why a session has no agent; the text is the maker's and is shown to the author.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentError {
    /// No agent is configured for the workspace.
    #[error("{0}")]
    NotConfigured(String),
    /// The configuration does not load, or the model client cannot be made or used.
    #[error("the in-app agent cannot start: {0}")]
    Setup(String),
}

/// The model-facing texts of an agent by key (refusals, notes); a missing key reads as the key. The question tool asks
/// for `ask_empty` (no question written), `ask_cancelled` (the turn stopped before an answer) and `ask_skipped` (the
/// person skipped the question: an empty answer).
pub type Texts = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// What one session's agent is made of.
pub struct Parts {
    pub way: Way,
    pub tools: Arc<dyn ToolHost>,
    pub prompt: Arc<dyn PromptSource>,
    pub context: Option<Arc<dyn TurnContext>>,
    /// The loop's settings, with the thinking effort of the chat's route; the session sets the cache key, and the
    /// effort once the person picks one.
    pub config: LoopConfig,
    pub texts: Texts,
}

/// What runs a session's turns. The tools, prompt, approvals and history are the session's either way.
#[derive(Clone)]
pub enum Way {
    /// The host's own loop, calling a model over an API.
    Api(Arc<dyn ModelCall>),
    /// A program with its own loop, on the person's own login.
    Program(Program),
}

/// The Claude Code program as a way to run turns.
#[derive(Clone)]
pub struct Program {
    /// The runner's id in the configuration: a session goes on in the program only under the same one.
    pub runner: String,
    /// Where the program is.
    pub exe: PathBuf,
    /// The variables it may see.
    pub env: Env,
    /// What starts it.
    pub programs: Arc<dyn DuplexRunner>,
}

impl Program {
    /// The program at `exe`, started on this machine.
    #[must_use]
    pub fn new(runner: impl Into<String>, exe: PathBuf, env: Env) -> Program {
        Program { runner: runner.into(), exe, env, programs: Arc::new(SystemRunner) }
    }
}

impl std::fmt::Debug for Parts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parts").field("config", &self.config).finish_non_exhaustive()
    }
}

/// What a session tells the maker.
#[derive(Debug, Clone)]
pub struct Link {
    /// The session's id.
    pub id: String,
    /// The author's messages of the session (tools may check quotes against them).
    pub messages: AuthorMessages,
    /// The model, effort and mode the session asks for.
    pub settings: Settings,
}

/// What a workspace's configuration says about its agents beyond building one.
#[derive(Clone)]
pub struct Profile {
    /// The models a session may pick, the configured one first.
    pub models: Vec<String>,
    /// The model's context window in tokens.
    pub context_window: Option<u64>,
    /// The thinking effort of a session that picks none, for its pickers; none when it is not told.
    pub effort: Option<Effort>,
    /// Tools that run without asking in the `auto` mode.
    pub auto_allow: BTreeSet<String>,
    /// Tools whose calls that ask do so each time: neither `auto_allow` nor an "always" of the person's lets them run
    /// unasked. For what is hard to take back or costs money.
    pub ask_each_time: BTreeSet<String>,
    /// The most characters of a tool result the model gets in the call; a longer one is kept whole when the maker
    /// offers [`crate::READ_RESULT`] (`None`: [`crate::RESULT_LIMIT`]).
    pub result_limit: Option<usize>,
    /// Folders that hold skill folders, the first winning a name found twice: offered as `/name` commands, and to
    /// the model when the tools offer [`crate::SKILL`].
    pub skills: Vec<PathBuf>,
    /// Instruction files, the person's then the project's, broad to specific; those that exist go into the prompt.
    pub instructions: Vec<PathBuf>,
    /// The person's memory file, kept by the [`crate::REMEMBER`] and [`crate::FORGET`] tools when the maker offers
    /// them, and shown in the prompt.
    pub memory: Option<PathBuf>,
    /// The person's MCP server files (`{"mcpServers": {…}}`), broad to specific: the person's own, then the
    /// project's; a server named again replaces the earlier one. Their tools join the agent's. A project's file is
    /// [`am_session_mcp::Source::project`] with whether the person trusts the project: its stdio servers are commands
    /// run on the person's machine, so none of them starts before that.
    pub mcp: Vec<am_session_mcp::Source>,
    /// The variables the MCP servers run with, which their files may name as `${VAR}`; a harness passes its own.
    pub mcp_env: Env,
    /// The price of a model call.
    pub pricing: Arc<dyn Pricing>,
}

impl Default for Profile {
    fn default() -> Profile {
        Profile {
            models: Vec::new(),
            context_window: None,
            effort: None,
            auto_allow: BTreeSet::new(),
            ask_each_time: BTreeSet::new(),
            result_limit: None,
            skills: Vec::new(),
            instructions: Vec::new(),
            memory: None,
            mcp: Vec::new(),
            mcp_env: Env::new(),
            pricing: Arc::new(NoPrices),
        }
    }
}

impl std::fmt::Debug for Profile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Profile")
            .field("models", &self.models)
            .field("context_window", &self.context_window)
            .field("effort", &self.effort)
            .field("auto_allow", &self.auto_allow)
            .field("ask_each_time", &self.ask_each_time)
            .field("result_limit", &self.result_limit)
            .field("skills", &self.skills)
            .field("instructions", &self.instructions)
            .field("memory", &self.memory)
            .field("mcp", &self.mcp)
            .finish_non_exhaustive()
    }
}

/// Builds the agent of a session.
pub trait AgentMaker: Send + Sync {
    /// The parts of the agent of a session over the workspace at `workspace` (none: no workspace).
    ///
    /// # Errors
    /// No agent is configured, or it cannot be built.
    fn make(&self, workspace: Option<&Path>, link: &Link) -> Result<Parts, AgentError>;

    /// The models, window, auto-allowed tools and prices for sessions over `workspace`.
    fn profile(&self, _workspace: Option<&Path>) -> Profile {
        Profile::default()
    }
}

/// No workspace has an agent (a frontend without the in-app agent).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAgents;

impl AgentMaker for NoAgents {
    fn make(&self, _: Option<&Path>, _: &Link) -> Result<Parts, AgentError> {
        Err(AgentError::NotConfigured("no in-app agent is configured".into()))
    }
}

/// The author's messages of one session, newest last.
#[derive(Debug, Clone, Default)]
pub struct AuthorMessages(Arc<Mutex<Vec<String>>>);

impl AuthorMessages {
    /// Keep one message of the author's.
    pub fn push(&self, text: &str) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(text.to_string());
    }

    /// How many messages the author has sent in this session.
    #[must_use]
    pub fn count(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// The author's latest message.
    #[must_use]
    pub fn latest(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).last().cloned()
    }

    /// Whether `quote` is inside one of the author's messages, letter case, white space and punctuation aside.
    #[must_use]
    pub fn quoted(&self, quote: &str) -> bool {
        let quote = squash(quote);
        !quote.is_empty()
            && self.0.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|m| squash(m).contains(&quote))
    }
}

/// The text's letters and digits in lower case (a quote may break lines, capitalise or punctuate differently from
/// the message).
fn squash(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The prompt-cache key of a conversation named `seed` (a session id): a digest, so the provider keeps one cache per
/// conversation and sees no local name or path.
#[must_use]
pub fn cache_key(seed: &str) -> String {
    format!("agent-{}", hex64(seed.as_bytes()))
}
