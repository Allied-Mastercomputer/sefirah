//! Serves the search of a small harness, to try the method and a dialog over it: `cargo run -p am-search-serve --example
//! search -- <folder> [address] [assets] [pages]`. The workspace `garden` holds a few named pages, as many numbered ones as
//! `pages` says, and two questions with a day. The folder holds the server's key.

use am_remote::{host::Router, Catalog, ErrorCode, WireError};
use am_remote_server::{register, Config, Server};
use am_search_api::SearchKind;
use am_search_serve::{Ask, Found, Hit, Names, SearchHost};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use ts_rs::TS;

/// What the notes hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
enum NoteKind {
    /// A page of the notebook; its key is its file.
    Page,
    /// A question asked of the notes; its key is its number.
    Question,
}

impl SearchKind for NoteKind {
    fn examples() -> [NoteKind; 2] {
        [NoteKind::Page, NoteKind::Question]
    }
}

struct Notes {
    pages: Vec<Hit>,
    questions: Vec<Hit>,
}

impl Notes {
    fn new(numbered: usize) -> Notes {
        let page = |key: &str, label: &str, place: &str| Hit { place: Some(place.into()), ..Hit::new(key, label) };
        let named = [
            page("beds/tulips.md", "Tulips", "beds"),
            page("store/bulbs.md", "Bulbs of tulips", "store"),
            page("night/market.md", "灰市夜 · Đêm chợ tro", "night"),
        ];
        let rest = (1..=numbered).map(|n| page(&format!("rows/{n}.md"), &format!("Row {n} of the south bed"), "rows"));
        let asked = |key: &str, label: &str, day: &str| Hit { date: Some(day.into()), ..Hit::new(key, label) };
        Notes {
            pages: named.into_iter().chain(rest).collect(),
            questions: vec![
                asked("Q-2", "When do the tulips go in?", "2026-12-21"),
                asked("Q-1", "Who waters the south bed?", "2026-12-18"),
            ],
        }
    }
}

impl SearchHost for Notes {
    type Kind = NoteKind;

    fn search(&self, ask: &Ask<NoteKind>) -> Result<Found<NoteKind>, WireError> {
        if ask.workspace.0 != "garden" {
            return Err(WireError::new(
                ErrorCode::REQUEST_INVALID,
                format!("there is no workspace {}", ask.workspace.0),
            ));
        }
        let names = Names::new(&ask.query);
        let find = |rows: &[Hit]| -> Vec<Hit> {
            let best = names.best(rows, ask.limit, |hit| [hit.key.as_str(), hit.label.as_str()]);
            best.into_iter().cloned().collect()
        };
        let kinds = [(NoteKind::Page, &self.pages), (NoteKind::Question, &self.questions)];
        Ok(kinds.into_iter().filter(|(kind, _)| ask.wants(kind)).map(|(kind, rows)| (kind, find(rows))).collect())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let folder = PathBuf::from(args.next().ok_or("name a folder for the server's key")?);
    let catalog = am_search_api::register::<NoteKind, _>(am_system_api::register(Catalog::new()));
    let version = env!("CARGO_PKG_VERSION");
    let config = Config {
        addr: args.next().unwrap_or_else(|| "127.0.0.1:0".into()).parse()?,
        assets: args.next().filter(|folder| !folder.is_empty()).map(PathBuf::from),
        key_file: folder.join("key"),
        title: "Search".into(),
        version: version.into(),
    };
    let numbered = args.next().map_or(Ok(0), |pages| pages.parse())?;
    std::fs::create_dir_all(&folder)?;
    let router = register(Router::new(&catalog), "notes", version);
    let router = am_search_serve::register(router, Arc::new(Notes::new(numbered)));
    let server = Server::start(config, Arc::new(router), &catalog)?;
    println!("sign the browser in: {}", server.connect_url());
    server.wait()?;
    Ok(())
}
