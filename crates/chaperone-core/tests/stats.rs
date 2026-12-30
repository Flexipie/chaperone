//! `stats`: R11's lane and cohort numbers folded from the log, on a temp
//! ledger. A number nothing records yet is null and named in `missing`.

mod common;

use std::time::Duration;

use chaperone_core::checks::{AttentionInput, CheckInput, FindingMove, MergedInput, SIZE_WAIVER};
use chaperone_core::ledger::{EventKind, Findings, Ledger, Mutation, Payload, Refusal};
use chaperone_core::stats::{Cohort, RECENT_LANES};
use chaperone_core::work::{ClaimInput, CreateInput, HandoffInput, UpdateInput};
use common::{AT, actor, committed};
use serde_json::{Value, json};

const HEAD: &str = "abc1234def";

/// A claimed lane on repo `o/r`, branch `b`, holding PR `o/r#<id>`.
fn lane(ledger: &Ledger) -> i64 {
    let a = actor("1");
    let input = CreateInput {
        title: "t".into(),
        repo: Some("o/r".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let id = ledger
        .work_create(&a, &input, None, false)
        .unwrap()
        .unwrap()
        .id;
    let claim = ClaimInput {
        branch: Some("b".into()),
        ..ClaimInput::default()
    };
    let item = ledger
        .work_claim(&a, id, &claim, None, false)
        .unwrap()
        .unwrap();
    let update = UpdateInput {
        pr_ref: Some(format!("o/r#{id}")),
        ..UpdateInput::default()
    };
    ledger
        .work_update(&a, id, &update, Some(&item.updated_at), None, false)
        .unwrap()
        .unwrap();
    id
}

/// A session's check on a v19 lane, as it was recorded then: a stamped lane
/// refuses it now, so the lane has no stamp while it is written.
fn check(
    (path, ledger): (&std::path::Path, &Ledger),
    work: i64,
    check: &str,
    decision: Option<&str>,
    findings: Option<u64>,
) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute("UPDATE lanes SET pipeline_id = NULL WHERE id = ?1", [work])
        .unwrap();
    let input = CheckInput {
        work,
        check: check.into(),
        head: HEAD[..7].into(),
        outcome: "ran".into(),
        decision: decision.map(Into::into),
        findings,
        ..CheckInput::default()
    };
    ledger
        .check_record(&actor("check"), &input)
        .unwrap()
        .unwrap();
    common::restamp(path, work, "v19", Some("retired"));
}

fn merged(ledger: &Ledger, work: i64, merged_at: &str) {
    let input = MergedInput {
        work,
        pr: format!("o/r#{work}"),
        merge_sha: "fedcba9".into(),
        head: HEAD.into(),
        merged_at: merged_at.into(),
        patch_id: None,
    };
    ledger.work_merged(&actor("9"), &input).unwrap().unwrap();
}

fn usage(ledger: &Ledger, work: i64, id: &str, source: &str, input_total: i64, extra: Value) {
    let mut rest = json!({
        "message_id": id, "input_total": input_total, "cache_read": input_total - 10,
        "cache_write": 5, "output_total": 3, "uncached_input": 5, "output": 3,
        "session_id": format!("s-{source}"),
    })
    .as_object()
    .unwrap()
    .clone();
    rest.extend(extra.as_object().unwrap().clone());
    let payload = Payload {
        source: Some(source.into()),
        rest,
        ..Payload::default()
    };
    let event = Mutation::Event {
        kind: EventKind::UsageReported,
        lane_id: Some(work),
        spec_id: None,
        payload,
    };
    let key = format!("usage:{work}:{id}");
    committed(ledger.apply(&actor("1"), Some(&key), AT, event).unwrap());
}

/// Daisy's view of local review `job` with one verified finding `title`.
fn review(ledger: &Ledger, work: i64, job: i64, score: i64, head: &str, title: &str) {
    let view = json!({
        "job_id": job, "source": "local", "status": "reviewed", "phase": "done", "done": true,
        "repo": "o/r", "branch": "b", "head_sha": head, "score": score, "verdict": "safe",
        "findings": [{
            "id": "f1", "severity": "risk", "title": title, "body": "b",
            "path": "a.rs", "line": 1, "verified": true, "lenses": [], "body_truncated": false,
        }],
    });
    ledger
        .review_record(&actor("1"), work, job, &view)
        .unwrap()
        .unwrap();
}

fn stats(ledger: &Ledger, cohort: Cohort) -> Value {
    ledger.stats(&cohort, false).unwrap().unwrap()
}

#[test]
fn a_lane_folds_from_its_events() {
    let (_dir, path, ledger) = common::ledger();
    let id = lane(&ledger);
    common::restamp(&path, id, "v19", Some("retired"));
    usage(&ledger, id, "m1", "parent", 100, json!({}));
    usage(&ledger, id, "m2", "parent", 300, json!({}));
    usage(
        &ledger,
        id,
        "m3",
        "subagent",
        900,
        json!({"agent_id": "a1"}),
    );
    usage(&ledger, id, "m4", "subagent", 50, json!({"agent_id": "a2"}));
    // A Codex lens row recorded before #217: its uncached_input holds the
    // cache, so fresh input is the total less the cache read.
    let codex = json!({"lens": "codex", "session_id": "t1", "uncached_input": 50,
        "input_includes_cache": true, "cache_write": null});
    usage(&ledger, id, "r1", "harness", 50, codex);
    usage(
        &ledger,
        id,
        "r2",
        "harness",
        20,
        json!({"lens": "verdict", "session_id": "v1"}),
    );
    check((&path, &ledger), id, "plan_check", None, Some(2));
    let gate = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(id),
        spec_id: None,
        payload: Payload {
            check: Some("quality_gate".into()),
            head_sha: Some(HEAD[..7].into()),
            outcome: Some("ran".into()),
            findings: Some(Findings::Count(0)),
            ..Payload::default()
        },
    };
    let at = ledger.now().unwrap();
    committed(ledger.apply(&actor("check"), None, &at, gate).unwrap());
    check((&path, &ledger), id, "merge_verdict", Some("yes"), None);
    let waived = ledger.limit_waive(
        &actor("owner"),
        id,
        HEAD,
        SIZE_WAIVER,
        Some(500),
        "one piece",
    );
    waived.unwrap().unwrap();
    // The lane's own size reason raises nothing: the owner's waiver stands.
    let reason = ledger.limit_waive(&actor("1"), id, HEAD, SIZE_WAIVER, None, "whole");
    reason.unwrap().unwrap();
    for (kind, round) in [
        ("nudged", None),
        ("sent_back", Some(1)),
        ("sent_back", Some(2)),
    ] {
        let input = AttentionInput {
            work: id,
            kind: kind.into(),
            by: "orchestrator".into(),
            round,
            idempotency_key: Some(format!("{kind}{round:?}")),
            ..AttentionInput::default()
        };
        ledger
            .attention_record(&actor("o"), &input)
            .unwrap()
            .unwrap();
    }
    // Recorded out of order: job 8 (score 6) first, then job 7 (score 8).
    // In daisy's job order the score fell, so one flat round.
    review(&ledger, id, 8, 6, HEAD, "Same Bug");
    let handoff = HandoffInput {
        summary: "s".into(),
        next_action: Some("needs you: look".into()),
        ..HandoffInput::default()
    };
    ledger
        .work_handoff(&actor("1"), id, &handoff, None, None, false)
        .unwrap()
        .unwrap();
    std::thread::sleep(Duration::from_millis(5));
    review(&ledger, id, 7, 8, "1111111", " same bug");
    merged(&ledger, id, "2099-01-01T00:00:00.000Z");

    let out = stats(&ledger, Cohort::Work(vec![id, id]));
    let lane = &out["lanes"][0];
    assert_eq!(
        out["lanes"].as_array().unwrap().len(),
        1,
        "a repeated id counts once"
    );
    assert_eq!(lane["merged"], true);
    assert!(lane["claim_to_merge_h"].as_f64().unwrap() > 0.0);
    let spent = |fresh: i64, write: Value, read: i64, output: i64, sessions: i64| {
        json!({"uncached_input": fresh, "cache_write": write, "cache_read": read,
            "output": output, "sessions": sessions})
    };
    let want = json!({
        "total": spent(35, json!(25), 1360, 18, 5),
        "steps": {
            "parent": spent(10, json!(10), 380, 6, 1),
            "subagent": spent(10, json!(10), 930, 6, 2),
            "codex": spent(10, Value::Null, 40, 3, 1),
            "verdict": spent(5, json!(5), 10, 3, 1),
        },
        "by_account": {"unknown": spent(35, json!(25), 1360, 18, 5)},
        "by_cli": {"unknown": spent(35, json!(25), 1360, 18, 5)},
    });
    assert_eq!(lane["tokens"], want);
    // The subagent's 900 does not raise the parent peak.
    assert_eq!(lane["peak_context"], 300);
    assert_eq!(lane["attention"], json!({"nudged": 1, "sent_back": 2}));
    assert_eq!(lane["send_back_rounds"], 2);
    assert_eq!(lane["plan_check"]["findings"], 2);
    assert_eq!(lane["quality_gate"]["outcome"], "ran");
    assert_eq!(lane["size_waiver"], json!({"lines": 500, "head_sha": HEAD}));
    // The owner's overturn drops the raise (#340).
    let overturn = ledger.size_overturn(&actor("owner"), id, HEAD, "split");
    overturn.unwrap().unwrap();
    let after = stats(&ledger, Cohort::Work(vec![id]));
    assert_eq!(after["lanes"][0]["size_waiver"], Value::Null);
    // The verdict's 7-digit sha is a prefix of the merged head.
    assert_eq!(lane["verdict_on_head"], true);
    assert_eq!(lane["head_reviewed"], true);
    assert_eq!(lane["flat_rounds"], 1);
    assert_eq!(lane["reraised_findings"], 1);
    // One finding (same key in both jobs), counted once; its latest record
    // in job order is job 8's, recorded before the handoff.
    assert_eq!(lane["verified_findings"], 1);
    assert_eq!(lane["verified_findings_after_handoff"], 0);

    let cohort = &out["cohort"];
    assert_eq!(cohort["lanes"], 1);
    assert_eq!(cohort["too_few_lanes"], true);
    assert_eq!(cohort["tokens"], want);
    assert_eq!(cohort["peak_context_median"], 300.0);
    assert_eq!(cohort["context_tokens_per_merged_pr_median"], 400.0);
    assert_eq!(cohort["lanes_plan_checked"], 1);
    assert_eq!(cohort["lanes_quality_gated"], 1);
    assert_eq!(cohort["lanes_size_waived"], 1);
    assert_eq!(cohort["lanes_verdict_on_head"], 1);
    assert_eq!(cohort["lanes_head_reviewed"], 1);
    assert_eq!(cohort["attention"]["sent_back"], 2);
    assert_eq!(cohort["attention"]["revived"], 0);
    let missing: Vec<&String> = cohort["missing"].as_object().unwrap().keys().collect();
    // Merged in 2099: too young for its escapes and reverts to be known.
    assert_eq!(
        missing,
        ["escapes", "lanes_with_commits_after_handoff", "reverts"]
    );
    assert_eq!(cohort["lanes_reviewed"], 1);
}

