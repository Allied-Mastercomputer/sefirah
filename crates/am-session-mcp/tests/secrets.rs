//! No value a server is given shows in what a screen reads of it.
#![allow(clippy::unwrap_used, reason = "a test: a failed unwrap is the report")]

use am_backend_proto::Env;
use am_session_mcp::{check, list, Kind, Source, State};

#[test]
fn keys_in_arguments_variables_headers_and_addresses_show_nowhere() {
    let dir = std::env::temp_dir().join(format!("am-session-mcp-secrets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let file = dir.join("mcp.json");
    let servers = serde_json::json!({"mcpServers": {
        "line": {"command": "/x/search --key sk-LINE-8"},
        "local": {"command": "/opt/tools/search", "args": ["--key", "sk-ARG-1"], "env": {"KEY": "${KEY}"}},
        "remote": {"type": "http", "url": format!("http://me:sk-USER-2@{closed}/sk-P7?key=sk-QUERY-3"),
                   "headers": {"Authorization": "Bearer sk-HEADER-4", "X-Key": "${KEY}"}},
        "broken": {"command": "x", "args": ["${MISSING}"]},
        "wrong": {"command": "x", "args": "sk-SHAPE-5"}
    }});
    std::fs::write(&file, servers.to_string()).unwrap();
    let var = |name: &str| (name == "KEY").then(|| "sk-VAR-6".to_string());
    let sources = [Source::own(&file)];
    let listing = list(&sources, &var);
    let shown = format!(
        "{:?}",
        listing.entries.iter().map(|e| (&e.name, &e.kind, &e.target, &e.state, &e.tools)).collect::<Vec<_>>()
    );
    let checked = check(&sources, &var, &Env::new(), "remote", &file).unwrap();
    assert!(matches!(checked.state, State::Failed { .. }), "{checked:?}");
    let told = format!("{shown} {:?} {:?}", checked.state, checked.target);
    for secret in ["sk-ARG-1", "sk-USER-2", "sk-QUERY-3", "sk-HEADER-4", "sk-SHAPE-5", "sk-VAR-6", "sk-P7", "sk-LINE-8"]
    {
        assert!(!told.contains(secret), "{secret} shows in {told}");
    }
    let local = listing.entries.iter().find(|e| e.name == "local").unwrap();
    assert_eq!((local.kind, local.target.as_deref()), (Some(Kind::Stdio), Some("search")));
    assert_eq!(checked.target.as_deref(), Some("127.0.0.1"));
    let broken = listing.entries.iter().find(|e| e.name == "broken").unwrap();
    assert_eq!(broken.state, State::Invalid { error: "the variable MISSING is not set".into() });
}
