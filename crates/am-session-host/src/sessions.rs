//! The sessions service: the engine API every frontend reaches the in-app agent through. It owns the sessions folder
//! and the started sessions; a cold session is listed from its meta and started (its journal read, its agent
//! restored) on first use.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use am_session_proto::{CallId, QuestionId, SessionEvent, SessionState, TurnOutcome};
use am_session_tools::LocalTools;

use super::context::MemoryEntry;
use super::digest::hex64;
use super::files::FilesHook;
use super::live::{
    announce, cut_short, lock, news_of, notice, open_turn, turns, view_of, Delivery, Live, Notices, Start,
};
use super::maker::{AgentMaker, Profile};
use super::ports::{CallHook, Ports};
use super::store::{self, rfc3339, Journal, Meta, Record, Store, StoreError};
use super::views::{
    Attached, Choices, Command, Effort, Entry, Feed, Mode, SessionNews, SessionNewsKind, SessionNotice, SessionView,
    Settings, Snapshot, TurnUsage, UsageView,
};

/// Why a session command failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SessionError {
    #[error("no session {0}")]
    NotFound(String),
    #[error("session {0} is running a turn or a job; wait for it or cancel it")]
    Busy(String),
    #[error("session {0} is driven by another process; it can be read here, not changed")]
    ReadOnly(String),
    #[error("session {0} has no agent (see its last notice)")]
    Ended(String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// The built-in commands a session's composer offers: name and what it does.
pub(crate) const COMMANDS: &[(&str, &str)] = &[
    ("new", "Start a new session in the same workspace"),
    ("fork", "Copy this session up to here into a new one"),
    ("retry", "Go on from where a failed or stopped turn left off"),
    ("cancel", "Stop the turn in flight"),
    ("compact", "Sum up the earlier conversation so that the model has room again"),
    ("model", "Pick the model and thinking effort"),
    ("mode", "Ask before writes, plan only, or write the allowed tools on its own"),
];

struct Shared {
    root: PathBuf,
    store: Store,
    maker: Arc<dyn AgentMaker>,
    ports: Ports,
    /// Serves the tools to programs that run turns; started by the first such turn.
    tools: LocalTools,
    live: Mutex<BTreeMap<String, Arc<Live>>>,
    notices: Notices,
    clients: AtomicU64,
    ids: AtomicU64,
}

impl Drop for Shared {
    /// The last handle gone: every started session stops, so its lock is free for the next host.
    fn drop(&mut self) {
        for live in lock(&self.live).values() {
            live.stop();
        }
    }
}

/// The in-app agent's sessions.
#[derive(Clone)]
pub struct Sessions {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Sessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sessions").field("root", &self.shared.root).finish_non_exhaustive()
    }
}

impl Sessions {
    /// The sessions kept in `store`, over workspaces under `root` (a workspace is kept relative to it), their agents
    /// from `maker`, the harness's `ports` for the rest.
    #[must_use]
    pub fn new(root: &Path, store: Store, maker: Arc<dyn AgentMaker>, ports: Ports) -> Sessions {
        Sessions {
            shared: Arc::new(Shared {
                root: root.to_path_buf(),
                store,
                maker,
                ports,
                tools: LocalTools::new(),
                live: Mutex::new(BTreeMap::new()),
                notices: Arc::default(),
                clients: AtomicU64::new(1),
                ids: AtomicU64::new(0),
            }),
        }
    }

    fn now(&self) -> String {
        rfc3339(self.shared.ports.clock.now_secs())
    }

    /// A new session id: the time, then a few hex digits that keep ids made in the same second apart.
    fn new_id(&self) -> String {
        let now = self.now();
        let digits: String = now.chars().filter(char::is_ascii_digit).collect();
        let n = self.shared.ids.fetch_add(1, Ordering::Relaxed);
        let seed = format!("{now}-{}-{n}-{:?}", std::process::id(), std::time::Instant::now());
        format!("s-{digits}-{}", &hex64(seed.as_bytes())[..6])
    }

