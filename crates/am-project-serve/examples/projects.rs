//! Serves the projects of a small harness, to try the methods and the screens on them: `cargo run -p am-project-serve
//! --example projects -- <folder> [address] [assets]`. A folder with a `notes.toml` is a project; the registry is kept in
//! `state` under the folder. Only the projects opened here get an id, in their `.notes` folder.

use am_host_util::{Marker, Registry};
use am_project_serve::{ProjectHost, ProjectLayer};
use am_remote::{host::Router, Catalog};
use am_remote_server::{register, Config, Server};
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Notes {
    folder: PathBuf,
}

impl ProjectHost for Notes {
    fn registry(&self) -> Registry {
        Registry::open(&self.folder.join("state"), ".notes")
    }

    fn marker(&self) -> Marker<'_> {
        Marker { file: "notes.toml", legacy: &[], state_dir: ".notes" }
    }

    fn layers(&self, folder: &Path) -> Vec<ProjectLayer> {
        vec![
            ProjectLayer { title: "This project".into(), path: folder.join("notes.toml") },
            ProjectLayer { title: "This checkout".into(), path: folder.join(".notes/local.toml") },
        ]
    }

    fn gated(&self) -> Vec<String> {
        vec!["runners.*.executable".into(), "notify.command".into()]
    }

    fn skipped(&self, key: &str) -> String {
        if key.starts_with("runners.") {
            "The runner starts the program on the PATH instead.".into()
        } else {
            "No notification when a run stops.".into()
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let folder = PathBuf::from(args.next().ok_or("name a folder for the registry")?);
    let catalog = am_project_api::register(am_system_api::register(Catalog::new()));
    let version = env!("CARGO_PKG_VERSION");
    let config = Config {
        addr: args.next().unwrap_or_else(|| "127.0.0.1:0".into()).parse()?,
        assets: args.next().map(PathBuf::from),
        key_file: folder.join("key"),
        title: "Projects".into(),
        version: version.into(),
    };
    std::fs::create_dir_all(&folder)?;
    let router = register(Router::new(&catalog), "notes", version);
    let router = am_project_serve::register(router, Arc::new(Notes { folder }));
    let server = Server::start(config, Arc::new(router), &catalog)?;
    println!("sign the browser in: {}", server.connect_url());
    server.wait()?;
    Ok(())
}
