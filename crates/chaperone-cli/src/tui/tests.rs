use std::path::Path;
use std::sync::Arc;

use chaperone_core::ledger::{Actor, Evidence, Ledger};
use chaperone_core::queue::{Level, QueueAdd};
use chaperone_core::work::{ClaimInput, CreateInput};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::style::{Color, Modifier};
use serde_json::{Value, json};

use super::app::{Act, App, Dialog, Step, Tab, item, lane_id};
use super::data::{
    Binary, Job, Read, Snapshot, keep_known, lasted, local, says, snapshot, tell_orchestrator,
};
use super::view;
use crate::cli::ActorArgs;
use crate::issues::ISSUES;
use crate::lane::started;
use crate::machines::Machines;
use crate::merge::SESSION_MARKERS;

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

fn state(repos: Value) -> Value {
    let auto = repos.as_object().unwrap().keys();
    let levels: Value = auto.map(|r| (r.clone(), json!("auto"))).collect();
    json!({"running": [], "limits": {"machine": 4, "repos": {}}, "repos": repos, "levels": levels,
        "paused": false})
}

fn rows(inbox: Vec<Value>, lanes: Vec<Value>) -> Snapshot {
    Snapshot {
        inbox,
        lanes,
        state: state(json!({})),
        ..Snapshot::default()
    }
}

