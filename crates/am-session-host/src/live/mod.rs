//! A started session: its events so far, its journal, its subscribers and the controls of its turn thread.
//!
//! Every event goes through [`Live::tell`], which gives it the next seq and the time, appends it to the journal and
//! sends it to every subscriber; every message the model sees goes through [`Live::note`]. The two locks are never
//! held together: `told` guards what clients see, `ctl` the turn thread's controls.

mod bridge;
#[cfg(test)]
mod tests;
pub(crate) mod turns;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::maker::{AuthorMessages, Profile};
use super::map::Ids;
use super::ports::Clock;
use super::sessions::SessionError;
use super::store::{rfc3339, Journal, Lock, Meta, Record, Store};
use super::views::{
    Attached, Entry, Feed, Mode, Queued, SessionNews, SessionNewsKind, SessionNotice, SessionView, Snapshot, Waiting,
};
use am_agent_loop::Inbox;
use am_backend_proto::{Cancel, Message};
use am_session_proto::{
    CallId, Level, QuestionId, SessionEvent, SessionId, SessionInfo, SessionState, Tokens, TurnOutcome, PROTOCOL,
};

pub(crate) use bridge::Bridge;

/// How often a waiting approval or question checks the turn's cancel flag.
pub(crate) const TICK: Duration = Duration::from_millis(50);

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// When a prompt sent during a turn reaches the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Joins the turn in flight.
    Steer,
    /// Waits for it to end, in the session's queue.
    Queue,
}

/// One holder of a session's events.
#[derive(Debug)]
enum Sub {
    /// A protocol client (the TUI): plain events, under its client number.
    Events { client: u64, tx: Sender<SessionEvent> },
    /// A follower: entries with seq and time, and queue changes.
    Feed(Sender<Feed>),
}

impl Sub {
    fn entry(&self, entry: &Entry) -> bool {
        match self {
            Sub::Events { tx, .. } => tx.send(entry.event.clone()).is_ok(),
            Sub::Feed(tx) => tx.send(Feed::Entry(entry.clone())).is_ok(),
        }
    }
}

/// What clients see, guarded together.
#[derive(Debug)]
struct Told {
    meta: Meta,
    state: SessionState,
    waiting: Option<Waiting>,
    log: Vec<Entry>,
    /// None: another process drives the session, or it was stopped.
    journal: Option<Journal>,
    lock: Option<Lock>,
    subs: Vec<Sub>,
    /// A turn runs or is about to.
    busy: bool,
    /// The usage of the turn in flight, as last reported.
    turn: Option<(Tokens, Option<u64>)>,
    /// Tokens the last model request sent.
    context: Option<u64>,
    /// Why the journal could not be written: from then on nothing is written to it.
    unsaved: Option<String>,
}

/// What the turn thread runs: a turn on a prompt, or the last turn again from the history as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Work {
    Prompt(String),
    Resume,
    Compact,
}

/// The turn thread's controls.
#[derive(Default)]
struct Ctl {
    turns: Option<Sender<Work>>,
    thread: Option<JoinHandle<()>>,
    inbox: Option<Inbox>,
    cancel: Cancel,
    approvals: BTreeMap<CallId, (String, Sender<bool>)>,
    questions: BTreeMap<QuestionId, Sender<String>>,
    next_question: u64,
    /// Jobs a call of this session started that still run.
    jobs: BTreeSet<String>,
    /// The session was stopped: a turn that starts now is cancelled at once.
    stopped: bool,
}

/// Who hears about a session's state, waiting and unread changes.
pub(crate) type Notices = Arc<Mutex<Vec<Sender<SessionNotice>>>>;

/// How the session of `meta` stands, for those who hear of changes.
pub(crate) fn notice(meta: &Meta, state: SessionState, waiting: Option<Waiting>) -> SessionNotice {
    let (id, workspace) = (meta.id.clone(), meta.workspace.clone());
    SessionNotice { id, workspace, gone: false, state, waiting, unread: meta.unread() }
}

/// Tells `notice` to all who listen.
pub(crate) fn announce(notices: &Notices, notice: &SessionNotice) {
    lock(notices).retain(|n| n.send(notice.clone()).is_ok());
}

