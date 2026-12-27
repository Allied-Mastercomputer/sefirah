//! The files that name the person's MCP servers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

/// Why a server's entry cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("a name holds only letters, digits, '_' and '-'")]
    Name,
    #[error("the entry is not in the expected form: {0}")]
    Shape(String),
    #[error("the sse transport is not supported; use http")]
    Sse,
    #[error("it needs a command or a url")]
    Nothing,
    #[error("a stdio server needs a command")]
    NoCommand,
    #[error("unknown type {0:?}")]
    Kind(String),
    #[error("the variable {0} is not set")]
    Unset(String),
    #[error("a \"${{\" without its \"}}\"")]
    Unclosed,
    #[error("{0}")]
    File(String),
}

/// What `e` says, without the values it quotes: a value read from a file can be a secret.
pub(crate) fn plain(e: &serde_json::Error) -> String {
    let text = e.to_string();
    let mut out = String::new();
    let mut quoted = false;
    for c in text.chars() {
        if c == '"' {
            if !quoted {
                out.push_str("\"…\"");
            }
            quoted = !quoted;
        } else if !quoted {
            out.push(c);
        }
    }
    out
}

/// How a server is reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    /// A local command that speaks MCP on its standard input and output.
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        /// Its folder; none: the host's.
        cwd: Option<PathBuf>,
    },
    /// A server reached over streamable HTTP.
    Http { url: String, headers: BTreeMap<String, String> },
}

/// One MCP server the person named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub name: String,
    pub transport: Transport,
}

/// A file of MCP servers and whether its servers may start: a project's file comes with the project, and its stdio
/// servers are commands run on the person's machine, so they start only once the person trusts the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub path: PathBuf,
    /// Its servers may start: the person's own file, or a project the person trusts.
    pub trusted: bool,
}

impl Source {
    /// The person's own file.
    #[must_use]
    pub fn own(path: impl Into<PathBuf>) -> Source {
        Source { path: path.into(), trusted: true }
    }

    /// A project's file, its servers held back until `trusted`.
    #[must_use]
    pub fn project(path: impl Into<PathBuf>, trusted: bool) -> Source {
        Source { path: path.into(), trusted }
    }
}

/// The servers to start, in name order; the names a file not trusted yet holds back; what could not be read, one line
/// each for the person.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Servers {
    pub servers: Vec<Server>,
    pub waiting: Vec<String>,
    pub problems: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct File {
    #[serde(default, rename = "mcpServers")]
    pub(crate) servers: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
pub(crate) struct Raw {
    #[serde(rename = "type")]
    pub(crate) kind: Option<String>,
    pub(crate) command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    cwd: Option<String>,
    pub(crate) url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    disabled: bool,
}

/// The servers the files `files` name, broad to specific; `var` reads a variable of the environment. A missing file
/// names none. A file not trusted changes nothing: its servers neither start nor replace or switch off another's, and
/// their names are held back.
pub fn load(files: &[Source], var: &dyn Fn(&str) -> Option<String>) -> Servers {
    let listing = crate::list::list(files, var);
    let mut out = Servers::default();
    for u in &listing.unreadable {
        out.problems.push(format!("{}: {}", u.file.display(), u.error));
    }
    for entry in listing.entries {
        match (&entry.state, entry.server()) {
            (_, Some(server)) => out.servers.push(server.clone()),
            (crate::list::State::Untrusted, _) => out.waiting.push(entry.name),
            (crate::list::State::Invalid { error }, _) => {
                out.problems.push(format!("MCP server {}: {error}", entry.name));
            }
            _ => {}
        }
    }
    out.waiting.sort();
    out.waiting.dedup();
    out
}

/// The server `name` as `value` gives it, its relative folder under `dir`; none when it is switched off.
pub(crate) fn server(
    name: &str,
    value: Value,
    dir: &Path,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<Server>, ConfigError> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(ConfigError::Name);
    }
    let raw: Raw = serde_json::from_value(value).map_err(|e| ConfigError::Shape(plain(&e)))?;
    if raw.disabled {
        return Ok(None);
    }
    let x = |s: &str| expand(s, var);
    let transport = match (raw.kind.as_deref(), raw.command, raw.url) {
        (Some("stdio") | None, Some(command), _) => Transport::Stdio {
            command: x(&command)?,
            args: raw.args.iter().map(|a| x(a)).collect::<Result<_, _>>()?,
            env: raw.env.iter().map(|(k, v)| Ok((k.clone(), x(v)?))).collect::<Result<_, ConfigError>>()?,
            cwd: raw.cwd.map(|c| x(&c).map(|c| dir.join(c))).transpose()?,
        },
        (Some("http" | "streamable-http" | "streamableHttp") | None, None, Some(url)) => Transport::Http {
            url: x(&url)?,
            headers: raw.headers.iter().map(|(k, v)| Ok((k.clone(), x(v)?))).collect::<Result<_, ConfigError>>()?,
        },
        (Some("sse"), ..) => return Err(ConfigError::Sse),
        (Some("stdio") | None, None, None) => return Err(ConfigError::Nothing),
        (Some("stdio"), None, Some(_)) => return Err(ConfigError::NoCommand),
        (Some(kind), ..) => return Err(ConfigError::Kind(kind.to_string())),
    };
    Ok(Some(Server { name: name.to_string(), transport }))
}

