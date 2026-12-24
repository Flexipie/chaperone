//! The work queue: its order, why an item waits, and what the write refuses.

mod common;

use chaperone_core::checks::MergedInput;
use chaperone_core::ledger::{Ledger, Refusal};
use chaperone_core::queue::{Elsewhere, LaneThere, QueueAdd, QueuedThere, Stop};
use chaperone_core::work::{ClaimInput, CreateInput, UpdateInput};
use common::{actor, assert_consistent};

/// A ledger with `queue run` switched on for o/r and o/s.
fn ledger() -> (tempfile::TempDir, std::path::PathBuf, Ledger) {
    let (dir, path, ledger) = common::ledger();
    for repo in ["o/r", "o/s"] {
        let on = ledger.queue_on(&actor("q"), repo.into(), "/checkout", 9, false);
        on.unwrap().unwrap();
    }
    (dir, path, ledger)
}

fn add(ledger: &Ledger, key: &str, after: &[&str]) -> Result<(), Refusal> {
    let add = QueueAdd {
        key: key.into(),
        after: after.iter().map(|k| k.to_string()).collect(),
        ..QueueAdd::default()
    };
    let written = ledger.queue_add(&actor("q"), &add, false).unwrap();
    written.map(drop)
}

fn limit(ledger: &Ledger, repo: Option<&str>, lanes: u32) {
    let repo = repo.map(String::from);
    let written = ledger.queue_limit(&actor("q"), repo, lanes, false);
    written.unwrap().unwrap();
}

