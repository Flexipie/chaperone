mod common;

use chaperone_core::checks::{FindingMove, RECHECK_WAIVER, Recorded, SIZE_WAIVER};
use chaperone_core::full_send::{FullSend, Waived};
use chaperone_core::ledger::{Actor, EventKind, Ledger, Mutation, Payload, Refusal};
use chaperone_core::pipeline::Fact;
use chaperone_core::said::Said;
use chaperone_core::work::{ClaimInput, CreateInput};
use common::{actor, count, read_only};
use serde_json::json;

const ALLOWED: &[(&str, &str)] = &[
    ("open", "fixed"),
    ("open", "answered"),
    ("verified", "fixed"),
    ("open", "verified"),
    ("open", "refuted"),
    ("disputed", "verified"),
    ("disputed", "refuted"),
    ("open", "waived"),
    ("verified", "waived"),
    ("disputed", "waived"),
    ("open", "disputed"),
    ("verified", "disputed"),
    ("refuted", "verified"),
    ("waived", "verified"),
];
const STATUSES: [&str; 7] = [
    "open", "fixed", "answered", "verified", "refuted", "disputed", "waived",
];

/// Lane 1 claimed by session s1, with one review raising `keys`
/// (`severity:key`). Returns the lane and the review's event id.
fn review(ledger: &Ledger, keys: &[&str]) -> (i64, i64) {
    let input = CreateInput {
        title: "t".into(),
        source: Some("manual".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let lane = ledger.work_create(&actor("1"), &input, None, false);
    let lane = lane.unwrap().unwrap().id;
    let claim = ledger.work_claim(&actor("1"), lane, &ClaimInput::default(), None, false);
    claim.unwrap().unwrap();
    let findings: Vec<_> = keys.iter().map(|k| k.split_once(':').unwrap()).collect();
    let findings = findings.iter().map(|(severity, key)| {
        json!({"finding_key": key, "severity": severity, "title": "t", "body": "b"})
    });
    let payload = json!({"check": "local_review", "outcome": "ran", "head_sha": "abc1234",
                         "findings": findings.collect::<Vec<_>>()});
    let payload: Payload = serde_json::from_value(payload).unwrap();
    let m = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(lane),
        spec_id: None,
        payload,
    };
    let at = "2026-11-03T00:00:00.000Z";
    let applied = ledger.apply(&actor("9"), None, at, m).unwrap();
    (lane, common::committed(applied).id)
}

/// A harness plan check on lane 1 with `p`'s fields, its event id.
fn plan_check(ledger: &Ledger, mut p: serde_json::Value) -> i64 {
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    p.as_object_mut().unwrap().extend([
        ("check".into(), json!("plan_check")),
        ("head_sha".into(), json!("abc1234")),
        ("producer".into(), harness),
    ]);
    let m = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(p).unwrap(),
    };
    let at = "2099-01-01T00:00:00.000Z";
    common::committed(ledger.apply(&actor("9"), None, at, m).unwrap()).id
}

/// One move by session `s<who>`; an empty reason or sha is none.
fn mv(
    l: &Ledger,
    check: i64,
    (who, key, to): (&str, &str, &str),
    reason: &str,
    sha: &str,
) -> Result<Recorded, Refusal> {
    let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
    let input = FindingMove {
        check_event_id: check,
        finding_key: key.into(),
        status: to.into(),
        reason: some(reason),
        head_sha: some(sha),
        waiver_kind: (to == "waived").then(|| "disproved".into()),
        waiver_ref: (to == "waived").then(|| "t.rs:1".into()),
        full_send: None,
    };
    l.finding_update(&actor(who), &input, false).unwrap()
}

/// `who` waives `key` as `kind`, with `reference` when it is not blank.
fn waive(
    l: &Ledger,
    check: i64,
    (who, key): (&str, &str),
    (kind, reference): (&str, &str),
) -> Result<Recorded, Refusal> {
    let input = FindingMove {
        check_event_id: check,
        finding_key: key.into(),
        status: "waived".into(),
        reason: Some("r".into()),
        waiver_kind: (!kind.is_empty()).then(|| kind.into()),
        waiver_ref: (!reference.is_empty()).then(|| reference.into()),
        ..FindingMove::default()
    };
    let who = Actor {
        agent: Some("a".into()),
        session: (!who.is_empty()).then(|| format!("s{who}")),
    };
    l.finding_update(&who, &input, false).unwrap()
}