    /// The workspace folder kept as `name` (relative to the root, or absolute).
    fn workspace_dir(&self, name: Option<&str>) -> Option<PathBuf> {
        name.map(|n| self.shared.root.join(n))
    }

    /// How a workspace folder is kept: relative to the root when inside it.
    fn workspace_name(&self, dir: &Path) -> String {
        dir.strip_prefix(&self.shared.root).unwrap_or(dir).display().to_string()
    }

    /// The hooks run around a call that may write: the host's file watch, then the harness's.
    fn hooks(&self) -> Vec<Arc<dyn CallHook>> {
        let ports = &self.shared.ports;
        let files: Arc<dyn CallHook> =
            Arc::new(FilesHook { diff: Arc::clone(&ports.diff), watched: Arc::clone(&ports.watched) });
        std::iter::once(files).chain(ports.hooks.iter().cloned()).collect()
    }

    /// The started session `id`, starting it when cold.
    fn live(&self, id: &str) -> Result<Arc<Live>, SessionError> {
        let mut map = lock(&self.shared.live);
        if let Some(live) = map.get(id) {
            return Ok(Arc::clone(live));
        }
        if !self.shared.store.exists(id) {
            return Err(SessionError::NotFound(id.to_string()));
        }
        let live = self.start(id)?;
        map.insert(id.to_string(), Arc::clone(&live));
        Ok(live)
    }

    fn start(&self, id: &str) -> Result<Arc<Live>, SessionError> {
        let store = &self.shared.store;
        let meta = store.meta(id)?;
        let lock = store.lock(id)?;
        let writable = lock.is_some();
        let path = store.journal_path(id);
        let loaded = store::load(&path, writable)?;
        let journal = if writable { Some(Journal::open(&path)?) } else { None };
        let workspace = self.workspace_dir(meta.workspace.as_deref());
        let profile = self.shared.maker.profile(workspace.as_deref());
        let messages = loaded.messages();
        let live = Arc::new(Live::new(Start {
            meta,
            workspace,
            store: store.clone(),
            clock: Arc::clone(&self.shared.ports.clock),
            entries: loaded.entries(),
            journal,
            lock,
            profile,
            notices: Arc::clone(&self.shared.notices),
        }));
        if writable {
            live.repair();
            let tools = self.shared.tools.clone();
            let shop = turns::Workshop { maker: Arc::clone(&self.shared.maker), hooks: self.hooks(), tools };
            turns::spawn(&live, shop, messages);
        }
        Ok(live)
    }

    /// The sessions that are not archived, pinned first, then the latest changed; narrowed to those whose title or
    /// prompts hold `query`, or to one workspace's. Cold sessions are read from their files, not started.
    ///
    /// # Errors
    /// None today; reserved for a store that can fail as a whole.
    pub fn list(&self, query: Option<&str>, workspace: Option<&Path>) -> Result<Vec<SessionView>, SessionError> {
        Ok(self.listed(query, workspace, false))
    }

    /// The archived sessions, in the order of [`Sessions::list`] and narrowed the same way.
    ///
    /// # Errors
    /// None today; reserved for a store that can fail as a whole.
    pub fn archived(&self, query: Option<&str>, workspace: Option<&Path>) -> Result<Vec<SessionView>, SessionError> {
        Ok(self.listed(query, workspace, true))
    }

    fn listed(&self, query: Option<&str>, workspace: Option<&Path>, archived: bool) -> Vec<SessionView> {
        let workspace = workspace.map(|w| self.workspace_name(w));
        let live = lock(&self.shared.live).clone();
        let mut out: Vec<SessionView> = self
            .shared
            .store
            .metas()
            .into_iter()
            .filter(|m| m.archived == archived)
            .filter(|m| workspace.is_none() || m.workspace == workspace)
            .filter(|m| query.is_none_or(|q| self.matches(m, q)))
            .map(|m| match live.get(&m.id) {
                Some(l) => l.view(),
                None => view_of(&m, SessionState::Idle, None, None),
            })
            .collect();
        out.sort_by(|a, b| b.pinned.cmp(&a.pinned).then_with(|| b.updated.cmp(&a.updated)));
        out
    }