/// A started session.
pub(crate) struct Live {
    pub(crate) id: String,
    pub(crate) workspace: Option<PathBuf>,
    store: Store,
    clock: Arc<dyn Clock>,
    pub(crate) messages: AuthorMessages,
    pub(crate) ids: Arc<Mutex<Ids>>,
    pub(crate) profile: Profile,
    /// What became of the MCP servers its agent started.
    pub(crate) servers: crate::mcp::Runs,
    notices: Notices,
    told: Mutex<Told>,
    ctl: Mutex<Ctl>,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live").field("id", &self.id).finish_non_exhaustive()
    }
}

/// What a session starts from.
pub(crate) struct Start {
    pub(crate) meta: Meta,
    pub(crate) workspace: Option<PathBuf>,
    pub(crate) store: Store,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) entries: Vec<Entry>,
    pub(crate) journal: Option<Journal>,
    pub(crate) lock: Option<Lock>,
    pub(crate) profile: Profile,
    pub(crate) notices: Notices,
}

impl Live {
    /// A session over its journal so far; nothing runs yet.
    pub(crate) fn new(start: Start) -> Live {
        let messages = AuthorMessages::default();
        let mut last_call = 0;
        let mut next_question = 1;
        for e in &start.entries {
            match &e.event {
                SessionEvent::Prompt { text } => messages.push(text),
                SessionEvent::ToolCall { call, .. } | SessionEvent::Approval { call, .. } => {
                    last_call = last_call.max(call.0);
                }
                SessionEvent::Question { id, .. } => next_question = next_question.max(id.0 + 1),
                _ => {}
            }
        }
        let ctl = Ctl { next_question, ..Ctl::default() };
        Live {
            id: start.meta.id.clone(),
            workspace: start.workspace,
            store: start.store,
            clock: start.clock,
            messages,
            ids: Arc::new(Mutex::new(Ids::after(last_call))),
            profile: start.profile,
            servers: crate::mcp::Runs::default(),
            notices: start.notices,
            told: Mutex::new(Told {
                meta: start.meta,
                state: SessionState::Idle,
                waiting: None,
                log: start.entries,
                journal: start.journal,
                lock: start.lock,
                subs: Vec::new(),
                busy: false,
                turn: None,
                context: None,
                unsaved: None,
            }),
            ctl: Mutex::new(ctl),
        }
    }

    /// Now (RFC 3339).
    pub(crate) fn now(&self) -> String {
        rfc3339(self.clock.now_secs())
    }

    /// The session's folder in the store.
    pub(crate) fn folder(&self) -> PathBuf {
        self.store.dir(&self.id)
    }

    /// The seq the next event gets.
    pub(crate) fn next_seq(&self) -> u64 {
        lock(&self.told).log.len() as u64
    }

    /// Whether this process drives the session.
    pub(crate) fn writable(&self) -> bool {
        lock(&self.told).journal.is_some()
    }

    /// Tell `event` to every client; its seq.
    pub(crate) fn tell(&self, event: SessionEvent) -> u64 {
        let mut t = lock(&self.told);
        self.tell_in(&mut t, event)
    }

    fn tell_in(&self, t: &mut Told, event: SessionEvent) -> u64 {
        let seq = t.log.len() as u64;
        let entry = Entry { seq, at: self.now(), event };
        let record = Record::Event { seq, at: entry.at.clone(), event: entry.event.clone() };
        let broke = self.keep(t, Some(&record), false);
        t.subs.retain(|s| s.entry(&entry));
        let mut changed = false;
        match &entry.event {
            SessionEvent::Usage { tokens, cost_micros, .. } => t.turn = Some((*tokens, *cost_micros)),
            SessionEvent::TurnEnd { .. } => {
                if let Some((tokens, cost)) = t.turn.take() {
                    t.meta.usage = t.meta.usage.plus(tokens, cost);
                }
                t.meta.last_end = Some(seq);
                t.meta.updated.clone_from(&entry.at);
                self.save_in(t);
                changed = true;
            }
            SessionEvent::Prompt { .. } => t.meta.updated.clone_from(&entry.at),
            SessionEvent::State { state } => {
                t.state = *state;
                changed = true;
            }
            _ => {}
        }
        t.log.push(entry);
        if changed {
            self.notify(t);
        }
        if broke {
            self.tell_unsaved(t);
        }
        seq
    }