/// Walks `key` from open along `path`, each move by the session it allows:
/// the lane's (s1) disputes, one that never held it (s2) does the rest.
fn walk(l: &Ledger, check: i64, key: &str, path: &[&str]) {
    for to in path.iter().filter(|to| **to != "open") {
        let who = if *to == "disputed" { "1" } else { "2" };
        let moved = mv(l, check, (who, key, to), "r", "abc1234");
        assert!(moved.is_ok(), "{key} to {to}: {moved:?}");
    }
}

#[test]
fn moves_follow_the_table() {
    let (_dir, path, ledger) = common::ledger();
    // Questions, so every move is open to them; b0 is a blocker.
    let (_, check) = review(&ledger, &["question:f30", "question:f31", "blocker:b0"]);
    let found: Vec<_> = (0..30)
        .map(|i| json!({"finding_key": format!("f{i}"), "severity": "question", "title": "t", "body": "b"}))
        .collect();
    let plan = plan_check(&ledger, json!({"outcome": "ran", "findings": found}));
    let db = read_only(&path);
    let events = || count(&db, "SELECT count(*) FROM events");
    let status = |key: &str| -> String {
        let sql = "SELECT status FROM findings WHERE finding_key = ?1";
        db.query_row(sql, [key], |r| r.get(0)).unwrap()
    };
    for (i, (from, to)) in ALLOWED.iter().enumerate() {
        let key = format!("f{i}");
        walk(&ledger, plan, &key, &[from, to]);
        assert_eq!(status(&key), *to);
    }
    // Every pair the table lacks, with all a move could need.
    for (i, from) in STATUSES.iter().enumerate() {
        let key = format!("f{}", 20 + i);
        walk(&ledger, plan, &key, &[from]);
        for to in STATUSES[1..]
            .iter()
            .filter(|to| !ALLOWED.contains(&(from, to)))
        {
            let before = events();
            let got = mv(&ledger, plan, ("2", &key, to), "r", "abc1234");
            let want = match from == to {
                true => format!("finding {plan}/{key} is already {to}"),
                false => format!("a finding cannot move from {from} to {to}"),
            };
            assert_eq!(got.unwrap_err(), Refusal::InvalidInput(want));
            assert_eq!((events(), status(&key)), (before, from.to_string()));
        }
    }
    // The lane never settles its own blocker; the wrong session, a bad
    // field, a repeat, an unknown status or finding. Columns: session,
    // finding, status, reason and sha (`-` none, `_` blank, `N` two lines,
    // `L` 501 characters), and the refusal.
    walk(&ledger, check, "f30", &["disputed"]);
    let cases = "\
        1 b0 fixed - abc1234 session s1 has held lane 1; a finding goes fixed
        1 b0 answered - - only a question is answered; finding 3/b0 is a blocker
        1 f31 verified - - session s1 has held lane 1; a finding goes verified
        1 f31 waived r - session s1 has held lane 1; a finding goes waived
        1 f30 refuted - - session s1 has held lane 1; a finding goes refuted
        2 f31 disputed r - only the lane disputes a finding
        1 f31 disputed - - a finding goes disputed only with a reason
        2 f31 waived _ - reason is one non-blank line of at most 500 characters
        2 f31 waived N - reason is one non-blank line
        2 f31 waived L - reason is one non-blank line
        2 f31 fixed - - a fixed finding needs the head_sha
        2 f31 fixed - ABC1234 a fixed finding needs the head_sha
        1 f30 disputed r - finding 3/f30 is already disputed
        2 f31 bogus - - finding.updated status is one of
        2 nope fixed - abc1234 NotFoundRef { entity: \"finding\", reference: \"3/nope\" }";
    let long = "x".repeat(501);
    for case in cases.lines() {
        let f: Vec<_> = case.trim().splitn(6, ' ').collect();
        let arg = |s| match s {
            "-" => "",
            "_" => " ",
            "N" => "a\nb",
            "L" => long.as_str(),
            s => s,
        };
        let before = events();
        let got = mv(&ledger, check, (f[0], f[1], f[2]), arg(f[3]), arg(f[4]));
        let got = format!("{:?}", got.unwrap_err());
        assert!(got.contains(f[5]), "{case}: {got}");
        assert_eq!(events(), before, "{case}");
    }
    assert_eq!(
        [status("f30"), status("f31"), status("b0")],
        ["disputed", "open", "open"]
    );
    // A secret in a reason is redacted before the write stores it.
    let reason = format!("see ghp_{}", "a".repeat(36));
    let p = mv(&ledger, check, ("1", "f31", "disputed"), &reason, "");
    let p = p.unwrap().payload;
    assert_eq!(p.rest["reason"], "see [redacted:github_token]");
    assert_eq!(p.redactions, Some(1));
    common::assert_consistent(&path);
}

/// Unsettled findings block unless their severity is a non-blocking one,
/// an unknown severity included; a dispute keeps the round open until it
/// is ruled on.
#[test]
fn blocking_read_and_round() {
    let (_dir, path, ledger) = common::ledger();
    let (lane, check) = review(
        &ledger,
        &[
            "blocker:a",
            "risk:b",
            "question:c",
            "blocker:d",
            "convention:e",
            "Blocker:f",
        ],
    );
    let closed = || {
        ledger
            .project(lane, None)
            .unwrap()
            .get("review.previous_round_closed")
            == &Fact::Bool(true)
    };
    walk(&ledger, check, "a", &["verified"]);
    walk(&ledger, check, "b", &["disputed"]);
    walk(&ledger, check, "d", &["waived"]);
    let blocking = ledger.blocking_findings(lane).unwrap();
    let got: Vec<_> = blocking
        .iter()
        .map(|f| (f.finding_key.as_str(), f.status.as_str()))
        .collect();
    assert_eq!(got, [("a", "verified"), ("b", "disputed"), ("f", "open")]);
    walk(&ledger, check, "e", &["waived"]);
    walk(&ledger, check, "f", &["waived"]);
    walk(&ledger, check, "a", &["fixed"]);
    walk(&ledger, check, "c", &["answered"]);
    assert!(!closed());
    walk(&ledger, check, "b", &["refuted"]);
    assert!(closed());
    assert!(ledger.blocking_findings(lane).unwrap().is_empty());
    common::assert_consistent(&path);
}

#[test]
fn the_harness_rules_from_the_lanes_session() {
    let (_dir, path, ledger) = common::ledger();
    let (_, local) = review(&ledger, &["blocker:a"]);
    let at = "2099-01-01T00:00:00.000Z";
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    let found = ["b", "c", "d"]
        .map(|k| json!({"finding_key": k, "severity": "blocker", "title": "t", "body": "b"}));
    let payload = json!({"check": "review", "outcome": "ran", "head_sha": "abc1234",
        "producer": harness, "findings": found});
    let event = |kind, payload: serde_json::Value| Mutation::Event {
        kind,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(payload).unwrap(),
    };
    let applied = ledger.apply(
        &actor("9"),
        None,
        at,
        event(EventKind::CheckFinished, payload),
    );
    let check = common::committed(applied.unwrap()).id;
    let rule = |check: i64, key: &str, to: &str| {
        let payload = json!({"check_event_id": check, "finding_key": key, "status": to,
            "reason": "r", "head_sha": "abc1234", "producer": harness});
        ledger.apply(
            &actor("1"),
            None,
            at,
            event(EventKind::FindingUpdated, payload),
        )
    };
    assert!(mv(&ledger, check, ("1", "b", "fixed"), "", "abc1234").is_err());
    common::committed(rule(check, "b", "fixed").unwrap());
    walk(&ledger, check, "d", &["verified"]);
    common::committed(rule(check, "d", "fixed").unwrap());
    for (check, key, to) in [
        (check, "c", "verified"),
        (local, "a", "refuted"),
        (local, "a", "fixed"),
    ] {
        let refused = format!("{:?}", rule(check, key, to).unwrap());
        let said = format!("session s1 has held lane 1; a finding goes {to}");
        assert!(refused.contains(&said), "{refused}");
    }
    let blocking = || {
        let found = ledger.blocking_findings(1).unwrap().into_iter();
        found.map(|f| f.finding_key).collect::<Vec<_>>()
    };
    assert_eq!(blocking(), ["a", "c"]);
    common::committed(rule(check, "c", "refuted").unwrap());
    assert_eq!(blocking(), ["a"]);
    common::assert_consistent(&path);
}

/// An old lane's plan check findings never block.
#[test]
fn a_plan_checks_findings_never_block() {
    let (_dir, _path, ledger) = common::ledger();
    review(&ledger, &[]);
    let found = [json!({"finding_key": "p1", "severity": "blocker", "title": "t", "body": "b"})];
    plan_check(&ledger, json!({"outcome": "ran", "findings": found}));
    assert_eq!(ledger.lane_findings(1).unwrap().len(), 1);
    assert!(ledger.blocking_findings(1).unwrap().is_empty());
}

/// A waiver says its kind. fixed and disproved name a ref; scope, deferred
/// and accepted are countersigned by who writes them: a session with
/// no event on the lane but its own such waivers. Each refusal writes nothing.
#[test]
fn a_waiver_has_a_kind_a_ref_or_a_fresh_countersign() {
    let (_dir, path, ledger) = common::ledger();
    let (_, check) = review(&ledger, &["blocker:a", "blocker:b", "blocker:c"]);
    // Session 2 has written on the lane: it ruled c verified.
    walk(&ledger, check, "c", &["verified"]);
    let db = read_only(&path);
    let events = || count(&db, "SELECT count(*) FROM events");
    let a = (check, "5", "a");
    let cases = [
        (a, ("", ""), "only with a waiver kind"),
        (a, ("waved", "x"), "only with a waiver kind"),
        (a, ("disproved", ""), "a disproved waiver needs a ref"),
        (a, ("fixed", ""), "a fixed waiver needs a ref"),
        ((check, "2", "a"), ("scope", "#243"), "countersigned"),
        // No session: every write needs one (`Actor::check`).
        (
            (check, "", "a"),
            ("deferred", "#9"),
            "needs an agent and a session",
        ),
        (a, ("disproved", " "), "ref is one non-blank line"),
        (a, ("disproved", "a\nb"), "ref is one non-blank line"),
    ];
    for ((check, who, key), kind, said) in cases {
        let before = events();
        let got = format!("{:?}", waive(&ledger, check, (who, key), kind).unwrap_err());
        assert!(got.contains(said), "{who} {kind:?}: {got}");
        assert_eq!(events(), before);
    }
    // A waiver, even a ref alone, rides only on a waive.
    let carried = FindingMove {
        check_event_id: check,
        finding_key: "a".into(),
        status: "disputed".into(),
        reason: Some("r".into()),
        waiver_ref: Some("#243".into()),
        ..FindingMove::default()
    };
    let got = ledger.finding_update(&actor("1"), &carried, false).unwrap();
    assert_eq!(
        got.unwrap_err(),
        Refusal::InvalidInput("only a waived finding carries a waiver".into())
    );
    // 2 has now written a disproved waiver: a fixed-or-disproved waiver does
    // not make a session fresh. 5 countersigns two, its own waivers only.
    let got = waive(&ledger, check, ("2", "a"), ("disproved", "src/x.rs:10"));
    assert_eq!(
        got.unwrap().payload.rest["waiver"],
        json!({"kind": "disproved", "ref": "src/x.rs:10"})
    );
    assert!(waive(&ledger, check, ("2", "b"), ("accepted", "")).is_err());
    waive(&ledger, check, ("5", "b"), ("accepted", "")).unwrap();
    common::assert_consistent(&path);
}

/// The lane labels an open harness review finding that does not block
/// with its outcome (#326): the status stays, so it still lists as open,
/// and nothing is written for a refusal: a blocking, settled, verified or
/// other check's finding, an unknown outcome, `fixed` without its commit
/// or a commit on another outcome (#418), no reason, or a session that
/// never held the lane.
#[test]
fn the_lane_labels_a_finding_it_leaves_open() {
    let (_dir, path, ledger) = common::ledger();
    let (_, local) = review(&ledger, &["nit:l"]);
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    let found = [("n", "nit"), ("b", "blocker"), ("s", "nit"), ("d", "nit")]
        .map(|(k, s)| json!({"finding_key": k, "severity": s, "title": "t", "body": "b"}));
    let payload = json!({"check": "review", "outcome": "ran", "head_sha": "abc1234",
        "producer": harness, "complete": true, "findings": found});
    let m = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(payload).unwrap(),
    };
    let at = "2026-11-28T00:00:00.000Z";
    let check = common::committed(ledger.apply(&actor("9"), None, at, m).unwrap()).id;
    walk(&ledger, check, "s", &["waived"]);
    walk(&ledger, check, "d", &["verified"]);
    let label = |who: &str, (check, key): (i64, &str), outcome: &str, reason: &str| {
        let (outcome, sha) = outcome.split_once('@').unwrap_or((outcome, ""));
        let input = FindingMove {
            check_event_id: check,
            finding_key: key.into(),
            reason: (!reason.is_empty()).then(|| reason.into()),
            head_sha: (!sha.is_empty()).then(|| sha.into()),
            ..FindingMove::default()
        };
        ledger
            .finding_label(&actor(who), &input, outcome, false)
            .unwrap()
    };
    let db = read_only(&path);
    let events = || count(&db, "SELECT count(*) FROM events");
    let not_one = "the lane labels an open harness review finding that does not block";
    let blocks = "a lane fixes a finding that blocks";
    for (who, at, outcome, reason, said) in [
        ("1", (local, "l"), "wrong", "r", not_one),
        ("1", (check, "b"), "intentional", "r", blocks),
        ("1", (check, "s"), "wrong", "r", not_one),
        ("1", (check, "d"), "wrong", "r", not_one),
        ("1", (check, "n"), "nope", "r", "outcome is one of"),
        ("1", (check, "b"), "fixed@abc1234", "r", blocks),
        ("1", (check, "n"), "fixed", "r", "names its commit"),
        ("1", (check, "n"), "fixed@HEAD", "r", "names its commit"),
        ("1", (check, "n"), "wrong@abc1234", "r", "names its commit"),
        (
            "1",
            (check, "n"),
            "wrong",
            "",
            "a label's reason is one non-blank line",
        ),
        (
            "2",
            (check, "n"),
            "wrong",
            "r",
            "only the lane labels a finding",
        ),
    ] {
        let before = events();
        let got = format!("{:?}", label(who, at, outcome, reason).unwrap_err());
        assert!(got.contains(said), "{at:?} {outcome}: {got}");
        assert_eq!(events(), before);
    }
    // A label is no move and carries no waiver, whoever builds the payload.
    for extra in [
        json!({"status": "fixed", "head_sha": "abc1234"}),
        json!({"status": "open", "waiver": {"kind": "deferred", "ref": "#9"}}),
        json!({"status": "open", "finding_key": "b", "label": "intentional"}),
    ] {
        let mut p = json!({"check_event_id": check, "finding_key": "n", "label": "wrong",
            "reason": "r"});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let m = Mutation::Event {
            kind: EventKind::FindingUpdated,
            lane_id: Some(1),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        };
        let before = events();
        let got = format!("{:?}", ledger.apply(&actor("1"), None, at, m).unwrap());
        assert!(got.contains(not_one), "{extra}: {got}");
        assert_eq!(events(), before);
    }
    let fixed = label("1", (check, "n"), "fixed@abc1234", "in abc1234").unwrap();
    assert_eq!(fixed.payload.head_sha.as_deref(), Some("abc1234"));
    let n = ledger.lane_findings(1).unwrap();
    let n = n.into_iter().find(|f| f.finding_key == "n").unwrap();
    let got = (
        n.status.as_str(),
        n.outcome.as_deref(),
        n.fixed_in.as_deref(),
    );
    assert_eq!(got, ("open", Some("fixed"), Some("abc1234")));
    let moved = label("1", (check, "n"), "did_not_matter", "a wording choice").unwrap();
    assert_eq!(moved.payload.rest["label"], "did_not_matter");
    let n = ledger.lane_findings(1).unwrap();
    let n = n.into_iter().find(|f| f.finding_key == "n").unwrap();
    let got = (n.status.as_str(), n.outcome.as_deref(), n.reason.as_deref());
    assert_eq!(
        got,
        ("open", Some("did_not_matter"), Some("a wording choice"))
    );
    assert_eq!(n.fixed_in, None);
    label("1", (check, "b"), "wrong", "x.rs:1 stops it").unwrap();
    let b = ledger.lane_findings(1).unwrap();
    let b = b.into_iter().find(|f| f.finding_key == "b").unwrap();
    assert_eq!((b.outcome.as_deref(), b.blocks), (Some("wrong"), true));
    common::assert_consistent(&path);
}

