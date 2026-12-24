//! The server over a real socket: calls, auth and the fence, the stream multiplexer, the published documents and the
//! web app's files.

#![allow(clippy::unwrap_used, clippy::panic, reason = "test code: a failure is the test's report")]

use am_remote::host::{Feed, Router};
use am_remote::{
    Catalog, ErrorDoc, Example, Examples, Group, Kind, Method, Owner, Place, Script, Scripts, Stream, PROTOCOL,
};
use am_remote_server::{Config, Server, ServerError};
use schemars::JsonSchema;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use tungstenite::client::IntoClientRequest;
use tungstenite::Message;

const PLACE: Place = Place::new("echo", "echo-api");
const ECHO: Group = Group {
    title: "Echo",
    about: "Numbers sent back.",
    owner: Owner::Harness("Echo"),
    contract: PLACE,
    handlers: PLACE,
    logic: PLACE,
};

/// Doubles a number.
#[derive(JsonSchema)]
struct Twice;

impl Method for Twice {
    const NAME: &'static str = "echo/twice";
    const KIND: Kind = Kind::Query;
    const GROUP: &'static Group = &ECHO;
    const ERRORS: &'static [ErrorDoc] = &[];
    type Params = u64;
    type Result = u64;
}

impl Examples for Twice {
    fn examples() -> Vec<Example<u64, u64>> {
        vec![Example::ok("two", 1, 2)]
    }
}

/// Sends a number back. It is listed and not served.
#[derive(JsonSchema)]
struct Later;

impl Method for Later {
    const NAME: &'static str = "echo/later";
    const KIND: Kind = Kind::Query;
    const GROUP: &'static Group = &ECHO;
    const ERRORS: &'static [ErrorDoc] = &[];
    type Params = u64;
    type Result = u64;
}

impl Examples for Later {
    fn examples() -> Vec<Example<u64, u64>> {
        vec![Example::ok("one", 1, 1)]
    }
}

/// Starts at 0, then sends each uplink number doubled; the client ending its feed ends it.
#[derive(JsonSchema)]
struct Count;

impl Stream for Count {
    const NAME: &'static str = "echo/count";
    const GROUP: &'static Group = &ECHO;
    const ERRORS: &'static [ErrorDoc] = &[];
    type Params = u64;
    type Item = u64;
    type Uplink = u64;
}

impl Scripts for Count {
    fn scripts() -> Vec<Script<u64, u64>> {
        vec![Script::new("zero", 0, [0])]
    }
}

/// Sends 0 and then nothing; it never ends on its own, as a feed of live events.
#[derive(JsonSchema)]
struct Forever;

impl Stream for Forever {
    const NAME: &'static str = "echo/forever";
    const GROUP: &'static Group = &ECHO;
    const ERRORS: &'static [ErrorDoc] = &[];
    type Params = u64;
    type Item = u64;
    type Uplink = u64;
}

impl Scripts for Forever {
    fn scripts() -> Vec<Script<u64, u64>> {
        vec![Script::new("zero", 0, [0])]
    }
}

fn folder() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "remote-server-tests-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dist/assets")).unwrap();
    std::fs::write(dir.join("dist/index.html"), "<html>app</html>").unwrap();
    std::fs::write(dir.join("dist/assets/app.js"), "console.log(1)").unwrap();
    dir
}

fn start(dir: &std::path::Path) -> Server {
    let catalog = am_system_api::register(
        Catalog::new().method::<Twice>().method::<Later>().stream::<Count>().stream::<Forever>(),
    );
    let router = am_remote_server::register(Router::new(&catalog), "echo", "1.2.3")
        .on::<Twice>(|n| Ok(n * 2))
        .feed::<Count>(|_, uplink| {
            let (feeder, feed) = Feed::start(0);
            std::thread::spawn(move || {
                while let Some(Ok(n)) = uplink.recv() {
                    feeder.send(n * 2);
                }
            });
            Ok(feed)
        })
        .feed::<Forever>(|_, _| {
            let (feeder, feed) = Feed::start(0);
            std::mem::forget(feeder);
            Ok(feed)
        });
    let config = Config {
        addr: "127.0.0.1:0".parse().unwrap(),
        assets: Some(dir.join("dist")),
        key_file: dir.join("key"),
        title: "Echo".into(),
        version: "1".into(),
    };
    Server::start(config, Arc::new(router), &catalog).unwrap()
}

/// A plain HTTP/1.1 exchange: the status, the headers (lower-case names) and the body.
fn http(addr: SocketAddr, request: &str) -> (u16, Vec<(String, String)>, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let mut lines = head.lines();
    let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    (status, headers, body.to_owned())
}

fn get(addr: SocketAddr, path: &str, extra: &str) -> (u16, Vec<(String, String)>, String) {
    http(addr, &format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{extra}\r\n"))
}

fn post(addr: SocketAddr, path: &str, extra: &str, body: &str) -> (u16, String) {
    let (status, _, body) = http(
        addr,
        &format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n{body}",
            body.len()
        ),
    );
    (status, body)
}

