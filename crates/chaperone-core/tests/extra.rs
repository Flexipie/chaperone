#[path = "../../chaperone-cli/tests/common/program.rs"]
mod program;

mod common;

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::extra::{Reviewer, beside, resting, second, silent};
use chaperone_core::ledger::Evidence;
use chaperone_core::review::Facts;
use chaperone_core::work::CreateInput;
use rusqlite::Connection;
use serde_json::{Value, json};

fn facts() -> Facts {
    Facts {
        base: "b".into(),
        head: "h".into(),
        files: Vec::new(),
        diff: "+a\n".repeat(33_000),
        goal: "g".into(),
        plan_text: None,
        smoke: Value::Null,
        earlier: String::new(),
        assets: Vec::new(),
        over_cap: None,
        since: None,
        cases: String::new(),
        test_bar: None,
        rerun: None,
        stack: None,
        notes: None,
        max_nits: None,
        skipped: Vec::new(),
    }
}

fn row(dir: &Path, script: &str, change: impl FnOnce(&mut Reviewer)) -> Value {
    let (bin, home) = (dir.join("cursor-agent"), dir.join("home"));
    program::boxed_program(&bin, script);
    std::fs::create_dir_all(home.join(".config/cursor")).unwrap();
    std::fs::write(home.join(".config/cursor/auth.json"), "{}").unwrap();
    let mut reviewer = Reviewer {
        name: "cursor-agent".into(),
        bin: Some(bin),
        bwrap: Some("/usr/bin/bwrap".into()),
        home,
        resting: None,
        again: false,
    };
    change(&mut reviewer);
    let store = Evidence::beside(&dir.join("ledger.db"));
    let wait = Duration::from_secs(1);
    let (main, rows) = beside(&[reviewer], dir, &facts(), &store, wait, |_| Ok("main"));
    assert_eq!((main.unwrap(), rows.len()), ("main", 1));
    assert_eq!(rows[0]["reviewer"], "cursor-agent");
    rows[0].clone()
}

#[test]
fn a_reviewer_that_does_not_answer_is_named_and_waited_for_no_longer() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let boxed = Command::new("bwrap")
        .args(["--unshare-all", "--ro-bind", "/", "/", "true"])
        .output()
        .is_ok_and(|out| out.status.success());
    let started = Instant::now();
    let ok = r#"cat > /dev/null; echo '{"is_error":false,"result":"{\"findings\":[]}"}'"#;
    let used_up = r#"echo '{"is_error":true,"result":"You are out of usage"}'; exit 1"#;
    let prose = r#"cat > /dev/null; echo '{"is_error":false,"result":"All good."}'"#;
    for (script, says) in [
        ("sleep 60 & sleep 60", "no answer in 1 s"),
        (used_up, "You are out of usage"),
        ("echo unknown option >&2; exit 2", "unknown option"),
        (prose, "no findings JSON"),
    ] {
        let row = row(dir, script, |_| {});
        assert_eq!(row["ran"], false, "{row}");
        let says = if boxed { says } else { "bwrap" };
        assert!(row["error"].as_str().unwrap().contains(says), "{row}");
    }
    assert!(started.elapsed() < Duration::from_secs(20));
    if boxed {
        let stuck = "echo reading lib.rs DB_PASSWORD=hunter2hunter2; echo slow >&2; sleep 60";
        let row = row(dir, stuck, |_| {});
        assert_eq!(row["timed_out"], true, "{row}");
        let store = Evidence::beside(&dir.join("ledger.db"));
        let kept = store.get(row["answer_ref"].as_str().unwrap()).unwrap();
        assert!(
            kept.contains("reading lib.rs") && kept.contains("slow"),
            "{kept}"
        );
        assert!(!kept.contains("hunter2"), "{kept}");
    }
    assert_eq!(row(dir, ok, |_| {})["ran"], boxed);
    let secret = r#"cat > /dev/null; echo '{"is_error":false,"usage":{"inputTokens":7,"plan":"DB_PASSWORD=hunter2hunter2"},"result":"{\"findings\":[{\"severity\":\"risk\",\"title\":\"t\",\"body\":\"b\",\"path\":\"/repo/.env:DB_PASSWORD=hunter2hunter2\",\"line\":1}]}"}'"#;
    if boxed {
        let row = row(dir, secret, |_| {});
        assert_eq!(row["ran"], true, "{row}");
        assert!(!row.to_string().contains("hunter2"), "{row}");
        assert_eq!(row["usage"], serde_json::json!({"inputTokens": 7}));
    }
    let not_run = |change: fn(&mut Reviewer), says: &str| {
        let row = row(dir, ok, change);
        assert_eq!(row["ran"], false, "{row}");
        assert!(row["error"].as_str().unwrap().contains(says), "{row}");
    };
    not_run(|r| r.bwrap = None, "not run: this machine has no bwrap");
    not_run(|r| r.bin = None, "not run: no cursor-agent on PATH");
    not_run(
        |r| r.home.push("gone"),
        "not run: no login at ~/.config/cursor",
    );
}

fn reviewed(conn: &Connection, mins: i64, mut row: Value) {
    row["reviewer"] = json!("agy");
    let other = json!({"reviewer": "cursor-agent", "ran": true});
    let p = json!({"check": "review", "producer": {"kind": "harness"}, "extra": [other, row]});
    let sql = "INSERT INTO events (lane_id, kind, payload_json, at) VALUES
        (9, 'check.finished', ?1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2 || ' minutes'))";
    conn.execute(sql, (p.to_string(), -mins)).unwrap();
}

