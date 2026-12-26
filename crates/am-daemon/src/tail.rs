//! The end of a file that grows.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

/// What ends a line that was cut.
const CUT: char = '…';

/// Follows a file of lines from its end. A line still being written is told once it is whole; a file that is not there yet
/// is empty.
#[derive(Debug)]
pub struct Tail {
    path: PathBuf,
    /// The most bytes read at once.
    chunk: usize,
    /// The longest line told, in bytes.
    line: usize,
    /// The file read last, by device and number.
    file: Option<(u64, u64)>,
    /// Where the next line begins.
    offset: u64,
    /// The rest of a line longer than a whole read is passed over.
    passing: bool,
}

/// The last lines of a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Last {
    /// The lines, the oldest first.
    pub lines: Vec<String>,
    /// The file holds older ones.
    pub more: bool,
}

/// What happened to a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Told {
    /// Lines were added; at least one.
    Added(Vec<String>),
    /// Another file is there now, or this one was shortened: its last lines, in place of all that was told.
    Again(Last),
}

impl Tail {
    /// The end of the file at `path`: at most `chunk` bytes of it are read at once, and a line longer than `line` bytes is cut.
    #[must_use]
    pub fn new(path: PathBuf, chunk: usize, line: usize) -> Tail {
        Tail { path, chunk: chunk.max(1), line, file: None, offset: 0, passing: false }
    }

    /// The last lines of the file, at most `count`; what is added after them comes from [`Tail::next`].
    pub fn last(&mut self, count: usize) -> Last {
        self.file = None;
        (self.offset, self.passing) = (0, false);
        self.open().and_then(|(file, id, len)| self.read_last(file, id, len, count)).unwrap_or_default()
    }

    /// What happened to the file since the last look, one chunk at a time: ask again until there is nothing. After a new
    /// beginning at most `count` last lines are told.
    pub fn next(&mut self, count: usize) -> Option<Told> {
        let (mut file, id, len) = self.open()?;
        if self.file.is_some_and(|known| known != id) || len < self.offset {
            return self.read_last(file, id, len, count).map(Told::Again);
        }
        self.file = Some(id);
        while self.offset < len {
            let bytes = read(&mut file, self.offset, self.chunk)?;
            let Some(end) = bytes.iter().rposition(|b| *b == b'\n').map(|at| at + 1) else {
                if bytes.len() < self.chunk {
                    return None;
                }
                // a line longer than a read: its beginning is told, the rest is not
                let told = (!self.passing).then(|| Told::Added(vec![self.text(&bytes)]));
                self.offset += bytes.len() as u64;
                self.passing = true;
                if told.is_some() {
                    return told;
                }
                continue;
            };
            self.offset += end as u64;
            let mut lines = self.lines(&bytes[..end]);
            if std::mem::take(&mut self.passing) {
                lines.remove(0);
            }
            if !lines.is_empty() {
                return Some(Told::Added(lines));
            }
        }
        None
    }

    fn open(&self) -> Option<(File, (u64, u64), u64)> {
        let file = File::open(&self.path).ok()?;
        let now = file.metadata().ok()?;
        Some((file, (now.dev(), now.ino()), now.len()))
    }

    fn read_last(&mut self, mut file: File, id: (u64, u64), len: u64, count: usize) -> Option<Last> {
        let start = len.saturating_sub(self.chunk as u64);
        let bytes = read(&mut file, start, self.chunk)?;
        self.file = Some(id);
        let begin = if start == 0 { Some(0) } else { bytes.iter().position(|b| *b == b'\n').map(|at| at + 1) };
        let Some(begin) = begin else {
            (self.offset, self.passing) = (start + bytes.len() as u64, true);
            return Some(Last { lines: Vec::new(), more: true });
        };
        let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
        (self.offset, self.passing) = (start + end as u64, false);
        let mut lines = if begin < end { self.lines(&bytes[begin..end]) } else { Vec::new() };
        let older = lines.len().saturating_sub(count);
        lines.drain(..older);
        Some(Last { lines, more: start > 0 || older > 0 })
    }

    /// The lines of `bytes`, which end with a line end.
    fn lines(&self, bytes: &[u8]) -> Vec<String> {
        bytes.strip_suffix(b"\n").unwrap_or(bytes).split(|b| *b == b'\n').map(|line| self.text(line)).collect()
    }

    fn text(&self, line: &[u8]) -> String {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let mut text = String::from_utf8_lossy(&line[..line.len().min(self.line + 4)]).into_owned();
        if line.len() > self.line {
            let mut end = self.line.min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push(CUT);
        }
        text
    }
}

/// At most `most` bytes of `file` from `offset`.
fn read(file: &mut File, offset: u64, most: usize) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = Vec::new();
    file.take(most as u64).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}
