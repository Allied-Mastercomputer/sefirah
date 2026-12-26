//! A session's journal: one JSON record per line, appended and never edited in place. Events are what clients see,
//! numbered by a consecutive `seq` from 0; messages are what the model sees, each tagged with the number of events
//! told before it, so a cut at a seq cuts both. The model's history is rebuilt from the messages alone.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use am_backend_proto::Message;
use am_session_proto::SessionEvent;
use serde::{Deserialize, Serialize};

use super::meta::replace;
use super::StoreError;
use crate::views::Entry;

/// One line of a journal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Record {
    /// An event clients see, with its place and when it was told.
    Event { seq: u64, at: String, event: SessionEvent },
    /// A message the model sees; `after` events were told before it.
    Message { after: u64, message: Message },
    /// The history was compacted: from here on the model sees `summary`, then the newest `kept` messages before it.
    /// The messages it stands for stay in the journal.
    Compacted { after: u64, summary: Message, kept: usize },
}

/// A journal as read: its records in order, and whether a torn last line was dropped.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    pub records: Vec<Record>,
    pub torn: bool,
}

impl Loaded {
    /// The events, in order.
    #[must_use]
    pub fn entries(&self) -> Vec<Entry> {
        self.records
            .iter()
            .filter_map(|r| match r {
                Record::Event { seq, at, event } => Some(Entry { seq: *seq, at: at.clone(), event: event.clone() }),
                Record::Message { .. } | Record::Compacted { .. } => None,
            })
            .collect()
    }

    /// The model's history: the messages in order, each compaction standing in for those before its kept ones.
    #[must_use]
    pub fn messages(&self) -> Vec<Message> {
        let mut out = Vec::new();
        for record in &self.records {
            match record {
                Record::Message { message, .. } => out.push(message.clone()),
                Record::Compacted { summary, kept, .. } => {
                    let from = out.len().saturating_sub(*kept);
                    out.splice(..from, [summary.clone()]);
                }
                Record::Event { .. } => {}
            }
        }
        out
    }
}

/// Read the journal at `path` (a missing file is an empty journal). A last line cut short by a crash is dropped, and
/// cut off the file when `mend` is set; any other line that does not parse, or an event out of order, is an error
/// that names the file and the line, and nothing is changed.
///
/// # Errors
/// The file cannot be read, or a line is broken.
pub(crate) fn load(path: &Path, mend: bool) -> Result<Loaded, StoreError> {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Loaded::default()),
        Err(e) => return Err(StoreError::io(path, e)),
    };
    let corrupt = |line: usize, why: String| StoreError::Corrupt { path: path.to_path_buf(), line, why };
    let mut out = Loaded::default();
    let mut events = 0u64;
    let mut start = 0;
    let mut line = 0;
    while start < data.len() {
        let end = data[start..].iter().position(|&b| b == b'\n').map(|i| start + i);
        line += 1;
        let raw = &data[start..end.unwrap_or(data.len())];
        let begin = start;
        start = end.map_or(data.len(), |e| e + 1);
        if raw.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let parsed = std::str::from_utf8(raw)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<Record>(s).map_err(|e| e.to_string()))
            .and_then(|record| match &record {
                Record::Event { seq, .. } if *seq != events => Err(format!("event {seq} where {events} was expected")),
                _ => Ok(record),
            });
        match (parsed, end) {
            (Ok(record), _) => {
                if matches!(record, Record::Event { .. }) {
                    events += 1;
                }
                out.records.push(record);
            }
            (Err(_), None) => {
                out.torn = true;
                if mend {
                    cut_back(path, begin as u64)?;
                }
            }
            (Err(why), Some(_)) => return Err(corrupt(line, why)),
        }
    }
    Ok(out)
}