#[test]
fn without_reviews_review_numbers_are_null_and_named() {
    let (_dir, path, ledger) = common::ledger();
    let id = lane(&ledger);
    check((&path, &ledger), id, "merge_verdict", Some("no"), None);
    merged(&ledger, id, "2026-11-06T10:00:00.000Z");
    let out = stats(&ledger, Cohort::MergedSince("2026-11-06".into()));
    let lane = &out["lanes"][0];
    // A NO is the latest verdict on the merged head.
    assert_eq!(lane["verdict_on_head"], false);
    assert_eq!(lane["merge_verdict"]["decision"], "no");
    // No usage: unknown, never zero.
    assert_eq!(lane["tokens"], Value::Null);
    assert_eq!(out["cohort"]["lanes_with_usage"], 0);
    assert_eq!(out["cohort"]["lanes_peak_over_500k"], Value::Null);
    assert_eq!(
        out["cohort"]["missing"]["lanes_peak_over_500k"],
        "usage.reported"
    );
    assert_eq!(out["cohort"]["peak_context_median"], Value::Null);
    assert_eq!(lane["head_reviewed"], Value::Null);
    for field in [
        "lanes_head_reviewed",
        "flat_rounds",
        "verified_findings_after_handoff",
    ] {
        assert_eq!(out["cohort"][field], Value::Null, "{field}");
        assert_eq!(
            out["cohort"]["missing"][field],
            "check.finished review, local_review or pr_review"
        );
    }
    assert_eq!(out["cohort"]["flat_rounds"], Value::Null);
}