/// #631: the owner's words pass the countersign other sessions need.
#[test]
fn the_owners_words_dispute_and_countersign() {
    let (_dir, _path, ledger) = common::ledger();
    let (lane, check) = review(&ledger, &["blocker:a", "blocker:b"]);
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let to = |key: &str, status: &str| {
        let waived = status == "waived";
        let input = FindingMove {
            check_event_id: check,
            finding_key: key.into(),
            status: status.into(),
            reason: Some("r".into()),
            waiver_kind: waived.then(|| "accepted".into()),
            ..FindingMove::default()
        };
        ledger.finding_update(&owner, &input, false).unwrap()
    };
    let note = ledger.limit_waive(&owner, lane, "abc1234", SIZE_WAIVER, Some(900), "r");
    note.unwrap().unwrap();
    let refused = |m: Result<Recorded, Refusal>| m.unwrap_err().to_string();
    assert!(refused(to("b", "disputed")).contains("only the lane"));
    assert!(refused(to("a", "waived")).contains("countersigned"));
    ledger.approve_with(Said {
        words: "yes".into(),
        act: "both".into(),
        message: Some("m".into()),
        question: None,
        typed_at: "2099-01-01T00:00:00.000Z".into(),
        agent: None,
        session: None,
        chat: Some("c".into()),
        machine: None,
    });
    to("b", "disputed").unwrap();
    to("a", "waived").unwrap();
}