fn app(inbox: Vec<Value>, lanes: Vec<Value>) -> App {
    let mut app = App::default();
    app.tab = Tab::Inbox;
    app.load(Ok(rows(inbox, lanes)));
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
        ask: Some(chaperone_core::checks::AskInput {
            recommendation: "blue".into(),
            checked: Some("the code".into()),
            options: Vec::new(),
            blocks: "all".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    ledger.attention_record(&me, &ask).unwrap().unwrap();
    let machines = Machines::load(&db).unwrap();
    let mut app = App::of(&machines.machine);
    app.tab = Tab::Inbox;
    app.load(
        snapshot(&ledger, &machines, &db, None, None, &Default::default())
            .map_err(|_| "read".into()),
    );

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
        machine: None,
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
        .question_answer(&first, None, id, "theirs", None, None)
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
    assert_eq!(app.at(), Some(("", 3)));
    app.load(Ok(rows(vec![], lanes(&[2, 3]))));
    assert_eq!(app.at(), Some(("", 3)), "the same lane stays selected");
    press(&mut app, KeyCode::Enter);
    let page = Some((3, Err("work item 3 not found".into())));
    app.load(Ok(Snapshot {
        page,
        ..rows(vec![], vec![])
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
    assert_eq!(app.at(), None);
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
    app.load(Ok(rows(vec![question(1, "keep it?")], vec![])));
    app.load(Err("database is locked".into()));
    let shown = screen(&mut app, 100, 24).join("");
    assert!(
        shown.contains("keep it?") && shown.contains("database is locked"),
        "{shown}"
    );
}

#[test]
fn only_another_binary_in_its_place_is_news_and_it_stays_on_the_screen() {
    let dir = tempfile::tempdir().unwrap();
    let (path, new) = (dir.path().join("chaperone"), dir.path().join("new"));
    std::fs::write(&path, "one").unwrap();
    let binary = Binary::at(path.clone()).unwrap();
    assert!(!binary.replaced());
    std::fs::write(&new, "two").unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(!binary.replaced(), "an install under way");
    std::fs::rename(&new, &path).unwrap();
    assert!(binary.replaced());

    let mut app = app(vec![], vec![]);
    let says = |app: &mut App| {
        let shown = screen(app, 80, 24).join("");
        shown.contains("A newer chaperone is installed: q quits, then run chaperone again")
    };
    assert!(!says(&mut app));
    app.replaced = true;
    assert!(says(&mut app));
    app.done(true, Ok("Answered".into()));
    assert!(!says(&mut app), "what an action said comes first");
    app.toast = None;
    assert!(says(&mut app));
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
        "LANE", "TITLE", "STEP", "LAST", "RUN", "MODEL", "MACHINE", "NEW TOK",
    ] {
        assert!(rows[2].contains(name), "{name}: {}", rows[2]);
    }
    let row = rows.iter().find(|r| r.contains("#1")).unwrap();
    for value in ["東 京", "…", "review 2", "sonnet-5-6", "a-host…", "1.8M"] {
        assert!(row.contains(value), "{value}: {row}");
    }
    for key in ['1', '2', '3', '4', 'a', 'n', '?', '/'] {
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
fn start_total_and_account_come_back_in_one_order_and_the_title_keeps_its_width() {
    let mut new = lane(1, "one", "idle");
    new["started_at"] = json!("2026-01-01T12:00:00.000Z");
    new["cache_read_tokens"] = json!(1_300_000_000);
    new["total_tokens"] = json!(1_301_840_000);
    // An older chaperone's row has `tokens` alone.
    let mut app = app(vec![], vec![new, lane(2, "two", "idle")]);
    app.tab = Tab::Lanes;
    let day = local("2026-01-01T12:00:00.000Z");
    let ran = lasted("2026-01-01T12:00:00.000Z", None);
    let optional = ["TOTAL", "STARTED", "ACCOUNT"];
    for (width, back) in [(80, 0), (90, 1), (100, 2), (120, 3), (160, 3)] {
        let shown = screen(&mut app, width, 40);
        let head = shown[2].clone();
        for name in [
            "LANE", "TITLE", "STEP", "LAST", "RUN", "MODEL", "MACHINE", "NEW TOK",
        ] {
            assert!(head.contains(name), "{width}, {name}: {head}");
        }
        let there = optional.map(|name| head.contains(name));
        assert_eq!(there, [0, 1, 2].map(|n| n < back), "{width}: {head}");
        // 22 is what 80 columns gave the title of these rows before RUN came.
        let title = head.find("STEP").unwrap() - head.find("TITLE").unwrap();
        assert!(title >= 22, "{width}: {title}");

        let row = |key: &str| shown.iter().find(|r| r.contains(key)).unwrap().clone();
        let (one, two) = (row("#1 "), row("#2 "));
        assert!(one.contains(&ran) && one.contains("1.8M"), "{width}: {one}");
        assert_eq!(one.contains("1301.8M"), back > 0, "{width}: {one}");
        assert_eq!(one.contains(&day), back > 1, "{width}: {one}");
        let dashes = two.split_whitespace().filter(|w| *w == "-").count();
        assert_eq!(dashes, 1 + back.min(2), "{width}: {two}");
        assert!(two.contains("1.8M"), "{width}: {two}");

        let all = shown.join("\n");
        for part in [
            format!("{day}, running {ran}"),
            "1.8M new, 1300.0M read from cache".into(),
            "personal".into(),
        ] {
            assert!(all.contains(&part), "{width}, no {part}: {all}");
        }
    }
}

#[test]
fn a_run_time_fits_its_column_and_ends_with_the_lane() {
    let start = "2026-03-01T00:00:00.000Z";
    for (end, said) in [
        ("2026-03-01T00:59:59.000Z", "59m"),
        ("2026-03-01T01:00:00.000Z", "1h00"),
        ("2026-03-02T23:59:00.000Z", "47h59"),
        ("2026-03-03T00:00:00.000Z", "2d0h"),
        ("2026-03-10T23:59:00.000Z", "9d23h"),
        ("2026-03-11T00:00:00.000Z", "10d"),
        ("2026-02-28T00:00:00.000Z", "0m"),
    ] {
        assert_eq!(lasted(start, Some(end)), said);
    }
    assert_eq!((lasted("", None), local("")), ("-".into(), "-".into()));

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let ledger = Ledger::open_and_migrate(&db).unwrap();
    let me = Actor {
        agent: Some("lane".into()),
        session: Some("s".into()),
    };
    let input = CreateInput {
        title: "t".into(),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    ledger
        .work_create(&me, &input, Some(start), false)
        .unwrap()
        .unwrap();
    let claim = ClaimInput::default();
    ledger
        .work_claim(&me, 1, &claim, Some(start), false)
        .unwrap()
        .unwrap();
    let mut story = ledger
        .lane_story("1", &ledger.now().unwrap(), &Evidence::beside(&db))
        .unwrap()
        .unwrap();
    let says = |story: &_| started(story, str::to_string);
    assert!(says(&story).starts_with(&format!("{start}, running ")));
    story.item.status = "done".into();
    story.item.updated_at = "2026-03-01T03:00:00.000Z".into();
    assert_eq!(says(&story), format!("{start}, ran 3h00"));
    story.page.merged_at = Some("2026-03-01T02:30:00.000Z".into());
    story.taken_over_at = Some("then".into());
    assert_eq!(says(&story), format!("{start}, ran 2h30, taken over then"));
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
    app.load(Ok(rows(vec![], vec![lane(1, "t", "idle")])));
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
    app.dialog = Some(Dialog::Help);
    at(&screen(&mut app, 80, 40), "merge the PR (↵ confirms)");
    app.dialog = None;
    assert_eq!(press(&mut app, KeyCode::Char('m')), None);
    assert!(screen(&mut app, 80, 24).join("").contains("abc1234"));
    assert!(screen(&mut app, 80, 24).join("").contains("↵ merge"));
    assert_eq!(press(&mut app, KeyCode::Char('y')), None);
    assert!(matches!(app.dialog, Some(Dialog::Merge { .. })));
    press(&mut app, KeyCode::Esc);
    assert_eq!(press(&mut app, KeyCode::Char('y')), None);
    press(&mut app, KeyCode::Char('m'));
    let merge = Job::Merge {
        machine: None,
        work: 1,
        head: "abc1234def".into(),
    };
    assert_eq!(press(&mut app, KeyCode::Enter), Some(merge));
}

/// (case ui-approve)
#[test]
fn a_in_the_merge_dialog_approves_the_commit_shown() {
    let name = "tui::tests::a_in_the_merge_dialog_approves_the_commit_shown";
    if std::env::var_os("CHAPERONE_TEST_APPROVE").is_none() {
        let mut again = std::process::Command::new(std::env::current_exe().unwrap());
        again.args(["--exact", name]);
        again.env("CHAPERONE_TEST_APPROVE", "1");
        for var in ["DAISY_AGENT", "DAISY_SESSION"]
            .into_iter()
            .chain(SESSION_MARKERS)
        {
            again.env_remove(var);
        }
        let out = again.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        return;
    }
    let head = "a".repeat(40);
    let mut held = lane(1, "t", "idle");
    held["handoff"] = json!({"handoff": {"commit": head}});
    let mut app = app(vec![ready(1)], vec![held]);
    press(&mut app, KeyCode::Char('m'));
    assert!(
        screen(&mut app, 80, 24)
            .join("")
            .contains("a let the orchestrator merge")
    );
    let job = press(&mut app, KeyCode::Char('a')).unwrap();
    let approve = || Job::Approve {
        machine: None,
        work: 1,
        head: head.clone(),
    };
    assert_eq!(job, approve());
    assert_eq!(press(&mut app, KeyCode::Char('a')), None, "it is under way");

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let ledger = Ledger::open_and_migrate(&db).unwrap();
    let me = Actor {
        agent: Some("lane".into()),
        session: Some("s".into()),
    };
    let new = CreateInput {
        title: "t".into(),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    ledger.work_create(&me, &new, None, false).unwrap().unwrap();
    let claim = ClaimInput::default();
    let claimed = ledger.work_claim(&me, 1, &claim, None, false);
    claimed.unwrap().unwrap();
    let handoff = json!({"summary": "s", "commit": head, "pull_request": "o/r#9"});
    let handoff = serde_json::from_value(handoff).unwrap();
    let handed = ledger.work_handoff(&me, 1, &handoff, None, None, false);
    handed.unwrap().unwrap();

    let approved = || ledger.merge_approved(1, "o/r#9", &head).unwrap();
    let refused = approve().run(&db, &owner(), true).unwrap_err();
    assert!(refused.contains("approve") && !approved(), "{refused}");
    let said = job.run(&db, &ActorArgs::default(), false).unwrap();
    assert!(said.contains("Approved aaaaaaa") && approved(), "{said}");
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
    app.load(Ok(rows(vec![], vec![stale])));
    assert!(!screen(&mut app, 200, 24).join("").contains("WAITS FOR"));
}

#[test]
fn a_lane_behind_its_own_check_shows_as_working() {
    let mut behind = lane(1, "one", "idle");
    behind["running_check"] = json!("verify");
    behind["why"] = json!("its verify is running");
    let mut app = app(vec![], vec![behind]);
    app.tab = Tab::Lanes;
    let shown = screen(&mut app, 200, 24).join("");
    assert!(shown.contains("its verify is running") && !shown.contains("○"));
    assert!(app.moves());
}

fn list_of(rows: &[String]) -> String {
    let rule = |r: &String| r.starts_with("──");
    let body = &rows[2..rows.len() - 2];
    let end = body.iter().position(rule).unwrap_or(body.len());
    body[..end].join("\n")
}

#[test]
fn a_long_inbox_row_takes_a_second_line_only_where_there_is_room() {
    let long = |n: i64| question(n, &format!("{} end{n}", "word ".repeat(30)));
    let mut app = app(vec![long(1), long(2)], vec![]);
    let tall = list_of(&screen(&mut app, 120, 30));
    assert!(tall.contains("end1") && tall.contains("end2"), "{tall}");
    let at = tall.lines().position(|r| r.contains("end2")).unwrap() as u16 + 2;
    let hit = app
        .hits
        .iter()
        .find(|(area, _)| area.contains((5, at).into()));
    assert_eq!(hit.map(|h| h.1), Some(Act::Row(1)));
    let short = list_of(&screen(&mut app, 120, 12));
    assert!(short.contains("r#1") && short.contains("r#2"), "{short}");
    assert!(!short.contains("end") && short.contains('…'), "{short}");
}

#[test]
fn a_late_jump_never_ends_a_running_merge() {
    let mut app = app(vec![ready(1)], vec![lane(1, "t", "idle")]);
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Enter);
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
    app.page = Some((String::new(), 1));
    press(&mut app, KeyCode::Char('m'));
    assert!(matches!(app.dialog, Some(Dialog::Merge { .. })));
}

#[test]
fn a_long_merge_case_hides_neither_the_commit_nor_the_warning() {
    let mut held = lane(1, "t", "idle");
    held["handoff"] = json!({"handoff": {"commit": "abc1234def",
        "brief": {"merge_case": "word ".repeat(400)}}});
    let mut row = ready(1);
    row["card"] = json!({"problem": "p", "solution": "s", "effects": {},
        "steps": [{"what": "the last check", "when": "after", "deadline": null}]});
    let mut app = app(vec![row], vec![held]);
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
fn a_repo_line_asks_for_nothing_and_is_not_its_repos_other_row() {
    let repo = json!({"group": "repo", "state": "looked after", "repo": "o/shop", "level": "auto",
        "why": "at auto, orchestrator idle"});
    let mut quiet = app(vec![repo.clone()], vec![]);
    assert_eq!(quiet.count(Tab::Inbox), 0);
    let shown = screen(&mut quiet, 80, 24).join("\n");
    for text in [
        "Nothing needs you",
        "Looked after",
        "runs by itself, all quiet",
    ] {
        assert!(shown.contains(text), "{text}: {shown}");
    }
    let why = json!({"group": "queue", "state": "not woken", "repo": "o/shop", "why": "no timer"});
    quiet.load(Ok(rows(vec![why, repo], vec![])));
    assert_eq!((quiet.selected(), quiet.count(Tab::Inbox)), (1, 1));
    let shown = screen(&mut quiet, 80, 24).join("\n");
    assert!(shown.contains("Orchestrator not woken"), "{shown}");
    assert!(!shown.contains("Nothing needs you"), "{shown}");
}

#[test]
fn a_ready_lane_says_when_it_merges_first() {
    let mut first = ready(1);
    first["order"] = json!("merge this first, before o/r#2: w");
    let shown = screen(&mut app(vec![first, ready(2)], vec![]), 160, 30);
    let said = shown.iter().filter(|l| l.contains("merge this first"));
    assert_eq!(said.count(), 2, "its row and its details: {shown:#?}");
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
    assert_eq!(app.at(), Some(("", 3)));
    app.load(Ok(rows(vec![ready(1), ready(3), b, d], vec![])));
    assert_eq!(app.at(), Some(("", 3)));
}

#[test]
fn the_same_work_id_on_two_machines_is_two_lanes() {
    let far = |mut row: Value| {
        row["age_secs"] = json!(120);
        on("server", row)
    };
    let mut app = App::of("laptop");
    app.tab = Tab::Inbox;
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
        state: Value::Null,
        ..Snapshot::default()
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

fn queued(key: &str, waiting: Option<&str>) -> Value {
    json!({"key": key, "repo": "o/r", "label": "basket", "after": [], "waiting": waiting,
        "added_at": "2026-01-01T00:00:00.000Z"})
}

/// The Queue tab with these items, `o/r` switched on and its issues 1 to `open` read.
fn queue(items: Vec<Value>, open: usize) -> App {
    let mut app = App::default();
    let mut data = rows(vec![], vec![lane(9, "t", "idle")]);
    data.queue = items;
    data.state = state(json!({"o/r": {"path": "/r", "ready_cap": 3, "ready": 0}}));
    app.load(Ok(data));
    app.tab = Tab::Queue;
    let all = (1..=open).map(|n| issue(n, &format!("title {n}")));
    app.found(Read::Issues("o/r".into()), listed(all.collect()));
    app
}

fn issue(n: usize, title: &str) -> Value {
    json!({"key": format!("o/r#{n}"), "title": title, "labels": ["bug"], "state": "open"})
}

fn listed(items: Vec<Value>) -> Result<Vec<Value>, String> {
    let cut = items.len() == ISSUES;
    Ok(vec![
        json!({"source": "github", "prefix": "o/r#", "items": items, "cut": cut,
        "status": "fresh", "age_secs": null, "error": null}),
    ])
}

fn linear_picker(read: Value) -> App {
    let mut app = queue(vec![queued("CORE-7", None)], 0);
    pick_repo(&mut app);
    let mut all = json!({"source": "linear", "prefix": "CORE-", "items": [], "cut": false,
        "status": "fresh", "age_secs": 60, "error": null});
    for (field, value) in read.as_object().unwrap() {
        all[field] = value.clone();
    }
    app.issues.clear();
    app.found(Read::Issues("o/r".into()), Ok(vec![all]));
    app
}

fn keys(app: &App) -> Vec<&str> {
    let items = &app.data.as_ref().unwrap().queue;
    items.iter().map(|i| i["key"].as_str().unwrap()).collect()
}

fn ctrl_t(app: &mut App) -> Option<Job> {
    let key = ratatui::crossterm::event::KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    app.on(Event::Key(key))
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        assert_eq!(press(app, KeyCode::Char(c)), None);
    }
}

fn pick_repo(app: &mut App) {
    press(app, KeyCode::Char('n'));
    press(app, KeyCode::Enter);
    assert!(
        matches!(&app.dialog, Some(Dialog::New(n)) if n.step == Step::Issues && n.repo == "o/r")
    );
}

#[test]
fn a_taken_issue_cannot_be_marked_and_the_marked_ones_are_sent_with_the_label() {
    let mut app = queue(vec![queued("o/r#1", None)], 9);
    pick_repo(&mut app);
    for (text, why) in [("title 1", "in the queue"), ("title 9", "in a lane")] {
        type_text(&mut app, text);
        press(&mut app, KeyCode::Enter);
        let shown = screen(&mut app, 100, 30).join("");
        assert!(shown.contains(&format!("is {why}")), "{shown}");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Enter);
    }
    for text in ["title 2", "title 3"] {
        for _ in 0..7 {
            press(&mut app, KeyCode::Backspace);
        }
        type_text(&mut app, text);
        press(&mut app, KeyCode::Tab);
    }
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "basket");
    let send = Job::Send {
        machine: None,
        repo: "o/r".into(),
        keys: vec!["o/r#2".into(), "o/r#3".into()],
        label: Some("basket".into()),
    };
    assert_eq!(press(&mut app, KeyCode::Enter), Some(send));
}

#[test]
fn an_issue_queued_elsewhere_is_named_and_the_others_are_sent() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let ledger = Ledger::open_and_migrate(&db).unwrap();
    let send = |keys: &[&str], read_only| {
        let keys = keys.iter().map(|k| k.to_string()).collect();
        let (repo, label) = ("o/r".into(), None);
        Job::Send {
            machine: None,
            repo,
            keys,
            label,
        }
        .run(&db, &owner(), read_only)
    };
    let refused = [
        send(&["o/r#1"], true),
        Job::Pause(None, true).run(&db, &owner(), true),
        Job::Limit(vec![(None, None, 2)]).run(&db, &owner(), true),
    ];
    assert!(refused.iter().all(Result::is_err), "{refused:?}");
    let left = ledger.queue().unwrap();
    assert!(left.items.is_empty() && !left.paused && left.limits.machine.is_none());

    send(&["o/r#1"], false).unwrap();
    let said = send(&["o/r#1", "CORE-12"], false).unwrap();
    assert!(
        said.starts_with("Sent 1 of 2") && said.contains("o/r#1 is in the queue"),
        "{said}"
    );
    assert!(send(&["o/r#1"], false).is_err());
    let items = ledger.queue().unwrap().items;
    let got: Vec<_> = items.iter().map(|i| (&*i.key, &*i.repo)).collect();
    assert_eq!(got, [("o/r#1", "o/r"), ("CORE-12", "o/r")]);

    two_machines(dir.path());
    let kept = dir.path().join("machines-last");
    std::fs::create_dir(&kept).unwrap();
    let keep = |view: &str, read: Value| {
        std::fs::write(kept.join(format!("server-{view}.json")), read.to_string()).unwrap();
    };
    keep("lanes", json!({"at": 1, "rows": []}));
    keep("queue", json!({"at": 1, "rows": [{"key": "o/r#7"}]}));
    let there = send(&["o/r#7"], false).unwrap_err();
    assert!(there.contains("in the queue of server"), "{there}");
    keep("lanes", json!({"at": 1, "rows": [], "error": "no route"}));
    let said = send(&["o/r#7"], false).unwrap();
    assert!(
        said.contains("not checked: server not read: no route"),
        "{said}"
    );
}

#[test]
fn a_key_that_is_not_listed_can_be_typed() {
    let mut app = queue(vec![], 3);
    pick_repo(&mut app);
    let mut typed = |text: &str| {
        app.on(Event::Paste(text.into()));
        let Some(Dialog::New(new)) = &app.dialog else {
            panic!("closed");
        };
        let found: Vec<_> = app.issue_choices(new).into_iter().map(|i| i.key).collect();
        for _ in 0..text.len() {
            press(&mut app, KeyCode::Backspace);
        }
        found
    };
    assert_eq!(typed("77"), ["o/r#77"]);
    assert_eq!(typed("core-12"), ["CORE-12"]);
    assert_eq!(typed("#2"), ["o/r#2"]);
    assert!(typed("foo").is_empty());
}

#[test]
fn a_linear_issue_is_found_by_title_or_number_and_sent() {
    let row = |n: i32, title: &str| {
        json!({"key": format!("CORE-{n}"), "title": title,
            "labels": [], "state": "in progress"})
    };
    let items = [row(7, "seats"), row(120, "maps"), row(12, "battery drain")];
    let mut app = linear_picker(json!({"items": items, "status": "stale", "age_secs": 10800}));
    let shown = screen(&mut app, 100, 30).join("");
    for text in ["CORE-120   maps", "in progress", "in the queue", "3h ago"] {
        assert!(shown.contains(text), "{text}: {shown}");
    }
    assert_eq!(app.title("CORE-7"), "seats");
    for text in ["battery", "12"] {
        type_text(&mut app, text);
        press(&mut app, KeyCode::Enter);
        let sent = press(&mut app, KeyCode::Enter);
        app.busy = false;
        assert!(
            matches!(&sent, Some(Job::Send { keys, .. }) if keys == &["CORE-12"]),
            "{sent:?}"
        );
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Enter);
    }
}

#[test]
fn with_no_list_the_picker_says_why_and_takes_a_typed_key() {
    let mut app = linear_picker(json!({"error": "no daisy", "prefix": null}));
    let shown = screen(&mut app, 100, 30).join("");
    assert!(
        shown.contains("no daisy") && !shown.contains("No match"),
        "{shown}"
    );
    let choices = |app: &mut App, text: &str| {
        app.on(Event::Paste(text.into()));
        let Some(Dialog::New(new)) = &app.dialog else {
            panic!("closed");
        };
        let found: Vec<_> = app.issue_choices(new).into_iter().map(|i| i.key).collect();
        for _ in 0..text.len() {
            press(app, KeyCode::Backspace);
        }
        found
    };
    assert_eq!(choices(&mut app, "core-12"), ["CORE-12"]);
    let none: [&str; 0] = [];
    assert_eq!(choices(&mut app, "12"), none, "of which tracker?");

    app.found(Read::Issues("o/r".into()), listed(vec![issue(3, "kept")]));
    app.found(Read::Issues("o/r".into()), Err("offline".into()));
    assert!(screen(&mut app, 100, 30).join("").contains("kept"));
}

#[test]
fn text_for_no_waiting_orchestrator_is_refused_and_stays() {
    let mut app = queue(vec![], 0);
    pick_repo(&mut app);
    app.on(Event::Key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::CONTROL,
    )));
    type_text(&mut app, "faster search");
    let job = press(&mut app, KeyCode::Enter);
    let write = Job::Write {
        machine: None,
        repo: "o/r".into(),
        text: "faster search".into(),
        start: false,
    };
    assert_eq!(job, Some(write));
    let busy = json!([{"name": "orch-o-r", "agent_status": "working"}]);
    for (agents, why) in [(json!([]), "No orchestrator of o/r"), (busy, "is working")] {
        let refused = tell_orchestrator(&agents, "o/r", "faster search").unwrap_err();
        assert!(refused.contains(why), "{refused}");
        app.done(false, Err(refused));
        let shown = screen(&mut app, 100, 30).join("");
        assert!(
            shown.contains(why) && shown.contains("❯ faster search"),
            "{shown}"
        );
        let none = why.starts_with("No");
        assert_eq!(shown.contains("ctrl-t start one"), none, "{shown}");
        let start = none.then(|| Job::Write {
            machine: None,
            repo: "o/r".into(),
            text: "faster search".into(),
            start: true,
        });
        assert_eq!(ctrl_t(&mut app), start);
    }
}

#[test]
fn sending_to_a_repo_that_is_not_auto_says_it_will_not_start() {
    let mut app = queue(vec![], 1);
    for (levels, says) in [
        (
            json!({}),
            Some("is not watched, so nothing starts: s changes that"),
        ),
        (
            json!({"o/r": "watch"}),
            Some("is only watched, so nothing starts: s changes that"),
        ),
        (Value::Null, Some("Its level was not read yet")),
        (json!({"o/r": "auto"}), None),
    ] {
        app.data.as_mut().unwrap().state["levels"] = levels;
        pick_repo(&mut app);
        press(&mut app, KeyCode::Enter);
        let shown = screen(&mut app, 140, 30).join("");
        assert!(
            shown.contains(says.unwrap_or("Send to the queue")),
            "{shown}"
        );
        assert_eq!(shown.contains("Then"), says.is_some(), "{shown}");
        let sent = press(&mut app, KeyCode::Enter);
        assert!(matches!(sent, Some(Job::Send { .. })), "{sent:?}");
        app.done(false, Ok("Sent".into()));
    }
}

#[test]
fn an_item_moves_past_its_visible_neighbour_and_not_off_an_end() {
    let item = |n: i32| queued(&format!("o/r#{n}"), None);
    let mut app = queue((1..=4).map(item).collect(), 4);
    assert_eq!(press(&mut app, KeyCode::Char('K')), None);
    let to = |key: &str, before: Option<&str>| {
        let (key, before) = (key.into(), before.map(String::from));
        Some(Job::Move {
            machine: None,
            key,
            before,
        })
    };
    assert_eq!(
        press(&mut app, KeyCode::Char('J')),
        to("o/r#1", Some("o/r#3"))
    );
    assert_eq!(
        press(&mut app, KeyCode::Char('J')),
        to("o/r#1", Some("o/r#4"))
    );
    assert_eq!(press(&mut app, KeyCode::Char('J')), to("o/r#1", None));
    assert_eq!(press(&mut app, KeyCode::Char('J')), None);
    assert_eq!(keys(&app), ["o/r#2", "o/r#3", "o/r#4", "o/r#1"]);

    app.on(Event::Key(KeyCode::Char('/').into()));
    type_text(&mut app, "title 1");
    press(&mut app, KeyCode::Enter);
    assert_eq!(press(&mut app, KeyCode::Char('K')), None);
    press(&mut app, KeyCode::Esc);
    app.filter = "o/r".into();
    press(&mut app, KeyCode::End);
    assert_eq!(
        press(&mut app, KeyCode::Char('K')),
        to("o/r#1", Some("o/r#4"))
    );
}

#[test]
fn a_removal_names_the_item_it_was_opened_on() {
    let item = |n: i32| queued(&format!("o/r#{n}"), None);
    let mut app = queue(vec![item(1), item(2)], 2);
    press(&mut app, KeyCode::End);
    assert_eq!(press(&mut app, KeyCode::Char('x')), None);
    let mut left = rows(vec![], vec![]);
    left.queue = vec![item(1)];
    app.load(Ok(left));
    assert!(screen(&mut app, 80, 24).join("").contains("Remove o/r#2?"));
    let key = "o/r#2".to_string();
    assert_eq!(
        press(&mut app, KeyCode::Char('y')),
        Some(Job::Remove { machine: None, key })
    );
    app.done(false, Ok("gone".into()));
    assert_eq!(app.queued().unwrap()["key"], "o/r#1");
}

#[test]
fn an_item_that_waits_for_an_answer_is_marked_as_a_question() {
    let mut item = queued("o/r#1", Some("question 7 waits for the owner's answer"));
    item["stage"] = json!("question");
    let shown = screen(&mut queue(vec![item], 2), 80, 24).join("\n");
    assert!(shown.contains("?  1 "), "{shown}");
}

fn account(left: f64) -> Value {
    json!({"machine": "studio", "tool": "claude", "name": "personal", "shared": false,
        "read_at": "2026-01-01T00:00:00.000Z", "error": null, "lane_tokens": null,
        "windows": [{"name": "week", "left_percent": left, "resets_at": null}]})
}

#[test]
fn a_failed_read_of_accounts_or_issues_is_never_shown_as_none() {
    let mut app = queue(vec![], 0);
    app.tab = Tab::Usage;
    assert_eq!(app.wants(), [Read::Plans(u32::MAX)]);
    assert_eq!(app.wants(), []);
    app.found(Read::Plans(u32::MAX), Ok(vec![account(41.0)]));
    let fresh = app.wants();
    app.found(fresh[0].clone(), Err("no route".into()));
    let shown = screen(&mut app, 80, 24).join("");
    assert!(
        shown.contains("41%") && shown.contains("no route"),
        "{shown}"
    );

    pick_repo(&mut app);
    app.issues.clear();
    app.found(Read::Issues("o/r".into()), Err("not signed in".into()));
    let shown = screen(&mut app, 80, 24).join("");
    assert!(
        shown.contains("not signed in") && !shown.contains("No match"),
        "{shown}"
    );
}

#[test]
fn the_issue_picker_says_when_there_may_be_more_than_it_lists() {
    let mut app = queue(vec![], ISSUES);
    pick_repo(&mut app);
    for _ in 0..20 {
        press(&mut app, KeyCode::PageDown);
    }
    press(&mut app, KeyCode::Down);
    let shown = screen(&mut app, 80, 24).join("");
    for text in ["title 202", "The newest 300", "❯", "ctrl-t"] {
        assert!(shown.contains(text), "{text}: {shown}");
    }
}

#[test]
fn the_queue_and_usage_fit_80_columns_and_a_tiny_screen_and_print_no_control_character() {
    let bad = "a\u{1b}[31m\nb".to_string() + &" long".repeat(30);
    let mut item = queued("some-owner/a-long-repo-name#1234", Some(&bad));
    item["label"] = json!(bad);
    let mut app = queue(vec![queued("o/r#1", None), item], 1);
    let mut failed = account(4.0);
    failed["error"] = json!(bad);
    app.found(Read::Plans(u32::MAX), Ok(vec![account(100.0), failed]));
    let mut row = issue(1, &bad);
    row["labels"] = json!([bad]);
    app.found(Read::Issues("o/r".into()), listed(vec![row]));
    let views: [(&str, &[&str]); 4] = [
        (
            "3",
            &["ISSUE", "TITLE", "LABEL", "WAITS FOR", "ADDED", "r#1"],
        ),
        (
            "4",
            &["studio", "claude personal", "100%", "4%", "no reset named"],
        ),
        ("3l", &["Lanes at once", "4", "o/r", "no limit", "fewer"]),
        (
            "n\r",
            &["New work in o/r", "#1", "mark", "write it instead"],
        ),
    ];
    for (typed, texts) in views {
        app.dialog = None;
        for c in typed.chars() {
            press(
                &mut app,
                if c == '\r' {
                    KeyCode::Enter
                } else {
                    KeyCode::Char(c)
                },
            );
        }
        let shown = screen(&mut app, 80, 24).join("\n");
        assert!(!shown.contains(|c: char| c.is_control() && c != '\n'));
        for text in texts {
            assert!(shown.contains(text), "{text}: {shown}");
        }
        for (width, height) in [(20, 5), (1, 1), (80, 3), (200, 60)] {
            screen(&mut app, width, height);
        }
    }
}

#[test]
fn typed_text_wraps_between_words_with_the_cursor_after_what_is_typed() {
    let mut app = app(vec![question(1, "which?")], vec![]);
    press(&mut app, KeyCode::Char('a'));
    app.on(Event::Paste(format!("{}price drops", "word ".repeat(13))));
    let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
    terminal.draw(|f| view::draw(f, &mut app)).unwrap();
    let at = terminal.get_cursor_position().unwrap();
    let row = &screen(&mut app, 80, 30)[at.y as usize];
    let before: String = row.chars().take(at.x as usize).collect();
    assert!(before.ends_with("drops"), "{row}");
}

#[test]
fn another_machines_lane_opens_merges_and_shows_its_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    let mut held = lane(1, "t", "idle");
    held["handoff"] =
        json!({"handoff": {"summary": "all of it is pushed", "commit": "abc1234def"}});
    app.load(Ok(Snapshot {
        inbox: vec![on("server", ready(1)), on("laptop", question(1, "near?"))],
        lanes: vec![
            on("laptop", lane(1, "near", "idle")),
            on("server", held.clone()),
        ],
        ..Snapshot::default()
    }));
    app.tab = Tab::Inbox;
    press(&mut app, KeyCode::Enter);
    let read = Read::Lane("server".into(), 1);
    assert_eq!(app.wants(), std::slice::from_ref(&read));
    assert_eq!(app.wants(), []);
    let shown = |app: &mut App| screen(app, 100, 40).join("\n");
    assert!(shown(&mut app).contains("Reading the lane"));
    app.found(read.clone(), Err("server did not answer: no route".into()));
    assert!(shown(&mut app).contains("cannot be read: server did not answer: no route"));

    let ledger = Ledger::open_and_migrate(&dir.path().join("ledger.db")).unwrap();
    let who = Actor {
        agent: Some("lane".into()),
        session: Some("lane".into()),
    };
    let new = CreateInput {
        title: "distant".into(),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    ledger
        .work_create(&who, &new, None, false)
        .unwrap()
        .unwrap();
    let evidence = Evidence::beside(&dir.path().join("ledger.db"));
    let story = ledger.lane_story("1", &ledger.now().unwrap(), &evidence);
    let story = json!(story.unwrap().unwrap());
    app.found(read.clone(), Ok(vec![story]));
    app.found(read, Err("server did not answer: no route".into()));
    let page = shown(&mut app);
    for part in [
        "work 1 on server  distant",
        "under 1m ago, then server did",
        "all of it is pushed",
    ] {
        assert!(page.contains(part), "no {part}: {page}");
    }
    assert!(!page.contains("near?"), "{page}");

    press(&mut app, KeyCode::Char('m'));
    let asked = shown(&mut app);
    assert!(
        asked.contains("Merge o/r#9 on server?") && asked.contains("abc1234"),
        "{asked}"
    );
    let merge = Job::Merge {
        machine: Some("server".into()),
        work: 1,
        head: "abc1234def".into(),
    };
    assert_eq!(press(&mut app, KeyCode::Enter), Some(merge));
    app.done(false, Ok("Merged".into()));

    assert_eq!(press(&mut app, KeyCode::Char('g')), None);
    let (machine, there) = app.visit.take().unwrap();
    assert_eq!((&*machine, there.get_program()), ("server", "ssh".as_ref()));
    let words: Vec<_> = there.get_args().collect();
    let focus = "herdr workspace focus 'w1' >/dev/null && herdr";
    assert_eq!(words[words.len() - 2..], ["h", focus]);
    let file = dir.path().join("machines.toml");
    let config = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        config.replace("ssh = 'h'", "ssh = 'h'\nterminal = 'mosh'"),
    )
    .unwrap();
    app.machines = Arc::new(Machines::load(&dir.path().join("ledger.db")).unwrap());
    press(&mut app, KeyCode::Char('g'));
    let there = app.visit.take().unwrap().1;
    assert_eq!(there.get_program(), "mosh");
    let words: Vec<_> = there.get_args().map(|w| w.to_str().unwrap()).collect();
    assert_eq!(words[..4], ["--", "h", "sh", "-c"]);
    assert!(words[4].starts_with(focus) && words[4].contains("Enter goes back"));
}

#[test]
fn the_merge_dialog_shows_the_ledgers_page_and_then_githubs_part() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    let mut held = on("server", lane(1, "t", "idle"));
    held["handoff"] = json!({"handoff": {"commit": "abc1234def"}});
    app.load(Ok(Snapshot {
        inbox: vec![on("server", ready(1))],
        lanes: vec![held],
        ..Snapshot::default()
    }));
    app.tab = Tab::Inbox;
    press(&mut app, KeyCode::Char('m'));
    let page = Read::Lane("server".into(), 1);
    let github = Read::BeforeMerge("o/r#9".into(), "abc1234def".into());
    let wants = app.wants();
    assert!(
        wants.contains(&page) && wants.contains(&github),
        "{wants:?}"
    );
    let shown = |app: &mut App| screen(app, 100, 60).join("\n");
    assert!(shown(&mut app).contains("Reading what was checked"));

    let ledger = Ledger::open_and_migrate(&dir.path().join("ledger.db")).unwrap();
    let new = CreateInput {
        title: "distant".into(),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let who = Actor {
        agent: Some("lane".into()),
        session: Some("lane".into()),
    };
    ledger
        .work_create(&who, &new, None, false)
        .unwrap()
        .unwrap();
    let evidence = Evidence::beside(&dir.path().join("ledger.db"));
    let story = ledger.lane_story("1", &ledger.now().unwrap(), &evidence);
    let mut story = json!(story.unwrap().unwrap());
    let mut old = story.clone();
    old.as_object_mut().unwrap().remove("merge_page");
    app.found(page.clone(), Ok(vec![old]));
    assert!(shown(&mut app).contains("Its chaperone is older"));

    story["merge_page"]["head"] = json!("abc1234def");
    let text = json!({"mark": "note", "text": "one button is blue"});
    story["merge_page"]["sections"][0]["rows"] = json!([text]);
    app.found(page.clone(), Ok(vec![story.clone()]));
    let asked = shown(&mut app);
    for part in [
        "you merge",
        "one button is blue",
        "? no review read this change",
        "? reading GitHub",
    ] {
        assert!(asked.contains(part), "no {part}: {asked}");
    }
    assert!(!asked.contains("another commit"), "{asked}");
    let rows = |text: &str| json!([{"mark": "ok", "text": text}]);
    app.found(github, Ok(vec![rows("12 passed"), rows("none unresolved")]));
    let read = shown(&mut app);
    assert!(read.contains("✓ 12 passed") && read.contains("✓ none unresolved"));

    story["merge_page"]["head"] = json!("fff1234def");
    app.found(page, Ok(vec![story]));
    assert!(shown(&mut app).contains("handed off another commit"));
}

/// The Queue tab over laptop and server, `o/both` allowed on both.
fn two_machines(dir: &Path) -> App {
    let config = "machine = 'laptop'\n[[remote]]\nmachine = 'server'\nssh = 'h'\n\
        [repos]\n'o/both' = ['laptop', 'server']\n'o/far' = ['server']\n";
    std::fs::write(dir.join("machines.toml"), config).unwrap();
    let mut app = App::of("laptop");
    app.machines = Arc::new(Machines::load(&dir.join("ledger.db")).unwrap());
    let here = |k: &str| on("laptop", queued(k, None));
    let there = |k: &str| on("server", queued(k, None));
    app.load(Ok(Snapshot {
        queue: vec![here("o/r#1"), here("o/r#2"), there("o/r#1"), there("o/r#3")],
        state: state(json!({"o/both": {}})),
        ..Snapshot::default()
    }));
    app.tab = Tab::Queue;
    app
}

#[test]
fn a_queue_action_goes_to_the_machine_of_its_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    let server = || Some("server".to_string());
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Char('J')),
        None,
        "past laptop's last"
    );
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Char('K')),
        None,
        "before server's first"
    );
    let moved = Job::Move {
        machine: server(),
        key: "o/r#1".into(),
        before: None,
    };
    assert_eq!(press(&mut app, KeyCode::Char('J')), Some(moved));
    assert_eq!(keys(&app), ["o/r#1", "o/r#2", "o/r#3", "o/r#1"]);
    app.done(true, Ok("Moved".into()));

    assert_eq!(press(&mut app, KeyCode::Char('p')), None);
    assert!(matches!(&app.toast, Some((Err(why), _)) if why.contains("server was not read")));
    app.found(Read::State("server".into()), Ok(vec![state(json!({}))]));
    let pause = press(&mut app, KeyCode::Char('p'));
    assert_eq!(pause, Some(Job::Pause(server(), true)));
    let shown = screen(&mut app, 100, 30).join("\n");
    assert!(
        shown.contains(" laptop    0 of 4") && shown.contains(" server  ‖ Paused"),
        "{shown}"
    );
    app.done(true, Err("no route".into()));
    assert!(!app.is_paused("server"), "a pause that failed");
    for _ in 0..2 {
        press(&mut app, KeyCode::Char('p'));
    }
    for _ in 0..2 {
        app.done(true, Err("no route".into()));
    }
    assert!(!app.is_paused("server"), "neither was written");
    press(&mut app, KeyCode::Char('p'));
    app.done(true, Ok("Paused on server".into()));
    app.found(Read::State("server".into()), Err("no route".into()));
    let shown = screen(&mut app, 100, 30).join("\n");
    assert!(
        shown.contains("Paused") && shown.contains("no route"),
        "{shown}"
    );

    press(&mut app, KeyCode::Char('l'));
    for key in [KeyCode::Down, KeyCode::Down, KeyCode::Down, KeyCode::Right] {
        press(&mut app, key);
    }
    let saved = press(&mut app, KeyCode::Enter);
    assert_eq!(saved, Some(Job::Limit(vec![(server(), None, 5)])));
    app.done(false, Ok("Limits saved".into()));
    press(&mut app, KeyCode::Char('x'));
    let removed = Job::Remove {
        machine: server(),
        key: "o/r#1".into(),
    };
    assert_eq!(press(&mut app, KeyCode::Char('y')), Some(removed));
}

