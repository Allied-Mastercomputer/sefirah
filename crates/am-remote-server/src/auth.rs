//! The token, the signed cookie it trades for, and the Host and Origin fence.

use crate::{text, App, ServerError};
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// The cookie's name.
const COOKIE: &str = "am_remote";
/// How long a cookie lasts, in seconds.
const COOKIE_LIFE: u64 = 30 * 24 * 60 * 60;

/// This run's token and the key cookies are signed with.
pub(crate) struct Keys {
    token: String,
    key: Vec<u8>,
}

impl Keys {
    /// A new token, and the cookie key read from `path` (made there, owner-only, when missing).
    pub(crate) fn load(path: &Path) -> Result<Keys, ServerError> {
        let key_error = |source| ServerError::Key { path: path.to_path_buf(), source };
        let key = match std::fs::read_to_string(path) {
            Ok(text) => from_hex(text.trim()).ok_or_else(|| {
                key_error(std::io::Error::new(std::io::ErrorKind::InvalidData, "the key file is not hex"))
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = random(32)?;
                write_private(path, &hex(&key)).map_err(key_error)?;
                key
            }
            Err(e) => return Err(key_error(e)),
        };
        Ok(Keys { token: hex(&random(32)?), key })
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    /// A cookie value good until `until` (seconds since the epoch).
    fn cookie(&self, until: u64) -> String {
        format!("{until}.{}", hex(&self.sign(until)))
    }

    /// Whether `value` is a cookie this server signed that has not expired.
    fn valid_cookie(&self, value: &str) -> bool {
        let Some((until, signature)) = value.split_once('.') else { return false };
        let (Ok(until), Some(signature)) = (until.parse::<u64>(), from_hex(signature)) else { return false };
        until > now() && self.mac(until).verify_slice(&signature).is_ok()
    }

    fn sign(&self, until: u64) -> Vec<u8> {
        self.mac(until).finalize().into_bytes().to_vec()
    }

    fn mac(&self, until: u64) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).unwrap_or_else(|_| unreachable!());
        mac.update(until.to_string().as_bytes());
        mac
    }

    /// Whether `given` is this run's token, compared in constant time.
    fn is_token(&self, given: &str) -> bool {
        let (a, b) = (self.token.as_bytes(), given.as_bytes());
        a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

/// The Host values a request may carry, and so the Origins.
pub(crate) struct Fence {
    hosts: BTreeSet<String>,
}

impl Fence {
    pub(crate) fn new(addr: SocketAddr) -> Fence {
        let mut hosts = BTreeSet::from([addr.to_string()]);
        if addr.ip().is_loopback() {
            let port = addr.port();
            hosts.extend([format!("localhost:{port}"), format!("127.0.0.1:{port}"), format!("[::1]:{port}")]);
        }
        Fence { hosts }
    }

    fn allows(&self, request: &Request) -> bool {
        let header = |name| request.headers().get(name).and_then(|v: &HeaderValue| v.to_str().ok());
        let host_ok = header(header::HOST).is_some_and(|host| self.hosts.contains(host));
        let origin_ok = header(header::ORIGIN)
            .is_none_or(|origin| origin.strip_prefix("http://").is_some_and(|host| self.hosts.contains(host)));
        host_ok && origin_ok
    }
}

/// Every request passes the fence; every one but `/connect` carries the cookie or the token.
pub(crate) async fn guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    if !app.fence.allows(&request) {
        return text(StatusCode::FORBIDDEN, "this host answers only requests made to its own address");
    }
    if request.uri().path() == "/connect" || signed_in(&app, &request) {
        return next.run(request).await;
    }
    if request.uri().path().starts_with("/api/") {
        text(StatusCode::UNAUTHORIZED, "sign in first: open the connect link the host printed, or send its token")
    } else {
        text(StatusCode::UNAUTHORIZED, "Open the connect link the host printed when it started to use this app.")
    }
}

fn signed_in(app: &App, request: &Request) -> bool {
    let headers = request.headers();
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|token| app.keys.is_token(token));
    let cookie = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .any(|(name, value)| name == COOKIE && app.keys.valid_cookie(value));
    bearer || cookie
}

/// `/connect?token=…`: the token traded for the cookie, then on to the app.
pub(crate) async fn connect(State(app): State<Arc<App>>, Query(query): Query<HashMap<String, String>>) -> Response {
    if !query.get("token").is_some_and(|token| app.keys.is_token(token)) {
        return text(StatusCode::UNAUTHORIZED, "this link is not the one the host printed; open the latest one");
    }
    let cookie = format!(
        "{COOKIE}={}; Max-Age={COOKIE_LIFE}; Path=/; HttpOnly; SameSite=Strict",
        app.keys.cookie(now() + COOKIE_LIFE)
    );
    let mut response = (StatusCode::SEE_OTHER, [(header::LOCATION, "/")]).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn random(len: usize) -> Result<Vec<u8>, ServerError> {
    let mut bytes = vec![0; len];
    getrandom::fill(&mut bytes).map_err(|e| ServerError::Random(e.to_string()))?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

/// Writes `text` to `path`, readable and writable by the owner only.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    file.write_all(text.as_bytes())
}