fn create(ledger: &Ledger, key: &str) -> i64 {
    let input = CreateInput {
        title: "t".into(),
        source: Some("github".into()),
        source_id: Some(key.into()),
        repo: key.split_once('#').map(|(repo, _)| repo.into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let item = ledger.work_create(&actor("q"), &input, None, false);
    item.unwrap().unwrap().id
}

fn claim(ledger: &Ledger, id: i64) {
    let claimed = ledger.work_claim(&actor("w"), id, &ClaimInput::default(), None, false);
    claimed.unwrap().unwrap();
}

fn merge(ledger: &Ledger, id: i64, pr: &str) {
    let opened = UpdateInput {
        pr_ref: Some(pr.into()),
        ..UpdateInput::default()
    };
    let updated = ledger.work_update(&actor("w"), id, &opened, None, None, false);
    updated.unwrap().unwrap();
    let merged = MergedInput {
        work: id,
        pr: pr.into(),
        merge_sha: "abc1234".into(),
        head: "abc1235".into(),
        merged_at: common::AT.into(),
        patch_id: None,
    };
    ledger.work_merged(&actor("q"), &merged).unwrap().unwrap();
}

/// `(key, why it waits)` in queue order, "" for one that may start.
fn waits(ledger: &Ledger) -> Vec<(String, String)> {
    let items = ledger.queue().unwrap().items.into_iter();
    items
        .map(|i| (i.key, i.waiting.unwrap_or_default()))
        .collect()
}

fn why(ledger: &Ledger, key: &str) -> String {
    let found = waits(ledger).into_iter().find(|(k, _)| k == key);
    found.unwrap_or_else(|| panic!("{key} is not queued")).1
}

#[test]
fn a_key_is_queued_once_and_not_while_its_lane_runs() {
    let (_dir, path, ledger) = ledger();
    add(&ledger, "o/r#1", &[]).unwrap();
    add(&ledger, "o/r#2", &[]).unwrap();
    let twice = add(&ledger, "O/R#1", &[]).unwrap_err();
    assert!(matches!(twice, Refusal::Conflict { .. }), "{twice}");

    let id = create(&ledger, "O/r#1");
    claim(&ledger, id);
    assert_eq!(waits(&ledger).len(), 1, "the claim takes o/r#1 out");
    let running = add(&ledger, "o/r#1", &[]).unwrap_err();
    assert_eq!(
        running.to_string(),
        format!("o/r#1 is started: work item {id} is claimed")
    );

    let no_repo = add(&ledger, "CORE-1", &[]).unwrap_err();
    assert!(no_repo.to_string().contains("--repo"), "{no_repo}");
    assert!(add(&ledger, "not a key", &[]).is_err());
    assert_consistent(&path);
}

#[test]
fn a_blocker_holds_until_its_work_items_are_merged_or_done() {
    let (_dir, path, ledger) = ledger();
    limit(&ledger, None, 9);
    add(&ledger, "o/r#2", &["o/r#1"]).unwrap();
    let held = |why_not: &str| {
        assert_eq!(why(&ledger, "o/r#2"), format!("after o/r#1: {why_not}"));
    };
    held("not in the queue and never started");
    add(&ledger, "o/r#1", &[]).unwrap();
    held("still in the queue");

    let first = create(&ledger, "o/r#1");
    held(&format!("work item {first} is queued"));
    let cancelled = ledger.work_cancel(&actor("q"), first, None, None, None, false);
    cancelled.unwrap().unwrap();
    let removed = ledger.queue_remove(&actor("q"), "o/r#1", false);
    removed.unwrap().unwrap();
    held(&format!("work item {first} was cancelled"));

    let (second, third) = (create(&ledger, "O/R#1"), create(&ledger, "o/r#1"));
    claim(&ledger, second);
    held(&format!("work item {second} is claimed"));
    merge(&ledger, second, "o/r#10");
    held(&format!("work item {third} is queued"));
    claim(&ledger, third);
    merge(&ledger, third, "o/r#11");
    assert_eq!(why(&ledger, "o/r#2"), "");
    assert_consistent(&path);
}

#[test]
fn an_item_never_waits_for_itself() {
    let (_dir, _, ledger) = ledger();
    let refused = |key: &str, after: &[&str]| {
        let r = add(&ledger, key, after).unwrap_err();
        assert!(r.to_string().contains("wait for itself"), "{r}");
    };
    refused("o/r#1", &["O/R#1"]);
    add(&ledger, "o/r#2", &["o/r#1"]).unwrap();
    add(&ledger, "o/r#3", &["o/r#9", "O/r#2"]).unwrap();
    refused("o/r#1", &["o/r#3"]);
}

#[test]
fn limits_pass_over_a_full_repo_and_count_what_they_offer() {
    let (_dir, path, ledger) = ledger();
    for key in ["o/r#1", "o/r#2", "o/s#1", "o/s#2"] {
        add(&ledger, key, &[]).unwrap();
    }
    assert!(why(&ledger, "o/r#1").contains("no machine limit is set"));
    limit(&ledger, None, 0);
    assert_eq!(why(&ledger, "o/r#1"), "the machine is at its limit of 0");

    limit(&ledger, None, 2);
    limit(&ledger, Some("O/R"), 1);
    let expect = |rows: &[(&str, &str)]| {
        let rows: Vec<_> = rows
            .iter()
            .map(|(k, w)| (k.to_string(), w.to_string()))
            .collect();
        assert_eq!(waits(&ledger), rows);
    };
    let (repo_full, full) = (
        "o/r is at its limit of 1",
        "the machine is at its limit of 2",
    );
    expect(&[
        ("o/r#1", ""),
        ("o/r#2", repo_full),
        ("o/s#1", ""),
        ("o/s#2", full),
    ]);

    let moved = ledger.queue_move(&actor("q"), "o/s#2", Some("o/r#1"), false);
    moved.unwrap().unwrap();
    let moved = ledger.queue_move(&actor("q"), "o/r#1", None, false);
    moved.unwrap().unwrap();
    expect(&[
        ("o/s#2", ""),
        ("o/r#2", ""),
        ("o/s#1", full),
        ("o/r#1", repo_full),
    ]);
    assert_consistent(&path);
}

#[test]
fn a_key_that_is_not_queued_cannot_be_moved_or_removed() {
    let (_dir, _, ledger) = ledger();
    add(&ledger, "o/r#1", &[]).unwrap();
    let who = actor("q");
    for refused in [
        ledger.queue_move(&who, "o/r#9", None, false),
        ledger.queue_move(&who, "o/r#1", Some("o/r#9"), false),
        ledger.queue_remove(&who, "o/r#9", false),
    ] {
        let r = refused.unwrap().unwrap_err();
        assert_eq!(r.to_string(), "queue item o/r#9 not found");
    }
}

#[test]
fn a_lane_created_without_a_repo_counts_in_its_repo() {
    let (_dir, path, ledger) = ledger();
    limit(&ledger, None, 9);
    limit(&ledger, Some("o/r"), 1);
    let start = |source: &str, key: &str| {
        let input = CreateInput {
            title: "t".into(),
            source: Some(source.into()),
            source_id: Some(key.into()),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        let item = ledger.work_create(&actor("q"), &input, None, false);
        let item = item.unwrap().unwrap();
        assert_eq!(item.repo_slug, None);
        claim(&ledger, item.id);
        item.id
    };
    let tracker = QueueAdd {
        key: "CORE-1".into(),
        repo: Some("o/r".into()),
        ..QueueAdd::default()
    };
    let added = ledger.queue_add(&actor("q"), &tracker, false);
    added.unwrap().unwrap();
    add(&ledger, "o/r#2", &[]).unwrap();
    let full = "o/r is at its limit of 1";

    let queued = start("linear", "CORE-1");
    assert_eq!(why(&ledger, "o/r#2"), full);
    let cancelled = ledger.work_cancel(&actor("w"), queued, None, None, None, false);
    cancelled.unwrap().unwrap();
    assert_eq!(why(&ledger, "o/r#2"), "");
    start("github", "o/r#1");
    assert_eq!(why(&ledger, "o/r#2"), full);
    assert_consistent(&path);
}

#[test]
fn a_repo_that_is_not_on_holds_its_items_and_takes_no_room() {
    let (_dir, path, ledger) = ledger();
    limit(&ledger, None, 1);
    let off = ledger.queue_switch(&actor("q"), Some("O/R".into()), false, false);
    off.unwrap().unwrap();
    add(&ledger, "o/r#1", &[]).unwrap();
    add(&ledger, "o/s#1", &[]).unwrap();
    let held = why(&ledger, "o/r#1");
    assert!(held.starts_with("o/r is not switched on"), "{held}");
    assert_eq!(why(&ledger, "o/s#1"), "");
    assert_consistent(&path);
}

#[test]
fn ready_prs_at_the_cap_hold_their_repo_until_one_merges() {
    let (_dir, path, ledger) = ledger();
    limit(&ledger, None, 9);
    let on = ledger.queue_on(&actor("q"), "o/r".into(), "/checkout", 1, false);
    on.unwrap().unwrap();
    let id = create(&ledger, "o/r#1");
    claim(&ledger, id);
    let opened = UpdateInput {
        pr_ref: Some("o/r#10".into()),
        ..UpdateInput::default()
    };
    let updated = ledger.work_update(&actor("w"), id, &opened, None, None, false);
    updated.unwrap().unwrap();
    for key in ["o/r#2", "o/r#3", "o/s#1"] {
        add(&ledger, key, &[]).unwrap();
    }
    assert_eq!(why(&ledger, "o/r#2"), "");

    let ready = ledger.work_ready(&actor("owner"), id, Some(true), None, None, false);
    ready.unwrap().unwrap();
    let full = "its ready PRs are at the cap of 1";
    assert_eq!(why(&ledger, "o/r#2"), full);
    assert_eq!(why(&ledger, "o/r#3"), full);
    assert_eq!(why(&ledger, "o/s#1"), "");
    let stops = ledger.queue().unwrap().stops;
    let one = Stop {
        repo: Some("o/r".into()),
        key: None,
        why: full.into(),
    };
    assert_eq!(stops, [one]);

    merge(&ledger, id, "o/r#10");
    assert_eq!(why(&ledger, "o/r#2"), "");
    assert_eq!(ledger.queue().unwrap().stops, []);
    assert_consistent(&path);
}

fn there(key: &str, status: &str, merged: bool) -> LaneThere {
    LaneThere {
        machine: "server".into(),
        key: key.into(),
        work_id: 7,
        status: status.into(),
        step: "in review".into(),
        merged,
    }
}

#[test]
fn an_item_another_machine_has_waits_and_takes_no_slot() {
    let (_dir, _path, ledger) = ledger();
    limit(&ledger, None, 1);
    for key in ["o/r#1", "o/r#2", "o/r#3"] {
        add(&ledger, key, &[]).unwrap();
    }
    let added_at = ledger.queue().unwrap().items[1].added_at.clone();
    let queued = |key: &str, added_at: &str| QueuedThere {
        machine: "server".into(),
        key: key.into(),
        added_at: added_at.into(),
    };
    let elsewhere = Elsewhere {
        lanes: vec![
            there("O/R#1", "review", false),
            there("o/r#3", "done", false),
        ],
        queued: vec![queued("o/r#2", &added_at), queued("o/r#3", "9999")],
        unread: vec![],
    };
    let items = ledger.queue_with(&elsewhere).unwrap().items;
    let waiting: Vec<_> = items.iter().map(|i| i.waiting.as_deref()).collect();
    let lane = "in a lane on server: work item 7 is in review";
    assert_eq!(waiting, [Some(lane), Some("in the queue of server"), None]);
}

#[test]
fn a_blocker_clears_only_when_no_machine_has_it_open() {
    let (_dir, _path, ledger) = ledger();
    limit(&ledger, None, 9);
    add(&ledger, "o/r#2", &["o/r#1"]).unwrap();
    let why = |elsewhere: &Elsewhere| {
        let item = ledger.queue_with(elsewhere).unwrap().items.remove(0);
        item.waiting.unwrap_or_default()
    };
    let lanes = |lanes: &[LaneThere]| Elsewhere {
        lanes: lanes.to_vec(),
        ..Elsewhere::default()
    };
    let open = "after o/r#1: work item 7 on server is active";
    let active = there("o/r#1", "active", false);
    assert_eq!(why(&lanes(std::slice::from_ref(&active))), open);
    assert_eq!(why(&lanes(&[there("O/R#1", "review", true)])), "");
    assert_eq!(why(&lanes(&[there("o/r#1", "done", false)])), "");
    let unread = Elsewhere {
        unread: vec!["server not read: no route".into()],
        ..Elsewhere::default()
    };
    let never = "after o/r#1: not in the queue and never started; server not read: no route";
    assert_eq!(why(&unread), never);

    let id = create(&ledger, "o/r#1");
    claim(&ledger, id);
    merge(&ledger, id, "o/r#10");
    assert_eq!(why(&unread), "", "merged here");
    assert_eq!(why(&lanes(&[active])), open, "merged here, open there");
}
