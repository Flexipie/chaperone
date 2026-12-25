//! Pipeline v21 on a lane: each gate of its ready and done rows both ways,
//! on harness events written through the core functions `check run` calls.

mod gated;

use chaperone_core::checks::{CheckInput, FindingMove};
use chaperone_core::ledger::{Applied, EventKind, Mutation, Refusal};
use chaperone_core::pipeline::{self, Denied, Fact, FactBundle, Phase, Route};
use gated::*;
use serde_json::{Value, json};

/// A code lane climbs v21's ready row: each gate denies, with its id and
/// the facts it read, until the harness fact it needs is recorded. A diff
/// past `code_lines` and no tests run deny nothing: v21 asks the review what
/// to cut and leaves tests to CI. lean1's row is v21's.
#[test]
fn ready_climbs_v21_s_row() {
    for pipeline in ["v21", "lean1"] {
        climb(Gated::on(pipeline, "code"));
    }
}

fn climb(lane: Gated) {
    let binary = json!({"code_lines": 1, "changes_code": true, "uncounted_files": 1});
    lane.run("diff", THIRD, binary);
    let uncounted = denied("no_uncounted_files", &["commit.uncounted_files"]);
    assert_eq!(lane.ready(THIRD), uncounted);
    lane.diff(HEAD, 500, true);
    let complete = denied("review_complete", &["review.complete"]);
    assert_eq!(lane.ready(HEAD), complete);
    lane.run("review", HEAD, json!({"complete": false}));
    assert_eq!(lane.ready(HEAD), complete);
    let review = lane.run("review", HEAD, json!({"complete": true})).event_id;
    let blocking = denied("no_blocking_findings", &["findings.open_blocking"]);
    assert_eq!(lane.ready(HEAD), blocking);
    lane.rule(&lane.owner, review, "correctness-blocker", "refuted");
    lane.rule(&lane.owner, review, "correctness-risk", "waived");
    assert_eq!(lane.ready(HEAD), denied("plan_or_no_code", &PLAN));
    lane.run("plan_check", OTHER, json!({}));
    assert_eq!(lane.ready(HEAD), denied("smoke_or_no_code", &SMOKE));
    lane.claim(HEAD);
    let yes = denied("verdict_is_yes", &["verdict.decision"]);
    assert_eq!(lane.ready(HEAD), yes);
    lane.verdict(AMEND, "yes");
    let on_head = denied("verdict_on_head", &["verdict.sha", "commit.sha"]);
    assert_eq!(lane.ready(HEAD), on_head);
    lane.verdict(HEAD, "yes");
    lane.ready(HEAD).unwrap();
    assert_eq!(lane.board(), (true, "the lane says ready".into()));
}

