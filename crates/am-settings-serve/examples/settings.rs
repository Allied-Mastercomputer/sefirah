//! Serves the settings of a small harness kept in a folder, to try the methods and the screens on them: `cargo run -p
//! am-settings-serve --example settings -- <folder> [address] [assets]`. The person's file is `config.toml` in the folder
//! and the project's is `project/notes.toml`; nothing outside the folder is written.

use am_host_util::FileEdits;
use am_remote::{host::Router, Catalog, WireError};
use am_remote_server::{register, Config, Server};
use am_session_api::WorkspaceId;
use am_settings_api::{SettingCounts, SettingShape};
use am_settings_serve::{choice, declared, Group, Layer, Setting, SettingsHost};
use std::path::PathBuf;
use std::sync::Arc;

struct Notes {
    folder: PathBuf,
}

impl SettingsHost for Notes {
    fn layers(&self, workspace: Option<&WorkspaceId>) -> Result<Vec<Layer>, WireError> {
        let mut layers = vec![
            Layer::built_in("defaults", "Defaults", "Part of the program"),
            Layer::file("user", "This machine", self.folder.join("config.toml")),
        ];
        if workspace.is_some() {
            layers.push(Layer::file("project", "Project", self.folder.join("project/notes.toml")));
        }
        Ok(layers)
    }

    fn groups(&self, workspace: Option<&WorkspaceId>) -> Vec<Group> {
        let cost = SettingShape::Number { min: Some(0.0), max: None, unit: Some("USD".into()) };
        let tries = SettingShape::Whole { min: Some(0), max: Some(9), unit: Some("times".into()) };
        let when = SettingShape::OneOf { choices: vec![choice("ask", "Ask me"), choice("fail", "Fail the run")] };
        let search = |key: &str, title: &str, about: &str| {
            Setting::new(key, title, about, SettingShape::Text)
                .without("search by words only")
                .counts(SettingCounts::Restart)
                .block("search")
        };
        let runs = vec![
            Setting::new("runs.max_cost_usd", "Most a run may cost", "At or over it the run stops.", cost)
                .without("no limit"),
            Setting::new("runs.retries", "Tries", "How often a failed step is tried again.", tries),
            Setting::new("runs.on_failure", "When tries run out", "What the run does then.", when),
            Setting::new("notify.command", "Notify command", "Runs when a run ends.", SettingShape::Text)
                .without("no notification")
                .starts_program(),
        ];
        let mut notes = vec![
            Setting::new("notes.links", "Link notes", "Suggest links between notes.", SettingShape::Flag)
                .counts(SettingCounts::Now),
            Setting::new("notes.skip", "Skip", "Folders that are never read.", SettingShape::List),
            search("search.url", "Search server", "The server that finds notes by meaning."),
            search("search.model", "Search model", "The model that server uses."),
        ];
        if workspace.is_some() {
            let kinds = vec![choice("merge", "Merge two notes"), choice("remove", "Remove a note")];
            let shape = SettingShape::SomeOf { choices: kinds };
            let ask = Setting::new("notes.ask_first", "Ask me first", "These changes wait for your answer.", shape);
            notes.insert(0, ask.only_in(&["project"]).counts(SettingCounts::Now));
        }
        let group = |id: &str, title: &str, about: &str, settings| Group {
            id: id.into(),
            title: title.into(),
            about: about.into(),
            settings,
        };
        vec![
            group("runs", "Runs", "How far a run goes by itself.", runs),
            group("notes", "Notes", "How notes are kept and found.", notes),
        ]
    }

    fn defaults(&self, _: Option<&WorkspaceId>) -> toml::Table {
        toml::toml! {
            runs = { retries = 2, on_failure = "ask" }
            notes = { links = true, skip = [], ask_first = ["remove"] }
        }
    }

    fn problems(&self, workspace: Option<&WorkspaceId>, replaced: Option<(&Layer, &str)>) -> Vec<String> {
        let layers = self.layers(workspace).unwrap_or_default();
        let check = |layer: &Layer| {
            let text = match replaced {
                Some((changed, text)) if changed.id == layer.id => text.to_owned(),
                _ => std::fs::read_to_string(layer.path.as_ref()?).unwrap_or_default(),
            };
            let table: toml::Table = text.parse().ok()?;
            let parts = table.get("search").and_then(toml::Value::as_table).map_or(0, toml::Table::len);
            (parts == 1).then(|| format!("the {} layer: [search] needs both url and model", layer.id))
        };
        layers.iter().filter_map(check).collect()
    }

    fn edits(&self) -> FileEdits {
        FileEdits::new(self.folder.join("locks"))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let folder = PathBuf::from(args.next().ok_or("name a folder for the settings")?);
    let catalog = am_settings_api::register(am_system_api::register(Catalog::new()));
    let version = env!("CARGO_PKG_VERSION");
    let config = Config {
        addr: args.next().unwrap_or_else(|| "127.0.0.1:0".into()).parse()?,
        assets: args.next().map(PathBuf::from),
        key_file: folder.join("key"),
        title: "Settings".into(),
        version: version.into(),
    };
    std::fs::create_dir_all(folder.join("project"))?;
    let notes = Notes { folder };
    let wrong = declared(&notes, Some(&WorkspaceId("project".into())));
    if !wrong.is_empty() {
        return Err(wrong.join("; ").into());
    }
    let router = am_settings_serve::register(register(Router::new(&catalog), "notes", version), Arc::new(notes));
    let server = Server::start(config, Arc::new(router), &catalog)?;
    println!("sign the browser in: {}", server.connect_url());
    server.wait()?;
    Ok(())
}