    /// Write `record` (none: nothing) to the journal, made durable with `sync`; true when this write found that the
    /// journal cannot be written.
    fn keep(&self, t: &mut Told, record: Option<&Record>, sync: bool) -> bool {
        if t.unsaved.is_some() {
            return false;
        }
        let Some(j) = t.journal.as_mut() else { return false };
        let written = record.map_or(Ok(()), |r| j.append(r));
        match written.and_then(|()| if sync { j.sync() } else { Ok(()) }) {
            Ok(()) => false,
            Err(e) => {
                tracing::warn!(session = %self.id, "journal write failed: {e}");
                t.unsaved = Some(e.to_string());
                true
            }
        }
    }

    /// Tell clients that the journal cannot be written.
    fn tell_unsaved(&self, t: &mut Told) {
        let text = format!("{UNSAVED} ({})", t.unsaved.clone().unwrap_or_default());
        self.tell_in(t, SessionEvent::Notice { level: Level::Fail, text });
    }

    /// Whether a write to the journal failed: the turn in flight stops, and the session is opened again from what was
    /// saved before it runs another.
    pub(crate) fn unsaved(&self) -> bool {
        lock(&self.told).unsaved.is_some()
    }

    fn notify(&self, t: &Told) {
        announce(&self.notices, &notice(&t.meta, t.state, t.waiting));
    }

    fn save_in(&self, t: &Told) {
        if t.journal.is_some() {
            if let Err(e) = self.store.save(&t.meta) {
                tracing::warn!(session = %self.id, "meta write failed: {e}");
            }
        }
    }

    /// Set the state (and what the session waits for), told when it changes.
    pub(crate) fn set_state(&self, state: SessionState, waiting: Option<Waiting>) {
        let mut t = lock(&self.told);
        let waits = t.waiting != waiting;
        t.waiting = waiting;
        if t.state != state {
            self.tell_in(&mut t, SessionEvent::State { state });
        } else if waits {
            self.notify(&t);
        }
    }

    /// Keep `message` in the journal; `checkpoint` makes everything so far durable (before a tool runs).
    pub(crate) fn note(&self, message: &Message, checkpoint: bool) {
        let mut t = lock(&self.told);
        let after = t.log.len() as u64;
        if self.keep(&mut t, Some(&Record::Message { after, message: message.clone() }), checkpoint) {
            self.tell_unsaved(&mut t);
        }
    }

    /// Keep a compaction in the journal, durable at once: the model's history is now `summary` and the newest `kept`
    /// messages.
    pub(crate) fn compacted(&self, summary: Message, kept: usize) {
        let mut t = lock(&self.told);
        let after = t.log.len() as u64;
        if self.keep(&mut t, Some(&Record::Compacted { after, summary, kept }), true) {
            self.tell_unsaved(&mut t);
        }
    }

    /// Make the journal durable (a turn's end).
    pub(crate) fn sync(&self) {
        let mut t = lock(&self.told);
        if self.keep(&mut t, None, true) {
            self.tell_unsaved(&mut t);
        }
    }

    /// The tokens the last model request sent.
    pub(crate) fn sent(&self, tokens: u64) {
        lock(&self.told).context = Some(tokens);
    }

    /// The session as the list shows it.
    pub(crate) fn view(&self) -> SessionView {
        let t = lock(&self.told);
        view_of(&t.meta, t.state, t.waiting, t.log.last().map(|e| e.at.clone()))
    }

    /// What a client that was away should know of the session: that it waits, or how its last turn ended. None while a
    /// turn runs and before the first.
    pub(crate) fn news(&self) -> Option<SessionNews> {
        let t = lock(&self.told);
        if t.waiting.is_none() && t.busy {
            return None;
        }
        let (at, what) = t.log.iter().rev().find_map(|e| match (&e.event, t.waiting) {
            (SessionEvent::Approval { .. }, Some(Waiting::Approval))
            | (SessionEvent::Question { .. }, Some(Waiting::Question)) => {
                Some((e.at.clone(), SessionNewsKind::Waits(t.waiting?)))
            }
            (SessionEvent::TurnEnd { outcome }, None) => Some((e.at.clone(), SessionNewsKind::Ended(outcome.clone()))),
            _ => None,
        })?;
        Some(news_of(&t.meta, at, what))
    }

    pub(crate) fn meta(&self) -> Meta {
        lock(&self.told).meta.clone()
    }

