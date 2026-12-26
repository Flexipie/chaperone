//! The repo's orchestrator lease, and that its table is a fold of the log.

mod common;

use chaperone_core::ledger::Refusal;
use chaperone_core::queue::Level;
use common::{actor, assert_consistent};

#[test]
fn one_start_wins_and_the_log_rebuilds_the_rest() {
    let (_dir, path, ledger) = common::ledger();
    let a = actor("a");
    let start = |replaces: Option<&str>| {
        let started = ledger.orchestrator_start(&a, "o/r", replaces, "w").unwrap();
        started.map(|r| r.payload.rest["session"].as_str().unwrap().to_string())
    };
    assert!(matches!(start(None), Err(Refusal::InvalidInput(_))), "off");
    let on = ledger.level_set(&a, "o/r", Level::Watch, "/c", None, false);
    on.unwrap().unwrap();
    let first = start(None).unwrap();
    assert!(matches!(start(None), Err(Refusal::Conflict { .. })));
    let second = start(Some(&first)).unwrap();
    assert!(matches!(start(Some(&first)), Err(Refusal::Conflict { .. })));

    let told = ["queued:o/r#1:x".to_string()];
    let woken = |session: &str| {
        let written = ledger.orchestrator_woken(&a, "o/r", session, &told);
        written.unwrap().map(drop)
    };
    assert!(woken(&first).is_err());
    woken(&second).unwrap();
    let row = ledger.orchestrators().unwrap().remove(0);
    assert_eq!((row.session, row.starts), (Some(second), 2));
    assert_eq!(row.told, told);
    assert_consistent(&path);
}

#[test]
fn a_pause_holds_over_a_rebuild_until_the_newest_word_is_resume() {
    let (_dir, path, ledger) = common::ledger();
    let owner = actor("owner");
    let on = ledger.level_set(&owner, "o/r", Level::Watch, "/c", None, false);
    on.unwrap().unwrap();
    let start = ledger.orchestrator_start(&owner, "o/r", None, "w").unwrap();
    let mut orchestrator = actor("orchestrator");
    let session = &start.unwrap().payload.rest["session"];
    orchestrator.session = session.as_str().map(String::from);
    let limit = |who| ledger.queue_limit(who, None, 2, false).unwrap().map(drop);
    let pause = |on| ledger.orchestrator_pause(&owner, "O/r", on, false).unwrap();

    limit(&orchestrator).unwrap();
    pause(true).unwrap();
    ledger.rebuild().unwrap();
    assert!(matches!(
        limit(&orchestrator),
        Err(Refusal::Conflict { .. })
    ));
    limit(&owner).unwrap();
    ledger
        .orchestrator_prompted(&orchestrator, "o/r")
        .unwrap()
        .unwrap();
    assert!(pause(true).is_err());
    pause(false).unwrap();
    limit(&orchestrator).unwrap();
    let row = ledger.orchestrators().unwrap().remove(0);
    assert!(row.paused_at.is_none() && row.resumed_at.is_some());
    assert_consistent(&path);
}
