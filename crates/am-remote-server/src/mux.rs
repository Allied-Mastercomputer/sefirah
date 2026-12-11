//! One WebSocket carrying many streams: the client's frames open, feed, end and cancel them; each stream's items go
//! back numbered from its resume point.

use am_remote::host::{Next, Router};
use am_remote::{Down, Seq, StreamId, Up, WireError};
use axum::extract::ws::{Message, WebSocket};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tokio::sync::mpsc as channel;

/// How often a stream's pump looks whether its stream was cancelled.
const TICK: Duration = Duration::from_millis(200);

/// An open stream as the connection sees it.
struct Open {
    cancelled: Arc<AtomicBool>,
    uplink: Option<mpsc::Sender<Value>>,
}

/// The open streams of one connection. However the connection ends, also when the server stops and drops its
/// task mid-read, its streams are cancelled, so their pumps return and the runtime can shut down.
#[derive(Default)]
struct Streams(HashMap<StreamId, Open>);

impl Drop for Streams {
    fn drop(&mut self) {
        for open in self.0.values() {
            open.cancelled.store(true, Ordering::SeqCst);
        }
    }
}

/// Serves one connection until the client closes it; its streams stop with it.
pub(crate) async fn run(mut socket: WebSocket, router: Arc<Router>) {
    let (out, mut outgoing) = channel::channel::<Down<Value>>(256);
    let mut streams = Streams::default();
    loop {
        tokio::select! {
            frame = outgoing.recv() => {
                let Some(frame) = frame else { break };
                let Ok(text) = serde_json::to_string(&frame) else { continue };
                if socket.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            message = socket.recv() => {
                match message {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(frame) = serde_json::from_str::<Up<Value, Value>>(&text) {
                            receive(frame, &router, &out, &mut streams.0).await;
                        }
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

async fn receive(
    frame: Up<Value, Value>,
    router: &Arc<Router>,
    out: &channel::Sender<Down<Value>>,
    streams: &mut HashMap<StreamId, Open>,
) {
    match frame {
        Up::Open { stream, method, params, after } => {
            if let Some(old) = streams.remove(&stream) {
                old.cancelled.store(true, Ordering::SeqCst);
            }
            let opening = Arc::clone(router);
            let opened = tokio::task::spawn_blocking(move || opening.open(&method, params)).await;
            let opened = opened.unwrap_or_else(|_| {
                Err(WireError::new(am_remote::ErrorCode::INTERNAL, "the stream's handler panicked"))
            });
            match opened {
                Ok(opened) => {
                    let cancelled = Arc::new(AtomicBool::new(false));
                    streams.insert(stream, Open { cancelled: Arc::clone(&cancelled), uplink: Some(opened.uplink) });
                    let first = after.map_or(Seq::FIRST, Seq::next);
                    let out = out.clone();
                    tokio::task::spawn_blocking(move || pump(stream, first, &opened.items, &cancelled, &out));
                }
                Err(error) => {
                    let _ = out.send(Down::Error { stream, error }).await;
                }
            }
        }
        Up::Item { stream, value } => {
            if let Some(uplink) = streams.get(&stream).and_then(|open| open.uplink.as_ref()) {
                let _ = uplink.send(value);
            }
        }
        Up::End { stream } => {
            if let Some(open) = streams.get_mut(&stream) {
                open.uplink = None;
            }
        }
        Up::Cancel { stream } => {
            if let Some(open) = streams.remove(&stream) {
                open.cancelled.store(true, Ordering::SeqCst);
            }
        }
        _ => {}
    }
}

/// Sends a stream's items, numbered from `seq`, until it ends, fails or is cancelled.
fn pump(
    stream: StreamId,
    mut seq: Seq,
    items: &am_remote::host::Feed<Value>,
    cancelled: &AtomicBool,
    out: &channel::Sender<Down<Value>>,
) {
    while !cancelled.load(Ordering::SeqCst) {
        let frame = match items.next(TICK) {
            Next::Item(value) => {
                let frame = Down::Item { stream, seq, value };
                seq = seq.next();
                frame
            }
            Next::Idle => continue,
            Next::End => Down::End { stream },
            Next::Error(error) => Down::Error { stream, error },
        };
        let last = !matches!(frame, Down::Item { .. });
        if cancelled.load(Ordering::SeqCst) || out.blocking_send(frame).is_err() || last {
            return;
        }
    }
}