/// Gives the orchestrator lease of lane 1's repo to `session`.
fn lease(path: &std::path::Path, session: &str) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute("UPDATE lanes SET repo_slug = 'o/r'", [])
        .unwrap();
    let sql = "INSERT INTO orchestrators (repo, path, max_context, session)
         VALUES ('o/r', '/r', 1000, ?1) ON CONFLICT (repo) DO UPDATE SET session = ?1";
    db.execute(sql, [session]).unwrap();
}

/// The lease was in no event, which the check of the log would find.
fn assert_consistent(path: &std::path::Path) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("DELETE FROM orchestrators; UPDATE lanes SET repo_slug = NULL")
        .unwrap();
    common::assert_consistent(path);
}

const SIZE: Waived = Waived::Limit(SIZE_WAIVER.0);
const RECHECK: Waived = Waived::Limit(RECHECK_WAIVER.0);

/// (case answered-then-waives)
#[test]
fn full_send_lets_only_the_orchestrator_waive_after_another_event_on_the_lane() {
    let (_dir, path, ledger) = common::ledger();
    let (lane, check) = review(&ledger, &["blocker:a", "blocker:b"]);
    lease(&path, "orchestrator");
    let named = |agent: &str| Actor {
        agent: Some(agent.into()),
        session: Some(agent.into()),
    };
    let waive = |agent: &str, key: &str| {
        let input = FindingMove {
            check_event_id: check,
            finding_key: key.into(),
            status: "waived".into(),
            reason: Some("rare".into()),
            waiver_kind: Some("accepted".into()),
            full_send: ledger
                .full_send_lets(&named(agent), lane, Waived::Finding(check, key))
                .unwrap(),
            ..FindingMove::default()
        };
        ledger.finding_update(&named(agent), &input, false).unwrap()
    };
    let switch = |on: bool| {
        let id = lane.to_string();
        let switched = ledger.full_send_switch(&named("owner"), &id, on, false);
        switched.unwrap().unwrap().event_id
    };
    for agent in ["orchestrator", "other"] {
        let size = ledger.limit_waive(&named(agent), lane, "abc1234", SIZE_WAIVER, Some(900), "r");
        size.unwrap().unwrap();
    }
    let refused = |agent: &str, key: &str| {
        let why = waive(agent, key).unwrap_err().to_string();
        assert!(why.contains("countersigned"), "{why}");
    };
    refused("orchestrator", "a");
    let on = switch(true);
    refused("other", "a");
    let waived = waive("orchestrator", "a").unwrap();
    assert_eq!(waived.payload.rest["full_send"]["event"], on);
    switch(false);
    refused("orchestrator", "b");
    let listed = ledger.choices(None, 9).unwrap();
    let listed: Vec<_> = listed.iter().map(|c| (c.id, c.why.as_str())).collect();
    assert_eq!(listed, [(waived.event_id, "rare")]);
    assert_consistent(&path);
}

