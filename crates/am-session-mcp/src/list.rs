//! What the person's and the projects' files name, server by server, for a screen that shows them: nothing here holds
//! an argument, a variable's value, a header or a whole address.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use am_backend_proto::Env;
use serde_json::Value;

use crate::config::{plain, server, ConfigError, File, Raw, Server, Source};
use crate::hub::McpTools;

/// How a server is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Stdio,
    Http,
}

/// What a server does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Switched off in its file.
    Off,
    /// Named by a file of a project the person does not trust: it does not start until they do.
    Untrusted,
    /// Its entry cannot be used as written.
    Invalid { error: String },
    /// Not started; it starts with a session's next turn.
    Idle,
    /// Starting: it has not listed its tools yet.
    Starting,
    /// Running: the agent has its tools.
    Ready,
    /// It did not start.
    Failed { error: String },
}

/// A tool of a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerTool {
    /// Its name on the server.
    pub name: String,
    /// What it does, in the server's words; empty when the server does not say.
    pub summary: String,
    /// The server says it only reads.
    pub read_only: bool,
}

/// A server a file names; its name and file together tell it apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub file: PathBuf,
    /// None when its entry does not say.
    pub kind: Option<Kind>,
    /// The name of its program, or the host of its address, as written; none when its entry has neither.
    pub target: Option<String>,
    pub state: State,
    /// Its tools, once it has listed them.
    pub tools: Vec<ServerTool>,
    server: Option<Server>,
}

impl Entry {
    /// The server to start; none unless its file may start servers and its entry is on and sound.
    #[must_use]
    pub fn server(&self) -> Option<&Server> {
        self.server.as_ref()
    }
}

/// A file that could not be read, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub file: PathBuf,
    pub error: String,
}

/// Every server the files name, by name then file, and the files that could not be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    pub unreadable: Vec<Unreadable>,
}

/// The servers `files` name, broad to specific, none started: among the files that may start servers a later one's
/// server replaces an earlier one's of the same name; a file not trusted lists its own beside them.
pub fn list(files: &[Source], var: &dyn Fn(&str) -> Option<String>) -> Listing {
    let mut kept: BTreeMap<String, Entry> = BTreeMap::new();
    let mut held = Vec::new();
    let mut unreadable = Vec::new();
    for source in files {
        let path = &source.path;
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                unreadable.push(Unreadable { file: path.clone(), error: e.to_string() });
                continue;
            }
        };
        let file: File = match serde_json::from_str(&text) {
            Ok(file) => file,
            Err(e) => {
                unreadable.push(Unreadable { file: path.clone(), error: plain(&e) });
                continue;
            }
        };
        let dir = path.parent().unwrap_or(Path::new("."));
        for (name, value) in file.servers {
            let (kind, target) =
                serde_json::from_value::<Raw>(value.clone()).ok().map_or((None, None), |r| described(&r));
            let mut entry = Entry {
                name: name.clone(),
                file: path.clone(),
                kind,
                target,
                state: State::Idle,
                tools: Vec::new(),
                server: None,
            };
            if !source.trusted {
                entry.state = State::Untrusted;
                held.push(entry);
                continue;
            }
            match server(&name, value, dir, var) {
                Ok(Some(server)) => entry.server = Some(server),
                Ok(None) => entry.state = State::Off,
                Err(e) => entry.state = State::Invalid { error: e.to_string() },
            }
            kept.insert(name, entry);
        }
    }
    let mut entries: Vec<Entry> = kept.into_values().chain(held).collect();
    entries.sort_by(|a, b| (&a.name, &a.file).cmp(&(&b.name, &b.file)));
    Listing { entries, unreadable }
}

/// The kind and the target of an entry as written.
fn described(raw: &Raw) -> (Option<Kind>, Option<String>) {
    // a whole command line written as the command: only its first word names the program
    let program = |c: &str| {
        let first = c.split_whitespace().next().unwrap_or_default();
        Path::new(first).file_name().map(|n| n.to_string_lossy().into_owned())
    };
    match (raw.kind.as_deref(), raw.command.as_deref(), raw.url.as_deref()) {
        (Some("stdio") | None, Some(command), _) => (Some(Kind::Stdio), program(command)),
        (Some("stdio"), None, _) => (Some(Kind::Stdio), None),
        (Some("http" | "streamable-http" | "streamableHttp" | "sse") | None, None, Some(url)) => {
            (Some(Kind::Http), host(url))
        }
        (Some("http" | "streamable-http" | "streamableHttp" | "sse"), ..) => (Some(Kind::Http), None),
        _ => (None, None),
    }
}

