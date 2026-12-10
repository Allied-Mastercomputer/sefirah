//! The sessions as a frontend that speaks the session protocol sees them: one handle per client, so a
//! detach drops only that client's subscriptions.

use std::path::Path;
use std::sync::mpsc;

use am_session_proto::{Attachment, ClientError, SessionClient, SessionId, SessionInfo, SessionInput};

use super::live::Delivery;
use super::sessions::{SessionError, Sessions};

/// One client's hold on the in-app agent's sessions.
#[derive(Debug, Clone)]
pub struct LocalSessions {
    sessions: Sessions,
    client: u64,
}

impl LocalSessions {
    pub(crate) fn new(sessions: Sessions, client: u64) -> LocalSessions {
        LocalSessions { sessions, client }
    }

    /// The session the workspace at `dir` talks in: its latest, or a new one titled `title`.
    ///
    /// # Errors
    /// A new session's folder cannot be written.
    pub fn workspace_session(&self, dir: &Path, title: &str) -> Result<SessionId, SessionError> {
        self.sessions.workspace_session(dir, title).map(SessionId)
    }

    /// The service behind this client.
    #[must_use]
    pub fn sessions(&self) -> &Sessions {
        &self.sessions
    }
}

fn gone(e: &SessionError, id: &SessionId) -> ClientError {
    match e {
        SessionError::NotFound(_) => ClientError::Unknown(id.clone()),
        _ => ClientError::Gone,
    }
}

impl SessionClient for LocalSessions {
    fn list(&self) -> Result<Vec<SessionInfo>, ClientError> {
        let views = self.sessions.list(None, None).map_err(|_| ClientError::Gone)?;
        Ok(views.into_iter().map(|v| v.info).collect())
    }

    fn open(&mut self, title: &str) -> Result<SessionId, ClientError> {
        self.sessions.open(None, title).map(|v| v.info.id).map_err(|_| ClientError::Gone)
    }

    fn attach(&mut self, id: &SessionId) -> Result<Attachment, ClientError> {
        let live = self.sessions.live_of(&id.0).map_err(|e| gone(&e, id))?;
        let (info, events) = live.subscribe(self.client);
        let (input, inputs) = mpsc::channel::<SessionInput>();
        std::thread::spawn(move || {
            for input in inputs {
                let done = match input {
                    SessionInput::Prompt { text } => live.prompt(&text, Delivery::Steer, Vec::new()),
                    SessionInput::Answer { question, text } => {
                        live.answer(question, &text);
                        Ok(())
                    }
                    SessionInput::Approve { call, allow } => live.approve(call, allow, false),
                    SessionInput::Cancel => {
                        live.cancel();
                        Ok(())
                    }
                    _ => Ok(()),
                };
                if let Err(e) = done {
                    tracing::warn!(session = %live.id, "input refused: {e}");
                }
            }
        });
        Ok(Attachment { info, events, input })
    }

    fn detach(&mut self, id: &SessionId) {
        if let Ok(live) = self.sessions.live_of(&id.0) {
            live.unsubscribe(self.client);
        }
    }
}