    fn matches(&self, meta: &Meta, query: &str) -> bool {
        let q = query.to_lowercase();
        if meta.title.to_lowercase().contains(&q) {
            return true;
        }
        let Ok(loaded) = store::load(&self.shared.store.journal_path(&meta.id), false) else { return false };
        loaded.records.iter().any(|r| match r {
            Record::Event { event: SessionEvent::Prompt { text }, .. } => text.to_lowercase().contains(&q),
            _ => false,
        })
    }

    /// What a client that was away should know: each session that waits for the person now, and each whose last turn
    /// ended at `since` (RFC 3339, UTC) or later; without `since`, those that wait alone. A turn the host stopped in the
    /// middle of counts as ended with its last event. Archived sessions are left out, and none is started or changed.
    #[must_use]
    pub fn news(&self, since: Option<&str>) -> Vec<SessionNews> {
        let live = lock(&self.shared.live).clone();
        let recent = |at: &str| since.is_some_and(|since| moment(at) >= moment(since));
        self.shared
            .store
            .metas()
            .iter()
            .filter(|m| !m.archived)
            .filter_map(|m| match live.get(&m.id) {
                Some(l) => l.news(),
                None => self.shared.store.written(&m.id).filter(|at| recent(at)).and_then(|_| self.cold_news(m)),
            })
            .filter(|news| matches!(news.what, SessionNewsKind::Waits(_)) || recent(&news.at))
            .collect()
    }

    /// The news of a session no one here has started, from its journal.
    fn cold_news(&self, meta: &Meta) -> Option<SessionNews> {
        let store = &self.shared.store;
        let entries = store::load(&store.journal_path(&meta.id), false)
            .inspect_err(|e| tracing::warn!(session = %meta.id, "no news of it: {e}"))
            .ok()?
            .entries();
        if open_turn(entries.iter().rev().map(|e| &e.event)) {
            // with the lock held, another process runs the turn
            store.lock(&meta.id).ok()??;
            let news = news_of(meta, entries.last()?.at.clone(), SessionNewsKind::Ended(cut_short()));
            return Some(SessionNews { settled: false, ..news });
        }
        entries.into_iter().rev().find_map(|e| match e.event {
            SessionEvent::TurnEnd { outcome } => Some(news_of(meta, e.at, SessionNewsKind::Ended(outcome))),
            _ => None,
        })
    }

    /// One session as the list shows it.
    ///
    /// # Errors
    /// No such session.
    pub fn get(&self, id: &str) -> Result<SessionView, SessionError> {
        if let Some(live) = lock(&self.shared.live).get(id) {
            return Ok(live.view());
        }
        let meta = self.shared.store.meta(id).map_err(|_| SessionError::NotFound(id.to_string()))?;
        Ok(view_of(&meta, SessionState::Idle, None, None))
    }

    /// A new idle session over the workspace at `workspace` (none: no workspace).
    ///
    /// # Errors
    /// Its folder cannot be written.
    pub fn open(&self, workspace: Option<&Path>, title: &str) -> Result<SessionView, SessionError> {
        self.open_with(workspace, title, Settings::default())
    }

    /// A new idle session whose first turn runs with `settings`.
    ///
    /// # Errors
    /// A model the workspace does not offer, or its folder cannot be written.
    pub fn open_with(
        &self,
        workspace: Option<&Path>,
        title: &str,
        settings: Settings,
    ) -> Result<SessionView, SessionError> {
        if settings.model.is_some() {
            offered(&self.shared.maker.profile(workspace), &settings)?;
        }
        let mut meta = Meta::new(&self.new_id(), title, workspace.map(|w| self.workspace_name(w)), &self.now());
        meta.settings = settings;
        self.shared.store.create(&meta)?;
        self.announce(&meta, false);
        Ok(view_of(&meta, SessionState::Idle, None, None))
    }

    /// Tells those who hear of changes about a session that is idle, or `gone`.
    fn announce(&self, meta: &Meta, gone: bool) {
        let notice = SessionNotice { gone, ..notice(meta, SessionState::Idle, None) };
        announce(&self.shared.notices, &notice);
    }