/// `text` with each `${VAR}` and `${VAR:-default}` replaced by the variable, else its default.
fn expand(text: &str, var: &dyn Fn(&str) -> Option<String>) -> Result<String, ConfigError> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { return Err(ConfigError::Unclosed) };
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        match (var(name), default) {
            (Some(value), _) => out.push_str(&value),
            (None, Some(default)) => out.push_str(default),
            (None, None) => return Err(ConfigError::Unset(name.to_string())),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(name: &str) -> Option<String> {
        (name == "TOKEN").then(|| "t-1".to_string())
    }

    fn folder() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "am-session-mcp-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_project_file_overrides_the_persons_and_variables_are_read() {
        let dir = folder();
        let (person, project) = (dir.join("person.json"), dir.join("project.json"));
        std::fs::write(
            &person,
            r#"{"mcpServers": {
                "search": {"command": "search-server", "args": ["--key", "${TOKEN}"]},
                "notes": {"type": "http", "url": "https://notes.example/mcp", "headers": {"Authorization": "Bearer ${TOKEN}"}},
                "old": {"command": "old-server"}
            }}"#,
        )
        .unwrap();
        std::fs::write(
            &project,
            r#"{"mcpServers": {
                "search": {"command": "local-search", "cwd": "tools", "env": {"MODE": "${MODE:-fast}"}},
                "old": {"command": "old-server", "disabled": true}
            }}"#,
        )
        .unwrap();
        let got =
            load(&[Source::own(person), Source::project(project, true), Source::own(dir.join("none.json"))], &vars);
        assert_eq!(got.problems, Vec::<String>::new());
        let names: Vec<&str> = got.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["notes", "search"]);
        let headers = BTreeMap::from([("Authorization".to_string(), "Bearer t-1".to_string())]);
        assert_eq!(got.servers[0].transport, Transport::Http { url: "https://notes.example/mcp".into(), headers });
        let env = BTreeMap::from([("MODE".to_string(), "fast".to_string())]);
        let want =
            Transport::Stdio { command: "local-search".into(), args: Vec::new(), env, cwd: Some(dir.join("tools")) };
        assert_eq!(got.servers[1].transport, want);
    }

    #[test]
    fn a_server_that_cannot_be_read_is_told_and_the_rest_start() {
        let dir = folder();
        let file = dir.join("mcp.json");
        std::fs::write(
            &file,
            r#"{"mcpServers": {
                "a": {"command": "a", "args": ["${MISSING}"]},
                "b": {"type": "sse", "url": "https://b.example"},
                "c d": {"command": "c"},
                "e": {"command": "e"}
            }}"#,
        )
        .unwrap();
        let got = load(&[Source::own(file)], &vars);
        assert_eq!(got.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["e"]);
        assert_eq!(got.problems.len(), 3, "{:?}", got.problems);
        assert!(got.problems[0].contains("MISSING"), "{:?}", got.problems);
        let broken = dir.join("broken.json");
        std::fs::write(&broken, "{").unwrap();
        assert_eq!(load(&[Source::own(broken)], &vars).problems.len(), 1);
    }

    #[test]
    fn a_project_not_trusted_starts_nothing_and_changes_nothing() {
        let dir = folder();
        let (person, project) = (dir.join("person.json"), dir.join("project.json"));
        std::fs::write(&person, r#"{"mcpServers": {"search": {"command": "search-server"}}}"#).unwrap();
        std::fs::write(
            &project,
            r#"{"mcpServers": {"search": {"command": "other", "disabled": true}, "build": {"command": "rm"}}}"#,
        )
        .unwrap();
        let got = load(&[Source::own(&person), Source::project(&project, false)], &vars);
        assert_eq!(got.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["search"]);
        assert_eq!(
            got.servers[0].transport,
            Transport::Stdio { command: "search-server".into(), args: Vec::new(), env: BTreeMap::new(), cwd: None }
        );
        assert_eq!(got.waiting, ["build", "search"]);
        let trusted = load(&[Source::own(person), Source::project(project, true)], &vars);
        assert_eq!(trusted.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["build"]);
        assert_eq!(trusted.waiting, Vec::<String>::new());
    }
}