#[test]
fn a_level_is_set_here_and_on_another_machine_and_shown() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    let server = Some("server".to_string());
    let shown = |app: &mut App| screen(app, 140, 40).join("\n");
    for _ in 0..2 {
        press(&mut app, KeyCode::Down);
    }
    assert!(shown(&mut app).contains("o/r, its level was not read yet"));
    press(&mut app, KeyCode::Char('s'));
    assert!(app.dialog.is_none(), "not taken for off");
    assert!(matches!(&app.toast, Some((Err(why), _)) if why.contains("server was not read")));

    let mut there = state(json!({}));
    there["levels"] = json!({"o/r": "watch"});
    there["running"] = json!([{"repo": "O/Lane"}]);
    app.found(Read::State("server".into()), Ok(vec![there]));
    assert!(shown(&mut app).contains("o/r, watch"));
    press(&mut app, KeyCode::Char('s'));
    assert!(shown(&mut app).contains("o/lane on server"));
    for key in [KeyCode::Right, KeyCode::Right, KeyCode::Up, KeyCode::Up] {
        press(&mut app, key);
    }
    for _ in 0..3 {
        press(&mut app, KeyCode::Right);
    }
    let set = press(&mut app, KeyCode::Enter);
    let levels = vec![
        (None, "o/r".to_string(), Level::Auto),
        (server, "o/r".to_string(), Level::Auto),
    ];
    assert_eq!(set, Some(Job::Level(levels)));
}

#[test]
fn p_among_the_levels_pauses_that_repos_orchestrator_and_not_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    let mut there = state(json!({}));
    there["levels"] = json!({"o/r": "watch"});
    app.found(Read::State("server".into()), Ok(vec![there]));
    press(&mut app, KeyCode::Char('s'));
    let job = |machine: Option<&str>, repo: &str, pause| {
        Some(Job::Orchestrator(
            machine.map(String::from),
            repo.into(),
            pause,
        ))
    };
    let first = press(&mut app, KeyCode::Char('p'));
    let here = app.level_row().map(|(repo, _, _)| repo.to_string());
    assert_eq!(first, job(None, &here.unwrap(), true));
    while !matches!(app.level_row(), Some(("o/r", "server", _))) {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(
        press(&mut app, KeyCode::Char('p')),
        job(Some("server"), "o/r", true)
    );

    let why = "you paused its orchestrator 2h ago, nothing waits for it: `chaperone queue resume \
         --orchestrator O/R` on its machine lets it go on";
    let row = json!({"group": "queue", "state": "paused", "repo": "O/R", "why": why});
    assert!(
        says(&row).ends_with("waits for it: s in the Queue, then p on the repo, lets it go on")
    );
    app.load(Ok(Snapshot {
        inbox: vec![on("server", row)],
        queue: vec![on("laptop", queued("o/r#1", None))],
        state: state(json!({"o/both": {}})),
        ..Snapshot::default()
    }));
    let shown = screen(&mut app, 140, 40).join("\n");
    assert!(shown.contains("o/r on server, paused"), "{shown}");
    assert_eq!(
        press(&mut app, KeyCode::Char('p')),
        job(Some("server"), "o/r", false)
    );
}

#[test]
fn a_level_set_on_the_screen_is_in_the_ledger_and_in_what_it_says() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let ledger = Ledger::open_and_migrate(&db).unwrap();
    let job = |level| Job::Level(vec![(None, "o/r".into(), level)]);
    let why = job(Level::Watch).run(&db, &owner(), false).unwrap_err();
    assert!(why.contains("level watch <its checkout>`"), "{why}");

    let who = owner().or_owner().unwrap();
    let path = dir.path().to_str().unwrap();
    let auto = ledger.level_set(&who, "o/r", Level::Auto, path, None, false);
    auto.unwrap().unwrap();
    let said = job(Level::Watch).run(&db, &owner(), false).unwrap();
    let timer = crate::timer::missing().map(|why| format!(", but {why}"));
    assert_eq!(
        said,
        format!("o/r is at watch{}", timer.unwrap_or_default())
    );
    assert_eq!(ledger.levels().unwrap()["o/r"], Level::Watch);
}

#[test]
fn what_the_owner_does_on_the_screen_over_ssh_is_theirs() {
    let name = "tui::tests::what_the_owner_does_on_the_screen_over_ssh_is_theirs";
    let Some(db) = std::env::var_os("CHAPERONE_TEST_OVER_SSH") else {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ledger.db");
        let ledger = Ledger::open_and_migrate(&db).unwrap();
        let bin = std::env::current_exe().unwrap().display().to_string();
        let mut again = std::process::Command::new("script");
        match cfg!(target_os = "macos") {
            true => again.args(["-q", "/dev/null", &bin, "--exact", name]),
            false => again.args(["-qec", &format!("'{bin}' --exact {name}"), "/dev/null"]),
        };
        again
            .stdin(std::process::Stdio::null())
            .env("CHAPERONE_TEST_OVER_SSH", &db)
            .env("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22");
        let out = again.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(ledger.queue().unwrap().paused);
        return;
    };
    let (db, nobody) = (std::path::PathBuf::from(db), ActorArgs::default());
    Job::Pause(None, true).run(&db, &nobody, false).unwrap();
}

#[test]
fn a_repo_is_offered_once_for_each_machine_it_may_run_on() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    let repos = ["o/both", "o/far", "o/r"].map(|r| json!({"full_name": r}));
    app.found(Read::Repos, Ok(repos.to_vec()));
    let mut got = app.repo_choices("");
    assert_eq!(got[0], ("o/both", "laptop"), "the one switched on");
    got.sort_unstable();
    let all = [
        ("o/both", "laptop"),
        ("o/both", "server"),
        ("o/far", "server"),
        ("o/r", "laptop"),
    ];
    assert_eq!(got, all);

    press(&mut app, KeyCode::Char('n'));
    type_text(&mut app, "far");
    press(&mut app, KeyCode::Enter);
    app.on(Event::Key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::CONTROL,
    )));
    type_text(&mut app, "faster");
    let write = Job::Write {
        machine: Some("server".into()),
        repo: "o/far".into(),
        text: "faster".into(),
        start: false,
    };
    assert_eq!(press(&mut app, KeyCode::Enter), Some(write));
    app.done(false, Err("server: No orchestrator of o/far".into()));
    press(&mut app, KeyCode::Esc);
    let mut far = listed(vec![]).unwrap();
    far[0]["prefix"] = json!("o/far#");
    app.found(Read::Issues("o/far".into()), Ok(far));
    type_text(&mut app, "7");
    press(&mut app, KeyCode::Enter);
    let sent = Job::Send {
        machine: Some("server".into()),
        repo: "o/far".into(),
        keys: vec!["o/far#7".into()],
        label: None,
    };
    assert_eq!(press(&mut app, KeyCode::Enter), Some(sent));
}

#[test]
fn a_number_or_repo_typed_in_full_comes_before_those_that_only_contain_it() {
    let mut app = queue(vec![], 0);
    let newest = (101..101 + ISSUES).rev();
    let newest = newest.map(|n| issue(n, &format!("about {n}")));
    app.found(Read::Issues("o/r".into()), listed(newest.collect()));
    let repos = vec![json!({"full_name": "o/shop-old"})];
    app.found(Read::Repos, Ok(repos));
    let whole = app.repo_choices("o/shop");
    assert_eq!(whole, [("o/shop-old", ""), ("o/shop", "")], "one not known");
    let known = ["o/shop-old", "o/shop"].map(|r| json!({"full_name": r}));
    app.found(Read::Repos, Ok(known.to_vec()));
    assert_eq!(app.repo_choices("o/shop")[0], ("o/shop", ""));

    pick_repo(&mut app);
    for (text, key) in [("12", "o/r#12"), ("#40", "o/r#40"), ("112", "o/r#112")] {
        type_text(&mut app, text);
        let Some(Dialog::New(new)) = &app.dialog else {
            panic!("closed");
        };
        assert_eq!(app.issue_choices(new)[0].key, key);
        for _ in 0..text.len() {
            press(&mut app, KeyCode::Backspace);
        }
    }
}