    /// The latest session over the workspace at `workspace` that is not archived, or a new one titled `title`.
    ///
    /// # Errors
    /// A new session's folder cannot be written.
    pub fn workspace_session(&self, workspace: &Path, title: &str) -> Result<String, SessionError> {
        let name = self.workspace_name(workspace);
        let latest = self
            .shared
            .store
            .metas()
            .into_iter()
            .filter(|m| !m.archived && m.workspace.as_deref() == Some(&name))
            .max_by(|a, b| a.updated.cmp(&b.updated).then_with(|| a.id.cmp(&b.id)));
        match latest {
            Some(m) => Ok(m.id),
            None => Ok(self.open(Some(workspace), title)?.info.id.0),
        }
    }

    fn change(&self, id: &str, f: impl FnOnce(&mut Meta)) -> Result<(), SessionError> {
        self.live(id)?.update(f)
    }

    /// A new title.
    ///
    /// # Errors
    /// No such session, or another process drives it.
    pub fn rename(&self, id: &str, title: &str) -> Result<(), SessionError> {
        self.change(id, |m| m.title = title.to_string())
    }

    /// Keep the session at the top of the list, or stop keeping it there.
    ///
    /// # Errors
    /// No such session, or another process drives it.
    pub fn pin(&self, id: &str, pinned: bool) -> Result<(), SessionError> {
        self.change(id, |m| m.pinned = pinned)
    }

    /// Put the session away, or take it back into the list; the next prompt takes it back too.
    ///
    /// # Errors
    /// No such session, another process drives it, or a turn runs.
    pub fn archive(&self, id: &str, archived: bool) -> Result<(), SessionError> {
        self.live(id)?.archive(archived)
    }

    /// Mark the session read up to its last turn, or unread.
    ///
    /// # Errors
    /// No such session, or another process drives it.
    pub fn mark(&self, id: &str, unread: bool) -> Result<(), SessionError> {
        self.change(id, |m| {
            m.read = if unread { m.last_end.and_then(|e| e.checked_sub(1)) } else { m.last_end };
        })
    }

    /// The settings the next turns run with, replacing the current ones whole.
    ///
    /// # Errors
    /// No such session, another process drives it, or a model it may not pick.
    pub fn configure(&self, id: &str, settings: Settings) -> Result<(), SessionError> {
        let live = self.live(id)?;
        offered(&live.profile, &settings)?;
        live.update(|m| m.settings = settings)
    }

    /// What the session may pick.
    ///
    /// # Errors
    /// No such session.
    pub fn choices(&self, id: &str) -> Result<Choices, SessionError> {
        let meta = self.shared.store.meta(id).map_err(|_| SessionError::NotFound(id.to_string()))?;
        Ok(self.workspace_choices(self.workspace_dir(meta.workspace.as_deref()).as_deref()))
    }

    /// What a session over the workspace at `workspace` (none: no workspace) may pick, before it is there.
    #[must_use]
    pub fn workspace_choices(&self, workspace: Option<&Path>) -> Choices {
        let profile = self.shared.maker.profile(workspace);
        let defaults =
            Settings { model: profile.models.first().cloned(), effort: profile.effort, mode: Some(Mode::default()) };
        Choices { models: profile.models, efforts: Effort::ALL.to_vec(), modes: Mode::ALL.to_vec(), defaults }
    }

    /// The commands the composer offers in session `id`: the built-in ones, then the skills of its workspace the
    /// person may load with `/name` (a built-in command wins a name).
    ///
    /// # Errors
    /// No such session.
    pub fn commands(&self, id: &str) -> Result<Vec<Command>, SessionError> {
        let profile = self.profile_of(id)?;
        let mut out: Vec<Command> = COMMANDS
            .iter()
            .map(|(name, about)| Command { name: (*name).to_string(), about: (*about).to_string() })
            .collect();
        for skill in crate::skills::discover(&profile.skills) {
            if skill.user && !COMMANDS.iter().any(|(name, _)| *name == skill.name) {
                out.push(Command { name: skill.name, about: skill.description });
            }
        }
        Ok(out)
    }

