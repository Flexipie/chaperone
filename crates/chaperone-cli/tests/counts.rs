use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use chaperone_core::ledger::Ledger;
use serde_json::{Value, json};

struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    fn new() -> Setup {
        let s = Setup {
            dir: tempfile::tempdir().unwrap(),
        };
        Ledger::open_and_migrate(&s.path("ledger.db")).unwrap();
        s
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chaperone"));
        cmd.arg("--db").arg(self.path("ledger.db")).args(args);
        cmd.envs([("DAISY_AGENT", "lane"), ("DAISY_SESSION", "lane")]);
        cmd.env_remove("DAISY_CLI_READONLY");
        cmd
    }

    fn fails(&self, args: &[&str], exit: i32) -> Value {
        failed(self.command(args).output().unwrap(), exit)
    }

    fn files(&self) -> Vec<PathBuf> {
        let dir = std::fs::read_dir(self.path("ledger.db.counts"));
        let mut files: Vec<_> = (dir.into_iter().flatten())
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        files
    }

    fn text(&self) -> String {
        let files = self.files();
        assert_eq!(files.len(), 1, "{files:?}");
        std::fs::read_to_string(&files[0]).unwrap()
    }

    fn rows_without_hour(&self, list: &str) -> Vec<Value> {
        let mut day: Value = serde_json::from_str(&self.text()).unwrap();
        let mut rows = std::mem::take(day[list].as_array_mut().unwrap());
        for row in &mut rows {
            let hour = row.as_object_mut().unwrap().remove("hour").unwrap();
            assert!(hour.as_u64().unwrap() < 24, "{hour}");
        }
        rows
    }
}

fn failed(out: Output, exit: i32) -> Value {
    assert_eq!(out.status.code(), Some(exit), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"].take()
}

fn row(command: &str, code: &str, reason: &str, count: u64) -> Value {
    json!({"command": command, "code": code, "reason": reason, "count": count})
}

#[test]
fn a_repeat_is_counted_and_a_quick_success_is_not() {
    let s = Setup::new();
    let quick = s.command(&["work", "list"]).output().unwrap();
    assert!(quick.status.success());
    assert!(s.files().is_empty());

    s.fails(&["work", "get", "7"], 1);
    s.fails(&["work", "get", "8"], 1);
    s.fails(&["work", "get", "--colour", "9"], 2);
    let read_only = s
        .command(&["work", "heartbeat", "7"])
        .env("DAISY_CLI_READONLY", "1")
        .output();
    failed(read_only.unwrap(), 1);
    let rows = [
        row("work get", "not_found", "work item not found", 2),
        row("work get", "usage", "UnknownArgument", 1),
        row("work heartbeat", "read_only", "read-only", 1),
    ];
    assert_eq!(s.rows_without_hour("failed"), rows);
    assert!(!s.text().contains("colour"));
}

#[test]
fn nothing_typed_is_kept() {
    let s = Setup::new();
    for repo in ["hushhush", "hush hush", "/hush/hush", "hush-1234"] {
        let error = s.fails(&["queue", "add", "hush#1", "--repo", repo], 1);
        assert!(error["message"].as_str().unwrap().contains(repo), "{error}");
    }
    let error = s.fails(&["check", "run", "plan", "--work=1", "--file=hush.md"], 1);
    assert!(error["message"].is_string());
    assert!(!s.text().contains("hush"), "{}", s.text());
}

#[test]
fn a_locked_ledger_answers_as_before_and_is_counted() {
    let s = Setup::new();
    let lock = rusqlite::Connection::open(s.path("ledger.db")).unwrap();
    let create = ["work", "create", "--title", "t", "--repo", "o/r"];

    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let error = s.fails(&create, 1);
    assert_eq!(error["code"], "busy");
    lock.execute_batch("COMMIT; BEGIN IMMEDIATE").unwrap();
    let waits = s.command(&create).stdout(Stdio::null()).spawn();
    std::thread::sleep(Duration::from_millis(1500));
    lock.execute_batch("COMMIT").unwrap();
    assert!(waits.unwrap().wait().unwrap().success());

    let busy = row("work create", "busy", "sqlite DatabaseBusy", 1);
    assert_eq!(s.rows_without_hour("failed"), [busy]);
    let slow = s.rows_without_hour("slow");
    assert_eq!(slow.len(), 1, "{slow:?}");
    assert_eq!(
        (&slow[0]["command"], &slow[0]["count"]),
        (&json!("work create"), &json!(2))
    );
    let ms = |key: &str| slow[0][key].as_u64().unwrap();
    assert!(ms("longest_ms") >= 5000, "{slow:?}");
    assert!(ms("total_ms") >= ms("longest_ms") + 1000, "{slow:?}");
}

#[test]
fn a_missing_older_or_unwritable_place_changes_no_answer() {
    let s = Setup::new();
    std::fs::remove_file(s.path("ledger.db")).unwrap();
    let error = s.fails(&["work", "list"], 3);
    assert_eq!(error["code"], "schema_mismatch");
    assert!(!s.path("ledger.db.counts").exists());

    let s = Setup::new();
    std::fs::write(s.path("ledger.db.counts"), "in the way").unwrap();
    let error = s.fails(&["work", "get", "7"], 1);
    assert_eq!(error["message"], "work item 7 not found");

    let s = Setup::new();
    let old = rusqlite::Connection::open(s.path("ledger.db")).unwrap();
    old.pragma_update(None, "user_version", 1).unwrap();
    s.fails(&["work", "list"], 3);
    let row = row("work list", "schema_mismatch", "older ledger", 1);
    assert_eq!(s.rows_without_hour("failed"), [row]);
}

#[test]
fn the_files_stay_whole_and_few() {
    let s = Setup::new();
    let dir = s.path("ledger.db.counts");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("2020-01-01.json"), "{}").unwrap();
    let get = ["work", "get", "7"];
    s.fails(&get, 1);
    let today = s.files().pop().unwrap();
    assert_eq!(s.files().len(), 1);

    std::fs::write(&today, "{\"failed\": [").unwrap();
    s.fails(&get, 1);
    assert_eq!(s.rows_without_hour("failed").len(), 1);

    let many: Vec<_> = (0..300)
        .map(|n| json!({"hour": 0, "command": "c", "code": "db", "reason": n.to_string(), "count": 1}))
        .collect();
    std::fs::write(&today, json!({"failed": many, "slow": []}).to_string()).unwrap();
    s.fails(&get, 1);
    s.fails(&["work", "get", "--colour"], 2);
    let rows = s.rows_without_hour("failed");
    let others = [
        row("work get", "not_found", "other", 1),
        row("work get", "usage", "other", 1),
    ];
    assert_eq!(rows[300..], others);
}

