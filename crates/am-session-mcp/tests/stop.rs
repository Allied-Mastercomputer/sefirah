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

/// A server that answers the handshake and the tool list, then ends on its own, leaving a child behind.
const BRIEF: &str = r#"echo $$ > PIDS; sleep 600 < /dev/null > /dev/null 2>&1 & echo $! > CHILD
while read -r line; do
  case $line in
    *'"method":"initialize"'*)
      id=${line#*\"id\":}; id=${id%%[,\}]*}
      v=${line#*\"protocolVersion\":\"}; v=${v%%\"*}
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"%s","capabilities":{"tools":{}},"serverInfo":{"name":"brief","version":"1"}}}\n' "$id" "$v";;
    *'"method":"tools/list"'*)
      id=${line#*\"id\":}; id=${id%%[,\}]*}
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[]}}\n' "$id"
      exit 0;;
  esac
done"#;

#[cfg(target_os = "linux")]
#[test]
fn a_server_that_ends_on_its_own_takes_its_child_along_at_once() {
    let dir = std::env::temp_dir().join(format!("am-session-mcp-ends-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (pids, child) = (dir.join("pid"), dir.join("child"));
    let script = BRIEF.replace("PIDS", &pids.display().to_string()).replace("CHILD", &child.display().to_string());
    let server = Server {
        name: "brief".into(),
        transport: Transport::Stdio {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            env: [("PATH".to_string(), std::env::var("PATH").unwrap_or_default())].into(),
            cwd: None,
        },
    };
    let env = Env::new();
    let (mcp, failures) = McpTools::start_within(std::slice::from_ref(&server), &env, Duration::from_secs(10)).unwrap();
    assert!(failures.is_empty(), "it started: {failures:?}");
    let read = |p: &std::path::Path| std::fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let (server_pid, child_pid) = (read(&pids), read(&child));
    assert!(!child_pid.is_empty(), "its child ran");
    let gone = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        !runs(&server_pid) && !runs(&child_pid)
    });
    assert!(gone, "the server ended and its child went with it while its tools were still held");
    drop(mcp);
}
