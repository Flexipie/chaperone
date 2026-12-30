//! The steps by hand a merge leaves (#864).

mod common;

use std::path::Path;

use chaperone_core::card::Card;
use chaperone_core::checks::MergedInput;
use chaperone_core::ledger::{Actor, EventKind, Ledger, Mutation, Refusal};
use chaperone_core::work::{ClaimInput, CreateInput, UpdateInput, When};
use common::actor;
use serde_json::{Value, json};

const HEAD: &str = "1234567890123456789012345678901234567890";

fn lane(ledger: &Ledger) -> i64 {
    let a = actor("1");
    let input = CreateInput {
        title: "t".into(),
        source: Some("github".into()),
        source_id: Some("o/r#1".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let made = ledger.work_create(&a, &input, None, false);
    let id = made.unwrap().unwrap().id;
    let claim = ledger.work_claim(&a, id, &ClaimInput::default(), None, false);
    claim.unwrap().unwrap();
    id
}

fn event(ledger: &Ledger, id: i64, kind: EventKind, payload: Value) {
    let event = Mutation::Event {
        kind,
        lane_id: Some(id),
        spec_id: None,
        payload: serde_json::from_value(payload).unwrap(),
    };
    let at = ledger.now().unwrap();
    common::committed(ledger.apply(&actor("1"), None, &at, event).unwrap());
}

fn after(what: &str) -> Value {
    json!({"what": what, "when": "after", "deadline": "2027-01-05"})
}

fn words(ledger: &Ledger, id: i64, steps: Value) {
    let words = json!({"words": {"summary": "s", "brief": {"steps": steps}}});
    event(ledger, id, EventKind::LaneUpdated, words);
}

/// Past the gates, which another test covers.
fn hand_off(path: &Path, id: i64, handoff: Value) {
    let sql = "INSERT INTO events (lane_id, kind, actor_session, payload_json, at)
        SELECT ?1, 'phase.entered', 's', ?2, max(at) FROM events";
    let payload = json!({ "handoff": handoff }).to_string();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute(sql, rusqlite::params![id, payload]).unwrap();
}

fn merge(ledger: &Ledger, id: i64, pr: &str) {
    let update = UpdateInput {
        pr_ref: Some(pr.into()),
        ..UpdateInput::default()
    };
    let held = ledger.work_update(&actor("1"), id, &update, None, None, false);
    held.unwrap().unwrap();
    let input = MergedInput {
        work: id,
        pr: pr.into(),
        merge_sha: "abcdef1".into(),
        head: HEAD.into(),
        merged_at: "2026-11-05T10:00:00.000Z".into(),
        patch_id: None,
    };
    ledger.work_merged(&actor("9"), &input).unwrap().unwrap();
}

fn open(ledger: &Ledger) -> Vec<(String, String)> {
    let open = ledger.steps_after_merge().unwrap().into_iter();
    open.map(|s| (s.pr, s.step)).collect()
}

fn is(pr: &str, step: &str) -> (String, String) {
    (pr.into(), step.into())
}

#[test]
fn a_handoff_after_the_merge_takes_no_step_away() {
    let (_dir, path, ledger) = common::ledger();
    let id = lane(&ledger);
    let before = json!({"what": "back up", "when": "before"});
    let brief = json!({"steps": [before, after("rotate the key")]});
    let ready = json!({"summary": "s", "status": "review", "ready": true, "brief": brief});
    hand_off(&path, id, ready);
    assert!(open(&ledger).is_empty(), "it is not merged");
    merge(&ledger, id, "o/r#7");
    let left = [is("o/r#7", "rotate the key")];
    assert_eq!(open(&ledger), left);
    let done = json!({"summary": "s", "status": "done", "ready": true, "brief": {}});
    hand_off(&path, id, done);
    assert_eq!(open(&ledger), left);
    let step = &ledger.steps_after_merge().unwrap()[0];
    assert_eq!(step.deadline.as_deref(), Some("2027-01-05"));
    assert_eq!((step.work_id, step.key.as_deref()), (id, Some("o/r#1")));
}

#[test]
fn a_pr_merged_before_its_ready_handoff_has_the_steps_of_the_stored_words() {
    let (_dir, path, ledger) = common::ledger();
    let id = lane(&ledger);
    let brief = json!({"steps": [after("old")]});
    hand_off(
        &path,
        id,
        json!({"summary": "s", "ready": true, "brief": brief}),
    );
    words(&ledger, id, json!([after("new")]));
    merge(&ledger, id, "o/r#7");
    assert_eq!(open(&ledger), [is("o/r#7", "new")]);

    let (_dir, _path, ledger) = common::ledger();
    merge(&ledger, lane(&ledger), "o/r#7");
    assert!(open(&ledger).is_empty(), "a merge with no card has none");
}

#[test]
fn the_same_step_of_a_later_pr_is_open_again() {
    let (_dir, _path, ledger) = common::ledger();
    let id = lane(&ledger);
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    words(&ledger, id, json!([after("restart it"), after("tell ann")]));
    merge(&ledger, id, "o/r#7");
    let done = ledger.step_answer(&owner, "O/R#7", "restart it", "done");
    let done = done.unwrap().unwrap();
    assert_eq!(done.payload.rest["pr"], "o/r#7");
    assert_eq!(done.payload.rest["what"], "restart it");
    words(&ledger, id, json!([after("restart it")]));
    merge(&ledger, id, "o/r#8");
    let left = [is("o/r#7", "tell ann"), is("o/r#8", "restart it")];
    assert_eq!(open(&ledger), left);
}

#[test]
fn the_owners_first_word_stands_and_only_theirs_counts() {
    let (_dir, _path, ledger) = common::ledger();
    let id = lane(&ledger);
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    words(&ledger, id, json!([after("say \"hi\"\n  to ann")]));
    merge(&ledger, id, "o/r#7");
    let says = |who: &str, step: &str, outcome: &str| {
        let who = if who == "owner" { &owner } else { &actor(who) };
        ledger.step_answer(who, "o/r#7", step, outcome).unwrap()
    };
    let one = "say \"hi\" to ann";
    assert!(matches!(
        says("1", one, "done"),
        Err(Refusal::InvalidInput(_))
    ));
    let none = says("owner", "say hi", "done");
    assert!(matches!(none, Err(Refusal::NotFoundRef { .. })));
    assert_eq!(open(&ledger).len(), 1);
    assert!(!says("owner", one, "not_needed").unwrap().replayed);
    assert!(says("owner", one, "not_needed").unwrap().replayed);
    let Err(Refusal::Conflict { message, .. }) = says("owner", one, "done") else {
        panic!("a second answer was taken");
    };
    assert!(message.ends_with("it is not_needed"), "{message}");
    assert!(open(&ledger).is_empty());
}

fn hold(ledger: &Ledger, id: i64, update: UpdateInput) {
    let held = ledger.work_update(&actor("1"), id, &update, None, None, false);
    held.unwrap().unwrap();
}

fn cancel_and_reopen(ledger: &Ledger, id: i64) {
    let cancelled = ledger.work_cancel(&actor("1"), id, None, None, None, false);
    cancelled.unwrap().unwrap();
    let queued = UpdateInput {
        status: Some("queued".into()),
        ..UpdateInput::default()
    };
    hold(ledger, id, queued);
}

#[test]
fn a_cancel_that_is_undone_keeps_the_steps_of_the_same_pr() {
    let (_dir, _path, ledger) = common::ledger();
    let id = lane(&ledger);
    let pr = UpdateInput {
        pr_ref: Some("o/r#7".into()),
        ..UpdateInput::default()
    };
    hold(&ledger, id, pr);
    words(&ledger, id, json!([after("rotate the key")]));
    cancel_and_reopen(&ledger, id);
    merge(&ledger, id, "o/r#7");
    assert_eq!(open(&ledger), [is("o/r#7", "rotate the key")]);
}

#[test]
fn a_card_is_of_one_merge_and_a_cancelled_attempts_is_of_none() {
    let (_dir, _path, ledger) = common::ledger();
    let id = lane(&ledger);
    let first = [is("o/r#7", "rotate the key")];
    words(&ledger, id, json!([after("rotate the key")]));
    let again = json!({"reason": "again"});
    event(&ledger, id, EventKind::LaneReopened, again);
    merge(&ledger, id, "o/r#7");
    assert_eq!(open(&ledger), first);
    merge(&ledger, id, "o/r#8");
    assert_eq!(open(&ledger), first, "with no reopening between them");

    words(&ledger, id, json!([after("of the attempt")]));
    cancel_and_reopen(&ledger, id);
    merge(&ledger, id, "o/r#9");
    assert_eq!(open(&ledger), first);
}

#[test]
fn a_merge_has_the_steps_of_the_card_on_its_commit() {
    let ready = |commit: &str, steps: Value| {
        json!({"summary": "s", "status": "review", "ready": true, "commit": commit,
            "brief": {"steps": steps}})
    };
    let seen = json!([after("rotate the key")]);
    for commit in [HEAD, &HEAD[..7]] {
        for steps in [seen.clone(), json!([])] {
            let (_dir, path, ledger) = common::ledger();
            let id = lane(&ledger);
            hand_off(&path, id, ready(commit, steps));
            words(&ledger, id, json!([after("of the next commit")]));
            let card = Card::of(&ledger, id, Some(HEAD)).unwrap().steps;
            let card = card.into_iter().filter(|s| s.when == When::After);
            let card: Vec<_> = card.map(|s| is("o/r#7", &s.what)).collect();
            merge(&ledger, id, "o/r#7");
            assert_eq!(open(&ledger), card, "{commit}");
        }
    }

    let (_dir, path, ledger) = common::ledger();
    let id = lane(&ledger);
    hand_off(&path, id, ready(HEAD, seen));
    hand_off(&path, id, ready("abcdef1", json!([after("not merged")])));
    cancel_and_reopen(&ledger, id);
    words(&ledger, id, json!([after("of the next commit")]));
    merge(&ledger, id, "o/r#7");
    assert_eq!(open(&ledger), [is("o/r#7", "rotate the key")]);
}