/// lean2's ready row needs no plan check. Blocking findings and a no deny
/// it until the lane's reviews are spent (its fresh review and both
/// rechecks used), then it takes the no on the head; a verdict on the head
/// is still needed. The lane may not dispute a finding to spend them early,
/// and the owner's merge still takes only a yes.
#[test]
fn ready_climbs_lean2_s_row() {
    let lane = Gated::on("lean2", "code");
    lane.diff(HEAD, 5, true);
    let review = lane
        .run("review", HEAD, json!({"complete": true, "round": 1}))
        .event_id;
    let fixed = denied(
        "fixed_or_spent",
        &["findings.open_blocking", "review.spent"],
    );
    assert_eq!(lane.ready(HEAD), fixed);
    let dispute = FindingMove {
        check_event_id: review,
        finding_key: "correctness-blocker".into(),
        status: "disputed".into(),
        reason: Some("a.rs:1".into()),
        ..FindingMove::default()
    };
    let disputed = lane.ledger.finding_update(&lane.lane, &dispute, false);
    refused(
        disputed.unwrap(),
        "fixes a review finding or leaves it open",
    );
    // A PR reviewer's finding spends no recheck: the lane still disputes it.
    let pr_review = json!({"check": "local_review", "outcome": "ran", "head_sha": HEAD,
        "findings": [{"finding_key": "f1", "severity": "blocker", "title": "t", "body": "b"}]});
    let m = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(pr_review).unwrap(),
    };
    let now = lane.ledger.now().unwrap();
    let applied = lane.ledger.apply(&pair("daisy", "job"), None, &now, m);
    let Applied::Committed(e) = applied.unwrap() else {
        panic!("not committed");
    };
    let other = FindingMove {
        check_event_id: e.id,
        finding_key: "f1".into(),
        ..dispute
    };
    lane.ledger
        .finding_update(&lane.lane, &other, false)
        .unwrap()
        .unwrap();
    // Each fix's recheck, on its own commit.
    let recheck = json!({"complete": true, "rechecked_from": review});
    lane.run("review", OTHER, recheck.clone());
    assert_eq!(lane.ready(HEAD), fixed);
    let facts = lane.ledger.project(1, Some(HEAD)).unwrap();
    assert_eq!(facts.get("review.spent"), &Fact::Bool(false));
    lane.run("review", THIRD, recheck);
    assert_eq!(lane.ready(HEAD), denied("smoke_or_no_code", &SMOKE));
    lane.claim(HEAD);
    let on_head = denied("verdict_on_head", &["verdict.sha", "commit.sha"]);
    assert_eq!(lane.ready(HEAD), on_head);
    lane.verdict(HEAD, "no");
    lane.ready(HEAD).unwrap();
    let facts = lane.ledger.project(1, Some(HEAD)).unwrap();
    assert_eq!(facts.get("review.spent"), &Fact::Bool(true));
    assert_eq!(facts.get("verdict.decision"), &Fact::Str("no".into()));
    let merge = || {
        let (gh, herdr) = ("gh".as_ref(), "herdr".as_ref());
        let m = chaperone_core::merge::merge(
            &lane.ledger,
            &lane.owner,
            gh,
            herdr,
            1,
            "o/r#1",
            None,
            None,
            "t",
            &|_| Ok(()),
        );
        m.unwrap().err()
    };
    assert_eq!(
        merge().as_deref(),
        Some("the verdict is not YES: `chaperone lane 1 --merge` shows why")
    );
    // A later yes on the same head (the helper's run key would replay the no).
    let yes = json!({"decision": "yes"});
    raw(&lane.ledger, 1, "merge_verdict", "harness", yes).unwrap();
    assert_eq!(merge().as_deref(), Some("the lane's PR is now none"));
}

/// A code lane climbs v21's done row: the plan check, then a yes on the
/// head; a lane whose diff changes no code needs neither.
#[test]
fn done_climbs_v21_s_row() {
    let lane = Gated::on("v21", "code");
    lane.diff(HEAD, 5, true);
    assert_eq!(lane.handoff(HEAD, "done"), denied("plan_or_no_code", &PLAN));
    lane.run("plan_check", OTHER, json!({}));
    assert_eq!(lane.handoff(HEAD, "done"), denied("done_verdict", &DONE));
    lane.verdict(HEAD, "yes");
    lane.handoff(HEAD, "done").unwrap();

    let docs = Gated::on("v21", "code");
    docs.diff(HEAD, 0, false);
    docs.handoff(HEAD, "done").unwrap();
}

/// `stamp_ok` holds on every lane of a pipeline (the climbs above); its
/// denial is the stamp of another pipeline, which none of its lanes can
/// carry: each claimable pipeline passes its own stamp only.
#[test]
fn stamp_ok_denies_another_stamp() {
    let expected = Denied {
        gate: "stamp_ok".into(),
        fact_paths: vec!["pipeline.id".into()],
    };
    for p in pipeline::claimable() {
        for (stamp, passes) in [
            ("v20", false),
            ("v21", p.id == "v21"),
            ("lean1", p.id == "lean1"),
            ("lean2", p.id == "lean2"),
        ] {
            let mut facts = FactBundle::default();
            facts.set("pipeline.id", stamp);
            let denial = p.evaluate("handoff", Route::CodePr, Phase::Ready, &facts);
            assert_eq!(
                denial.err() == Some(expected.clone()),
                !passes,
                "{} {stamp}",
                p.id
            );
        }
    }
}

