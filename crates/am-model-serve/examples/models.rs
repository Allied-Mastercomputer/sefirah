//! Serves the model settings of a small harness kept in a folder, to try the methods and a page on them: `cargo run -p
//! am-model-serve --example models -- <folder> [address]`. The person's file is `config.toml` in the folder and the
//! project's is `project/notes.toml`; nothing outside the folder is written.

use am_backend_proto::{Alias, Driver as _, DriverInfo, Env};
use am_backend_router::Registry;
use am_backend_testkit::FakeDriver;
use am_host_util::FileEdits;
use am_model_api::{ModelAlias, RunnerUse};
use am_model_serve::{Layer, ModelConfig};
use am_remote::{host::Router, Catalog, WireError};
use am_remote_server::{register, Config, Server};
use am_routing::{Section, Step};
use am_session_api::WorkspaceId;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

struct Notes {
    folder: PathBuf,
    defaults: Section,
}

const WORK: [(&str, &str, &str, RunnerUse); 3] = [
    ("strong", "Planning", "Plans and reviews.", RunnerUse::Steps),
    ("main", "Writing", "Drafts and edits.", RunnerUse::Steps),
    ("agent", "Chat", "The conversations with the agent.", RunnerUse::Chat),
];

impl ModelConfig for Notes {
    fn layers(&self, workspace: Option<&WorkspaceId>) -> Result<Vec<Layer>, WireError> {
        let mut layers = vec![
            Layer::fixed("defaults", "Built in", self.defaults.clone(), "Part of the program."),
            Layer::file("user", "This machine", self.folder.join("config.toml")),
        ];
        if workspace.is_some() {
            layers.push(Layer::file("project", "This project", self.folder.join("project/notes.toml")));
        }
        Ok(layers)
    }

    fn aliases(&self) -> Vec<ModelAlias> {
        WORK.map(|(alias, title, about, uses)| ModelAlias {
            alias: alias.into(),
            title: title.into(),
            about: about.into(),
            uses,
            optional: uses == RunnerUse::Chat,
        })
        .to_vec()
    }

    fn steps(&self) -> Vec<Step> {
        WORK.iter()
            .filter_map(|(name, _, _, uses)| {
                let step = Step::new(*name, Alias::new(*name).ok()?);
                Some(if *uses == RunnerUse::Chat { step.chat_through("fake").optional() } else { step })
            })
            .collect()
    }

    fn registry(&self) -> Registry {
        Registry::new().with(FakeDriver::new())
    }

    fn chat_kinds(&self) -> Vec<DriverInfo> {
        vec![FakeDriver::new().info()]
    }

    fn env(&self) -> Env {
        Env::new()
    }

    fn scratch(&self) -> PathBuf {
        self.folder.join("scratch")
    }

    fn edits(&self) -> FileEdits {
        FileEdits::new(self.folder.join("locks"))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let folder = PathBuf::from(args.next().ok_or("name a folder for the settings")?);
    let defaults = serde_json::from_value(json!({
        "runners": { "local": { "kind": "fake", "models": { "strong": "large", "main": "medium", "agent": "medium" } } },
        "profiles": { "default": { "strong": "local", "main": "local", "agent": "local" } }
    }))?;
    let catalog = am_model_api::register(am_system_api::register(Catalog::new()));
    let version = env!("CARGO_PKG_VERSION");
    let config = Config {
        addr: args.next().unwrap_or_else(|| "127.0.0.1:0".into()).parse()?,
        assets: args.next().map(PathBuf::from),
        key_file: folder.join("key"),
        title: "Model settings".into(),
        version: version.into(),
    };
    std::fs::create_dir_all(&folder)?;
    let router = am_model_serve::register(
        register(Router::new(&catalog), "notes", version),
        Arc::new(Notes { folder, defaults }),
    );
    let server = Server::start(config, Arc::new(router), &catalog)?;
    println!("sign the browser in: {}", server.connect_url());
    server.wait()?;
    Ok(())
}
