//! The work queue: its order, why an item waits, and what the write refuses.

mod common;

use chaperone_core::bots::named;
use chaperone_core::checks::{AskInput, AttentionInput, MergedInput};
use chaperone_core::decide::Decide;
use chaperone_core::holds::Hold;
use chaperone_core::ledger::{Actor, Applied, EventKind, Evidence, Ledger, Mutation, Refusal};
use chaperone_core::orchestrators::Order;
use chaperone_core::queue::{
    Elsewhere, LaneThere, Level, Mark, QueueAdd, QueueItem, QueuedThere, SourceText, Stop, Told,
};
use chaperone_core::stats::Cohort;
use chaperone_core::why::Cause;
use chaperone_core::work::{ClaimInput, CreateInput, HandoffInput, UpdateInput};
use common::{actor, assert_consistent};
use serde_json::json;

/// A ledger with `queue run` switched on for o/r and o/s.
fn ledger() -> (tempfile::TempDir, std::path::PathBuf, Ledger) {
    let (dir, path, ledger) = common::ledger();
    for repo in ["o/r", "o/s"] {
        level(&ledger, repo, Level::Auto, Some(9));
    }
    (dir, path, ledger)
}

fn level(ledger: &Ledger, repo: &str, level: Level, ready_cap: Option<u32>) {
    let set = ledger.level_set(&agent("owner"), repo, level, "/checkout", ready_cap, false);
    set.unwrap().unwrap();
}

