//! The person's MCP servers, started for a session's agent, and their tools.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use am_agent_loop::{ToolInfo, ToolOutput};
use am_backend_proto::{Cancel, Env, ToolSpec};
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt as _};
use serde_json::Value;

use crate::config::{Server, Transport};
use crate::list::ServerTool;

/// A server that did not start, and why: the text holds none of the values its entry was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub server: String,
    pub error: String,
}

/// `text` with every address (`scheme://…`) in it replaced by "…".
fn without_addresses(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let start = rest[..at]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.'))
            .map_or(0, |i| i + 1);
        out.push_str(&rest[..start]);
        out.push('…');
        let after = &rest[at + 3..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | ']' | ','))
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

impl Failure {
    fn new(name: &str, error: &str, servers: &[Server]) -> Failure {
        let mut error = error.to_string();
        if let Some(server) = servers.iter().find(|s| s.name == name) {
            let mut values: Vec<&str> = match &server.transport {
                Transport::Stdio { args, env, .. } => args.iter().chain(env.values()).map(String::as_str).collect(),
                // an error may quote a part of the address or of a header (a password, a query, a token)
                Transport::Http { url, headers } => std::iter::once(url.as_str())
                    .chain(url.split(['/', '@', '?', '&', '=', '#']).filter(|p| p.len() >= 8 && !p.contains(':')))
                    .chain(url.split(['/', '@']).filter_map(|p| p.split_once(':').map(|(_, rest)| rest)))
                    .chain(headers.values().flat_map(|v| [v.as_str(), v.rsplit(' ').next().unwrap_or(v)]))
                    .collect(),
            };
            // the longest first, so a value inside another is not left half shown
            values.sort_by_key(|v| std::cmp::Reverse(v.len()));
            for value in values.into_iter().filter(|v| v.len() >= 3) {
                error = error.replace(value, "…");
            }
        }
        Failure { server: name.to_string(), error: without_addresses(&error) }
    }
}

/// How long a server has to start and list its tools.
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one tool call may take.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(300);

/// The longest tool name model services take.
const NAME_LIMIT: usize = 64;

/// How often a running call looks at the cancel.
const TICK: Duration = Duration::from_millis(50);

/// Why a server did not start.
#[derive(Debug, thiserror::Error)]
enum StartError {
    #[error("cannot start it: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("{0}")]
    Header(String),
    #[error("it did not answer: {0}")]
    Handshake(String),
    #[error("cannot list its tools: {0}")]
    List(#[from] rmcp::ServiceError),
    #[error("it did not start within {0} seconds")]
    Slow(u64),
    #[error("cannot make its HTTP client: {0}")]
    Tls(#[source] reqwest::Error),
}

/// One tool of a server, under the name the model calls it by.
struct Remote {
    server: String,
    /// The server's own name of it.
    tool: String,
    info: ToolInfo,
}

/// The running servers and their tools. Calls may come from several threads at once.
pub struct McpTools {
    runtime: tokio::runtime::Runtime,
    clients: BTreeMap<String, RunningService<RoleClient, ()>>,
    tools: Vec<Remote>,
    /// The process groups of the local servers started, each led by its server: stopped whole at the end, the
    /// server's own children too.
    groups: Groups,
}

type Groups = Arc<Mutex<Vec<u32>>>;

/// How long a server has to stop on its own once its input is closed, before its process group is killed.
const STOP_GRACE: Duration = Duration::from_secs(3);

impl std::fmt::Debug for McpTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpTools").field("servers", &self.clients.keys().collect::<Vec<_>>()).finish_non_exhaustive()
    }
}

/// `text` with every character a tool name cannot hold made `_`.
fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

impl McpTools {
    /// Start `servers` side by side, a local one with the variables of `env` and its own; those that did not start.
    ///
    /// # Errors
    /// The runtime the servers run on cannot be made.
    pub fn start(servers: &[Server], env: &Env) -> std::io::Result<(McpTools, Vec<Failure>)> {
        McpTools::start_within(servers, env, STARTUP_TIMEOUT)
    }

