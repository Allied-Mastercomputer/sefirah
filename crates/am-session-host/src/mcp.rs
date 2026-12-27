//! The person's MCP servers beside the maker's tools: started when a session's agent is built, their tools offered
//! under `mcp__<server>__<tool>`, each call asked of the person first (the person may allow one for good).

use std::sync::Arc;

use am_agent_loop::{Gate, ToolHost, ToolInfo, ToolOutput};
use am_backend_proto::{Cancel, ToolCall};
use am_session_mcp::McpTools;
use am_session_proto::{Level, SessionEvent};

use crate::live::Live;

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
    if !found.servers.is_empty() {
        match McpTools::start(&found.servers, env) {
            Ok((mcp, more)) => {
                problems.extend(more);
                attached = Arc::new(WithMcp { inner: tools, mcp });
            }
            Err(e) => problems.push(format!("The MCP servers cannot start: {e}")),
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