#[test]
fn a_waiver_under_full_send_is_refused_once_it_was_turned_off() {
    let (_dir, path, ledger) = common::ledger();
    let (lane, check) = review(&ledger, &["blocker:a"]);
    lease(&path, "orchestrator");
    let named = |agent: &str| Actor {
        agent: Some(agent.into()),
        session: Some(agent.into()),
    };
    let orchestrator = named("orchestrator");
    let switch = |on: bool| {
        let id = lane.to_string();
        let switched = ledger.full_send_switch(&named("owner"), &id, on, false);
        switched.unwrap().unwrap();
        ledger.full_send_lets(&orchestrator, lane, SIZE).unwrap()
    };
    let size = |on: Option<&FullSend>| {
        let (head, to) = ("abc1234", Some(900));
        let size = ledger.limit_waive_under(&orchestrator, lane, head, SIZE_WAIVER, to, "r", on);
        size.unwrap().map_err(|e| e.to_string())
    };
    let on = switch(true);
    switch(false);
    let input = FindingMove {
        check_event_id: check,
        finding_key: "a".into(),
        status: "waived".into(),
        reason: Some("rare".into()),
        waiver_kind: Some("accepted".into()),
        full_send: on.clone(),
        ..FindingMove::default()
    };
    let finding = ledger.finding_update(&orchestrator, &input, false).unwrap();
    for why in [
        finding.unwrap_err().to_string(),
        size(on.as_ref()).unwrap_err(),
    ] {
        assert!(why.contains("changed meanwhile"), "{why}");
    }
    let again = switch(true);
    let first = size(again.as_ref()).unwrap().event_id;
    let choice = ledger.choice(first).unwrap().unwrap();
    let own = ledger.limit_waive(&actor("1"), lane, "abc1234", SIZE_WAIVER, None, "whole");
    own.unwrap().unwrap();
    assert!(
        ledger.waiver_stands(&choice).unwrap(),
        "a reason lifts nothing"
    );
    let unread = FindingMove {
        full_send: None,
        ..input
    };
    let unread = ledger.finding_update(&orchestrator, &unread, false);
    let why = unread.unwrap().unwrap_err().to_string();
    assert!(why.contains("changed meanwhile"), "{why}");
    let newer = ledger.limit_waive(
        &named("owner"),
        lane,
        "abc1234",
        SIZE_WAIVER,
        Some(1200),
        "r",
    );
    newer.unwrap().unwrap();
    assert!(
        !ledger.waiver_stands(&choice).unwrap(),
        "the owner's stands"
    );
    assert_consistent(&path);
}

