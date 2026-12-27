//! `lanes` and `lane` through the binary, against a temp ledger, with a fake `gh`
//! and a fake `herdr` first on `PATH` that log their argv and print
//! gh.json and herdr.json, exiting with the code in gh.exit and
//! herdr.exit.

mod common;

use std::path::PathBuf;
use std::process::Command;

use chaperone_core::ledger::Ledger;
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

    /// `lanes --live` with the fakes answering: its rows by key, and its meta.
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
            .args(["lanes", "--live"])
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
        let script = format!("echo \"$*\" >> {d}.log\ncat {d}.json\nexit $(cat {d}.exit)\n");
        common::program(&f, script);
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
        common::unstamp(&s.db, n);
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
    let mut lost = pr("OPEN", "MERGEABLE", json!([]));
    lost["pullRequest"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"] = json!([
        {"name": "test", "status": "COMPLETED", "conclusion": "SUCCESS"},
        {"name": "mac", "status": "COMPLETED", "conclusion": "CANCELLED", "steps": {"totalCount": 0},
            "checkSuite": {"workflowRun": {"databaseId": 1}}}]);
    let gh = json!({"data": {
        "i1": {"issue": {"state": "OPEN"}},
        "p3": pr("MERGED", "UNKNOWN", json!([])),
        "p4": pr("OPEN", "CONFLICTING", json!([])),
        "p5": pr("OPEN", "MERGEABLE", json!([thread(false, "User", "ann"),
            thread(false, "User", "coderabbitai"), thread(true, "User", "bob")])),
        "p6": lost,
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
    assert_eq!(
        got("o/r#6", "ci"),
        "pending",
        "a job that never got a machine"
    );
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
    assert_eq!(rows["o/r#5"]["missing"], json!(["github"]));
    let (rows, meta) = s.lanes(false, (&json!("gh: HTTP 502"), 1), (&json!("down"), 1));
    for k in ["o/r#3", "o/r#4", "o/r#5", "o/r#6"] {
        assert_eq!(rows[k]["pr_state"], "UNKNOWN", "{k}");
    }
    assert_eq!(meta["source_freshness"]["github"]["status"], "error");
    assert_eq!(meta["source_freshness"]["herdr"]["status"], "error");
    assert_eq!(rows["o/r#1"]["agent"], Value::Null);
    assert_eq!(
        (&rows["o/r#2"]["lane"], &rows["o/r#2"]["why"]),
        (&json!("working"), &json!(""))
    );
    assert_eq!(rows["o/r#2"]["missing"], json!(["github", "herdr"]));
    assert_eq!(rows["o/r#8"]["missing"], json!([]));
    assert_eq!(rows["o/r#8"]["pr_state"], "MERGED");
}

/// Without --live neither gh nor herdr runs: the rows say what the ledger
/// knows and name what they lack.
#[test]
fn the_ledger_alone() {
    let s = setup();
    let path = format!("{}:{}", s.bin.display(), std::env::var("PATH").unwrap());
    let out = Command::new(BIN)
        .arg("--db")
        .arg(&s.db)
        .arg("lanes")
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(s.log("gh").is_empty() && s.log("herdr").is_empty());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let asked = &v["meta"]["source_freshness"];
    assert_eq!(asked["github"]["status"], "not_asked");
    assert_eq!(asked["herdr"]["status"], "not_asked");
    let rows = v["data"]["items"].as_array().unwrap();
    let row = |k: &str| rows.iter().find(|r| r["key"] == k).unwrap();
    assert_eq!(row("o/r#1")["lane"], "working");
    assert_eq!(row("o/r#1")["step"], "claimed");
    assert_eq!(row("o/r#1")["missing"], json!(["github", "herdr"]));
    assert_eq!(row("o/r#3")["pr_state"], "UNKNOWN");
    assert_eq!(row("o/r#6")["why"], "pick a name");
    assert_eq!(row("o/r#8")["step"], "merged");
}

/// `--repo` keeps one repo's lanes on `lanes` and `work board`, in any
/// case; one that is not owner/name is refused, not an empty list.
#[test]
fn the_repo_filter() {
    let s = setup();
    let create = ["work", "create", "--title", "t", "--repo", "o/other"];
    s.cli("wS", &create);
    let ids = |v: &Value, id: &str| {
        let ids: Vec<i64> = (v.as_array().unwrap().iter())
            .map(|r| r.pointer(id).unwrap().as_i64().unwrap())
            .collect();
        ids
    };
    let lanes = s.cli("", &["lanes", "--repo", "O/Other"]);
    assert_eq!(ids(&lanes["items"], "/work_id"), [11]);
    let board = s.cli("", &["work", "board", "--repo", "O/Other"]);
    assert_eq!(ids(&board["other"], "/item/id"), [11]);
    let board = s.cli("", &["work", "board", "--repo", "o/r"]);
    assert_eq!(ids(&board["other"], "/item/id"), [1, 2, 3, 4, 5, 6, 7]);
    for args in [
        &["lanes", "--repo", "r"][..],
        &["work", "board", "--repo", "r"],
    ] {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&s.db)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(err.contains("repo must be owner/name, got 'r'"), "{err}");
    }
}

#[test]
fn a_lane_behind_its_own_check_works() {
    let s = setup();
    let lane_of = |work: i64, status: &str| {
        let herdr = json!({"result": {"agents": [
            {"name": format!("r-{work}"), "agent_status": status}]}});
        let (rows, _) = s.lanes(true, (&json!({"data": {}}), 0), (&herdr, 0));
        let r = &rows[format!("o/r#{work}")];
        json!([r["lane"], r["why"], r["running_check"]])
    };
    let inbox = || s.cli("", &["inbox", "--json"])["items"].to_string();
    let idle = json!(["needs you", "agent idle, waiting on: ?", null]);
    let works = json!(["working", "its verify is running", "verify"]);
    assert_eq!(lane_of(2, "idle"), idle);

    let ledger = Ledger::open(&s.db).unwrap();
    let check = |work| ledger.lock_check(&s.db, work, "verify").unwrap().unwrap();
    let held = [2, 6, 8].map(check);
    assert_eq!(lane_of(2, "idle"), works);
    assert_eq!(
        lane_of(2, "blocked"),
        json!(["needs you", "agent blocked, waiting on: ?", "verify"])
    );
    let expired = "UPDATE lanes SET lease_expires_at = '2026-01-01T00:00:00.000Z' WHERE id = 2";
    let conn = rusqlite::Connection::open(&s.db).unwrap();
    conn.execute(expired, []).unwrap();
    assert_eq!(lane_of(2, "idle"), works);
    assert!(!inbox().contains("o/r#2"));
    let page = Command::new(BIN)
        .arg("--db")
        .arg(&s.db)
        .args(["lane", "2"])
        .output();
    let page = String::from_utf8(page.unwrap().stdout).unwrap();
    assert!(page.contains("working   its verify is running"), "{page}");
    assert_eq!(
        lane_of(6, "idle"),
        json!(["needs you", "pick a name", "verify"])
    );
    assert!(inbox().contains("pick a name"));
    assert_eq!(lane_of(8, "idle"), json!(["done", "merged", null]));

    drop(held);
    assert_eq!(lane_of(2, "idle")[0], "needs you");
    assert!(inbox().contains("lease expired"));
}

/// The page and its JSON: the live lane of a key two lanes share, the
/// questions with their answers, and a plan whose file is gone.
#[test]
fn one_lanes_page() {
    let s = setup();
    let create = ["work", "create", "--title", "again", "--source", "github"];
    s.cli("wS", &[&create[..], &["--source-id", "o/r#10"]].concat());
    s.cli("w11", &["work", "claim", "11"]);
    let handoff = |questions: Value, next: &str| {
        let f = s.path("handoff.json");
        let body = json!({"summary": "s", "status": "active", "next_action": next,
            "open_questions": questions,
            "brief": {"goal": "the goal", "decisions": ["use a table"]}});
        std::fs::write(&f, body.to_string()).unwrap();
        s.cli("w11", &["work", "handoff", "11", f.to_str().unwrap()]);
    };
    handoff(json!(["which colour?"]), "needs you: a colour");
    handoff(json!(["which size?"]), "resolved: blue");
    let ask = [
        "attention",
        "record",
        "--work",
        "11",
        "--by",
        "orchestrator",
    ];
    let asked = [
        "--type",
        "asked",
        "--reason",
        "question.scope",
        "--note",
        "how far?",
    ];
    let id = s.cli("wS", &[&ask[..], &asked].concat())["event_id"].to_string();
    let answered = [
        "--type",
        "answered",
        "--answers",
        &id,
        "--note",
        "all of it",
    ];
    s.cli("wS", &[&ask[..], &answered].concat());
    let conn = rusqlite::Connection::open(&s.db).unwrap();
    let plan = json!({"check": "plan_check", "outcome": "skipped", "plan_ref": "a".repeat(64)});
    conn.execute(
        "INSERT INTO events (at, actor_agent, actor_session, lane_id, kind, payload_json, idempotency_key)
         VALUES ('2026-01-01T00:00:00.000Z', 'a', 'w11', 11, 'check.finished', ?1, 'plan')",
        [plan.to_string()],
    )
    .unwrap();
    let read = json!({"type": "read", "by": "lane", "answers": id.parse::<i64>().unwrap()});
    conn.execute(
        "INSERT INTO events (at, actor_agent, actor_session, lane_id, kind, payload_json, idempotency_key)
         VALUES ('2026-01-01T00:00:00.000Z', 'a', 'w11', 11, 'attention.recorded', ?1, 'read')",
        [read.to_string()],
    )
    .unwrap();

    let v = s.cli("", &["lane", "O/R#10", "--format", "json"]);
    assert_eq!(v["item"]["id"], 11);
    assert_eq!(v["other_lanes"], json!([10]));
    assert_eq!(
        (&v["goal"], &v["step"]),
        (&json!("the goal"), &json!("building"))
    );
    assert_eq!(v["decisions"], json!(["use a table"]));
    let questions: Vec<Value> = (v["questions"].as_array().unwrap().iter())
        .map(|q| json!([q["question"], q["open"], q["answers"]]))
        .collect();
    assert_eq!(
        questions,
        [
            json!(["which colour?", false, ["blue"]]),
            json!(["which size?", true, []]),
            json!(["how far?", false, ["all of it"]]),
        ]
    );
    let run = |lane: &str| {
        let mut cmd = Command::new(BIN);
        cmd.arg("--db").arg(&s.db).args(["lane", lane]);
        cmd.output().unwrap()
    };
    let page = String::from_utf8(run("11").stdout).unwrap();
    for part in [
        "o/r#10  again\n",
        "also      lanes 10 on this key",
        "answer: blue",
        "Findings\nnone recorded",
        "tokens    none recorded",
        "started   2",
        "but it could not be read",
    ] {
        assert!(page.contains(part), "no {part:?} in:\n{page}");
    }
    let unknown = run("o/r#99");
    assert_eq!(unknown.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("not_found"));
}

/// `repo`, and from the lane's usage its newest own model, its tokens
/// without cache reads, those it read from cache and the total; `pane` from
/// herdr. A done lane, or one with no usage, has none of them, and a count
/// no message reported is null. `started_at` is null before the first claim.
#[test]
fn model_tokens_and_pane() {
    let s = setup();
    let conn = rusqlite::Connection::open(&s.db).unwrap();
    for (lane, source, model) in [
        (1, "parent", "old"),
        (1, "parent", "new"),
        (1, "subagent", "helper"),
        (8, "parent", "new"),
        (4, "parent", "new"),
    ] {
        let read = (lane != 4).then_some(5000);
        let usage = json!({"source": source, "model": model, "uncached_input": 1,
            "cache_write": 20, "cache_read": read, "output": 300});
        conn.execute(
            "INSERT INTO events (at, lane_id, kind, payload_json)
             VALUES ('2026-01-01T00:00:00.000Z', ?1, 'usage.reported', ?2)",
            rusqlite::params![lane, usage.to_string()],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO events (at, lane_id, kind, payload_json)
         VALUES ('2026-01-01T00:00:00.000Z', 5, 'usage.reported', '{\"source\": \"harness\"}')",
        [],
    )
    .unwrap();
    let herdr = json!({"result": {"agents": [
        {"name": "r-1", "pane_id": "wX:p2", "agent_status": "working"}]}});
    let (rows, _) = s.lanes(false, (&json!({"data": {}}), 0), (&herdr, 0));
    let of = |key: &str| {
        let r = &rows[key];
        json!([r["repo"], r["model"], r["tokens"], r["pane"]])
    };
    assert_eq!(of("o/r#1"), json!(["o/r", "new", 963, "wX:p2"]));
    assert_eq!(of("o/r#2"), json!(["o/r", null, null, null]));
    assert_eq!(of("o/r#8"), json!(["o/r", null, null, null]));
    let counts = |key: &str| {
        ["new_tokens", "cache_read_tokens", "total_tokens"].map(|k| rows[key][k].as_i64())
    };
    assert_eq!(counts("o/r#1"), [Some(963), Some(15_000), Some(15_963)]);
    assert_eq!(counts("o/r#2"), [None; 3]);
    assert_eq!(
        counts("o/r#5"),
        [None; 3],
        "a session that reported no count"
    );
    assert_eq!(counts("o/r#4"), [Some(321), None, None]);
    let claimed: Option<String> = conn
        .query_row("SELECT claimed_at FROM lanes WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(rows["o/r#1"]["started_at"], json!(claimed));
    assert_eq!(rows["o/r#7"]["started_at"], Value::Null);

    let page = |lane: &str| {
        let mut cmd = Command::new(BIN);
        cmd.arg("--db").arg(&s.db).args(["lane", lane]);
        String::from_utf8(cmd.output().unwrap().stdout).unwrap()
    };
    let (one, never) = (page("1"), page("7"));
    let numbers = "tokens    963 new, 15000 read from cache, 15963 total\n";
    assert!(one.contains(numbers), "{one}");
    assert!(never.contains("started   none recorded"), "{never}");
}

#[test]
fn a_recent_answer_is_shared_with_its_age_and_a_partial_one_is_not() {
    let s = setup();
    let asked = || {
        let calls = s.log("gh");
        calls.iter().filter(|l| l.starts_with("api ")).count()
    };
    let conflicts = json!({"data": {"p4": pr("OPEN", "CONFLICTING", json!([]))}});
    s.lanes(false, (&conflicts, 1), (&agents(), 0));
    s.lanes(false, (&conflicts, 0), (&agents(), 0));
    assert_eq!(asked(), 2);

    let kept = s.db.with_file_name("ledger.db.github-read");
    let age = |secs: u64| {
        let text = std::fs::read(&kept).unwrap();
        let mut all: Value = serde_json::from_slice(&text).unwrap();
        for (_, answer) in all.as_object_mut().unwrap() {
            answer[0] = json!(answer[0].as_u64().unwrap() - secs);
        }
        std::fs::write(&kept, all.to_string()).unwrap();
    };
    age(30);
    let down = json!("gh: HTTP 502");
    let (rows, meta) = s.lanes(true, (&down, 1), (&agents(), 0));
    assert_eq!(asked(), 2);
    assert_eq!(rows["o/r#4"]["why"], "merge conflicts");
    let github = &meta["source_freshness"]["github"];
    assert_eq!(github["status"], "fresh");
    assert!((30..60).contains(&github["age_secs"].as_u64().unwrap()));
    age(60);
    let (_, meta) = s.lanes(false, (&down, 1), (&agents(), 0));
    assert_eq!(asked(), 3);
    assert_eq!(meta["source_freshness"]["github"]["status"], "error");
}
