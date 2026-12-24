//! A plain HTTP client for the tool server, as small as a test needs.
#![allow(clippy::unwrap_used, reason = "test helpers: a failed unwrap is the report")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::Value;

/// The status of a request, and its JSON-RPC answer when it has one.
pub fn post(url: &str, token: &str, body: &Value) -> (u16, Option<Value>) {
    let (status, mut messages) = messages(url, token, body);
    (status, messages.find(|m| m.get("result").is_some() || m.get("error").is_some()))
}

/// The status of a request, and every message of its answer as it comes.
pub fn messages(url: &str, token: &str, body: &Value) -> (u16, impl Iterator<Item = Value>) {
    let rest = url.strip_prefix("http://").unwrap();
    let (host, path) = rest.split_once('/').unwrap();
    let mut stream = TcpStream::connect(host).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let body = body.to_string();
    write!(
        stream,
        "POST /{path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-06-18\r\nConnection: close\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut lines = BufReader::new(stream).lines();
    let status = lines.next().unwrap().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let messages = lines
        .map_while(Result::ok)
        .filter_map(|l| l.strip_prefix("data:").and_then(|d| serde_json::from_str::<Value>(d.trim()).ok()));
    (status, messages)
}
