//! The person's MCP servers for a session's agent. They are written in the files every harness reads,
//! `{"mcpServers": {"<name>": {…}}}`, from the broadest (the person's own) to the most specific (the project's); a
//! server named again in a later file replaces the earlier one, and `"disabled": true` switches it off. A server runs
//! as a local command over stdio (`command`, `args`, `env`, `cwd`) or is reached over HTTP (`url`, `headers`);
//! `${VAR}` and `${VAR:-default}` in those values are read from the environment. A project's file comes with the
//! project, so its servers start only once the person trusts the project ([`Source`]).
//!
//! Each tool of a server is offered as `mcp__<server>__<tool>`; the host asks the person before a call of one.

mod config;
mod group;
mod hub;
mod list;

pub use config::{load, ConfigError, Server, Servers, Source, Transport};
pub use hub::{Failure, McpTools, CALL_TIMEOUT, STARTUP_TIMEOUT};
pub use list::{check, list, review, CheckError, Entry, Kind, Listing, ServerTool, State, Unreadable};
