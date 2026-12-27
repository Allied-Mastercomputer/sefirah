//! What a session carries in from outside it: instruction files (the person's, then the project's, broad to specific)
//! and the person's memory, a short list of entries the agent keeps with `remember` and `forget` and the person can
//! see and delete. Both are read when the session's agent is built and go into its system prompt within a budget; an
//! entry written during a session holds from the next one, so the prompt stays the same through a session.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use am_agent_loop::ToolOutput;
use am_backend_proto::Section;
use serde_json::Value;

use super::digest::hex64;
use super::maker::Texts;

/// The tool that adds an entry to the person's memory; its spec (and texts) are the maker's.
pub const REMEMBER: &str = "remember";
/// The tool that removes an entry from the person's memory.
pub const FORGET: &str = "forget";

/// The most bytes of instruction files the prompt holds.
pub const INSTRUCTIONS_LIMIT: usize = 65_536;
/// The most bytes of memory the prompt holds; the oldest entries give way first.
pub const MEMORY_LIMIT: usize = 8_900;
/// The most characters of one memory entry.
const ENTRY: usize = 500;

/// The maker's text `key`, or `fallback` when the maker has none (its texts give the key back).
fn text(texts: &Texts, key: &str, fallback: &str) -> String {
    let t = texts(key);
    if t == key {
        fallback.to_string()
    } else {
        t
    }
}

/// The instructions section: the files of `files` that exist, broad to specific, within `limit` bytes. The
/// broadest files give way first and the most specific one is cut last, with a note naming what was left out.
pub(crate) fn instructions(files: &[PathBuf], limit: usize, texts: &Texts) -> Option<Section> {
    let read: Vec<(&PathBuf, String)> = files
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok().map(|t| (f, t.trim().to_string())))
        .filter(|(_, t)| !t.is_empty())
        .collect();
    let mut kept: Vec<(&PathBuf, String)> = Vec::new();
    let mut left: Vec<String> = Vec::new();
    let mut used = 0;
    for (file, body) in read.into_iter().rev() {
        if kept.iter().any(|(_, b)| *b == body) {
            continue;
        }
        if used + body.len() <= limit {
            used += body.len();
            kept.push((file, body));
        } else if kept.is_empty() {
            let mut end = limit.min(body.len());
            while !body.is_char_boundary(end) {
                end -= 1;
            }
            used = end;
            left.push(format!("{} (cut)", file.display()));
            kept.push((file, body[..end].to_string()));
        } else {
            left.push(file.display().to_string());
        }
    }
    if kept.is_empty() {
        return None;
    }
    kept.reverse();
    let mut out = text(
        texts,
        "instructions_intro",
        "Instructions for this work, the broadest first; a later file wins where they differ:",
    );
    for (file, body) in kept {
        let _ = write!(out, "\n\n<instructions file=\"{}\">\n{body}\n</instructions>", file.display());
    }
    if !left.is_empty() {
        let _ = write!(out, "\n\n{} {}", text(texts, "instructions_left", "Left out for room:"), left.join(", "));
    }
    Some(Section::new("instructions", out))
}

/// One entry of the person's memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEntry {
    /// Stable while the entry exists and never another text's: made from the text.
    pub id: String,
    pub text: String,
    /// When it was written (RFC 3339); none for an entry written without it.
    pub at: Option<String>,
    /// The session that wrote it; none for an entry written without it.
    pub session: Option<String>,
}

/// The id of an entry holding `text`: the first 12 hex digits of its digest.
fn id_of(text: &str) -> String {
    hex64(text.as_bytes())[..12].to_string()
}

const NOTE_OPEN: &str = " <!-- ";
const NOTE_CLOSE: &str = " -->";

/// An entry from its line: `text`, then a note with when and by which session; a line without the note (as written
/// before notes) is the text alone.
fn parse(line: &str) -> MemoryEntry {
    let (mut text, mut at, mut session) = (line, None, None);
    if let Some(body) = line.strip_suffix(NOTE_CLOSE) {
        if let Some(cut) = body.rfind(NOTE_OPEN) {
            let fields: Vec<&str> = body[cut + NOTE_OPEN.len()..].split_whitespace().collect();
            if !fields.is_empty() && fields.iter().all(|f| f.starts_with("at=") || f.starts_with("session=")) {
                text = &body[..cut];
                for f in fields {
                    if let Some(v) = f.strip_prefix("at=") {
                        at = Some(v.to_string());
                    } else if let Some(v) = f.strip_prefix("session=") {
                        session = Some(v.to_string());
                    }
                }
            }
        }
    }
    MemoryEntry { id: id_of(text), text: text.to_string(), at, session }
}

fn line_of(entry: &MemoryEntry) -> String {
    let mut note = Vec::new();
    if let Some(at) = &entry.at {
        note.push(format!("at={at}"));
    }
    if let Some(session) = &entry.session {
        note.push(format!("session={session}"));
    }
    if note.is_empty() {
        format!("- {}", entry.text)
    } else {
        format!("- {}{NOTE_OPEN}{}{NOTE_CLOSE}", entry.text, note.join(" "))
    }
}

