//! The process group of a local server. It is killed while its leader, the server, has exited but is not yet
//! reaped, so its id still belongs to it and to no other process or group.

use std::sync::{Arc, Mutex, PoisonError};

/// The ids of the process groups to kill at the end: each one's leader is not yet reaped, so the id names that
/// group and no other.
pub(crate) type Groups = Arc<Mutex<Vec<u32>>>;

/// Kill every group of `groups` and forget them; no leader is reaped meanwhile, as a reap first takes its group out.
pub(crate) fn kill_all(groups: &Groups) {
    let mut held = groups.lock().unwrap_or_else(PoisonError::into_inner);
    for group in held.drain(..) {
        kill(group);
    }
}

/// Kill the process group `group`; one that is gone already is no matter.
fn kill(group: u32) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(group) {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = group;
}

/// Take `group` out of `groups`; when `exited` (its leader has exited and is not reaped), kill what is left of it
/// first, the programs the server started.
fn release(groups: &Groups, group: u32, exited: bool) {
    let mut held = groups.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(at) = held.iter().position(|g| *g == group) {
        held.swap_remove(at);
        if exited {
            kill(group);
        }
    }
}

#[cfg(unix)]
pub(crate) use watch::Watched;

/// The wrapper that keeps a server's group in `Groups` until its leader is reaped.
#[cfg(unix)]
mod watch {
    use std::{future::Future, io::Result, pin::Pin, process::ExitStatus, sync::Arc};

    use process_wrap::tokio::{ChildWrapper, CommandWrap, CommandWrapper};

    use super::{release, Groups, PoisonError};

    /// Puts a server's process group in `Groups` when it starts; set after `ProcessGroup::leader`.
    #[derive(Debug)]
    pub(crate) struct Watched(pub(crate) Groups);

    impl CommandWrapper for Watched {
        fn wrap_child(&mut self, inner: Box<dyn ChildWrapper>, _core: &CommandWrap) -> Result<Box<dyn ChildWrapper>> {
            if let Some(id) = inner.id() {
                self.0.lock().unwrap_or_else(PoisonError::into_inner).push(id);
            }
            Ok(Box::new(Leader { inner, groups: Arc::clone(&self.0) }))
        }
    }

    /// A server that leads its process group: before it is reaped, its group leaves `Groups`, killed if it exited.
    #[derive(Debug)]
    struct Leader {
        inner: Box<dyn ChildWrapper>,
        groups: Groups,
    }

    impl ChildWrapper for Leader {
        fn inner(&self) -> &dyn ChildWrapper {
            self.inner.as_ref()
        }

        fn inner_mut(&mut self) -> &mut dyn ChildWrapper {
            self.inner.as_mut()
        }

        fn into_inner(self: Box<Self>) -> Box<dyn ChildWrapper> {
            self.inner
        }

        fn wait(&mut self) -> Pin<Box<dyn Future<Output = Result<ExitStatus>> + Send + '_>> {
            Box::pin(async move {
                let Some(pid) = self.inner.id() else {
                    return self.inner.wait().await;
                };
                if let Some(exited) = exited(pid).await {
                    release(&self.groups, pid, exited);
                    return self.inner.wait().await;
                }
                let status = self.inner.wait().await;
                release(&self.groups, pid, false);
                status
            })
        }

        fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
            if let Some(pid) = self.inner.id() {
                match has_exited(pid) {
                    Some(false) => return Ok(None),
                    Some(true) => release(&self.groups, pid, true),
                    None => {
                        let status = self.inner.try_wait()?;
                        if status.is_some() {
                            release(&self.groups, pid, false);
                        }
                        return Ok(status);
                    }
                }
            }
            self.inner.try_wait()
        }
    }

    /// Wait until child `pid` has exited, leaving it unreaped: `Some(true)` once it has, `Some(false)` when it is
    /// no child to wait for, `None` where the system cannot wait so.
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    async fn exited(pid: u32) -> Option<bool> {
        use nix::sys::wait::{waitid, Id, WaitPidFlag};
        let pid = nix::unistd::Pid::from_raw(i32::try_from(pid).ok()?);
        let waited = tokio::task::spawn_blocking(move || loop {
            match waitid(Id::Pid(pid), WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT) {
                Err(nix::errno::Errno::EINTR) => {}
                other => break other.is_ok(),
            }
        });
        Some(waited.await.unwrap_or(false))
    }

    /// Where the system cannot wait without reaping, nothing is known before the reap.
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd")))]
    async fn exited(_pid: u32) -> Option<bool> {
        None
    }

    /// Whether child `pid` has exited, leaving it unreaped: `Some(false)` while it runs, `None` where the system
    /// cannot tell so or it is no child.
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    fn has_exited(pid: u32) -> Option<bool> {
        use nix::sys::wait::{waitid, Id, WaitPidFlag, WaitStatus};
        let pid = nix::unistd::Pid::from_raw(i32::try_from(pid).ok()?);
        match waitid(Id::Pid(pid), WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT | WaitPidFlag::WNOHANG) {
            Ok(WaitStatus::StillAlive) => Some(false),
            Ok(_) => Some(true),
            Err(_) => None,
        }
    }

    /// Where the system cannot wait without reaping, nothing is known before the reap.
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd")))]
    fn has_exited(_pid: u32) -> Option<bool> {
        None
    }
}
