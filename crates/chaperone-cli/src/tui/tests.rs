use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::work::{ClaimInput, CreateInput};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{Event, KeyCode, KeyModifiers};
use serde_json::{Value, json};

use super::app::{Act, App, Dialog, Tab};
use super::data::{Job, Snapshot, snapshot};
use super::view;
use crate::cli::ActorArgs;
use crate::machines::Machines;

fn lane(work: i64, title: &str, agent: &str) -> Value {
    json!({"work_id": work, "key": format!("o/r#{work}"), "repo": "o/r", "title": title,
        "lane": "working", "step": "in review", "review_round": 2, "agent": agent,
        "last_activity_at": "2026-01-01T00:00:00.000Z", "model": "claude-sonnet-5-6",
        "account": "personal", "workspace": "w1", "tokens": 1_840_000})
}

fn question(work: i64, text: &str) -> Value {
    json!({"group": "question", "state": "open", "to": "owner", "id": work * 10, "work_id": work,
        "key": format!("o/r#{work}"), "repo": "o/r", "question": text, "options": ["a", "b"],
        "asked_at": "2026-01-01T00:00:00.000Z"})
}

fn ready(work: i64) -> Value {
    json!({"group": "ready", "state": "ready", "work_id": work, "key": format!("o/r#{work}"),
        "repo": "o/r", "title": "t", "pr": "o/r#9"})
}

fn on(machine: &str, mut row: Value) -> Value {
    row["machine"] = json!(machine);
    row
}

fn app(inbox: Vec<Value>, lanes: Vec<Value>) -> App {
    let mut app = App::default();
    app.load(Ok(Snapshot {
        inbox,
        lanes,
        ..Snapshot::default()
    }));
    app
}

fn press(app: &mut App, code: KeyCode) -> Option<Job> {
    app.on(Event::Key(code.into()))
}

fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| view::draw(f, app)).unwrap();
    let cells = terminal.backend().buffer().content();
    let row = |r: &[ratatui::buffer::Cell]| r.iter().map(|c| c.symbol()).collect();
    cells.chunks(width.into()).map(row).collect()
}

fn owner() -> ActorArgs {
    ActorArgs {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    }
}

#[test]
fn a_question_answered_elsewhere_keeps_the_typed_text_and_shows_the_first_answer() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let ledger = Ledger::open_and_migrate(&db).unwrap();
    let me = Actor {
        agent: Some("lane".into()),
        session: Some("s".into()),
    };
    let input = CreateInput {
        title: "t".into(),
        source: Some("manual".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let work = ledger
        .work_create(&me, &input, None, false)
        .unwrap()
        .unwrap();
    let work = serde_json::to_value(work).unwrap()["id"].as_i64().unwrap();
    let claim = ClaimInput::default();
    ledger
        .work_claim(&me, work, &claim, None, false)
        .unwrap()
        .unwrap();
    let ask = chaperone_core::checks::AttentionInput {
        work,
        kind: "asked".into(),
        by: "owner".into(),
        reason: Some("question.product".into()),
        note: Some("which?".into()),
        ..Default::default()
    };
    ledger.attention_record(&me, &ask).unwrap().unwrap();
    let machines = Machines::load(&db).unwrap();
    let mut app = App::of(&machines.machine);
    app.load(snapshot(&ledger, &machines, &db, None, None).map_err(|_| "read".into()));

    press(&mut app, KeyCode::Char('a'));
    app.on(Event::Paste("mine".into()));
    let job = press(&mut app, KeyCode::Enter).unwrap();
    let Job::Answer { id, .. } = job else {
        panic!("{job:?}");
    };
    let read_only = Job::Answer {
        machine: None,
        id,
        text: "x".into(),
    }
    .run(&db, &owner(), true);
    assert!(read_only.unwrap_err().contains("answer"));
    let merge = Job::Merge {
        work,
        head: "abc1234".into(),
    }
    .run(&db, &owner(), true);
    assert!(merge.unwrap_err().contains("merge"));
    assert!(ledger.questions(None).unwrap()[0].answer.is_none());

    let first = Actor {
        agent: Some("owner".into()),
        session: Some("phone".into()),
    };
    ledger
        .question_answer(&first, None, id, "theirs")
        .unwrap()
        .unwrap();
    app.done(false, job.run(&db, &owner(), false));
    let shown = screen(&mut app, 100, 40).join("\n");
    assert!(shown.contains("theirs"), "{shown}");
    assert!(shown.contains("❯ mine"), "{shown}");
}

#[test]
fn a_lane_that_leaves_moves_the_selection_and_its_open_page_says_so() {
    let lanes = |ids: &[i64]| {
        ids.iter()
            .map(|n| lane(*n, "t", "idle"))
            .collect::<Vec<_>>()
    };
    let mut app = app(vec![question(1, "q")], lanes(&[1, 2, 3]));
    app.tab = Tab::Lanes;
    press(&mut app, KeyCode::End);
    assert_eq!(app.work(), Some(3));
    app.load(Ok(Snapshot {
        inbox: vec![],
        lanes: lanes(&[2, 3]),
        ..Snapshot::default()
    }));
    assert_eq!(app.work(), Some(3), "the same lane stays selected");
    press(&mut app, KeyCode::Enter);
    let page = Some((3, Err("work item 3 not found".into())));
    app.load(Ok(Snapshot {
        inbox: vec![],
        page,
        ..Snapshot::default()
    }));
    assert!(
        screen(&mut app, 80, 24)
            .join("")
            .contains("work item 3 not found")
    );
    for key in ['a', 'm', 'g'] {
        assert_eq!(press(&mut app, KeyCode::Char(key)), None);
    }
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.work(), None);
    assert!(
        screen(&mut app, 80, 24)
            .join("")
            .contains("No lane is running")
    );
}

