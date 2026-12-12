//! `lanes` through the binary, against a temp ledger, with a fake `gh`
//! and a fake `herdr` first on `PATH` that log their argv and print
//! gh.json and herdr.json, exiting with the code in gh.exit and
//! herdr.exit.

mod common;

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

struct Setup {
    _dir: tempfile::TempDir,
    db: PathBuf,
    bin: PathBuf,
}

impl Setup {
    fn path(&self, f: &str) -> PathBuf {
        self.bin.parent().unwrap().join(f)
    }

    /// A command as agent a in workspace `session`; a read with none.
    fn cli(&self, session: &str, args: &[&str]) -> Value {
        let actor = ["--agent", "a", "--session", session];
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&self.db)
            .args(args)
            .args(if session.is_empty() { &[][..] } else { &actor })
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone()
    }

    /// `work update` of lane `n` from its own workspace.
    fn update(&self, n: i64, args: &[&str]) {
        let (id, session) = (n.to_string(), format!("w{n}"));
        let at = self.cli("", &["work", "get", &id])["updated_at"]
            .as_str()
            .unwrap()
            .to_string();
        let update = ["work", "update", &id, "--expected-updated-at", &at];
        self.cli(&session, &[&update, args].concat());
    }

    /// `lanes` with the fakes answering: its rows by key, and its meta.
    fn lanes(&self, all: bool, gh: (&Value, i32), herdr: (&Value, i32)) -> (Value, Value) {
        for (name, (body, exit)) in [("gh", gh), ("herdr", herdr)] {
            let body = if body.is_string() {
                body.as_str().unwrap().to_string()
            } else {
                body.to_string()
            };
            std::fs::write(self.path(&format!("{name}.json")), body).unwrap();
            std::fs::write(self.path(&format!("{name}.exit")), exit.to_string()).unwrap();
        }
        let path = format!("{}:{}", self.bin.display(), std::env::var("PATH").unwrap());
        let mut cmd = Command::new(BIN);
        cmd.arg("--db")
            .arg(&self.db)
            .arg("lanes")
            .env("PATH", &path);
        if all {
            cmd.arg("--all");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        let rows = v["data"]["items"].as_array().unwrap();
        let by_key = rows
            .iter()
            .map(|r| (r["key"].as_str().unwrap().to_string(), r.clone()));
        (Value::Object(by_key.collect()), v["meta"].clone())
    }

    fn log(&self, name: &str) -> Vec<String> {
        let log = std::fs::read_to_string(self.path(&format!("{name}.log"))).unwrap_or_default();
        log.lines().map(String::from).collect()
    }

    /// Every event and lane row, to show `lanes` wrote nothing.
    fn ledger(&self) -> String {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        let q = "SELECT (SELECT count(*) || max(id) FROM events)
                  || (SELECT group_concat(id || status || updated_at) FROM lanes)";
        conn.query_row(q, [], |r| r.get(0)).unwrap()
    }
}

