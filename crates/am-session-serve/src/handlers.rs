//! One function per session method, each over [`Served`].

#![allow(
    clippy::needless_pass_by_value,
    clippy::unnecessary_wraps,
    reason = "every handler has the shape the router calls: params by value, a result that may fail"
)]

use crate::{map, Served};
use am_remote::host::{Feed, Router, Uplinks};
use am_remote::{Accepted, Cursor, ErrorCode, NoUplink, Page, PageRequest, RequestId, WireError};
use am_session_api::{
    Answer, ApprovalScope, Approve, Archive, Attachment, Cancel, Choices, Commands, Compact, Configure, Delete, Follow,
    Forget, Fork, History, List, Mark, Memory, Open, Pin, Prompt, QueueEdit, QueueMove, QueueRemove, QueueSend, Rename,
    Retry, Revert, ServerCheck, Servers, SessionAnswerParams, SessionApproveParams, SessionArchiveParams,
    SessionCancelParams, SessionChoices, SessionChoicesParams, SessionCommandsParams, SessionCompactParams,
    SessionConfigureParams, SessionDeleteParams, SessionEntry, SessionErrorCode, SessionFollowItem,
    SessionFollowParams, SessionForgetParams, SessionForkParams, SessionHistoryParams, SessionListParams,
    SessionMarkParams, SessionMemory, SessionMemoryParams, SessionOpenParams, SessionPinParams, SessionPromptParams,
    SessionQueueEditParams, SessionQueueMoveParams, SessionQueueRemoveParams, SessionQueueSendParams,
    SessionRenameParams, SessionRetryParams, SessionRevertParams, SessionRow, SessionServerCheckParams, SessionServers,
    SessionServersParams, SessionSettings, SessionUsage, SessionUsageParams, SlashCommand, ToolServer, Usage,
};
use am_session_host::{McpCheckError, SessionError};
use std::path::Path;
use std::sync::Arc;

/// How many items a page holds when the client names no limit, and at most.
const PAGE: u32 = 50;
const MAX_PAGE: u32 = 200;

/// A handler over `served` for a method whose function is `f`.
fn with<P: 'static, R: 'static>(
    served: &Arc<Served>,
    f: fn(&Served, P) -> Result<R, WireError>,
) -> impl Fn(P) -> Result<R, WireError> + Send + Sync + 'static {
    let served = Arc::clone(served);
    move |params| f(&served, params)
}

pub(crate) fn register(router: Router, served: &Arc<Served>) -> Router {
    let follower = Arc::clone(served);
    router
        .on::<List>(with(served, list))
        .on::<Open>(with(served, open))
        .on::<History>(with(served, history))
        .on::<Rename>(with(served, rename))
        .on::<Pin>(with(served, pin))
        .on::<Archive>(with(served, archive))
        .on::<Mark>(with(served, mark))
        .on::<Delete>(with(served, delete))
        .on::<Fork>(with(served, fork))
        .on::<Revert>(with(served, revert))
        .on::<Prompt>(with(served, prompt))
        .on::<Retry>(with(served, retry))
        .on::<Compact>(with(served, compact))
        .on::<Answer>(with(served, answer))
        .on::<Approve>(with(served, approve))
        .on::<Cancel>(with(served, cancel))
        .on::<QueueEdit>(with(served, queue_edit))
        .on::<QueueRemove>(with(served, queue_remove))
        .on::<QueueSend>(with(served, queue_send))
        .on::<QueueMove>(with(served, queue_move))
        .on::<Configure>(with(served, configure))
        .on::<Choices>(with(served, choices))
        .on::<Commands>(with(served, commands))
        .on::<Usage>(with(served, usage))
        .on::<Memory>(with(served, memory))
        .on::<Forget>(with(served, forget))
        .on::<Servers>(with(served, servers))
        .on::<ServerCheck>(with(served, server_check))
        .feed::<Follow>(move |params, uplink| follow(&follower, params, &uplink))
}

fn list(s: &Served, p: SessionListParams) -> Result<Page<SessionRow>, WireError> {
    let (from, limit) = window(&p.page)?;
    let filter = p.workspace.as_ref().map(|id| s.workspaces.path(id)).transpose()?;
    let (query, filter) = (p.query.as_deref(), filter.as_deref());
    let views = match p.archived {
        Some(true) => s.sessions.archived(query, filter),
        _ => s.sessions.list(query, filter),
    }
    .map_err(map::error)?;
    let rows = views.into_iter().skip(from as usize).take(limit as usize + 1);
    Ok(cut(rows.map(|v| map::row(v, s.workspaces.as_ref())).collect(), from, limit))
}

fn open(s: &Served, p: SessionOpenParams) -> Result<SessionRow, WireError> {
    let path = p.workspace.as_ref().map(|id| s.workspaces.path(id)).transpose()?;
    let settings = p.settings.as_ref().map_or_default(map::settings_in);
    let view = s.sessions.open_with(path.as_deref(), &p.title, settings).map_err(map::error)?;
    Ok(map::row(view, s.workspaces.as_ref()))
}