#[test]
fn a_failed_read_keeps_the_rows_and_never_says_nothing_needs_you() {
    let mut app = App::default();
    app.load(Err("database is locked".into()));
    let shown = screen(&mut app, 80, 24).join("");
    assert!(shown.contains("database is locked") && !shown.contains("Nothing needs you"));
    app.load(Ok(Snapshot {
        inbox: vec![question(1, "keep it?")],
        lanes: vec![],
        ..Snapshot::default()
    }));
    app.load(Err("database is locked".into()));
    let shown = screen(&mut app, 100, 24).join("");
    assert!(
        shown.contains("keep it?") && shown.contains("database is locked"),
        "{shown}"
    );
}

#[test]
fn every_column_fits_80_and_a_tiny_screen_does_not_panic() {
    let title = "東京の住所を一行で表示する、とても長い題名です";
    let mut app = app(
        vec![question(2, title)],
        vec![on("local", lane(1, title, "idle")), lane(2, "t", "idle")],
    );
    app.tab = Tab::Lanes;
    app.host = "a-host-name".into();
    let rows = screen(&mut app, 80, 24);
    for name in [
        "LANE", "TITLE", "STEP", "LAST", "MODEL", "ACCOUNT", "MACHINE", "TOKENS",
    ] {
        assert!(rows[2].contains(name), "{name}: {}", rows[2]);
    }
    let row = rows.iter().find(|r| r.contains("#1")).unwrap();
    for value in [
        "東 京",
        "…",
        "review 2",
        "sonnet-5-6",
        "personal",
        "a-host…",
        "1.8M",
    ] {
        assert!(row.contains(value), "{value}: {row}");
    }
    for key in ['1', '2', 'a', '?', '/'] {
        for (width, height) in [(20, 5), (1, 1), (80, 3)] {
            press(&mut app, KeyCode::Char(key));
            screen(&mut app, width, height);
            press(&mut app, KeyCode::Enter);
            screen(&mut app, width, height);
            press(&mut app, KeyCode::Esc);
        }
    }
}

#[test]
fn only_a_working_lane_moves() {
    let mut app = app(
        vec![],
        vec![lane(1, "idle one", "idle"), lane(2, "busy one", "working")],
    );
    app.tab = Tab::Lanes;
    let before = screen(&mut app, 80, 24);
    app.frame += 1;
    let after = screen(&mut app, 80, 24);
    let changed: Vec<_> = before.iter().zip(&after).filter(|(a, b)| a != b).collect();
    assert_eq!(changed.len(), 1);
    assert!(changed[0].0.contains("busy one"));
    assert!(app.moves());
    app.load(Ok(Snapshot {
        inbox: vec![],
        lanes: vec![lane(1, "t", "idle")],
        ..Snapshot::default()
    }));
    assert!(!app.moves());
}

#[test]
fn control_characters_from_a_lane_never_reach_the_terminal() {
    let bad = "one\u{1b}[31m\ntwo\u{7}\u{2028}three";
    let mut app = app(vec![question(1, bad)], vec![lane(1, bad, "idle")]);
    for tab in [Tab::Inbox, Tab::Lanes] {
        app.tab = tab;
        let shown = screen(&mut app, 160, 24).join("");
        assert!(!shown.contains(|c: char| c.is_control() || c == '\u{2028}'));
        assert!(shown.contains("one [31m two"), "{shown}");
    }
}