#[test]
fn a_new_list_keeps_the_highlight_on_the_same_issue() {
    let mut app = queue(vec![], 3);
    pick_repo(&mut app);
    press(&mut app, KeyCode::Down);
    let new = [4, 1, 2, 3].map(|n| issue(n, "t")).to_vec();
    app.found(Read::Issues("o/r".into()), listed(new));
    press(&mut app, KeyCode::Tab);
    assert!(matches!(&app.dialog, Some(Dialog::New(n)) if n.marked == ["o/r#2"]));
}

#[test]
fn a_repo_typed_in_full_goes_to_the_machine_where_it_is_on() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    app.data.as_mut().unwrap().state = state(json!({}));
    app.found(Read::Repos, Ok(vec![json!({"full_name": "o/both"})]));
    press(&mut app, KeyCode::Char('n'));
    type_text(&mut app, "o/both");
    let on_server = state(json!({"o/both": {}}));
    app.found(Read::State("server".into()), Ok(vec![on_server]));
    press(&mut app, KeyCode::Enter);
    let Some(Dialog::New(new)) = &app.dialog else {
        panic!("closed");
    };
    assert_eq!((&*new.repo, &*new.machine), ("o/both", "server"));
}

/// Runs itself again for what quitting prints: a test cannot read its own stderr.
#[test]
fn quitting_prints_which_issues_of_a_send_were_refused() {
    let name = "tui::tests::quitting_prints_which_issues_of_a_send_were_refused";
    let Some(db) = std::env::var_os("CHAPERONE_TEST_QUIT") else {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ledger.db");
        Ledger::open_and_migrate(&db).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env("CHAPERONE_TEST_QUIT", &db)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(
            said.contains("Sent 1 of 2 to the queue") && said.contains("o/r#1 is in the queue"),
            "{said}"
        );
        return;
    };
    let send = |keys: &[&str]| Job::Send {
        machine: None,
        repo: "o/r".into(),
        keys: keys.iter().map(|k| k.to_string()).collect(),
        label: None,
    };
    let db = std::path::PathBuf::from(db);
    send(&["o/r#1"]).run(&db, &owner(), false).unwrap();
    let job = send(&["o/r#1", "o/r#2"]);
    let (tx, rx) = std::sync::mpsc::channel();
    let writes = std::thread::spawn(move || {
        let result = job.run(&db, &owner(), false);
        let aside = false;
        tx.send(super::Msg::Done { aside, result }).unwrap();
    });
    super::finish(super::Left {
        count: 1,
        writes,
        rx,
    });
}

#[test]
fn the_queue_says_how_many_lanes_work_and_how_many_wait_for_a_merge() {
    let line = |waits: &[Value]| {
        let mut app = queue(vec![], 0);
        let mut data = rows(vec![], vec![]);
        let lane = |w: &Value| json!({"repo": "o/r", "waits_for_merge": w});
        data.state["running"] = waits.iter().map(lane).collect();
        data.state["limits"]["repos"] = json!({"o/r": 2});
        app.load(Ok(data));
        let shown = screen(&mut app, 120, 24);
        let line = shown.iter().find(|l| l.contains("of 4 lanes"));
        line.unwrap().trim().to_string()
    };
    let shown = line(&[json!(true), json!(true), json!(false)]);
    assert!(
        shown.contains("1 of 4 lanes working, 2 waiting for a merge"),
        "{shown}"
    );
    assert!(shown.contains("r 1 of 2"), "{shown}");
    let older = line(&[Value::Null, Value::Null]);
    assert!(
        older.contains("2 of 4 lanes working") && !older.contains("merge"),
        "{older}"
    );
}

fn keys_shown(app: &mut App) -> (String, String) {
    let shown = screen(app, 160, 24);
    let of_row = shown.iter().rfind(|l| l.starts_with('▌')).cloned();
    let bar = shown.last().unwrap().clone();
    (of_row.unwrap_or_default(), bar)
}

#[test]
fn an_item_offers_only_the_moves_it_can_make() {
    let item = |n: i32| queued(&format!("o/r#{n}"), None);
    for (items, at, earlier, later) in [
        (1, 0, false, false),
        (2, 0, false, true),
        (2, 1, true, false),
    ] {
        let mut app = queue((1..=items).map(item).collect(), 0);
        for _ in 0..at {
            press(&mut app, KeyCode::Down);
        }
        let (of_row, bar) = keys_shown(&mut app);
        for shown in [of_row, bar] {
            assert_eq!(shown.contains("K earlier"), earlier, "{shown}");
            assert_eq!(shown.contains("J later"), later, "{shown}");
            assert!(shown.contains("x remove"), "{shown}");
        }
    }
}

#[test]
fn only_keys_that_work_now_are_shown() {
    let mut app = app(vec![question(1, "q"), ready(1)], vec![lane(1, "t", "idle")]);
    let all = ["↵ open", "a answer", "m merge", "g open terminal"];
    let (of_row, bar) = keys_shown(&mut app);
    assert!(
        all.iter().all(|k| of_row.contains(k) && bar.contains(k)),
        "{of_row}{bar}"
    );
    press(&mut app, KeyCode::Char('/'));
    let (of_row, bar) = keys_shown(&mut app);
    assert!(!all.iter().any(|k| of_row.contains(k)), "{of_row}");
    assert_eq!(bar.trim(), "esc clear");
    press(&mut app, KeyCode::Enter);
    assert!(keys_shown(&mut app).0.contains("a answer"));

    app.load(Ok(rows(vec![ready(1)], vec![])));
    let (of_row, bar) = keys_shown(&mut app);
    for gone in ["a answer", "m merge", "g open terminal"] {
        assert!(
            !of_row.contains(gone) && !bar.contains(gone),
            "{of_row}{bar}"
        );
    }
    press(&mut app, KeyCode::Char('?'));
    let (_, bar) = keys_shown(&mut app);
    assert_eq!(bar.trim(), "", "a dialog has its own keys");
}

#[test]
fn an_unread_machine_offers_neither_pause_nor_level_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    assert!(app.offers(Act::Pause) && app.offers(Act::Level));
    press(&mut app, KeyCode::End);
    assert!(!app.offers(Act::Pause) && !app.offers(Act::Level));
    for key in ['p', 's'] {
        app.toast = None;
        assert_eq!(press(&mut app, KeyCode::Char(key)), None);
        assert!(matches!(&app.toast, Some((Err(why), _)) if why.contains("server was not read")));
    }
}

#[test]
fn a_click_on_the_last_row_shows_its_keys_and_a_second_opens_it() {
    let lanes = (1..=40).map(|n| lane(n, "t", "idle")).collect();
    let mut app = app(vec![], lanes);
    app.tab = Tab::Lanes;
    let click = |app: &mut App| {
        let (kind, modifiers) = (MouseEventKind::Down(MouseButton::Left), KeyModifiers::NONE);
        let (column, row) = (5, 11);
        app.on(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }));
        screen(app, 80, 24)
    };
    screen(&mut app, 80, 24);
    let shown = click(&mut app);
    assert!(
        app.selected() > 0 && shown[11].contains("↵ open"),
        "{shown:#?}"
    );
    let lane = app.at().map(|(_, work)| work);
    click(&mut app);
    assert_eq!(app.page.map(|p| p.1), lane);
}

#[test]
fn no_word_is_faint_or_coloured_and_a_failed_read_has_a_sign() {
    let mut item = queued("o/r#1", Some("the machine is at its limit of 4"));
    item["stage"] = json!("question");
    let mut data = rows(
        vec![question(1, "which?"), ready(2)],
        vec![lane(1, "t", "working"), lane(2, "t", "idle")],
    );
    data.queue = vec![item, queued("o/r#2", None)];
    data.read = [(); 3].map(|()| json!({"server": {"error": "no route", "age_secs": 120}}));
    let mut app = App::default();
    app.load(Ok(data));
    let failed = account(4.0);
    app.found(Read::Plans(u32::MAX), Ok(vec![account(100.0), failed]));
    for tab in super::app::TABS {
        app.tab = tab;
        let mut terminal = Terminal::new(TestBackend::new(160, 30)).unwrap();
        terminal.draw(|f| view::draw(f, &mut app)).unwrap();
        for cell in terminal.backend().buffer().content() {
            let word = cell.symbol().chars().any(char::is_alphanumeric);
            let plain = cell.fg == Color::Reset && !cell.modifier.contains(Modifier::DIM);
            assert!(!word || plain, "{tab:?}: {cell:?}");
        }
    }
    app.tab = Tab::Inbox;
    assert!(screen(&mut app, 160, 30)[0].contains("! live, server 2m ago (no route)"));
}

#[test]
fn a_kind_this_version_does_not_know_is_other_and_never_stuck() {
    let row = |group: &str, state: &str| json!({"group": group, "state": state, "repo": "o/shop", "why": "a gift"});
    for (group, state) in [("gift", "wrapped"), ("queue", "napping")] {
        let shown = screen(&mut app(vec![row(group, state)], vec![]), 120, 24).join("\n");
        assert!(
            shown.contains(" Other  1") && shown.contains("shop  a gift"),
            "{shown}"
        );
        assert!(
            !shown.contains("Stuck") && !shown.contains("Queue stopped"),
            "{shown}"
        );
    }
    let bare = json!({"group": "gift", "state": "wrapped"});
    let shown = screen(&mut app(vec![bare], vec![]), 120, 24).join("\n");
    assert!(
        shown.contains("wrapped") && !shown.contains("null"),
        "{shown}"
    );
}

#[test]
fn a_merge_under_the_standing_approval_is_listed_and_asks_nothing() {
    let row = json!({"group": "merged", "state": "merged", "work_id": 1, "key": "o/r#1",
        "why": "o/r#7 under the standing approval: x"});
    assert!(!super::app::needs_owner(&row));
    let mut app = app(vec![row], vec![]);
    app.tab = Tab::Inbox;
    let shown = screen(&mut app, 160, 30).join("\n");
    assert!(
        shown.contains("Merged under your standing approval"),
        "{shown}"
    );
}

#[test]
fn a_step_after_a_merge_has_its_own_group_and_says_how_to_close_it() {
    let close = "chaperone step done o/r#7 'rotate'";
    let row = json!({"group": "step", "state": "overdue", "work_id": 1, "key": "o/r#1",
        "why": "after the merge of o/r#7: rotate", "close_with": close});
    let mut app = app(vec![row], vec![]);
    app.tab = Tab::Inbox;
    let shown = screen(&mut app, 160, 30).join("\n");
    for text in ["To do after a merge", "Overdue", "o/r#7: rotate", close] {
        assert!(shown.contains(text), "{text}: {shown}");
    }
}

#[test]
fn steps_of_one_lane_are_apart_and_hide_nothing_the_lane_waits_for() {
    let step = |n: i64| {
        json!({"group": "step", "state": "to do", "work_id": 1, "key": "o/r#1", "machine": "m",
            "why": format!("step {n}"), "close_with": format!("chaperone step done o/r#7 '{n}'")})
    };
    assert_ne!(item(&step(1)), item(&step(2)));
    let stuck = json!({"group": "blocked", "state": "red CI", "work_id": 1, "key": "o/r#1",
        "machine": "m", "why": "tests fail"});
    let app = app(vec![step(1), step(2), stuck], vec![]);
    let row = &app.all(Tab::Inbox)[0];
    let waits = app.waiting(lane_id(row).unwrap()).unwrap();
    assert_eq!(waits["group"], "blocked");
}

#[test]
fn a_repo_and_a_queue_stop_say_in_words_how_it_is_and_what_to_press() {
    let repo = |level: &str, state: &str, session: &str| {
        says(&json!({"group": "repo", "level": level, "state": state, "orchestrator": session}))
    };
    assert_eq!(repo("watch", "looked after", "idle"), "watched, all quiet");
    let busy = repo("auto", "looked after", "busy");
    assert_eq!(busy, "runs by itself, its orchestrator is at work");
    assert!(repo("watch", "looked after", "not known").contains("Herdr does not say"));
    assert!(repo("watch", "not looked after", "idle").contains("needs you"));
    assert!(repo("off", "not looked after", "").contains("s in the Queue"));

    let cap = "at the cap of 3 (to change it: `chaperone queue level auto /r --ready <n>`)";
    let failed = "its start failed 2 times: no agent (to try again: queue remove, then queue add)";
    let waits = "all that is queued (2) waits for you to merge or answer; o/r: at the cap";
    for (why, key) in [
        (Level::Off.holds("o/r", None).unwrap(), "s changes that"),
        (Level::Watch.holds("o/r", None).unwrap(), "s changes that"),
        (cap.into(), "3: m on a ready one"),
        (failed.into(), "no agent: x in the Queue"),
        (waits.into(), "m merges and a answers"),
        ("paused: `chaperone queue resume`".into(), "p on this row"),
        (
            "question 7 waits for the owner's answer".into(),
            "a in the Inbox",
        ),
        (
            "no machine limit is set: `chaperone queue limit <n>`".into(),
            "l sets one",
        ),
    ] {
        let said = says(&json!({"waiting": why}));
        assert!(
            said.contains(key) && !said.contains("queue level") && !said.contains('`'),
            "{said}"
        );
    }
    let lanes_own = json!({"group": "blocked", "why": "paused: `chaperone queue resume`"});
    assert_eq!(says(&lanes_own), "paused: `chaperone queue resume`");
    let bare = json!({"group": "blocked", "state": "needs you", "why": "", "title": "t"});
    assert_eq!(says(&bare), "", "its title is no reason");
}

#[test]
fn a_paused_machine_names_the_key_that_resumes_it_and_not_another() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    let mut paused = state(json!({}));
    paused["paused"] = json!(true);
    app.found(Read::State("server".into()), Ok(vec![paused]));
    let line = |app: &mut App| screen(app, 120, 30)[3].clone();
    assert!(line(&mut app).contains("p on its line under l resumes"));
    let resume = Some(Job::Pause(Some("server".into()), false));
    press(&mut app, KeyCode::Char('l'));
    while app.paused_machine() != "server" {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(press(&mut app, KeyCode::Char('p')), resume);
    app.done(true, Err("no route".into()));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::End);
    assert!(line(&mut app).contains("Paused, p resumes"));
    assert_eq!(press(&mut app, KeyCode::Char('p')), resume);
}

const LONG: &str = "the basket keeps what a customer put in it before the sign-in, on each device, \
    and the page says so in words until the order is paid or the basket is a month old";

fn words_in_order(shown: &str) -> bool {
    let mut rest = shown;
    LONG.split_whitespace().all(|word| {
        let at = rest.find(word);
        rest = at.map_or("", |at| &rest[at + word.len()..]);
        at.is_some()
    })
}

#[test]
fn a_long_title_and_reason_wrap_whole_in_the_list_where_there_is_room() {
    let mut waits = lane(2, "t", "idle");
    waits["next_action"] = json!(format!("waiting: {LONG}"));
    let mut lanes = app(vec![], vec![lane(1, LONG, "idle"), waits]);
    lanes.tab = Tab::Lanes;
    let mut queue = queue(vec![queued("o/r#1", Some(LONG)), queued("o/r#2", None)], 0);
    let read = Read::Issues("o/r".into());
    queue.found(read, listed(vec![issue(2, LONG)]));
    // At 120 STARTED, RUN and TOTAL have the room of WAITS FOR (#800).
    for (app, width) in [(&mut lanes, 160), (&mut queue, 120)] {
        let list = list_of(&screen(app, width, 45));
        let (first, second) = list.split_at(list.find("#2").unwrap());
        assert!(words_in_order(first) && words_in_order(second), "{list}");
        assert!(!list.contains('…'), "{list}");
    }
}

#[test]
fn a_full_list_keeps_one_line_a_row_beside_the_details_and_pages_by_what_it_shows() {
    let long = |n| lane(n, &format!("n{n}n {LONG}"), "idle");
    let mut app = app(vec![], (1..=40).map(long).collect());
    app.tab = Tab::Lanes;
    let shown = |app: &mut App| -> (Vec<i64>, String) {
        let rows = screen(app, 80, 24);
        let list = list_of(&rows);
        let on = (1..=40).filter(|n| list.contains(&format!("n{n}n")));
        (on.collect(), rows.join("\n"))
    };
    let (first, page) = shown(&mut app);
    assert!(page.contains("r#1  n1n") && page.contains("or the basket is a month old"));
    press(&mut app, KeyCode::PageDown);
    let (second, _) = shown(&mut app);
    assert!(
        second[0] <= first[first.len() - 1] + 1,
        "{first:?} {second:?}"
    );
    press(&mut app, KeyCode::End);
    let (last, page) = shown(&mut app);
    assert!(last.contains(&40) && page.contains("▌  ↵ open"), "{page}");
    assert!(page.contains("r#40  n40n"), "{page}");

    let mut held = long(1);
    held["handoff"] = json!({"handoff": {"brief": {"goal": LONG.repeat(9)}}});
    app.load(Ok(rows(vec![], vec![held])));
    let (_, page) = shown(&mut app);
    assert!(page.contains("↵ shows the rest"), "{page}");
    let mut item = queued("o/r#1", None);
    item["after"] = json!(vec!["o/r#7"; 40]);
    let page = screen(&mut queue(vec![item], 0), 80, 24);
    assert!(page[21].trim() == "…", "{page:#?}");
}