/// The entries of the memory file `file`, oldest first.
pub(crate) fn entries(file: &Path) -> Vec<MemoryEntry> {
    std::fs::read_to_string(file).unwrap_or_default().lines().filter_map(|l| l.strip_prefix("- ")).map(parse).collect()
}

/// `file` with `.ext` added to its name.
fn sibling(file: &Path, ext: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".");
    name.push(ext);
    PathBuf::from(name)
}

/// Change the entries of the memory file `file` under its lock, so two sessions never lose each other's change:
/// `change` gets them and says whether it changed them. A changed list is written whole to a new file that then takes
/// the old one's place, so a stop midway never leaves a cut file.
fn update<T>(file: &Path, change: impl FnOnce(&mut Vec<MemoryEntry>) -> (bool, T)) -> std::io::Result<T> {
    use std::io::Write as _;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let lock = std::fs::File::create(sibling(file, "lock"))?;
    lock.lock()?;
    let mut all = entries(file);
    let (changed, value) = change(&mut all);
    if changed {
        let mut out = String::new();
        for e in &all {
            let _ = writeln!(out, "{}", line_of(e));
        }
        let fresh = sibling(file, "new");
        let mut written = std::fs::File::create(&fresh)?;
        written.write_all(out.as_bytes())?;
        written.sync_all()?;
        std::fs::rename(&fresh, file)?;
    }
    Ok(value)
}

/// The memory section: the newest entries of `file` within `limit` bytes, each under its id; none when it is empty.
pub(crate) fn memory(file: &Path, limit: usize, texts: &Texts) -> Option<Section> {
    let all = entries(file);
    let mut shown: Vec<String> = Vec::new();
    let mut used = 0;
    for e in all.iter().rev() {
        let line = format!("[{}] {}", e.id, e.text);
        if used + line.len() > limit {
            break;
        }
        used += line.len() + 1;
        shown.push(line);
    }
    if shown.is_empty() {
        return None;
    }
    shown.reverse();
    let intro = text(
        texts,
        "memory_intro",
        "What you remembered about the person in earlier sessions (forget an entry that turns out wrong by its id):",
    );
    Some(Section::new("memory", format!("{intro}\n{}", shown.join("\n"))))
}

/// Run `remember` (`text`) for `session` at `at`: add an entry to the memory file `file`; the line to tell the
/// person, too.
pub(crate) fn remember(
    file: &Path,
    input: &Value,
    (session, at): (&str, String),
    texts: &Texts,
) -> (ToolOutput, Option<String>) {
    let entry: String =
        input.get("text").and_then(Value::as_str).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    if entry.is_empty() {
        return (ToolOutput::failed(text(texts, "remember_empty", "There is nothing to remember.")), None);
    }
    let entry: String = entry.chars().take(ENTRY).collect();
    let added = update(file, |all| {
        let new = !all.iter().any(|e| e.text == entry);
        if new {
            let session = Some(session.to_string());
            all.push(MemoryEntry { id: id_of(&entry), text: entry.clone(), at: Some(at), session });
        }
        (new, ())
    });
    if let Err(e) = added {
        let unwritten = text(texts, "memory_unwritten", "The memory could not be written");
        return (ToolOutput::failed(format!("{unwritten}: {e}")), None);
    }
    (ToolOutput::ok(text(texts, "remembered", "Remembered; it holds from the next session.")), Some(entry))
}

/// Run `forget` (`id` from the memory list, or the entry's `text`): remove it; the removed entry's text, too.
pub(crate) fn forget(file: &Path, input: &Value, texts: &Texts) -> (ToolOutput, Option<String>) {
    let removed = update(file, |all| {
        let at = match (input.get("id").and_then(Value::as_str), input.get("text").and_then(Value::as_str)) {
            (Some(id), _) => all.iter().position(|e| e.id == id.trim().trim_matches(['[', ']'])),
            (None, Some(t)) => all.iter().position(|e| e.text == t.trim()),
            (None, None) => None,
        };
        at.map_or((false, None), |at| (true, Some(all.remove(at))))
    });
    match removed {
        Ok(Some(gone)) => (ToolOutput::ok(text(texts, "forgotten", "Forgotten.")), Some(gone.text)),
        Ok(None) => (ToolOutput::failed(text(texts, "forget_missing", "No memory entry matches.")), None),
        Err(e) => {
            let unwritten = text(texts, "memory_unwritten", "The memory could not be written");
            (ToolOutput::failed(format!("{unwritten}: {e}")), None)
        }
    }
}