    /// The person's memory as session `id`'s workspace keeps it, oldest first; empty when it keeps none.
    ///
    /// # Errors
    /// No such session.
    pub fn memory(&self, id: &str) -> Result<Option<Vec<MemoryEntry>>, SessionError> {
        Ok(self.profile_of(id)?.memory.map(|f| crate::context::entries(&f)))
    }

    /// The person's memory as `workspace` keeps it (none: sessions without a workspace), with no session open: its
    /// entries, oldest first; `None` when the workspace keeps no memory.
    #[must_use]
    pub fn workspace_memory(&self, workspace: Option<&Path>) -> Option<Vec<MemoryEntry>> {
        self.shared.maker.profile(workspace).memory.map(|f| crate::context::entries(&f))
    }

    /// Delete the entry `entry` (its id) of the person's memory as session `id`'s workspace keeps it; the entry, or
    /// `None` when there is no such entry or no memory is kept.
    ///
    /// # Errors
    /// No such session, or the memory cannot be written.
    pub fn forget(&self, id: &str, entry: &str) -> Result<Option<MemoryEntry>, SessionError> {
        forget_in(self.profile_of(id)?.memory, entry)
    }

    /// Delete the entry `entry` (its id) of the person's memory as `workspace` keeps it, with no session open; the
    /// entry, or `None` when there is no such entry or no memory is kept.
    ///
    /// # Errors
    /// The memory cannot be written.
    pub fn workspace_forget(&self, workspace: Option<&Path>, entry: &str) -> Result<Option<MemoryEntry>, SessionError> {
        forget_in(self.shared.maker.profile(workspace).memory, entry)
    }

    /// The MCP servers of session `id`'s workspace, with what the session's agent made of those it started (`Idle`
    /// before its first turn); none is started here.
    ///
    /// # Errors
    /// No such session.
    pub fn servers(&self, id: &str) -> Result<am_session_mcp::Listing, SessionError> {
        let profile = self.profile_of(id)?;
        let live = lock(&self.shared.live).get(id).cloned();
        Ok(crate::mcp::listing(&profile, live.as_ref().map(|l| &l.servers)))
    }

    /// The MCP servers a new session of `workspace` would have (none: sessions without a workspace); none is started.
    #[must_use]
    pub fn workspace_servers(&self, workspace: Option<&Path>) -> am_session_mcp::Listing {
        crate::mcp::listing(&self.shared.maker.profile(workspace), None)
    }

    /// Try the MCP server `name` of `file` as `workspace` names it: start it, list its tools, stop it. No session is
    /// touched; one that is off or invalid is not started.
    ///
    /// # Errors
    /// No such server, or its file belongs to a project the person does not trust.
    pub fn check_server(
        &self,
        workspace: Option<&Path>,
        name: &str,
        file: &Path,
    ) -> Result<am_session_mcp::Entry, am_session_mcp::CheckError> {
        let profile = self.shared.maker.profile(workspace);
        let env = &profile.mcp_env;
        am_session_mcp::check(&profile.mcp, &|n| env.get(n).map(str::to_string), env, name, file)
    }

    /// The profile of session `id`'s workspace.
    fn profile_of(&self, id: &str) -> Result<Profile, SessionError> {
        let meta = self.shared.store.meta(id).map_err(|_| SessionError::NotFound(id.to_string()))?;
        Ok(self.shared.maker.profile(self.workspace_dir(meta.workspace.as_deref()).as_deref()))
    }

    /// Remove the session and its history; a running turn is cancelled first.
    ///
    /// # Errors
    /// No such session, another process drives it, or its folder cannot be removed.
    pub fn delete(&self, id: &str) -> Result<(), SessionError> {
        let live = self.live(id)?;
        if !live.writable() {
            return Err(SessionError::ReadOnly(id.to_string()));
        }
        live.stop();
        lock(&self.shared.live).remove(id);
        self.shared.store.delete(id)?;
        self.announce(&live.meta(), true);
        Ok(())
    }

