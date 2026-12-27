//! No local server outlives its tools, nor any program it started.
#![allow(clippy::unwrap_used, reason = "a test: a failed unwrap is the report")]

use std::time::Duration;

use am_backend_proto::Env;
use am_session_mcp::{McpTools, Server, Transport};

/// Whether process `pid` still runs (a killed one its parent has not reaped yet counts as gone).
fn runs(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.rsplit(')').next().and_then(|s| s.split_whitespace().next()) != Some("Z"))
}

#[cfg(target_os = "linux")]
#[test]
fn a_server_that_ignores_the_stop_and_its_child_are_gone_when_its_tools_are() {
    let dir = std::env::temp_dir().join(format!("am-session-mcp-stop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (pids, child) = (dir.join("pid"), dir.join("child"));
    let script = format!(
        "trap '' TERM; echo $$ > {}; sleep 600 & echo $! > {}; while :; do sleep 1; done",
        pids.display(),
        child.display()
    );
    let server = Server {
        name: "stubborn".into(),
        transport: Transport::Stdio {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            env: [("PATH".to_string(), "/bin:/usr/bin:/run/current-system/sw/bin".to_string())].into(),
            cwd: None,
        },
    };
    let env = Env::new();
    let (mcp, failures) = McpTools::start_within(std::slice::from_ref(&server), &env, Duration::from_secs(1)).unwrap();
    assert_eq!(failures.len(), 1, "it never answers");
    let read = |p: &std::path::Path| std::fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let (server_pid, child_pid) = (read(&pids), read(&child));
    assert!(!server_pid.is_empty(), "the server ran");
    drop(mcp);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!runs(&server_pid), "the server is gone");
    if !child_pid.is_empty() {
        assert!(!runs(&child_pid), "its child is gone");
    }
}