    /// Change the meta and write it.
    pub(crate) fn update(&self, f: impl FnOnce(&mut Meta)) -> Result<(), SessionError> {
        let mut t = lock(&self.told);
        if t.journal.is_none() {
            return Err(SessionError::ReadOnly(self.id.clone()));
        }
        f(&mut t.meta);
        self.store.save(&t.meta)?;
        self.notify(&t);
        Ok(())
    }

    /// The mode and the tools allowed without asking.
    pub(crate) fn policy(&self) -> (Mode, BTreeSet<String>) {
        let t = lock(&self.told);
        let mode = t.meta.settings.mode.unwrap_or_default();
        let mut allowed = t.meta.allowed.clone();
        if mode == Mode::Auto {
            allowed.extend(self.profile.auto_allow.iter().cloned());
        }
        allowed.retain(|tool| self.may_always(tool));
        (mode, allowed)
    }

    /// Whether `tool` may be allowed for more than the call that asks.
    pub(crate) fn may_always(&self, tool: &str) -> bool {
        !self.profile.ask_each_time.contains(tool)
    }

    /// Put the session away, or take it back into the list; it is not put away while a turn runs.
    pub(crate) fn archive(&self, archived: bool) -> Result<(), SessionError> {
        let mut t = lock(&self.told);
        if t.journal.is_none() {
            return Err(SessionError::ReadOnly(self.id.clone()));
        }
        if archived && t.busy {
            return Err(SessionError::Busy(self.id.clone()));
        }
        t.meta.archived = archived;
        self.store.save(&t.meta)?;
        self.notify(&t);
        Ok(())
    }

    /// The events with a seq of `from` or later.
    pub(crate) fn entries(&self, from: u64) -> Vec<Entry> {
        let t = lock(&self.told);
        t.log.iter().skip(usize::try_from(from).unwrap_or(usize::MAX)).cloned().collect()
    }

    /// Tokens the last request sent.
    pub(crate) fn context(&self) -> Option<u64> {
        lock(&self.told).context
    }

    /// A protocol client's subscription: the handshake and the events so far first.
    pub(crate) fn subscribe(&self, client: u64) -> (SessionInfo, Receiver<SessionEvent>) {
        let mut t = lock(&self.told);
        let info = view_of(&t.meta, t.state, t.waiting, None).info;
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(SessionEvent::Attached { protocol: PROTOCOL, info: info.clone() });
        for e in &t.log {
            let _ = tx.send(e.event.clone());
        }
        t.subs.push(Sub::Events { client, tx });
        (info, rx)
    }

    /// Drop client `client`'s subscriptions; the session runs on.
    pub(crate) fn unsubscribe(&self, client: u64) {
        lock(&self.told).subs.retain(|s| !matches!(s, Sub::Events { client: c, .. } if *c == client));
    }

    /// A follower's subscription: the snapshot from `from` (every event without one), then each entry and queue
    /// change.
    pub(crate) fn follow(&self, from: Option<u64>) -> (Snapshot, Receiver<Feed>) {
        let mut t = lock(&self.told);
        let skip = usize::try_from(from.unwrap_or(0)).unwrap_or(usize::MAX);
        let events = t.log.iter().skip(skip).cloned().collect();
        let view = view_of(&t.meta, t.state, t.waiting, t.log.last().map(|e| e.at.clone()));
        let (tx, rx) = mpsc::channel();
        t.subs.push(Sub::Feed(tx));
        (Snapshot { view, events, queue: t.meta.queue.clone() }, rx)
    }

    /// A session that goes on is no longer archived.
    fn take_back(&self, t: &mut Told) {
        if t.meta.archived {
            t.meta.archived = false;
            self.save_in(t);
            self.notify(t);
        }
    }

    fn queue_changed(&self, t: &mut Told) {
        let queue = t.meta.queue.clone();
        t.subs.retain(|s| match s {
            Sub::Feed(tx) => tx.send(Feed::Queue(queue.clone())).is_ok(),
            Sub::Events { .. } => true,
        });
        self.save_in(t);
    }

    /// Repair a journal that ends inside a turn (the host stopped during it): the turn is told as failed.
    pub(crate) fn repair(&self) {
        let mut t = lock(&self.told);
        if open_turn(t.log.iter().rev().map(|e| &e.event)) {
            self.tell_in(&mut t, SessionEvent::Notice { level: Level::Warn, text: STOPPED.into() });
            self.tell_in(&mut t, SessionEvent::TurnEnd { outcome: cut_short() });
            self.tell_in(&mut t, SessionEvent::State { state: SessionState::Idle });
        }
        t.state = SessionState::Idle;
    }

