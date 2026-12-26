//! Large tool results kept whole: a result over the session's limit is written to the session's folder, the model gets
//! its head and tail with a note that names it, and the `read_result` tool reads it back by lines or finds text in it.
//! A session keeps them only when its maker offers that tool.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use am_agent_loop::ToolOutput;
use serde_json::Value;

use super::maker::Texts;

/// The tool that reads a kept result back; its spec (and texts) are the maker's, as for `ask`.
pub const READ_RESULT: &str = "read_result";

/// The most characters of a result the model gets in the call itself, unless the profile says otherwise: under the
/// limit at which a program that runs the chat replaces a result with a preview.
pub const RESULT_LIMIT: usize = 40_000;

/// The folder of a session's kept results.
const FOLDER: &str = "results";
/// The lines `read_result` gives when the call asks for no number.
const LINES: usize = 200;
/// The most characters of one line `read_result` gives.
const LINE: usize = 2_000;

/// Where the result of call `id` is kept in the session folder `session`.
fn path(session: &Path, id: &str) -> PathBuf {
    let name: String =
        id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    session.join(FOLDER).join(format!("{name}.txt"))
}

/// Keep `text`, the result of call `id`, whole in the session folder `session`.
///
/// # Errors
/// It cannot be written.
pub(crate) fn keep(session: &Path, id: &str, text: &str) -> std::io::Result<()> {
    let file = path(session, id);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, text)
}

/// What the model gets of `text` (the result of call `id`) when it was kept: its head and tail, at most `limit`
/// characters with the note.
pub(crate) fn preview(text: &str, id: &str, limit: usize, texts: &Texts) -> String {
    let total = text.chars().count();
    let note = note(texts, "result_kept", "(Omitted {omitted} characters. The whole result is kept as {id}. Use read_result with offset/limit to read it, or find to search within it.)")
        .replace("{id}", id);
    let room = limit.saturating_sub(note.chars().count() + 30);
    let end = room / 2;
    let omitted = total.saturating_sub(end * 2);
    let head: String = text.chars().take(end).collect();
    let tail: String = text.chars().skip(total.saturating_sub(end)).collect();
    format!("{head}\n…\n{tail}\n\n{}", note.replace("{omitted}", &omitted.to_string()))
}

/// The maker's text `key`, or `fallback` when the maker has none (its texts give the key back).
fn note(texts: &Texts, key: &str, fallback: &str) -> String {
    let text = texts(key);
    if text == key {
        fallback.to_string()
    } else {
        text
    }
}

/// Run `read_result` on `input` (`id`, then `offset` and `limit` in lines, or `find`) over the session folder
/// `session`: numbered lines.
pub(crate) fn read(session: &Path, input: &Value, texts: &Texts) -> ToolOutput {
    let id = input.get("id").and_then(Value::as_str).unwrap_or_default().trim();
    let Ok(text) = std::fs::read_to_string(path(session, id)) else {
        return ToolOutput::failed(note(texts, "result_missing", "No result is kept under that id."));
    };
    let number = |key: &str| input.get(key).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
    let offset = number("offset").unwrap_or(1).max(1);
    let limit = number("limit").unwrap_or(LINES).max(1);
    let find = input.get("find").and_then(Value::as_str).filter(|f| !f.is_empty());
    let mut out = String::new();
    let lines = text.lines().enumerate().map(|(i, line)| (i + 1, line));
    let picked: Vec<(usize, &str)> = match find {
        Some(find) => lines.filter(|(_, line)| line.contains(find)).take(limit).collect(),
        None => lines.skip(offset - 1).take(limit).collect(),
    };
    for (n, line) in &picked {
        let cut: String = line.chars().take(LINE).collect();
        let more = if cut.len() < line.len() { "…" } else { "" };
        let _ = writeln!(out, "{n}\t{cut}{more}");
    }
    if picked.is_empty() {
        out = note(texts, "result_none", "No lines there.");
    }
    let total = text.lines().count();
    let _ = write!(out, "\n({total} lines in all)");
    ToolOutput::ok(out)
}

/// Copy the kept results of the session folder `from` into `to` (a fork reads its source's results).
///
/// # Errors
/// A file cannot be copied.
pub(crate) fn copy_all(from: &Path, to: &Path) -> std::io::Result<()> {
    let Ok(entries) = std::fs::read_dir(from.join(FOLDER)) else { return Ok(()) };
    std::fs::create_dir_all(to.join(FOLDER))?;
    for entry in entries {
        let entry = entry?;
        std::fs::copy(entry.path(), to.join(FOLDER).join(entry.file_name()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;

    fn texts() -> Texts {
        Arc::new(str::to_string)
    }

    #[test]
    fn a_kept_result_is_previewed_within_the_limit_and_read_back_by_lines() {
        let dir = crate::store::tests::tempdir();
        let text = (1..=500).fold(String::new(), |mut s, n| {
            let _ = writeln!(s, "line {n}");
            s
        });
        keep(&dir, "call/1", &text).unwrap();
        let shown = preview(&text, "call/1", 1_000, &texts());
        assert!(shown.chars().count() <= 1_000, "{}", shown.len());
        assert!(shown.starts_with("line 1\n") && shown.contains("line 500") && shown.contains("kept as call/1"));
        let lines = read(&dir, &json!({"id": "call/1", "offset": 10, "limit": 2}), &texts());
        assert_eq!(lines, ToolOutput::ok("10\tline 10\n11\tline 11\n\n(500 lines in all)"));
        let found = read(&dir, &json!({"id": "call/1", "find": "line 49"}), &texts());
        assert!(found.text.starts_with("49\tline 49\n490\tline 490\n"), "{}", found.text);
        assert!(read(&dir, &json!({"id": "other"}), &texts()).error);
    }
}