#[test]
fn the_details_are_of_the_lane_now_selected_when_the_one_before_leaves() {
    let with_goal = |n: i64| {
        let mut lane = lane(n, "t", "idle");
        lane["handoff"] = json!({"handoff": {"brief": {"goal": format!("goal {n}")}}});
        lane
    };
    let mut app = app(vec![], vec![with_goal(1), with_goal(2)]);
    app.tab = Tab::Lanes;
    press(&mut app, KeyCode::End);
    assert!(screen(&mut app, 80, 24).join("").contains("goal 2"));
    app.load(Ok(rows(vec![], vec![with_goal(1)])));
    let shown = screen(&mut app, 80, 24).join("");
    assert!(
        shown.contains("goal 1") && !shown.contains("goal 2"),
        "{shown}"
    );
}

#[test]
fn why_a_machine_was_not_read_again_is_whole_and_its_items_stay() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    let read = || Read::State("server".into());
    app.found(read(), Ok(vec![state(json!({}))]));
    app.found(read(), Err(LONG.into()));
    let shown = screen(&mut app, 80, 45).join("\n");
    let (above, list) = shown.split_at(shown.find("ISSUE").unwrap());
    assert!(above.contains("! ") && words_in_order(above), "{shown}");
    assert!(list.contains("r#3"), "{shown}");
}

#[test]
fn a_refresh_keeps_the_selected_row_on_the_screen_but_never_undoes_a_scroll() {
    let lanes = |goal: &str| {
        let mut lanes: Vec<_> = (1..=40).map(|n| lane(n, "t", "idle")).collect();
        lanes[39]["handoff"] = json!({"handoff": {"brief": {"goal": goal}}});
        Ok::<_, String>(rows(vec![], lanes))
    };
    let selected = |app: &mut App| list_of(&screen(app, 80, 24)).contains("#40");
    let mut app = App::default();
    app.load(Ok(rows(vec![], vec![lane(40, "t", "idle")])));
    app.load(lanes(""));
    app.tab = Tab::Lanes;
    assert!(selected(&mut app), "it moved before the tab was opened");
    app.load(lanes(&LONG.repeat(9)));
    assert!(selected(&mut app), "its details grew");
    for _ in 0..5 {
        app.on(Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }));
    }
    assert!(!selected(&mut app));
    app.load(lanes(""));
    assert!(!selected(&mut app), "the list was scrolled away from it");
    let mut with_inbox = lanes("").unwrap();
    with_inbox.inbox = vec![question(1, "q")];
    app.load(Ok(with_inbox));
    app.tab = Tab::Inbox;
    screen(&mut app, 80, 24);
    app.tab = Tab::Lanes;
    assert!(!selected(&mut app), "another tab moved it");
}

#[test]
fn a_page_down_on_usage_skips_no_line_under_a_long_reason() {
    let mut app = queue(vec![], 0);
    app.tab = Tab::Usage;
    let named = |n: usize| {
        let mut row = account(41.0);
        row["name"] = json!(format!("n{n}n"));
        row
    };
    app.found(Read::Plans(u32::MAX), Ok((0..20).map(named).collect()));
    app.found(Read::Plans(300), Err(LONG.repeat(3)));
    let shown = |app: &mut App| -> Vec<usize> {
        let page = screen(app, 80, 24).join("");
        (0..20)
            .filter(|n| page.contains(&format!("n{n}n")))
            .collect()
    };
    let first = shown(&mut app);
    press(&mut app, KeyCode::PageDown);
    let second = shown(&mut app);
    assert!(
        second[0] > 0 && second[0] <= first[first.len() - 1] + 1,
        "{first:?} {second:?}"
    );
}

fn home(inbox: Vec<Value>, lanes: Vec<Value>) -> App {
    let mut app = app(inbox, lanes);
    app.tab = Tab::Home;
    app
}

#[test]
fn the_ui_starts_on_home_and_the_keys_of_the_other_pages_stay() {
    let mut app = App::default();
    app.load(Ok(rows(vec![], vec![])));
    assert_eq!(app.tab, Tab::Home);
    let pages = [
        Tab::Inbox,
        Tab::Lanes,
        Tab::Queue,
        Tab::Usage,
        Tab::Merges,
        Tab::Home,
    ];
    for (key, tab) in ['1', '2', '3', '4', '5', '0'].into_iter().zip(pages) {
        press(&mut app, KeyCode::Char(key));
        assert_eq!(app.tab, tab);
    }
    for tab in pages {
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.tab, tab);
    }
    for tab in pages[..5].iter().rev() {
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.tab, *tab);
    }
}

fn at(shown: &[String], text: &str) -> usize {
    let line = shown.iter().position(|l| l.contains(text));
    line.unwrap_or_else(|| panic!("no {text}: {shown:#?}"))
}

/// What `stats --daily` says: `today` has whether each PR of today went without the owner.
fn daily(today: &[bool], week: [[u64; 2]; 2]) -> Value {
    let number = |n: u64| json!({"value": n, "lanes": []});
    let period = |[merged, alone]: [u64; 2]| {
        json!({"start": "2026-01-02T00:00:00.000Z", "merged": number(merged),
            "without_owner": number(alone)})
    };
    let alone = today.iter().filter(|alone| **alone).count();
    let pr = |alone: &bool| {
        let did: &[&str] = if *alone { &[] } else { &["answered"] };
        json!({"merged_at": "2026-01-02T09:00:00.000Z", "stepped_in": did})
    };
    let mut prs: Vec<Value> = today.iter().map(pr).collect();
    prs.push(json!({"merged_at": "2026-01-01T09:00:00.000Z", "stepped_in": []}));
    json!({"now": "2999-01-01T00:00:00.000Z", "prs": prs, "total": {
        "today": {"now": period([today.len() as u64, alone as u64]), "before": period([5, 5])},
        "week": {"now": period(week[0]), "before": period(week[1])}}})
}

fn found_daily(app: &mut App, daily: Value) {
    app.found(Read::Daily(None), Ok(vec![daily]));
}

/// (case no-colour)
#[test]
fn home_shows_the_day_from_80_columns_up() {
    let mut app = home(
        vec![question(1, "which?")],
        vec![lane(1, "one", "working"), lane(2, "two", "idle")],
    );
    found_daily(&mut app, daily(&[true, false, true], [[8, 6], [10, 7]]));
    for (width, height) in [(80, 24), (120, 35), (170, 45)] {
        let shown = screen(&mut app, width, height);
        let parts = [
            "merged today",
            "■ □ ■",
            "■ 2 without you",
            "Needs you",
            "which?",
            "y yes",
            "Working now",
            "0 queued",
        ];
        let lines = parts.map(|part| at(&shown, part));
        assert!(lines.is_sorted(), "{lines:?} {shown:#?}");
        let names = &shown[lines[0]];
        for name in ["agents working", "need you", "merged without you"] {
            assert!(names.contains(name), "{name}: {shown:#?}");
        }
        for says in [
            "5 by now yesterday",
            "4 places free",
            "oldest waits",
            "70% week before",
        ] {
            assert!(shown[lines[0] + 4].contains(says), "{says}: {shown:#?}");
        }
        for (row, large) in super::theme::large("75%").iter().enumerate() {
            assert!(
                shown[lines[0] + 1 + row].contains(large.trim_end()),
                "{shown:#?}"
            );
        }
        assert!(
            shown[lines[2]].contains("□ 1 you stepped in on"),
            "{shown:#?}"
        );
        assert!(shown[at(&shown, "? one ")].contains("●●◐○○"), "{shown:#?}");
    }
}

#[test]
fn the_dots_say_which_step_a_lane_is_at() {
    for (step, dots) in [
        ("claimed", "◐○○○○"),
        ("building", "●◐○○○"),
        ("checking", "●●◐○○"),
        ("in review", "●●◐○○"),
        ("waiting for CI", "●●●◐○"),
        ("ready", "●●●●◐"),
        ("a step of a newer chaperone", "◐○○○○"),
    ] {
        let mut row = lane(1, "t", "working");
        row["step"] = json!(step);
        let shown = screen(&mut home(vec![], vec![row]), 80, 24).join("\n");
        assert!(shown.contains(dots), "{step}: {shown}");
    }
}

/// (case none)
#[test]
fn a_day_with_nothing_in_it_makes_no_number_up() {
    let mut app = home(vec![], vec![]);
    let shown = screen(&mut app, 80, 24).join("\n");
    assert!(shown.contains("Reading the numbers"), "{shown}");
    found_daily(&mut app, daily(&[], [[0, 0], [0, 0]]));
    let shown = screen(&mut app, 80, 24).join("\n");
    for says in [
        "Nothing merged yet today",
        "none this week",
        "all clear",
        "Nothing needs you",
        "No lane is running",
    ] {
        assert!(shown.contains(says), "{says}: {shown}");
    }
    assert!(!shown.contains('%') && !shown.contains("y yes"), "{shown}");
}

/// (case daily-unread)
#[test]
fn numbers_not_read_again_stay_with_their_age_and_why() {
    let mut app = home(vec![], vec![]);
    let failed = |app: &mut App| app.found(Read::Daily(None), Err("no space".into()));
    failed(&mut app);
    let shown = screen(&mut app, 80, 24);
    assert!(shown[at(&shown, "not read: no space")].contains('!'));
    assert!(!shown.join("").contains("Nothing merged"), "{shown:#?}");
    let mut old = daily(&[true, true], [[8, 6], [10, 7]]);
    old["now"] = json!("2026-01-02T10:00:00.000Z");
    found_daily(&mut app, old);
    failed(&mut app);
    let shown = screen(&mut app, 80, 24);
    let line = &shown[at(&shown, "■ 2 without you")];
    assert!(
        line.contains(" as of ") && line.contains("! not read: no space"),
        "{line}"
    );
}

#[test]
fn home_starts_with_the_numbers_kept_last() {
    let mut app = App::default();
    app.daily = daily(&[true], [[8, 6], [10, 7]]);
    app.daily["counts"] = json!([3, 2]);
    let shown = screen(&mut app, 80, 24);
    at(&shown, "Reading the ledger");
    let numbers = at(&shown, "merged today") + 1;
    for (row, large) in super::theme::large("3").iter().enumerate() {
        assert!(
            shown[numbers + row].contains(large.trim_end()),
            "{shown:#?}"
        );
    }
    assert!(!shown.join("").contains("all clear"), "{shown:#?}");
}

#[test]
fn home_shows_a_long_question_whole_where_there_is_room() {
    let long = format!("{}theend", "word ".repeat(40));
    let mut app = home(vec![question(1, &long)], vec![lane(1, "t", "idle")]);
    for width in [80, 140] {
        let shown = screen(&mut app, width, 40).join("\n");
        assert_eq!(shown.matches("theend").count(), 1, "{shown}");
    }
}

#[test]
fn what_a_yes_does_and_the_advice_are_whole_at_80_by_24() {
    let long = |end: &str| format!("{}{end}", "word ".repeat(20));
    let mut asked = question(1, "which?");
    asked["decide"] = json!({"asks": "which?", "where": long("w"), "why": long("w"),
        "checked": long("w"), "yes": long("theyes"), "advice": long("theadvice"), "by_hand": []});
    let lanes = (1..=9).map(|n| lane(n, &format!("name{n}."), "idle"));
    let mut app = home(vec![asked], lanes.collect());
    let shown = screen(&mut app, 80, 24);
    for part in ["theyes", "theadvice", "y yes", "name1.", "8 more, 2 opens"] {
        at(&shown, part);
    }
}

#[test]
fn at_80_by_24_the_item_is_whole_beside_a_long_last_line() {
    let long = |end: &str| format!("{}{end}", "word ".repeat(20));
    let mut asked = question(1, "which?");
    asked["decide"] = json!({"asks": "which?", "where": "w", "why": "w", "checked": "w",
        "yes": long("theyes"), "advice": long("theadvice"), "by_hand": []});
    let mut app = home(vec![asked], vec![lane(1, "name1.", "idle")]);
    app.plans_error = Some(long("why"));
    app.bots_line = Some(json!({"group": "bots", "failed": 3,
        "unread": {"one": "x", "two": "x", "three": "x", "four": "x", "five": "x"}}));
    let shown = screen(&mut app, 80, 24);
    for part in [
        "theyes",
        "theadvice",
        "y yes",
        "name1.",
        "! 0 queued. 3 wrong: accounts, bots, bots not read",
    ] {
        at(&shown, part);
    }
    let shown = screen(&mut app, 80, 30);
    for part in ["4 says why", "3 failed", "bots not read: five", "theadvice"] {
        at(&shown, part);
    }
    app.bots_line = Some(json!({"group": "bots", "failed": 0, "unread": {"one": "x",
        "two": "x", "three": "x", "four": "x", "five": "x", "six": "x", "seven": "x",
        "eight": "x", "nine": "x", "ten": "x", "eleven": "x", "twelve": "x"}}));
    app.plans_error = None;
    at(&screen(&mut app, 80, 24), "! 0 queued. bots not read: ");
    let shown = screen(&mut app, 80, 20);
    at(&shown, "… more on its page");
    at(&shown, "y yes");
}

#[test]
fn home_says_which_pr_merges_first() {
    let mut first = ready(1);
    first["order"] = json!("merge o/r#5 before this: both change the same file");
    first["decide"] = json!({"asks": "Merge o/r#9?", "where": "w", "why": "w", "checked": "w",
        "yes": "merges it", "advice": "merge it", "by_hand": []});
    let mut app = home(vec![first], vec![lane(1, "t", "idle")]);
    for height in [24, 40] {
        let shown = screen(&mut app, 80, height);
        at(&shown, "merge o/r#5 before this");
        at(&shown, "Advice");
    }
}

#[test]
fn a_filter_never_makes_home_say_all_clear() {
    let mut app = home(vec![question(1, "which?")], vec![lane(1, "t", "idle")]);
    app.filter = "nothing has this".into();
    let shown = screen(&mut app, 120, 40);
    at(&shown, "oldest waits");
    at(&shown, "No match");
    assert!(!shown.join("\n").contains("all clear"), "{shown:#?}");
}

#[test]
fn home_offers_a_yes_to_a_pr_only_once_its_lane_was_read() {
    let mut app = home(vec![ready(1)], vec![]);
    let shown = screen(&mut app, 80, 24);
    assert!(!shown.join("\n").contains("y yes"), "{shown:#?}");
    at(&shown, "l later");
    press(&mut app, KeyCode::Char('y'));
    assert!(app.dialog.is_none());
    at(
        &screen(&mut app, 80, 24),
        "It cannot be merged from here yet",
    );
}

#[test]
fn a_yes_to_options_without_advice_leaves_the_answer_to_the_owner() {
    let mut app = home(vec![question(1, "which?")], vec![lane(1, "t", "idle")]);
    screen(&mut app, 80, 24);
    press(&mut app, KeyCode::Char('y'));
    assert!(matches!(&app.dialog, Some(Dialog::Answer { text, .. }) if text.is_empty()));
}

/// (case many)
#[test]
fn home_says_what_it_has_no_room_for() {
    let long = "word ".repeat(200);
    let lanes = (1..=30).map(|n| lane(n, &format!("name{n}. {long}"), "idle"));
    let mut asked = question(1, &long);
    asked["decide"] = json!({"asks": long, "where": long, "why": long, "checked": long,
        "yes": long, "advice": long, "by_hand": []});
    let mut app = home(vec![asked, ready(2), ready(3)], lanes.collect());
    found_daily(&mut app, daily(&[true; 300], [[8, 6], [10, 7]]));
    for (width, height) in [(80, 24), (170, 40)] {
        let shown = screen(&mut app, width, height);
        let head = &shown[at(&shown, "Working now")];
        let more = head.split(" more, 2 opens").next().unwrap();
        let more: usize = more.rsplit(' ').next().unwrap().parse().unwrap();
        let listed = shown.iter().filter(|l| l.contains("name")).count();
        assert!(listed > 0 && listed + more == 30, "{shown:#?}");
        assert!(
            shown.join("").contains("2 more after this one"),
            "{shown:#?}"
        );
        assert!(shown.join("").contains("■…"), "{shown:#?}");
        for part in ["Where ", "Why ", "Checked ", "A yes ", "Advice ", "y yes"] {
            at(&shown, part);
        }
    }
}

#[test]
fn merged_today_is_what_merged_since_midnight_here() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let ledger = Ledger::open_and_migrate(&db).unwrap();
    let me = Actor {
        agent: Some("lane".into()),
        session: Some("s".into()),
    };
    let day = ledger.day_began().unwrap();
    assert!(day <= ledger.now().unwrap());
    let long_ago = "2020-01-01T00:00:00.000Z";
    for (n, merged_at) in [(1, Some(&*day)), (2, Some(long_ago)), (3, None)] {
        let new = CreateInput {
            title: format!("title {n}"),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        ledger.work_create(&me, &new, None, false).unwrap().unwrap();
        let claim = ClaimInput::default();
        let claimed = ledger.work_claim(&me, n, &claim, None, false);
        claimed.unwrap().unwrap();
        let pr = format!("o/r#{n}");
        let handoff = json!({"summary": "s", "commit": "a".repeat(40), "pull_request": pr});
        let handoff = serde_json::from_value(handoff).unwrap();
        let handed = ledger.work_handoff(&me, n, &handoff, None, None, false);
        handed.unwrap().unwrap();
        if let Some(at) = merged_at {
            let merged = chaperone_core::checks::MergedInput {
                work: n,
                pr,
                merge_sha: "b".repeat(40),
                head: "a".repeat(40),
                merged_at: at.into(),
                patch_id: None,
            };
            ledger.work_merged(&me, &merged).unwrap().unwrap();
        }
    }
    let machines = Machines::load(&db).unwrap();
    let read = Read::Daily(Some([4, 1])).run(&db, &machines).unwrap();
    let mut app = home(vec![], vec![]);
    app.found(Read::Daily(Some([4, 1])), Ok(read.clone()));
    let shown = screen(&mut app, 80, 40);
    let squares = &shown[at(&shown, "without you  ") - 1];
    assert_eq!(squares.trim().chars().count(), 1, "{shown:#?}");
    assert_eq!(
        super::data::last_numbers(&db),
        read[0],
        "the next start has them"
    );
    assert_eq!(read[0]["counts"], json!([4, 1]));
}