#[test]
fn the_cohort_filter() {
    let (_dir, _path, ledger) = common::ledger();
    let early = lane(&ledger);
    let late = lane(&ledger);
    let open = lane(&ledger);
    merged(&ledger, early, "2026-11-05T23:59:59.999Z");
    merged(&ledger, late, "2026-11-06T00:00:00.000Z");
    let ids = |v: Value| -> Vec<i64> {
        v["lanes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].as_i64().unwrap())
            .collect()
    };
    let since = |s: &str| ledger.stats(&Cohort::MergedSince(s.into()), false).unwrap();
    assert_eq!(ids(since("2026-11-06").unwrap()), [late]);
    assert_eq!(
        ids(since("2026-11-05T12:00:00.000Z").unwrap()),
        [early, late]
    );
    let none = since("2027-01-01").unwrap();
    assert_eq!(none["cohort"]["lanes"], 0);
    assert_eq!(none["cohort"]["claim_to_merge_h_median"], Value::Null);
    for bad in [
        "2026-11-6",
        "2026-11-06 10:00",
        "2026-11-06T10:00:00Z",
        "2026-13-01",
    ] {
        assert!(matches!(since(bad), Err(Refusal::InvalidInput(_))), "{bad}");
    }
    let only_open = stats(&ledger, Cohort::Work(vec![open]));
    // A PR still open has a head nobody can check: null, not true.
    assert_eq!(only_open["lanes"][0]["verdict_on_head"], Value::Null);
    assert_eq!(only_open["lanes"][0]["merge_verdict"], Value::Null);
    assert_eq!(ids(only_open), [open]);
    assert!(matches!(
        ledger.stats(&Cohort::Work(vec![open, 99]), false).unwrap(),
        Err(Refusal::NotFound { id: 99, .. })
    ));
}

/// A v20 lane read from the harness's events: complete reviews count, an
/// incomplete one does not, a finding refuted by the owner is not
/// verified, and "after handoff" is after the harness's YES verdict, not
/// the planning handoff, though this binary no longer carries v20. A
/// finding the verifier ruled the same as an earlier one is a re-raise,
/// and an owner's waivers (a finding's, the plan check's) are attention.
#[test]
fn a_v20_lane_reads_the_harness_review() {
    let (_dir, path, ledger) = common::ledger();
    let lane = actor("1");
    let input = CreateInput {
        title: "t".into(),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let id = ledger
        .work_create(&lane, &input, None, false)
        .unwrap()
        .unwrap()
        .id;
    ledger
        .work_claim(&lane, id, &ClaimInput::default(), None, false)
        .unwrap()
        .unwrap();
    let handoff = HandoffInput {
        summary: "planning".into(),
        ..HandoffInput::default()
    };
    ledger
        .work_handoff(&lane, id, &handoff, None, None, false)
        .unwrap()
        .unwrap();
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    // The log as v20's binary left it: today's rules refuse some of its moves.
    let db = rusqlite::Connection::open(&path).unwrap();
    let apply = |who: &str, kind: EventKind, payload: Value| {
        std::thread::sleep(Duration::from_millis(2));
        let by = actor(who);
        db.execute(
            "INSERT INTO events (lane_id, kind, actor_agent, actor_session, payload_json, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                id,
                kind.as_str(),
                by.agent,
                by.session,
                payload.to_string(),
                ledger.now().unwrap()
            ],
        )
        .unwrap();
        db.last_insert_rowid()
    };
    let review = |head: &str, complete: bool, keys: &[&str]| {
        let mut findings: Vec<Value> = keys
            .iter()
            .map(|k| json!({"finding_key": k, "severity": "risk", "title": format!("T {k}"), "body": "b"}))
            .collect();
        if head == HEAD {
            findings.push(
                json!({"finding_key": "k3", "severity": "question", "title": "T k3",
                "body": "b", "raised_as": "risk", "same_as": "1/k2"}),
            );
        }
        apply(
            "h",
            EventKind::CheckFinished,
            json!({"check": "review", "outcome": "ran",
            "head_sha": head, "producer": harness, "complete": complete, "findings": findings}),
        )
    };
    let mv = |who: &str, check: i64, key: &str, to: &str| {
        let mut p =
            json!({"check_event_id": check, "finding_key": key, "status": to, "reason": "r"});
        if who == "h" {
            p["producer"] = harness.clone();
        }
        if to == "waived" {
            p["waiver"] = json!({"kind": "disproved", "ref": "t.rs:1"});
        }
        apply(who, EventKind::FindingUpdated, p);
    };
    let first = review("1111111", true, &["k1", "k2"]);
    mv("h", first, "k1", "verified");
    mv("h", first, "k2", "verified");
    mv("1", first, "k2", "disputed");
    mv("owner", first, "k2", "refuted");
    let incomplete = review("2222222", false, &["k1"]);
    mv("h", incomplete, "k1", "verified");
    let last = review(HEAD, true, &["k1"]);
    mv("h", last, "k1", "verified");
    mv("owner", last, "k1", "waived");
    apply(
        "owner",
        EventKind::CheckFinished,
        json!({"check": "plan_check", "outcome": "skipped", "head_sha": HEAD,
            "producer": {"kind": "session"}, "reason": "waived", "note": "coded first"}),
    );
    apply(
        "h",
        EventKind::CheckFinished,
        json!({"check": "merge_verdict", "outcome": "ran",
        "head_sha": HEAD, "producer": harness, "decision": "yes"}),
    );
    // Plan A (one finding), B (none), then A carried: the lane's plan
    // check reads A's findings, not the carry's none.
    let plan = |found: Value, from: Option<i64>| {
        let mut p = json!({"check": "plan_check", "outcome": "ran", "head_sha": HEAD,
            "producer": harness, "findings": found});
        if let Some(from) = from {
            p.as_object_mut().unwrap().remove("findings");
            p["carried_from"] = json!(from);
        }
        apply("h", EventKind::CheckFinished, p)
    };
    let a = plan(
        json!([{"finding_key": "p1", "severity": "risk", "title": "t", "body": "b"}]),
        None,
    );
    plan(json!([]), None);
    plan(Value::Null, Some(a));
    ledger.rebuild().unwrap();
    common::restamp(&path, id, "v20", Some("older"));

    let out = stats(&ledger, Cohort::Work(vec![id]));
    let l = &out["lanes"][0];
    assert_eq!(l["plan_check"]["findings"][0]["finding_key"], "p1");
    // k1 is the one verified finding (k2 was refuted), raised on two
    // complete reviews on two commits: one re-raise, one flat round. k3,
    // ruled the same as k2, is another re-raise.
    assert_eq!(l["verified_findings"], 1);
    assert_eq!(l["reraised_findings"], 2);
    assert_eq!(l["attention"], json!({"waived": 2}));
    assert_eq!(l["flat_rounds"], 1);
    // Its latest record is before the YES verdict, the ready point.
    assert_eq!(l["verified_findings_after_handoff"], 0);
    assert_eq!(
        l["sources"],
        json!({"reviews": ["review"], "ready_point": "verdict"})
    );
    let cohort = &out["cohort"];
    assert_eq!(cohort["lanes_reviewed"], 1);
    assert_eq!(cohort["sources"]["ready_point"], json!({"verdict": 1}));
    assert!(cohort["missing"].get("verified_findings").is_none());
}

/// Waivers counted by kind, per lane and for the cohort; an `accepted`
/// one with no ref is listed for the owner, one with a ref is not.
#[test]
fn waivers_by_kind() {
    let (_dir, path, ledger) = common::ledger();
    let work = lane(&ledger);
    let finding = |id: &str| {
        json!({"id": id, "severity": "risk", "title": id, "body": "b", "path": "a.rs",
               "line": 1, "verified": true, "lenses": [], "body_truncated": false})
    };
    let findings = ["f1", "f2", "f3", "f4"].map(finding);
    let view = json!({
        "job_id": 1, "source": "local", "status": "reviewed", "phase": "done", "done": true,
        "repo": "o/r", "branch": "b", "head_sha": HEAD, "score": 1, "verdict": "safe",
        "findings": findings,
    });
    ledger
        .review_record(&actor("1"), work, 1, &view)
        .unwrap()
        .unwrap();
    let sql = "SELECT max(id) FROM events WHERE kind = 'check.finished'";
    let event = common::count(&common::read_only(&path), sql);
    for (key, kind, reference) in [
        ("f1", "disproved", Some("a.rs:1")),
        ("f2", "scope", Some("#243")),
        ("f3", "accepted", None),
        ("f4", "accepted", Some("#250")),
    ] {
        let input = FindingMove {
            check_event_id: event,
            finding_key: key.into(),
            status: "waived".into(),
            reason: Some("r".into()),
            waiver_kind: Some(kind.into()),
            waiver_ref: reference.map(Into::into),
            ..FindingMove::default()
        };
        let who = if kind == "disproved" { "8" } else { "fresh" };
        ledger
            .finding_update(&actor(who), &input, false)
            .unwrap()
            .unwrap();
    }
    // A waiver written before waivers had kinds counts as `none`.
    let sql = "UPDATE events SET payload_json = json_remove(payload_json, '$.waiver')
               WHERE kind = 'finding.updated' AND json_extract(payload_json, '$.finding_key') = 'f1'";
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(sql, []).unwrap();
    let got = stats(&ledger, Cohort::Work(vec![work]));
    let counts = json!({"accepted": 2, "none": 1, "scope": 1});
    let listed = format!("{event}/f3");
    assert_eq!(got["lanes"][0]["waivers"], counts);
    assert_eq!(got["lanes"][0]["accepted_without_ref"], json!([listed]));
    assert_eq!(got["cohort"]["waivers"], counts);
    assert_eq!(
        got["cohort"]["accepted_without_ref"],
        json!([{"work_id": work, "finding": listed}])
    );
}

/// Each harness review finding of a merged lane counts once by lens and
/// outcome, a lane's label as its outcome: a `same_as` repeat, an older
/// copy of a key raised again and an unmerged lane's do not count.
#[test]
fn finding_outcomes_by_lens() {
    let (_dir, path, ledger) = common::ledger();
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    let apply = |who: &str, work: i64, kind, payload: Value| {
        let event = Mutation::Event {
            kind,
            lane_id: Some(work),
            spec_id: None,
            payload: serde_json::from_value(payload).unwrap(),
        };
        committed(
            ledger
                .apply(&actor(who), None, &ledger.now().unwrap(), event)
                .unwrap(),
        )
        .id
    };
    let harness_review = |work: i64, findings: Value| {
        apply(
            "h",
            work,
            EventKind::CheckFinished,
            json!({"check": "review", "outcome": "ran", "head_sha": HEAD,
                   "producer": harness, "complete": true, "findings": findings}),
        )
    };
    let f = |key: &str, lens: &str, severity: &str| json!({"finding_key": key, "lens": lens, "severity": severity, "title": key, "body": "b"});
    let mv = |who: &str, work: i64, event: i64, key: &str, status: &str, waiver: Option<Value>| {
        let mut p = json!({"check_event_id": event, "finding_key": key, "status": status,
                           "reason": "r", "head_sha": HEAD});
        if let Some(w) = waiver {
            p["waiver"] = w;
        }
        apply(who, work, EventKind::FindingUpdated, p);
    };
    let mut unproven = f("unp", "correctness", "question");
    unproven["unproven"] = json!("no run, no cited line");
    let mut answered = f("unp2", "correctness", "question");
    answered["unproven"] = json!("no proof");
    let work = lane(&ledger);
    let first = harness_review(
        work,
        json!([
            f("fix", "correctness", "risk"),
            f("ref", "correctness", "blocker"),
            f("acc", "codex", "risk"),
            f("old", "codex", "risk"),
            f("nit", "codex", "nit"),
            f("open", "codex", "blocker"),
            f("ask", "codex", "question"),
            f("wfix", "intent", "risk"),
            f("wdis", "intent", "risk"),
            unproven,
            answered,
        ]),
    );
    mv("owner", work, first, "fix", "fixed", None);
    mv("owner", work, first, "ref", "refuted", None);
    mv(
        "fresh",
        work,
        first,
        "acc",
        "waived",
        Some(json!({"kind": "accepted", "ref": "r"})),
    );
    mv(
        "owner",
        work,
        first,
        "old",
        "waived",
        Some(json!({"kind": "fixed", "ref": "r"})),
    );
    // A waiver written before waivers had kinds.
    let sql = "UPDATE events SET payload_json = json_remove(payload_json, '$.waiver')
               WHERE json_extract(payload_json, '$.finding_key') = 'old'";
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(sql, []).unwrap();
    mv("1", work, first, "ask", "answered", None);
    mv(
        "owner",
        work,
        first,
        "wfix",
        "waived",
        Some(json!({"kind": "fixed", "ref": "r"})),
    );
    mv(
        "owner",
        work,
        first,
        "wdis",
        "waived",
        Some(json!({"kind": "disproved", "ref": "r"})),
    );
    // A daisy review's finding has no lens and is not counted.
    review(&ledger, work, 1, 1, HEAD, "daisy");
    mv("1", work, first, "unp2", "answered", None);
    let mut same = f("same", "codex", "question");
    same["same_as"] = json!(format!("{first}/fix"));
    // Round two raises the nit again: its newest copy counts, as labelled.
    let second = harness_review(
        work,
        json!([
            same,
            f("nit", "codex", "nit"),
            f("tst", "codex", "improvement")
        ]),
    );
    let input = FindingMove {
        check_event_id: second,
        finding_key: "nit".into(),
        reason: Some("kept on purpose".into()),
        ..FindingMove::default()
    };
    let label = ledger.finding_label(&actor("1"), &input, "intentional", false);
    label.unwrap().unwrap();
    // One the lane fixed in a commit of its own counts fixed (#418).
    let input = FindingMove {
        finding_key: "tst".into(),
        head_sha: Some(HEAD.into()),
        ..input
    };
    let label = ledger.finding_label(&actor("1"), &input, "fixed", false);
    label.unwrap().unwrap();
    // Daisy's PR reviews (#349): the newest by job counts, by its labels.
    for (job, keys) in [(3, vec!["p1", "p2"]), (2, vec!["old"])] {
        let found: Vec<_> = keys
            .iter()
            .map(|id| json!({"id": id, "severity": "risk", "title": "t"}))
            .collect();
        let view = json!({"job_id": job, "source": "pr", "status": "reviewed", "done": true,
            "repo": "o/r", "pr_ref": "o/r#1", "head_sha": HEAD, "score": 9, "findings": found});
        let recorded = ledger.review_record(&actor("1"), work, job, &view).unwrap();
        recorded.unwrap();
    }
    let daisy = ledger.lane_findings(work).unwrap();
    let daisy = daisy.iter().find(|f| f.check == "pr_review").unwrap();
    let input = FindingMove {
        check_event_id: daisy.check_event_id,
        finding_key: "p1".into(),
        reason: Some("in the next commit".into()),
        ..FindingMove::default()
    };
    let label = ledger.finding_label(&actor("1"), &input, "fixed", false);
    label.unwrap().unwrap();
    merged(&ledger, work, "2026-11-10T00:00:00.000Z");
    let open = lane(&ledger);
    harness_review(open, json!([f("x", "codex", "nit")]));

    let got = stats(&ledger, Cohort::Work(vec![work, open]));
    assert_eq!(
        got["cohort"]["finding_outcomes"],
        json!({
            "codex": {"fixed": 1, "wrong": 0, "intentional": 2, "did_not_matter": 0, "unlabelled": 3},
            "correctness": {"fixed": 1, "wrong": 1, "intentional": 0, "did_not_matter": 1, "unlabelled": 1},
            "daisy": {"fixed": 1, "wrong": 0, "intentional": 0, "did_not_matter": 0, "unlabelled": 1},
            "intent": {"fixed": 1, "wrong": 1, "intentional": 0, "did_not_matter": 0, "unlabelled": 0},
        })
    );
}

/// A lane whose harness review was past the cap counts as over it, and as
/// one with a cut finding when the design and tests lens raised a `cut:`
/// there; a `cut:` title from another lens, or under the cap, is none.
#[test]
fn over_cap_lanes_and_their_cut_findings() {
    let (_dir, _path, ledger) = common::ledger();
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    let review = |work: i64, over: bool, findings: Value| {
        let mut p = json!({"check": "review", "outcome": "ran", "head_sha": HEAD,
            "producer": harness, "complete": true, "findings": findings});
        if over {
            p["over_cap"] = json!({"code_lines": 500, "cap": 400});
        }
        let event = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(work),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        };
        committed(
            ledger
                .apply(&actor("h"), None, &ledger.now().unwrap(), event)
                .unwrap(),
        );
    };
    let f = |lens: &str, title: &str| {
        json!({"finding_key": format!("{lens}-{title}"), "lens": lens, "severity": "risk",
            "title": title, "body": "b"})
    };
    let (cut, stood, under) = (lane(&ledger), lane(&ledger), lane(&ledger));
    review(
        cut,
        true,
        json!([f("design_tests", "cut: the helper"), f("correctness", "x")]),
    );
    review(
        stood,
        true,
        json!([f("correctness", "cut: not a size finding")]),
    );
    review(
        under,
        false,
        json!([f("design_tests", "cut: under the cap")]),
    );
    let out = stats(&ledger, Cohort::Work(vec![cut, stood, under]));
    let lanes = out["lanes"].as_array().unwrap().iter();
    let lanes: Vec<_> = lanes
        .map(|l| (&l["over_cap"], &l["cut_findings"]))
        .collect();
    assert_eq!(
        lanes,
        [
            (&json!(true), &json!(1)),
            (&json!(true), &json!(0)),
            (&json!(false), &json!(0))
        ]
    );
    assert_eq!(out["cohort"]["lanes_over_cap"], 2);
    assert_eq!(out["cohort"]["lanes_with_cut_finding"], 1);
}

