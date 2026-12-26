//! The approval port answered by the session's clients: the call is told as [`SessionEvent::Approval`] and waits for
//! an answer ([`Live::approve`]) or the turn's cancel.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;

use am_agent_loop::{ApprovalRequest, Approvals, Decision};
use am_backend_proto::Cancel;
use am_session_proto::{SessionEvent, SessionState};

use super::{lock, Live, TICK};
use crate::views::Waiting;

/// The approvals of one session.
pub(crate) struct Bridge {
    pub(crate) live: Arc<Live>,
}

impl Approvals for Bridge {
    fn ask(&self, request: &ApprovalRequest, cancel: &Cancel) -> Decision {
        let call = lock(&self.live.ids).of(&request.call.id);
        let (tx, rx) = mpsc::channel();
        lock(&self.live.ctl).approvals.insert(call, (request.call.name.clone(), tx));
        self.live.tell(SessionEvent::Approval {
            call,
            name: request.call.name.clone(),
            detail: request.summary.clone(),
            reason: None,
            always: self.live.may_always(&request.call.name),
        });
        self.live.set_state(SessionState::Waiting, Some(Waiting::Approval));
        let decision = loop {
            match rx.recv_timeout(TICK) {
                Ok(true) => break Decision::Allow,
                Ok(false) => break Decision::Reject { reason: None },
                Err(RecvTimeoutError::Timeout) if cancel.is_cancelled() => break Decision::Cancelled,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break Decision::Unavailable,
            }
        };
        lock(&self.live.ctl).approvals.remove(&call);
        self.live.set_state(SessionState::Running, None);
        decision
    }
}
