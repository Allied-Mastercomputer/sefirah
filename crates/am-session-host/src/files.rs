//! The host's own call hook: the workspace's watched files before a call that may write, the files it changed after
//! (told as diffs), and their old text kept under the session's `undo/` so a revert can put it back.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use am_agent_loop::ToolOutput;
use am_backend_proto::ToolCall;
use am_session_proto::{Change, DiffRow, SessionEvent};
use serde::{Deserialize, Serialize};

use super::ports::{CallHook, Diff, Kept, SessionHandle, Watched};
use super::store::UNDO;

/// Rows of one file's diff told at most.
const MAX_ROWS: usize = 400;

/// The watched files of a workspace, by path relative to it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Before {
    files: BTreeMap<String, String>,
}

/// One file a call changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Changed {
    pub(crate) path: String,
    pub(crate) old: Option<String>,
    pub(crate) new: Option<String>,
}

/// What a revert puts back: a file's text before a call (none: the call made it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Undo {
    path: String,
    old: Option<String>,
}

/// The watched UTF-8 files of the workspace at `root`.
pub(crate) fn snapshot(root: &Path, watched: &dyn Watched) -> Before {
    let mut paths = Vec::new();
    walk(root, root, watched, &mut paths);
    let files = paths
        .into_iter()
        .filter_map(|p| {
            let rel = p.strip_prefix(root).ok()?.to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&p).ok()?;
            Some((rel, text))
        })
        .collect();
    Before { files }
}

fn walk(root: &Path, dir: &Path, watched: &dyn Watched, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        if kind.is_dir() {
            if watched.watched(&rel, 0) {
                walk(root, &path, watched, out);
            }
        } else if kind.is_file() && entry.metadata().is_ok_and(|m| watched.watched(&rel, m.len())) {
            out.push(path);
        }
    }
}

/// The files that differ from `before` now.
pub(crate) fn changes(root: &Path, watched: &dyn Watched, before: &Before) -> Vec<Changed> {
    let after = snapshot(root, watched);
    let paths: BTreeSet<&String> = before.files.keys().chain(after.files.keys()).collect();
    paths
        .into_iter()
        .filter_map(|p| {
            let (old, new) = (before.files.get(p), after.files.get(p));
            (old != new).then(|| Changed { path: p.clone(), old: old.cloned(), new: new.cloned() })
        })
        .collect()
}

/// Keep the old text of `changed` under `<session>/undo/`, stamped with `seq` (the first event after the call).
///
/// # Errors
/// The file cannot be written.
pub(crate) fn keep(session: &Path, seq: u64, changed: &[Changed]) -> std::io::Result<()> {
    let dir = session.join(UNDO);
    std::fs::create_dir_all(&dir)?;
    let kept: Vec<Undo> = changed.iter().map(|c| Undo { path: c.path.clone(), old: c.old.clone() }).collect();
    let mut n = 0;
    let path = loop {
        let path = dir.join(format!("{seq:020}-{n}.json"));
        if !path.exists() {
            break path;
        }
        n += 1;
    };
    std::fs::write(path, serde_json::to_vec(&kept).unwrap_or_default())
}