#[test]
fn a_merge_needs_its_confirm_key_and_names_the_commit_shown() {
    let mut held = lane(1, "t", "idle");
    held["handoff"] = json!({"handoff": {"commit": "abc1234def"}});
    let mut app = app(vec![ready(1)], vec![held]);
    assert_eq!(press(&mut app, KeyCode::Char('m')), None);
    assert!(screen(&mut app, 80, 24).join("").contains("abc1234"));
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.dialog, Some(Dialog::Merge { .. })));
    press(&mut app, KeyCode::Esc);
    assert_eq!(press(&mut app, KeyCode::Char('y')), None);
    press(&mut app, KeyCode::Char('m'));
    let merge = Job::Merge {
        work: 1,
        head: "abc1234def".into(),
    };
    assert_eq!(press(&mut app, KeyCode::Char('y')), Some(merge));
}

/// The terminal's answer comes as keys, and `r` and `g` are keys here too.
#[test]
fn the_background_answer_presses_no_key() {
    let mut app = app(vec![], vec![lane(1, "t", "idle")]);
    let alt = |c| ratatui::crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
    let plain = app.theme.selected();
    app.on(Event::Key(alt(']')));
    for c in "11;rgb:2828/2828/2828".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    app.on(Event::Key(alt('\\')));
    assert_ne!(app.theme.selected(), plain);
    assert_eq!((app.repo.as_deref(), app.tab), (None, Tab::Inbox));
    assert!(app.offers(Act::Filter));
}

#[test]
fn only_what_a_lane_waits_for_stands_beside_its_title() {
    let mut stale = lane(1, "one", "working");
    stale["next_action"] = json!("step 3: plan");
    let mut waits = lane(2, "two", "idle");
    waits["next_action"] = json!("waiting for PR 9");
    let mut app = app(
        vec![question(3, "which?")],
        vec![stale.clone(), waits, lane(3, "t", "idle")],
    );
    app.tab = Tab::Lanes;
    let shown = screen(&mut app, 200, 24).join("");
    assert!(shown.contains("waiting for PR 9") && shown.contains("which?"));
    assert!(!shown.contains("step 3: plan"));
    app.load(Ok(Snapshot {
        inbox: vec![],
        lanes: vec![stale],
        ..Snapshot::default()
    }));
    assert!(!screen(&mut app, 200, 24).join("").contains("WAITS FOR"));
}

#[test]
fn a_long_inbox_row_takes_a_second_line_only_where_there_is_room() {
    let long = |n: i64| question(n, &format!("{} end{n}", "word ".repeat(14)));
    let mut app = app(vec![long(1), long(2)], vec![]);
    let list = |rows: &[String]| {
        rows.iter()
            .map(|r| r.chars().take(66).collect())
            .collect::<Vec<String>>()
            .join("\n")
    };
    let tall = list(&screen(&mut app, 120, 30));
    assert!(tall.contains("end1") && tall.contains("end2"), "{tall}");
    let short = list(&screen(&mut app, 120, 8));
    assert!(short.contains("end1") && !short.contains("end2"), "{short}");
    let full = list(&screen(&mut app, 120, 7));
    assert!(!full.contains("end1") && full.contains("r#2"), "{full}");
    let at = tall.lines().position(|r| r.contains("end2")).unwrap() as u16;
    screen(&mut app, 120, 30);
    let hit = app
        .hits
        .iter()
        .find(|(area, _)| area.contains((5, at).into()));
    assert_eq!(hit.map(|h| h.1), Some(Act::Row(1)));
}

#[test]
fn a_late_jump_never_ends_a_running_merge() {
    let mut app = app(vec![ready(1)], vec![lane(1, "t", "idle")]);
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Char('y'));
    app.done(true, Err("no answer in 10s".into()));
    assert!(app.busy && app.error.is_none());
    app.done(true, Ok("Herdr shows its terminal".into()));
    assert!(app.busy && matches!(app.dialog, Some(Dialog::Merge { .. })));
}

#[test]
fn a_ready_lane_with_a_question_merges_from_its_page() {
    let mut asked = question(1, "for the orchestrator?");
    asked["to"] = json!("orchestrator");
    let mut app = app(vec![asked, ready(1)], vec![lane(1, "t", "idle")]);
    app.page = Some(1);
    press(&mut app, KeyCode::Char('m'));
    assert!(matches!(app.dialog, Some(Dialog::Merge { .. })));
}

