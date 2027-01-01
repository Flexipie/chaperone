//! `attention record`: one `attention.recorded` per intervention, a retry
//! replays, a real repeat with its own key appends, notes are redacted at
//! write, and every refusal writes nothing.

mod common;

use chaperone_core::checks::AttentionInput;
use chaperone_core::ledger::{Applied, EventKind, Ledger, Mutation, Payload, Refusal};
use chaperone_core::said::Spend;
use chaperone_core::work::{ClaimInput, CreateInput, UpdateInput};
use common::{actor, count, read_only};

const ATTENTION: &str = "SELECT count(*) FROM events WHERE kind = 'attention.recorded'";

fn lane(ledger: &Ledger) -> i64 {
    let a = actor("1");
    let input = CreateInput {
        title: "t".into(),
        source: Some("manual".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let id = ledger
        .work_create(&a, &input, None, false)
        .unwrap()
        .unwrap()
        .id;
    ledger
        .work_claim(&a, id, &ClaimInput::default(), None, false)
        .unwrap()
        .unwrap();
    id
}

fn record(work: i64, kind: &str) -> AttentionInput {
    AttentionInput {
        work,
        kind: kind.into(),
        by: "orchestrator".into(),
        ..AttentionInput::default()
    }
}

#[test]
fn each_intervention_records_once() {
    let (_dir, path, ledger) = common::ledger();
    let o = actor("9");
    let id = lane(&ledger);
    let before = ledger.work_get(id, common::AT).unwrap().unwrap().updated_at;
    let lane_events = ledger.work_events(id).unwrap().len();
    let asked = ledger
        .attention_record(
            &o,
            &AttentionInput {
                reason: Some("question.size".into()),
                ..record(id, "asked")
            },
        )
        .unwrap()
        .unwrap();
    let token = format!("ghp_{}", "a".repeat(36));
    let answer = AttentionInput {
        by: "owner".into(),
        answers: Some(asked.event_id),
        note: Some(format!("split it in three, key {token}")),
        ..record(id, "answered")
    };
    ledger.attention_record(&o, &answer).unwrap().unwrap();
    // A retry with nothing new on the lane replays.
    assert!(
        ledger
            .attention_record(&o, &answer)
            .unwrap()
            .unwrap()
            .replayed
    );
    for input in [
        AttentionInput {
            round: Some(2),
            ..record(id, "sent_back")
        },
        record(id, "nudged"),
        record(id, "revived"),
    ] {
        ledger.attention_record(&o, &input).unwrap().unwrap();
    }
    // A second nudge on a stalled lane is a real repeat: its own key appends.
    let again = AttentionInput {
        idempotency_key: Some("nudge-2".into()),
        ..record(id, "nudged")
    };
    assert!(
        !ledger
            .attention_record(&o, &again)
            .unwrap()
            .unwrap()
            .replayed
    );
    // The same key on another lane is that lane's record, not a replay.
    let elsewhere = lane(&ledger);
    let there = AttentionInput {
        work: elsewhere,
        ..again.clone()
    };
    let there = ledger.attention_record(&o, &there).unwrap().unwrap();
    assert_eq!((there.replayed, there.work_id), (false, Some(elsewhere)));
    // A blank key is no key: after new lane activity the derived key appends.
    let blank = AttentionInput {
        idempotency_key: Some("  ".into()),
        ..record(elsewhere, "revived")
    };
    ledger.attention_record(&o, &blank).unwrap().unwrap();
    let item = ledger.work_get(elsewhere, common::AT).unwrap().unwrap();
    let update = UpdateInput {
        next_action: Some("resumed".into()),
        ..UpdateInput::default()
    };
    ledger
        .work_update(
            &actor("1"),
            elsewhere,
            &update,
            Some(&item.updated_at),
            None,
            false,
        )
        .unwrap()
        .unwrap();
    assert!(
        !ledger
            .attention_record(&o, &blank)
            .unwrap()
            .unwrap()
            .replayed
    );
    // A question and its answer keyed alike are two records.
    let asked = AttentionInput {
        reason: Some("question.scope".into()),
        idempotency_key: Some("q1".into()),
        ..record(id, "asked")
    };
    let asked = ledger.attention_record(&o, &asked).unwrap().unwrap();
    let answer = AttentionInput {
        answers: Some(asked.event_id),
        note: Some("cut it".into()),
        idempotency_key: Some("q1".into()),
        ..record(id, "answered")
    };
    assert!(
        !ledger
            .attention_record(&o, &answer)
            .unwrap()
            .unwrap()
            .replayed
    );
    let db = read_only(&path);
    assert_eq!(count(&db, ATTENTION), 11);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM events WHERE payload_json LIKE '%ghp_a%'"
        ),
        0
    );
    // Not lane work: the CAS stamp and work events are untouched.
    let after = ledger.work_get(id, common::AT).unwrap().unwrap().updated_at;
    assert_eq!(after, before);
    assert_eq!(ledger.work_events(id).unwrap().len(), lane_events);
    common::assert_consistent(&path);
}