fn bearer(server: &Server) -> String {
    format!("Authorization: Bearer {}\r\n", server.token())
}

#[test]
fn a_wildcard_address_is_refused() {
    let dir = folder();
    let config = Config {
        addr: "0.0.0.0:0".parse().unwrap(),
        assets: None,
        key_file: dir.join("key"),
        title: "Echo".into(),
        version: "1".into(),
    };
    let refused = Server::start(config, Arc::new(Router::new(&Catalog::new())), &Catalog::new()).unwrap_err();
    assert!(matches!(refused, ServerError::Wildcard(_)));
}

#[test]
fn calls_answer_by_name_with_the_token() {
    let dir = folder();
    let server = start(&dir);
    let addr = server.addr();
    let auth = bearer(&server);
    let (status, body) = post(addr, "/api/echo/twice", &auth, r#"{"rpc_id":"a","args":21}"#);
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({ "rpc_id": "a", "result": { "ok": 42 } }));
    let (_, body) = post(addr, "/api/echo/later", &auth, r#"{"rpc_id":"b","args":1}"#);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["result"]["error"]["code"], "method/unavailable");
    let (_, body) = post(addr, "/api/echo/twice", &auth, r#"{"rpc_id":"c","args":"x"}"#);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["result"]["error"]["code"], "request/invalid");
    let (status, _) = post(addr, "/api/echo/twice", &auth, "not json");
    assert_eq!(status, 400);
    server.stop();
    server.wait().unwrap();
}

#[test]
fn without_the_token_or_its_cookie_nothing_is_served() {
    let dir = folder();
    let server = start(&dir);
    let addr = server.addr();
    let (status, _) = post(addr, "/api/echo/twice", "", r#"{"rpc_id":"a","args":1}"#);
    assert_eq!(status, 401);
    assert_eq!(post(addr, "/api/echo/twice", "Authorization: Bearer nope\r\n", "{}").0, 401);
    assert_eq!(get(addr, "/", "").0, 401);
    assert_eq!(get(addr, "/connect?token=nope", "").0, 401);

    let (status, headers, _) = get(addr, &format!("/connect?token={}", server.token()), "");
    assert_eq!(status, 303);
    let cookie = headers.iter().find(|(n, _)| n == "set-cookie").map(|(_, v)| v.clone()).unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    let pair = cookie.split(';').next().unwrap();
    let (status, body) = post(addr, "/api/echo/twice", &format!("Cookie: {pair}\r\n"), r#"{"rpc_id":"a","args":2}"#);
    assert_eq!((status, serde_json::from_str::<Value>(&body).unwrap()["result"]["ok"].clone()), (200, json!(4)));

    let forged = format!("Cookie: am_remote=99999999999.{}\r\n", "00".repeat(32));
    assert_eq!(get(addr, "/", &forged).0, 401);

    // the key outlives the server: a new run accepts the old cookie
    drop(server);
    let again = start(&dir);
    let (status, _, _) = get(again.addr(), "/", &format!("Cookie: {pair}\r\n"));
    assert_eq!(status, 200);
}

#[test]
fn the_fence_refuses_other_hosts_and_origins() {
    let dir = folder();
    let server = start(&dir);
    let addr = server.addr();
    let auth = bearer(&server);
    let ask = |host: &str, origin: &str| {
        http(addr, &format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{origin}{auth}\r\n")).0
    };
    assert_eq!(ask(&addr.to_string(), ""), 200);
    assert_eq!(ask(&format!("localhost:{}", addr.port()), ""), 200);
    assert_eq!(ask("evil.example", ""), 403);
    assert_eq!(ask(&addr.to_string(), &format!("Origin: http://{addr}\r\n")), 200);
    assert_eq!(ask(&addr.to_string(), "Origin: http://evil.example\r\n"), 403);
}

#[test]
fn the_web_app_and_the_documents_are_served() {
    let dir = folder();
    let server = start(&dir);
    let addr = server.addr();
    let auth = bearer(&server);
    let (status, headers, body) = get(addr, "/assets/app.js", &auth);
    assert_eq!((status, body.as_str()), (200, "console.log(1)"));
    assert!(headers.iter().any(|(n, v)| n == "content-type" && v.starts_with("text/javascript")));
    assert_eq!(get(addr, "/sessions/s1", &auth).2, "<html>app</html>");
    assert_eq!(get(addr, "/../key", &auth).2, "<html>app</html>");
    let (_, _, openapi) = get(addr, "/api/openapi.json", &auth);
    let openapi: Value = serde_json::from_str(&openapi).unwrap();
    assert_eq!(openapi["info"]["title"], "Echo");
    assert!(openapi["paths"].get("/echo/twice").is_some());
    let (_, _, schemas) = get(addr, "/api/schemas", &auth);
    assert!(serde_json::from_str::<Value>(&schemas).unwrap().get("streams").is_some());
}

type Socket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

fn mux(server: &Server) -> Socket {
    let mut request = format!("ws://{}/api/mux", server.addr()).into_client_request().unwrap();
    request.headers_mut().insert("Authorization", format!("Bearer {}", server.token()).parse().unwrap());
    tungstenite::connect(request).unwrap().0
}

fn send(socket: &mut Socket, frame: &Value) {
    socket.send(Message::Text(frame.to_string().into())).unwrap();
}

fn read(socket: &mut Socket) -> Value {
    loop {
        if let Message::Text(text) = socket.read().unwrap() {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

#[test]
fn streams_are_numbered_fed_ended_and_resumed() {
    let dir = folder();
    let server = start(&dir);
    let mut socket = mux(&server);
    send(&mut socket, &json!({ "type": "open", "stream": 1, "method": "echo/count", "params": 0 }));
    assert_eq!(read(&mut socket), json!({ "type": "item", "stream": 1, "seq": 1, "value": 0 }));
    send(&mut socket, &json!({ "type": "item", "stream": 1, "value": 5 }));
    assert_eq!(read(&mut socket), json!({ "type": "item", "stream": 1, "seq": 2, "value": 10 }));

    // a reopened stream resumes after the client's last item, with a new snapshot
    send(&mut socket, &json!({ "type": "open", "stream": 2, "method": "echo/count", "params": 0, "after": 7 }));
    assert_eq!(read(&mut socket), json!({ "type": "item", "stream": 2, "seq": 8, "value": 0 }));
    send(&mut socket, &json!({ "type": "cancel", "stream": 2 }));

    send(&mut socket, &json!({ "type": "end", "stream": 1 }));
    assert_eq!(read(&mut socket), json!({ "type": "end", "stream": 1 }));

    send(&mut socket, &json!({ "type": "open", "stream": 3, "method": "echo/nothing", "params": 0 }));
    let refused = read(&mut socket);
    assert_eq!((refused["type"].clone(), refused["error"]["code"].clone()), (json!("error"), json!("method/unknown")));
}

#[test]
fn the_mux_needs_the_token_too() {
    let dir = folder();
    let server = start(&dir);
    let refused = tungstenite::connect(format!("ws://{}/api/mux", server.addr())).unwrap_err();
    assert!(matches!(refused, tungstenite::Error::Http(r) if r.status() == 401));
}

#[test]
fn the_server_stops_with_a_stream_still_open() {
    let dir = folder();
    let server = start(&dir);
    let mut socket = mux(&server);
    send(&mut socket, &json!({ "type": "open", "stream": 1, "method": "echo/forever", "params": 0 }));
    assert_eq!(read(&mut socket), json!({ "type": "item", "stream": 1, "seq": 1, "value": 0 }));
    server.stop();
    let (done, waited) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(server.wait().is_ok()));
    let stopped = waited.recv_timeout(std::time::Duration::from_secs(10));
    assert_eq!(stopped, Ok(true), "the server must stop while a client still holds a stream open");
    drop(socket);
}

#[test]
fn a_shared_method_answers_under_its_three_part_name() {
    let dir = folder();
    let server = start(&dir);
    let (status, body) =
        post(server.addr(), "/api/harness/system/hello", &bearer(&server), r#"{"rpc_id":"a","args":{}}"#);
    assert_eq!(status, 200);
    let hello = json!({ "protocol": PROTOCOL, "app": "echo", "version": "1.2.3" });
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["result"]["ok"], hello);
    let (_, body) =
        post(server.addr(), "/api/harness/system/none/more", &bearer(&server), r#"{"rpc_id":"b","args":{}}"#);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["result"]["error"]["code"], "method/unknown");
}

#[test]
fn the_documentation_page_carries_its_viewer_and_reaches_only_this_server() {
    let dir = folder();
    let server = start(&dir);
    let (addr, auth) = (server.addr(), bearer(&server));
    assert_eq!(get(addr, "/api/docs", "").0, 401);
    let (status, headers, page) = get(addr, "/api/docs", &auth);
    assert_eq!(status, 200);
    let policy = headers.iter().find(|(n, _)| n == "content-security-policy").map(|(_, v)| v.clone()).unwrap();
    assert!(policy.contains("default-src 'none'") && policy.contains("connect-src 'self'"), "{policy}");
    assert!(!policy.contains("http"), "{policy}");
    assert!(page.contains("/api/openapi.json") && !page.contains("https://"), "{page}");
    let (status, headers, script) = get(addr, "/api/docs/viewer.js", &auth);
    assert_eq!(status, 200);
    assert!(headers.iter().any(|(n, v)| n == "content-type" && v.starts_with("text/javascript")));
    assert!(script.len() > 1_000_000, "the viewer is in the program");
}
