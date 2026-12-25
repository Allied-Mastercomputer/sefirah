//! Stopping a run and making it go on, checked first against what its head says.

#![allow(clippy::needless_pass_by_value, reason = "every handler has the shape the router calls: params by value")]

use crate::{invalid, read, Resume, RunHost};
use am_remote::WireError;
use am_run_api::{RunCancelParams, RunCap, RunErrorCode, RunHead, RunLimit, RunResumeParams, RunStatus, RunWaitKind};
use std::collections::BTreeSet;

pub(crate) fn cancel<H: RunHost>(host: &H, p: RunCancelParams) -> Result<RunHead, WireError> {
    let head = read(host, &p.workspace, &p.run)?.entry.head;
    if !head.can_cancel {
        return Err(refusal(&head, "be stopped"));
    }
    host.cancel(&p.workspace, &p.run)
}

pub(crate) fn resume<H: RunHost>(host: &H, p: RunResumeParams) -> Result<RunHead, WireError> {
    let view = read(host, &p.workspace, &p.run)?;
    let head = &view.entry.head;
    if !head.can_resume {
        if matches!(head.status, RunStatus::Running | RunStatus::Queued) {
            return Err(RunErrorCode::Busy.error(format!("run {} works already", head.id.0)));
        }
        return Err(refusal(head, "go on"));
    }
    let way = match p.way {
        Some(way) if view.ways.iter().any(|known| known.id == way) => Some(way),
        Some(way) => {
            let known: Vec<&str> = view.ways.iter().map(|w| w.id.as_str()).collect();
            return Err(invalid(format!("run {} has no way {way} to go on ({})", head.id.0, known.join(", "))));
        }
        None => view.ways.first().map(|first| first.id.clone()),
    };
    check(&view.limits, &p.caps)?;
    host.resume(&p.workspace, &p.run, &Resume { way, caps: p.caps })
}

/// Why a run whose head says it cannot, cannot `what`.
fn refusal(head: &RunHead, what: &str) -> WireError {
    let id = &head.id.0;
    if head.waits_for.as_ref().is_some_and(|wait| wait.kind == RunWaitKind::Answer) {
        return RunErrorCode::Waiting.error(format!("run {id} waits for your answer: answer or reject its question"));
    }
    if head.status.ended() {
        return RunErrorCode::Over.error(format!("run {id} is over and cannot {what}"));
    }
    RunErrorCode::Refused.error(format!("run {id} cannot {what} now"))
}

/// Whether every one of `caps` raises a limit of the run above what is used of it.
fn check(limits: &[RunLimit], caps: &[RunCap]) -> Result<(), WireError> {
    let mut seen = BTreeSet::new();
    for RunCap { limit: id, cap } in caps {
        let Some(limit) = limits.iter().find(|limit| limit.id == *id) else {
            return Err(invalid(format!("the run has no limit {id}")));
        };
        if !seen.insert(id) {
            return Err(invalid(format!("the limit {id} is named twice")));
        }
        if !limit.raisable {
            return Err(RunErrorCode::Refused
                .error(format!("the limit {id} cannot be raised for one run; change the setting that holds it")));
        }
        if let Some(used) = limit.used.filter(|used| cap <= used) {
            return Err(RunErrorCode::Refused.error(format!("{used} is used already: the limit {id} has to be higher")));
        }
    }
    Ok(())
}
