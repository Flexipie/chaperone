//! The owner's words on the events of the command they approve (#577).

use chaperone_core::checks::RECHECK_WAIVER;
use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::said::Said;
use chaperone_core::work::CreateInput;

fn said(act: &str, named: bool) -> Said {
    Said {
        words: "yes".into(),
        act: act.into(),
        message: "m1".into(),
        typed_at: "2026-12-26T10:00:00.000Z".into(),
        named,
        agent: Some("orchestrator".into()),
        session: Some("orch".into()),
        chat: "chat".into(),
    }
}

/// (case reuse)
#[test]
fn one_message_approves_one_command() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    Ledger::open_and_migrate(&db).unwrap();
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let lane = CreateInput {
        title: "t".into(),
        source: Some("manual".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let recheck = |ledger: &Ledger, why: &str| {
        let head = "a".repeat(40);
        let waived = ledger.limit_waive(&owner, 1, &head, RECHECK_WAIVER, None, why);
        waived.unwrap().map_err(|r| r.to_string())
    };
    let with = |act: &str, named: bool| {
        let ledger = Ledger::open(&db).unwrap();
        ledger.approve_with(said(act, named));
        ledger
    };
    let ledger = Ledger::open(&db).unwrap();
    ledger
        .work_create(&owner, &lane, None, false)
        .unwrap()
        .unwrap();

    let first = with("a recheck", false);
    let event = recheck(&first, "one").unwrap();
    assert_eq!(event.payload.rest["said"]["words"], "yes");
    recheck(&first, "the same command's second event").unwrap();

    for (act, named) in [
        ("a recheck", false),
        ("a recheck", true),
        ("another", false),
    ] {
        let why = recheck(&with(act, named), act).unwrap_err();
        assert!(why.contains("used already, for: a recheck"), "{why}");
    }
    recheck(&with("another", true), "the message names it too").unwrap();
}