/// v21: once the lane's PR is recorded merged, done needs no verdict, and
/// the done event says the merge had none (not when it had a yes).
#[test]
fn a_v21_lane_whose_pr_merged_is_done_without_a_verdict() {
    for yes in [false, true] {
        let lane = Gated::on("v21", "code");
        lane.run("plan_check", OTHER, json!({}));
        lane.diff(HEAD, 5, true);
        let update = chaperone_core::work::UpdateInput {
            pr_ref: Some("o/r#1".into()),
            ..Default::default()
        };
        let l = &lane.ledger;
        l.work_update(&lane.lane, 1, &update, None, None, false)
            .unwrap()
            .unwrap();
        let unmerged = lane.handoff(HEAD, "done");
        assert!(
            matches!(&unmerged, Err(Refusal::GateDenied { gate, .. }) if gate == "done_verdict"),
            "{unmerged:?}"
        );
        let merged = chaperone_core::checks::MergedInput {
            work: 1,
            pr: "o/r#1".into(),
            merge_sha: "abcdef1".into(),
            head: "1234567".into(),
            merged_at: "2026-11-05T10:00:00.000Z".into(),
            ..Default::default()
        };
        l.work_merged(&lane.owner, &merged).unwrap().unwrap();
        if yes {
            lane.verdict(HEAD, "yes");
        }
        lane.handoff(HEAD, "done").unwrap();
        let events = l.work_events(1).unwrap();
        let done = events.iter().rfind(|e| e.action == "handoff").unwrap();
        let detail: Value = serde_json::from_str(&done.detail_json).unwrap();
        let flag = if yes { Value::Null } else { json!(true) };
        assert_eq!(detail["merged_without_verdict"], flag, "{detail}");
    }
}

/// Daisy's PR review holds ready while a finding of the newest one that ran
/// has no outcome (#349). No review, or only a record of why there is none,
/// holds nothing; the lane labels each finding, a blocker `fixed` included.
/// lean2 holds it the same way (#390).
#[test]
fn ready_waits_for_an_outcome_on_each_daisy_finding() {
    for pipeline in ["v21", "lean2"] {
        waits_for_outcomes(Gated::on(pipeline, "code"));
    }
}

fn waits_for_outcomes(lane: Gated) {
    lane.diff(HEAD, 5, true);
    let review = lane.run("review", HEAD, json!({"complete": true})).event_id;
    lane.rule(&lane.owner, review, "correctness-blocker", "refuted");
    lane.rule(&lane.owner, review, "correctness-risk", "waived");
    lane.run("plan_check", OTHER, json!({}));
    lane.claim(HEAD);
    lane.verdict(HEAD, "yes");
    let two = lane.ledger.review_none(&lane.lane, 1, HEAD, "two\nlines");
    refused(two.unwrap(), "--none is one non-blank line");
    let none = lane
        .ledger
        .review_none(&lane.lane, 1, HEAD, "daisy not running");
    none.unwrap().unwrap();
    let state = |l: &Gated| {
        l.ledger
            .project(1, None)
            .unwrap()
            .get("daisy_review.state")
            .clone()
    };
    assert_eq!(state(&lane), Fact::Str("absent".into()));
    lane.ready(HEAD).unwrap();
    let found = [("f1", "blocker"), ("f2", "nit")]
        .map(|(id, severity)| json!({"id": id, "severity": severity, "title": "t"}));
    let view = json!({"job_id": 3, "source": "pr", "status": "reviewed", "done": true,
        "head_sha": HEAD, "score": 6, "findings": found});
    let recorded = lane.ledger.review_record(&lane.lane, 1, 3, &view).unwrap();
    recorded.unwrap();
    let labelled = denied("pr_review_labelled", &["pr_review.unlabelled"]);
    assert_eq!(lane.ready(HEAD), labelled);
    let event = lane.ledger.lane_findings(1).unwrap();
    let event = event
        .iter()
        .find(|f| f.check == "pr_review")
        .unwrap()
        .check_event_id;
    let label = |key: &str, outcome: &str| {
        let input = FindingMove {
            check_event_id: event,
            finding_key: key.into(),
            reason: Some("r".into()),
            ..FindingMove::default()
        };
        lane.ledger
            .finding_label(&lane.lane, &input, outcome, false)
            .unwrap()
    };
    label("f1", "fixed").unwrap();
    assert_eq!(lane.ready(HEAD), labelled);
    label("f2", "wrong").unwrap();
    lane.ready(HEAD).unwrap();
}

