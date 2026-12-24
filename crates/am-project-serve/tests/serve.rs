//! The methods over a small harness whose projects and registry are in a folder of the test's own.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a failed unwrap is the report")]

use am_host_util::{Marker, ProjectId, Registry};
use am_project_serve::{register, ProjectHost, ProjectLayer};
use am_remote::{host::Router, Catalog, WireError};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const PROGRAM: &str = "[runners.local]\nexecutable = \"./tool\"\nmodel = \"m\"\n";

struct Notes {
    folder: PathBuf,
    changes: AtomicUsize,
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
        format!("{key} is not used.")
    }

    fn outside(&self, folder: &Path) -> Vec<String> {
        vec![format!("{} reads ../shared", folder.file_name().unwrap().to_string_lossy())]
    }

    fn now(&self) -> i64 {
        1_766_567_520
    }

    fn changed(&self, _: &ProjectId) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }
}

struct Host {
    /// How many commands were sent: each needs a request id of its own, or the router answers it as a retry.
    sent: AtomicUsize,
    notes: Arc<Notes>,
    router: Router,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.notes.folder);
    }
}

fn host(name: &str) -> Host {
    let folder = std::env::temp_dir().join(format!("am-project-serve-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let notes = Arc::new(Notes { folder: folder.canonicalize().unwrap(), changes: AtomicUsize::new(0) });
    let router = Router::new(&am_project_api::register(Catalog::new())).strict();
    let router = register(router, Arc::clone(&notes) as Arc<dyn ProjectHost>);
    Host { sent: AtomicUsize::new(0), notes, router }
}

impl Host {
    /// A folder with a project file that says `settings`.
    fn project(&self, name: &str, settings: &str) -> PathBuf {
        let folder = self.notes.folder.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("notes.toml"), settings).unwrap();
        folder
    }

    /// A copy of a project with everything in it.
    fn copy(&self, from: &Path, name: &str) -> PathBuf {
        let folder = self.project(name, &std::fs::read_to_string(from.join("notes.toml")).unwrap());
        std::fs::create_dir_all(folder.join(".notes")).unwrap();
        std::fs::copy(from.join(".notes/id"), folder.join(".notes/id")).unwrap();
        folder
    }

    fn query(&self, method: &str, args: Value) -> Result<Value, WireError> {
        self.router.call(&format!("harness/project/{method}"), args)
    }

    fn command(&self, method: &str, mut args: Value) -> Result<Value, WireError> {
        args["request_id"] = json!(format!("r-{}", self.sent.fetch_add(1, Ordering::Relaxed)));
        self.query(method, args)
    }

    fn open(&self, folder: &Path) -> Value {
        self.command("open", json!({ "path": folder })).unwrap()
    }

    /// Opens a folder that is a project and gives its id.
    fn opened(&self, folder: &Path) -> Value {
        self.open(folder)["project"]["id"].clone()
    }

    fn review(&self, project: &Value) -> Value {
        self.query("trust-review", json!({ "project": project })).unwrap()
    }

    fn trust(&self, project: &Value, revision: &Value) -> Result<Value, WireError> {
        self.command("trust", json!({ "project": project, "revision": revision }))
    }

    fn list(&self) -> Vec<Value> {
        self.query("list", json!({})).unwrap()["items"].as_array().unwrap().clone()
    }

    fn trusts(&self, folder: &Path) -> bool {
        self.notes.registry().trusted(folder)
    }
}

/// The code of a refusal.
fn code(answer: Result<Value, WireError>) -> String {
    let Err(e) = answer else { panic!("it was not refused") };
    e.code.as_str().to_owned()
}

#[test]
fn opening_notes_a_project_and_never_trusts_it() {
    let host = host("open");
    let folder = host.project("a", PROGRAM);
    let opened = host.open(&folder);
    let project = &opened["project"];
    assert_eq!((&opened["kind"], &opened["moved_from"]), (&json!("project"), &Value::Null));
    assert_eq!((&project["name"], &project["path"]), (&json!("a"), &json!(folder)));
    assert_eq!((&project["trusted"], &project["skipped"]), (&json!(false), &json!(1)));
    assert_eq!(project["opened"], "2025-12-24T09:12:00+00:00");
    assert_eq!(host.opened(&folder), project["id"], "opened again, it is the same project");
    assert_eq!(host.list().len(), 1);
    assert_eq!(host.notes.changes.load(Ordering::Relaxed), 2);
}

#[test]
fn a_folder_without_a_project_is_refused_and_left_alone() {
    let host = host("none");
    let inside = host.project("a", "").join("inner");
    std::fs::create_dir_all(&inside).unwrap();
    let open = |path: Value| host.command("open", json!({ "path": path }));
    assert_eq!(code(open(json!(inside))), "project/not-a-project", "a project above does not count");
    assert_eq!(code(open(json!(host.notes.folder.join("gone")))), "project/not-a-project");
    assert_eq!(code(open(json!("a"))), "request/invalid");
    assert!(!inside.join(".notes").exists());
    assert_eq!(host.list(), Vec::<Value>::new());
}

#[test]
fn a_moved_project_is_found_at_its_new_place_with_its_marks() {
    let host = host("moved");
    let (a, other) = (host.project("a", PROGRAM), host.project("other", ""));
    let id = host.opened(&a);
    host.command("pin", json!({ "project": id, "pinned": true })).unwrap();
    host.trust(&id, &host.review(&id)["revision"]).unwrap();
    let b = host.notes.folder.join("b");
    std::fs::rename(&a, &b).unwrap();
    let gone = &host.list()[0];
    assert_eq!((&gone["missing"], &gone["skipped"]), (&json!(true), &json!(0)));
    assert_eq!(code(host.query("trust-review", json!({ "project": id }))), "project/missing");
    let locate = |path: &Path| host.command("open", json!({ "path": path, "expect": id }));
    assert_eq!(code(locate(&other)), "project/other");
    assert!(!other.join(".notes").exists(), "a refused folder gets no id");
    let found = locate(&b).unwrap();
    assert_eq!(found["moved_from"], json!(a));
    let project = &found["project"];
    assert_eq!(
        (&project["pinned"], &project["trusted"], &project["missing"]),
        (&json!(true), &json!(true), &json!(false))
    );
    assert!(host.trusts(&b));
}

#[test]
fn a_copy_is_named_not_trusted_and_becomes_its_own_project() {
    let host = host("copy");
    let a = host.project("a", PROGRAM);
    let id = host.opened(&a);
    host.trust(&id, &host.review(&id)["revision"]).unwrap();
    let copy = host.copy(&a, "copy");
    assert!(host.trusts(&a) && !host.trusts(&copy));
    let opened = host.open(&copy);
    assert_eq!(opened, json!({ "kind": "copy", "of": a, "outside": ["copy reads ../shared"] }));
    assert_eq!(host.list().len(), 1);
    let rekey = |path: &Path| host.command("rekey", json!({ "path": path }));
    assert_eq!(code(rekey(&a)), "project/not-a-copy");
    let own = rekey(&copy).unwrap();
    assert_ne!(own["project"]["id"], id);
    assert_eq!((&own["project"]["trusted"], &own["project"]["skipped"]), (&json!(false), &json!(1)));
    assert_eq!(own["outside"], json!(["copy reads ../shared"]));
    assert!(host.trusts(&a) && !host.trusts(&copy));
    assert_eq!(host.list().len(), 2);
}

#[test]
fn the_review_shows_every_file_and_trust_needs_what_it_showed() {
    let host = host("trust");
    let a = host.project("a", PROGRAM);
    let id = host.opened(&a);
    let local = a.join(".notes/local.toml");
    std::fs::write(&local, "[notify]\ncommand = [\"ring\", \"-l\"]\n").unwrap();
    let review = host.review(&id);
    let settings = review["settings"].as_array().unwrap();
    assert_eq!(settings.len(), 2);
    assert_eq!(
        settings[0],
        json!({
            "key": "runners.local.executable",
            "layer": "This project",
            "file": a.join("notes.toml"),
            "value": "\"./tool\"",
            "skipped": "runners.local.executable is not used."
        })
    );
    assert_eq!((&settings[1]["layer"], &settings[1]["file"]), (&json!("This checkout"), &json!(local)));
    assert_eq!(settings[1]["value"], "[\"ring\", \"-l\"]");
    std::fs::write(&local, "[notify]\ncommand = \"something else\"\n").unwrap();
    assert_eq!(code(host.trust(&id, &review["revision"])), "project/stale");
    assert!(!host.trusts(&a));
    let trusted = host.trust(&id, &host.review(&id)["revision"]).unwrap();
    assert_eq!((&trusted["trusted"], &trusted["skipped"]), (&json!(true), &json!(0)));
    assert!(host.trusts(&a));
    let stopped = host.command("untrust", json!({ "project": id })).unwrap();
    assert_eq!((&stopped["trusted"], &stopped["skipped"]), (&json!(false), &json!(2)));
    assert!(!host.trusts(&a));
}

#[test]
fn a_file_that_cannot_be_read_is_said_and_never_trusted() {
    let host = host("broken");
    let a = host.project("a", "runners = [");
    let id = host.opened(&a);
    let problem = host.list()[0]["problem"].as_str().unwrap().to_owned();
    assert!(problem.contains("notes.toml"), "{problem}");
    assert_eq!(code(host.query("trust-review", json!({ "project": id }))), "project/unreadable");
    assert_eq!(code(host.trust(&id, &json!("0"))), "project/unreadable");
}

#[test]
fn the_list_is_paged_pinned_first_and_projects_leave_it() {
    let host = host("list");
    let folders = ["a", "b", "c"].map(|name| host.project(name, ""));
    let ids = folders.clone().map(|folder| host.opened(&folder));
    host.command("pin", json!({ "project": ids[2], "pinned": true })).unwrap();
    let archived = host.command("archive", json!({ "project": ids[1], "archived": true })).unwrap();
    assert_eq!(archived["archived"], true);
    let first = host.query("list", json!({ "limit": 2 })).unwrap();
    assert_eq!(first["items"][0]["id"], ids[2]);
    let rest = host.query("list", json!({ "limit": 2, "cursor": first["next"] })).unwrap();
    assert_eq!((rest["items"].as_array().unwrap().len(), &rest["next"]), (1, &Value::Null));
    assert_eq!(code(host.query("list", json!({ "cursor": "x" }))), "request/invalid");

    std::fs::remove_dir_all(&folders[0]).unwrap();
    assert_eq!(host.command("forget-missing", json!({})).unwrap(), json!({ "projects": [ids[0]] }));
    assert_eq!(host.command("forget", json!({ "project": ids[1] })).unwrap(), json!({ "projects": [ids[1]] }));
    assert!(folders[1].join("notes.toml").exists() && folders[1].join(".notes/id").exists());
    assert_eq!(host.list().len(), 1);
    for method in ["forget", "untrust"] {
        assert_eq!(code(host.command(method, json!({ "project": ids[1] }))), "project/not-found", "{method}");
    }
    assert_eq!(code(host.query("trust-review", json!({ "project": "no id" }))), "project/not-found");
}