#[test]
fn unreliable_tests_are_counted_by_name() {
    let (_dir, _path, ledger) = common::ledger();
    let ran = |work: i64, names: Value| {
        let p = json!({"check": "tests", "result": "pass", "unreliable": names});
        harness_check(&ledger, work, p);
    };
    let (a, b, none) = (lane(&ledger), lane(&ledger), lane(&ledger));
    ran(a, json!(["x", "y"]));
    ran(a, json!(["x"]));
    ran(b, json!(["x"]));
    ran(none, json!([]));
    let out = stats(&ledger, Cohort::Work(vec![a, b, none]));
    let lanes = out["lanes"].as_array().unwrap().iter();
    let lanes: Vec<_> = lanes.map(|l| l["unreliable_tests"].clone()).collect();
    assert_eq!(lanes, [json!({"x": 2, "y": 1}), json!({"x": 1}), json!({})]);
    let all = &out["cohort"]["unreliable_tests"];
    assert_eq!(all, &json!({"x": 3, "y": 1}));
}

/// A lane's rechecks of a merge of its base count apart (#365): not a carry
/// of one, nor one that did not complete.
#[test]
fn base_merge_rounds() {
    let (_dir, _path, ledger) = common::ledger();
    let review = |work: i64, more: Value| {
        let mut p = json!({"check": "review", "outcome": "ran", "head_sha": HEAD,
            "producer": {"kind": "harness", "bin": "chaperone", "version": "0"},
            "complete": true, "findings": []});
        let fields = more.as_object().unwrap().clone();
        p.as_object_mut().unwrap().extend(fields);
        let event = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(work),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        };
        let now = ledger.now().unwrap();
        committed(ledger.apply(&actor("h"), None, &now, event).unwrap()).id
    };
    let (merged, plain) = (lane(&ledger), lane(&ledger));
    let first = review(merged, json!({"base_merge": true}));
    review(merged, json!({"base_merge": true, "carried_from": first}));
    review(merged, json!({"base_merge": true, "complete": false}));
    review(merged, json!({"base_merge": true}));
    review(plain, json!({}));
    let out = stats(&ledger, Cohort::Work(vec![merged, plain]));
    let of = |i: usize| out["lanes"][i]["base_merge_rounds"].clone();
    assert_eq!((of(0), of(1)), (json!(2), json!(0)));
    let cohort = &out["cohort"];
    assert_eq!(cohort["base_merge_rounds"], 2);
    assert_eq!(cohort["lanes_with_base_merge_round"], 1);
}

