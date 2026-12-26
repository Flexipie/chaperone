//! A lane stamped with a pipeline that left this binary (v21, lean1 to lean5): no gate
//! gets looser, and one cancelled then reopened runs on the current pipeline.

mod common;
mod gated;

use chaperone_core::checks::{CheckInput, FindingMove, RunInput};
use chaperone_core::ledger::{Applied, EventKind, Findings, Mutation, Refusal};
use chaperone_core::pipeline::{self, Fact};
use chaperone_core::review;
use chaperone_core::work::{ClaimInput, UpdateInput};
use gated::*;
use serde_json::json;

/// Lane 1, claimed, then stamped `id` on its row and on its claim, as a lane
/// an older binary claimed there reads.
fn gone(id: &str) -> Gated {
    let lane = Gated::on("lean6", "code");
    stamp_as(&lane, id);
    lane
}

fn stamp_as(lane: &Gated, id: &str) {
    let db = rusqlite::Connection::open(lane.db()).unwrap();
    let set = "UPDATE lanes SET pipeline_id = ?1, pipeline_hash = 'old'";
    db.execute(set, [id]).unwrap();
}

fn stamp(lane: &Gated) -> (String, String) {
    let now = lane.ledger.now().unwrap();
    let item = lane.ledger.work_get(1, &now).unwrap().unwrap();
    (item.pipeline_id.unwrap(), item.pipeline_hash.unwrap())
}

fn to_status(lane: &Gated, status: &str) -> Result<(), Refusal> {
    let update = UpdateInput {
        status: Some(status.into()),
        reason: Some("r".into()),
        ..UpdateInput::default()
    };
    let moved = lane
        .ledger
        .work_update(&lane.lane, 1, &update, None, None, false);
    moved.unwrap().map(|_| ())
}

fn claim(lane: &Gated, pipeline: Option<&str>) -> Result<(), Refusal> {
    let input = ClaimInput {
        pipeline: pipeline.map(String::from),
        ..ClaimInput::default()
    };
    let claimed = lane.ledger.work_claim(&lane.lane, 1, &input, None, false);
    claimed.unwrap().map(|_| ())
}

/// The lane given up, as a binary from before #635 wrote it.
fn release(lane: &Gated) {
    let at = lane.ledger.now().unwrap();
    let item = lane.ledger.work_get(1, &at).unwrap().unwrap();
    let changed = json!({
        "agent": {"from": item.agent, "to": null},
        "session": {"from": item.session, "to": null},
        "status": {"from": item.status, "to": "queued"},
    });
    let released = Mutation::Event {
        kind: EventKind::LaneReleased,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(json!({ "changed": changed })).unwrap(),
    };
    let done = lane.ledger.apply(&lane.lane, None, &at, released).unwrap();
    assert!(matches!(done, Applied::Committed(_)), "{done:?}");
}