/// Put back, newest first, every file kept after event `at` into the workspace at `root`; the paths restored. The
/// undo records used are removed.
pub(crate) fn restore_after(session: &Path, root: Option<&Path>, at: u64) -> Vec<String> {
    let dir = session.join(UNDO);
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut records: Vec<(u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let seq = name.split('-').next()?.parse().ok()?;
            Some((seq, e.path()))
        })
        .filter(|(seq, _)| *seq > at)
        .collect();
    records.sort();
    let mut restored = BTreeSet::new();
    for (_, path) in records.into_iter().rev() {
        let kept: Vec<Undo> =
            std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if let Some(root) = root {
            for k in kept {
                match put_back(&root.join(&k.path), k.old.as_deref()) {
                    Ok(()) => {
                        restored.insert(k.path);
                    }
                    Err(e) => tracing::warn!("revert could not restore {}: {e}", k.path),
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }
    restored.into_iter().collect()
}

fn put_back(file: &Path, old: Option<&str>) -> std::io::Result<()> {
    match old {
        Some(text) => {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(file, text)
        }
        None => match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
}

/// At most [`MAX_ROWS`] rows, with a caption for the rest.
pub(crate) fn capped(mut rows: Vec<DiffRow>) -> Vec<DiffRow> {
    if rows.len() > MAX_ROWS {
        let more = rows.len() - MAX_ROWS;
        rows.truncate(MAX_ROWS);
        rows.push(DiffRow::new(Change::Hunk, format!("{more} more rows")));
    }
    rows
}

/// The hook that watches a session's workspace around each call that may write.
pub(crate) struct FilesHook {
    pub(crate) diff: Arc<dyn Diff>,
    pub(crate) watched: Arc<dyn Watched>,
}

impl CallHook for FilesHook {
    fn before(&self, session: &SessionHandle) -> Option<Kept> {
        let root = session.workspace()?;
        Some(Box::new(snapshot(root, self.watched.as_ref())))
    }

    fn after(&self, session: &SessionHandle, call: &ToolCall, _: &ToolOutput, kept: Option<Kept>) {
        let (Some(root), Some(kept)) = (session.workspace(), kept) else { return };
        let Ok(before) = kept.downcast::<Before>() else { return };
        let changed = changes(root, self.watched.as_ref(), &before);
        if changed.is_empty() {
            return;
        }
        if let Err(e) = keep(&session.folder(), session.next_seq(), &changed) {
            tracing::warn!(session = %session.id(), "undo record not kept: {e}");
        }
        let id = session.call(&call.id);
        for c in changed {
            let lines =
                capped(self.diff.rows(c.old.as_deref().unwrap_or_default(), c.new.as_deref().unwrap_or_default()));
            session.tell(SessionEvent::Diff { call: Some(id), path: c.path, lines });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::VisibleFiles;

    fn tempdir() -> PathBuf {
        super::super::store::tests::tempdir()
    }

    #[test]
    fn a_change_is_found_kept_and_restored() {
        let root = tempdir();
        let session = tempdir();
        let watched = VisibleFiles::default();
        std::fs::create_dir_all(root.join("text")).unwrap();
        std::fs::create_dir_all(root.join(".state")).unwrap();
        std::fs::write(root.join("text/001.md"), "一\n二\n").unwrap();
        std::fs::write(root.join(".state/s.json"), "{}").unwrap();
        let before = snapshot(&root, &watched);
        std::fs::write(root.join("text/001.md"), "一\n三\n").unwrap();
        std::fs::write(root.join("text/002.md"), "新\n").unwrap();
        std::fs::write(root.join(".state/s.json"), "{\"x\":1}").unwrap();
        let changed = changes(&root, &watched, &before);
        let paths: Vec<&str> = changed.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["text/001.md", "text/002.md"], "hidden folders are not watched");
        keep(&session, 7, &changed).unwrap();
        assert!(restore_after(&session, Some(&root), 7).is_empty(), "kept at 7 is not after 7");
        let restored = restore_after(&session, Some(&root), 6);
        assert_eq!(restored, ["text/001.md", "text/002.md"]);
        assert_eq!(std::fs::read_to_string(root.join("text/001.md")).unwrap(), "一\n二\n");
        assert!(!root.join("text/002.md").exists());
        assert!(restore_after(&session, Some(&root), 0).is_empty(), "an undo record is used once");
    }

    #[test]
    fn long_diffs_are_capped_with_a_caption() {
        let rows: Vec<DiffRow> = (0..500).map(|i| DiffRow::new(Change::Added, i.to_string())).collect();
        let cut = capped(rows);
        assert_eq!(cut.len(), MAX_ROWS + 1);
        assert_eq!(cut.last().unwrap().text, "100 more rows");
    }
}