/// (case machine-unread)
#[test]
fn home_tells_of_a_machine_when_any_of_its_four_readings_failed() {
    let dir = tempfile::tempdir().unwrap();
    let fine = json!({"server": {"status": "kept", "error": null, "age_secs": 120}});
    let failed = json!({"server": {"status": "error", "error": "no route", "age_secs": 9000}});
    for bad in 0..4 {
        let mut app = two_machines(dir.path());
        app.tab = Tab::Home;
        let mut read = [(); 4].map(|()| fine.clone());
        let load = |app: &mut App, read: &[Value; 4]| {
            let [inbox, lanes, queue, numbers] = read.clone();
            app.load(Ok(Snapshot {
                read: [inbox, lanes, queue],
                ..rows(vec![], vec![on("server", lane(1, "far", "idle"))])
            }));
            let mut daily = daily(&[], [[0, 0], [0, 0]]);
            daily["machines"] = numbers;
            found_daily(app, daily);
            screen(app, 100, 40).join("\n")
        };
        let shown = load(&mut app, &read);
        assert!(
            shown.contains("all clear") && shown.contains("achines are fine"),
            "{shown}"
        );
        read[bad] = failed.clone();
        let shown = load(&mut app, &read);
        for part in [
            "Nothing needs you here, but not every",
            "! not all read",
            "(no route)",
        ] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        assert!(
            !shown.contains("all clear") && !shown.contains("are fine"),
            "{shown}"
        );
    }
}

#[test]
fn a_working_lane_moves_on_home_too() {
    assert!(home(vec![], vec![lane(1, "t", "working")]).moves());
    assert!(!home(vec![], vec![lane(1, "t", "idle")]).moves());
}

fn full_home() -> App {
    let repo = json!({"group": "repo", "state": "looked after", "level": "watch", "repo": "o/r"});
    let inbox = vec![question(1, "which?"), ready(2), repo];
    let mut data = rows(inbox, vec![lane(1, "one", "idle"), lane(2, "two", "idle")]);
    for row in &mut data.lanes {
        row["pane"] = json!("p1");
    }
    data.queue = vec![queued("o/r#7", None), queued("o/r#8", None)];
    let mut app = App::default();
    app.load(Ok(data));
    app.found(Read::KeptPlans, Ok(vec![account(41.0)]));
    app
}

#[test]
fn the_arrows_walk_the_item_and_the_lanes_of_home_and_an_empty_part_too() {
    for (mut app, rows) in [(home(vec![], vec![]), 2), (full_home(), 3)] {
        for row in 0..rows {
            let shown = screen(&mut app, 80, 40);
            assert!(shown.iter().any(|l| l.starts_with('▌')), "{shown:#?}");
            let part = if row == 0 { Tab::Inbox } else { Tab::Lanes };
            assert_eq!(app.selected_row().unwrap().0, part);
            press(&mut app, KeyCode::Down);
        }
        assert_eq!(app.selected(), rows - 1, "it stops at the last row");
    }
}

#[test]
fn enter_on_home_opens_the_lane_over_it_or_the_page_of_an_empty_part() {
    for (down, work) in [(0, 1), (2, 2)] {
        let mut app = full_home();
        screen(&mut app, 80, 24);
        (0..down).for_each(|_| drop(press(&mut app, KeyCode::Down)));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.page, Some((String::new(), work)));
        press(&mut app, KeyCode::Esc);
        assert_eq!((app.tab, app.page.is_none()), (Tab::Home, true));
        assert_eq!(app.selected(), down);
    }
    for (down, tab) in [(0, Tab::Inbox), (1, Tab::Lanes)] {
        let mut app = home(vec![], vec![]);
        (0..down).for_each(|_| drop(press(&mut app, KeyCode::Down)));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.tab, tab);
    }
}

#[test]
fn a_row_on_home_is_acted_on_there() {
    for row in [0, 1] {
        let mut app = full_home();
        screen(&mut app, 80, 24);
        (0..row).for_each(|_| drop(press(&mut app, KeyCode::Down)));
        assert_eq!(press(&mut app, KeyCode::Char('m')), None);
        assert!(app.dialog.is_none(), "lane 1 is not ready");
        press(&mut app, KeyCode::Char('a'));
        type_text(&mut app, "blue");
        let job = press(&mut app, KeyCode::Enter);
        assert!(matches!(job, Some(Job::Answer { id: 10, .. })), "{job:?}");
        app.done(false, Ok("Answered".into()));
        let job = press(&mut app, KeyCode::Char('g'));
        assert!(matches!(job, Some(Job::Jump { .. })), "{job:?}");
    }
    let mut app = full_home();
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Char('m'));
    let job = press(&mut app, KeyCode::Enter);
    assert!(matches!(job, Some(Job::Merge { work: 2, .. })), "{job:?}");
    for key in ['p', 's'] {
        let mut app = full_home();
        assert_eq!(press(&mut app, KeyCode::Char(key)), None);
        let shown = screen(&mut app, 80, 24).join("");
        assert!(shown.contains("works on the Queue page: 3"), "{shown}");
    }
}

fn dialog_text(app: &App) -> String {
    match &app.dialog {
        Some(Dialog::Answer { text, .. }) => text.iter().collect(),
        _ => panic!("no answer is asked for"),
    }
}

#[test]
fn y_and_n_on_a_question_fill_the_answer_in_and_enter_sends_it() {
    let mut choice = question(1, "a or b?");
    choice["recommendation"] = json!("b, it is smaller");
    let mut command = choice.clone();
    command["act"] = json!("delete the branch");
    command["decide"] = json!({"asks": "a or b?", "where": "w", "why": "w", "checked": "c",
        "yes": "lets the lane run it", "plan": false, "advice": "a", "by_hand": []});
    let mut older_command = command.clone();
    older_command["decide"]
        .as_object_mut()
        .unwrap()
        .remove("plan");
    older_command["options"] = json!(["yes, do it", "No, keep it"]);
    let mut plain = choice.clone();
    plain["options"] = json!([]);
    let mut start = plain.clone();
    start["decide"] = json!({"asks": "Start?", "where": "w", "why": "w", "checked": "c",
        "yes": "approves the plan", "plan": true, "advice": "a", "by_hand": []});
    start["recommendation"] = json!("start it, it is under the cap");
    let mut older = start.clone();
    older["decide"].as_object_mut().unwrap().remove("plan");
    let mut one_way = plain.clone();
    one_way["reason"] = json!("question.one_way");
    let mut hold = choice.clone();
    hold["recommendation"] = json!("no: split it first");
    let mut plan = hold.clone();
    plan["options"] = json!(["Yes, start it", "no: what else"]);
    let mut two = choice.clone();
    two["options"] = json!(["yes, drop it", "yes, but keep a backup"]);
    two["recommendation"] = json!("yes, but keep a backup");
    for (row, key, said) in [
        (&choice, 'y', "b, it is smaller"),
        (&choice, 'n', "no"),
        (&command, 'y', "yes"),
        (&command, 'n', "no"),
        (&older_command, 'n', "No, keep it"),
        (&plan, 'n', "no: what else"),
        (&plain, 'n', "no"),
        (&plain, 'y', "b, it is smaller"),
        (&start, 'y', "yes"),
        (&older, 'y', "start it, it is under the cap"),
        (&one_way, 'y', "b, it is smaller"),
        (&two, 'y', "yes, but keep a backup"),
        (&hold, 'y', "no: split it first"),
        (&plan, 'y', "yes"),
    ] {
        let mut app = home(vec![row.clone()], vec![lane(1, "t", "idle")]);
        screen(&mut app, 80, 24);
        press(&mut app, KeyCode::End);
        assert_eq!(
            press(&mut app, KeyCode::Char(key)),
            None,
            "nothing is sent yet"
        );
        assert_eq!(dialog_text(&app), said);
        let job = press(&mut app, KeyCode::Enter);
        assert!(
            matches!(&job, Some(Job::Answer { id: 10, text, .. }) if text == said),
            "{job:?}"
        );
    }
}

#[test]
fn n_sends_no_bare_no_to_a_command_of_an_older_chaperone() {
    let decide = json!({"asks": "Drop it?", "where": "w", "why": "w", "checked": "c",
        "yes": "lets the lane run it", "advice": "a", "by_hand": []});
    for (options, decide) in [
        (json!([]), decide.clone()),
        (json!(["yes", "later"]), decide),
        (json!([]), Value::Null),
    ] {
        let mut asked = on("server", question(1, "Drop it?"));
        asked["options"] = options;
        asked["act"] = json!("drop the table");
        asked["decide"] = decide;
        let mut app = home(vec![asked], vec![]);
        screen(&mut app, 120, 24);
        assert_eq!(press(&mut app, KeyCode::Char('n')), None);
        assert!(app.dialog.is_none());
        let said = "Not answered: server could take a no as a yes. Update its chaperone";
        at(&screen(&mut app, 120, 24), said);
    }
}

fn click(app: &mut App, text: &str) -> Option<Job> {
    let shown = screen(app, 80, 24);
    let row = at(&shown, text);
    let column = shown[row][..shown[row].find(text).unwrap()].chars().count();
    click_at(app, column as u16, row as u16)
}

fn click_at(app: &mut App, column: u16, row: u16) -> Option<Job> {
    app.on(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }))
}

#[test]
fn a_double_click_on_yes_merges_nothing() {
    let mut app = home(vec![ready(1)], vec![lane(1, "t", "idle")]);
    assert_eq!(click(&mut app, "y yes"), None);
    let spot = app.mouse;
    screen(&mut app, 80, 24);
    assert_eq!(click_at(&mut app, spot.x, spot.y), None);
    assert_eq!(click(&mut app, "↵ merge"), None, "wherever it lands");
    assert!(matches!(app.dialog, Some(Dialog::Merge { .. })) && !app.busy);
    app.opened = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
    let job = click(&mut app, "↵ merge");
    assert!(matches!(job, Some(Job::Merge { work: 1, .. })), "{job:?}");
}

/// (case merge-asks)
#[test]
fn y_on_a_pr_asks_again_with_the_commit_and_n_merges_nothing() {
    let mut held = lane(1, "t", "idle");
    held["handoff"] = json!({"handoff": {"commit": "abc1234def"}});
    let mut app = home(vec![ready(1), ready(2)], vec![held, lane(2, "t", "idle")]);
    screen(&mut app, 80, 24);
    assert_eq!(press(&mut app, KeyCode::Char('y')), None);
    assert!(matches!(app.dialog, Some(Dialog::Merge { .. })));
    assert!(screen(&mut app, 80, 24).join("").contains("abc1234"));
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialog.is_none() && app.writing.is_empty());
    screen(&mut app, 80, 24);
    for _ in 0..2 {
        assert_eq!(press(&mut app, KeyCode::Char('y')), None);
        assert!(matches!(app.dialog, Some(Dialog::Merge { .. })) && !app.busy);
    }
    let job = press(&mut app, KeyCode::Enter);
    assert!(matches!(&job, Some(Job::Merge { work: 1, head, .. }) if head == "abc1234def"));
    app.done(false, Err("no".into()));
    press(&mut app, KeyCode::Esc);

    screen(&mut app, 80, 24);
    assert_eq!(press(&mut app, KeyCode::Char('n')), None);
    let shown = screen(&mut app, 80, 24).join("");
    assert!(
        shown.contains("Not merged. It comes back after the 1 other"),
        "{shown}"
    );
    assert_eq!(app.needs()[0]["work_id"], 2);
}

/// (case item-stays)
#[test]
fn a_new_item_never_takes_the_place_of_the_one_shown() {
    let lanes = || vec![lane(1, "t", "idle"), lane(2, "t", "idle")];
    let mut app = home(vec![question(2, "the second?")], lanes());
    screen(&mut app, 80, 24);
    let both = || vec![question(1, "the first?"), question(2, "the second?")];
    app.load(Ok(rows(both(), lanes())));
    press(&mut app, KeyCode::Char('y'));
    press(&mut app, KeyCode::Char('b'));
    let job = press(&mut app, KeyCode::Enter);
    assert!(matches!(job, Some(Job::Answer { id: 20, .. })), "{job:?}");
    app.done(false, Ok("Answered".into()));
    assert!(screen(&mut app, 80, 24).join("").contains("the second?"));
    press(&mut app, KeyCode::Char('l'));
    assert!(screen(&mut app, 80, 24).join("").contains("the first?"));
    app.load(Ok(rows(both(), lanes())));
    press(&mut app, KeyCode::Char('l'));
    assert!(screen(&mut app, 80, 24).join("").contains("the second?"));
}

/// (case item-gone)
#[test]
fn a_key_for_an_item_that_left_does_nothing_to_the_next_one() {
    for key in ['y', 'n', 'l', 'a', 'm', 'g', 'f'] {
        let lanes = || vec![lane(1, "t", "idle"), lane(2, "t", "idle")];
        let mut app = home(vec![question(1, "the first?"), ready(2)], lanes());
        screen(&mut app, 80, 24);
        app.load(Ok(rows(vec![ready(2)], lanes())));
        assert_eq!(press(&mut app, KeyCode::Char(key)), None, "{key}");
        assert!(app.dialog.is_none(), "{key}");
        let shown = screen(&mut app, 80, 24).join("");
        assert!(shown.contains("Another item is here now"), "{key}: {shown}");
        press(&mut app, KeyCode::Char('y'));
        assert!(app.dialog.is_some(), "it was drawn since");
    }
}

#[test]
fn what_takes_no_yes_is_only_opened_or_put_off() {
    let stuck = json!({"group": "blocked", "state": "red CI", "work_id": 1, "key": "o/r#1",
        "repo": "o/r", "why": "a test failed"});
    let mut app = home(vec![stuck], vec![lane(1, "t", "idle")]);
    let shown = screen(&mut app, 80, 24).join("\n");
    assert!(
        shown.contains("a test failed") && shown.contains("l later"),
        "{shown}"
    );
    assert!(!shown.contains("y yes"), "{shown}");
    for key in ['y', 'n'] {
        press(&mut app, KeyCode::Char(key));
        assert!(app.dialog.is_none());
        assert!(
            screen(&mut app, 80, 24)
                .join("")
                .contains("takes no yes or no")
        );
    }
}

#[test]
fn a_click_on_a_button_does_what_its_key_does() {
    for (button, key) in [("y yes", 'y'), ("n no", 'n'), ("l later", 'l')] {
        let new = || {
            let mut app = full_home();
            screen(&mut app, 80, 24);
            app
        };
        let (mut clicked, mut pressed) = (new(), new());
        let shown = screen(&mut clicked, 80, 24);
        let row = at(&shown, "y yes");
        let column = shown[row].chars().collect::<Vec<_>>();
        let button: Vec<char> = button.chars().collect();
        let column = column.windows(button.len()).position(|w| w == button);
        clicked.on(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: column.unwrap() as u16,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        }));
        press(&mut pressed, KeyCode::Char(key));
        clicked.mouse = pressed.mouse;
        assert_eq!(screen(&mut clicked, 80, 24), screen(&mut pressed, 80, 24));
        assert!(clicked.dialog.is_some() || clicked.toast.is_some(), "{key}");
    }
}

#[test]
fn a_refresh_keeps_the_lane_selected_on_home() {
    let lanes = || vec![lane(1, "one", "idle"), lane(2, "two", "idle")];
    let mut app = home(vec![], lanes());
    press(&mut app, KeyCode::End);
    let at = |app: &App| {
        let (part, row) = app.selected_row().unwrap();
        (part, row["work_id"].as_i64())
    };
    assert_eq!(at(&app), (Tab::Lanes, Some(2)));
    app.load(Ok(rows(vec![question(1, "q"), ready(2)], lanes())));
    assert_eq!(at(&app), (Tab::Lanes, Some(2)));
    app.load(Ok(rows(vec![question(1, "q")], lanes()[..1].to_vec())));
    assert_eq!(at(&app), (Tab::Lanes, Some(1)), "its place among the lanes");
    app.load(Ok(rows(vec![], vec![])));
    assert_eq!(at(&app), (Tab::Lanes, None));
}

#[test]
fn the_selected_lane_of_many_is_on_the_screen_and_a_second_click_opens_it() {
    let lanes = (1..=200).map(|n| lane(n, &format!("name{n}."), "idle"));
    let mut app = home(vec![question(1, "which?")], lanes.collect());
    for (width, height) in [(80, 24), (170, 24)] {
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Down);
        for n in 1..=200 {
            let shown = screen(&mut app, width, height);
            let row = &shown[at(&shown, &format!("name{n}."))];
            assert!(row.starts_with('▌'), "{shown:#?}");
            assert!(shown.last().unwrap().contains("↵ open"), "{shown:#?}");
            let listed = shown.iter().filter(|l| l.contains("name")).count();
            let more = format!("{} more, 2 opens", 200 - listed);
            assert!(shown.join("").contains(&more), "{more}: {shown:#?}");
            press(&mut app, KeyCode::Down);
        }
        let shown = screen(&mut app, width, height);
        let row = at(&shown, "name199.");
        for _ in 0..2 {
            assert!(app.page.is_none());
            app.on(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 5,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            }));
            screen(&mut app, width, height);
        }
        assert_eq!(app.page.take().map(|p| p.1), Some(199));
    }
}

