mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::extra::{Reviewer, beside, resting};
use chaperone_core::ledger::Evidence;
use chaperone_core::review::Facts;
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
        plan: String::new(),
        code_lines: None,
        assets: Vec::new(),
        over_cap: None,
        since: None,
        cases: String::new(),
        test_bar: None,
        stack: None,
        notes: None,
        max_nits: None,
        skipped: Vec::new(),
    }
}

fn row(dir: &Path, script: &str, change: impl FnOnce(&mut Reviewer)) -> Value {
    let (bin, home) = (dir.join("cursor-agent"), dir.join("home"));
    std::fs::write(&bin, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&bin, PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(home.join(".config/cursor")).unwrap();
    std::fs::write(home.join(".config/cursor/auth.json"), "{}").unwrap();
    let mut reviewer = Reviewer {
        name: "cursor-agent".into(),
        bin: Some(bin),
        bwrap: Some("/usr/bin/bwrap".into()),
        home,
        resting: None,
    };
    change(&mut reviewer);
    let store = Evidence::beside(&dir.join("ledger.db"));
    let wait = Duration::from_secs(1);
    let (main, rows) = beside(&[reviewer], dir, &facts(), &store, wait, || "main");
    assert_eq!((main, rows.len()), ("main", 1));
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
        ("sleep 60 & sleep 60", "no answer 1 s after the main review"),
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

/// A review `mins` ago, on a lane of another repo, whose `extra` has agy's row and an answer of
/// cursor-agent.
fn reviewed(conn: &Connection, mins: i64, mut row: Value) {
    row["reviewer"] = json!("agy");
    let other = json!({"reviewer": "cursor-agent", "ran": true});
    let p = json!({"check": "review", "producer": {"kind": "harness"}, "extra": [other, row]});
    let sql = "INSERT INTO events (lane_id, kind, payload_json, at) VALUES
        (9, 'check.finished', ?1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2 || ' minutes'))";
    conn.execute(sql, (p.to_string(), -mins)).unwrap();
}

#[test]
fn three_misses_in_a_row_rest_a_reviewer_for_a_day() {
    let miss = || json!({"ran": false, "error": "no answer 180 s after the main review"});
    let not_run = || json!({"ran": false, "error": "not run: no agy on PATH"});
    let answer = || json!({"ran": true});
    let skip = || json!({"ran": false, "skipped": "no answer in its last 3 runs"});
    let day = 24 * 60;
    for (case, rows, rests) in [
        ("never ran", vec![], false),
        ("two misses", vec![(9, miss()), (8, miss())], false),
        (
            "three misses",
            vec![(9 * day, miss()), (8, miss()), (7, miss())],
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
            "a day over, with skips since",
            vec![
                (day + 9, miss()),
                (day + 8, miss()),
                (day + 1, miss()),
                (5, skip()),
            ],
            false,
        ),
        (
            "just under a day",
            vec![
                (day + 9, miss()),
                (day + 8, miss()),
                (day - 1, miss()),
                (5, skip()),
            ],
            true,
        ),
        (
            "the try after the day missed",
            vec![
                (day + 9, miss()),
                (day + 8, miss()),
                (day + 1, miss()),
                (5, miss()),
            ],
            true,
        ),
        (
            "the try after the day answered",
            vec![
                (day + 9, miss()),
                (day + 8, miss()),
                (day + 1, miss()),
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
}