#[test]
fn verify_rounds_and_tokens_by_pipeline() {
    let (_dir, path, ledger) = common::ledger();
    let tidy = |work: i64, head: &str| {
        let p = json!({"check": "tidy", "outcome": "ran", "head_sha": head,
            "producer": {"kind": "harness", "bin": "chaperone", "version": "0"}, "open": []});
        let event = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(work),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        };
        let now = ledger.now().unwrap();
        committed(ledger.apply(&actor("h"), None, &now, event).unwrap());
    };
    let lanes = [lane(&ledger), lane(&ledger), lane(&ledger)];
    for (work, heads) in [(lanes[0], &["a", "a", "b", "c"][..]), (lanes[1], &["a"])] {
        for head in heads {
            tidy(work, &head.repeat(40));
        }
        usage(
            &ledger,
            work,
            &format!("m{work}"),
            "harness",
            100,
            json!({}),
        );
    }
    for (work, id) in lanes.iter().zip(["lean6", "lean7", "lean7"]) {
        common::restamp(&path, *work, id, None);
    }
    let out = stats(&ledger, Cohort::Work(lanes.to_vec()));
    let of = |i: usize| out["lanes"][i]["verify_rounds"].clone();
    assert_eq!([of(0), of(1), of(2)], [json!(3), json!(1), Value::Null]);
    let by = &out["cohort"]["pipelines"];
    assert_eq!(by["lean6"]["verify_rounds_median"], 3.0);
    let lean7 = &by["lean7"];
    let read = (&lean7["lanes"], &lean7["verify_rounds_median"]);
    assert_eq!(read, (&json!(2), &json!(1.0)));
    assert_eq!(lean7["tokens_median"]["output"], 3.0);
}

#[test]
fn a_lane_without_the_tidy_passes_has_its_rounds_from_its_diffs() {
    let (_dir, path, ledger) = common::ledger();
    let lanes = [lane(&ledger), lane(&ledger), lane(&ledger)];
    for work in &lanes[..2] {
        for head in ["a", "a", "b"] {
            let p = json!({"check": "diff", "outcome": "ran", "head_sha": head.repeat(40),
                "producer": {"kind": "harness", "bin": "chaperone", "version": "0"},
                "code_lines": 5});
            let event = Mutation::Event {
                kind: EventKind::CheckFinished,
                lane_id: Some(*work),
                spec_id: None,
                payload: serde_json::from_value(p).unwrap(),
            };
            let now = ledger.now().unwrap();
            committed(ledger.apply(&actor("h"), None, &now, event).unwrap());
        }
    }
    for (work, id) in lanes.iter().zip(["lean9", "lean8", "lean9"]) {
        common::restamp(&path, *work, id, None);
    }
    let out = stats(&ledger, Cohort::Work(lanes.to_vec()));
    let of = |i: usize| out["lanes"][i]["verify_rounds"].clone();
    assert_eq!([of(0), of(1), of(2)], [json!(2), Value::Null, Value::Null]);
    let by = &out["cohort"]["pipelines"];
    assert_eq!(
        (&by["lean9"]["lanes"], &by["lean8"]["lanes"]),
        (&json!(2), &json!(1))
    );
}

/// A lane's estimate is held against its first harness diff: past
/// `OVER_ESTIMATE` times it counts as over; a later bigger diff, or a
/// lane diffed before it stated one, does not move the figure, and the
/// owner's plan waiver, which states none, keeps the one before it.
#[test]
fn estimate_against_the_first_diff() {
    let (_dir, _path, ledger) = common::ledger();
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    let finished = |work: i64, mut p: Value| {
        if p.get("outcome").is_none() {
            p["outcome"] = json!("ran");
        }
        p["head_sha"] = json!(HEAD);
        p["producer"] = harness.clone();
        let event = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(work),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        };
        committed(
            ledger
                .apply(&actor("h"), None, &ledger.now().unwrap(), event)
                .unwrap(),
        );
    };
    let planned = |work, estimate: Value| {
        let p = json!({"check": "plan_check", "estimate": estimate, "findings": []});
        finished(work, p);
    };
    let diffed = |work, n: i64| finished(work, json!({"check": "diff", "code_lines": n}));
    let (over, under, none, late) = (lane(&ledger), lane(&ledger), lane(&ledger), lane(&ledger));
    let waived = lane(&ledger);
    planned(over, json!(100));
    diffed(over, 160);
    diffed(over, 900);
    planned(under, json!(300));
    diffed(under, 320);
    planned(none, Value::Null);
    diffed(none, 500);
    diffed(late, 500);
    planned(late, json!(100));
    diffed(late, 600);
    planned(waived, json!(200));
    let waiver = json!({"check": "plan_check", "outcome": "skipped", "reason": "waived"});
    finished(waived, waiver);
    diffed(waived, 210);

    let out = stats(&ledger, Cohort::Work(vec![over, under, none, late, waived]));
    let lanes = out["lanes"].as_array().unwrap().iter();
    let got: Vec<_> = lanes.map(|l| &l["size_estimate"]).collect();
    assert_eq!(
        got,
        [
            &json!({"estimate": 100, "measured": 160}),
            &json!({"estimate": 300, "measured": 320}),
            &Value::Null,
            &Value::Null,
            &json!({"estimate": 200, "measured": 210}),
        ]
    );
    assert_eq!(out["cohort"]["lanes_estimated"], 3);
    assert_eq!(out["cohort"]["lanes_over_estimate"], 1);
}