fn orchestrator(session: &str) -> Actor {
    Actor {
        agent: Some("orchestrator".into()),
        session: Some(session.into()),
    }
}

fn owner() -> Actor {
    Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    }
}

/// (case impostor)
#[test]
fn full_send_lets_only_the_lease_holder_that_never_held_the_lane() {
    let (_dir, path, ledger) = common::ledger();
    let (lane, check) = review(&ledger, &["blocker:a"]);
    let on = ledger.full_send_switch(&owner(), "1", true, false);
    on.unwrap().unwrap();
    let lets = |session: &str| {
        [Waived::Finding(check, "a"), SIZE, RECHECK].map(|what| {
            let on = ledger.full_send_lets(&orchestrator(session), lane, what);
            on.unwrap().is_some()
        })
    };
    assert_eq!(lets("o"), [false; 3], "no orchestrator is on");
    lease(&path, "o");
    assert_eq!(lets("o"), [true; 3]);
    let named = Actor {
        session: None,
        ..orchestrator("")
    };
    assert!(ledger.full_send_lets(&named, lane, SIZE).unwrap().is_none());
    let lanes = actor("1").session.unwrap();
    for other in ["fresh", &lanes] {
        assert_eq!(lets(other), [false; 3], "{other}");
    }
    let waive = |session: &str| {
        let input = FindingMove {
            check_event_id: check,
            finding_key: "a".into(),
            status: "waived".into(),
            reason: Some("rare".into()),
            waiver_kind: Some("accepted".into()),
            ..FindingMove::default()
        };
        let done = ledger.finding_update(&orchestrator(session), &input, false);
        done.unwrap().unwrap_err().to_string()
    };
    let size = ledger.limit_waive(
        &orchestrator("fresh"),
        lane,
        "abc1234",
        SIZE_WAIVER,
        Some(900),
        "r",
    );
    size.unwrap().unwrap();
    let why = waive("fresh");
    assert!(why.contains("countersigned"), "{why}");
    lease(&path, &lanes);
    assert_eq!(lets(&lanes), [false; 3], "it held the lane");
    let why = waive(&lanes);
    assert!(why.contains("a session that never has"), "{why}");
}

