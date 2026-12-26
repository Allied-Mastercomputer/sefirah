//! The server of a harness API around a host router ([`am_remote::host::Router`]): `POST /api/<name>`
//! with a [`Request`] answers with a [`Reply`]; one WebSocket at `/api/mux`
//! carries every stream ([`Up`](am_remote::Up) and [`Down`](am_remote::Down) frames); `/api/openapi.json` and
//! `/api/schemas` publish the catalog, and `/api/docs` is a page to read it in; every other path serves the web app's
//! files. [`register`] answers the handshake (`harness/system/hello`), and [`register_logs`] follows the logs of the harness
//! (`harness/system/logs`).
//!
//! The server binds one address and refuses a wildcard one. At start it makes a token: `/connect?token=…` trades it
//! for a signed cookie that lasts 30 days, and a client may send it as `Authorization: Bearer …` instead. Every
//! request names the bound address (or `localhost` on a loopback one) as its Host, and as its Origin when it has one.
//!
//! The router's handlers are synchronous: each call and each stream runs on the blocking pool, never on the async
//! workers. [`Server::start`] runs the server on its own runtime, so a synchronous program embeds it.

mod auth;
mod docs;
mod files;
mod logs;
mod mux;

pub use logs::{register_logs, LogHost, LogRefusal};

use am_remote::host::Router;
use am_remote::{ApiInfo, Catalog, Outcome, Reply, Request};
use am_system_api::{Hello, HelloReply};
use auth::{Fence, Keys};
use axum::body::Bytes;
use axum::extract::{Path, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::Value;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use tokio::sync::oneshot;

/// Where and how to serve.
#[derive(Debug, Clone)]
pub struct Config {
    /// The one address to listen on; a wildcard (`0.0.0.0`, `::`) is refused. Port 0 picks a free port.
    pub addr: SocketAddr,
    /// The built web app (its `index.html` and assets); none serves the API only.
    pub assets: Option<PathBuf>,
    /// Where the cookie key is kept (made on first start, readable by the owner only), so cookies outlive a restart.
    pub key_file: PathBuf,
    /// The API's title and version, for the `OpenAPI` document.
    pub title: String,
    pub version: String,
}

/// Why the server cannot start or stopped.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServerError {
    #[error("the server binds one address, not every address ({0}); name the address to listen on")]
    Wildcard(SocketAddr),
    #[error("cannot listen on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot read or make the cookie key {path}: {source}")]
    Key {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot make a random token: {0}")]
    Random(String),
    #[error("the server failed: {0}")]
    Io(#[from] std::io::Error),
}

/// What every request handler reads.
struct App {
    router: Arc<Router>,
    keys: Keys,
    fence: Fence,
    assets: Option<PathBuf>,
    title: String,
    openapi: Value,
    schemas: Value,
}

/// `router` with the handshake answered for harness `app` at `version`.
#[must_use]
pub fn register(router: Router, app: &str, version: &str) -> Router {
    let reply = HelloReply::new(app, version);
    router.on::<Hello>(move |_| Ok(reply.clone()))
}

/// A running server.
#[derive(Debug)]
pub struct Server {
    addr: SocketAddr,
    token: String,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    thread: Option<JoinHandle<std::io::Result<()>>>,
}

impl Server {
    /// Binds `config.addr` and serves `router` (whose names `catalog` lists) on a runtime of its own until
    /// [`Server::stop`].
    pub fn start(config: Config, router: Arc<Router>, catalog: &Catalog) -> Result<Server, ServerError> {
        if config.addr.ip().is_unspecified() {
            return Err(ServerError::Wildcard(config.addr));
        }
        let listener = std::net::TcpListener::bind(config.addr)
            .map_err(|source| ServerError::Bind { addr: config.addr, source })?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let keys = Keys::load(&config.key_file)?;
        let token = keys.token().to_owned();
        let info = ApiInfo { title: &config.title, version: &config.version, server: "/api" };
        let schemas = catalog.json_schemas();
        let openapi = catalog.openapi(&info);
        let app = Arc::new(App {
            router,
            title: config.title,
            keys,
            fence: Fence::new(addr),
            assets: config.assets,
            openapi,
            schemas: serde_json::json!({ "methods": schemas.methods, "streams": schemas.streams }),
        });
        let (stop, stopped) = oneshot::channel();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let thread = std::thread::Builder::new().name("api-server".into()).spawn(move || {
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener)?;
                axum::serve(listener, routes(app))
                    .with_graceful_shutdown(async {
                        let _ = stopped.await;
                    })
                    .await
            })
        })?;
        Ok(Server { addr, token, stop: Mutex::new(Some(stop)), thread: Some(thread) })
    }

    /// The address the server listens on.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// This run's token.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The link that signs a browser in: `http://<addr>/connect?token=…`.
    #[must_use]
    pub fn connect_url(&self) -> String {
        format!("http://{}/connect?token={}", self.addr, self.token)
    }

    /// Asks the server to stop; open connections end, then [`Server::wait`] returns.
    pub fn stop(&self) {
        if let Some(stop) = self.stop.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = stop.send(());
        }
    }

    /// Waits until the server has stopped.
    pub fn wait(mut self) -> Result<(), ServerError> {
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result.map_err(ServerError::Io),
            Some(Err(_)) => Err(ServerError::Io(std::io::Error::other("the server thread panicked"))),
            None => Ok(()),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn routes(app: Arc<App>) -> axum::Router {
    axum::Router::new()
        .route("/connect", get(auth::connect))
        .route("/api/openapi.json", get(openapi))
        .route("/api/schemas", get(schemas))
        .route("/api/mux", get(mux_upgrade))
        .route("/api/docs", get(docs::page))
        .route(docs::SCRIPT, get(docs::script))
        .route("/api/{*name}", post(call))
        .fallback(get(files::serve))
        .layer(axum::middleware::from_fn_with_state(Arc::clone(&app), auth::guard))
        .with_state(app)
}

async fn openapi(State(app): State<Arc<App>>) -> Response {
    axum::Json(app.openapi.clone()).into_response()
}

async fn schemas(State(app): State<Arc<App>>) -> Response {
    axum::Json(app.schemas.clone()).into_response()
}

/// One unary call: the router answers on the blocking pool.
async fn call(State(app): State<Arc<App>>, Path(name): Path<String>, body: Bytes) -> Response {
    let Ok(request) = serde_json::from_slice::<Request<Value>>(&body) else {
        return (StatusCode::BAD_REQUEST, "the body is not a call: {\"rpc_id\": …, \"args\": …}").into_response();
    };
    let router = Arc::clone(&app.router);
    let args = request.args;
    let result = match tokio::task::spawn_blocking(move || router.call(&name, args)).await {
        Ok(result) => result,
        Err(_) => Err(am_remote::WireError::new(am_remote::ErrorCode::INTERNAL, "the handler panicked")),
    };
    axum::Json(Reply { rpc_id: request.rpc_id, result: Outcome::from(result) }).into_response()
}

async fn mux_upgrade(State(app): State<Arc<App>>, upgrade: WebSocketUpgrade) -> Response {
    let router = Arc::clone(&app.router);
    upgrade.on_upgrade(move |socket| mux::run(socket, router))
}

/// A plain-text answer with `status`.
fn text(status: StatusCode, body: &'static str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static("text/plain; charset=utf-8"));
    (status, headers, body).into_response()
}