    /// The session's events from `from` on (every event without one), then each new one and each queue change.
    ///
    /// # Errors
    /// No such session, or its journal cannot be read.
    pub fn follow(&self, id: &str, from: Option<u64>) -> Result<(Snapshot, Receiver<Feed>), SessionError> {
        Ok(self.live(id)?.follow(from))
    }

    /// At most `limit` events from seq `from`, oldest first. A cold session is read from its journal.
    ///
    /// # Errors
    /// No such session, or its journal cannot be read.
    pub fn history(&self, id: &str, from: u64, limit: usize) -> Result<Vec<Entry>, SessionError> {
        let live = lock(&self.shared.live).get(id).cloned();
        let entries = if let Some(live) = live {
            live.entries(from)
        } else {
            if !self.shared.store.exists(id) {
                return Err(SessionError::NotFound(id.to_string()));
            }
            let loaded = store::load(&self.shared.store.journal_path(id), false)?;
            loaded.entries().into_iter().skip(usize::try_from(from).unwrap_or(usize::MAX)).collect()
        };
        Ok(entries.into_iter().take(limit).collect())
    }

    /// A prompt; a `request` id already seen does nothing. It starts a turn when idle, else joins the turn in flight
    /// (`Steer`) or waits for it (`Queue`).
    ///
    /// # Errors
    /// No such session, another process drives it, or it has no agent.
    pub fn prompt(
        &self,
        id: &str,
        request: &str,
        text: &str,
        when: Delivery,
        attached: Vec<Attached>,
    ) -> Result<(), SessionError> {
        let live = self.ready(id)?;
        if !Self::first(&live, request)? {
            return Ok(());
        }
        live.prompt(text, when, attached)
    }

    /// Go on from where a failed or cancelled turn left off; a `request` id already seen does nothing.
    ///
    /// # Errors
    /// No such session, it is busy, or the last turn did not fail.
    pub fn retry(&self, id: &str, request: &str) -> Result<(), SessionError> {
        let live = self.ready(id)?;
        if !Self::first(&live, request)? {
            return Ok(());
        }
        live.retry()
    }

    /// Compact the history of the idle session `id` now; a `request` id already seen does nothing.
    ///
    /// # Errors
    /// No such session, it is busy or it has ended.
    pub fn compact(&self, id: &str, request: &str) -> Result<(), SessionError> {
        let live = self.ready(id)?;
        if !Self::first(&live, request)? {
            return Ok(());
        }
        live.compact()
    }

    /// The started session `id` to run a turn in: opened again from its journal when a write to that failed and
    /// nothing runs, so what was not saved is gone from it too.
    fn ready(&self, id: &str) -> Result<Arc<Live>, SessionError> {
        let live = self.live(id)?;
        if !live.unsaved() || live.busy() {
            return Ok(live);
        }
        live.stop();
        lock(&self.shared.live).remove(id);
        self.live(id)
    }

    fn first(live: &Live, request: &str) -> Result<bool, SessionError> {
        let mut first = false;
        live.update(|m| first = m.first_request(request))?;
        Ok(first)
    }

    /// Answer a question the agent asked.
    ///
    /// # Errors
    /// No such session.
    pub fn answer(&self, id: &str, question: QuestionId, text: &str) -> Result<(), SessionError> {
        self.live(id)?.answer(question, text);
        Ok(())
    }

    /// Allow or deny a call that waits; `always` allows its tool for the rest of the session, unless the harness has the
    /// tool ask each time.
    ///
    /// # Errors
    /// No such session, or another process drives it.
    pub fn approve(&self, id: &str, call: CallId, allow: bool, always: bool) -> Result<(), SessionError> {
        self.live(id)?.approve(call, allow, always)
    }

    /// Stop the turn in flight.
    ///
    /// # Errors
    /// No such session.
    pub fn cancel(&self, id: &str) -> Result<(), SessionError> {
        self.live(id)?.cancel();
        Ok(())
    }

