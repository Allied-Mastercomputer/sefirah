//! One daemon per state folder, found by its clients; its log; and a file followed as it grows.

#![allow(clippy::unwrap_used, clippy::panic, reason = "test code: a failure is the test's report")]

use am_daemon::{running, running_pid, Daemon, DaemonError, DaemonFiles, Last, Tail, Told};
use am_host_util::SystemClock;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

fn folder() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("am-daemon-tests-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A state folder that is not there yet.
fn state() -> PathBuf {
    folder().join("state")
}

fn claim(state: &Path) -> Result<Daemon, DaemonError> {
    Daemon::claim(state, Arc::new(SystemClock))
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn one_daemon_at_a_time_and_its_clients_find_it() {
    let state = state();
    assert_eq!((running(&state), running_pid(&state)), (None, None));
    let daemon = claim(&state).unwrap();
    // it is the daemon already, and does not answer yet
    assert_eq!((running(&state), running_pid(&state)), (None, Some(std::process::id())));
    daemon.announce("http://127.0.0.1:7000", "s3cret").unwrap();
    let found = running(&state).unwrap();
    assert_eq!(
        (found.url.as_str(), found.token.as_str(), found.pid),
        ("http://127.0.0.1:7000", "s3cret", std::process::id())
    );
    assert!(!format!("{found:?}{daemon:?}").contains("s3cret"));
    let refused = claim(&state).unwrap_err();
    assert_eq!(refused.to_string(), format!("the daemon runs already (pid {})", std::process::id()));
    drop(daemon);
    assert_eq!((running(&state), running_pid(&state)), (None, None));
    assert!(!DaemonFiles::of(&state).connect.exists());
    claim(&state).unwrap();
}

#[test]
fn a_harness_with_other_folders_has_a_daemon_of_its_own() {
    let (one, other) = (state(), state());
    let first = claim(&one).unwrap();
    first.announce("http://127.0.0.1:7000", "a").unwrap();
    let second = claim(&other).unwrap();
    second.announce("http://127.0.0.1:7001", "b").unwrap();
    assert_eq!(running(&one).unwrap().url, "http://127.0.0.1:7000");
    assert_eq!(running(&other).unwrap().url, "http://127.0.0.1:7001");
}

#[test]
fn what_a_killed_daemon_left_is_not_believed() {
    let state = state();
    let files = DaemonFiles::of(&state);
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(&files.lock, "4242\n").unwrap();
    std::fs::write(&files.connect, r#"{"url":"http://127.0.0.1:7000","token":"old","pid":4242}"#).unwrap();
    assert_eq!((running(&state), running_pid(&state)), (None, None));
    let _daemon = claim(&state).unwrap();
    assert_eq!((running(&state), running_pid(&state)), (None, Some(std::process::id())));
}

#[test]
fn clients_that_look_do_not_keep_a_daemon_from_starting() {
    let state = state();
    drop(claim(&state).unwrap());
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lookers: Vec<_> = (0..2)
        .map(|_| {
            let (state, stop) = (state.clone(), Arc::clone(&stop));
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let _ = running_pid(&state);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            })
        })
        .collect();
    for _ in 0..20 {
        claim(&state).unwrap();
    }
    stop.store(true, Ordering::Relaxed);
    for looker in lookers {
        looker.join().unwrap();
    }
}

#[test]
fn only_the_owner_reads_the_files_and_the_token_stays_out_of_the_log() {
    let state = state();
    let files = DaemonFiles::of(&state);
    std::fs::create_dir_all(files.log.parent().unwrap()).unwrap();
    std::fs::write(&files.log, "from before\n").unwrap();
    let daemon = claim(&state).unwrap();
    daemon.announce("http://127.0.0.1:7000", "s3cret").unwrap();
    for file in [&files.lock, &files.connect, &files.log] {
        assert_eq!(mode(file), 0o600, "{}", file.display());
    }
    daemon.log().note("open http://127.0.0.1:7000/connect?token=s3cret\nthen read");
    daemon.log().clone().note("Đêm");
    let text = std::fs::read_to_string(&files.log).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert_eq!(lines[0], "from before");
    assert!(lines[1].ends_with(" open http://127.0.0.1:7000/connect?token=…"), "{text}");
    assert!(lines[2].ends_with(" then read") && lines[2].starts_with("20"), "{text}");
    assert!(lines[3].ends_with(" Đêm"), "{text}");
}

#[test]
fn a_large_log_makes_room() {
    let state = state();
    let files = DaemonFiles::of(&state);
    std::fs::create_dir_all(files.log.parent().unwrap()).unwrap();
    std::fs::write(&files.log, vec![b'x'; 5 * 1024 * 1024 + 1]).unwrap();
    let daemon = claim(&state).unwrap();
    daemon.log().note("new");
    assert!(std::fs::read_to_string(daemon.log().path()).unwrap().ends_with(" new\n"));
    assert_eq!(std::fs::metadata(files.log.with_extension("log.1")).unwrap().len(), 5 * 1024 * 1024 + 1);
}

struct Growing(PathBuf);

impl Growing {
    fn new() -> Growing {
        Growing(folder().join("a.log"))
    }

    fn add(&self, bytes: &[u8]) {
        OpenOptions::new().create(true).append(true).open(&self.0).unwrap().write_all(bytes).unwrap();
    }

    fn tail(&self, chunk: usize, line: usize) -> Tail {
        Tail::new(self.0.clone(), chunk, line)
    }
}

fn added(lines: &[&str]) -> Told {
    Told::Added(lines.iter().map(ToString::to_string).collect())
}

fn last(lines: &[&str], more: bool) -> Last {
    Last { lines: lines.iter().map(ToString::to_string).collect(), more }
}

#[test]
fn a_line_is_told_once_it_is_whole() {
    let file = Growing::new();
    let mut tail = file.tail(1000, 100);
    assert_eq!(tail.last(10), last(&[], false));
    assert_eq!(tail.next(10), None);
    file.add(b"one\r\ntw");
    assert_eq!(tail.next(10), Some(added(&["one"])));
    assert_eq!(tail.next(10), None);
    let night = "o \u{110}\u{ea}m\n".as_bytes();
    file.add(&night[..3]);
    assert_eq!(tail.next(10), None);
    file.add(&night[3..]);
    file.add(b"\nfour\n");
    assert_eq!(tail.next(10), Some(added(&["two \u{110}\u{ea}m", "", "four"])));
    assert_eq!(tail.next(10), None);
}

#[test]
fn the_last_lines_say_whether_there_are_older_ones() {
    let file = Growing::new();
    file.add(b"one\ntwo\nthree\nfo");
    let mut tail = file.tail(1000, 100);
    assert_eq!(tail.last(3), last(&["one", "two", "three"], false));
    assert_eq!(tail.last(2), last(&["two", "three"], true));
    assert_eq!(tail.last(0), last(&[], true));
    file.add(b"ur\n");
    assert_eq!(tail.next(2), Some(added(&["four"])));
    // fewer bytes than the lines asked for: the cut line at the start is left out, a whole one is not
    assert_eq!(file.tail(8, 100).last(10), last(&["four"], true));
    assert_eq!(file.tail(12, 100).last(10), last(&["three", "four"], true));
}

#[test]
fn a_file_begun_anew_is_told_again() {
    let file = Growing::new();
    file.add(b"one\ntwo\n");
    let mut tail = file.tail(1000, 100);
    tail.last(10);
    std::fs::write(&file.0, "new\n").unwrap();
    assert_eq!(tail.next(10), Some(Told::Again(last(&["new"], false))));
    std::fs::rename(&file.0, file.0.with_extension("1")).unwrap();
    assert_eq!(tail.next(10), None);
    file.add(b"a longer one\nthan before\n");
    assert_eq!(tail.next(1), Some(Told::Again(last(&["than before"], true))));
    assert_eq!(tail.next(1), None);
}

#[test]
fn long_lines_are_cut_and_much_comes_in_parts() {
    let file = Growing::new();
    let mut tail = file.tail(16, 6);
    tail.last(10);
    file.add("\u{111}\u{111}\u{111}\u{111}\nabcdef\nabcdefg\n".as_bytes());
    assert_eq!(tail.next(10), Some(added(&["\u{111}\u{111}\u{111}…", "abcdef"])));
    assert_eq!(tail.next(10), Some(added(&["abcdef…"])));
    // longer than a whole read
    file.add(&[b'x'; 50]);
    assert_eq!(tail.next(10), Some(added(&["xxxxxx…"])));
    assert_eq!(tail.next(10), None);
    file.add(b"xx\nend\n");
    assert_eq!(tail.next(10), Some(added(&["end"])));
    assert_eq!(tail.next(10), None);
    file.add(&[b'y'; 50]);
    assert_eq!(file.tail(16, 6).last(10), last(&[], true));
}
