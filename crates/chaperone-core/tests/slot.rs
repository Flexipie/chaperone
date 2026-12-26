use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use chaperone_core::slot::{self, Entry, Held, LONG_WAIT, Queue, Rule};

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

fn job(repo: Option<&str>, rule: Option<Rule>, lane: &str) -> Entry {
    Entry {
        repo: repo.map(String::from),
        rule,
        ..Entry::new(lane.into(), "test".into())
    }
}

/// The lane that takes the next free slot, `held` and `waiting` each a repo
/// (`-` for none), `/` and its rule (none for an older chaperone's entry).
fn next(held: &[&str], waiting: &[&str]) -> Option<String> {
    let entry = |s: &&str| {
        let (repo, rule) = s.split_once('/').unwrap();
        let rule = match rule {
            "alone" => Some(Rule::Alone),
            "shares" => Some(Rule::Shares),
            _ => None,
        };
        job(Some(repo).filter(|r| *r != "-"), rule, s)
    };
    let queue = Queue {
        held: (0..).zip(held.iter().map(entry)).collect(),
        waiting: waiting.iter().map(entry).collect(),
        ..Queue::default()
    };
    queue.next().map(|i| queue.waiting[i].lane.clone())
}

#[test]
fn a_repo_that_holds_a_slot_lets_the_others_go_first() {
    let is = |held: &[&str], waiting: &[&str], who: Option<&str>| {
        assert_eq!(next(held, waiting).as_deref(), who, "{held:?} {waiting:?}");
    };
    // Whoever came first, another repo or none goes before a repo's second job.
    is(&["a/shares"], &["a/shares", "b/shares"], Some("b/shares"));
    is(&["a/shares"], &["b/shares", "a/shares"], Some("b/shares"));
    is(&["a/shares"], &["a/shares", "-/shares"], Some("-/shares"));
    is(&["a/shares"], &["a/shares", "b/alone"], Some("b/alone"));
    is(&["a/shares"], &["a/shares"], Some("a/shares"));
    is(&["a/alone"], &["a/shares"], Some("a/shares"));
    // Two repos that both hold one take the third in turn.
    let both = ["a/shares", "b/shares"];
    is(&both, &["b/shares", "a/shares"], Some("b/shares"));
    is(
        &both,
        &["b/shares", "a/shares", "c/shares"],
        Some("c/shares"),
    );
    // A job its own rule holds back holds back no one.
    let tests = ["a/shares", "b/alone"];
    is(&tests, &["b/alone", "a/shares"], Some("a/shares"));
    is(&["a/alone"], &["a/alone"], None);
    is(&["a/alone"], &["a/alone", "a/shares"], Some("a/shares"));
    // Its repo's `slot run` jobs do not starve a test run.
    is(&["a/shares"], &["a/alone", "a/shares"], Some("a/alone"));
    // An older chaperone's entry waits for any job of its repo.
    is(&["a/shares"], &["a/old", "a/shares"], Some("a/shares"));
    is(&["a/old"], &["a/alone"], None);
    is(&["a/shares"], &["a/shares", "-/old"], Some("-/old"));
}

/// In every order of arrival, a free slot is left only when each waiter is
/// held back, and an older chaperone, which reads the same files by its own
/// rule, takes it exactly when this one leaves it to it.
#[test]
fn old_and_new_waiters_agree_on_who_goes_next() {
    let kinds = [
        "a/alone", "a/shares", "a/old", "b/alone", "b/shares", "-/old",
    ];
    let repo = |s: &str| s.split('/').next().unwrap().to_string();
    let mut orders: Vec<Vec<&str>> = vec![vec![]];
    for _ in 0..3 {
        let longer = orders.iter().flat_map(|o| {
            let add = |k| [o.as_slice(), &[k]].concat();
            kinds.iter().map(move |k| add(*k))
        });
        let longer: Vec<_> = longer.collect();
        orders.extend(longer);
        orders.sort();
        orders.dedup();
    }
    let held = orders.iter().filter(|o| (1..3).contains(&o.len()));
    for held in held {
        let busy = |s: &str| repo(s) != "-" && held.iter().any(|h| repo(h) == repo(s));
        for waiting in orders.iter().filter(|o| !o.is_empty()) {
            let who = next(held, waiting);
            if who.is_none() {
                assert!(
                    waiting.iter().all(|w| busy(w) && !w.ends_with("shares")),
                    "{held:?} {waiting:?}"
                );
            }
            let old = waiting.iter().position(|w| !busy(w));
            if let Some(i) = old.filter(|i| waiting[*i].ends_with("old")) {
                assert_eq!(who.as_deref(), Some(waiting[i]), "{held:?} {waiting:?}");
            }
            if who.as_deref().is_some_and(|w| w.ends_with("old")) {
                assert!(old.is_some_and(|i| Some(waiting[i]) == who.as_deref()));
            }
        }
    }
}

/// With both slots held, the second job of a repo says whom it lets go
/// first, and takes a slot after it; alone, both of the repo's jobs hold one.
#[test]
fn a_second_job_waits_for_the_other_repo_behind_it() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let on = |repo: &str, lane: &str| job(Some(repo), Some(Rule::Shares), lane);
    let first = take(d, on("acme", "h"));
    let second = take(d, on("acme", "i"));
    let (third, rx) = waiter(d, on("acme", "a"));
    let held = "held by h `test` on acme, i `test` on acme";
    let line = format!("chaperone: a waits for a heavy slot (on acme), {held}");
    assert_eq!(rx.recv().unwrap(), (line.clone(), false));
    let (other, _rx) = waiter(d, on("other", "b"));
    let line = format!("{line}; lets b `test` on other go first");
    let told = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(told, (line, false));
    drop(first);
    let other = other.join().unwrap();
    assert!(!third.is_finished());
    drop(second);
    drop(third.join().unwrap());
    drop(other);
}
