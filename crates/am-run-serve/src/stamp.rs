//! What tells, without reading the runs, that one may have moved.

use std::path::Path;
use std::time::SystemTime;

/// Equal to the one before while nothing can have changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stamp {
    files: Vec<Option<(u64, Option<SystemTime>)>>,
    marks: Vec<u64>,
}

impl Stamp {
    /// The same for a harness that has its own count of changes.
    #[must_use]
    pub fn mark(mut self, mark: u64) -> Stamp {
        self.marks.push(mark);
        self
    }

    /// The same with the size and the time of the file at `path`, which may be missing.
    #[must_use]
    pub fn file(mut self, path: &Path) -> Stamp {
        self.files.push(std::fs::metadata(path).ok().map(|meta| (meta.len(), meta.modified().ok())));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::Stamp;

    #[test]
    fn a_stamp_moves_with_a_file_and_with_a_mark() {
        let file = std::env::temp_dir().join(format!("am-run-serve-stamp-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let stamp = || Stamp::default().file(&file).mark(1);
        let missing = stamp();
        std::fs::write(&file, "a").unwrap();
        let written = stamp();
        assert!(missing != written && written == stamp() && written != Stamp::default().file(&file).mark(2));
        std::fs::write(&file, "ab").unwrap();
        assert_ne!(written, stamp());
        let _ = std::fs::remove_file(&file);
    }
}