    /// [`McpTools::start`], each server given `limit` to start and list its tools.
    ///
    /// # Errors
    /// The runtime the servers run on cannot be made.
    pub fn start_within(servers: &[Server], env: &Env, limit: Duration) -> std::io::Result<(McpTools, Vec<Failure>)> {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let groups = Groups::default();
        let started: Vec<_> = servers
            .iter()
            .map(|s| {
                let (server, env, groups) = (s.clone(), env.clone(), Arc::clone(&groups));
                (s.name.clone(), runtime.spawn(async move { connect(&server, &env, &groups, limit).await }))
            })
            .collect();
        let (mut clients, mut tools, mut problems) = (BTreeMap::new(), Vec::new(), Vec::new());
        let mut used = std::collections::BTreeSet::new();
        for (name, task) in started {
            match runtime.block_on(task) {
                Ok(Ok((client, listed))) => {
                    for tool in listed {
                        let model_name = unique(&name, &tool.name, &mut used);
                        let read_only = tool.annotations.as_ref().and_then(|a| a.read_only_hint).unwrap_or(false);
                        let spec = ToolSpec {
                            name: model_name,
                            description: tool.description.as_deref().unwrap_or_default().to_string(),
                            schema: Value::Object((*tool.input_schema).clone()),
                        };
                        let info = ToolInfo { spec, read_only };
                        tools.push(Remote { server: name.clone(), tool: tool.name.to_string(), info });
                    }
                    clients.insert(name, client);
                }
                Ok(Err(e)) => problems.push(Failure::new(&name, &e.to_string(), servers)),
                Err(e) => problems.push(Failure::new(&name, &e.to_string(), servers)),
            }
        }
        Ok((McpTools { runtime, clients, tools, groups }, problems))
    }

    /// The tools of the server `server`, as the server names them.
    #[must_use]
    pub fn tools_of(&self, server: &str) -> Vec<ServerTool> {
        self.tools
            .iter()
            .filter(|t| t.server == server)
            .map(|t| ServerTool {
                name: t.tool.clone(),
                summary: t.info.spec.description.clone(),
                read_only: t.info.read_only,
            })
            .collect()
    }

    /// The tools of the servers that started.
    #[must_use]
    pub fn tools(&self) -> Vec<ToolInfo> {
        self.tools.iter().map(|t| t.info.clone()).collect()
    }

    /// Whether `name` is a tool of a server.
    #[must_use]
    pub fn owns(&self, name: &str) -> bool {
        self.find(name).is_some()
    }

    /// What a call of `name` does, in one line for the person: the server and its tool.
    #[must_use]
    pub fn summary(&self, name: &str) -> String {
        self.find(name).map_or_else(|| name.to_string(), |t| format!("{} (MCP server {})", t.tool, t.server))
    }

    fn find(&self, name: &str) -> Option<&Remote> {
        self.tools.iter().find(|t| t.info.spec.name == name)
    }

    /// Call the tool `name` with `input`; it stops soon after `cancel` is set.
    #[must_use]
    pub fn call(&self, name: &str, input: &Value, cancel: &Cancel) -> ToolOutput {
        let Some(remote) = self.find(name) else { return ToolOutput::failed(format!("No MCP tool is named {name}.")) };
        let Some(client) = self.clients.get(&remote.server) else {
            return ToolOutput::failed(format!("The MCP server {} is not running.", remote.server));
        };
        let mut params = CallToolRequestParams::new(remote.tool.clone());
        match input {
            Value::Object(map) => params = params.with_arguments(map.clone()),
            Value::Null => {}
            _ => return ToolOutput::failed("The input of an MCP tool is a JSON object."),
        }
        let cancel = cancel.clone();
        self.runtime.block_on(async move {
            let call = tokio::time::timeout(CALL_TIMEOUT, client.call_tool(params));
            let stop = async {
                while !cancel.is_cancelled() {
                    tokio::time::sleep(TICK).await;
                }
            };
            tokio::select! {
                done = call => match done {
                    Ok(Ok(result)) => output(&result),
                    Ok(Err(e)) => ToolOutput::failed(format!("The MCP server failed the call: {e}")),
                    Err(_) => ToolOutput::failed(format!("The MCP tool gave no result within {} seconds.", CALL_TIMEOUT.as_secs())),
                },
                () = stop => ToolOutput::failed("The call was stopped."),
            }
        })
    }
}

impl Drop for McpTools {
    /// Each server's input is closed and it has a moment to stop; then every local server's process group is killed,
    /// so no server, and no program a server started, outlives its tools.
    fn drop(&mut self) {
        let clients = std::mem::take(&mut self.clients);
        self.runtime.block_on(async move {
            let stopping: Vec<_> = clients
                .into_values()
                .map(|client| tokio::spawn(async move { tokio::time::timeout(STOP_GRACE, client.cancel()).await }))
                .collect();
            for stop in stopping {
                let _ = stop.await;
            }
        });
        for group in std::mem::take(&mut *self.groups.lock().unwrap_or_else(PoisonError::into_inner)) {
            kill_group(group);
        }
    }
}