fn unknown(r: Result<impl std::fmt::Debug, Refusal>, id: &str) {
    match r {
        Err(Refusal::PipelineUnknown { pipeline_id, .. }) => assert_eq!(pipeline_id, id),
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_the_harness_records_the_checks_of_a_gone_pipeline() {
    for id in [
        "v20",
        "v21",
        "lean1",
        "lean2",
        "lean3",
        "lean4",
        "lean5",
        "never-was",
    ] {
        let lane = gone(id);
        for check in ["diff", "tests", "review", "merge_verdict", "plan_check"] {
            let session = raw(
                &lane.ledger,
                1,
                check,
                "session",
                json!({"decision": "yes"}),
            );
            refused(session, "harness runs");
        }
    }
}

/// A verdict a session wrote while no rule refused it is not read as one.
#[test]
fn a_session_verdict_on_a_gone_pipeline_is_not_read() {
    let lane = Gated::unclaimed("code");
    let input = CheckInput {
        work: 1,
        check: "merge_verdict".into(),
        head: HEAD.into(),
        outcome: "ran".into(),
        decision: Some("yes".into()),
        ..CheckInput::default()
    };
    let fresh = pair("fresh", "s2");
    lane.ledger.check_record(&fresh, &input).unwrap().unwrap();
    claim(&lane, None).unwrap();
    stamp_as(&lane, "v21");
    let facts = lane.ledger.project(1, Some(HEAD)).unwrap();
    assert_eq!(facts.get("verdict.decision"), &Fact::Absent);
}

#[test]
fn a_gone_pipeline_takes_no_claim_and_no_gated_move() {
    let lane = gone("v21");
    unknown(lane.ready(HEAD), "v21");
    unknown(lane.handoff(HEAD, "done"), "v21");
    release(&lane);
    unknown(claim(&lane, None), "v21");
    unknown(claim(&lane, Some("lean6")), "v21");
}

#[test]
fn the_lane_takes_no_review_finding_out_of_the_recheck() {
    for id in ["v21", "lean2", "lean5", "lean6"] {
        let lane = gone(id);
        let review = lane.run("review", HEAD, json!({"complete": true})).event_id;
        for (status, kind) in [("disputed", None), ("waived", Some("deferred"))] {
            let input = FindingMove {
                check_event_id: review,
                finding_key: "correctness-blocker".into(),
                status: status.into(),
                reason: Some("r".into()),
                waiver_kind: kind.map(String::from),
                waiver_ref: kind.map(|_| "#9".into()),
                ..FindingMove::default()
            };
            let moved = lane.ledger.finding_update(&lane.lane, &input, false);
            refused(moved.unwrap(), "goes");
        }
    }
}

/// The next claim after the reopen stamps the current pipeline, named or not, once; until then the lane keeps the old stamp and its rules.
#[test]
fn a_reopened_lane_of_a_gone_pipeline_is_stamped_again() {
    for (asked, id) in [(None, "lean5"), (Some("lean7"), "lean1")] {
        let lane = gone(id);
        to_status(&lane, "cancelled").unwrap();
        to_status(&lane, "queued").unwrap();
        assert_eq!(stamp(&lane).0, id);
        let session = raw(&lane.ledger, 1, "review", "session", json!({}));
        refused(session, "harness runs");
        refused(claim(&lane, Some(id)), "--pipeline names one of");
        claim(&lane, asked).unwrap();
        let hash = pipeline::current().hash.clone();
        assert_eq!(stamp(&lane), ("lean7".into(), hash));
        // The reopen is spent: gone again, the lane is refused.
        stamp_as(&lane, id);
        release(&lane);
        unknown(claim(&lane, None), id);
    }
}

#[test]
fn a_reopened_lane_of_a_known_pipeline_keeps_it() {
    let lane = Gated::on("lean6", "code");
    let db = rusqlite::Connection::open(lane.db()).unwrap();
    let set = "UPDATE lanes SET pipeline_hash = 'old'";
    db.execute(set, []).unwrap();
    to_status(&lane, "cancelled").unwrap();
    to_status(&lane, "queued").unwrap();
    claim(&lane, None).unwrap();
    assert_eq!(stamp(&lane), ("lean6".into(), "old".into()));
}

/// Neither the reviews nor the verdict of the pipeline that is gone count on
/// the new one: its one fresh review still has to run.
#[test]
fn a_review_from_before_the_new_stamp_is_not_the_new_pipelines() {
    let lane = gone("v21");
    lane.run("review", HEAD, json!({"complete": true, "round": 1}));
    lane.verdict(HEAD, "yes");
    let fact = |path: &str| {
        lane.ledger
            .project(1, Some(HEAD))
            .unwrap()
            .get(path)
            .clone()
    };
    assert_eq!(fact("verdict.decision"), Fact::Str("yes".into()));
    to_status(&lane, "cancelled").unwrap();
    to_status(&lane, "queued").unwrap();
    claim(&lane, None).unwrap();
    assert_eq!(fact("review.spent"), Fact::Bool(false));
    assert_eq!(fact("verdict.decision"), Fact::Absent);
    assert_ne!(fact("review.complete"), Fact::Bool(true));
    assert_eq!(review::fresh(&lane.ledger, 1).unwrap(), 0);
    // Its session is shown the whole change, not what came after the old one.
    assert_eq!(review::reviewed(&lane.ledger, 1).unwrap(), None);
}

/// What only the gone pipelines wrote (their stamp, an accepted plan finding)
/// folds to the same tables.
#[test]
fn a_gone_pipelines_events_still_rebuild() {
    let lane = Gated::on("lean6", "code");
    let found = json!({"finding_key": "p", "severity": "risk", "title": "t", "body": "b"});
    let input = RunInput {
        work: 1,
        check: "plan_check".into(),
        head: HEAD.into(),
        findings: Some(Findings::List(vec![serde_json::from_value(found).unwrap()])),
        ..RunInput::default()
    };
    let plan = lane.ledger.check_run(&lane.owner, &input).unwrap().unwrap();
    lane.rule(&lane.owner, plan.event_id, "p", "verified");
    let db = rusqlite::Connection::open(lane.db()).unwrap();
    db.execute_batch(
        "UPDATE events SET payload_json = json_set(payload_json, '$.pipeline_id', 'v21')
          WHERE payload_json->>'$.pipeline_id' = 'lean7';
         UPDATE events SET payload_json = json_set(payload_json, '$.status', 'accepted')
          WHERE kind = 'finding.updated'",
    )
    .unwrap();
    lane.ledger.rebuild().unwrap();
    let read = |sql: &str| -> String { db.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(read("SELECT pipeline_id FROM lanes"), "v21");
    let status = "SELECT status FROM findings WHERE finding_key = 'p'";
    assert_eq!(read(status), "accepted");
    common::assert_consistent(&lane.db());
}

#[test]
fn a_new_stamp_keeps_the_diff_and_the_old_reviews_open_blockers() {
    let lane = gone("v21");
    let diff = json!({"files": 1, "code_lines": 3, "changes_code": true, "uncounted_files": 0});
    let first = lane.run("diff", HEAD, diff.clone());
    lane.run("review", HEAD, json!({"complete": true, "round": 1}));
    to_status(&lane, "cancelled").unwrap();
    to_status(&lane, "queued").unwrap();
    claim(&lane, None).unwrap();
    // The same commit replays the diff, which is read as the new pipeline's.
    let again = lane.run("diff", HEAD, diff);
    assert_eq!((again.replayed, again.event_id), (true, first.event_id));
    lane.run("review", HEAD, json!({"complete": true, "round": 1}));
    let facts = lane.ledger.project(1, Some(HEAD)).unwrap();
    assert_eq!(facts.get("commit.changes_code"), &Fact::Bool(true));
    assert_eq!(facts.get("review.complete"), &Fact::Bool(true));
    // The blocker and the risk of each of the two reviews.
    assert_eq!(facts.get("findings.open_blocking"), &Fact::Int(4));
}
