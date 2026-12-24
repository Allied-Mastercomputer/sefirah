//! The tools of a session, offered to a program on this machine that runs the session's turns
//! ([`am_agent_claude_code::ToolServer`]). [`LocalTools`] serves them as MCP over HTTP on the loopback address:
//!
//! - one server per process, started with the first turn that needs it, on a port the system picks;
//! - every turn gets an address and a random token of its own; both are gone when the turn ends;
//! - a call that waits keeps showing progress, so the program does not give it up however long a person takes to
//!   approve it.
//!
//! What a call may do is not decided here: it is handed to the turn, which gates it like any other call.

mod handler;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use am_agent_claude_code::{Endpoint, ToolCalls, ToolServer};
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse as _, Response};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::runtime::Runtime;

use handler::Handler;

type Service = StreamableHttpService<Handler, NeverSessionManager>;

/// One turn's tools.
#[derive(Clone)]
struct Open {
    token: String,
    service: Service,
}

/// The turns served now, by the name in their address.
type Turns = Arc<Mutex<BTreeMap<String, Open>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Running {
    addr: SocketAddr,
    /// Dropped without waiting: a call that never ends must not hold up the process.
    runtime: Option<Runtime>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Serves the tools of this process's sessions. Clones share the server; it stops with the last of them
/// and the last open turn.
#[derive(Clone, Default)]
pub struct LocalTools {
    running: Arc<Mutex<Option<Running>>>,
    turns: Turns,
}

impl std::fmt::Debug for LocalTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalTools").field("turns", &lock(&self.turns).len()).finish_non_exhaustive()
    }
}

impl LocalTools {
    /// A server that starts with the first turn.
    #[must_use]
    pub fn new() -> LocalTools {
        LocalTools::default()
    }

    /// Where the server listens, started when it is not running yet.
    fn addr(&self) -> io::Result<SocketAddr> {
        let mut running = lock(&self.running);
        if let Some(running) = running.as_ref() {
            return Ok(running.addr);
        }
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("session-tools")
            .enable_all()
            .build()?;
        let routes =
            axum::Router::new().route("/{turn}", axum::routing::any(serve)).with_state(Arc::clone(&self.turns));
        let listener = {
            let _inside = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        runtime.spawn(async move { axum::serve(listener, routes).await });
        *running = Some(Running { addr, runtime: Some(runtime) });
        Ok(addr)
    }
}

/// 32 random bytes in hex.
fn random() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(bytes.iter().fold(String::with_capacity(64), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    }))
}

/// Whether two texts are the same, in a time that does not tell where they differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |differ, (x, y)| differ | (x ^ y)) == 0
}

/// Takes a turn off the server when its endpoint is dropped, ending what still streams.
struct Guard {
    /// Keeps the server up while a turn uses it.
    server: LocalTools,
    name: String,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(open) = lock(&self.server.turns).remove(&self.name) {
            open.service.config.cancellation_token.cancel();
        }
    }
}

impl ToolServer for LocalTools {
    fn open(&self, calls: Arc<dyn ToolCalls>) -> io::Result<Endpoint> {
        let addr = self.addr()?;
        let (name, token) = (random()?, random()?);
        // no protocol session: the token names the turn, and the stream is kept alive by comments
        let config = StreamableHttpServerConfig::default().with_legacy_session_mode(false);
        let service = StreamableHttpService::new(move || Ok(Handler::new(Arc::clone(&calls))), Arc::default(), config);
        lock(&self.turns).insert(name.clone(), Open { token: token.clone(), service });
        let url = format!("http://{addr}/{name}");
        Ok(Endpoint { url, token, guard: Box::new(Guard { server: self.clone(), name }) })
    }
}

/// One request: the turn its address names answers when it carries the turn's token.
async fn serve(State(turns): State<Turns>, Path(name): Path<String>, request: Request) -> Response {
    let open = lock(&turns).get(&name).cloned();
    let given = request.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    let given = given.and_then(|v| v.strip_prefix("Bearer ")).unwrap_or_default();
    match open {
        Some(open) if same(&open.token, given) => open.service.handle(request).await.map(Body::new).into_response(),
        // an ended turn and a wrong token look the same from outside
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}