/// Lanes o/r#1 to o/r#10, work ids 1 to 10, as each test's comment says.
fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let (db, bin) = (dir.path().join("ledger.db"), dir.path().join("bin"));
    std::fs::create_dir(&bin).unwrap();
    for name in ["gh", "herdr"] {
        let f = bin.join(name);
        let d = dir.path().join(name).display().to_string();
        let script =
            format!("#!/bin/sh\necho \"$*\" >> {d}.log\ncat {d}.json\nexit $(cat {d}.exit)\n");
        std::fs::write(&f, script).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&f, mode).unwrap();
    }
    let s = Setup { _dir: dir, db, bin };
    let migrate = Command::new(BIN)
        .arg("--db")
        .arg(&s.db)
        .arg("migrate")
        .status();
    assert!(migrate.unwrap().success());
    for n in 1..=10 {
        let key = format!("o/r#{n}");
        s.cli(
            "wS",
            &[
                "work",
                "create",
                "--title",
                "t",
                "--source",
                "github",
                "--source-id",
                &key,
                "--repo",
                "o/r",
            ],
        );
    }
    for n in [1, 2, 3, 4, 5, 6, 8, 9] {
        let id = n.to_string();
        s.cli(
            &format!("w{n}"),
            &["work", "claim", &id, "--branch", &format!("b{n}")],
        );
    }
    for n in [3, 4, 5, 6, 8, 9] {
        let pr = format!("o/r#1{n}");
        s.update(n, &["--status", "review", "--pr", &pr]);
    }
    s.update(6, &["--next-action", "needs you: pick a name"]);
    s.cli("wS", &["work", "cancel", "10", "--reason", "r"]);
    let conn = rusqlite::Connection::open(&s.db).unwrap();
    for (n, ago) in [(8, "-3 days', '+1 minute"), (9, "-3 days', '-1 minute")] {
        common::restamp(&s.db, n, "v20");
        let at: String = conn
            .query_row(
                &format!("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '{ago}')"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        let sha = "a".repeat(40);
        let (id, pr) = (n.to_string(), format!("o/r#1{n}"));
        s.cli(
            &format!("w{n}"),
            &[
                "work",
                "merged",
                &id,
                "--pr",
                &pr,
                "--merge-sha",
                &sha,
                "--head",
                &sha,
                "--merged-at",
                &at,
            ],
        );
        conn.execute("UPDATE lanes SET status = 'done' WHERE id = ?1", [n])
            .unwrap();
    }
    s
}

fn pr(state: &str, mergeable: &str, threads: Value) -> Value {
    json!({"pullRequest": {"number": 1, "state": state, "mergedAt": null, "isDraft": false,
        "mergeable": mergeable, "headRefOid": "h",
        "commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"nodes": [
            {"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "SUCCESS"},
            {"__typename": "StatusContext", "context": "daisy review", "state": "PENDING"}]}}}}]},
        "reviewThreads": {"nodes": threads}}})
}

fn thread(resolved: bool, typename: &str, login: &str) -> Value {
    json!({"isResolved": resolved,
        "comments": {"nodes": [{"author": {"__typename": typename, "login": login}, "body": "b"}]}})
}

fn agents() -> Value {
    json!({"result": {"agents": [
        {"name": "r-1", "workspace_id": "wX", "agent_status": "working"},
        {"name": null, "workspace_id": "w2", "agent_status": "idle"}]}})
}