#[test]
fn commands_at_once_leave_a_whole_file() {
    let s = Setup::new();
    let start = |_| {
        let mut cmd = s.command(&["work", "get", "7"]);
        cmd.stderr(Stdio::null()).spawn().unwrap()
    };
    let running: Vec<_> = (0..20).map(start).collect();
    for mut child in running {
        assert_eq!(child.wait().unwrap().code(), Some(1));
    }
    let rows = s.rows_without_hour("failed");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let count = rows[0]["count"].as_u64().unwrap();
    assert!((1..=20).contains(&count), "{count}");
}

#[test]
fn a_usage_error_before_db_is_counted_beside_that_ledger() {
    let s = Setup::new();
    let home = s.path("home");
    std::fs::create_dir(&home).unwrap();
    let db = s.path("ledger.db");
    let db = db.to_str().unwrap();
    for db in [vec!["--db", db], vec![&format!("--db={db}")]] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chaperone"));
        cmd.args(["work", "get", "--colour"]).args(db);
        cmd.env("HOME", &home).env_remove("XDG_DATA_HOME");
        failed(cmd.output().unwrap(), 2);
    }
    let row = row("work get", "usage", "UnknownArgument", 2);
    assert_eq!(s.rows_without_hour("failed"), [row]);
}

#[test]
fn a_test_without_db_leaves_the_users_ledger_alone() {
    let own_home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let started_from = std::env::current_exe().unwrap();
    let folder = |path: &Path| path.parent().unwrap().canonicalize().unwrap();
    assert_eq!(folder(&own_home), folder(&started_from));

    let dir = tempfile::tempdir().unwrap();
    let data = match cfg!(target_os = "macos") {
        true => "Library/Application Support",
        false => ".local/share",
    };
    let user = dir.path().join("user");
    let [users, xdg, tests] = [
        user.join(data),
        dir.path().join("xdg"),
        dir.path().join("deps/test-home").join(data),
    ]
    .map(|data| data.join("chaperone"));
    for folder in [&users, &xdg, &tests] {
        std::fs::create_dir_all(folder).unwrap();
        Ledger::open_and_migrate(&folder.join("ledger.db")).unwrap();
    }
    let bin = dir.path().join("deps/chaperone");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_chaperone"), &bin).unwrap();

    let runner = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.cargo/test-runner");
    let mut cmd = Command::new(runner);
    cmd.arg(bin).args(["work", "get", "--colour"]);
    cmd.env("HOME", &user)
        .env("XDG_DATA_HOME", dir.path().join("xdg"));
    failed(cmd.output().unwrap(), 2);
    let counted = [&users, &xdg, &tests].map(|folder| folder.join("ledger.db.counts").exists());
    assert_eq!(counted, [false, false, true]);
}

#[test]
fn a_test_runs_in_no_ones_session() {
    let session = [
        "CHAPERONE_WORK",
        "CHAPERONE_ORCHESTRATOR",
        "DAISY_AGENT",
        "DAISY_SESSION",
        "CLAUDE_CODE_SESSION_ID",
    ];
    let dir = tempfile::tempdir().unwrap();
    let runner = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.cargo/test-runner");
    for (folder, kept) in [("debug/deps", 0), ("debug", session.len())] {
        let bin = dir.path().join(folder).join("env");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/usr/bin/env", &bin).unwrap();
        let mut cmd = Command::new(runner);
        let out = cmd.arg(bin).envs(session.map(|name| (name, "1"))).output();
        let out = String::from_utf8(out.unwrap().stdout).unwrap();
        assert!(out.contains("PATH="), "{out}");
        let set = |name: &&str| out.lines().any(|line| line == format!("{name}=1"));
        assert_eq!(session.iter().filter(|name| set(name)).count(), kept);
    }
}
