//! The person's MCP servers beside the maker's tools: started when a session's agent is built, their tools offered
//! under `mcp__<server>__<tool>`, each call asked of the person first (the person may allow one for good).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use am_agent_loop::{Gate, ToolHost, ToolInfo, ToolOutput};
use am_backend_proto::{Cancel, ToolCall};
use am_session_mcp::{Listing, McpTools, ServerTool, State};
use am_session_proto::{Level, SessionEvent};

use crate::live::Live;
use crate::maker::Profile;

/// What became of a session's servers since its agent was built, by name.
pub(crate) type Runs = Mutex<BTreeMap<String, (State, Vec<ServerTool>)>>;

/// The servers `profile` names, none started, with what `runs` (a session's) tells of those it started.
pub(crate) fn listing(profile: &Profile, runs: Option<&Runs>) -> Listing {
    let env = &profile.mcp_env;
    let mut listing = am_session_mcp::list(&profile.mcp, &|name| env.get(name).map(str::to_string));
    if let Some(runs) = runs {
        let runs = runs.lock().unwrap_or_else(PoisonError::into_inner);
        for entry in &mut listing.entries {
            if let (Some(_), Some((state, tools))) = (entry.server(), runs.get(&entry.name)) {
                entry.state = state.clone();
                entry.tools = tools.clone();
            }
        }
    }
    listing
}

/// The maker's tools and the MCP servers' (a maker's tool wins a name).
pub(crate) struct WithMcp {
    inner: Arc<dyn ToolHost>,
    mcp: McpTools,
}

/// `tools` with the MCP servers of `live`'s profile; what did not start is told to the person.
pub(crate) fn attach(live: &Live, tools: Arc<dyn ToolHost>) -> Arc<dyn ToolHost> {
    if live.profile.mcp.is_empty() {
        return tools;
    }
    let env = &live.profile.mcp_env;
    let found = am_session_mcp::load(&live.profile.mcp, &|name| env.get(name).map(str::to_string));
    let mut problems = found.problems;
    let mut attached = tools.clone();
    let set = |name: &str, state: State, tools: Vec<ServerTool>| {
        live.servers.lock().unwrap_or_else(PoisonError::into_inner).insert(name.to_string(), (state, tools));
    };
    live.servers.lock().unwrap_or_else(PoisonError::into_inner).clear();
    for server in &found.servers {
        set(&server.name, State::Starting, Vec::new());
    }
    if !found.servers.is_empty() {
        match McpTools::start(&found.servers, env) {
            Ok((mcp, failures)) => {
                for server in &found.servers {
                    match failures.iter().find(|f| f.server == server.name) {
                        Some(f) => {
                            set(&server.name, State::Failed { error: f.error.clone() }, Vec::new());
                            problems.push(format!("MCP server {}: {}", f.server, f.error));
                        }
                        None => set(&server.name, State::Ready, mcp.tools_of(&server.name)),
                    }
                }
                attached = Arc::new(WithMcp { inner: tools, mcp });
            }
            Err(e) => {
                for server in &found.servers {
                    set(&server.name, State::Failed { error: e.to_string() }, Vec::new());
                }
                problems.push(format!("The MCP servers cannot start: {e}"));
            }
        }
    }
    for text in problems {
        live.tell(SessionEvent::Notice { level: Level::Warn, text });
    }
    if !found.waiting.is_empty() {
        let text =
            format!("MCP servers of this project wait until the project is trusted: {}", found.waiting.join(", "));
        live.tell(SessionEvent::Notice { level: Level::Info, text });
    }
    attached
}

impl WithMcp {
    fn remote(&self, name: &str) -> bool {
        self.mcp.owns(name) && !self.inner.tools().iter().any(|t| t.spec.name == name)
    }
}

impl ToolHost for WithMcp {
    fn tools(&self) -> Vec<ToolInfo> {
        let mut out = self.inner.tools();
        for tool in self.mcp.tools() {
            if !out.iter().any(|t| t.spec.name == tool.spec.name) {
                out.push(tool);
            }
        }
        out
    }

    fn gate(&self, call: &ToolCall) -> Gate {
        if self.remote(&call.name) {
            Gate::Ask { summary: self.mcp.summary(&call.name) }
        } else {
            self.inner.gate(call)
        }
    }

    fn run(&self, call: &ToolCall, cancel: &Cancel) -> ToolOutput {
        if self.remote(&call.name) {
            self.mcp.call(&call.name, &call.input, cancel)
        } else {
            self.inner.run(call, cancel)
        }
    }
}