/// Kill the process group `group`; one that is gone already is no matter.
fn kill_group(group: u32) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(group) {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = group;
}

/// `mcp__<server>__<tool>`, cut to the limit and made unique among `used`.
fn unique(server: &str, tool: &str, used: &mut std::collections::BTreeSet<String>) -> String {
    let full = format!("mcp__{}__{}", clean(server), clean(tool));
    let mut name: String = full.chars().take(NAME_LIMIT).collect();
    let mut n = 2;
    while used.contains(&name) {
        let suffix = format!("_{n}");
        name = full.chars().take(NAME_LIMIT - suffix.len()).collect::<String>() + &suffix;
        n += 1;
    }
    used.insert(name.clone());
    name
}

/// What the model reads of a call's result: its text, a word for each other block, or the structured result.
fn output(result: &rmcp::model::CallToolResult) -> ToolOutput {
    let mut parts: Vec<String> = Vec::new();
    for block in &result.content {
        if let Some(text) = block.as_text() {
            parts.push(text.text.clone());
        } else {
            let kind = serde_json::to_value(block)
                .ok()
                .and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_string));
            parts.push(format!("[{} content]", kind.unwrap_or_else(|| "other".into())));
        }
    }
    if parts.is_empty() {
        if let Some(value) = &result.structured_content {
            parts.push(value.to_string());
        }
    }
    let text = parts.join("\n");
    if result.is_error == Some(true) {
        ToolOutput::failed(text)
    } else {
        ToolOutput::ok(text)
    }
}

/// The HTTP client for `url`: with the system's certificates, or with none for a plain `http://` server where the
/// system has none.
fn http_client(url: &str) -> Result<reqwest::Client, StartError> {
    match reqwest::Client::builder().build() {
        Ok(client) => Ok(client),
        Err(_) if url.starts_with("http://") => {
            reqwest::Client::builder().tls_certs_only(Vec::new()).build().map_err(StartError::Tls)
        }
        Err(e) => Err(StartError::Tls(e)),
    }
}

/// Start `server` and list its tools, within the startup time.
async fn connect(
    server: &Server,
    base: &Env,
    groups: &Groups,
    limit: Duration,
) -> Result<(RunningService<RoleClient, ()>, Vec<rmcp::model::Tool>), StartError> {
    let started = async {
        let client = match &server.transport {
            Transport::Stdio { command, args, env, cwd } => {
                let mut cmd = tokio::process::Command::new(command);
                cmd.args(args).env_clear().envs(base.vars()).envs(env);
                if let Some(cwd) = cwd {
                    cmd.current_dir(cwd);
                }
                #[cfg_attr(not(unix), allow(unused_mut))]
                let mut wrap = process_wrap::tokio::CommandWrap::from(cmd);
                #[cfg(unix)]
                wrap.wrap(process_wrap::tokio::ProcessGroup::leader());
                let (transport, _) = TokioChildProcess::builder(wrap).stderr(Stdio::null()).spawn()?;
                if let Some(id) = transport.id() {
                    groups.lock().unwrap_or_else(PoisonError::into_inner).push(id);
                }
                ().serve(transport).await.map_err(|e| StartError::Handshake(e.to_string()))?
            }
            Transport::Http { url, headers } => {
                let mut config = StreamableHttpClientTransportConfig::with_uri(url.as_str());
                let mut custom = std::collections::HashMap::new();
                for (k, v) in headers {
                    if k.eq_ignore_ascii_case("authorization") {
                        config = config.auth_header(v.strip_prefix("Bearer ").unwrap_or(v));
                        continue;
                    }
                    let name = http::HeaderName::try_from(k.as_str())
                        .map_err(|e| StartError::Header(format!("header {k}: {e}")))?;
                    let value = http::HeaderValue::try_from(v.as_str())
                        .map_err(|e| StartError::Header(format!("header {k}: {e}")))?;
                    custom.insert(name, value);
                }
                let transport =
                    StreamableHttpClientTransport::with_client(http_client(url)?, config.custom_headers(custom));
                ().serve(transport).await.map_err(|e| StartError::Handshake(e.to_string()))?
            }
        };
        let tools = client.list_all_tools().await?;
        Ok((client, tools))
    };
    tokio::time::timeout(limit, started).await.unwrap_or(Err(StartError::Slow(limit.as_secs())))
}
