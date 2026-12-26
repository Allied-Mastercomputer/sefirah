//! Serves the documentation page of the shared groups, to read it in a browser: `cargo run -p am-remote-server
//! --example docs`, then open the printed link and go to `/api/docs`. No method but the handshake is served.

use am_remote::{host::Router, Catalog};
use am_remote_server::{register, Config, Server};
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shared = am_session_api::register(am_system_api::register(Catalog::new()));
    let shared = am_settings_api::register(am_project_api::register(am_model_api::register(shared)));
    let shared = am_run_api::register::<am_run_api::Plain, _>(shared);
    let shared = am_changes_api::register::<am_changes_api::PlainChanges, _>(shared);
    let shared = am_search_api::register::<am_search_api::PlainKind, _>(shared);
    let catalog = am_system_api::register_logs::<am_system_api::PlainLog, _>(shared);
    let version = env!("CARGO_PKG_VERSION");
    let config = Config {
        addr: std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:0".into()).parse()?,
        assets: None,
        key_file: std::env::temp_dir().join("am-remote-server-docs-key"),
        title: "The shared groups of a harness".into(),
        version: version.into(),
    };
    let server = Server::start(config, Arc::new(register(Router::new(&catalog), "docs", version)), &catalog)?;
    println!("1. sign the browser in: {}", server.connect_url());
    println!("2. read the documentation: http://{}/api/docs", server.addr());
    server.wait()?;
    Ok(())
}