fn history(s: &Served, p: SessionHistoryParams) -> Result<Page<SessionEntry>, WireError> {
    let (from, limit) = window(&p.page)?;
    let entries = s.sessions.history(&p.session.0, u64::from(from), limit as usize + 1).map_err(map::error)?;
    Ok(cut(entries.into_iter().map(map::entry).collect(), from, limit))
}

fn rename(s: &Served, p: SessionRenameParams) -> Result<Accepted, WireError> {
    done(s.sessions.rename(&p.session.0, &p.title), p.request_id)
}

fn pin(s: &Served, p: SessionPinParams) -> Result<Accepted, WireError> {
    done(s.sessions.pin(&p.session.0, p.pinned), p.request_id)
}

fn archive(s: &Served, p: SessionArchiveParams) -> Result<Accepted, WireError> {
    done(s.sessions.archive(&p.session.0, p.archived), p.request_id)
}

fn mark(s: &Served, p: SessionMarkParams) -> Result<Accepted, WireError> {
    done(s.sessions.mark(&p.session.0, p.unread), p.request_id)
}

fn delete(s: &Served, p: SessionDeleteParams) -> Result<Accepted, WireError> {
    done(s.sessions.delete(&p.session.0), p.request_id)
}

fn fork(s: &Served, p: SessionForkParams) -> Result<SessionRow, WireError> {
    let view = s.sessions.fork(&p.session.0, p.at.map(|seq| seq.0), &p.title).map_err(map::error)?;
    Ok(map::row(view, s.workspaces.as_ref()))
}

fn revert(s: &Served, p: SessionRevertParams) -> Result<Accepted, WireError> {
    done(s.sessions.revert(&p.session.0, p.at.0), p.request_id)
}