/// Straight to a lane, but in o/p, whose items are planned first.
fn add(ledger: &Ledger, key: &str, after: &[&str]) -> Result<(), Refusal> {
    let add = QueueAdd {
        key: key.into(),
        after: after.iter().map(|k| k.to_string()).collect(),
        ..QueueAdd::default()
    };
    let written = ledger.queue_add(&actor("q"), &add, false).unwrap();
    if written.is_ok() && !key.starts_with("o/p#") {
        let marked = ledger.queue_mark(&agent("owner"), key, Mark::Direct, false);
        marked.unwrap().unwrap();
    }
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

fn handed_back(ledger: &Ledger, id: i64) -> Result<(), String> {
    let queued = HandoffInput {
        summary: "s".into(),
        status: Some("queued".into()),
        next_action: Some("n".into()),
        ..HandoffInput::default()
    };
    let handed = ledger.work_handoff(&actor("w"), id, &queued, None, None, false);
    handed.unwrap().map(drop).map_err(|r| r.to_string())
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
    let drop = "(to drop the wait: `chaperone queue remove o/r#2 --after o/r#1`)";
    held(&format!(
        "not in the queue and never started; the next `queue run` asks GitHub {drop}"
    ));
    add(&ledger, "o/r#1", &[]).unwrap();
    held("still in the queue");

    let first = create(&ledger, "o/r#1");
    held(&format!("work item {first} is queued"));
    let cancelled = ledger.work_cancel(&actor("q"), first, None, None, None, false);
    cancelled.unwrap().unwrap();
    let removed = ledger.queue_remove(&actor("q"), "o/r#1", false);
    removed.unwrap().unwrap();
    held(&format!(
        "work item {first} was cancelled; the next `queue run` asks GitHub {drop}"
    ));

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
fn a_wait_alone_is_dropped_and_the_item_stays_as_it_was() {
    let (_dir, path, ledger) = ledger();
    limit(&ledger, None, 9);
    add(&ledger, "o/r#2", &["o/r#1", "CORE-1", "o/r#9"]).unwrap();
    add(&ledger, "o/r#3", &[]).unwrap();
    let before = first(&ledger);
    let drop = |key: &str, after: &[&str]| {
        let after: Vec<String> = after.iter().map(|k| k.to_string()).collect();
        let dropped = ledger.queue_unafter(&actor("q"), key, &after, false);
        dropped.unwrap().map(|_| ()).map_err(|r| r.to_string())
    };
    let not_waited_for = drop("o/r#2", &["o/r#1", "o/r#7"]).unwrap_err();
    assert!(not_waited_for.contains("o/r#7"), "{not_waited_for}");
    assert!(drop("o/r#8", &["o/r#1"]).unwrap_err().contains("o/r#8"));
    assert_eq!(first(&ledger).after, before.after, "refused whole");

    drop("O/R#2", &["O/r#1", "core-1"]).unwrap();
    let after = first(&ledger);
    assert_eq!(after.after, ["o/r#9"]);
    assert_eq!(
        (after.key.as_str(), after.added_at),
        ("o/r#2", before.added_at)
    );
    drop("o/r#2", &["o/r#9"]).unwrap();
    assert_eq!(why(&ledger, "o/r#2"), "", "still marked direct");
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
        "o/r is at its limit of 1: o/r#1 starts first",
        "the machine is at its limit of 2: o/r#1, o/s#1 start first",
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
        (
            "o/s#1",
            "the machine is at its limit of 2: o/s#2, o/r#2 start first",
        ),
        ("o/r#1", "o/r is at its limit of 1: o/r#2 starts first"),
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
    let queued = start("linear", "CORE-1");
    assert_eq!(
        why(&ledger, "o/r#2"),
        "o/r is at its limit of 1: CORE-1 works"
    );
    let cancelled = ledger.work_cancel(&actor("w"), queued, None, None, None, false);
    cancelled.unwrap().unwrap();
    assert_eq!(why(&ledger, "o/r#2"), "");
    start("github", "o/r#1");
    let full = "o/r is at its limit of 1: o/r#1 works";
    assert_eq!(why(&ledger, "o/r#2"), full);
    assert_consistent(&path);
}

#[test]
fn a_repo_that_is_not_on_holds_its_items_and_takes_no_room() {
    let (_dir, path, ledger) = ledger();
    limit(&ledger, None, 1);
    level(&ledger, "O/R", Level::Watch, None);
    add(&ledger, "o/r#1", &[]).unwrap();
    add(&ledger, "o/s#1", &[]).unwrap();
    let held = why(&ledger, "o/r#1");
    assert!(held.starts_with("o/r is at watch, so "), "{held}");
    assert_eq!(why(&ledger, "o/s#1"), "");
    assert_consistent(&path);
}

#[test]
fn ready_prs_at_the_cap_hold_their_repo_until_one_merges() {
    let (_dir, path, ledger) = ledger();
    limit(&ledger, None, 9);
    level(&ledger, "o/r", Level::Auto, Some(1));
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
    let full = "its ready PRs are at the cap of 1 (to change it: `chaperone queue level auto /checkout --ready <n>`)";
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
        ..Elsewhere::default()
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
    assert!(why(&unread).starts_with(never), "{}", why(&unread));
    let github = |is: Option<&str>, lanes: &[LaneThere]| Elsewhere {
        lanes: lanes.to_vec(),
        issues: [("o/r#1".into(), is.map(String::from))].into(),
        ..Elsewhere::default()
    };
    assert_eq!(why(&github(None, &[])), "", "completed");
    let holds = why(&github(Some("open on GitHub"), &[]));
    assert!(holds.contains("never started; open on GitHub (to drop"));
    let there_wins = github(None, std::slice::from_ref(&active));
    assert_eq!(why(&there_wins), open);

    let id = create(&ledger, "o/r#1");
    claim(&ledger, id);
    merge(&ledger, id, "o/r#10");
    assert_eq!(why(&unread), "", "merged here");
    assert_eq!(why(&lanes(&[active])), open, "merged here, open there");
}

fn stage(ledger: &Ledger) -> (&'static str, String) {
    let item = first(ledger);
    (item.stage, item.waiting.unwrap_or_default())
}

fn first(ledger: &Ledger) -> QueueItem {
    ledger.queue().unwrap().items.remove(0)
}

fn planned_repo() -> (tempfile::TempDir, std::path::PathBuf, Ledger, String) {
    let (dir, path, ledger) = ledger();
    limit(&ledger, None, 9);
    level(&ledger, "o/p", Level::Auto, Some(9));
    let started = ledger.orchestrator_start(&actor("q"), "o/p", None, "w");
    let session = started.unwrap().unwrap().payload.rest["session"].clone();
    add(&ledger, "o/p#1", &[]).unwrap();
    (dir, path, ledger, session.as_str().unwrap().into())
}

fn agent(name: &str) -> Actor {
    Actor {
        agent: Some(name.into()),
        ..actor("q")
    }
}

fn release(ledger: &Ledger, session: &str) {
    let who = Actor {
        session: Some(session.into()),
        ..agent("orchestrator")
    };
    let decided = ledger.orchestrator_decide(
        &who,
        "o/p",
        &first(ledger).thing(),
        "w",
        &Order::default(),
        false,
    );
    decided.unwrap().unwrap();
}

fn plan(ledger: &Ledger, approach: &str) {
    let body = format!("## slice 1: t  (o/p#1)\ndone when: it works\n\n{approach}\n");
    let (who, key) = (actor("q"), "o/p#1");
    let written = match ledger.spec_get(key, None).unwrap() {
        Ok(_) => ledger.spec_update(&who, key, &body, "w", None, None, false),
        Err(_) => ledger.spec_create(&who, key, None, &body, None, false),
    };
    written.unwrap().unwrap();
}

fn work_item(ledger: &Ledger) -> i64 {
    let input = CreateInput {
        title: "t".into(),
        source: Some("github".into()),
        source_id: Some("o/p#1".into()),
        repo: Some("o/p".into()),
        idempotency_key: Some("lane:o/p#1".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let item = ledger.work_create(&actor("q"), &input, None, false);
    item.unwrap().unwrap().id
}

fn ask(ledger: &Ledger, work: i64, reason: &str, question: &str) -> i64 {
    let asked = AttentionInput {
        work,
        kind: "asked".into(),
        by: "owner".into(),
        reason: Some(reason.into()),
        note: Some(question.into()),
        ask: Some(AskInput {
            recommendation: "yes".into(),
            checked: Some("the code".into()),
            options: Vec::new(),
            blocks: "the lane".into(),
            ..AskInput::default()
        }),
        ..AttentionInput::default()
    };
    let asked = ledger.attention_record(&actor("q"), &asked);
    asked.unwrap().unwrap().event_id
}

fn answer(ledger: &Ledger, id: i64, text: &str) {
    let answered = ledger.question_answer(&agent("owner"), None, id, text, None, None);
    answered.unwrap().unwrap();
}

fn yes_to(ledger: &Ledger, work: i64, id: i64) -> String {
    let questions = ledger.questions(None).unwrap();
    let q = questions.iter().find(|q| q.id == id).unwrap();
    let item = ledger.work_get(work, &ledger.now().unwrap());
    let decide = Decide::question(ledger, q, Some(&item.unwrap().unwrap()));
    let decide = decide.unwrap();
    assert_eq!(decide.plan, decide.yes.contains("approves the plan"));
    decide.yes
}

#[test]
fn a_yes_says_it_approves_the_plan_only_when_the_queue_waits_for_it() {
    let (_dir, _path, ledger, _) = planned_repo();
    let work = work_item(&ledger);
    let says = |id: i64| yes_to(&ledger, work, id);
    let plan = ask(&ledger, work, "question.one_way", "Drop the table?");
    let scope = ask(&ledger, work, "question.scope", "CSV too?");
    let yes = says(plan);
    assert!(
        yes.starts_with("approves the plan, and the queue starts the lane"),
        "{yes}"
    );
    assert!(yes.contains("yes or ok or approved holds it"), "{yes}");
    assert!(says(scope).starts_with("runs no command"));
    let direct = ledger.queue_mark(&agent("owner"), "o/p#1", Mark::Direct, false);
    direct.unwrap().unwrap();
    assert!(
        says(plan).starts_with("runs no command"),
        "no answer holds it"
    );
}

#[test]
fn a_question_of_a_lane_approves_no_plan() {
    let (_dir, _path, ledger, _) = planned_repo();
    let work = work_item(&ledger);
    let plan = ask(&ledger, work, "question.one_way", "Drop the table?");
    let claimed = ledger.work_claim(&actor("1"), work, &ClaimInput::default(), None, false);
    claimed.unwrap().unwrap();
    let yes = yes_to(&ledger, work, plan);
    assert!(yes.starts_with("runs no command"), "{yes}");
}

#[test]
fn a_question_on_a_bots_run_approves_no_plan_and_holds_nothing() {
    let (_dir, _path, ledger) = ledger();
    limit(&ledger, None, 9);
    level(&ledger, "o/p", Level::Auto, Some(9));
    let bot = named("checks").unwrap();
    let queued = ledger.queue_bot(&agent("owner"), bot, "o/p", None);
    queued.unwrap().unwrap();
    let key = first(&ledger).key;
    let work = create(&ledger, &key);
    let asked = ask(&ledger, work, "question.one_way", "Drop the table?");
    let yes = yes_to(&ledger, work, asked);
    assert!(yes.starts_with("runs no command"), "{yes}");
    assert_eq!(why(&ledger, &key), "");
    answer(&ledger, asked, "no");
    assert_eq!(why(&ledger, &key), "");
}

#[test]
fn a_plan_the_owner_refuses_is_planned_again_until_a_yes() {
    let (_dir, path, ledger, session) = planned_repo();
    let (planning, why) = stage(&ledger);
    assert_eq!(
        (planning, &*why),
        ("planning", "being planned by its orchestrator")
    );
    let work = work_item(&ledger);
    let first = ask(&ledger, work, "question.one_way", "Drop the table?");
    release(&ledger, &session);
    let held = format!("question {first} waits for the owner's answer");
    assert_eq!(stage(&ledger), ("question", held));

    answer(&ledger, first, "Not like this: keep the rows");
    let (planning, why) = stage(&ledger);
    assert_eq!(planning, "planning");
    assert!(why.contains("was not approved"), "{why}");

    plan(&ledger, "keep the rows");
    assert_eq!(stage(&ledger).0, "planning", "not asked about yet");
    let second = ask(&ledger, work, "question.one_way", "Drop the table?");
    assert_ne!(second, first, "the same words about a changed plan");
    let retried = ask(&ledger, work, "question.one_way", "Drop the table?");
    assert_eq!(retried, second);
    assert_eq!(stage(&ledger).0, "question");
    answer(&ledger, second, "Yes, go");
    assert_eq!(stage(&ledger), ("ready", String::new()));
    assert_consistent(&path);
}

/// (case plan-words-unchanged)
#[test]
fn a_no_to_any_one_way_question_holds_the_item() {
    let (_dir, _path, ledger, session) = planned_repo();
    let work = work_item(&ledger);
    plan(&ledger, "drop it, then backfill");
    let drop = ask(&ledger, work, "question.one_way", "Drop the table?");
    let fill = ask(&ledger, work, "question.one_way", "Run the backfill?");
    release(&ledger, &session);
    answer(&ledger, drop, "No, keep it");
    answer(&ledger, fill, "Yes");
    let refused = |why: &str| {
        let (planning, waits) = stage(&ledger);
        assert_eq!(planning, "planning", "{why}");
        assert!(waits.contains(&format!("question {drop}")), "{waits}");
    };
    refused("the later yes was to something else");
    let late = ask(&ledger, work, "question.one_way", "Send the mails?");
    answer(&ledger, late, "Yes");
    refused("the plan is still the one they refused");

    plan(&ledger, "keep it, and backfill");
    refused("nobody approved the changed plan");
    let changed = ask(&ledger, work, "question.one_way", "Backfill only?");
    answer(&ledger, changed, "Approved.");
    assert_eq!(stage(&ledger).0, "ready");
}

#[test]
fn the_questions_of_an_item_taken_out_are_not_asked() {
    let (_dir, _path, ledger, _) = planned_repo();
    ask(
        &ledger,
        work_item(&ledger),
        "question.scope",
        "Both screens?",
    );
    assert_eq!(ledger.questions(None).unwrap().len(), 1);
    let removed = ledger.queue_remove(&actor("q"), "o/p#1", false);
    removed.unwrap().unwrap();
    assert!(ledger.questions(None).unwrap().is_empty());
    add(&ledger, "o/r#2", &["o/p#1"]).unwrap();
    let there = |status: &str| Elsewhere {
        lanes: vec![there("o/p#1", status, false)],
        ..Elsewhere::default()
    };
    let waits = |status: &str| {
        ledger.queue_with(&there(status)).unwrap().items[0]
            .waiting
            .clone()
    };
    assert!(waits("active").is_some());
    assert_eq!(waits("done"), None, "its work item here holds nothing");
}

#[test]
fn a_no_still_counts_once_the_repo_is_auto_again() {
    let (_dir, _path, ledger, session) = planned_repo();
    let work = work_item(&ledger);
    let asked = ask(&ledger, work, "question.one_way", "Drop the table?");
    release(&ledger, &session);
    answer(&ledger, asked, "No");
    assert_eq!(stage(&ledger).0, "planning");

    level(&ledger, "o/p", Level::Watch, None);
    let (ready, why) = stage(&ledger);
    assert_eq!(ready, "ready", "nobody plans it");
    assert!(why.contains("`chaperone queue level auto o/p`"), "{why}");
    level(&ledger, "o/p", Level::Auto, None);
    assert_eq!(stage(&ledger).0, "planning");
}

#[test]
fn a_finished_issue_is_not_queued_or_opened_again() {
    let (_dir, path, ledger, _) = planned_repo();
    let work = work_item(&ledger);
    let status = || ledger.work_get(work, common::AT).unwrap().unwrap().status;
    claim(&ledger, work);
    merge(&ledger, work, "o/p#7");
    let ended = ledger.work_cancel(&actor("w"), work, None, None, None, false);
    ended.unwrap().unwrap();
    let why = |what: &str| {
        format!("o/p#1 is finished: work item {work} {what}; follow-up work needs a new issue")
    };
    let again = |what: &str| {
        assert_eq!(
            add(&ledger, "o/p#1", &[]).unwrap_err().to_string(),
            why(what)
        );
        let reopened = ledger.queue_reopen(&actor("q"), "O/P#1").unwrap();
        assert!(
            reopened
                .unwrap_err()
                .to_string()
                .ends_with("needs a new issue")
        );
        assert!(
            handed_back(&ledger, work)
                .unwrap_err()
                .ends_with(&why(what))
        );
    };
    again("is merged");
    assert_eq!(status(), "cancelled");

    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute("UPDATE lanes SET status = 'done'", [])
        .unwrap();
    again("is done");
    assert_eq!(status(), "done");
    assert!(ledger.queue().unwrap().items.is_empty());
}

#[test]
fn a_cancelled_lane_that_was_reviewed_is_not_queued_or_opened_again() {
    for check in ["review", "local_review", "pr_review", "diff"] {
        let (_dir, _path, ledger, _) = planned_repo();
        let work = work_item(&ledger);
        claim(&ledger, work);
        let ran = serde_json::json!({"check": check, "outcome": "ran", "head_sha": "abc1234",
            "producer": {"kind": "harness", "bin": "chaperone", "version": "0"}, "findings": []});
        let ran = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(work),
            spec_id: None,
            payload: serde_json::from_value(ran).unwrap(),
        };
        common::committed(ledger.apply(&actor("9"), None, common::AT, ran).unwrap());
        let ended = ledger.work_cancel(&actor("w"), work, None, None, None, false);
        ended.unwrap().unwrap();

        let handed = handed_back(&ledger, work).unwrap_err();
        let added = add(&ledger, "o/p#1", &[]);
        let reopened = ledger.queue_reopen(&actor("q"), "o/p#1").unwrap();
        let status = ledger.work_get(work, common::AT).unwrap().unwrap().status;
        if check == "diff" {
            added.unwrap();
            reopened.unwrap();
            assert_eq!(status, "queued", "never reviewed");
            continue;
        }
        let why = format!(
            "o/p#1 is finished: work item {work} was reviewed; follow-up work needs a new issue"
        );
        assert_eq!(added.unwrap_err().to_string(), why, "{check}");
        assert_eq!(reopened.unwrap_err().to_string(), why, "{check}");
        assert!(handed.ends_with(&why), "{check}: {handed}");
        assert_eq!(status, "cancelled", "{check}");
    }
}

#[test]
fn a_lane_cancelled_by_its_handoff_opens_again_with_its_old_questions_closed() {
    let (_dir, _path, ledger, _) = planned_repo();
    let work = work_item(&ledger);
    let old = ask(&ledger, work, "question.scope", "Both screens?");
    claim(&ledger, work);
    let cancelled = HandoffInput {
        summary: "s".into(),
        status: Some("cancelled".into()),
        next_action: Some("none".into()),
        ..HandoffInput::default()
    };
    let handed = ledger.work_handoff(&actor("w"), work, &cancelled, None, None, false);
    handed.unwrap().unwrap();
    add(&ledger, "o/p#1", &[]).unwrap();
    ledger.queue_reopen(&actor("q"), "o/p#1").unwrap().unwrap();
    assert!(ledger.questions(None).unwrap().is_empty());
    let late = ledger.question_answer(&agent("owner"), None, old, "Yes", None, None);
    assert!(late.unwrap().is_err());
}

#[test]
fn a_cancelled_item_opens_again_with_its_old_questions_closed() {
    let (_dir, _path, ledger, session) = planned_repo();
    let work = work_item(&ledger);
    let old = ask(&ledger, work, "question.scope", "Both screens?");
    let removed = ledger.queue_remove(&actor("q"), "o/p#1", false);
    removed.unwrap().unwrap();
    add(&ledger, "o/p#1", &[]).unwrap();
    release(&ledger, &session);
    ledger.queue_reopen(&actor("q"), "o/p#1").unwrap().unwrap();
    let item = ledger.work_get(work, common::AT).unwrap().unwrap();
    assert_eq!(item.status, "queued");
    assert!(ledger.questions(None).unwrap().is_empty());
    assert_eq!(stage(&ledger).0, "ready");
    let late = ledger
        .question_answer(&agent("owner"), None, old, "Yes", None, None)
        .unwrap();
    assert!(
        late.unwrap_err()
            .to_string()
            .contains("closed when its lane")
    );

    let new = ask(&ledger, work, "question.scope", "Both screens?");
    assert_ne!(new, old, "the same words are a new question");
    assert_eq!(ledger.questions(None).unwrap()[0].id, new);
}

#[test]
fn a_handoff_cannot_open_a_cancelled_item_again() {
    let (_dir, path, ledger, _) = planned_repo();
    let work = work_item(&ledger);
    ask(&ledger, work, "question.scope", "Both screens?");
    let removed = ledger.queue_remove(&actor("q"), "o/p#1", false);
    removed.unwrap().unwrap();
    let why = handed_back(&ledger, work).unwrap_err();
    assert!(why.contains("`chaperone queue add o/p#1`"), "{why}");
    let status = || ledger.work_get(work, common::AT).unwrap().unwrap().status;
    assert_eq!(status(), "cancelled");
    assert!(ledger.work_handoffs(work).unwrap().is_empty());
    assert!(ledger.questions(None).unwrap().is_empty());

    add(&ledger, "o/p#1", &[]).unwrap();
    ledger.queue_reopen(&actor("q"), "o/p#1").unwrap().unwrap();
    assert_eq!(status(), "queued");
    assert!(ledger.questions(None).unwrap().is_empty());

    for (key, repo, says) in [
        (None, None, "needs a new issue"),
        (Some("CORE-1"), Some("o/p"), "add CORE-1 --repo o/p`"),
        (Some("CORE-2"), None, "add CORE-2 --repo <owner/name>`"),
    ] {
        let input = CreateInput {
            title: "t".into(),
            source: key.map(|_| "linear".into()),
            source_id: key.map(String::from),
            repo: repo.map(String::from),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        let made = ledger.work_create(&actor("q"), &input, None, false);
        let id = made.unwrap().unwrap().id;
        let ended = ledger.work_cancel(&actor("w"), id, None, None, None, false);
        ended.unwrap().unwrap();
        let why = handed_back(&ledger, id).unwrap_err();
        assert!(why.ends_with(says), "{why}");
    }
    assert_consistent(&path);
}

#[test]
fn every_reader_of_questions_has_the_same_ones_open() {
    let (_dir, path, ledger, _) = planned_repo();
    let store = Evidence::beside(&path);
    let work = work_item(&ledger);
    let record = |kind: &str, text: &str, answers: Option<i64>| {
        let input = AttentionInput {
            work,
            kind: kind.into(),
            by: "orchestrator".into(),
            reason: answers.is_none().then(|| "question.scope".into()),
            note: Some(text.into()),
            answers,
            ..AttentionInput::default()
        };
        ledger.attention_record(&actor("q"), &input).unwrap()
    };
    let page = || {
        let story = ledger.lane_story("o/p#1", common::AT, &store);
        let questions = story.unwrap().unwrap().questions.into_iter();
        let open = questions.filter(|q| q.open).map(|q| q.question);
        open.collect::<Vec<_>>()
    };
    let inbox = || {
        let questions = ledger.questions(None).unwrap().into_iter();
        let open = questions.filter(|q| q.answer.is_none()).map(|q| q.question);
        open.collect::<Vec<_>>()
    };
    let asked = ask(&ledger, work, "question.scope", "Both screens?");
    let recorded = record("asked", "How far?", None).unwrap().event_id;
    claim(&ledger, work);
    let handoff = HandoffInput {
        summary: "s".into(),
        status: Some("active".into()),
        next_action: Some("n".into()),
        open_questions: vec!["Which colour?".into()],
        ..HandoffInput::default()
    };
    let handed = ledger.work_handoff(&actor("w"), work, &handoff, None, None, false);
    handed.unwrap().unwrap();
    assert_eq!(inbox(), ["Both screens?", "How far?"]);
    assert_eq!(page().len(), 3);

    let ended = ledger.work_cancel(&actor("w"), work, None, None, None, false);
    ended.unwrap().unwrap();
    for reopened in [false, true] {
        if reopened {
            ledger.queue_reopen(&actor("q"), "o/p#1").unwrap().unwrap();
        }
        assert!(inbox().is_empty(), "{reopened}");
        assert!(page().is_empty(), "{reopened}: {:?}", page());
        let late = ledger.question_answer(&agent("owner"), None, asked, "Yes", None, None);
        assert!(late.unwrap().is_err(), "{reopened}");
        assert!(
            record("answered", "Far", Some(recorded)).is_err(),
            "{reopened}"
        );
    }

    ask(&ledger, work, "question.scope", "And the menu?");
    assert_eq!(inbox(), ["And the menu?"]);
    assert_eq!(page(), inbox());
}

#[test]
fn only_the_owner_sends_an_item_past_a_plan() {
    let (_dir, path, ledger, _) = planned_repo();
    let mark = |who: &str| ledger.queue_mark(&agent(who), "O/P#1", Mark::Direct, false);
    assert!(mark("orchestrator").unwrap().is_err());
    assert_eq!(stage(&ledger).0, "planning");
    ask(
        &ledger,
        work_item(&ledger),
        "question.scope",
        "Both screens?",
    );
    assert_eq!(stage(&ledger).0, "question");
    mark("owner").unwrap().unwrap();
    assert_eq!(stage(&ledger), ("ready", String::new()));

    let removed = ledger.queue_remove(&actor("q"), "o/p#1", false);
    removed.unwrap().unwrap();
    add(&ledger, "o/p#1", &[]).unwrap();
    assert_eq!(stage(&ledger).0, "planning", "queued again, it has no mark");
    assert_consistent(&path);
}

#[test]
fn an_orchestrators_order_holds_a_start_until_that_lane_is_over() {
    let (_dir, path, ledger, session) = planned_repo();
    let who = Actor {
        session: Some(session),
        ..agent("orchestrator")
    };
    let decide = |key: &str, after: &[&str]| {
        let mut items = ledger.queue().unwrap().items.into_iter();
        let thing = items.find(|i| i.key == key).unwrap().thing();
        let order = Order {
            start_after: after.iter().map(|k| k.to_string()).collect(),
            ..Order::default()
        };
        let decided = ledger.orchestrator_decide(&who, "o/p", &thing, "same file", &order, false);
        decided.unwrap().map(drop)
    };
    for key in ["o/p#2", "o/p#3", "o/p#4"] {
        add(&ledger, key, &[]).unwrap();
    }
    add(&ledger, "o/p#5", &["o/p#2"]).unwrap();
    let unknown = decide("o/p#1", &["o/p#2", "o/p#9"]).unwrap_err();
    assert!(
        matches!(unknown, Refusal::NotFoundRef { .. }),
        "a refused decision leaves the item to decide: {unknown}"
    );
    decide("o/p#1", &["O/P#2", "o/p#3"]).unwrap();
    let circle = decide("o/p#3", &["o/p#1"]).unwrap_err();
    assert!(
        circle.to_string().contains("would wait for itself"),
        "{circle}"
    );
    decide("o/p#5", &[]).unwrap();
    assert_consistent(&path);

    let holds = |key: &str| why(&ledger, key);
    assert_eq!(holds("o/p#1"), "after O/P#2: still in the queue");
    let lane = create(&ledger, "o/p#2");
    claim(&ledger, lane);
    let running = format!("after O/P#2: work item {lane} is claimed");
    assert_eq!(holds("o/p#1"), running);
    let cancelled = ledger.work_cancel(&actor("w"), lane, Some("w".into()), None, None, false);
    cancelled.unwrap().unwrap();
    assert_eq!(holds("o/p#1"), "after o/p#3: still in the queue");
    let needs = format!("after o/p#2: work item {lane} was cancelled; ");
    let why_not = holds("o/p#5");
    assert!(
        why_not.starts_with(&needs),
        "the owner's --after needs its work: {why_not}"
    );
    ledger
        .queue_remove(&actor("q"), "o/p#3", false)
        .unwrap()
        .unwrap();
    assert_eq!(holds("o/p#1"), "");
}

fn finished(ledger: &Ledger, key: &str, pr: bool) -> i64 {
    let id = create(ledger, key);
    claim(ledger, id);
    if pr {
        let opened = UpdateInput {
            pr_ref: Some(format!("o/r#{}", 100 + id)),
            ..UpdateInput::default()
        };
        update(ledger, id, &opened);
    }
    say_ready(ledger, id);
    id
}

fn update(ledger: &Ledger, id: i64, input: &UpdateInput) {
    let updated = ledger.work_update(&actor("w"), id, input, None, None, false);
    updated.unwrap().unwrap();
}

fn say_ready(ledger: &Ledger, id: i64) {
    let ready = ledger.work_ready(&actor("owner"), id, Some(true), None, None, false);
    ready.unwrap().unwrap();
}

fn attention(ledger: &Ledger, work: i64, kind: &str) -> i64 {
    let input = AttentionInput {
        work,
        kind: kind.into(),
        by: "orchestrator".into(),
        reason: (kind == "asked").then(|| "question.scope".into()),
        round: (kind == "sent_back").then_some(1),
        ..AttentionInput::default()
    };
    let written = ledger.attention_record(&actor("orchestrator"), &input);
    written.unwrap().unwrap().event_id
}

#[test]
fn a_lane_that_waits_for_its_merge_takes_no_place_until_it_works_again() {
    for repo in [None, Some("o/r")] {
        let (_dir, path, ledger) = ledger();
        limit(&ledger, None, 9);
        limit(&ledger, repo, 1);
        add(&ledger, "o/r#9", &[]).unwrap();
        let full = match repo {
            None => "the machine is at its limit of 1: o/r#1 works",
            Some(_) => "o/r is at its limit of 1: o/r#1 works",
        };
        let id = finished(&ledger, "o/r#1", true);
        let counts = |place: &str, waits: usize| {
            assert_eq!(why(&ledger, "o/r#9"), place);
            let lanes = ledger.queue().unwrap().lanes(Some("O/R"));
            assert_eq!((lanes.working, lanes.waiting_for_merge), (1 - waits, waits));
        };
        counts("", 1);
        attention(&ledger, id, "nudged");
        counts("", 1);
        for sent in ["sent_back", "prompted"] {
            attention(&ledger, id, sent);
            counts(full, 0);
            say_ready(&ledger, id);
            counts("", 1);
        }

        let told = "INSERT INTO events (lane_id, kind, payload_json, at) VALUES (?1,
             'attention.recorded', '{\"type\": \"told\", \"by\": \"orchestrator\"}', ?2)";
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute(told, rusqlite::params![id, ledger.now().unwrap()])
            .unwrap();
        counts(full, 0);
        say_ready(&ledger, id);
        counts("", 1);

        let question = attention(&ledger, id, "asked");
        say_ready(&ledger, id);
        counts(full, 0);
        let answer = AttentionInput {
            work: id,
            kind: "answered".into(),
            by: "owner".into(),
            note: Some("yes".into()),
            answers: Some(question),
            ..AttentionInput::default()
        };
        let answered = ledger.attention_record(&actor("owner"), &answer);
        answered.unwrap().unwrap();
        counts(full, 0);
        say_ready(&ledger, id);
        counts("", 1);

        let blocked = UpdateInput {
            status: Some("blocked".into()),
            blocker: Some("no key".into()),
            ..UpdateInput::default()
        };
        update(&ledger, id, &blocked);
        counts(full, 0);
        assert_consistent(&path);
    }
}

#[test]
fn a_ready_lane_with_no_pr_keeps_its_place() {
    let (_dir, _path, ledger) = ledger();
    limit(&ledger, None, 1);
    finished(&ledger, "o/r#1", false);
    add(&ledger, "o/r#9", &[]).unwrap();
    let full = "the machine is at its limit of 1: o/r#1 works";
    assert_eq!(why(&ledger, "o/r#9"), full);
}

#[test]
fn a_full_machine_names_the_lanes_that_work_and_the_items_before() {
    let (_dir, _path, ledger) = ledger();
    limit(&ledger, None, 3);
    for key in ["o/r#1", "o/s#2"] {
        claim(&ledger, create(&ledger, key));
    }
    finished(&ledger, "o/r#3", true);
    add(&ledger, "o/r#4", &[]).unwrap();
    add(&ledger, "o/r#5", &[]).unwrap();
    assert_eq!(
        why(&ledger, "o/r#5"),
        "the machine is at its limit of 3: o/r#1, o/s#2 work; o/r#4 starts first"
    );
}

fn told(ledger: &Ledger) -> Option<Told> {
    ledger.queue().unwrap().running.remove(0).told
}

#[test]
fn a_finished_lane_done_with_what_it_was_told_waits_for_its_merge_again() {
    let (_dir, path, ledger) = ledger();
    limit(&ledger, None, 9);
    let id = create(&ledger, "o/r#1");
    claim(&ledger, id);
    let opened = UpdateInput {
        pr_ref: Some("o/r#101".into()),
        ..UpdateInput::default()
    };
    update(&ledger, id, &opened);
    let hand_off = || {
        let handoff = HandoffInput {
            summary: "s".into(),
            status: Some("active".into()),
            next_action: Some("n".into()),
            commit: Some("abc1234".into()),
            ..HandoffInput::default()
        };
        let handed = ledger.work_handoff(&actor("w"), id, &handoff, None, None, false);
        handed.unwrap().unwrap();
    };
    let settle = |told: &Told, head: &str| ledger.queue_settle(&actor("q"), id, told, head);
    let waits = || ledger.queue().unwrap().lanes(None).waiting_for_merge == 1;
    let updated_at = || {
        let now = ledger.now().unwrap();
        ledger.work_get(id, &now).unwrap().unwrap().updated_at
    };
    let prompt = |note: &str| {
        let input = AttentionInput {
            work: id,
            kind: "prompted".into(),
            by: "owner".into(),
            note: Some(note.into()),
            ..AttentionInput::default()
        };
        let written = ledger.attention_record(&actor("owner"), &input);
        written.unwrap().unwrap().event_id
    };
    hand_off();
    say_ready(&ledger, id);
    assert!(waits() && told(&ledger).is_none());

    let event = prompt("a line in the PR");
    let first = told(&ledger).unwrap();
    assert_eq!((first.event, &*first.commit), (event, "abc1234"));
    assert!(!waits() && !first.settled);
    let before = updated_at();
    settle(&first, "abc1234").unwrap().unwrap();
    assert!(waits() && told(&ledger).unwrap().settled);
    assert_eq!(updated_at(), before, "it is no new ready lane to judge");

    prompt("another line");
    assert!(!waits(), "a newer prompt");
    let seen = told(&ledger).unwrap();
    attention(&ledger, id, "sent_back");
    assert!(settle(&seen, "abc1234").unwrap().is_err(), "told since");
    assert!(!waits());

    settle(&told(&ledger).unwrap(), "abc1234").unwrap().unwrap();
    settle(&told(&ledger).unwrap(), "def5678").unwrap().unwrap();
    assert!(!waits(), "its branch moved");
    say_ready(&ledger, id);
    assert!(waits());

    attention(&ledger, id, "asked");
    assert!(!waits() && told(&ledger).is_none(), "a question is open");
    let stats = ledger.stats(&Cohort::Work(vec![id]), false);
    let counted = stats.unwrap().unwrap()["cohort"]["attention"].clone();
    assert_eq!(counted["prompted"], 2);
    assert!(counted.get("settled").is_none() && counted.get("resumed").is_none());
    assert_consistent(&path);

    let other = finished(&ledger, "o/r#2", true);
    let ledger_told = || ledger.queue().unwrap().running.remove(1).told;
    attention(&ledger, other, "prompted");
    assert!(ledger_told().is_none(), "no commit was handed off");
}

#[test]
fn a_finished_lane_cut_off_in_what_it_was_told_is_not_done_with_it() {
    let (_dir, path, ledger) = ledger();
    let id = create(&ledger, "o/r#1");
    claim(&ledger, id);
    let handoff = HandoffInput {
        summary: "s".into(),
        status: Some("active".into()),
        next_action: Some("n".into()),
        commit: Some("abc1234".into()),
        ..HandoffInput::default()
    };
    let handed = ledger.work_handoff(&actor("w"), id, &handoff, None, None, false);
    handed.unwrap().unwrap();
    let opened = UpdateInput {
        pr_ref: Some("o/r#101".into()),
        ..UpdateInput::default()
    };
    update(&ledger, id, &opened);
    say_ready(&ledger, id);
    attention(&ledger, id, "prompted");
    assert!(told(&ledger).is_some());

    attention(&ledger, id, "stopped");
    assert!(told(&ledger).is_none(), "its turn ended on an error");
    attention(&ledger, id, "nudged");
    assert!(told(&ledger).is_some(), "it was resumed");

    let check = ledger.lock_check(&path, id, "verify").unwrap().unwrap();
    assert!(told(&ledger).is_none(), "its check runs");
    drop(check);
    assert!(told(&ledger).is_some());

    let hold = |on| {
        let hold = Hold {
            on,
            session: "w".into(),
            work: Some(id),
            ..Hold::default()
        };
        ledger.session_hold(&actor("w"), &hold).unwrap().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
    };
    attention(&ledger, id, "stopped");
    hold(true);
    assert!(told(&ledger).is_none(), "its account is full");
    hold(false);
    assert!(told(&ledger).is_some(), "it went on, by no recorded prompt");
}

#[test]
fn a_handoff_that_is_not_ready_keeps_a_lane_at_work_whatever_it_is_told() {
    let (_dir, _path, ledger) = ledger();
    let id = finished(&ledger, "o/r#1", true);
    let handoff = HandoffInput {
        summary: "s".into(),
        status: Some("active".into()),
        next_action: Some("n".into()),
        commit: Some("abc1234".into()),
        ..HandoffInput::default()
    };
    let handed = ledger.work_handoff(&actor("w"), id, &handoff, None, None, false);
    handed.unwrap().unwrap();
    attention(&ledger, id, "prompted");
    let lane = ledger.queue().unwrap().running.remove(0);
    assert!(!lane.waits_for_merge && lane.told.is_none());
}

#[test]
fn a_queue_that_only_waits_for_the_owner_says_so_once() {
    let (_dir, _path, ledger) = ledger();
    limit(&ledger, None, 9);
    for (repo, path) in [("o/r", "/r"), ("o/s", "/s")] {
        let on = ledger.level_set(&agent("owner"), repo, Level::Auto, path, Some(1), false);
        on.unwrap().unwrap();
    }
    let all_wait = || {
        let stops = ledger.queue().unwrap().stops;
        let all = stops.iter().any(|s| s.why.starts_with("nothing can start"));
        assert!(!all || stops.len() == 1, "{stops:?}");
        all
    };
    finished(&ledger, "o/r#1", true);
    let other = finished(&ledger, "o/s#1", true);
    assert!(!all_wait(), "nothing is queued");

    add(&ledger, "o/r#2", &["o/r#1"]).unwrap();
    add(&ledger, "o/s#3", &["o/r#2"]).unwrap();
    assert!(all_wait(), "one after a ready lane, one after that item");
    add(&ledger, "o/r#4", &[]).unwrap();
    add(&ledger, "o/s#4", &[]).unwrap();
    assert!(all_wait(), "two repos at their cap");
    let why = ledger.queue().unwrap().stops.remove(0).why;
    assert!(
        why.contains("level auto /r") && why.contains("level auto /s"),
        "{why}"
    );

    add(&ledger, "o/r#5", &["o/r#99"]).unwrap();
    assert!(!all_wait(), "the owner's merge does not free this one");
    let removed = ledger.queue_remove(&actor("q"), "o/r#5", false);
    removed.unwrap().unwrap();
    assert!(all_wait());
    attention(&ledger, other, "sent_back");
    assert!(!all_wait(), "a lane works");
}

#[test]
fn a_question_on_a_queued_item_is_the_owners_only_when_asked_of_them() {
    for to in ["owner", "orchestrator"] {
        let (_dir, _path, ledger, _) = planned_repo();
        limit(&ledger, None, 9);
        let asked = AttentionInput {
            work: create(&ledger, "o/p#1"),
            kind: "asked".into(),
            by: to.into(),
            reason: Some("question.scope".into()),
            note: Some("which?".into()),
            ask: Some(AskInput {
                recommendation: "a".into(),
                checked: Some("the code".into()),
                options: Vec::new(),
                blocks: "the plan".into(),
                ..AskInput::default()
            }),
            ..AttentionInput::default()
        };
        let asked = ledger.attention_record(&actor("orchestrator"), &asked);
        asked.unwrap().unwrap();
        let stops = ledger.queue().unwrap().stops;
        assert_eq!(stops.len(), usize::from(to == "owner"), "{to}: {stops:?}");
    }
}

fn level_of(ledger: &Ledger, repo: &str) -> Option<Level> {
    let queue = ledger.queue().unwrap();
    assert_eq!(queue.levels, ledger.levels().unwrap());
    queue.levels.get(repo).copied()
}

fn db(path: &std::path::Path) -> rusqlite::Connection {
    rusqlite::Connection::open(path).unwrap()
}

#[test]
fn the_switches_of_before_read_as_a_level() {
    let (_dir, path, ledger) = common::ledger();
    let switched = |kind: EventKind, fields: serde_json::Value| {
        let event = Mutation::Event {
            kind,
            lane_id: None,
            spec_id: None,
            payload: serde_json::from_value(fields).unwrap(),
        };
        let at = ledger.now().unwrap();
        let applied = ledger.apply(&actor("q"), None, &at, event).unwrap();
        assert!(matches!(applied, Applied::Committed(_)), "{applied:?}");
    };
    let queue = json!({"repo": "O/Queue", "on": true, "path": "/c", "ready_cap": 3});
    let orch = |repo: &str| json!({"repo": repo, "on": true, "path": "/c", "max_context": 9});
    switched(EventKind::QueueSwitched, queue);
    switched(EventKind::OrchestratorSwitched, orch("O/Watched"));
    switched(EventKind::OrchestratorSwitched, orch("o/gone"));
    for repo in ["o/queue", "o/gone"] {
        let off = json!({"repo": repo, "on": false});
        switched(EventKind::OrchestratorSwitched, off);
    }
    assert_eq!(level_of(&ledger, "o/queue"), Some(Level::Auto));
    assert_eq!(level_of(&ledger, "o/watched"), Some(Level::Watch));
    assert_eq!(level_of(&ledger, "o/gone"), None);

    level(&ledger, "O/Queue", Level::Auto, None);
    assert_eq!(ledger.orchestrators().unwrap().len(), 2);
    assert_consistent(&path);
}

#[test]
fn a_level_cut_short_between_its_writes_is_not_auto_and_the_next_call_ends_it() {
    let (_dir, path, ledger) = common::ledger();
    let owner = agent("owner");
    let set = |level| ledger.level_set(&owner, "o/r", level, "/c", None, false);
    let cut = |on: &str| {
        let sql = format!("CREATE TRIGGER cut BEFORE {on} BEGIN SELECT RAISE(ABORT, 'cut'); END");
        db(&path).execute(&sql, []).unwrap();
    };
    let whole = || db(&path).execute("DROP TRIGGER cut", []).unwrap();

    cut("INSERT ON queue_repos");
    assert!(set(Level::Auto).is_err());
    assert_eq!(level_of(&ledger, "o/r"), Some(Level::Watch));
    whole();
    set(Level::Auto).unwrap().unwrap();
    assert_eq!(level_of(&ledger, "o/r"), Some(Level::Auto));

    cut("DELETE ON orchestrators");
    assert!(set(Level::Off).is_err());
    assert_eq!(level_of(&ledger, "o/r"), Some(Level::Watch));
    whole();
    set(Level::Off).unwrap().unwrap();
    assert_eq!(level_of(&ledger, "o/r"), None);
    assert_consistent(&path);
}

#[test]
fn only_the_owner_sets_a_level_and_the_same_one_again_writes_nothing() {
    let (_dir, path, ledger, session) = planned_repo();
    let events = || -> i64 {
        let sql = "SELECT count(*) FROM events";
        db(&path).query_row(sql, [], |r| r.get(0)).unwrap()
    };
    let orchestrator = Actor {
        session: Some(session),
        ..agent("orchestrator")
    };
    let set = ledger.level_set(&orchestrator, "o/p", Level::Off, "", None, false);
    assert!(set.unwrap().is_err());
    let before = events();
    level(&ledger, "o/p", Level::Auto, None);
    let watch = ledger.level_set(
        &agent("owner"),
        "o/p",
        Level::Watch,
        "/checkout",
        None,
        true,
    );
    watch.unwrap().unwrap();
    assert_eq!(ledger.queue().unwrap().repos["o/p"].ready_cap, 9, "kept");
    assert_eq!(events(), before, "nor does a dry run");
    assert_eq!(level_of(&ledger, "o/p"), Some(Level::Auto));
}

#[test]
fn a_repo_that_goes_back_up_keeps_its_cap_and_context() {
    let (_dir, _path, ledger) = common::ledger();
    level(&ledger, "O/R", Level::Auto, Some(1));
    let kept = ledger.orchestrator_keep(&actor("q"), "o/r", "/checkout", 7);
    kept.unwrap().unwrap();
    for lower in [Level::Watch, Level::Off] {
        level(&ledger, "o/r", lower, None);
        level(&ledger, "o/r", Level::Auto, None);
        assert_eq!(ledger.queue().unwrap().repos["o/r"].ready_cap, 1);
        assert_eq!(ledger.context_limit("o/r").unwrap(), 7);
    }
}

#[test]
fn a_chat_and_its_summary_are_the_holders_events_and_fold_into_nothing() {
    let (_dir, path, ledger, session) = planned_repo();
    let who = |session: &str| Actor {
        session: Some(session.into()),
        ..agent("orchestrator")
    };
    let holder = who(&session);
    let chat = || ledger.orchestrator_chat(&session).unwrap();
    assert!(!chat().live && !chat().summarized && chat().outgrown_at.is_none());
    ledger
        .orchestrator_prompted(&holder, "o/p")
        .unwrap()
        .unwrap();
    ledger
        .orchestrator_outgrown(&holder, "o/p")
        .unwrap()
        .unwrap();
    assert!(chat().live && chat().outgrown_at.is_some());
    let summarize = |who: &Actor, text: &str| ledger.orchestrator_summarize(who, "o/p", text);
    for (who, text) in [(&holder, " "), (&who("another"), "s")] {
        assert!(summarize(who, text).unwrap().is_err());
    }
    assert!(!chat().summarized);
    summarize(&holder, "s").unwrap().unwrap();
    assert!(chat().summarized);
    assert_consistent(&path);
}

#[test]
fn no_orchestrator_is_switched_on_for_a_repo_that_went_off() {
    let (_dir, _path, ledger) = ledger();
    let keep = || {
        ledger
            .orchestrator_keep(&actor("q"), "O/R", "/c", 9)
            .unwrap()
    };
    keep().unwrap();
    level(&ledger, "o/r", Level::Off, None);
    let refused = keep().unwrap_err().to_string();
    assert!(
        refused.contains("`chaperone queue level watch "),
        "{refused}"
    );
    assert_eq!(level_of(&ledger, "o/r"), None);
}

#[test]
fn a_level_does_not_change_who_may_merge() {
    let (_dir, _path, ledger, _) = planned_repo();
    let work = work_item(&ledger);
    claim(&ledger, work);
    let risk = || serde_json::to_value(ledger.risk(work, "abc1234").unwrap()).unwrap();
    let auto = risk();
    for lower in [Level::Watch, Level::Off] {
        level(&ledger, "o/p", lower, None);
        assert_eq!(risk(), auto);
    }
}

fn add_text(ledger: &Ledger, title: &str, body: &str) -> Result<(), Refusal> {
    let add = QueueAdd {
        key: "core-7".into(),
        repo: Some("o/r".into()),
        source_text: Some(SourceText {
            title: title.into(),
            body: Some(body.into()),
            url: None,
        }),
        ..QueueAdd::default()
    };
    let added = ledger.queue_add(&actor("q"), &add, false).unwrap();
    added.map(drop)
}

#[test]
fn an_item_keeps_the_title_and_text_it_was_queued_with_last() {
    let (_dir, path, ledger) = ledger();
    add_text(&ledger, "old", "old body").unwrap();
    ledger
        .queue_remove(&actor("q"), "CORE-7", false)
        .unwrap()
        .unwrap();
    let token = format!("ghp_{}", "a".repeat(36));
    add_text(&ledger, "two\nlines\0", &format!("use {token}")).unwrap();
    assert_eq!(first(&ledger).title.as_deref(), Some("two lines"));
    let text = ledger.queue_text("CORE-7").unwrap().unwrap();
    assert_eq!(text.body.unwrap(), "use [redacted:github_token]");
    assert_consistent(&path);

    let blank = add_text(&ledger, " \n", "b").unwrap_err();
    assert!(blank.to_string().contains("blank"), "{blank}");
}

#[test]
fn a_reason_that_is_not_one_line_queues_nothing() {
    let (_dir, _, ledger) = ledger();
    let good = || Cause {
        why: "w".into(),
        ..Cause::default()
    };
    let two = Some("a\nb".to_string());
    let bad = [
        (
            "--reason",
            Cause {
                why: " ".into(),
                ..good()
            },
        ),
        (
            "--reason",
            Cause {
                why: "w".repeat(501),
                ..good()
            },
        ),
        (
            "--when",
            Cause {
                when: two.clone(),
                ..good()
            },
        ),
        (
            "--link",
            Cause {
                link: two,
                ..good()
            },
        ),
    ];
    for (flag, cause) in bad {
        let add = QueueAdd {
            key: "o/r#1".into(),
            cause: Some(cause),
            ..QueueAdd::default()
        };
        let refused = ledger.queue_add(&actor("q"), &add, false).unwrap();
        assert!(refused.unwrap_err().to_string().contains(flag));
    }
    assert!(ledger.queue().unwrap().items.is_empty());
}

#[test]
fn an_item_queued_without_a_title_has_its_slices_heading() {
    let (_dir, path, ledger) = ledger();
    let add = QueueAdd {
        key: "CORE-7".into(),
        repo: Some("o/r".into()),
        ..QueueAdd::default()
    };
    ledger.queue_add(&actor("q"), &add, false).unwrap().unwrap();
    assert_eq!(first(&ledger).title, None);
    assert_eq!(ledger.queue_text("CORE-7").unwrap(), None);
    let body = "## slice 1: seats  (CORE-7)\ndone when: x\n";
    let spec = ledger.spec_create(&actor("q"), "CORE-1", None, body, None, false);
    spec.unwrap().unwrap();
    assert_eq!(first(&ledger).title.as_deref(), Some("seats"));
    assert_consistent(&path);
}

fn send(ledger: &Ledger, name: &str, on: bool) -> Result<i64, Refusal> {
    let sent = ledger.full_send_switch(&agent("owner"), name, on, false);
    sent.unwrap().map(|r| r.event_id)
}

fn sent(ledger: &Ledger, work: i64) -> Option<i64> {
    ledger.full_send(work).unwrap().map(|on| on.event)
}

fn cancel(ledger: &Ledger, id: i64) {
    let why = Some("r".into());
    let cancelled = ledger.work_cancel(&actor("w"), id, why, None, None, false);
    cancelled.unwrap().unwrap();
}

/// (cases queued-to-lane, other-lane, newest-counts)
#[test]
fn full_send_goes_from_a_queued_issue_to_the_lane_that_starts_from_it_alone() {
    let (_dir, path, ledger) = ledger();
    let queued = |key: &str| {
        let items = ledger.queue().unwrap().items.into_iter();
        let mut items = items.filter(|i| i.key == key);
        items.next().unwrap().full_send.map(|on| on.event)
    };
    add(&ledger, "o/r#1", &[]).unwrap();
    add(&ledger, "o/r#2", &[]).unwrap();
    assert_eq!(queued("o/r#1"), None);
    send(&ledger, "o/r#1", true).unwrap();
    send(&ledger, "O/R#1", false).unwrap();
    assert_eq!(queued("o/r#1"), None);
    let on = send(&ledger, "O/R#1", true).unwrap();
    assert_eq!((queued("o/r#1"), queued("o/r#2")), (Some(on), None));

    let (first, second) = (create(&ledger, "o/r#1"), create(&ledger, "o/r#2"));
    assert_eq!(sent(&ledger, first), None, "it has not started");
    claim(&ledger, first);
    claim(&ledger, second);
    assert_eq!(
        (sent(&ledger, first), sent(&ledger, second)),
        (Some(on), None)
    );
    let by = ledger.full_send(first).unwrap().unwrap();
    assert_eq!(by.by, "owner");
    assert_consistent(&path);
    assert_eq!(sent(&ledger, first), Some(on));

    let input = CreateInput {
        title: "t".into(),
        source: Some("issue".into()),
        source_id: Some("o/r#1".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let other = ledger.work_create(&actor("q"), &input, None, false);
    let other = other.unwrap().unwrap().id;
    claim(&ledger, other);
    assert_eq!(sent(&ledger, other), None);
    let two = send(&ledger, "o/r#1", true).unwrap_err().to_string();
    assert!(two.contains("more than one open lane"), "{two}");

    send(&ledger, &first.to_string(), false).unwrap();
    assert_eq!(sent(&ledger, first), None);
    let again = send(&ledger, &first.to_string(), true).unwrap();
    assert_eq!(
        (sent(&ledger, first), sent(&ledger, other)),
        (Some(again), None)
    );
    let rows = ledger.lanes(&ledger.now().unwrap(), false, None).unwrap();
    let shown = rows.iter().filter(|l| l.full_send.is_some());
    assert_eq!(shown.map(|l| l.item.id).collect::<Vec<_>>(), [first]);
    assert_consistent(&path);
}

/// (case requeued-off)
#[test]
fn full_send_ends_with_the_item() {
    let (_dir, path, ledger) = ledger();
    let on = || {
        let first = ledger.queue().unwrap().items.remove(0);
        first.full_send.is_some()
    };
    add(&ledger, "o/r#1", &[]).unwrap();
    send(&ledger, "o/r#1", true).unwrap();
    ledger
        .queue_remove(&actor("q"), "o/r#1", false)
        .unwrap()
        .unwrap();
    let gone = send(&ledger, "o/r#1", true).unwrap_err();
    assert!(
        gone.to_string().contains("queued issue or open lane"),
        "{gone}"
    );
    add(&ledger, "o/r#1", &[]).unwrap();
    assert!(!on(), "queued again");

    let lane = create(&ledger, "o/r#1");
    claim(&ledger, lane);
    send(&ledger, "o/r#1", true).unwrap();
    cancel(&ledger, lane);
    assert_eq!(sent(&ledger, lane), None);
    let reopen = UpdateInput {
        status: Some("queued".into()),
        reason: Some("again".into()),
        ..UpdateInput::default()
    };
    update(&ledger, lane, &reopen);
    assert_eq!(sent(&ledger, lane), None, "opened again");
    send(&ledger, "o/r#1", true).unwrap();
    add(&ledger, "o/r#1", &[]).unwrap();
    claim(&ledger, lane);
    assert_eq!(sent(&ledger, lane), None, "started from an item without it");

    send(&ledger, "o/r#1", true).unwrap();
    merge(&ledger, lane, "o/r#9");
    assert_eq!(sent(&ledger, lane), None);
    let merged = "SELECT payload_json->>'$.full_send.by' FROM events WHERE kind = 'pr.merged'";
    let by: String = db(&path).query_row(merged, [], |r| r.get(0)).unwrap();
    assert_eq!(by, "owner");
    assert!(send(&ledger, "o/r#1", true).is_err(), "merged");
    assert_consistent(&path);
}

#[test]
fn a_queued_issues_work_id_switches_the_issue() {
    let (_dir, path, ledger) = ledger();
    let lane = create(&ledger, "o/r#1");
    let id = lane.to_string();
    let item_on = || ledger.queue().unwrap().items[0].full_send.is_some();
    add(&ledger, "o/r#1", &[]).unwrap();
    send(&ledger, "o/r#1", true).unwrap();
    send(&ledger, &id, false).unwrap();
    assert!(!item_on());
    let on = send(&ledger, &id, true).unwrap();
    assert!(item_on());
    claim(&ledger, lane);
    assert_eq!(sent(&ledger, lane), Some(on));

    let other = create(&ledger, "o/r#2");
    add(&ledger, "o/r#2", &[]).unwrap();
    send(&ledger, "o/r#2", true).unwrap();
    send(&ledger, &other.to_string(), false).unwrap();
    claim(&ledger, other);
    assert_eq!(sent(&ledger, other), None, "off by its work id stays off");
    assert_consistent(&path);
}

/// (case no-words)
#[test]
fn only_the_owner_turns_full_send_on_and_anyone_off() {
    let (_dir, _path, ledger) = ledger();
    let lane = create(&ledger, "o/r#1");
    claim(&ledger, lane);
    let by = |who: &Actor, on: bool| ledger.full_send_switch(who, "o/r#1", on, false).unwrap();
    for who in [actor("w"), agent("orchestrator"), agent("felix")] {
        by(&agent("owner-ui"), true).unwrap();
        by(&who, false).unwrap();
        assert_eq!(sent(&ledger, lane), None);
        assert!(by(&who, true).is_err(), "{who:?}");
        assert_eq!(sent(&ledger, lane), None);
    }
    let unqueued = Mutation::Event {
        kind: EventKind::FullSendSwitched,
        lane_id: None,
        spec_id: None,
        payload: serde_json::from_value(json!({"key": "o/r#9", "on": true})).unwrap(),
    };
    let at = ledger.now().unwrap();
    let refused = ledger.apply(&agent("owner"), None, &at, unqueued);
    assert!(matches!(refused.unwrap(), Applied::Refused(_)));
}