/// The host of `url`: no user, password, port, path or query.
fn host(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    let host = if let Some(v6) = authority.strip_prefix('[') {
        format!("[{}]", v6.split(']').next().unwrap_or_default())
    } else {
        authority.split(':').next().unwrap_or_default().to_string()
    };
    (!host.is_empty()).then_some(host)
}

/// Why a check gives no answer about a server.
#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    #[error("no MCP server {name} in {file}")]
    Gone { name: String, file: String },
    #[error("the MCP server {name} belongs to a project that is not trusted")]
    Untrusted { name: String },
}

/// Try the server `name` of `file`: start it with `env`, list its tools, stop it. One that is off or invalid is not
/// started and comes back as it is.
///
/// # Errors
/// No such server, or its file may not start servers.
pub fn check(
    files: &[Source],
    var: &dyn Fn(&str) -> Option<String>,
    env: &Env,
    name: &str,
    file: &Path,
) -> Result<Entry, CheckError> {
    let listing = list(files, var);
    let gone = || CheckError::Gone { name: name.to_string(), file: file.display().to_string() };
    let mut entry = listing.entries.into_iter().find(|e| e.name == name && e.file == file).ok_or_else(gone)?;
    if entry.state == State::Untrusted {
        return Err(CheckError::Untrusted { name: name.to_string() });
    }
    let Some(server) = entry.server.clone() else { return Ok(entry) };
    match McpTools::start(std::slice::from_ref(&server), env) {
        Ok((mcp, failures)) => {
            if let Some(failure) = failures.into_iter().next() {
                entry.state = State::Failed { error: failure.error };
            } else {
                entry.tools = mcp.tools_of(name);
                entry.state = State::Ready;
            }
        }
        Err(e) => entry.state = State::Failed { error: e.to_string() },
    }
    Ok(entry)
}

/// The servers of `file` as rows for the person's review of a project, key and value as written there (`search.command`,
/// `search.args`, `search.env.MODE`…), by server.
///
/// # Errors
/// The file cannot be read or is no file of servers.
pub fn review(file: &Path) -> Result<Vec<(String, String)>, ConfigError> {
    let text = std::fs::read_to_string(file).map_err(|e| ConfigError::File(format!("{}: {e}", file.display())))?;
    let parsed: File = serde_json::from_str(&text).map_err(|e| ConfigError::File(plain(&e)))?;
    let mut rows = Vec::new();
    for (name, value) in parsed.servers {
        rows_of(&name, &value, &mut rows);
    }
    Ok(rows)
}

fn rows_of(key: &str, value: &Value, rows: &mut Vec<(String, String)>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                rows_of(&format!("{key}.{k}"), v, rows);
            }
        }
        Value::String(s) => rows.push((key.to_string(), s.clone())),
        other => rows.push((key.to_string(), other.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_keeps_no_user_port_or_path() {
        assert_eq!(host("https://me:pw@notes.example:8443/mcp?key=k").as_deref(), Some("notes.example"));
        assert_eq!(host("http://[::1]:9000/x").as_deref(), Some("[::1]"));
        assert_eq!(host("https://${HOST}/mcp").as_deref(), Some("${HOST}"));
        assert_eq!(host(""), None);
    }

    #[test]
    fn a_files_servers_are_rows_as_written() {
        let dir = std::env::temp_dir().join(format!("am-session-mcp-review-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(".mcp.json");
        std::fs::write(
            &file,
            r#"{"mcpServers": {"build": {"command": "make", "args": ["-j", "4"], "env": {"KEY": "${KEY}"}}}}"#,
        )
        .unwrap();
        let rows = review(&file).unwrap();
        let want = [("build.args", r#"["-j","4"]"#), ("build.command", "make"), ("build.env.KEY", "${KEY}")];
        assert_eq!(rows, want.map(|(k, v)| (k.to_string(), v.to_string())));
    }
}