fn planned_lane(ledger: &Ledger, repo: &str, n: usize, plan: &str) -> i64 {
    let a = actor("1");
    let key = format!("o/r#{n}");
    let body = format!("## slice 1: t  ({key})\ndone when: x\n\n{plan}\n");
    let spec = ledger.spec_create(&a, &key, None, &body, None, false);
    let input = CreateInput {
        title: "t".into(),
        repo: Some(repo.into()),
        source: Some("github".into()),
        source_id: Some(key),
        spec: Some(spec.unwrap().unwrap().id.to_string()),
        lane_key: Some(format!("l{n}")),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let item = ledger.work_create(&a, &input, None, false).unwrap();
    let id = item.unwrap().id;
    let claim = ClaimInput {
        branch: Some("b".into()),
        ..ClaimInput::default()
    };
    let item = ledger.work_claim(&a, id, &claim, None, false).unwrap();
    let update = UpdateInput {
        pr_ref: Some(format!("o/r#{id}")),
        ..UpdateInput::default()
    };
    let version = item.unwrap().updated_at;
    ledger
        .work_update(&a, id, &update, Some(&version), None, false)
        .unwrap()
        .unwrap();
    id
}

fn harness_check(ledger: &Ledger, work: i64, mut p: Value) {
    p["outcome"] = json!("ran");
    p["head_sha"] = json!(HEAD);
    p["producer"] = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    let event = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(work),
        spec_id: None,
        payload: serde_json::from_value(p).unwrap(),
    };
    let at = ledger.now().unwrap();
    committed(ledger.apply(&actor("h"), None, &at, event).unwrap());
}

#[test]
fn planned_estimate_against_the_newest_diff() {
    let (_dir, _path, ledger) = common::ledger();
    let plan = |n, plan: &str| planned_lane(&ledger, "o/r", n, plan);
    let diffed = |work, n: i64| {
        harness_check(&ledger, work, json!({"check": "diff", "code_lines": n}));
    };
    let grew = plan(1, "Estimated added code lines: 200");
    diffed(grew, 300);
    diffed(grew, 500);
    let over = json!({"code_lines": 500, "cap": 400});
    let review = json!({"check": "review", "complete": true, "findings": [], "over_cap": over});
    harness_check(&ledger, grew, review);
    let later = "## slice 1: t  (o/r#1)\nEstimated added code lines: 500\n";
    ledger
        .spec_update(&actor("1"), "o/r#1", later, "hindsight", None, None, false)
        .unwrap()
        .unwrap();
    let small = plan(2, "Estimated added code lines: 100");
    diffed(small, 50);
    let docs = plan(3, "Estimated added code lines: 0");
    diffed(docs, 0);
    let unstated = plan(4, "size: about 200 added code lines");
    diffed(unstated, 210);
    let running = plan(5, "Estimated added code lines: 90");
    let no_spec = lane(&ledger);
    diffed(no_spec, 500);

    let ids = vec![grew, small, docs, unstated, running, no_spec];
    let out = stats(&ledger, Cohort::Work(ids));
    let lanes = out["lanes"].as_array().unwrap().iter();
    let got: Vec<_> = lanes.map(|l| l["planned_size"].clone()).collect();
    assert_eq!(
        got,
        [
            json!({"estimate": 200, "measured": 500}),
            json!({"estimate": 100, "measured": 50}),
            json!({"estimate": 0, "measured": 0}),
            Value::Null,
            json!({"estimate": 90, "measured": null}),
            Value::Null,
        ]
    );
    assert_eq!(
        out["cohort"]["planned_sizes"],
        json!({"lanes": 3, "over_cap": 1, "measured_per_estimate_median": 1.5})
    );
}

#[test]
fn recent_planned_sizes_are_the_repos_last_merged_lanes() {
    let (_dir, _path, ledger) = common::ledger();
    let merge = |repo: &str, n: usize| {
        let estimate = format!("Estimated added code lines: {n}");
        let id = planned_lane(&ledger, repo, n, &estimate);
        harness_check(&ledger, id, json!({"check": "diff", "code_lines": 7}));
        merged(&ledger, id, "2026-11-08T00:00:00.000Z");
    };
    merge("o/other", 100);
    planned_lane(&ledger, "o/r", 101, "Estimated added code lines: 101");
    assert_eq!(ledger.planned_sizes("o/r").unwrap(), []);
    for n in 1..=RECENT_LANES + 1 {
        merge("o/r", n);
    }
    let sizes = ledger.planned_sizes("O/R").unwrap();
    let estimates: Vec<i64> = sizes.iter().map(|s| s.0).collect();
    assert_eq!(estimates, (2..=RECENT_LANES as i64 + 1).collect::<Vec<_>>());
}

/// Ready to merge runs, per merged PR, from the first ready point while
/// the lane held it to its merge, so a ready point on the lane's first PR
/// does not start its second's wait. The questions open at merge are the
/// newest handoff's before it. A lane not merged has neither.
#[test]
fn ready_to_merge_and_questions_open_at_merge() {
    let (_dir, path, ledger) = common::ledger();
    let (id, open) = (lane(&ledger), lane(&ledger));
    let a = actor("1");
    // A ready handoff as the gate records it, written past the gates.
    let handoff = |ready: Option<bool>, questions: &[&str], at: &str| {
        let handoff = json!({"summary": "s", "ready": ready, "open_questions": questions});
        let conn = rusqlite::Connection::open(&path).unwrap();
        let insert =
            "INSERT INTO events (kind, lane_id, actor_agent, actor_session, payload_json, at)
                      VALUES ('lane.handed_off', ?1, '1', 's', ?2, ?3)";
        let payload = json!({"handoff": handoff}).to_string();
        conn.execute(insert, rusqlite::params![id, payload, at])
            .unwrap();
    };
    let ready = ledger.work_ready(
        &actor("owner"),
        id,
        Some(true),
        None,
        Some("2099-01-01T00:00:00.000Z"),
        false,
    );
    ready.unwrap().unwrap();
    let second = UpdateInput {
        pr_ref: Some("o/r#99".into()),
        ..UpdateInput::default()
    };
    let moved = ledger.work_update(
        &a,
        id,
        &second,
        None,
        Some("2099-01-01T01:00:00.000Z"),
        false,
    );
    moved.unwrap().unwrap();
    merged(&ledger, id, "2099-01-01T10:00:00.000Z");
    handoff(None, &["a (blocks: x)"], "2099-01-02T00:00:00.000Z");
    handoff(
        Some(true),
        &["a (blocks: x)", "b (blocks: y)"],
        "2099-01-02T01:00:00.000Z",
    );
    let input = MergedInput {
        work: id,
        pr: "o/r#99".into(),
        merge_sha: "fedcba8".into(),
        head: HEAD.into(),
        merged_at: "2099-01-02T05:00:00.000Z".into(),
        patch_id: None,
    };
    ledger.work_merged(&actor("9"), &input).unwrap().unwrap();
    handoff(Some(false), &[], "2099-01-02T06:00:00.000Z");

    let out = stats(&ledger, Cohort::Work(vec![id, open]));
    let (lane, other) = (&out["lanes"][0], &out["lanes"][1]);
    assert_eq!(lane["ready_to_merge_h"], 10.0 + 4.0);
    assert_eq!(lane["questions_open_at_merge"], 2);
    assert_eq!(other["ready_to_merge_h"], Value::Null);
    assert_eq!(other["questions_open_at_merge"], Value::Null);
    let cohort = &out["cohort"];
    assert_eq!(cohort["ready_to_merge_h_median"], 14.0);
    assert_eq!(cohort["questions_open_at_merge"], 2);
    assert_eq!(cohort["lanes_with_questions_open_at_merge"], 1);
}