#[test]
fn three_misses_in_a_row_rest_a_reviewer_for_an_hour() {
    let miss = || json!({"ran": false, "error": "no answer in 1200 s"});
    let not_run = || json!({"ran": false, "error": "not run: no agy on PATH"});
    let answer = || json!({"ran": true});
    let skip = || json!({"ran": false, "skipped": "no answer in its last 3 runs"});
    let hour = 60;
    for (case, rows, rests) in [
        ("never ran", vec![], false),
        ("two misses", vec![(9, miss()), (8, miss())], false),
        (
            "three misses",
            vec![(9 * hour, miss()), (8, miss()), (7, miss())],
            true,
        ),
        (
            "errors at the start",
            vec![(9, not_run()), (8, not_run()), (7, not_run())],
            true,
        ),
        (
            "an answer between",
            vec![
                (9, miss()),
                (8, miss()),
                (7, answer()),
                (6, miss()),
                (5, miss()),
            ],
            false,
        ),
        (
            "an hour over, with skips since",
            vec![
                (hour + 9, miss()),
                (hour + 8, miss()),
                (hour + 1, miss()),
                (5, skip()),
            ],
            false,
        ),
        (
            "just under an hour",
            vec![
                (hour + 9, miss()),
                (hour + 8, miss()),
                (hour - 1, miss()),
                (5, skip()),
            ],
            true,
        ),
        (
            "the try after the hour missed",
            vec![
                (hour + 9, miss()),
                (hour + 8, miss()),
                (hour + 1, miss()),
                (5, miss()),
            ],
            true,
        ),
        (
            "the try after the hour answered",
            vec![
                (hour + 9, miss()),
                (hour + 8, miss()),
                (hour + 1, miss()),
                (5, answer()),
            ],
            false,
        ),
    ] {
        let (_dir, path, ledger) = common::ledger();
        let conn = Connection::open(&path).unwrap();
        for (mins, row) in rows {
            reviewed(&conn, mins, row);
        }
        assert_eq!(resting(&ledger, "agy").unwrap().is_some(), rests, "{case}");
        assert!(
            resting(&ledger, "cursor-agent").unwrap().is_none(),
            "{case}"
        );
    }
}

#[test]
fn a_failed_read_is_an_error_not_a_reviewer_that_may_run() {
    let (_dir, path, ledger) = common::ledger();
    let conn = Connection::open(&path).unwrap();
    conn.execute("ALTER TABLE events RENAME TO gone", [])
        .unwrap();
    assert!(resting(&ledger, "agy").is_err());
    assert!(silent(&ledger, "o/r").is_err());
    assert!(second(&ledger, 9).is_err());
}

/// `box` stands where `bwrap` would, so it can count the tries.
fn tries(dir: &Path, first: &str) -> (Value, usize) {
    let (count, boxed) = (dir.join("tries"), dir.join("box"));
    let _ = std::fs::remove_file(&count);
    let count_at = count.display();
    let answer = r#"{"is_error":false,"result":"{\"findings\":[]}"}"#;
    let script = format!(
        "echo x >> {count_at}\n[ $(wc -l < {count_at}) -gt 1 ] || {{ {first}; }}\n\
         cat > /dev/null; echo '{answer}'"
    );
    program::boxed_program(&boxed, &script);
    let row = row(dir, "true", |r| {
        r.bwrap = Some(boxed);
        r.again = true;
    });
    let tried = std::fs::read_to_string(count).unwrap().lines().count();
    (row, tried)
}

#[test]
fn one_that_failed_is_asked_once_more_but_not_one_out_of_time() {
    let dir = tempfile::tempdir().unwrap();
    let (row, tried) = tries(dir.path(), "echo it broke >&2; exit 1");
    assert_eq!((&row["ran"], tried), (&json!(true), 2), "{row}");
    let first = row["first_error"].as_str().unwrap();
    assert!(first.contains("it broke"), "{row}");
    let (row, tried) = tries(dir.path(), "sleep 60");
    assert_eq!((&row["timed_out"], tried), (&json!(true), 1), "{row}");
}

#[test]
fn one_outage_is_one_thing_to_the_repo_it_showed_in() {
    let (_dir, path, ledger) = common::ledger();
    for key in ["o/r#1", "o/other#1"] {
        let input = CreateInput {
            title: "t".into(),
            kind: "code".into(),
            pr_flow: "pr".into(),
            source: Some("github".into()),
            source_id: Some(key.into()),
            ..CreateInput::default()
        };
        let made = ledger.work_create(&common::actor("1"), &input, None, false);
        made.unwrap().unwrap();
    }
    let conn = Connection::open(&path).unwrap();
    let ran = |lane: i64, row: Value| {
        reviewed(&conn, 0, row);
        let id = conn.last_insert_rowid();
        let sql = "UPDATE events SET lane_id = ?1 WHERE id = ?2";
        conn.execute(sql, [lane, id]).unwrap();
        id
    };
    let open = |repo: &str| -> Vec<String> {
        let open = silent(&ledger, repo).unwrap();
        open.into_iter().map(|s| s.id).collect()
    };
    let miss = || json!({"ran": false, "error": "no answer"});
    ran(1, miss());
    ran(2, miss());
    ran(
        1,
        json!({"ran": false, "skipped": "no answer in its last 3 runs"}),
    );
    assert!(open("o/r").is_empty(), "a skipped run is no miss");
    let third = format!("resting:{}:agy", ran(1, miss()));
    assert_eq!(open("O/R"), [third.as_str()]);
    assert!(open("o/other").is_empty());
    ran(2, miss());
    assert_eq!(open("o/r"), [third.as_str()], "the same outage");
    ran(1, json!({"ran": true}));
    assert!(open("o/r").is_empty());
    ran(1, miss());
    ran(1, miss());
    let next = format!("resting:{}:agy", ran(2, miss()));
    assert_eq!((open("o/r").len(), open("o/other")), (0, vec![next]));
}
