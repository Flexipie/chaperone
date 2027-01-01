//! lean6 on a lane: the gates of their ready and done rows both ways,
//! on harness events written through the core functions `check run` calls.

mod gated;

use chaperone_core::card::Card;
use chaperone_core::checks::{CheckInput, FindingMove, SECOND_REVIEW_WAIVER};
use chaperone_core::ledger::{Applied, EventKind, Mutation, Refusal};
use chaperone_core::pipeline::{self, Denied, Fact, FactBundle, Phase, Route};
use gated::*;
use serde_json::{Value, json};

/// Blocking findings and a no deny
/// ready until the lane's reviews are spent (its fresh review and both
/// rechecks used), then it takes the no on the head; a verdict on the head
/// is still needed. The lane may not dispute a finding to spend them early,
/// and the owner's merge still takes only a yes.
#[test]
fn ready_climbs_lean6_s_row() {
    let lane = Gated::on("lean6", "code");
    lane.diff(HEAD, 5, true);
    let review = lane
        .run("review", HEAD, json!({"complete": true, "round": 1}))
        .event_id;
    let fixed = denied("fixed_or_spent", &FIXED);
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
        "fixes a review finding or asks the repo's orchestrator",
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

/// A code lane's done row takes a yes on the head; a lane whose diff
/// changes no code needs none.
#[test]
fn done_takes_a_yes_or_no_code() {
    let lane = Gated::on("lean6", "code");
    lane.diff(HEAD, 5, true);
    assert_eq!(lane.handoff(HEAD, "done"), denied("done_verdict", &DONE));
    lane.verdict(HEAD, "yes");
    lane.handoff(HEAD, "done").unwrap();

    let docs = Gated::on("lean6", "code");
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
        for stamp in ["v21", "lean5", "lean6", "lean7", "lean8"] {
            let passes = stamp == p.id;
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

/// Once the lane's PR is recorded merged, done needs no verdict, and
/// the done event says the merge had none (not when it had a yes).
#[test]
fn a_lane_whose_pr_merged_is_done_without_a_verdict() {
    for yes in [false, true] {
        let lane = Gated::on("lean6", "code");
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
#[test]
fn ready_waits_for_an_outcome_on_each_daisy_finding() {
    let lane = Gated::on("lean6", "code");
    lane.diff(HEAD, 5, true);
    let review = lane.run("review", HEAD, json!({"complete": true})).event_id;
    lane.rule(&lane.owner, review, "correctness-blocker", "refuted");
    lane.rule(&lane.owner, review, "correctness-risk", "waived");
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

#[test]
fn tidy_holds_lean6_only() {
    for (id, held) in [("lean6", true), ("lean7", false), ("lean8", false)] {
        let lane = Gated::on(id, "code");
        let diff = json!({"code_lines": 5, "changes_code": true, "uncounted_files": 0});
        lane.run("diff", HEAD, diff);
        lane.run("tidy", HEAD, json!({"open": [{"kind": "stale"}]}));
        let gate = if held {
            denied("tidy_done", &["tidy.open"])
        } else {
            denied("review_complete", &["review.complete"])
        };
        assert_eq!(lane.ready(HEAD), gate, "{id}");
    }
}

/// Ready needs the harness tests passed on the head, or carried
/// to it by a diff that names a commit whose newest tests passed. A diff
/// that names none (a code delta) carries nothing, and nor does a commit
/// whose newest tests failed.
#[test]
fn ready_climbs_the_tests_gate() {
    let lane = Gated::on("lean6", "code");
    let tests = denied(
        "tests_or_no_code",
        &["commit.changes_code", "tests.passed", "tests.carried"],
    );
    let diff = |head: &str, from: Value| {
        let fields = json!({"code_lines": 5, "changes_code": true, "uncounted_files": 0,
            "tests_carried_from": from});
        lane.run("diff", head, fields);
        lane.run("tidy", head, json!({"open": []}));
    };
    diff(HEAD, Value::Null);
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
    diff(OTHER, json!(HEAD));
    diff(THIRD, Value::Null);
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

/// `smoke_ok` also takes a smoke carried to the commit by a diff that names one whose
/// smoke passed, or the lane's skip under `smoke_skip_lines` from one: never past a failed run
/// on the commit, at the limit, from a commit whose smoke did not pass, or once the
/// source's smoke fails.
#[test]
fn a_smoke_carries_and_skips() {
    const FOURTH: &str = "1111111111111111111111111111111111111111";
    let lane = Gated::on("lean6", "code");
    let smoke = denied("smoke_or_no_code", &SMOKE);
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
        lane.run("tidy", head, json!({"open": []}));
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
    let lane = Gated::on("lean6", "code");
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

#[test]
fn a_high_risk_change_needs_a_second_model_or_a_decision() {
    let second = denied("second_review", &["commit.risk", "review.second"]);
    let past = denied("smoke_or_no_code", &SMOKE);
    let lane_from = |risk: Value, then: Value| {
        let lane = Gated::on("lean7", "code");
        for (head, risk) in [(HEAD, risk), (OTHER, then)] {
            let mut diff = json!({"code_lines": 5, "changes_code": true, "uncounted_files": 0});
            if !risk.is_null() {
                diff["risk"] = json!({"tier": risk, "why": "w", "orchestrator": "low"});
            }
            lane.run("diff", head, diff);
        }
        lane
    };
    let lane_at = |risk: Value| lane_from(risk.clone(), risk);
    let review = |lane: &Gated, head: &str, fields: Value| {
        let id = lane.run("review", head, fields).event_id;
        lane.rule(&lane.owner, id, "correctness-blocker", "refuted");
        lane.rule(&lane.owner, id, "correctness-risk", "waived");
        id
    };
    let fresh = |round: i64, ran: bool| json!({"complete": true, "round": round, "extra": [{"reviewer": "agy", "ran": ran}]});
    for risk in [Value::Null, json!("low"), json!("medium")] {
        let lane = lane_at(risk);
        review(&lane, HEAD, json!({"complete": true, "round": 1}));
        assert_eq!(lane.ready(HEAD), past);
    }

    let lane = lane_at(json!("high"));
    let first = review(&lane, HEAD, fresh(1, true));
    assert_eq!(lane.ready(HEAD), past);
    let recheck = json!({"complete": true, "rechecked_from": first,
        "extra": [{"reviewer": "agy", "ran": false}]});
    review(&lane, OTHER, recheck);
    assert_eq!(lane.ready(OTHER), past, "the recheck follows the answer");

    let lane = lane_at(json!("high"));
    let first = review(&lane, HEAD, fresh(1, false));
    assert_eq!(lane.ready(HEAD), second);
    let recheck = json!({"complete": true, "rechecked_from": first,
        "extra": [{"reviewer": "agy", "ran": true}]});
    review(&lane, OTHER, recheck);
    assert_eq!(lane.ready(OTHER), second, "it saw the fix alone");
    let bare = raw(
        &lane.ledger,
        1,
        "second_review_waiver",
        "session",
        json!({}),
    );
    refused(bare, "`check waive second-review`'s, with its reason");
    let waive = |who| {
        let ledger = &lane.ledger;
        ledger.limit_waive(who, 1, OTHER, SECOND_REVIEW_WAIVER, None, "read by hand")
    };
    refused(waive(&lane.lane).unwrap(), "has held lane");
    waive(&lane.owner).unwrap().unwrap();
    assert_eq!(lane.ready(OTHER), past);
    review(&lane, HEAD, fresh(2, false));
    assert_eq!(lane.ready(HEAD), second, "a newer whole review");
    let mut since = fresh(3, true);
    since["reviewed_since"] = json!(HEAD);
    review(&lane, OTHER, since);
    assert_eq!(lane.ready(OTHER), second, "it saw the diff since the last");
    let recheck = json!({"complete": true, "rechecked_from": first,
        "extra": [{"reviewer": "claude", "ran": true}]});
    review(&lane, HEAD, recheck);
    assert_eq!(lane.ready(HEAD), past, "the stand-in saw the whole change");

    for (extra, gate) in [
        (json!([]), &second),
        (json!([{"reviewer": "claude", "ran": true}]), &past),
    ] {
        let lane = lane_from(json!("medium"), json!("high"));
        let first = review(&lane, HEAD, fresh(1, true));
        let recheck = json!({"complete": true, "rechecked_from": first, "extra": extra});
        review(&lane, OTHER, recheck);
        assert_eq!(&lane.ready(OTHER), gate, "answered at medium risk: {extra}");
    }
}

/// Also with every review of the lane spent (#736).
#[test]
fn an_open_risk_of_the_high_risk_review_holds_ready_and_no_session_records_one() {
    let lane = Gated::on("lean8", "code");
    lane.diff(HEAD, 5, true);
    let settle = |id: i64| {
        lane.rule(&lane.owner, id, "correctness-blocker", "refuted");
        lane.rule(&lane.owner, id, "correctness-risk", "waived");
    };
    let review = json!({"complete": true, "round": 1});
    let first = lane.run("review", AMEND, review).event_id;
    settle(first);
    for head in [THIRD, OTHER, HEAD] {
        let recheck = json!({"complete": true, "rechecked_from": first});
        settle(lane.run("review", head, recheck).event_id);
    }
    let facts = lane.ledger.project(1, Some(HEAD)).unwrap();
    assert_eq!(facts.get("review.spent"), &Fact::Bool(true));
    let past = denied("smoke_or_no_code", &SMOKE);
    assert_eq!(lane.ready(HEAD), past);

    let session = raw(&lane.ledger, 1, "high_risk_review", "session", json!({}));
    refused(session, "high_risk_review");
    let id = lane
        .run("high_risk_review", HEAD, json!({"complete": true}))
        .event_id;
    assert_eq!(
        lane.ready(HEAD),
        denied("no_open_risks", &["findings.open_risks"])
    );
    lane.agrees(15);
    settle(id);
    assert_eq!(lane.ready(HEAD), past);
}

#[test]
fn the_rulings_a_crash_left_of_the_high_risk_review_are_written_later() {
    let lane = Gated::on("lean8", "code");
    lane.diff(HEAD, 5, true);
    let id = lane
        .run("high_risk_review", HEAD, json!({"complete": true}))
        .event_id;
    let ruling = |key: &str| json!({"key": format!("{id}/{key}"), "verdict": "fixed", "why": "w"});
    let rulings = json!([ruling("correctness-blocker"), ruling("correctness-risk")]);
    let recheck = json!({"complete": true, "rechecked_from": id, "verifier": {"rulings": rulings}});
    let mut input = lane.amend();
    input.check = "high_risk_review".into();
    input.fields = recheck.as_object().cloned().unwrap();
    lane.ledger.check_run(&lane.owner, &input).unwrap().unwrap();
    let blocks = || lane.ledger.blocking_findings(1).unwrap().len();
    assert_eq!(blocks(), 2);
    for _ in 0..2 {
        chaperone_core::review::replay_high_risk(&lane.ledger, &lane.owner, 1)
            .unwrap()
            .unwrap();
        assert_eq!(blocks(), 0);
    }
}

/// Captures, or a reason for none, count on the commit they are of and where a diff carries them.
#[test]
fn ready_needs_captures_of_a_ui_change() {
    let lane = Gated::on("lean9", "code");
    let due = |head: &str, from: Value| {
        let fields = json!({"code_lines": 5, "changes_code": true, "uncounted_files": 0,
            "ui_files": 1, "captures_carried_from": from});
        lane.run("diff", head, fields);
        let facts = lane.ledger.project(1, Some(head)).unwrap();
        facts.get("captures.due").clone()
    };
    let captured = |shows: &str| {
        let none = json!({"at": shows, "shows": shows, "commit": null, "branch": null, "files": [],
            "reason": "nothing to see"});
        let captures = serde_json::from_value(none).unwrap();
        let stored = lane.ledger.work_captures(&lane.lane, 1, &captures, false);
        stored.unwrap().unwrap();
    };
    assert_eq!(due(HEAD, Value::Null), Fact::Bool(true));
    captured(HEAD);
    let card = Card::of(&lane.ledger, 1, Some(&HEAD[..7])).unwrap();
    assert!(!card.captures.unwrap().out_of_date);
    assert_eq!(due(HEAD, Value::Null), Fact::Bool(false));
    assert_eq!(due(OTHER, Value::Null), Fact::Bool(true));
    assert_eq!(due(THIRD, json!(HEAD)), Fact::Bool(false));
    let card = Card::of(&lane.ledger, 1, Some(&THIRD[..7])).unwrap();
    assert!(!card.captures.unwrap().out_of_date);
    let gates = pipeline::by_id("lean9").unwrap();
    let on = |head| lane.ledger.project(1, Some(head)).unwrap();
    assert_eq!(gates.holds("captures_or_no_ui", &on(OTHER)), Some(false));
    assert_eq!(gates.holds("captures_or_no_ui", &on(THIRD)), Some(true));
}
