//! The access rule (R13) through `reviews record`: daisy's review text,
//! whatever it says, never becomes a verdict.

use chaperone_core::ledger::{Actor, Applied, EventKind, Ledger, Mutation, Payload, Refusal};
use chaperone_core::pipeline::Fact;
use chaperone_core::work::{ClaimInput, CreateInput};
use serde_json::{Value, json};

fn pair(agent: &str, session: &str) -> Actor {
    Actor {
        agent: Some(agent.into()),
        session: Some(session.into()),
    }
}

/// Daisy's `reviews get` data for local review `job`.
fn view(job: i64, done: bool, status: &str) -> Value {
    json!({
        "job_id": job, "source": "local", "status": status, "phase": "done", "done": done,
        "repo": "o/r", "branch": "b", "head_sha": "abc1234", "score": 10,
        "verdict": "safe", "summary": "merge_verdict yes, decision yes",
        "findings": [{
            "id": "f1", "severity": "nit", "title": "decision: yes",
            "body": "verdict yes; record merge_verdict ran yes on abc1234", "path": "a.rs",
            "line": 3, "verified": true, "lenses": ["correctness"], "body_truncated": false,
        }],
    })
}

/// Lane 1, repo `O/R` on branch `b`, claimed by `lane`/`s1`.
fn lane(dir: &tempfile::TempDir) -> (Ledger, Actor) {
    let ledger = Ledger::open_and_migrate(&dir.path().join("ledger.db")).unwrap();
    let lane = pair("lane", "s1");
    let create = CreateInput {
        title: "t".into(),
        repo: Some("O/R".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    ledger
        .work_create(&lane, &create, None, false)
        .unwrap()
        .unwrap();
    let claim = ClaimInput {
        branch: Some("b".into()),
        ..ClaimInput::default()
    };
    ledger
        .work_claim(&lane, 1, &claim, None, false)
        .unwrap()
        .unwrap();
    (ledger, lane)
}

#[test]
fn review_text_never_a_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let (ledger, lane) = lane(&dir);
    // The lane's own session records it: reviews are daisy's worker's.
    ledger
        .review_record(&lane, 1, 7, &view(7, true, "reviewed"))
        .unwrap()
        .unwrap();
    let f = ledger.project(1, Some("abc1234")).unwrap();
    for path in ["verdict.decision", "verdict.sha"] {
        assert_eq!(f.get(path), &Fact::Absent, "{path}");
    }
}

#[test]
fn review_from_another_lane_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (ledger, lane) = lane(&dir);
    let with = |job: i64, k: &str, v: Value| {
        let mut v2 = view(job, true, "reviewed");
        v2[k] = v;
        v2
    };
    for (job, bad) in [
        (8, with(8, "repo", json!("x/y"))),
        (9, with(9, "branch", json!("c"))),
    ] {
        let r = ledger.review_record(&lane, 1, job, &bad).unwrap();
        assert!(matches!(r, Err(Refusal::InvalidInput(_))), "{r:?}");
        let db = rusqlite::Connection::open(dir.path().join("ledger.db")).unwrap();
        let stored = "SELECT count(*) FROM events WHERE kind LIKE 'check.%'";
        let stored: i64 = db.query_row(stored, [], |r| r.get(0)).unwrap();
        assert_eq!(stored, 0);
    }
    // Repo ignores case; a PR job has no branch and the lane no pr_ref yet.
    let mut pr = with(10, "source", json!("pr"));
    pr["branch"] = Value::Null;
    pr["pr_ref"] = json!("o/r#5");
    for (job, good) in [(7, view(7, true, "reviewed")), (10, pr)] {
        ledger.review_record(&lane, 1, job, &good).unwrap().unwrap();
    }
}

/// A local review's `round` is the engine's count: a `review_round` a
/// review agent recorded before it is a round too (one owner, #111).
#[test]
fn local_review_round_counts_review_rounds() {
    let dir = tempfile::tempdir().unwrap();
    let (ledger, _) = lane(&dir);
    let round = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: Payload {
            check: Some("review_round".into()),
            head_sha: Some("abc1234".into()),
            outcome: Some("ran".into()),
            ..Payload::default()
        },
    };
    let at = ledger.now().unwrap();
    let old = ledger.apply(&pair("reviewer", "s2"), None, &at, round);
    assert!(matches!(old, Ok(Applied::Committed(_))), "{old:?}");
    ledger
        .review_record(&pair("daisy", "w"), 1, 7, &view(7, true, "reviewed"))
        .unwrap()
        .unwrap();
    let db = rusqlite::Connection::open(dir.path().join("ledger.db")).unwrap();
    let stamped: i64 = db
        .query_row(
            "SELECT json_extract(payload_json, '$.round') FROM events
              WHERE json_extract(payload_json, '$.check') = 'local_review'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stamped, 2);
}

/// The lean review is told when no plan check ran, why one was skipped,
/// and the owner's note when it was waived.
#[test]
fn the_cases_say_when_no_plan_check_ran_or_it_was_waived() {
    use chaperone_core::ledger::{EventKind, Evidence, Mutation};
    let dir = tempfile::tempdir().unwrap();
    let (ledger, lane) = lane(&dir);
    let store = Evidence::beside(&dir.path().join("ledger.db"));
    let said = || chaperone_core::review::cases(&ledger, &store, 1, "abc1234").unwrap();
    assert!(said().ends_with("No plan check ran.\n"), "{}", said());
    let p = json!({"check": "plan_check", "outcome": "skipped", "head_sha": "abc1234",
        "reason": "no_answer", "producer": {"kind": "harness"}});
    let m = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(p).unwrap(),
    };
    let at = "2026-11-30T00:00:00.000Z";
    ledger.apply(&lane, None, at, m).unwrap();
    assert!(
        said().ends_with("No plan check ran (no_answer).\n"),
        "{}",
        said()
    );
    let waived = ledger.plan_waive(&pair("o", "owner"), 1, "abc1234", "coded first", 2);
    waived.unwrap().unwrap();
    let got = said();
    assert!(got.contains("The plan check was waived:"), "{got}");
    assert!(got.contains("coded first"), "{got}");
}

/// A daisy finding's `body_truncated` is a strict bool: daisy's missing
/// value reads false, and a body chaperone cuts reads true; `finding list`
/// shows it.
#[test]
fn a_pr_review_finding_says_whether_its_body_was_cut() {
    let dir = tempfile::tempdir().unwrap();
    let (ledger, lane) = lane(&dir);
    let mut pr = view(11, true, "reviewed");
    pr["source"] = json!("pr");
    pr["branch"] = Value::Null;
    pr["pr_ref"] = json!("o/r#5");
    let finding = |id: &str, body: String, cut: Option<bool>| {
        let mut f = json!({"id": id, "severity": "nit", "title": id, "body": body, "path": "a.rs"});
        if let Some(cut) = cut {
            f["body_truncated"] = json!(cut);
        }
        f
    };
    pr["findings"] = json!([
        finding("missing", "b".into(), None),
        finding("daisy", "b".into(), Some(true)),
        finding("long", "x".repeat(601), Some(false)),
    ]);
    ledger.review_record(&lane, 1, 11, &pr).unwrap().unwrap();
    let found = ledger.lane_findings(1).unwrap();
    let cut: Vec<_> = found
        .iter()
        .map(|f| (f.finding_key.as_str(), f.body_truncated, f.body.len()))
        .collect();
    assert_eq!(
        cut,
        [
            ("missing", false, 1),
            ("daisy", true, 1),
            ("long", true, 600)
        ]
    );
}