    /// New text for a queued prompt; false when it already left the queue.
    ///
    /// # Errors
    /// No such session, or another process drives it.
    pub fn queue_edit(&self, id: &str, item: u32, text: &str) -> Result<bool, SessionError> {
        self.live(id)?.queue_edit(item, text)
    }

    /// Take a queued prompt out.
    ///
    /// # Errors
    /// No such session, or another process drives it.
    pub fn queue_remove(&self, id: &str, item: u32) -> Result<bool, SessionError> {
        self.live(id)?.queue_remove(item)
    }

    /// Send a queued prompt now, into the turn in flight.
    ///
    /// # Errors
    /// No such session, or another process drives it.
    pub fn queue_send(&self, id: &str, item: u32) -> Result<bool, SessionError> {
        self.ready(id)?.queue_send(item)
    }

    /// Move a queued prompt before another (to the end without one).
    ///
    /// # Errors
    /// No such session, or another process drives it.
    pub fn queue_move(&self, id: &str, item: u32, before: Option<u32>) -> Result<bool, SessionError> {
        self.live(id)?.queue_move(item, before)
    }

    /// Tokens and cost per turn and in total, and how full the context is.
    ///
    /// # Errors
    /// No such session, or its journal cannot be read.
    pub fn usage(&self, id: &str) -> Result<UsageView, SessionError> {
        let live = self.live(id)?;
        let mut turns = Vec::new();
        let mut last = None;
        let mut compacted = 0;
        for e in live.entries(0) {
            match e.event {
                SessionEvent::Compacted { .. } => compacted += 1,
                SessionEvent::Usage { model, tokens, cost_micros } => last = Some((model, tokens, cost_micros)),
                SessionEvent::TurnEnd { .. } => {
                    if let Some((model, tokens, cost_micros)) = last.take() {
                        turns.push(TurnUsage { seq: e.seq, model, tokens, cost_micros });
                    }
                }
                _ => {}
            }
        }
        Ok(UsageView {
            turns,
            totals: live.meta().usage,
            context_used: live.context(),
            context_window: live.profile.context_window,
            compacted,
        })
    }

    /// The session changes the change feed reports, from now on.
    #[must_use]
    pub fn notices(&self) -> Receiver<SessionNotice> {
        let (tx, rx) = mpsc::channel();
        lock(&self.shared.notices).push(tx);
        rx
    }

    /// A new session holding `id`'s events up to and including `at` (all without one) and the model's history up to
    /// there; a turn cut short is closed as cancelled. The original stays as it is.
    ///
    /// # Errors
    /// No such session, no event `at`, or the new folder cannot be written.
    pub fn fork(&self, id: &str, at: Option<u64>, title: &str) -> Result<SessionView, SessionError> {
        let source = self.shared.store.meta(id).map_err(|_| SessionError::NotFound(id.to_string()))?;
        let records = store::load(&self.shared.store.journal_path(id), false)?.records;
        let records = self.cut_at(&records, at)?;
        let mut meta = Meta::new(&self.new_id(), title, source.workspace.clone(), &self.now());
        meta.settings = source.settings;
        meta.allowed = source.allowed;
        meta.forked = Some((id.to_string(), last_seq(&records).unwrap_or(0)));
        meta.last_end = records.iter().rev().find_map(|r| match r {
            Record::Event { seq, event: SessionEvent::TurnEnd { .. }, .. } => Some(*seq),
            _ => None,
        });
        meta.read = meta.last_end;
        self.shared.store.create(&meta)?;
        store::rewrite(&self.shared.store.journal_path(&meta.id), &records)?;
        let (from, to) = (self.shared.store.dir(id), self.shared.store.dir(&meta.id));
        crate::results::copy_all(&from, &to).map_err(|e| StoreError::io(&to, e))?;
        self.announce(&meta, false);
        Ok(view_of(&meta, SessionState::Idle, None, None))
    }

