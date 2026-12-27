//! Which commit a suite only a Mac can run has to pass on (#727).

mod common;

use chaperone_core::ledger::{EventKind, Ledger, Mutation};
use chaperone_core::work::{ClaimInput, CreateInput};
use common::actor;
use serde_json::{Value, json};

fn lane() -> (tempfile::TempDir, Ledger) {
    let (dir, _, ledger) = common::ledger();
    let input = CreateInput {
        title: "t".into(),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    ledger
        .work_create(&actor("1"), &input, None, false)
        .unwrap()
        .unwrap();
    let claim = ClaimInput::default();
    ledger
        .work_claim(&actor("1"), 1, &claim, None, false)
        .unwrap()
        .unwrap();
    (dir, ledger)
}

fn add(ledger: &Ledger, check: &str, head: &str, mut fields: Value) {
    fields["check"] = json!(check);
    fields["outcome"] = json!("ran");
    fields["head_sha"] = json!(head);
    fields["producer"] = json!({"kind": "harness"});
    let check = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(fields).unwrap(),
    };
    let at = ledger.now().unwrap();
    ledger.apply(&actor("h"), None, &at, check).unwrap();
}

fn needs(system: &str) -> Value {
    json!({"result": "pass", "not_run": [{"name": "s", "why": "w", "needs": {"system": system}}]})
}

fn mac(result: &str) -> Value {
    json!({"result": result, "suites": ["s"], "only_suites": true, "machine": {"name": "m"}})
}

/// The commit suite `s` has to pass on, and whether it did.
fn state(ledger: &Ledger, head: &str) -> Option<(String, Option<bool>)> {
    let mut found = ledger.suites(1, head).unwrap();
    assert!(found.len() < 2);
    found.pop().map(|s| (s.commit, s.ran.map(|r| r.passed)))
}

#[test]
fn a_merge_of_the_base_needs_its_own_run_and_a_comment_does_not() {
    let (_dir, ledger) = lane();
    let [one, two, three, four] = ["1", "2", "3", "4"].map(|c| c.repeat(40));
    let on = |sha: &str, ran| Some((sha.to_string(), ran));
    add(&ledger, "tests", &one, needs("macos"));
    assert_eq!(state(&ledger, &one), on(&one, None));
    assert_eq!(state(&ledger, &one[..7]), on(&one, None));
    // GitHub may never have had the earlier one.
    add(&ledger, "diff", &two, json!({"tests_carried_from": one}));
    assert_eq!(state(&ledger, &two), on(&two, None));
    add(&ledger, "tests", &one, mac("pass"));
    assert_eq!(state(&ledger, &one), on(&one, Some(true)));
    assert_eq!(state(&ledger, &two), on(&one, Some(true)));
    let left = |from: &str| json!({"tests_left_to_ci": {"from": from, "jobs": ["t"]}});
    add(&ledger, "diff", &three, left(&one));
    add(
        &ledger,
        "tests",
        &three,
        json!({"result": "pass", "ci": {"pr": "o/r#1"}}),
    );
    assert_eq!(state(&ledger, &three), on(&three, None));
    add(&ledger, "diff", &four, left(&three));
    add(&ledger, "tests", &four, mac("fail"));
    assert_eq!(state(&ledger, &four), on(&four, Some(false)));
    assert_eq!(state(&ledger, &"5".repeat(40)), None);
}

#[test]
fn a_later_run_without_the_suite_keeps_its_result() {
    let (_dir, ledger) = lane();
    let head = "a".repeat(40);
    let passed = || {
        let facts = ledger.project(1, Some(&head)).unwrap();
        facts.get("tests.passed").clone()
    };
    add(&ledger, "tests", &head, mac("pass"));
    assert_eq!(passed(), chaperone_core::pipeline::Fact::Absent);
    add(&ledger, "tests", &head, needs("macos"));
    assert_eq!(state(&ledger, &head).unwrap().1, Some(true));
    add(&ledger, "tests", &head, mac("fail"));
    add(&ledger, "tests", &head, needs("macos"));
    assert_eq!(state(&ledger, &head).unwrap().1, Some(false));
    assert_eq!(passed(), chaperone_core::pipeline::Fact::Bool(false));
}

#[test]
fn only_a_suite_for_a_mac_waits() {
    let (_dir, ledger) = lane();
    let head = "a".repeat(40);
    for system in ["linux", "any"] {
        add(&ledger, "tests", &head, needs(system));
        assert_eq!(state(&ledger, &head), None, "{system}");
    }
}

#[test]
fn a_suite_that_failed_on_a_commit_ends_the_pass_it_carries() {
    let (_dir, ledger) = lane();
    let [one, two] = ["1", "2"].map(|c| c.repeat(40));
    let carried = || {
        let facts = ledger.project(1, Some(&two)).unwrap();
        facts.get("tests.carried").clone()
    };
    add(&ledger, "tests", &one, needs("macos"));
    add(&ledger, "diff", &two, json!({"tests_carried_from": one}));
    assert_eq!(carried(), chaperone_core::pipeline::Fact::Bool(true));
    add(&ledger, "tests", &two, mac("fail"));
    assert_eq!(carried(), chaperone_core::pipeline::Fact::Bool(false));
}
