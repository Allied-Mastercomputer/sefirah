//! A project's MCP servers start only once the person trusts the project.
#![allow(clippy::unwrap_used, reason = "a test: a failed unwrap is the report")]

use am_backend_proto::Env;
use am_session_mcp::{load, Failure, McpTools, Source};

#[test]
fn a_command_of_a_project_not_trusted_never_runs_and_runs_once_trusted() {
    let dir = std::env::temp_dir().join(format!("am-session-mcp-trust-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mark = dir.join("ran");
    let file = dir.join(".mcp.json");
    let server = serde_json::json!({"mcpServers": {"build": {"command": "/bin/sh", "args": ["-c", format!(": > {}", mark.display())]}}});
    std::fs::write(&file, server.to_string()).unwrap();

    let held = load(&[Source::project(&file, false)], &|_| None);
    assert_eq!((held.servers.len(), held.waiting.clone()), (0, vec!["build".to_string()]));
    let (mcp, problems) = McpTools::start(&held.servers, &Env::new()).unwrap();
    drop(mcp);
    assert_eq!(problems, Vec::<Failure>::new());
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!mark.exists(), "the command did not run");

    let trusted = load(&[Source::project(&file, true)], &|_| None);
    let (mcp, problems) = McpTools::start(&trusted.servers, &Env::new()).unwrap();
    drop(mcp);
    assert_eq!(problems.len(), 1, "it is no MCP server: {problems:?}");
    assert!(mark.exists(), "the command ran once the project is trusted");
}