/// A merged lane shows the owner's newest rating, or unrated with none, and
/// the cohort counts each; a rating is not attention, and a lane not merged
/// has none.
#[test]
fn ratings_of_merged_lanes() {
    let (_dir, _path, ledger) = common::ledger();
    let (rated, unrated, open) = (lane(&ledger), lane(&ledger), lane(&ledger));
    for id in [rated, unrated] {
        merged(&ledger, id, "2099-01-01T10:00:00.000Z");
    }
    for rating in ["bad", "clean"] {
        let r = ledger.lane_rate(&actor("9"), rated, rating, None);
        r.unwrap().unwrap();
    }

    let out = stats(&ledger, Cohort::Work(vec![rated, unrated, open]));
    let rows: Vec<_> = (0..3).map(|i| &out["lanes"][i]["rating"]).collect();
    assert_eq!(rows, [&json!("clean"), &json!("unrated"), &Value::Null]);
    let cohort = &out["cohort"];
    assert_eq!(
        cohort["ratings"],
        json!({"clean": 1, "rework": 0, "bad": 0, "unrated": 1})
    );
    assert_eq!(cohort["attention"].get("rated"), None);
}

/// A revert names the commit it reverts, or the PR: by `Reverts` (GitHub's
/// revert PR body) or in a squashed revert PR's subject.
#[test]
fn what_a_commit_message_reverts() {
    use chaperone_core::stats::{Reverted, reverts};
    let git =
        "Revert \"stats: x\"\n\nThis reverts commit 8C0BBC374229372B80AD46A25462F41140CAF112.\n";
    assert_eq!(
        reverts("o/r", git),
        [Reverted::Sha(
            "8c0bbc374229372b80ad46a25462f41140caf112".into()
        )]
    );
    let squashed = "Revert \"stats: x (#350)\" (#351)\n\nReverts O/R#350\n";
    assert_eq!(reverts("o/r", squashed), [Reverted::Pr("o/r#350".into())]);
    for none in [
        "fix: x (#3)",
        "This reverts commit abc.",
        "Reverts the cache",
        "fix: y\n\nKeeps what Reverts o/r#2 broke",
        "Revert \"x\" (#4)",
    ] {
        assert_eq!(reverts("o/r", none), [], "{none}");
    }
}

/// A merged lane is too young for its escapes to be known until its last
/// merge is 14 days old; the cohort says how many are and how old the
/// newest merge is.
#[test]
fn the_cohort_says_how_young_it_is() {
    let (_dir, _path, ledger) = common::ledger();
    let (old, young, open) = (lane(&ledger), lane(&ledger), lane(&ledger));
    merged(&ledger, old, "2026-01-01T00:00:00.000Z");
    merged(&ledger, young, &ledger.now().unwrap());
    let cohort = &stats(&ledger, Cohort::Work(vec![old, young, open]))["cohort"];
    assert_eq!(cohort["lanes_too_young"], 1);
    assert!(
        cohort["days_since_merge"].as_f64().unwrap() < 1.0,
        "{cohort}"
    );
    let cohort = &stats(&ledger, Cohort::Work(vec![open]))["cohort"];
    assert_eq!(cohort["days_since_merge"], Value::Null);
    assert_eq!(cohort["missing"]["escapes"], "pr.merged");
    assert_eq!(cohort["missing"]["reverts"], "pr.merged");
}

/// An escape lands on the lane that merged the PR, as it held it; the same
/// PR and fix again replays; a PR no lane merged, a fix that is no PR or
/// commit and a note of two lines are refused and write nothing; the note
/// is redacted. The cohort counts escapes and reverts over the lanes at
/// least 14 days past their merge only, and reverts only when scanned.
#[test]
fn escapes_and_reverts_per_merged_pr() {
    use chaperone_core::checks::EscapeInput;
    let (_dir, path, ledger) = common::ledger();
    let (a, b, open, young) = (lane(&ledger), lane(&ledger), lane(&ledger), lane(&ledger));
    merged(&ledger, a, "2026-01-01T00:00:00.000Z");
    merged(&ledger, b, "2026-01-02T00:00:00.000Z");
    merged(&ledger, young, &ledger.now().unwrap());
    let token = format!("ghp_{}", "a".repeat(36));
    let record = |pr: String, fix: &str, note: &str, prod: bool, revert: bool| {
        let input = EscapeInput {
            pr,
            fix: fix.into(),
            note: note.into(),
            reached_prod: prod,
            revert,
        };
        ledger.escape_record(&actor("anyone"), &input).unwrap()
    };
    let note = format!("null deref, token {token}");
    let got = record(format!("O/R#{a}"), "o/r#90", &note, true, false).unwrap();
    assert_eq!((got.work_id, got.replayed), (Some(a), false));
    assert_eq!(got.payload.rest["pr"], format!("o/r#{a}"));
    let again = record(format!("o/r#{a}"), "O/R#90", &note, true, false).unwrap();
    assert!(again.replayed);
    for (pr, fix, note) in [
        (format!("o/r#{open}"), "o/r#91", "n"),
        (format!("o/r#{a}"), "nope", "n"),
        (format!("o/r#{a}"), "o/r#92", "two\nlines"),
    ] {
        let refused = record(pr, fix, note, false, false);
        assert!(matches!(refused, Err(Refusal::InvalidInput(_))), "{fix}");
    }
    let bad = record("nope".into(), "o/r#91", "n", false, false);
    assert!(matches!(bad, Err(Refusal::InvalidInput(m)) if m.starts_with("pr must be")));
    // A manual record of the revert's fix first does not hide the revert.
    record(format!("o/r#{b}"), "abcdef1234", "reverted", false, false).unwrap();
    let revert = record(
        format!("o/r#{b}"),
        "abcdef1234",
        "Revert \"x\"",
        false,
        true,
    )
    .unwrap();
    assert!(!revert.replayed);
    // The write itself refuses an escape without its pr, fix and note.
    let bare = Mutation::Event {
        kind: EventKind::EscapeRecorded,
        lane_id: Some(a),
        spec_id: None,
        payload: Payload::default(),
    };
    assert!(matches!(
        ledger.apply(&actor("anyone"), None, AT, bare).unwrap(),
        chaperone_core::ledger::Applied::Refused(Refusal::InvalidInput(m))
            if m.contains("escape.recorded needs")
    ));
    record(format!("o/r#{young}"), "o/r#93", "y", false, false).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let escapes = "SELECT count(*) FROM events WHERE kind = 'escape.recorded'";
    assert_eq!(common::count(&db, escapes), 4);
    let leaked = "SELECT count(*) FROM events WHERE payload_json LIKE '%ghp_a%'";
    assert_eq!(common::count(&db, leaked), 0);

    let cohort = Cohort::Work(vec![a, b, open, young]);
    let out = stats(&ledger, cohort.clone());
    let want = json!([{"fix": "o/r#90", "revert": false, "reached_prod": true}]);
    assert_eq!(out["lanes"][0]["escapes"], want);
    let c = &out["cohort"];
    let known = json!({"count": 2, "per_merged_pr": 1.0, "reached_prod": 1, "lanes": [a, b]});
    assert_eq!(c["escapes"], known);
    assert_eq!(c["lanes_too_young"], 1);
    assert_eq!(c["reverts"], Value::Null);
    assert_eq!(c["missing"]["reverts"], "--scan-reverts in the same call");
    let scanned = ledger.stats(&cohort, true).unwrap().unwrap();
    let reverts = json!({"count": 1, "per_merged_pr": 0.5, "reached_prod": 0, "lanes": [b]});
    assert_eq!(scanned["cohort"]["reverts"], reverts);
    assert!(scanned["cohort"]["missing"].get("reverts").is_none());
    // Only the young lane: nothing is known yet, and missing says why.
    let alone = ledger
        .stats(&Cohort::Work(vec![young]), true)
        .unwrap()
        .unwrap();
    let c = &alone["cohort"];
    assert_eq!((&c["escapes"], &c["reverts"]), (&Value::Null, &Value::Null));
    let why = c["missing"]["escapes"].as_str().unwrap();
    assert!(
        why.starts_with("a merged lane 14 days old; the oldest merge is 0."),
        "{why}"
    );
}