/// Cut the file at `path` to its first `len` bytes.
fn cut_back(path: &Path, len: u64) -> Result<(), StoreError> {
    let f = OpenOptions::new().write(true).open(path).map_err(|e| StoreError::io(path, e))?;
    f.set_len(len).and_then(|()| f.sync_data()).map_err(|e| StoreError::io(path, e))
}
/// The records of a cut at event `at`: events up to and including it, and the messages written before the event after
/// it.
#[must_use]
pub(crate) fn cut(records: &[Record], at: u64) -> Vec<Record> {
    records
        .iter()
        .filter(|r| match r {
            Record::Event { seq, .. } => *seq <= at,
            Record::Message { after, .. } | Record::Compacted { after, .. } => *after <= at + 1,
        })
        .cloned()
        .collect()
}

/// Replace the journal at `path` with `records`.
///
/// # Errors
/// It cannot be written.
pub(crate) fn rewrite(path: &Path, records: &[Record]) -> Result<(), StoreError> {
    let mut data = Vec::new();
    for r in records {
        data.extend(line(r));
    }
    replace(path, &data)
}

fn line(record: &Record) -> Vec<u8> {
    let mut out = serde_json::to_vec(record).unwrap_or_default();
    out.push(b'\n');
    out
}

/// A journal open for appending.
#[derive(Debug)]
pub(crate) struct Journal {
    path: PathBuf,
    file: File,
    /// The length of the file up to its last whole record.
    len: u64,
}

impl Journal {
    /// The journal at `path`, created when missing; a last line without its newline gets one.
    ///
    /// # Errors
    /// It cannot be opened.
    pub(crate) fn open(path: &Path) -> Result<Journal, StoreError> {
        let mut file =
            OpenOptions::new().create(true).append(true).read(true).open(path).map_err(|e| StoreError::io(path, e))?;
        let mut len = file.metadata().map_err(|e| StoreError::io(path, e))?.len();
        if len > 0 {
            use std::io::{Read as _, Seek as _, SeekFrom};
            let mut last = [0u8; 1];
            file.seek(SeekFrom::Start(len - 1))
                .and_then(|_| file.read_exact(&mut last))
                .map_err(|e| StoreError::io(path, e))?;
            if last[0] != b'\n' {
                file.write_all(b"\n").map_err(|e| StoreError::io(path, e))?;
                len += 1;
            }
        }
        Ok(Journal { path: path.to_path_buf(), file, len })
    }

    /// Append `record` (written at once; durable after the next [`Journal::sync`]). A write that fails part way is
    /// cut off again, so the file still ends with its last whole record.
    ///
    /// # Errors
    /// The write failed.
    pub(crate) fn append(&mut self, record: &Record) -> Result<(), StoreError> {
        let bytes = line(record);
        if let Err(e) = self.file.write_all(&bytes) {
            self.cut_partial();
            return Err(StoreError::io(&self.path, e));
        }
        self.len += bytes.len() as u64;
        Ok(())
    }

    /// Cut off whatever a failed append left after the last whole record.
    fn cut_partial(&mut self) {
        if let Err(e) = self.file.set_len(self.len) {
            tracing::warn!(path = %self.path.display(), "a part-written record could not be cut off: {e}");
        }
    }