#[test]
fn home_says_what_is_left_on_each_account_and_never_a_guess() {
    let with = |name: &str, change: &dyn Fn(&mut Value)| {
        let mut row = account(41.0);
        row["name"] = json!(name);
        change(&mut row);
        row
    };
    let mut app = full_home();
    app.found(
        Read::KeptPlans,
        Ok(vec![
            with("two", &|r| {
                let five =
                    json!({"name": "5 h", "left_percent": 8, "resets_at": "2999-01-01T00:00:00Z"});
                r["windows"].as_array_mut().unwrap().push(five);
            }),
            with("past", &|r| {
                r["windows"][0]["resets_at"] = json!("2026-01-01T00:00:00Z")
            }),
            with("failed", &|r| r["error"] = json!("no route")),
            with("never", &|r| {
                (r["windows"], r["read_at"]) = (json!([]), Value::Null)
            }),
        ]),
    );
    let shown = screen(&mut app, 160, 50);
    let foot = shown[at(&shown, "2 queued.")..].join(" ");
    let foot = foot.split_whitespace().collect::<Vec<_>>().join(" ");
    for said in [
        "! 2 queued. claude two: week 41% left, 5 h 8% left resets in",
        "claude failed: week 41% left. Not read again: no route",
        "claude never: not read yet: 4 reads it",
    ] {
        assert!(foot.contains(said), "{said}: {foot}");
    }
    assert!(
        !foot.contains("claude past") && !foot.contains("are fine"),
        "{foot}"
    );
    app.found(Read::KeptPlans, Ok(vec![account(41.0)]));
    at(
        &screen(&mut app, 80, 24),
        "2 queued. Accounts and machines are fine",
    );
}

#[test]
fn home_reads_accounts_without_asking_and_says_how_to_list_one() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let mut app = home(vec![], vec![]);
    assert!(!screen(&mut app, 80, 40).join("").contains("Accounts"));
    no_bots(&mut app);
    found_daily(&mut app, daily(&[], [[0, 0], [0, 0]]));
    assert_eq!(app.wants(), [Read::KeptPlans]);
    let machines = Machines::load(&db).unwrap();
    app.found(Read::KeptPlans, Read::KeptPlans.run(&db, &machines));
    assert_eq!(app.wants(), [], "not again at once");
    let shown = screen(&mut app, 80, 40).join("");
    assert!(
        shown.contains("! 0 queued. the accounts were not read, 4 says why"),
        "{shown}"
    );

    Ledger::open_and_migrate(&db).unwrap();
    let asked = dir.path().join("asked");
    let list = format!(
        "machine = 'mac'\n[[account]]\ntool = 'claude'\nname = 'work'\nconfig_dir = '/nowhere'\n\
         [[remote]]\nmachine = 'server'\ncommand = ['sh', '-c', 'touch {}; echo no route >&2; exit 1']\n",
        asked.display()
    );
    std::fs::write(dir.path().join("plans.toml"), list).unwrap();
    let read = Read::KeptPlans.run(&db, &machines).unwrap();
    assert!(read.len() == 2 && read.iter().all(|r| r["error"].is_null()));
    assert!(!asked.exists() && !dir.path().join("plans-last.json").exists());
    let line = |app: &mut App| {
        let shown = screen(app, 120, 40);
        let row = shown.iter().find(|l| l.contains(" server:"));
        row.unwrap_or_else(|| panic!("{shown:#?}")).clone()
    };
    app.found(Read::KeptPlans, Ok(read));
    assert!(line(&mut app).contains("not read yet: 4 reads it"));
    Read::Plans(300).run(&db, &machines).unwrap();
    assert!(asked.exists());
    app.found(Read::KeptPlans, Read::KeptPlans.run(&db, &machines));
    assert!(line(&mut app).contains("no route"), "{}", line(&mut app));
    app.tab = Tab::Usage;
    assert_eq!(app.wants(), [Read::Plans(300)], "Usage asks the tools");
}

#[test]
fn home_fits_a_tiny_screen_and_prints_no_control_character() {
    let bad = "a\u{1b}[31m\nb".to_string() + &" long".repeat(30);
    let mut app = home(vec![question(1, &bad)], vec![lane(1, &bad, "working")]);
    for (width, height) in [(1, 1), (20, 5), (80, 3), (80, 24), (170, 9)] {
        for _ in 0..6 {
            let shown = screen(&mut app, width, height).join("");
            assert!(!shown.contains(char::is_control), "{shown}");
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Home);
    }
}

#[test]
fn home_reads_the_numbers_once_at_a_time_and_asks_neither_github_nor_a_machine() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    app.tab = Tab::Home;
    no_bots(&mut app);
    app.found(Read::KeptPlans, Ok(vec![]));
    assert_eq!(app.wants(), [Read::Daily(Some([0, 0]))]);
    app.data.as_mut().unwrap().lanes = vec![lane(1, "t", "working")];
    assert_eq!(
        app.wants(),
        [],
        "one is under way, whatever the counts are now"
    );
    found_daily(&mut app, daily(&[], [[0, 0], [0, 0]]));
    assert_eq!(app.wants(), []);
}

#[test]
fn home_never_cuts_an_issue_number_while_there_is_room() {
    let mut far = lane(593, &"word ".repeat(30), "idle");
    far["key"] = json!("o/chaperone#593");
    let longest = format!("o/{}#1234", "name-".repeat(9));
    let mut long = lane(1234, "t", "idle");
    long["key"] = json!(longest);
    for (row, end) in [(on("workstation", far), "#593"), (long, "#1234")] {
        let mut app = home(vec![], vec![row]);
        for width in [80, 140, 170] {
            let shown = screen(&mut app, width, 40).join("\n");
            assert!(shown.contains(end), "{end} at {width}: {shown}");
        }
    }
}

#[test]
fn a_quiet_lane_never_reads_as_in_review() {
    let mut quiet = lane(1, "t", "idle");
    quiet["lane"] = json!("quiet");
    quiet["why"] = json!("quiet for 45m");
    quiet["quiet_since"] = json!("2026-01-01T00:00:00.000Z");
    let mut app = app(vec![], vec![quiet]);
    app.tab = Tab::Lanes;
    let shown = screen(&mut app, 160, 30).join("\n");
    assert!(shown.contains("quiet for 45m"), "{shown}");
    assert!(!shown.contains("review"), "{shown}");
}

#[test]
fn a_waiting_lane_says_for_what_in_place_of_its_old_next_action() {
    let mut waits = lane(1, "t", "idle");
    waits["next_action"] = json!("waiting for the review");
    waits["waits_for"] = json!("its command, for 34m: gh pr checks 762");
    let mut app = app(vec![], vec![waits]);
    app.tab = Tab::Lanes;
    let shown = screen(&mut app, 160, 30).join("\n");
    assert!(shown.contains("for 34m: gh pr checks 762"), "{shown}");
    assert!(!shown.contains("waiting for the review"), "{shown}");
}

#[test]
fn the_queue_shows_the_title_an_item_was_queued_with() {
    let mut row = queued("CORE-7", None);
    row["title"] = json!("seats");
    let mut app = queue(vec![row], 1);
    let shown = screen(&mut app, 120, 24).join("");
    assert!(shown.contains("seats"), "{shown}");
}

#[test]
fn what_was_chosen_for_the_owner_is_overruled_from_the_inbox() {
    let chosen = |id: i64, state: &str| {
        json!({"group": "choice", "state": state, "id": id, "work_id": 1, "key": "o/r#1",
            "repo": "o/r", "choice": format!("Cut {id}."), "why": "nobody uses it",
            "chosen_at": "2026-01-01T00:00:00.000Z"})
    };
    let mut app = app(vec![chosen(7, "chosen"), chosen(8, "overruled")], vec![]);
    assert_eq!(app.count(Tab::Inbox), 0, "none of it waits for the owner");
    let shown = screen(&mut app, 100, 40).join("\n");
    for text in [
        "Nothing needs you",
        "Chosen for you",
        "Cut 7.",
        "nobody uses it",
    ] {
        assert!(shown.contains(text), "{text}: {shown}");
    }
    press(&mut app, KeyCode::Char('o'));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        None,
        "no words, no overruling"
    );
    type_text(&mut app, "Keep it.");
    let job = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(&job, Some(Job::Overrule { id: 7, text, .. }) if text == "Keep it."),
        "{job:?}"
    );
}

fn entry(repo: &str, position: usize, title: &str) -> Value {
    json!({"repo": repo, "position": position, "pr": format!("{repo}#{}", position + 70),
        "number": position + 70, "title": title, "author": "ann", "own": false,
        "state": "checks running", "enqueued_at": "2026-01-01T00:00:00Z"})
}

fn merges(app: &mut App, rows: Vec<Value>, repos: Value) {
    let read = Ok(vec![json!({"rows": rows, "repos": repos})]);
    app.found(Read::MergeQueues, read);
}

fn read_ago(secs: u64) -> Value {
    json!({"at": super::data::now() - secs})
}

#[test]
fn a_merge_queue_not_read_again_keeps_its_prs_and_says_since_when() {
    let mut app = app(vec![], vec![]);
    app.tab = Tab::Merges;
    assert!(screen(&mut app, 100, 24).join("").contains("Asking GitHub"));
    let rows = vec![entry("o/a", 1, "first"), entry("o/b", 1, "other")];
    let repos = json!({"o/a": read_ago(180), "o/b": read_ago(5), "o/empty": read_ago(5)});
    merges(&mut app, rows, repos);
    let shown = screen(&mut app, 100, 24).join("\n");
    assert!(
        shown.contains("o/empty: no PR in the merge queue"),
        "{shown}"
    );

    let failed = json!({"error": "HTTP 502"});
    let repos = json!({"o/a": failed, "o/b": read_ago(5), "o/never": failed});
    merges(&mut app, vec![entry("o/b", 1, "other")], repos);
    let shown = screen(&mut app, 100, 24).join("\n");
    for said in [
        "o/a, read 3m ago, not read again: HTTP 502  1",
        "first",
        "o/never: not read: HTTP 502",
    ] {
        assert!(shown.contains(said), "{said}: {shown}");
    }
    assert!(!shown.contains("o/empty"), "{shown}");

    app.found(Read::MergeQueues, Err("no ledger".into()));
    let shown = screen(&mut app, 100, 24).join("\n");
    assert!(
        shown.contains("no ledger") && shown.contains("first"),
        "{shown}"
    );
}

#[test]
fn a_narrow_merge_queue_keeps_number_position_and_state() {
    let mut app = app(vec![], vec![]);
    app.tab = Tab::Merges;
    let rows = vec![entry("o/a", 12, &"long ".repeat(30))];
    merges(&mut app, rows, json!({"o/a": read_ago(5)}));
    let shown = screen(&mut app, 40, 10);
    let row = shown.iter().find(|l| l.contains("#82")).unwrap();
    assert!(row.contains("12 #82 checks running long"), "{row}");
    assert!(shown.join("").contains('…'), "{shown:#?}");
    for (width, height) in [(20, 5), (1, 1), (80, 3)] {
        screen(&mut app, width, height);
    }
}

#[test]
fn merge_queues_are_read_on_their_page_only_and_once_a_minute() {
    let mut app = app(vec![], vec![]);
    for tab in [Tab::Home, Tab::Inbox, Tab::Lanes, Tab::Queue, Tab::Usage] {
        app.tab = tab;
        assert!(!app.wants().contains(&Read::MergeQueues), "{tab:?}");
    }
    app.tab = Tab::Merges;
    assert!(app.wants().contains(&Read::MergeQueues));
    merges(&mut app, vec![], json!({}));
    assert!(!app.wants().contains(&Read::MergeQueues));
    let shown = screen(&mut app, 80, 24).join("");
    assert!(shown.contains("No merge queue in the repos"), "{shown}");
    app.tab = Tab::Home;
    assert!(!screen(&mut app, 100, 24)[0].contains("Merges"));
}

#[test]
fn a_pr_that_moves_up_the_merge_queue_stays_selected() {
    let mut app = app(vec![], vec![]);
    app.tab = Tab::Merges;
    let rows: Vec<Value> = (1..=3).map(|n| entry("o/a", n, "t")).collect();
    merges(&mut app, rows.clone(), json!({"o/a": read_ago(5)}));
    press(&mut app, KeyCode::End);
    merges(&mut app, rows[1..].to_vec(), json!({"o/a": read_ago(5)}));
    assert_eq!(app.selected_row().unwrap().1["number"], 73);
}

#[test]
fn a_lane_in_the_merge_queue_says_so_and_needs_nothing_from_the_owner() {
    let mut merging = ready(1);
    merging["state"] = json!("merging");
    merging["why"] = json!("position 2 in the merge queue, checks running");
    let mut app = home(vec![merging], vec![lane(1, "t", "idle")]);
    assert!(app.needs().is_empty());
    assert!(screen(&mut app, 100, 24)[0].contains("Merges"));
    assert_eq!(app.count(Tab::Inbox), 0);
    for tab in [Tab::Inbox, Tab::Lanes] {
        app.tab = tab;
        let shown = screen(&mut app, 160, 24).join("");
        assert!(shown.contains("position 2 in the merge queue"), "{shown}");
        assert!(!app.offers(Act::Merge));
    }
}

#[test]
fn a_failed_read_of_a_pr_keeps_what_was_known_and_alone_needs_nobody() {
    let known = json!({"state": "OPEN", "mergeQueueEntry": {"position": 2}});
    let last = [("o/r#1".to_string(), Ok(known))].into();
    let failed = |pr: &str| (pr.to_string(), Err("HTTP 502".to_string()));
    let mut prs = [failed("o/r#1"), failed("o/r#2")].into();
    keep_known(&mut prs, &last);
    let kept = prs["o/r#1"].as_ref().unwrap();
    assert_eq!(kept["mergeQueueEntry"]["position"], 2);
    assert_eq!(kept["unread"], "not read for under 1m: HTTP 502");
    assert!(prs["o/r#2"].is_err());

    let row = json!({"group": "queue", "state": "not read", "repo": "o/r", "why": "HTTP 502"});
    let app = home(vec![row], vec![]);
    assert!(app.needs().is_empty());
}

fn bots(app: &mut App, rows: Vec<Value>, unread: Value) {
    let read = json!({"rows": rows, "unread": unread});
    app.found(Read::Bots(true, app.bots_acts), Ok(vec![read]));
}

fn no_bots(app: &mut App) {
    bots(app, vec![], json!({}));
}

fn bot(machine: &str, id: &str, ok: bool) -> Value {
    json!({"machine": machine, "id": id, "title": null, "repo": "o/r", "running": null,
        "paused": false,
        "at": super::data::now(), "runs": [{"at": "2026-01-01T00:00:00Z", "ok": ok,
        "result": format!("{id} result"), "said": "a\u{1b}[31m finding", "opened": "o/r#40",
        "became": "merged"}]})
}

fn with_bots(all: Vec<Value>) -> App {
    let mut app = App::of("laptop");
    app.load(Ok(rows(vec![], vec![])));
    bots(&mut app, all, json!({}));
    app.tab = Tab::Bots;
    app
}

#[test]
fn home_says_nothing_of_the_bots_while_nothing_is_wrong_with_them() {
    let mut app = home(vec![], vec![]);
    bots(&mut app, vec![], json!({}));
    let shown = screen(&mut app, 100, 40);
    assert!(shown[0].contains("Bots 0"), "{shown:#?}");
    assert!(!shown.join("").contains("bots"), "{shown:#?}");
}

#[test]
fn a_bot_with_no_repo_at_auto_is_listed_and_does_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    Ledger::open_and_migrate(&db).unwrap();
    let machines = Machines::load(&db).unwrap();
    let read = Read::Bots(true, 0).run(&db, &machines).unwrap();
    let mut app = App::of("local");
    app.load(Ok(rows(vec![], vec![])));
    app.found(Read::Bots(true, 0), Ok(read));
    app.tab = Tab::Bots;
    let shown = screen(&mut app, 120, 40).join("\n");
    for said in [
        "Turn a written rule into a check",
        "none at auto",
        "never ran",
    ] {
        assert!(shown.contains(said), "{said}: {shown}");
    }
    assert_eq!(press(&mut app, KeyCode::Char('R')), None);
    let toast = app.toast.as_ref().unwrap().0.clone();
    assert!(app.dialog.is_none() && toast.unwrap_err().contains("queue level auto"));
}

