//! The repo's orchestrator lease, and that its table is a fold of the log.

mod common;

use chaperone_core::checks::{AskInput, AttentionInput};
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

/// (case lane-readers-skip-it)
#[test]
fn a_repos_question_is_on_no_lane_and_waits_until_its_command_ran() {
    let (_dir, path, ledger) = common::ledger();
    let mut owner = actor("owner");
    owner.agent = Some("owner".into());
    let on = ledger.level_set(&owner, "o/r", Level::Watch, "/c", None, false);
    on.unwrap().unwrap();
    let start = ledger.orchestrator_start(&owner, "o/r", None, "w").unwrap();
    let mut orchestrator = actor("orchestrator");
    orchestrator.agent = Some("orchestrator".into());
    let session = &start.unwrap().payload.rest["session"];
    orchestrator.session = session.as_str().map(String::from);
    let input = AttentionInput {
        repo: Some("O/r".into()),
        kind: "asked".into(),
        by: "owner".into(),
        reason: Some("question.scope".into()),
        note: Some("Four?".into()),
        act: Some("`queue limit 4`".into()),
        ask: Some(AskInput {
            recommendation: "yes".into(),
            checked: Some("c".into()),
            blocks: "all".into(),
            ..AskInput::default()
        }),
        ..AttentionInput::default()
    };
    let ask = || {
        let asked = ledger.attention_record(&orchestrator, &input).unwrap();
        asked.unwrap()
    };
    let asked = ask();
    assert!(ask().replayed);
    let id = asked.event_id;
    let open = || ledger.questions(None).unwrap();
    assert_eq!(
        (open()[0].work_id, open()[0].repo.as_deref()),
        (None, Some("o/r"))
    );
    let of_a_lane = ledger.questions(Some((1, &orchestrator))).unwrap();
    assert!(of_a_lane.is_empty());

    let answered = ledger.question_answer(&owner, None, id, "yes", None, None);
    assert_eq!(answered.unwrap().unwrap().work_id, None);
    assert!(open()[0].answer.as_ref().unwrap().unread);
    let again = ledger.question_answer(&owner, None, id, "no", None, None);
    assert!(matches!(again.unwrap(), Err(Refusal::Conflict { .. })));

    ledger.repo_answer_used(&owner, id).unwrap();
    assert!(open().is_empty());
    let used = ledger.asked_by(&orchestrator).unwrap().remove(0);
    assert_eq!(used.over.as_deref(), Some("was already used"));
    assert!(!ask().replayed, "the next is asked anew");
    ledger.repo_answer_used(&owner, 1).unwrap();
    assert_eq!(open().len(), 1, "a question of no repo marks nothing");
    ledger.rebuild().unwrap();
    assert_consistent(&path);
}
