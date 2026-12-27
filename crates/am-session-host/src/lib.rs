//! The session host: durable, multi-client sessions of an agent loop, generic to any harness. It names no
//! application and reads no harness crate; what a harness supplies comes in through [`AgentMaker`] (the agent's
//! model, tools and prompt) and [`Ports`] (clock, diffs, watched files, prices through [`Profile`], call hooks).
//!
//! [`Sessions`] is the API: sessions over an optional workspace folder, each kept in a journal under the store's
//! folder (the one source of its events and of the model's history), listed without being started, resumed on first
//! use, forked and reverted at an event. [`LocalSessions`] serves the same sessions to a frontend that speaks the
//! session protocol, one handle per client.

mod client;
mod context;
mod digest;
mod files;
mod live;
pub mod maker;
pub mod map;
mod mcp;
pub mod policy;
pub mod ports;
mod results;
mod sessions;
mod skills;
pub mod store;
pub mod views;

pub use am_session_mcp::{
    review as mcp_review, CheckError as McpCheckError, Entry as McpServer, Kind as McpKind, Listing as McpServers,
    ServerTool as McpTool, Source as McpSource, State as McpState,
};
pub use client::LocalSessions;
pub use context::{MemoryEntry, FORGET, INSTRUCTIONS_LIMIT, MEMORY_LIMIT, REMEMBER};
pub use live::Delivery;
pub use maker::{
    cache_key, AgentError, AgentMaker, AuthorMessages, Link, NoAgents, Parts, Profile, Program, Texts, Way,
};
pub use policy::ASK;
pub use ports::{
    CallHook, Clock, Diff, Kept, NoPrices, Ports, Pricing, SessionHandle, SystemClock, VisibleFiles, Watched,
    WholeFiles,
};
pub use results::{READ_RESULT, RESULT_LIMIT};
pub use sessions::{SessionError, Sessions};
pub use skills::SKILL;
