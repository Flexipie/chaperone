use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use chaperone_core::slot::{self, Entry, Held, LONG_WAIT};

fn take(dir: &Path, entry: Entry) -> Held {
    slot::take(dir, &entry, |_, _| {}).unwrap().unwrap()
}

fn wait_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.unwrap().file_name().into_string().ok())
        .filter(|n| n.starts_with("wait-"))
        .collect();
    names.sort();
    names
}

/// The waiting lines a waiter for `entry` says, sent as they come, while
/// `dir`'s one slot is held.
fn waiter(dir: &Path, entry: Entry) -> (thread::JoinHandle<Held>, mpsc::Receiver<(String, bool)>) {
    let (tx, rx) = mpsc::channel();
    let dir = dir.to_path_buf();
    let handle = thread::spawn(move || {
        let tell = |q: &slot::Queue, long: bool| {
            let _ = tx.send((q.waiting_line(&entry, long), long));
        };
        slot::take(&dir, &entry, tell).unwrap().unwrap()
    });
    (handle, rx)
}

/// A ticket is never handed out twice, even once its wait file is gone,
/// so no scanner removes a later waiter's file by a reused name.
#[test]
fn a_ticket_is_never_reused() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("limit"), "1").unwrap();
    let holder = take(d, Entry::new("h".into(), "hold".into()));
    let (first, rx) = waiter(d, Entry::new("a".into(), "first".into()));
    rx.recv().unwrap();
    assert_eq!(wait_files(d), [format!("wait-{:020}", 2)]);
    drop(holder);
    let first = first.join().unwrap();
    assert!(wait_files(d).is_empty());
    let (second, rx) = waiter(d, Entry::new("b".into(), "second".into()));
    rx.recv().unwrap();
    assert_eq!(wait_files(d), [format!("wait-{:020}", 3)]);
    drop(first);
    drop(second.join().unwrap());
}

/// A waiter says whom it waits for and who is ahead, and once its wait
/// passes `LONG_WAIT`, says so.
#[test]
fn a_waiter_says_who_is_ahead_and_a_long_wait() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("limit"), "1").unwrap();
    let holder = take(d, Entry::new("h".into(), "hold".into()));
    let (first, rx1) = waiter(d, Entry::new("a".into(), "first".into()));
    assert_eq!(
        rx1.recv().unwrap(),
        (
            "chaperone: a waits for a heavy slot, held by h `hold`".into(),
            false
        )
    );
    let mut late = Entry::new("b".into(), "second".into());
    late.since_ms -= LONG_WAIT.as_millis() as u64 + 1000;
    let (second, rx2) = waiter(d, late);
    let line = "chaperone: b waits for a heavy slot for 10 minutes or more, held by h `hold`; \
                behind a `first`";
    assert_eq!(
        rx2.recv_timeout(Duration::from_secs(10)).unwrap(),
        (line.into(), true)
    );
    drop(holder);
    drop(first.join().unwrap());
    drop(second.join().unwrap());
    assert!(rx2.iter().all(|(_, long)| !long), "said a long wait twice");
}

/// A waiter whose repo holds a slot waits though one is free, and a
/// waiter for another repo behind it takes the free slot.
#[test]
fn one_slot_at_a_time_per_repo() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("limit"), "2").unwrap();
    let on = |repo: &str, lane: &str| Entry {
        repo: Some(repo.into()),
        ..Entry::new(lane.into(), "test".into())
    };
    let holder = take(d, on("acme", "h"));
    let (same, rx) = waiter(d, on("acme", "a"));
    let line =
        "chaperone: a waits for a heavy slot (one at a time on acme), held by h `test` on acme";
    assert_eq!(rx.recv().unwrap(), (line.into(), false));
    let other = take(d, on("other", "b"));
    assert!(!same.is_finished());
    drop(holder);
    drop(same.join().unwrap());
    drop(other);
}
