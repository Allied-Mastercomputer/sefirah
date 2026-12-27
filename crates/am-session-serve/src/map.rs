//! The session host's views as the session contract's types, and its errors as wire errors.

use crate::Workspaces;
use am_remote::{ErrorCode, Seq, Timestamp, WireError};
use am_session_api::{
    Attachment, ContextMeter, Delivery, Effort, MemoryEntry, MemoryId, Mode, ModelChoice, QueueId, QueuedPrompt,
    ServerTool, SessionChoices, SessionEntry, SessionErrorCode, SessionFollowItem, SessionMemory, SessionOrigin,
    SessionRow, SessionServers, SessionSettings, SessionUsage, SlashCommand, Stamped, ToolServer, ToolServerKind,
    ToolServerState, TurnUsage, UnreadableServers, UsageTotals, Waiting, WorkRef, WorkspaceId,
};
use am_session_host::views::{
    Choices, Command, Effort as HostEffort, Entry, Feed, Mode as HostMode, Queued, SessionView, Settings, Snapshot,
    Totals, UsageView, Waiting as HostWaiting,
};
use am_session_host::{
    Delivery as HostDelivery, McpKind, McpServer, McpServers, McpState, MemoryEntry as HostMemory, SessionError,
};
use am_session_proto::SessionId;

/// A session host error as the wire's: `session/not-found`, `session/busy` (also for a session another process
/// drives or one with no agent, with the reason in the message), `request/invalid` and `internal`.
#[must_use]
#[allow(clippy::needless_pass_by_value, reason = "it is the `map_err` of every session call")]
pub fn error(error: SessionError) -> WireError {
    let message = error.to_string();
    match error {
        SessionError::NotFound(_) => SessionErrorCode::SessionNotFound.error(message),
        SessionError::Busy(_) | SessionError::ReadOnly(_) | SessionError::Ended(_) => {
            SessionErrorCode::SessionBusy.error(message)
        }
        SessionError::Invalid(_) => WireError::new(ErrorCode::REQUEST_INVALID, message),
        _ => WireError::new(ErrorCode::INTERNAL, message),
    }
}

pub(crate) fn row(view: SessionView, workspaces: &dyn Workspaces) -> SessionRow {
    SessionRow {
        info: view.info,
        workspace: view.workspace.as_deref().map(|w| workspaces.id(w)),
        pinned: view.pinned,
        archived: view.archived,
        forked: view.forked.map(|(session, at)| SessionOrigin { session: SessionId(session), at: Seq(at) }),
        updated: view.updated,
        waiting: view.waiting.map(waiting),
        unread: view.unread,
        settings: settings(&view.settings),
        usage: totals(&view.usage),
    }
}

pub(crate) fn entry(entry: Entry) -> SessionEntry {
    SessionEntry { seq: Seq(entry.seq), at: Timestamp(entry.at), event: entry.event }
}

pub(crate) fn snapshot(snapshot: Snapshot, workspaces: &dyn Workspaces) -> SessionFollowItem {
    SessionFollowItem::Snapshot {
        row: row(snapshot.view, workspaces),
        events: snapshot.events.into_iter().map(|e| Stamped { at: Timestamp(e.at), event: e.event }).collect(),
        queue: snapshot.queue.into_iter().map(queued).collect(),
    }
}

pub(crate) fn feed(item: Feed) -> SessionFollowItem {
    match item {
        Feed::Entry(e) => SessionFollowItem::Event { at: Timestamp(e.at), event: e.event },
        Feed::Queue(items) => SessionFollowItem::Queue { items: items.into_iter().map(queued).collect() },
    }
}

/// A queued prompt; each attached text that came from a unit points at it again.
fn queued(item: Queued) -> QueuedPrompt {
    let attachments = item
        .attached
        .into_iter()
        .filter_map(|a| {
            a.source.map(|s| Attachment::Unit {
                unit: WorkRef { kind: s.kind, workspace: WorkspaceId(s.workspace), key: s.key, label: a.label },
            })
        })
        .collect();
    QueuedPrompt { id: QueueId(item.id), text: item.text, attachments }
}

pub(crate) const fn delivery(when: Delivery) -> HostDelivery {
    match when {
        Delivery::Steer => HostDelivery::Steer,
        Delivery::Queue => HostDelivery::Queue,
    }
}

/// What a session waits for, as the contract names it.
#[must_use]
pub const fn waiting(w: HostWaiting) -> Waiting {
    match w {
        HostWaiting::Approval => Waiting::Approval,
        HostWaiting::Question => Waiting::Question,
    }
}