fn prompt(s: &Served, p: SessionPromptParams) -> Result<Accepted, WireError> {
    let attached = p
        .attachments
        .iter()
        .map(|a| match a {
            Attachment::Unit { unit } => s.workspaces.attach(unit),
            Attachment::Image { .. } => {
                Err(WireError::new(ErrorCode::REQUEST_INVALID, "this host does not take images in a prompt yet"))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let sent = s.sessions.prompt(&p.session.0, &p.request_id.0, &p.text, map::delivery(p.when), attached);
    done(sent, p.request_id)
}

fn retry(s: &Served, p: SessionRetryParams) -> Result<Accepted, WireError> {
    done(s.sessions.retry(&p.session.0, &p.request_id.0), p.request_id)
}

fn compact(s: &Served, p: SessionCompactParams) -> Result<Accepted, WireError> {
    done(s.sessions.compact(&p.session.0, &p.request_id.0), p.request_id)
}

fn answer(s: &Served, p: SessionAnswerParams) -> Result<Accepted, WireError> {
    done(s.sessions.answer(&p.session.0, p.question, &p.text), p.request_id)
}

fn approve(s: &Served, p: SessionApproveParams) -> Result<Accepted, WireError> {
    let always = p.allow && p.scope == ApprovalScope::Always;
    done(s.sessions.approve(&p.session.0, p.call, p.allow, always), p.request_id)
}

fn cancel(s: &Served, p: SessionCancelParams) -> Result<Accepted, WireError> {
    done(s.sessions.cancel(&p.session.0), p.request_id)
}

fn queue_edit(s: &Served, p: SessionQueueEditParams) -> Result<Accepted, WireError> {
    queued(s.sessions.queue_edit(&p.session.0, p.id.0, &p.text), p.request_id)
}

fn queue_remove(s: &Served, p: SessionQueueRemoveParams) -> Result<Accepted, WireError> {
    queued(s.sessions.queue_remove(&p.session.0, p.id.0), p.request_id)
}

fn queue_send(s: &Served, p: SessionQueueSendParams) -> Result<Accepted, WireError> {
    queued(s.sessions.queue_send(&p.session.0, p.id.0), p.request_id)
}

fn queue_move(s: &Served, p: SessionQueueMoveParams) -> Result<Accepted, WireError> {
    queued(s.sessions.queue_move(&p.session.0, p.id.0, p.before.map(|b| b.0)), p.request_id)
}

fn configure(s: &Served, p: SessionConfigureParams) -> Result<SessionSettings, WireError> {
    let settings = map::settings_in(&p.settings);
    s.sessions.configure(&p.session.0, settings.clone()).map_err(map::error)?;
    Ok(map::settings(&settings))
}

fn choices(s: &Served, p: SessionChoicesParams) -> Result<SessionChoices, WireError> {
    let choices = match (&p.session, &p.workspace) {
        (Some(_), Some(_)) => return Err(both()),
        (Some(session), None) => s.sessions.choices(&session.0).map_err(map::error)?,
        (None, workspace) => {
            let path = workspace.as_ref().map(|id| s.workspaces.path(id)).transpose()?;
            s.sessions.workspace_choices(path.as_deref())
        }
    };
    Ok(map::choices(choices, s.workspaces.as_ref()))
}

fn commands(s: &Served, p: SessionCommandsParams) -> Result<Vec<SlashCommand>, WireError> {
    Ok(s.sessions.commands(&p.session.0).map_err(map::error)?.into_iter().map(map::command).collect())
}

fn usage(s: &Served, p: SessionUsageParams) -> Result<SessionUsage, WireError> {
    s.sessions.usage(&p.session.0).map(map::usage).map_err(map::error)
}

fn memory(s: &Served, p: SessionMemoryParams) -> Result<SessionMemory, WireError> {
    let path = p.workspace.as_ref().map(|id| s.workspaces.path(id)).transpose()?;
    Ok(map::memory(s.sessions.workspace_memory(path.as_deref())))
}

fn forget(s: &Served, p: SessionForgetParams) -> Result<Accepted, WireError> {
    let path = p.workspace.as_ref().map(|id| s.workspaces.path(id)).transpose()?;
    match s.sessions.workspace_forget(path.as_deref(), &p.entry.0).map_err(map::error)? {
        Some(_) => Ok(Accepted { request_id: p.request_id }),
        None => Err(SessionErrorCode::MemoryNotFound.error("the memory holds no such entry")),
    }
}

fn servers(s: &Served, p: SessionServersParams) -> Result<SessionServers, WireError> {
    let listing = match (&p.session, &p.workspace) {
        (Some(_), Some(_)) => return Err(both()),
        (Some(session), None) => s.sessions.servers(&session.0).map_err(map::error)?,
        (None, workspace) => {
            let path = workspace.as_ref().map(|id| s.workspaces.path(id)).transpose()?;
            s.sessions.workspace_servers(path.as_deref())
        }
    };
    Ok(map::servers(listing))
}

fn server_check(s: &Served, p: SessionServerCheckParams) -> Result<ToolServer, WireError> {
    let path = p.workspace.as_ref().map(|id| s.workspaces.path(id)).transpose()?;
    s.sessions.check_server(path.as_deref(), &p.name, Path::new(&p.file)).map(map::server).map_err(|e| {
        let code = match e {
            McpCheckError::Gone { .. } => SessionErrorCode::ServerNotFound,
            McpCheckError::Untrusted { .. } => SessionErrorCode::ServerUntrusted,
        };
        code.error(e.to_string())
    })
}

/// The refusal of a call that names a session and a workspace at once.
fn both() -> WireError {
    WireError::new(ErrorCode::REQUEST_INVALID, "name a session or a workspace, not both")
}

/// The session's snapshot, then each of its events and queue changes, until the client closes the stream.
fn follow(
    s: &Arc<Served>,
    p: SessionFollowParams,
    _: &Uplinks<NoUplink>,
) -> Result<Feed<SessionFollowItem>, WireError> {
    let (snapshot, events) = s.sessions.follow(&p.session.0, None).map_err(map::error)?;
    let (feeder, feed) = Feed::start(map::snapshot(snapshot, s.workspaces.as_ref()));
    std::thread::spawn(move || {
        for item in events {
            if !feeder.send(map::feed(item)) {
                break;
            }
        }
    });
    Ok(feed)
}

fn done(result: Result<(), SessionError>, request_id: RequestId) -> Result<Accepted, WireError> {
    result.map(|()| Accepted { request_id }).map_err(map::error)
}

/// A queue command's outcome: false means the prompt already left the queue.
fn queued(result: Result<bool, SessionError>, request_id: RequestId) -> Result<Accepted, WireError> {
    if result.map_err(map::error)? {
        Ok(Accepted { request_id })
    } else {
        Err(SessionErrorCode::QueueNotFound.error("the prompt is no longer in the queue"))
    }
}

/// Where a page starts and how long it is, from the client's request; the cursor is the place of the first item.
fn window(request: &PageRequest) -> Result<(u32, u32), WireError> {
    let from = match &request.cursor {
        Some(cursor) => cursor
            .0
            .parse::<u32>()
            .map_err(|_| WireError::new(ErrorCode::REQUEST_INVALID, format!("no page starts at {}", cursor.0)))?,
        None => 0,
    };
    Ok((from, request.limit.unwrap_or(PAGE).clamp(1, MAX_PAGE)))
}

/// `items` (at most one more than `limit`, starting at `from`) as a page, with a cursor when there was one more.
fn cut<T>(mut items: Vec<T>, from: u32, limit: u32) -> Page<T> {
    let next = (items.len() > limit as usize).then(|| {
        items.truncate(limit as usize);
        Cursor((from + limit).to_string())
    });
    Page { items, next }
}