/// (cases taken-back, old-binary)
#[test]
fn what_the_owner_took_back_is_theirs_and_an_older_binary_reads_no_waiver_as_a_choice() {
    let (_dir, path, ledger) = common::ledger();
    let (lane, check) = review(&ledger, &["blocker:a", "blocker:b"]);
    lease(&path, "o");
    let o = orchestrator("o");
    let on = ledger.full_send_switch(&owner(), "1", true, false);
    on.unwrap().unwrap();
    let finding = |key: &'static str| Waived::Finding(check, key);
    let lets = |what: Waived| ledger.full_send_lets(&o, lane, what).unwrap();
    let mv = |who: &Actor, to: &str, on: Option<FullSend>| {
        let input = FindingMove {
            check_event_id: check,
            finding_key: "a".into(),
            status: to.into(),
            reason: Some("r".into()),
            waiver_kind: (to == "waived").then(|| "accepted".into()),
            full_send: on,
            ..FindingMove::default()
        };
        let done = ledger.finding_update(who, &input, false);
        done.unwrap().map_err(|e| e.to_string())
    };
    mv(&o, "waived", lets(finding("a"))).unwrap();
    let limit = |waiver, to| {
        let on = lets(Waived::Limit(waiver));
        let field = if to {
            ("size_waiver", "lines")
        } else {
            (waiver, "")
        };
        let done = ledger.limit_waive_under(
            &o,
            lane,
            "abc1234",
            field,
            to.then_some(900),
            "r",
            on.as_ref(),
        );
        done.unwrap().unwrap().event_id
    };
    limit(SIZE_WAIVER.0, true);
    let recheck = limit(RECHECK_WAIVER.0, false);
    let choices = ledger.choices(None, 9).unwrap();
    assert_eq!(choices.len(), 3);
    assert!(choices.iter().all(|c| c.question.is_none()));
    let old = "idempotency_key >= 'attention:choice:' AND idempotency_key < 'attention:choice;'";
    let db = rusqlite::Connection::open(&path).unwrap();
    let sql = format!("SELECT count(*) FROM events WHERE {old}");
    let read: i64 = db.query_row(&sql, [], |r| r.get(0)).unwrap();
    assert_eq!(read, 0);

    let stale = lets(finding("a"));
    mv(&owner(), "verified", None).unwrap();
    let why = mv(&o, "waived", stale).unwrap_err();
    assert!(why.contains("changed meanwhile"), "{why}");
    ledger
        .size_overturn(&owner(), lane, "abc1234", "cut it")
        .unwrap()
        .unwrap();
    let choice = ledger.choice(recheck).unwrap().unwrap();
    let over = ledger.orchestrator_overrule(&owner(), &choice, "no more", None, false);
    over.unwrap().unwrap();
    for theirs in [finding("a"), SIZE, RECHECK] {
        assert!(lets(theirs).is_none(), "{theirs:?}");
        let why = ledger.taken_back_refusal(&o, None, lane, theirs).unwrap();
        assert!(why.unwrap().contains("the owner's now"), "{theirs:?}");
    }
    assert!(lets(finding("b")).is_some(), "only what they took back");
    assert_consistent(&path);
}