#[test]
fn a_daisy_doc_finding_is_not_put_off_on_lean6() {
    let lane = Gated::on("lean6", "code");
    lane.run(
        "diff",
        HEAD,
        json!({"code_lines": 1, "changes_code": true, "uncounted_files": 0}),
    );
    lane.run("tidy", HEAD, json!({"items": []}));
    assert_eq!(lane.ready(HEAD), denied("tidy_done", &["tidy.open"]));

    let found = json!([{"id": "f1", "severity": "nit", "title": "t", "path": "docs/x.md"}]);
    let view = json!({"job_id": 3, "source": "pr", "status": "reviewed", "done": true,
        "head_sha": HEAD, "score": 6, "findings": found});
    let recorded = lane.ledger.review_record(&lane.lane, 1, 3, &view).unwrap();
    recorded.unwrap();
    let found = lane.ledger.lane_findings(1).unwrap();
    let daisy = found.iter().find(|f| f.check == "pr_review").unwrap();
    let event = daisy.check_event_id;
    let open = || {
        lane.ledger
            .project(1, None)
            .unwrap()
            .get("findings.open_wording")
            .clone()
    };
    let label = |outcome: &str, reason: &str| {
        let input = FindingMove {
            check_event_id: event,
            finding_key: "f1".into(),
            reason: Some(reason.into()),
            ..FindingMove::default()
        };
        lane.ledger
            .finding_label(&lane.lane, &input, outcome, false)
            .unwrap()
    };
    assert_eq!(open(), Fact::Int(1));
    refused(
        label("intentional", "out of scope here"),
        "is fixed, or kept",
    );
    refused(
        label("did_not_matter", "nobody reads it"),
        "is fixed, or kept",
    );
    label("intentional", "the old name is the one users type").unwrap();
    assert_eq!(open(), Fact::Int(0));
}

/// lean3's ready row needs the harness tests passed on the head, or carried
/// to it by a diff that names a commit whose newest tests passed. A diff
/// that names none (a code delta) carries nothing, and nor does a commit
/// whose newest tests failed.
#[test]
fn ready_climbs_lean3_s_tests_gate() {
    let lane = Gated::on("lean3", "code");
    let tests = denied(
        "tests_or_no_code",
        &["commit.changes_code", "tests.passed", "tests.carried"],
    );
    lane.diff(HEAD, 5, true);
    let review = lane
        .run("review", HEAD, json!({"complete": true, "round": 1}))
        .event_id;
    lane.rule(&lane.owner, review, "correctness-blocker", "refuted");
    lane.rule(&lane.owner, review, "correctness-risk", "waived");
    lane.claim(HEAD);
    lane.verdict(HEAD, "yes");
    assert_eq!(lane.ready(HEAD), tests);
    lane.run("tests", HEAD, json!({"result": "fail"}));
    assert_eq!(lane.ready(HEAD), tests);
    lane.run("tests", HEAD, json!({"result": "pass"}));
    lane.ready(HEAD).unwrap();
    let carried = json!({"code_lines": 5, "changes_code": true, "uncounted_files": 0,
        "tests_carried_from": HEAD});
    lane.run("diff", OTHER, carried);
    lane.diff(THIRD, 6, true);
    let on = |head| {
        lane.run(
            "review",
            head,
            json!({"complete": true, "carried_from": review}),
        );
        lane.claim(head);
        lane.verdict(head, "yes");
        lane.ready(head)
    };
    on(OTHER).unwrap();
    assert_eq!(on(THIRD), tests);
    // A pass replays on its commit and profile: a later failure is under another profile.
    raw(
        &lane.ledger,
        1,
        "tests",
        "harness",
        json!({"result": "fail"}),
    )
    .unwrap();
    assert_eq!(on(OTHER), tests);
}