#[test]
fn a_long_merge_case_hides_neither_the_commit_nor_the_warning() {
    let mut held = lane(1, "t", "idle");
    held["handoff"] = json!({"handoff": {"commit": "abc1234def",
        "brief": {"merge_case": "word ".repeat(400), "check_by_hand": ["the last check"]}}});
    let mut app = app(vec![ready(1)], vec![held]);
    press(&mut app, KeyCode::Char('m'));
    let shown = screen(&mut app, 80, 24).join("");
    for part in ["abc1234", "cannot be undone", "↓ more"] {
        assert!(shown.contains(part), "no {part}");
    }
    for _ in 0..30 {
        press(&mut app, KeyCode::Down);
        screen(&mut app, 80, 24);
    }
    assert!(screen(&mut app, 80, 24).join("").contains("the last check"));
}

#[test]
fn a_queue_stop_names_its_repo_or_the_queue() {
    let stop = |repo: Value, why: &str| json!({"group": "queue", "state": "not starting", "repo": repo, "key": null, "why": why});
    let stops = vec![
        stop(json!("o/shop"), "at the cap"),
        stop(json!(null), "no agent"),
    ];
    let shown = screen(&mut app(stops, vec![]), 120, 24).join("\n");
    assert!(
        shown.contains("! shop") && shown.contains("! queue"),
        "{shown}"
    );
    assert!(!shown.contains("null"), "{shown}");
}

#[test]
fn an_orchestrator_that_restarts_is_no_queue_stop() {
    let row = json!({"group": "queue", "state": "restarting", "repo": "o/shop", "why": "3 times"});
    let shown = screen(&mut app(vec![row], vec![]), 120, 24).join("\n");
    assert!(shown.contains("Orchestrator restarting"), "{shown}");
    assert!(!shown.contains("Not started"), "{shown}");
}

#[test]
fn the_selection_stays_on_a_lane_that_goes_from_stuck_to_ready() {
    let mut stuck = [2, 3, 4].map(ready);
    for row in &mut stuck {
        (row["group"], row["state"]) = (json!("blocked"), json!("blocked"));
    }
    let [b, c, d] = stuck;
    let mut app = app(vec![ready(1), b.clone(), c, d.clone()], vec![]);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.work(), Some(3));
    app.load(Ok(Snapshot {
        inbox: vec![ready(1), ready(3), b, d],
        lanes: vec![],
        ..Snapshot::default()
    }));
    assert_eq!(app.work(), Some(3));
}

#[test]
fn the_same_work_id_on_two_machines_is_two_lanes() {
    let far = |mut row: Value| {
        row["age_secs"] = json!(120);
        on("server", row)
    };
    let mut app = App::of("laptop");
    let read = json!({"server": {"status": "kept", "error": null, "age_secs": 120}});
    let item = json!({"key": "o/r#7", "repo": "o/r", "waiting": "the machine's limit"});
    app.load(Ok(Snapshot {
        inbox: vec![far(question(1, "far?")), on("laptop", ready(1))],
        lanes: vec![
            on("laptop", lane(1, "near", "idle")),
            far(lane(1, "distant", "idle")),
        ],
        queue: vec![on("laptop", item.clone()), far(item)],
        read: [read.clone(), read.clone(), read],
        page: None,
    }));
    let shown = screen(&mut app, 120, 24).join("\n");
    for part in [
        "server:r#1",
        "distant",
        "server, read 2m ago",
        "live, server 2m ago",
    ] {
        assert!(shown.contains(part), "no {part}: {shown}");
    }
    for key in [KeyCode::Enter, KeyCode::Char('m'), KeyCode::Char('g')] {
        assert_eq!(press(&mut app, key), None);
        assert!(app.page.is_none() && app.dialog.is_none());
        assert!(matches!(&app.toast, Some((Err(why), _)) if why.contains("on server")));
    }
    press(&mut app, KeyCode::Char('2'));
    press(&mut app, KeyCode::Char('a'));
    assert!(app.dialog.is_none(), "the near lane asks nothing");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::Char('x'));
    let answer = Job::Answer {
        machine: Some("server".into()),
        id: 10,
        text: "x".into(),
    };
    assert_eq!(press(&mut app, KeyCode::Enter), Some(answer));
    app.done(false, Ok("Answered".into()));
    press(&mut app, KeyCode::Char('3'));
    let shown = screen(&mut app, 80, 24).join("\n");
    assert!(
        shown.contains(" laptop  1") && shown.contains(" server, read 2m ago  1"),
        "{shown}"
    );
}

#[test]
fn an_unread_machine_never_leaves_nothing_needs_you() {
    let mut app = App::default();
    let read = json!({"server": {"status": "error", "error": "no route", "age_secs": null}});
    app.load(Ok(Snapshot {
        read: [read, json!(null), json!(null)],
        ..Snapshot::default()
    }));
    let shown = screen(&mut app, 100, 24).join("\n");
    assert!(
        shown.contains("not every machine was read") && shown.contains("no route"),
        "{shown}"
    );
}
