//! One turn's tools as an MCP server.

use std::future::{ready, Future};
use std::sync::Arc;
use std::time::Duration;

use am_agent_claude_code::ToolCalls;
use am_agent_loop::{ToolInfo, ToolOutput};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, InitializeResult,
    ListToolsResult, PaginatedRequestParams, ProgressNotificationParam, ServerCapabilities, Tool, ToolAnnotations,
    ToolsCapability,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Map, Value};

/// Where the program puts the model's own id of a call, in the request's `_meta`.
const CALL_ID: &str = "claudecode/toolUseId";

/// When a call that is not answered yet first shows that it is alive, and how often after. The program gives a call up
/// when no byte of an answer has come for a minute, or no sign of progress for five; the answer's stream itself opens
/// only with its first message.
const FIRST_SIGN: Duration = Duration::from_secs(1);
const SIGN: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub(crate) struct Handler {
    calls: Arc<dyn ToolCalls>,
}

impl Handler {
    pub(crate) fn new(calls: Arc<dyn ToolCalls>) -> Handler {
        Handler { calls }
    }
}

/// A tool as the program lists it. The read-only hint lets it send such calls beside each other.
fn listed(tool: ToolInfo) -> Tool {
    let schema = match tool.spec.schema {
        Value::Object(schema) if schema.contains_key("type") => schema,
        _ => Map::from_iter([("type".to_string(), Value::from("object"))]),
    };
    Tool::new(tool.spec.name, tool.spec.description, schema)
        .with_annotations(ToolAnnotations::new().read_only(tool.read_only).open_world(false))
}

fn result(output: ToolOutput) -> CallToolResult {
    let content = vec![ContentBlock::text(output.text)];
    if output.error {
        CallToolResult::error(content)
    } else {
        CallToolResult::success(content)
    }
}

impl ServerHandler for Handler {
    fn get_info(&self) -> InitializeResult {
        let mut capabilities = ServerCapabilities::default();
        capabilities.tools = Some(ToolsCapability::default());
        let mut info = InitializeResult::new(capabilities);
        info.server_info = Implementation::new("host", env!("CARGO_PKG_VERSION"));
        info
    }

    fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        ready(Ok(ListToolsResult::with_all_items(self.calls.tools().into_iter().map(listed).collect())))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let id = [serde_json::to_value(&context.meta), serde_json::to_value(&request.meta)]
            .into_iter()
            .flatten()
            .find_map(|meta| meta.get(CALL_ID).and_then(Value::as_str).map(str::to_string));
        let calls = Arc::clone(&self.calls);
        let input = Value::Object(request.arguments.unwrap_or_default());
        // the call blocks a thread of the pool for as long as it takes, a person's approval included
        let mut call = tokio::task::spawn_blocking(move || calls.call(id, &request.name, input));
        let token = context.meta.get_progress_token();
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + FIRST_SIGN, SIGN);
        let mut signs = 0.0;
        let output = loop {
            tokio::select! {
                output = &mut call => break output,
                _ = tick.tick() => {
                    if let Some(token) = &token {
                        signs += 1.0;
                        let sign = ProgressNotificationParam::new(token.clone(), signs).with_message("waiting");
                        let _ = context.peer.notify_progress(sign).await;
                    }
                }
            }
        };
        Ok(result(output.unwrap_or_else(|e| ToolOutput::failed(format!("the call stopped: {e}")))).into())
    }
}