    /// The records of a cut at `at` (the whole journal without one), with a cut turn closed as cancelled.
    fn cut_at(&self, records: &[Record], at: Option<u64>) -> Result<Vec<Record>, SessionError> {
        let last = last_seq(records);
        let at = match (at, last) {
            (Some(at), Some(last)) if at <= last => at,
            (None, Some(last)) => last,
            (None, None) => return Ok(Vec::new()),
            (Some(at), _) => return Err(SessionError::Invalid(format!("the session has no event {at}"))),
        };
        let mut kept = store::cut(records, at);
        let events = kept.iter().rev().filter_map(|r| match r {
            Record::Event { event, .. } => Some(event),
            _ => None,
        });
        if open_turn(events) {
            let now = self.now();
            for event in [
                SessionEvent::TurnEnd { outcome: TurnOutcome::Cancelled },
                SessionEvent::State { state: SessionState::Idle },
            ] {
                let seq = last_seq(&kept).map_or(0, |s| s + 1);
                kept.push(Record::Event { seq, at: now.clone(), event });
            }
        }
        Ok(kept)
    }

    /// Drop the session's events after `at`, the model's history after it, and the file changes its tools made after
    /// it. The session must be idle with no job of its own running.
    ///
    /// # Errors
    /// No such session, another process drives it, it is busy, or no event `at`.
    pub fn revert(&self, id: &str, at: u64) -> Result<(), SessionError> {
        let live = self.live(id)?;
        if !live.writable() {
            return Err(SessionError::ReadOnly(id.to_string()));
        }
        if live.busy() {
            return Err(SessionError::Busy(id.to_string()));
        }
        let path = self.shared.store.journal_path(id);
        let records = store::load(&path, false)?.records;
        let kept = self.cut_at(&records, Some(at))?;
        live.stop();
        lock(&self.shared.live).remove(id);
        let workspace = self.workspace_dir(self.shared.store.meta(id)?.workspace.as_deref());
        let restored = super::files::restore_after(&self.shared.store.dir(id), workspace.as_deref(), at);
        store::rewrite(&path, &kept)?;
        let mut meta = self.shared.store.meta(id)?;
        meta.last_end = kept.iter().rev().find_map(|r| match r {
            Record::Event { seq, event: SessionEvent::TurnEnd { .. }, .. } => Some(*seq),
            _ => None,
        });
        meta.read = meta.read.min(meta.last_end);
        meta.queue.clear();
        meta.native = None;
        meta.updated = self.now();
        self.shared.store.save(&meta)?;
        self.announce(&meta, false);
        let live = self.live(id)?;
        if !restored.is_empty() {
            let text = format!("reverted the files the session changed after it: {}", restored.join(", "));
            live.tell(SessionEvent::Notice { level: am_session_proto::Level::Info, text });
        }
        Ok(())
    }

    /// A client of these sessions in the session protocol (the TUI's), with its own subscriptions.
    #[must_use]
    pub fn client(&self) -> super::LocalSessions {
        super::LocalSessions::new(self.clone(), self.shared.clients.fetch_add(1, Ordering::Relaxed))
    }

    pub(crate) fn live_of(&self, id: &str) -> Result<Arc<Live>, SessionError> {
        self.live(id)
    }
}

/// Whether a session with `profile` may run with `settings`.
/// Delete entry `entry` of the memory file `file` (none: no memory kept).
fn forget_in(file: Option<PathBuf>, entry: &str) -> Result<Option<MemoryEntry>, SessionError> {
    let Some(file) = file else { return Ok(None) };
    crate::context::remove(&file, entry).map_err(|e| SessionError::Store(StoreError::io(&file, e)))
}

fn offered(profile: &Profile, settings: &Settings) -> Result<(), SessionError> {
    match &settings.model {
        Some(model) if !profile.models.is_empty() && !profile.models.contains(model) => {
            Err(SessionError::Invalid(format!("model {model} is not one this workspace offers")))
        }
        _ => Ok(()),
    }
}

/// A moment to the second, so that one written with fractions compares with one without.
fn moment(at: &str) -> &str {
    at.get(..19).unwrap_or(at)
}

fn last_seq(records: &[Record]) -> Option<u64> {
    records.iter().rev().find_map(|r| match r {
        Record::Event { seq, .. } => Some(*seq),
        Record::Message { .. } | Record::Compacted { .. } => None,
    })
}
