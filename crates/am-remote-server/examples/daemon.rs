//! A daemon that serves its own log: `cargo run -p am-remote-server --example daemon`. Start it twice, and the second says
//! that the first one runs; `… --example daemon find` is a client of the machine that looks for it. A line typed into the
//! daemon is noted in its log. Its files are in the state folder of an application named `am-example`; `XDG_STATE_HOME` puts
//! them elsewhere.

use am_daemon::{running, Daemon, DaemonFiles};
use am_host_util::{AppDirs, Env, SystemClock};
use am_remote::{host::Router, Catalog};
use am_remote_server::{register, register_logs, Config, LogHost, LogRefusal, Server};
use am_session_api::WorkspaceId;
use am_system_api::PlainLog;
use std::path::PathBuf;
use std::sync::Arc;

struct Logs(PathBuf);

impl LogHost for Logs {
    type Log = PlainLog;

    fn file(&self, _: &PlainLog, _: Option<&WorkspaceId>) -> Result<PathBuf, LogRefusal> {
        Ok(self.0.clone())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let state = AppDirs::new("am-example", &Env::from_process())?.state;
    if std::env::args().nth(1).as_deref() == Some("find") {
        match running(&state) {
            Some(found) => println!("the daemon (pid {}) answers at {}", found.pid, found.url),
            None => println!("no daemon runs"),
        }
        return Ok(());
    }
    let daemon = Daemon::claim(&state, Arc::new(SystemClock))?;
    let catalog = am_system_api::register_logs::<PlainLog, _>(am_system_api::register(Catalog::new()));
    let version = env!("CARGO_PKG_VERSION");
    let router = register(Router::new(&catalog), "example", version);
    let router = register_logs(router, Arc::new(Logs(DaemonFiles::of(&state).log)));
    let config = Config {
        addr: "127.0.0.1:0".parse()?,
        assets: None,
        key_file: daemon.files().key.clone(),
        title: "A daemon and its log".into(),
        version: version.into(),
    };
    let server = Server::start(config, Arc::new(router), &catalog)?;
    daemon.announce(&format!("http://{}", server.addr()), server.token())?;
    daemon.log().note(&format!("serving on http://{}", server.addr()));
    println!("open: {}", server.connect_url());
    for line in std::io::stdin().lines() {
        daemon.log().note(&line?);
    }
    daemon.log().note("stopped");
    Ok(())
}