#[test]
fn refusals_write_nothing() {
    let (_dir, path, ledger) = common::ledger();
    let o = actor("9");
    let id = lane(&ledger);
    let other = lane(&ledger);
    let refused = |input: AttentionInput, says: &str| {
        let r = ledger.attention_record(&o, &input).unwrap();
        assert!(
            matches!(&r, Err(Refusal::InvalidInput(m)) if m.contains(says)),
            "{says}: {r:?}"
        );
    };
    refused(record(id, "pinged"), "--type");
    refused(
        AttentionInput {
            by: "agent".into(),
            ..record(id, "nudged")
        },
        "--by",
    );
    refused(record(id, "asked"), "asked needs --reason");
    refused(
        AttentionInput {
            idempotency_key: Some("k".repeat(201)),
            ..record(id, "nudged")
        },
        "longer than 200",
    );
    refused(
        AttentionInput {
            reason: Some("question.scope".into()),
            ..record(id, "nudged")
        },
        "--reason goes with asked",
    );
    refused(record(id, "sent_back"), "--round");
    refused(
        AttentionInput {
            round: Some(1),
            ..record(id, "nudged")
        },
        "--round",
    );
    refused(
        AttentionInput {
            round: Some(0),
            ..record(id, "nudged")
        },
        "--round",
    );
    refused(record(id, "answered"), "answered needs");
    refused(
        AttentionInput {
            answers: Some(1),
            ..record(id, "nudged")
        },
        "answered only",
    );
    for note in ["two\nlines", "two\u{2028}lines", "  "] {
        refused(
            AttentionInput {
                note: Some(note.into()),
                ..record(id, "nudged")
            },
            "one non-blank line",
        );
    }
    // An answer must point at a question asked on the same lane.
    let asked = ledger
        .attention_record(
            &o,
            &AttentionInput {
                reason: Some("question.scope".into()),
                ..record(other, "asked")
            },
        )
        .unwrap()
        .unwrap();
    refused(
        AttentionInput {
            answers: Some(asked.event_id),
            note: Some("cut it".into()),
            ..record(id, "answered")
        },
        "not a question asked",
    );
    assert!(matches!(
        ledger.attention_record(&o, &record(99, "nudged")).unwrap(),
        Err(Refusal::NotFound { .. })
    ));
    // The write itself refuses a record without its type and handler.
    let bare = Mutation::Event {
        kind: EventKind::AttentionRecorded,
        lane_id: Some(id),
        spec_id: None,
        payload: Payload::default(),
    };
    assert!(matches!(
        ledger.apply(&o, None, common::AT, bare).unwrap(),
        Applied::Refused(Refusal::InvalidInput(m)) if m.contains("attention.recorded needs")
    ));
    assert_eq!(count(&read_only(&path), ATTENTION), 1);
}

#[test]
fn a_quiet_lanes_prompt_uses_up_no_resume() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open_and_migrate(&dir.path().join("ledger.db")).unwrap();
    let id = lane(&ledger);
    for (key, streak) in [("quiet:2026-01-01T00:00:00.000Z", 0), ("resume-0-1", 1)] {
        let input = AttentionInput {
            idempotency_key: Some(key.into()),
            ..record(id, "nudged")
        };
        ledger
            .attention_record(&actor("orch"), &input)
            .unwrap()
            .unwrap();
        assert_eq!(ledger.nudge_streak(id).unwrap().1, streak, "{key}");
    }
}

#[test]
fn a_yes_is_spent_with_the_first_event_or_the_write_is_refused_whole() {
    let (_dir, path, ledger) = common::ledger();
    let used = "SELECT count(*) FROM events WHERE idempotency_key = 'yes_used:7'";
    let all = "SELECT count(*) FROM events";
    let db = read_only(&path);
    let counts = || (count(&db, used), count(&db, all));
    let create = |ledger: &Ledger, at: &str, key: &str| {
        let applied = ledger.apply(&actor("1"), Some(key), at, common::create_lane(key));
        applied.unwrap()
    };
    let spends = |ledger: &Ledger| {
        let spend = Spend::new(vec![7], actor("1"));
        ledger.spend(Box::leak(Box::new(spend)));
    };

    spends(&ledger);
    let refused = create(&ledger, "today", "a");
    assert!(matches!(
        refused,
        Applied::Refused(Refusal::InvalidInput(_))
    ));
    assert_eq!(counts(), (0, 0), "a refused command leaves the yes");
    common::committed(create(&ledger, common::AT, "a"));
    assert_eq!(counts(), (1, 2));
    common::committed(create(&ledger, common::AT, "b"));
    assert_eq!(counts(), (1, 3), "the command's later events spend nothing");

    let second = Ledger::open(&path).unwrap();
    spends(&second);
    let Applied::Refused(Refusal::Conflict { message, .. }) = create(&second, common::AT, "c")
    else {
        panic!("a yes ran two commands");
    };
    assert!(message.contains("already used"), "{message}");
    assert_eq!(counts(), (1, 3));
}