    /// A prompt from the author: it starts a turn when none runs, else joins the turn or waits in the queue.
    pub(crate) fn prompt(&self, text: &str, when: Delivery, attached: Vec<Attached>) -> Result<(), SessionError> {
        let turns = lock(&self.ctl).turns.clone();
        let inbox = lock(&self.ctl).inbox.clone();
        let mut t = lock(&self.told);
        if t.journal.is_none() {
            return Err(SessionError::ReadOnly(self.id.clone()));
        }
        if t.state == SessionState::Ended {
            return Err(SessionError::Ended(self.id.clone()));
        }
        let full = with_attached(text, &attached);
        if !t.busy {
            let Some(turns) = turns else { return Err(SessionError::Ended(self.id.clone())) };
            t.busy = true;
            self.take_back(&mut t);
            self.tell_in(&mut t, SessionEvent::Prompt { text: text.to_string() });
            self.messages.push(text);
            drop(t);
            if turns.send(Work::Prompt(full)).is_err() {
                lock(&self.told).busy = false;
                return Err(SessionError::Ended(self.id.clone()));
            }
            return Ok(());
        }
        if let (Delivery::Steer, Some(inbox)) = (when, inbox) {
            self.tell_in(&mut t, SessionEvent::Prompt { text: text.to_string() });
            self.messages.push(text);
            inbox.push(full);
        } else {
            let id = t.meta.next_queue.max(1);
            t.meta.next_queue = id + 1;
            t.meta.queue.push(Queued { id, text: text.to_string(), attached });
            self.queue_changed(&mut t);
        }
        Ok(())
    }

    /// What the turn thread runs next once a turn ended: prompts that reached the inbox after its last step, else the
    /// first queued prompt; `None` leaves the session idle.
    pub(crate) fn after_turn(&self) -> Option<Work> {
        let inbox = lock(&self.ctl).inbox.clone();
        // taken under the lock prompt() pushes under, so a prompt sent as the turn ends is either here or starts a turn
        let mut t = lock(&self.told);
        let left = inbox.map_or_else(Vec::new, |i| i.take());
        if !left.is_empty() && t.unsaved.is_none() {
            return Some(Work::Prompt(left.join("\n\n")));
        }
        if !t.meta.queue.is_empty() && t.state != SessionState::Ended && t.unsaved.is_none() {
            let next = t.meta.queue.remove(0);
            self.queue_changed(&mut t);
            self.tell_in(&mut t, SessionEvent::Prompt { text: next.text.clone() });
            self.messages.push(&next.text);
            return Some(Work::Prompt(with_attached(&next.text, &next.attached)));
        }
        t.busy = false;
        if t.state != SessionState::Ended && t.state != SessionState::Idle {
            self.tell_in(&mut t, SessionEvent::State { state: SessionState::Idle });
        }
        None
    }

    /// Change a queued prompt; false when it already left the queue.
    pub(crate) fn queue_edit(&self, id: u32, text: &str) -> Result<bool, SessionError> {
        self.with_queue(|q| match q.iter_mut().find(|p| p.id == id) {
            Some(p) => {
                p.text = text.to_string();
                true
            }
            None => false,
        })
    }

    /// Take a queued prompt out of the queue.
    pub(crate) fn queue_remove(&self, id: u32) -> Result<bool, SessionError> {
        self.with_queue(|q| {
            let before = q.len();
            q.retain(|p| p.id != id);
            q.len() != before
        })
    }

    /// Put a queued prompt before another (at the end without one).
    pub(crate) fn queue_move(&self, id: u32, before: Option<u32>) -> Result<bool, SessionError> {
        self.with_queue(|q| {
            let Some(at) = q.iter().position(|p| p.id == id) else { return false };
            let item = q.remove(at);
            let to = before.and_then(|b| q.iter().position(|p| p.id == b)).unwrap_or(q.len());
            q.insert(to, item);
            true
        })
    }

    /// Send a queued prompt now: it joins the turn in flight (or starts one).
    pub(crate) fn queue_send(&self, id: u32) -> Result<bool, SessionError> {
        let mut taken = None;
        self.with_queue(|q| {
            let at = q.iter().position(|p| p.id == id);
            taken = at.map(|i| q.remove(i));
            taken.is_some()
        })?;
        match taken {
            Some(p) => self.prompt(&p.text, Delivery::Steer, p.attached).map(|()| true),
            None => Ok(false),
        }
    }