    /// Make every appended record durable.
    ///
    /// # Errors
    /// The sync failed.
    pub(crate) fn sync(&mut self) -> Result<(), StoreError> {
        self.file.sync_data().map_err(|e| StoreError::io(&self.path, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_session_proto::{SessionState, TurnOutcome};

    fn event(seq: u64, event: SessionEvent) -> Record {
        Record::Event { seq, at: "2026-12-09T00:00:00Z".into(), event }
    }

    fn sample() -> Vec<Record> {
        vec![
            event(0, SessionEvent::Prompt { text: "在吗".into() }),
            Record::Message { after: 1, message: Message::user("在吗") },
            event(1, SessionEvent::Text { text: "在".into() }),
            Record::Message { after: 2, message: Message::user("回答") },
            event(2, SessionEvent::TurnEnd { outcome: TurnOutcome::Done }),
            event(3, SessionEvent::State { state: SessionState::Idle }),
        ]
    }

    fn written(records: &[Record]) -> PathBuf {
        let path = super::super::tests::tempdir().join("journal.jsonl");
        let mut j = Journal::open(&path).unwrap();
        for r in records {
            j.append(r).unwrap();
        }
        j.sync().unwrap();
        path
    }

    #[test]
    fn records_round_trip() {
        let path = written(&sample());
        let loaded = load(&path, false).unwrap();
        assert_eq!(loaded.records, sample());
        assert!(!loaded.torn);
        assert_eq!(loaded.entries().len(), 4);
        assert_eq!(loaded.messages().len(), 2);
    }

    #[test]
    fn a_compaction_stands_for_the_messages_before_its_kept_ones() {
        let mut records = sample();
        records.push(Record::Compacted { after: 4, summary: Message::user("要点"), kept: 1 });
        records.push(Record::Message { after: 4, message: Message::user("再问") });
        let loaded = load(&written(&records), false).unwrap();
        assert_eq!(loaded.messages(), [Message::user("要点"), Message::user("回答"), Message::user("再问")]);
        assert_eq!(loaded.entries().len(), 4);
        assert_eq!(cut(&records, 2), sample()[..5].to_vec(), "a cut before it drops it");
    }

    #[test]
    fn a_torn_last_line_is_dropped_and_mended() {
        let path = written(&sample());
        OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"kind\":\"ev").unwrap();
        let loaded = load(&path, false).unwrap();
        assert!(loaded.torn);
        assert_eq!(loaded.records, sample());
        load(&path, true).unwrap();
        assert!(!load(&path, false).unwrap().torn, "the torn line was cut off the file");
        let mut j = Journal::open(&path).unwrap();
        j.append(&event(4, SessionEvent::Prompt { text: "再来".into() })).unwrap();
        assert_eq!(load(&path, false).unwrap().records.len(), sample().len() + 1);
    }

    #[test]
    fn a_broken_line_inside_is_an_error_with_its_number_and_changes_nothing() {
        let path = written(&sample());
        let text = std::fs::read_to_string(&path).unwrap().replacen("\"seq\":1", "\"seq\":9", 1);
        std::fs::write(&path, &text).unwrap();
        let Err(StoreError::Corrupt { line, why, .. }) = load(&path, true) else { panic!("a corrupt journal") };
        assert_eq!(line, 3);
        assert!(why.contains("where 1 was expected"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "a corrupt journal is never cut");
        std::fs::write(&path, "garbage\n").unwrap();
        assert!(matches!(load(&path, false), Err(StoreError::Corrupt { line: 1, .. })));
    }

    #[test]
    fn a_part_written_record_is_cut_off_again() {
        let path = written(&sample());
        let mut j = Journal::open(&path).unwrap();
        // what a write that failed half way leaves behind
        OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"kind\":\"event\",\"seq\":4,\"at").unwrap();
        j.cut_partial();
        j.append(&event(4, SessionEvent::Prompt { text: "再来".into() })).unwrap();
        let loaded = load(&path, false).unwrap();
        assert_eq!((loaded.records.len(), loaded.torn), (sample().len() + 1, false));
    }

    #[test]
    fn a_cut_keeps_the_events_up_to_it_and_the_messages_before_the_next() {
        let kept = cut(&sample(), 1);
        assert_eq!(kept, sample()[..4].to_vec());
        let kept = cut(&sample(), 0);
        assert_eq!(kept, sample()[..2].to_vec());
        let path = written(&[]);
        rewrite(&path, &kept).unwrap();
        assert_eq!(load(&path, false).unwrap().records, kept);
    }

    #[test]
    fn a_missing_journal_is_empty() {
        let path = super::super::tests::tempdir().join("none.jsonl");
        assert_eq!(load(&path, false).unwrap(), Loaded::default());
    }
}