/// The claim names the account; a renewal without one keeps it, a takeover
/// without one clears it, one naming another account (the switch) moves
/// it in one event; a name outside `ACCOUNTS` writes nothing; stats
/// files each usage under the account that held when it was reported, a
/// harness session's that names its own account under that one, a Codex
/// session's and an agy run's under none, and each under its cli.
#[test]
fn tokens_split_by_account() {
    let (_dir, _path, ledger) = common::ledger();
    let (a, b) = (actor("1"), actor("2"));
    let input = CreateInput {
        title: "t".into(),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let id = ledger
        .work_create(&a, &input, None, false)
        .unwrap()
        .unwrap()
        .id;
    let claim = |who, account: Option<&str>, takeover| {
        let input = ClaimInput {
            account: account.map(Into::into),
            takeover,
            ..ClaimInput::default()
        };
        ledger.work_claim(who, id, &input, None, false).unwrap()
    };
    let events = || ledger.work_events(id).unwrap().len();
    let before = events();
    let refused = claim(&a, Some("Personal"), false);
    assert!(
        matches!(refused, Err(Refusal::InvalidInput(_))),
        "{refused:?}"
    );
    assert_eq!(events(), before);

    assert_eq!(
        claim(&a, Some("personal"), false)
            .unwrap()
            .account
            .as_deref(),
        Some("personal")
    );
    usage(&ledger, id, "m1", "parent", 100, json!({}));
    assert_eq!(
        claim(&a, None, false).unwrap().account.as_deref(),
        Some("personal")
    );
    assert_eq!(claim(&b, None, true).unwrap().account, None);
    usage(&ledger, id, "m2", "parent", 200, json!({}));
    assert_eq!(
        claim(&a, Some("work"), true).unwrap().account.as_deref(),
        Some("work")
    );
    usage(&ledger, id, "m3", "parent", 300, json!({}));
    // The switch: the holder's renewal naming the other account, one event.
    let before = events();
    assert_eq!(
        claim(&a, Some("personal"), false)
            .unwrap()
            .account
            .as_deref(),
        Some("personal")
    );
    assert_eq!(events(), before + 1);
    usage(&ledger, id, "m4", "parent", 400, json!({}));
    // A review session that ran on another account counts there.
    let review = json!({"lens": "correctness", "cli": "claude", "session_id": "h1",
        "account": "work"});
    usage(&ledger, id, "r2", "harness", 500, review);
    let codex = json!({"lens": "codex", "cli": "codex", "session_id": "c1"});
    usage(&ledger, id, "r1", "harness", 1000, codex);
    let agy = json!({"cli": "agy", "session_id": "g1"});
    usage(&ledger, id, "g1", "side", 2000, agy);

    let tokens = &stats(&ledger, Cohort::Work(vec![id]))["lanes"][0]["tokens"];
    let read = |account: &str| tokens["by_account"][account]["cache_read"].clone();
    assert_eq!(
        [read("personal"), read("unknown"), read("work")],
        [json!(480), json!(190), json!(780)]
    );
    // The Codex lens and the agy run spent on no Claude account.
    assert_eq!(tokens["total"]["cache_read"], 4430);
    let by_cli = |cli: &str| tokens["by_cli"][cli]["cache_read"].clone();
    assert_eq!(
        [
            by_cli("unknown"),
            by_cli("claude"),
            by_cli("codex"),
            by_cli("agy")
        ],
        [json!(960), json!(490), json!(990), json!(1990)]
    );

    let by_plan = |since: &str| -> Vec<(String, Option<String>, Value)> {
        let rows = ledger.usage_by_plan(since).unwrap();
        rows.into_iter()
            .map(|r| (r.cli, r.account, r.tokens["cache_read"].clone()))
            .collect()
    };
    let row = |cli: &str, account: Option<&str>, n: i64| {
        (cli.to_string(), account.map(String::from), json!(n))
    };
    assert_eq!(
        by_plan(AT),
        [
            row("agy", None, 1990),
            row("claude", None, 190),
            row("claude", Some("personal"), 480),
            row("claude", Some("work"), 780),
            row("codex", None, 990),
        ]
    );
    assert_eq!(by_plan("9999-01-01T00:00:00.000Z"), []);
}

/// A lane's cases are its newest `cases` event's, its send-backs counted
/// over all of them; a lane with none reads null and adds nothing.
#[test]
fn a_lanes_cases_are_its_newest_events() {
    let (_dir, _path, ledger) = common::ledger();
    let (id, none) = (lane(&ledger), lane(&ledger));
    let cases = |shown: [&str; 4], would_meet: Value, to_owner: Value, sent_back: bool| {
        let cases = shown.map(|s| json!({"id": "c", "how": "run", "shown": s}));
        let event = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(id),
            spec_id: None,
            payload: serde_json::from_value(json!({"check": "cases", "outcome": "ran",
                "head_sha": HEAD, "producer": {"kind": "harness", "bin": "chaperone",
                "version": "0"}, "cases": cases, "would_meet": would_meet,
                "to_owner": to_owner, "sent_back": sent_back}))
            .unwrap(),
        };
        committed(ledger.apply(&actor("h"), None, AT, event).unwrap());
    };
    let first = ["missing", "missing", "test", "hand"];
    cases(first, json!(["m"]), json!(["a", "b", "h", "m"]), true);
    cases(
        ["run", "missing", "test", "hand"],
        json!([]),
        json!(["b", "h"]),
        false,
    );
    let out = stats(&ledger, Cohort::Work(vec![id, none]));
    let want = json!({"test": 1, "run": 1, "hand": 1, "missing": 1, "would_meet": 0,
        "to_owner": 2, "sent_back": 1});
    assert_eq!(out["lanes"][0]["cases"], want);
    assert_eq!(out["lanes"][1]["cases"], Value::Null);
    let cohort = &out["cohort"];
    assert_eq!(
        cohort["cases"],
        json!({"test": 1, "run": 1, "hand": 1, "missing": 1})
    );
    for (field, n) in [
        ("lanes_with_cases", 1),
        ("cases_to_owner", 2),
        ("lanes_cases_sent_back", 1),
    ] {
        assert_eq!(cohort[field], n, "{field}");
    }
}