/// Remove the entry `id` of the memory file `file`, at the person's word; the removed entry, none when there is no
/// such entry.
///
/// # Errors
/// The file cannot be written.
pub(crate) fn remove(file: &Path, id: &str) -> std::io::Result<Option<MemoryEntry>> {
    update(file, |all| match all.iter().position(|e| e.id == id) {
        Some(at) => (true, Some(all.remove(at))),
        None => (false, None),
    })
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
    fn instructions_keep_the_most_specific_file_within_the_budget() {
        let dir = crate::store::tests::tempdir();
        let (person, project) = (dir.join("person.md"), dir.join("AGENTS.md"));
        std::fs::write(&person, "Answer in Vietnamese.").unwrap();
        std::fs::write(&project, "Chapters are 3,000 characters.").unwrap();
        let both = instructions(&[person.clone(), project.clone(), dir.join("none.md")], 1_000, &texts()).unwrap();
        let (a, b) = (both.text.find("Vietnamese").unwrap(), both.text.find("3,000").unwrap());
        assert!(a < b, "broad to specific: {}", both.text);
        let tight = instructions(&[person, project], 40, &texts()).unwrap();
        assert!(tight.text.contains("3,000") && !tight.text.contains("Vietnamese.\n"), "{}", tight.text);
        assert!(tight.text.contains("Left out for room:"), "{}", tight.text);
    }

    fn by(n: u64) -> (&'static str, String) {
        ("s-1", crate::store::rfc3339(1_796_833_789 + i64::try_from(n).unwrap()))
    }

    #[test]
    fn memory_is_remembered_shown_and_forgotten() {
        let file = crate::store::tests::tempdir().join("memory.md");
        assert_eq!(memory(&file, MEMORY_LIMIT, &texts()), None);
        let (out, told) = remember(&file, &json!({"text": "  likes   short chapters "}), by(0), &texts());
        assert!(!out.error);
        assert_eq!(told.as_deref(), Some("likes short chapters"));
        remember(&file, &json!({"text": "writes at night"}), by(1), &texts());
        let [a, b] = &entries(&file)[..] else { unreachable!() };
        assert_eq!((a.at.as_deref(), a.session.as_deref()), (Some("2026-12-09T16:29:49Z"), Some("s-1")));
        let shown = memory(&file, MEMORY_LIMIT, &texts()).unwrap();
        let want = format!("[{}] likes short chapters\n[{}] writes at night", a.id, b.id);
        assert!(shown.text.ends_with(&want), "{}", shown.text);
        let tight = memory(&file, 30, &texts()).unwrap();
        assert!(tight.text.ends_with("writes at night") && !tight.text.contains("short"), "{}", tight.text);
        let (_, gone) = forget(&file, &json!({"id": a.id}), &texts());
        assert_eq!(gone.as_deref(), Some("likes short chapters"));
        assert_eq!(remove(&file, &b.id).unwrap().map(|e| e.text).as_deref(), Some("writes at night"));
        assert_eq!(entries(&file), Vec::<MemoryEntry>::new());
    }

    #[test]
    fn an_id_from_an_older_prompt_removes_that_entry_or_none() {
        let file = crate::store::tests::tempdir().join("memory.md");
        for (n, t) in ["one", "two", "three"].into_iter().enumerate() {
            remember(&file, &json!({"text": t}), by(n as u64), &texts());
        }
        let ids: Vec<String> = entries(&file).into_iter().map(|e| e.id).collect();
        forget(&file, &json!({"id": ids[0]}), &texts());
        let (_, gone) = forget(&file, &json!({"id": format!("[{}]", ids[2])}), &texts());
        assert_eq!(gone.as_deref(), Some("three"), "the prompt's id still names its entry after another is gone");
        let (out, gone) = forget(&file, &json!({"id": ids[0]}), &texts());
        assert!(out.error && gone.is_none(), "a gone id removes nothing");
        assert_eq!(entries(&file).into_iter().map(|e| e.text).collect::<Vec<_>>(), ["two"]);
    }

    #[test]
    fn a_file_written_before_notes_is_read_listed_and_deleted_from() {
        let file = crate::store::tests::tempdir().join("memory.md");
        std::fs::write(&file, "- likes short chapters\n- writes at night\n").unwrap();
        let old = entries(&file);
        assert_eq!(
            old[0],
            MemoryEntry {
                id: id_of("likes short chapters"),
                text: "likes short chapters".into(),
                at: None,
                session: None
            }
        );
        remember(&file, &json!({"text": "drinks tea"}), by(0), &texts());
        assert_eq!(remove(&file, &old[0].id).unwrap().map(|e| e.text).as_deref(), Some("likes short chapters"));
        let left = std::fs::read_to_string(&file).unwrap();
        assert!(left.starts_with("- writes at night\n- drinks tea <!-- at="), "{left}");
        assert_eq!(entries(&file)[0].id, old[1].id, "an id stays while its entry does");
    }

    #[test]
    fn sessions_writing_at_once_lose_no_entry() {
        let file = crate::store::tests::tempdir().join("memory.md");
        let writers: Vec<_> = (0..8)
            .map(|n| {
                let file = file.clone();
                std::thread::spawn(move || remember(&file, &json!({"text": format!("entry {n}")}), by(n), &texts()))
            })
            .collect();
        for w in writers {
            assert!(!w.join().unwrap().0.error);
        }
        assert_eq!(entries(&file).len(), 8);
        assert!(!sibling(&file, "new").exists(), "no half-written file is left");
    }
}