const fn effort(e: HostEffort) -> Effort {
    match e {
        HostEffort::Low => Effort::Low,
        HostEffort::Medium => Effort::Medium,
        HostEffort::High => Effort::High,
    }
}

const fn effort_in(e: Effort) -> HostEffort {
    match e {
        Effort::Low => HostEffort::Low,
        Effort::Medium => HostEffort::Medium,
        Effort::High => HostEffort::High,
    }
}

const fn mode(m: HostMode) -> Mode {
    match m {
        HostMode::Ask => Mode::Ask,
        HostMode::Plan => Mode::Plan,
        HostMode::Auto => Mode::Auto,
    }
}

const fn mode_in(m: Mode) -> HostMode {
    match m {
        Mode::Ask => HostMode::Ask,
        Mode::Plan => HostMode::Plan,
        Mode::Auto => HostMode::Auto,
    }
}

pub(crate) fn settings(s: &Settings) -> SessionSettings {
    SessionSettings { model: s.model.clone(), effort: s.effort.map(effort), mode: s.mode.map(mode) }
}

pub(crate) fn settings_in(s: &SessionSettings) -> Settings {
    Settings { model: s.model.clone(), effort: s.effort.map(effort_in), mode: s.mode.map(mode_in) }
}

fn totals(t: &Totals) -> UsageTotals {
    UsageTotals { tokens: t.tokens, cost_micros: t.cost_micros }
}

pub(crate) fn choices(c: Choices, workspaces: &dyn Workspaces) -> SessionChoices {
    let models = c
        .models
        .into_iter()
        .map(|name| {
            let (backend, summary) = workspaces.model(&name);
            ModelChoice { name, backend, summary }
        })
        .collect();
    SessionChoices {
        models,
        efforts: c.efforts.into_iter().map(effort).collect(),
        modes: c.modes.into_iter().map(mode).collect(),
        defaults: settings(&c.defaults),
    }
}

#[allow(clippy::needless_pass_by_value, reason = "it maps the host's command list item by item")]
pub(crate) fn command(c: Command) -> SlashCommand {
    SlashCommand { name: c.name, summary: c.about, args: None }
}

/// What the agent remembers; none for a host that keeps no memory there.
pub(crate) fn memory(entries: Option<Vec<HostMemory>>) -> SessionMemory {
    let kept = entries.is_some();
    let entries = entries.unwrap_or_default().into_iter().map(|e| MemoryEntry {
        id: MemoryId(e.id),
        text: e.text,
        at: e.at.map(Timestamp),
        session: e.session.map(SessionId),
    });
    SessionMemory { kept, entries: entries.collect() }
}

pub(crate) fn servers(listing: McpServers) -> SessionServers {
    SessionServers {
        servers: listing.entries.into_iter().map(server).collect(),
        unreadable: listing
            .unreadable
            .into_iter()
            .map(|u| UnreadableServers { file: u.file.display().to_string(), error: u.error })
            .collect(),
    }
}

/// A tool server as a screen shows it; what it is started with stays on the host.
pub(crate) fn server(entry: McpServer) -> ToolServer {
    ToolServer {
        name: entry.name,
        file: entry.file.display().to_string(),
        kind: entry.kind.map(|kind| match kind {
            McpKind::Stdio => ToolServerKind::Stdio,
            McpKind::Http => ToolServerKind::Http,
        }),
        target: entry.target,
        state: match entry.state {
            McpState::Off => ToolServerState::Off,
            McpState::Untrusted => ToolServerState::Untrusted,
            McpState::Invalid { error } => ToolServerState::Invalid { error },
            McpState::Idle => ToolServerState::Idle,
            McpState::Starting => ToolServerState::Starting,
            McpState::Ready => ToolServerState::Ready,
            McpState::Failed { error } => ToolServerState::Failed { error },
        },
        tools: entry
            .tools
            .into_iter()
            .map(|t| ServerTool { name: t.name, summary: t.summary, read_only: t.read_only })
            .collect(),
    }
}

pub(crate) fn usage(u: UsageView) -> SessionUsage {
    let context = match (u.context_used, u.context_window) {
        (Some(used), Some(limit)) => Some(ContextMeter { used, limit }),
        _ => None,
    };
    SessionUsage {
        turns: u
            .turns
            .into_iter()
            .map(|t| TurnUsage { seq: Seq(t.seq), model: t.model, tokens: t.tokens, cost_micros: t.cost_micros })
            .collect(),
        total: totals(&u.totals),
        context,
        compacted: u.compacted,
    }
}
