//! The method over things held in memory.
#![allow(clippy::unwrap_used, reason = "a failed unwrap is the report")]

use am_remote::host::Router;
use am_remote::{Catalog, ErrorCode, WireError};
use am_search_api::SearchKind;
use am_search_serve::{register, Ask, Found, Hit, Names, SearchHost};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use ts_rs::TS;

/// What the notes hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
enum NoteKind {
    /// A page.
    Page,
    /// A question asked of the notes.
    Question,
}

impl SearchKind for NoteKind {
    fn examples() -> [NoteKind; 2] {
        [NoteKind::Page, NoteKind::Question]
    }
}

/// Pages p1 to p60 and one question; the last page is named by its key alone.
#[derive(Default)]
struct Notes {
    asked: Mutex<Vec<Ask<NoteKind>>>,
}

impl SearchHost for Notes {
    type Kind = NoteKind;

    fn search(&self, ask: &Ask<NoteKind>) -> Result<Found<NoteKind>, WireError> {
        self.asked.lock().unwrap().push(ask.clone());
        if ask.workspace.0 != "garden" {
            return Err(WireError::new(ErrorCode::REQUEST_INVALID, "no such workspace"));
        }
        let names = Names::new(&ask.query);
        let pages = (1..=60).map(|n| Hit::new(format!("p{n}"), format!("Tulips, part {n}")));
        // ranked by something of the harness's own: the exact key stands last
        let mut pages: Vec<Hit> = pages.filter(|hit| names.rank([&hit.key, &hit.label]).is_some()).collect();
        if ask.query == "p7" {
            pages = vec![Hit::new("p71", "Roses"), Hit::new("p70", "P7 is not this one"), Hit::new("p7", "Tulips")];
        }
        let asked = Hit { date: Some("2026-12-21".into()), ..Hit::new("Q-1", "When do the tulips go in?") };
        let asked = names.best([asked], ask.limit, |hit| [hit.key.clone(), hit.label.clone()]);
        Ok(vec![(NoteKind::Page, pages), (NoteKind::Question, asked)])
    }
}

fn call(params: Value) -> Result<Value, WireError> {
    call_on(&Arc::new(Notes::default()), params)
}

fn call_on(notes: &Arc<Notes>, params: Value) -> Result<Value, WireError> {
    let catalog = am_search_api::register::<NoteKind, _>(Catalog::new());
    register(Router::new(&catalog), Arc::clone(notes)).call("harness/search/query", params)
}

/// Each group as its kind, how many hits it has and whether there are more.
fn shape(found: &Value) -> Vec<(String, usize, bool)> {
    let groups = found["groups"].as_array().unwrap().iter();
    groups
        .map(|group| {
            let hits = group["hits"].as_array().unwrap().len();
            (group["kind"].as_str().unwrap().to_owned(), hits, group["more"].as_bool().unwrap())
        })
        .collect()
}

#[test]
fn each_kind_has_its_own_limit_and_tells_of_more() {
    let (page, question) = ("page".to_owned(), ("question".to_owned(), 1, false));
    let found = |limit: Value| shape(&call(json!({"workspace": "garden", "query": "tulips", "limit": limit})).unwrap());
    assert_eq!(found(Value::Null), [(page.clone(), 8, true), question.clone()]);
    assert_eq!(found(json!(3)), [(page.clone(), 3, true), question.clone()]);
    assert_eq!(found(json!(0)), [(page.clone(), 1, true), question.clone()]);
    assert_eq!(found(json!(1000)), [(page, 50, true), question]);
}

#[test]
fn a_hit_is_a_unit_a_prompt_can_point_at() {
    let found = call(json!({"workspace": "garden", "query": "q-1"})).unwrap();
    let unit = json!({"kind": "question", "workspace": "garden", "key": "Q-1", "label": "When do the tulips go in?"});
    let hits = json!([{"unit": unit, "date": "2026-12-21"}]);
    assert_eq!(found, json!({"groups": [{"kind": "question", "hits": hits, "more": false}]}));
}

#[test]
fn only_the_kinds_asked_for_come_back() {
    let notes = Arc::new(Notes::default());
    let params = json!({"workspace": "garden", "query": "", "kinds": ["question"]});
    assert_eq!(shape(&call_on(&notes, params).unwrap()), [("question".to_owned(), 1, false)]);
    let asked = notes.asked.lock().unwrap();
    assert!(asked[0].wants(&NoteKind::Question) && !asked[0].wants(&NoteKind::Page));
    let unknown = call(json!({"workspace": "garden", "query": "", "kinds": ["recipe"]})).unwrap_err();
    assert_eq!(unknown.code, ErrorCode::REQUEST_INVALID);
}

#[test]
fn the_exact_key_comes_first_whatever_the_ranking_says() {
    let found = call(json!({"workspace": "garden", "query": " p7 ", "limit": 2})).unwrap();
    let keys: Vec<&str> =
        found["groups"][0]["hits"].as_array().unwrap().iter().map(|h| h["unit"]["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["p7", "p71"]);
    assert_eq!(found["groups"][0]["more"], json!(true));
}

#[test]
fn the_host_gets_a_trimmed_query_and_one_hit_more_than_the_client() {
    let notes = Arc::new(Notes::default());
    call_on(&notes, json!({"workspace": "garden", "query": "  tulips ", "limit": 5})).unwrap();
    call_on(&notes, json!({"workspace": "garden", "query": "   "})).unwrap();
    let asked = notes.asked.lock().unwrap();
    assert_eq!((asked[0].query.as_str(), asked[0].limit), ("tulips", 6));
    assert_eq!((asked[1].query.as_str(), asked[1].limit), ("", 9));
}

#[test]
fn nothing_found_is_no_group_and_an_unknown_workspace_is_refused() {
    assert_eq!(call(json!({"workspace": "garden", "query": "cactus"})).unwrap(), json!({"groups": []}));
    let refused = call(json!({"workspace": "orchard", "query": "tulips"})).unwrap_err();
    assert_eq!(refused.code, ErrorCode::REQUEST_INVALID);
}