    fn with_queue(&self, f: impl FnOnce(&mut Vec<Queued>) -> bool) -> Result<bool, SessionError> {
        let mut t = lock(&self.told);
        if t.journal.is_none() {
            return Err(SessionError::ReadOnly(self.id.clone()));
        }
        let changed = f(&mut t.meta.queue);
        if changed {
            self.queue_changed(&mut t);
        }
        Ok(changed)
    }

    /// Go on from where a failed or cancelled turn left off: the agent runs again on the history as it stands, so
    /// the prompt is not sent twice and no finished tool call runs again.
    pub(crate) fn retry(&self) -> Result<(), SessionError> {
        let turns = lock(&self.ctl).turns.clone();
        let mut t = lock(&self.told);
        if t.journal.is_none() {
            return Err(SessionError::ReadOnly(self.id.clone()));
        }
        if t.busy {
            return Err(SessionError::Busy(self.id.clone()));
        }
        let failed = t.log.iter().rev().find_map(|e| match &e.event {
            SessionEvent::TurnEnd { outcome } => Some(!matches!(outcome, TurnOutcome::Done)),
            _ => None,
        });
        if failed != Some(true) {
            return Err(SessionError::Invalid("the last turn did not fail or stop; nothing to retry".into()));
        }
        let Some(turns) = turns.filter(|_| t.state != SessionState::Ended) else {
            return Err(SessionError::Ended(self.id.clone()));
        };
        t.busy = true;
        self.take_back(&mut t);
        drop(t);
        if turns.send(Work::Resume).is_err() {
            lock(&self.told).busy = false;
            return Err(SessionError::Ended(self.id.clone()));
        }
        Ok(())
    }

    /// Compact the history now, between turns, at the person's word.
    pub(crate) fn compact(&self) -> Result<(), SessionError> {
        let turns = lock(&self.ctl).turns.clone();
        let mut t = lock(&self.told);
        if t.journal.is_none() {
            return Err(SessionError::ReadOnly(self.id.clone()));
        }
        if t.busy {
            return Err(SessionError::Busy(self.id.clone()));
        }
        let Some(turns) = turns.filter(|_| t.state != SessionState::Ended) else {
            return Err(SessionError::Ended(self.id.clone()));
        };
        t.busy = true;
        drop(t);
        if turns.send(Work::Compact).is_err() {
            lock(&self.told).busy = false;
            return Err(SessionError::Ended(self.id.clone()));
        }
        Ok(())
    }

    /// Stop the turn in flight.
    pub(crate) fn cancel(&self) {
        lock(&self.ctl).cancel.cancel();
    }

    /// A new turn's cancel flag, already set when the session was stopped.
    pub(crate) fn new_turn(&self) -> Cancel {
        let cancel = Cancel::new();
        let mut c = lock(&self.ctl);
        if c.stopped {
            cancel.cancel();
        }
        c.cancel = cancel.clone();
        cancel
    }

    /// Answer the approval of `call`; `always` allows its tool for the rest of the session, unless the tool asks each
    /// time. The first answer wins.
    pub(crate) fn approve(&self, call: CallId, allow: bool, always: bool) -> Result<(), SessionError> {
        let waiting = lock(&self.ctl).approvals.remove(&call);
        let Some((tool, answer)) = waiting else { return Ok(()) };
        if allow && always && self.may_always(&tool) {
            self.update(|m| {
                m.allowed.insert(tool);
            })?;
        }
        let _ = answer.send(allow);
        Ok(())
    }

    /// Answer question `id`; the first answer wins.
    pub(crate) fn answer(&self, id: QuestionId, text: &str) {
        let waiting = lock(&self.ctl).questions.remove(&id);
        if let Some(answer) = waiting {
            self.tell(SessionEvent::Answered { id, text: text.to_string() });
            let _ = answer.send(text.to_string());
        }
    }

