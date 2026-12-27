//! The person's MCP server over HTTP, as a session's agent sees it.
#![allow(clippy::unwrap_used, reason = "a test: a failed unwrap is the report")]

use std::future::{ready, Future};
use std::sync::Arc;

use am_backend_proto::{Cancel, Env};
use am_session_mcp::{McpTools, Server, Transport};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, InitializeResult, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, Tool, ToolAnnotations, ToolsCapability,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{json, Map, Value};

/// `echo` reads and says its text back; `boom` fails.
#[derive(Clone)]
struct Toy;

impl ServerHandler for Toy {
    fn get_info(&self) -> InitializeResult {
        let mut capabilities = ServerCapabilities::default();
        capabilities.tools = Some(ToolsCapability::default());
        InitializeResult::new(capabilities)
    }

    fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        let schema = Map::from_iter([("type".to_string(), Value::from("object"))]);
        let echo = Tool::new("echo", "Says the text back.", schema.clone())
            .with_annotations(ToolAnnotations::new().read_only(true));
        let boom = Tool::new("boom", "Fails.", schema);
        ready(Ok(ListToolsResult::with_all_items(vec![echo, boom])))
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<CallToolResponse, ErrorData>> + Send + '_ {
        let text =
            request.arguments.unwrap_or_default().get("text").and_then(Value::as_str).unwrap_or_default().to_string();
        let result = if request.name == "echo" {
            CallToolResult::success(vec![ContentBlock::text(text)])
        } else {
            CallToolResult::error(vec![ContentBlock::text("it broke")])
        };
        ready(Ok(result.into()))
    }
}

/// The address of a toy server that runs until the test ends.
fn serve() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        runtime.block_on(async move {
            let config = StreamableHttpServerConfig::default();
            let service = StreamableHttpService::new(|| Ok(Toy), Arc::new(LocalSessionManager::default()), config);
            let app = axum::Router::new().nest_service("/mcp", service);
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    format!("http://{addr}/mcp")
}

fn http(name: &str, url: String) -> Server {
    Server { name: name.into(), transport: Transport::Http { url, headers: [("X-Team".into(), "a".into())].into() } }
}

#[test]
fn a_servers_tools_are_offered_and_called_and_one_that_fails_to_start_is_told() {
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let servers = [http("toy", serve()), http("gone", format!("http://{gone}/mcp"))];
    let (mcp, problems) = McpTools::start(&servers, &Env::new()).unwrap();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].server, "gone");
    assert!(!problems[0].error.contains(&gone.to_string()), "no address in the error: {problems:?}");
    let tools = mcp.tools();
    let names: Vec<(&str, bool)> = tools.iter().map(|t| (t.spec.name.as_str(), t.read_only)).collect();
    assert_eq!(names, [("mcp__toy__echo", true), ("mcp__toy__boom", false)]);
    assert!(mcp.owns("mcp__toy__echo") && !mcp.owns("echo"));
    assert_eq!(mcp.summary("mcp__toy__echo"), "echo (MCP server toy)");
    let cancel = Cancel::new();
    let said = mcp.call("mcp__toy__echo", &json!({"text": "xin chào"}), &cancel);
    assert_eq!((said.text.as_str(), said.error), ("xin chào", false));
    let failed = mcp.call("mcp__toy__boom", &json!({}), &cancel);
    assert_eq!((failed.text.as_str(), failed.error), ("it broke", true));
    assert!(mcp.call("mcp__toy__echo", &json!([1]), &cancel).error, "the input is an object");
}