/// lean3's smoke_ok also takes a smoke carried to the commit by a diff that names one whose
/// smoke passed, or the lane's skip under `smoke_skip_lines` from one: never past a failed run
/// on the commit, at the limit, from a commit whose smoke did not pass, on lean2, or once the
/// source's smoke fails.
#[test]
fn lean3_smoke_carries_and_skips() {
    const FOURTH: &str = "1111111111111111111111111111111111111111";
    let lane = Gated::on("lean3", "code");
    let smoke = denied(
        "smoke_or_no_code",
        &[&SMOKE[..], &["smoke.carried", "smoke.skipped"]].concat(),
    );
    lane.diff(HEAD, 5, true);
    let review = lane
        .run("review", HEAD, json!({"complete": true, "round": 1}))
        .event_id;
    lane.rule(&lane.owner, review, "correctness-blocker", "refuted");
    lane.rule(&lane.owner, review, "correctness-risk", "waived");
    lane.claim(HEAD);
    lane.run("tests", HEAD, json!({"result": "pass"}));
    lane.verdict(HEAD, "yes");
    lane.ready(HEAD).unwrap();
    let on = |head, carried: bool| {
        let mut diff = json!({"code_lines": 5, "changes_code": true, "uncounted_files": 0,
            "tests_carried_from": HEAD});
        if carried {
            diff["smoke_carried_from"] = json!(HEAD);
        }
        lane.run("diff", head, diff);
        lane.run(
            "review",
            head,
            json!({"complete": true, "carried_from": review}),
        );
        lane.verdict(head, "yes");
        lane.ready(head)
    };
    let record = |head: &str, run: Option<Value>, small: Option<Value>| {
        let input = CheckInput {
            work: 1,
            check: "smoke".into(),
            head: head.into(),
            outcome: if run.is_some() { "ran" } else { "skipped" }.into(),
            reason: small.is_some().then(|| "small_change".into()),
            run,
            small_change: small,
            ..CheckInput::default()
        };
        let r = lane
            .ledger
            .check_record_with(&lane.lane, &input, &[], false);
        r.unwrap().unwrap();
    };
    let skip = |from: &str, lines: i64| {
        let small = json!({"from": from, "code_lines": lines, "note": "n"});
        record(THIRD, None, Some(small));
        lane.ready(THIRD)
    };
    on(OTHER, true).unwrap();
    on(FOURTH, true).unwrap();
    record(
        FOURTH,
        Some(json!({"argv": ["bash", "s.sh"], "exit": 1})),
        None,
    );
    assert_eq!(lane.ready(FOURTH), smoke);
    assert_eq!(on(THIRD, false), smoke);
    assert_eq!(skip(HEAD, 20), smoke);
    assert_eq!(skip(FOURTH, 5), smoke);
    skip(HEAD, 19).unwrap();
    restamp(&lane.db(), 1, "lean2");
    assert_eq!(lane.ready(THIRD), denied("smoke_or_no_code", &SMOKE));
    assert_eq!(lane.ready(OTHER), denied("smoke_or_no_code", &SMOKE));
    restamp(&lane.db(), 1, "lean3");
    raw(
        &lane.ledger,
        1,
        "smoke",
        "harness",
        json!({"result": "fail"}),
    )
    .unwrap();
    assert_eq!(
        (lane.ready(OTHER), lane.ready(THIRD)),
        (smoke.clone(), smoke)
    );
}

/// The owner's merge takes `--head` as a prefix of the handoff head of at
/// least 7 hex characters; a wrong one names both shas in full, and one that
/// is no sha says to give the full sha.
#[test]
fn merge_head_is_a_prefix_of_the_handoff_head() {
    let lane = Gated::on("lean2", "code");
    lane.diff(HEAD, 5, true);
    let review = lane
        .run("review", HEAD, json!({"complete": true, "round": 1}))
        .event_id;
    lane.rule(&lane.owner, review, "correctness-blocker", "refuted");
    lane.rule(&lane.owner, review, "correctness-risk", "waived");
    lane.claim(HEAD);
    lane.verdict(HEAD, "yes");
    lane.ready(HEAD).unwrap();
    let merge = |head: &str| {
        let (gh, herdr) = ("gh".as_ref(), "herdr".as_ref());
        let m = chaperone_core::merge::merge(
            &lane.ledger,
            &lane.owner,
            gh,
            herdr,
            1,
            "o/r#1",
            Some(head),
            None,
            "t",
            &|_| Ok(()),
        );
        m.unwrap().err().unwrap()
    };
    // Past both head checks, the lane holds no PR.
    for head in [&HEAD[..7], HEAD] {
        assert_eq!(merge(head), "the lane's PR is now none");
    }
    assert_eq!(
        merge("abc1234ab9"),
        format!("the lane handed off {HEAD} since you confirmed abc1234ab9")
    );
    for head in ["abc123", "zzzzzzz", &format!("{HEAD}0")] {
        let says = format!("--head {head} is not a commit sha: give the full sha");
        assert_eq!(merge(head), says);
    }
}