/// One gh and one herdr call for the whole table; agents by name (o/r#1)
/// or workspace (o/r#2); a merged PR (o/r#3), conflicts (o/r#4), threads
/// by a person and a bot under the board's no-handoff reason (o/r#5), a
/// needs-you next action (o/r#6), a lane never claimed (o/r#7); a lane
/// done just under three days ago shown (o/r#8), just over hidden but for
/// --all (o/r#9), a cancelled one never (o/r#10). Nothing is written.
#[test]
fn one_read_each_and_the_lane_states() {
    let s = setup();
    let gh = json!({"data": {
        "i1": {"issue": {"state": "OPEN"}},
        "p3": pr("MERGED", "UNKNOWN", json!([])),
        "p4": pr("OPEN", "CONFLICTING", json!([])),
        "p5": pr("OPEN", "MERGEABLE", json!([thread(false, "User", "ann"),
            thread(false, "User", "coderabbitai"), thread(true, "User", "bob")])),
        "p6": pr("OPEN", "MERGEABLE", json!([])),
    }});
    let before = s.ledger();
    let (rows, meta) = s.lanes(false, (&gh, 0), (&agents(), 0));
    assert_eq!(s.ledger(), before);
    assert_eq!(s.log("herdr"), ["agent list"]);
    // The query spans lines; each call starts one with its argv.
    let calls = s.log("gh");
    let starts = calls.iter().filter(|l| l.starts_with("api ")).count();
    assert_eq!(starts, 1, "{calls:?}");
    assert_eq!(calls[0], "api graphql -f query=query {");
    let aliases: Vec<&str> = calls
        .iter()
        .filter_map(|l| l.split_once(": repository"))
        .map(|(a, _)| a)
        .collect();
    assert_eq!(
        aliases,
        [
            "i1", "i2", "p3", "i3", "p4", "i4", "p5", "i5", "p6", "i6", "i7"
        ]
    );
    assert_eq!(
        meta["source_freshness"],
        json!({"github": {"status": "fresh"}, "herdr": {"status": "fresh"}})
    );
    let got = |k: &str, f: &str| rows[k][f].clone();
    let lane = |k: &str| (got(k, "lane"), got(k, "why"));
    assert_eq!(lane("o/r#1"), (json!("working"), json!("")));
    assert_eq!(got("o/r#1", "agent"), "working");
    assert_eq!(got("o/r#1", "tracker_state"), "open");
    assert_eq!(
        lane("o/r#2"),
        (json!("needs you"), json!("agent idle, waiting on: ?"))
    );
    assert_eq!(lane("o/r#3"), (json!("done"), json!("merged")));
    assert_eq!(
        lane("o/r#4"),
        (json!("needs you"), json!("merge conflicts"))
    );
    assert_eq!(
        lane("o/r#5"),
        (json!("in review"), json!("PR open, no handoff"))
    );
    assert_eq!(
        (got("o/r#5", "open_threads"), got("o/r#5", "people_threads")),
        (json!(2), json!(1))
    );
    assert_eq!(got("o/r#5", "pending_reviews"), json!(["daisy review"]));
    assert_eq!(got("o/r#5", "ci"), "pending");
    assert_eq!(lane("o/r#6"), (json!("needs you"), json!("pick a name")));
    assert_eq!(lane("o/r#7"), (json!("queued"), json!("")));
    assert_eq!(got("o/r#7", "agent"), Value::Null);
    assert_eq!(lane("o/r#8"), (json!("done"), json!("merged")));
    assert_eq!(got("o/r#8", "pr_state"), "MERGED");
    assert!(rows.get("o/r#9").is_none() && rows.get("o/r#10").is_none());
    let (all, _) = s.lanes(true, (&gh, 0), (&agents(), 0));
    assert_eq!(all["o/r#9"]["lane"], "done");
    assert!(all.get("o/r#10").is_none());
    assert_eq!(s.ledger(), before);
    let keys: Vec<&String> = rows.as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 8, "{keys:?}");
}

/// A gh answer with data but a non-zero exit (one PR not found) keeps the
/// rows it has; gh or herdr failing outright leaves the rows unknown,
/// says so in meta, and the command still answers.
#[test]
fn a_failed_read_degrades_the_rows() {
    let s = setup();
    let partial = json!({"data": {"p4": pr("OPEN", "CONFLICTING", json!([])), "p5": null},
        "errors": [{"message": "Could not resolve to a PullRequest"}]});
    let (rows, meta) = s.lanes(false, (&partial, 1), (&agents(), 0));
    assert_eq!(rows["o/r#4"]["lane"], "needs you");
    assert_eq!(rows["o/r#5"]["pr_state"], "UNKNOWN");
    assert_eq!(meta["source_freshness"]["github"]["status"], "error");
    let (rows, meta) = s.lanes(false, (&json!("gh: HTTP 502"), 1), (&json!("down"), 1));
    for k in ["o/r#3", "o/r#4", "o/r#5", "o/r#6"] {
        assert_eq!(rows[k]["pr_state"], "UNKNOWN", "{k}");
    }
    assert_eq!(meta["source_freshness"]["github"]["status"], "error");
    assert_eq!(meta["source_freshness"]["herdr"]["status"], "error");
    assert_eq!(rows["o/r#1"]["agent"], Value::Null);
    assert_eq!(
        (&rows["o/r#2"]["lane"], &rows["o/r#2"]["why"]),
        (&json!("needs you"), &json!("no agent running"))
    );
    assert_eq!(rows["o/r#8"]["pr_state"], "MERGED");
}
