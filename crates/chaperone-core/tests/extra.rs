use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::extra::{Reviewer, beside};
use chaperone_core::ledger::Evidence;
use chaperone_core::review::Facts;
use serde_json::Value;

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