    /// Ask the author `text` (with `options`, none for a free answer) and wait for the answer; `None` when the turn
    /// is cancelled first.
    pub(crate) fn ask(&self, text: &str, options: Vec<String>, cancel: &Cancel) -> Option<String> {
        let (tx, rx) = mpsc::channel();
        let id = {
            let mut c = lock(&self.ctl);
            let id = QuestionId(c.next_question);
            c.next_question += 1;
            c.questions.insert(id, tx);
            id
        };
        self.tell(SessionEvent::Question { id, text: text.to_string(), options });
        self.set_state(SessionState::Waiting, Some(Waiting::Question));
        let answer = loop {
            match rx.recv_timeout(TICK) {
                Ok(text) => break Some(text),
                Err(RecvTimeoutError::Timeout) if cancel.is_cancelled() => break None,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break None,
            }
        };
        lock(&self.ctl).questions.remove(&id);
        self.set_state(SessionState::Running, None);
        answer
    }

    /// Whether the session is running a turn, waiting, or has a job of its own still running.
    pub(crate) fn busy(&self) -> bool {
        let busy = lock(&self.told).busy;
        busy || !lock(&self.ctl).jobs.is_empty()
    }

    /// A job a call started; it runs until [`Live::job_done`].
    pub(crate) fn job_started(&self, job: &str) {
        lock(&self.ctl).jobs.insert(job.to_string());
    }

    pub(crate) fn job_done(&self, job: &str) {
        lock(&self.ctl).jobs.remove(job);
    }

    /// Stop the session: no more turns, the journal and the lock let go (another start takes them again).
    pub(crate) fn stop(&self) {
        let thread = {
            let mut c = lock(&self.ctl);
            c.stopped = true;
            c.cancel.cancel();
            c.turns = None;
            c.thread.take()
        };
        if let Some(thread) = thread {
            let _ = thread.join();
        }
        let mut t = lock(&self.told);
        t.journal = None;
        t.lock = None;
        t.subs.clear();
        t.state = SessionState::Ended;
    }
}

/// The text of a lost turn's notice.
const STOPPED: &str = "the session host stopped during this turn; its unfinished work is lost";

/// The text of the notice told when the journal cannot be written.
const UNSAVED: &str = "the session's history cannot be saved, so this turn stops and nothing from here on is kept; \
                       the next prompt opens the session again from what was saved";

/// The prompt the model gets: the author's text and the texts sent along.
pub(crate) fn with_attached(text: &str, attached: &[Attached]) -> String {
    let mut out = text.to_string();
    for a in attached {
        let _ = write!(out, "\n\n<attached label=\"{}\">\n{}\n</attached>", a.label, a.text);
    }
    out
}

/// How a turn ended that the host stopped in the middle of.
pub(crate) fn cut_short() -> TurnOutcome {
    TurnOutcome::Failed { reason: "the session host stopped".into() }
}

/// Whether `events`, the newest first, end inside a turn.
pub(crate) fn open_turn<'a>(events: impl Iterator<Item = &'a SessionEvent>) -> bool {
    let mut events = events;
    let last = events.find_map(|event| match event {
        SessionEvent::State { state } => Some(matches!(state, SessionState::Running | SessionState::Waiting)),
        SessionEvent::TurnEnd { .. } => Some(false),
        _ => None,
    });
    last == Some(true)
}

/// The news of the session of `meta`.
pub(crate) fn news_of(meta: &Meta, at: String, what: SessionNewsKind) -> SessionNews {
    let settled = match &what {
        SessionNewsKind::Waits(_) => false,
        SessionNewsKind::Ended(outcome) => *outcome == TurnOutcome::Cancelled || !meta.unread(),
    };
    let (id, title, workspace) = (meta.id.clone(), meta.title.clone(), meta.workspace.clone());
    SessionNews { id, title, workspace, at, settled, what }
}

/// A session as the list shows it, from its meta and live state; `last` is the time of its last event.
pub(crate) fn view_of(meta: &Meta, state: SessionState, waiting: Option<Waiting>, last: Option<String>) -> SessionView {
    let mut info = SessionInfo::new(SessionId(meta.id.clone()), meta.title.clone());
    info.state = state;
    if let Some(model) = &meta.settings.model {
        info = info.with_model(model.clone());
    }
    let updated = last.filter(|l| *l > meta.updated).unwrap_or_else(|| meta.updated.clone());
    SessionView {
        info,
        workspace: meta.workspace.clone(),
        pinned: meta.pinned,
        archived: meta.archived,
        forked: meta.forked.clone(),
        updated,
        waiting,
        settings: meta.settings.clone(),
        usage: meta.usage.clone(),
        unread: meta.unread(),
    }
}