#[test]
fn a_bots_run_is_shown_by_its_own_name_and_never_as_issue_1() {
    let runs = ["checks-261229112739354", "checks-261229112740354"];
    let key = |run: &str| format!("bot/{run}/o/r#1");
    let mut waits = queued(&key(runs[0]), None);
    waits["title"] = json!("Turn a rule");
    let mut works = lane(1, "Turn a rule", "working");
    works["key"] = json!(key(runs[1]));
    let mut asks = question(1, "keep it?");
    asks["key"] = json!(key(runs[1]));
    let place = format!("{}, \"Turn a rule\"", key(runs[1]));
    asks["decide"] = json!({"asks": "keep it?", "where": place, "why": "w", "checked": "c",
        "yes": "y", "advice": "a", "by_hand": []});
    let mut app = queue(vec![waits], 0);
    let shown = screen(&mut app, 160, 40).join("\n");
    assert!(
        shown.contains(runs[0]) && shown.contains("Turn a rule"),
        "{shown}"
    );
    assert!(!shown.contains(" r#1"), "{shown}");
    let mut app = home(vec![asks], vec![works]);
    for tab in [Tab::Home, Tab::Inbox, Tab::Lanes] {
        app.tab = tab;
        for width in [80, 160] {
            let shown = screen(&mut app, width, 40).join("\n");
            assert!(shown.contains("checks-2612"), "{tab:?} {width}: {shown}");
            assert!(!shown.contains(" r#1"), "{tab:?} {width}: {shown}");
            if tab == Tab::Home {
                let named = format!("{} in o/r, \"Turn a rule\"", runs[1]);
                assert!(shown.contains(&named) && !shown.contains("r#1"), "{shown}");
            }
        }
    }
    app.tab = Tab::Inbox;
    press(&mut app, KeyCode::Char('a'));
    let shown = screen(&mut app, 100, 30).join("\n");
    assert!(shown.contains(&format!("Answer {}", runs[1])), "{shown}");
}

#[test]
fn a_failed_read_of_the_bots_here_keeps_them_and_says_why() {
    let mut old = bot("laptop", "sweep", false);
    old["at"] = json!(super::data::now() - 180);
    let far = bot("server", "far", true);
    let mut app = with_bots(vec![old, far.clone()]);
    bots(
        &mut app,
        vec![far],
        json!({"laptop": "the ledger is locked"}),
    );
    app.tab = Tab::Home;
    let line = screen(&mut app, 120, 40).join("\n");
    let said = "bots: 1 failed, 6 shows them. bots not read: laptop";
    assert!(line.contains(said), "{line}");
    app.tab = Tab::Bots;
    let shown = screen(&mut app, 120, 40).join("\n");
    for said in [
        "ledger is locked",
        "read 3m ago",
        "sweep result",
        "far result",
    ] {
        assert!(shown.contains(said), "{said}: {shown}");
    }
}

#[test]
fn an_action_on_a_bot_asks_first_and_goes_to_its_own_machine() {
    let mut far = bot("server", "far", true);
    far["paused"] = json!(true);
    let mut app = with_bots(vec![bot("laptop", "near", true), far]);
    let job = |machine: Option<&str>, act, id: &str| {
        Some(Job::Bot {
            machine: machine.map(String::from),
            act,
            id: id.into(),
            repo: "o/r".into(),
        })
    };
    press(&mut app, KeyCode::Char('p'));
    assert!(screen(&mut app, 100, 30).join("").contains("Pause near?"));
    let pause = press(&mut app, KeyCode::Char('y'));
    assert_eq!(pause, job(None, "pause", "near"));
    let dir = tempfile::tempdir().unwrap();
    let refused = pause.unwrap().run(&dir.path().join("l.db"), &owner(), true);
    assert!(refused.unwrap_err().contains("read-only"));
    app.done(false, Ok("Paused near".into()));
    for (key, act, asks) in [
        ('R', "run", "Run far in o/r on server?"),
        ('p', "resume", "Resume far"),
    ] {
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char(key));
        assert!(screen(&mut app, 100, 30).join("").contains(asks), "{asks}");
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none() && app.writing.is_empty());
        press(&mut app, KeyCode::Char(key));
        let far = job(Some("server"), act, "far");
        assert_eq!(press(&mut app, KeyCode::Char('y')), far);
        app.done(false, Ok("done".into()));
        press(&mut app, KeyCode::Esc);
        assert!(app.bot.is_none());
    }

    press(&mut app, KeyCode::Enter);
    bots(&mut app, vec![bot("laptop", "near", true)], json!({}));
    assert!(
        screen(&mut app, 100, 30)
            .join("")
            .contains("not listed any more")
    );
    for key in ['R', 'p'] {
        press(&mut app, KeyCode::Char(key));
        assert!(app.dialog.is_none(), "it acts on no other bot");
    }
}

#[test]
fn bots_are_read_only_while_shown_and_anew_after_an_action() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    let read = |app: &mut App| {
        let mut wants = app.wants();
        wants.retain(|w| matches!(w, Read::Bots(..)));
        wants
    };
    for tab in [Tab::Inbox, Tab::Lanes, Tab::Queue, Tab::Usage, Tab::Merges] {
        app.tab = tab;
        assert_eq!(read(&mut app), [], "{tab:?}");
    }
    app.tab = Tab::Home;
    assert_eq!(
        read(&mut app),
        [Read::Bots(false, 0)],
        "the last kept first"
    );
    let found = || json!({"rows": [bot("laptop", "b", true)], "unread": {}});
    app.found(Read::Bots(false, 0), Ok(vec![found()]));
    app.tab = Tab::Bots;
    assert_eq!(read(&mut app), [Read::Bots(true, 0)]);
    press(&mut app, KeyCode::Char('p'));
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(read(&mut app), [], "one is under way");
    app.done(false, Ok("Paused b".into()));
    assert_eq!(
        read(&mut app),
        [Read::Bots(true, 1)],
        "that one is from before"
    );
    let mut paused = found();
    paused["rows"][0]["paused"] = json!(true);
    app.found(Read::Bots(true, 1), Ok(vec![paused]));
    app.found(Read::Bots(true, 0), Ok(vec![found()]));
    assert_eq!(app.bots[0]["paused"], true, "the older one lands last");
    assert_eq!(read(&mut app), [], "not again at once");
}

#[test]
fn the_bots_fit_80_columns_and_a_tiny_screen_and_one_that_never_ran() {
    let mut new = bot("laptop", "new", true);
    new["runs"] = json!([]);
    let mut busy = bot("server", "busy", false);
    busy["title"] = json!("a long title ".repeat(30));
    busy["running"] = json!({"since": "2026-01-01T00:00:00Z", "on": "o/r#12"});
    let mut app = with_bots(vec![new, busy]);
    let shown = screen(&mut app, 80, 24).join("\n");
    assert!(
        shown.contains("never ran") && shown.contains("failed: busy"),
        "{shown}"
    );
    press(&mut app, KeyCode::Down);
    for open in [false, true] {
        for (width, height) in [(1, 1), (20, 5), (80, 3), (80, 24), (170, 40)] {
            let shown = screen(&mut app, width, height).join("");
            assert!(!shown.contains(char::is_control), "{open} {width}: {shown}");
        }
        press(&mut app, KeyCode::Enter);
    }
    let shown = screen(&mut app, 100, 40).join("\n");
    for said in [
        "running",
        "on o/r#12",
        "[31m finding",
        "opened o/r#40: merged",
    ] {
        assert!(shown.contains(said), "{said}: {shown}");
    }
}

#[test]
fn a_run_whose_limit_cannot_be_read_says_so_and_is_not_queued() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let ledger = Ledger::open_and_migrate(&db).unwrap();
    let who = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let gone = dir.path().join("gone");
    let level = chaperone_core::queue::Level::Auto;
    let set = ledger.level_set(&who, "o/r", level, gone.to_str().unwrap(), None, false);
    set.unwrap().unwrap();
    let run = Job::Bot {
        machine: None,
        act: "run",
        id: "checks".into(),
        repo: "o/r".into(),
    };
    let why = run.run(&db, &owner(), false).unwrap_err();
    assert!(why.contains("no run was queued"), "{why}");
    assert!(ledger.bot_runs().unwrap().is_empty());
}

#[test]
fn a_bot_shows_its_next_run_and_what_it_used_of_its_limit() {
    let shown = |of: &dyn Fn(&mut Value)| {
        let mut row = bot("laptop", "checks", true);
        of(&mut row);
        screen(&mut with_bots(vec![row]), 160, 40).join("\n")
    };
    let on = |row: &mut Value, at: &str| {
        row["every_days"] = json!(7);
        row["token_limit"] = json!(3_000_000);
        row["next_run_at"] = json!(at);
        row["runs"][0]["tokens"] = json!(1_200_000);
        row["runs"][0]["token_limit"] = json!(2_000_000);
    };
    let off = shown(&|_| ());
    assert!(off.contains("none: it is off here"), "{off}");
    let next = shown(&|row| on(row, "2999-01-01T00:00:00.000Z"));
    for said in [
        "next in ",
        "Every 7 days, at most 3.0M new tokens",
        "1.2M new tokens of its limit of 2.0M",
    ] {
        assert!(next.contains(said), "{said}: {next}");
    }
    let due = shown(&|row| {
        on(row, "2026-01-01T00:00:00.000Z");
        row["waits"] = json!("its PR o/r#9 is still open");
    });
    assert!(
        due.contains("due now, but its PR o/r#9 is still open"),
        "{due}"
    );
    let unread = shown(&|row| row["unread"] = json!("no base"));
    assert!(unread.contains("not known: no base"), "{unread}");
}

#[test]
fn an_item_for_the_owner_shows_its_six_parts() {
    let parts = json!({"asks": "keep it?", "where": "o/r#1, a draft", "why": "Ann lost a draft",
        "checked": "the log", "yes": "runs no command", "advice": "keep", "by_hand": []});
    let labels = ["Asks", "Where", "Why", "Checked", "A yes", "Advice"];
    let fields = ["asks", "where", "why", "checked", "yes", "advice"];
    for mut row in [question(1, "keep it?"), ready(1)] {
        row["decide"] = parts.clone();
        let lines = screen(&mut app(vec![row], vec![]), 100, 30);
        let at = labels.iter().zip(fields).map(|(label, field)| {
            let said = format!("{label:<12}{}", parts[field].as_str().unwrap());
            let at = lines.iter().position(|l| l.contains(&said));
            at.unwrap_or_else(|| panic!("{said}: {lines:#?}"))
        });
        assert!(at.collect::<Vec<_>>().is_sorted(), "{lines:#?}");
    }
}

#[test]
fn an_item_of_an_older_chaperone_says_what_it_does_not_know() {
    let mut asked = question(1, "keep it?");
    asked["recommendation"] = json!("keep");
    let shown = screen(&mut app(vec![asked], vec![]), 100, 30).join("\n");
    let none = "not known: an older chaperone wrote this item";
    for said in [
        "Asks        keep it?".to_string(),
        format!("Checked     {none}"),
        format!("A yes       {none}"),
        "Advice      keep".into(),
    ] {
        assert!(shown.contains(&said), "{said}: {shown}");
    }
    let shown = screen(&mut app(vec![ready(1)], vec![]), 100, 30).join("\n");
    assert!(
        shown.contains("Merge o/r#9, \"t\"?") && shown.contains(none),
        "{shown}"
    );
}

fn sent(mut row: Value) -> Value {
    row["full_send"] = json!({"event": 7, "by": "owner", "at": "2026-01-01T00:00:00.000Z"});
    row
}

fn full_send(machine: Option<&str>, name: &str, on: bool) -> Option<Job> {
    Some(Job::FullSend {
        machine: machine.map(String::from),
        name: name.into(),
        on,
    })
}

/// (cases click, unread-field)
#[test]
fn full_send_asks_before_on_and_not_before_off_on_the_machine_of_the_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two_machines(dir.path());
    assert_eq!(press(&mut app, KeyCode::Char('f')), None);
    let shown = screen(&mut app, 100, 30).join("\n");
    assert!(shown.contains("Turn full send on for r#1?"), "{shown}");
    assert!(
        shown.contains("merge every PR, each merge stays yours"),
        "{shown}"
    );
    assert!(shown.contains("grants its size and rechecks"), "{shown}");
    assert_eq!(
        press(&mut app, KeyCode::Char('y')),
        full_send(None, "o/r#1", true)
    );
    app.done(false, Err("server: its chaperone is too old".into()));
    let shown = screen(&mut app, 100, 30).join("\n");
    assert!(shown.contains("! server: its chaperone is too old"));
    press(&mut app, KeyCode::Esc);

    app.load(Ok(Snapshot {
        lanes: vec![
            on("laptop", lane(5, "here", "idle")),
            on("server", sent(lane(5, "there", "idle"))),
        ],
        ..Snapshot::default()
    }));
    app.tab = Tab::Lanes;
    press(&mut app, KeyCode::End);
    let bar = screen(&mut app, 160, 30).pop().unwrap();
    let column = bar.find("f full send off").unwrap() as u16;
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row: 29,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(
        app.on(Event::Mouse(click)),
        full_send(Some("server"), "5", false)
    );
    assert!(app.dialog.is_none());
}

/// (case merge-page)
#[test]
fn a_lane_or_item_with_full_send_on_is_marked_everywhere_it_is_listed() {
    let (plain, on) = (lane(1, "plain", "idle"), sent(lane(2, "sent", "idle")));
    let mut app = app(vec![ready(1), ready(2)], vec![plain, on]);
    let mut data = app.data.take().unwrap();
    let titled = |key: &str, title: &str| {
        let mut item = queued(key, None);
        item["title"] = json!(title);
        item
    };
    data.queue = vec![titled("o/r#3", "later"), sent(titled("o/r#4", "next"))];
    app.load(Ok(data));
    for tab in [Tab::Home, Tab::Lanes, Tab::Queue] {
        app.tab = tab;
        let shown = screen(&mut app, 100, 60).join("\n");
        assert!(tab == Tab::Queue || shown.contains("» sent"), "{shown}");
        assert!(tab != Tab::Queue || shown.contains("» next"), "{shown}");
        assert!(
            !shown.contains("» plain") && !shown.contains("» later"),
            "{shown}"
        );
    }
    app.tab = Tab::Inbox;
    for on in [false, true] {
        press(&mut app, KeyCode::Char('m'));
        let shown = screen(&mut app, 100, 40).join("\n");
        assert_eq!(shown.contains("Full send   on, turned on"), on, "{shown}");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Down);
    }
}

/// (cases lane-gone, moved-mid-run, agent-session)
#[test]
fn full_send_goes_to_the_lane_an_item_became_and_to_none_that_ended() {
    let name = "tui::tests::full_send_goes_to_the_lane_an_item_became_and_to_none_that_ended";
    let Ok(session) = std::env::var("CHAPERONE_TEST_FULL_SEND") else {
        for session in ["owner", "agent"] {
            let mut again = std::process::Command::new(std::env::current_exe().unwrap());
            again.args(["--exact", name]);
            again.env("CHAPERONE_TEST_FULL_SEND", session);
            for marker in SESSION_MARKERS {
                match session {
                    "agent" => again.env(marker, "1"),
                    _ => again.env_remove(marker),
                };
            }
            let out = again.output().unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let ledger = Ledger::open_and_migrate(&db).unwrap();
    let who = owner().or_owner().unwrap();
    let add = QueueAdd {
        key: "o/r#1".into(),
        ..QueueAdd::default()
    };
    ledger.queue_add(&who, &add, false).unwrap().unwrap();
    let me = Actor {
        agent: Some("lane".into()),
        session: Some("s".into()),
    };
    let new = CreateInput {
        title: "t".into(),
        kind: "code".into(),
        pr_flow: "pr".into(),
        source: Some("github".into()),
        source_id: Some("o/r#1".into()),
        ..CreateInput::default()
    };
    ledger.work_create(&me, &new, None, false).unwrap().unwrap();
    let claimed = ledger.work_claim(&me, 1, &ClaimInput::default(), None, false);
    claimed.unwrap().unwrap();
    let run = |name, on| full_send(None, name, on).unwrap().run(&db, &owner(), false);
    if session == "agent" {
        let why = run("o/r#1", true).unwrap_err();
        assert!(why.contains("`queue full-send on` is the owner's"), "{why}");
        assert!(ledger.full_send(1).unwrap().is_none());
        return;
    }
    let said = run("o/r#1", true).unwrap();
    assert!(said.starts_with("Full send is on for o/r#1"), "{said}");
    assert!(ledger.full_send(1).unwrap().is_some());
    assert_eq!(run("1", false).unwrap(), "Full send is off for o/r#1");
    assert!(ledger.full_send(1).unwrap().is_none());

    let ended = ledger.work_cancel(&me, 1, Some("r".into()), None, None, false);
    ended.unwrap().unwrap();
    let why = run("1", true).unwrap_err();
    assert!(why.contains("queued issue or open lane"), "{why}");
    assert!(ledger.full_send(1).unwrap().is_none());
}

/// (case none-repo)
#[test]
fn what_a_write_says_is_whole_on_80_columns() {
    let mut app = queue(vec![queued("o/r#1", None)], 0);
    let said = "Full send is on for Flexipie/chaperone#793 on server: \
        Flexipie/chaperone leaves every merge to the owner ([risk] orchestrator = \"none\"), so its \
        orchestrator still merges nothing, and a finding on a high-risk lane stays theirs to \
        waive; it settles questions, size and rechecks";
    app.toast = Some((Ok(said.into()), std::time::Instant::now()));
    let shown = screen(&mut app, 80, 24).join(" ").replace('─', " ");
    let shown: Vec<&str> = shown.split_whitespace().collect();
    assert!(shown.join(" ").contains(said), "{shown:?}");
    screen(&mut app, 20, 3);
}
