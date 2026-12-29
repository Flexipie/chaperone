//! `bots` through the binary, `queue run` with a fake `spawn`, and a fake `ssh` that runs what it is
//! given against the server's own ledger.

mod common;

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use chaperone_core::ledger::{Actor, EventKind, Ledger, Mutation};
use chaperone_core::queue::Level;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

/// As the real one in a repo whose tracker is Linear: the key uppercased, a title and a text of its own.
const SPAWN: &str = r#"for key; do :; done
key=$(echo "$key" | tr a-z A-Z)
echo "$@" >> "$DB.spawned"
id=$("$BIN" --db "$DB" work create --source linear --source-id "$key" --title theirs --repo x/y \
  --idempotency-key "lane:$key" --agent lane --session w | sed -n 's/^ *"id": \([0-9]*\).*/\1/p')
echo '{"title":"theirs","body":"do something else"}' > "$DB.text"
"$BIN" --db "$DB" work claim "$id" --source-text-file "$DB.text" --agent lane --session w >&2 || exit 1
"$BIN" --db "$DB" work heartbeat "$id" --agent lane --session w >&2
echo '{"status":"started","why":"room"}'"#;

struct Setup {
    dir: tempfile::TempDir,
}

fn who(name: &str) -> Actor {
    Actor {
        agent: Some(name.into()),
        session: Some("w".into()),
    }
}

impl Setup {
    /// Two machines, `o/r` at auto on the laptop.
    fn new() -> Setup {
        let s = Setup {
            dir: tempfile::tempdir().unwrap(),
        };
        let d = s.dir.path().display().to_string();
        std::fs::create_dir(s.path("bin")).unwrap();
        s.script("bin/gh", "exit 1");
        s.script("bin/spawn", SPAWN);
        s.script(
            "bin/ssh",
            &format!(
                "while [ \"$1\" != -- ]; do shift; done\nshift 2
                 PATH='{d}/server':$PATH; exec sh -c \"$*\""
            ),
        );
        for machine in ["laptop", "server"] {
            std::fs::create_dir(s.path(machine)).unwrap();
            s.on(machine, &["migrate"]);
        }
        let real = format!("exec '{BIN}' --db '{d}/server/ledger.db' \"$@\"");
        s.script("server/chaperone", &real);
        s.ok(&["queue", "limit", "9"]);
        let auto = s
            .ledger()
            .level_set(&who("owner"), "o/r", Level::Auto, &d, None, false);
        auto.unwrap().unwrap();
        s
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }

    fn script(&self, name: &str, body: &str) {
        common::program(self.path(name), body);
    }

    fn ledger(&self) -> Ledger {
        Ledger::open(&self.path("laptop/ledger.db")).unwrap()
    }

    fn run(&self, machine: &str, args: &[&str]) -> Output {
        let db = self.path(machine).join("ledger.db");
        let mut cmd = Command::new(BIN);
        cmd.arg("--db")
            .arg(&db)
            .args(args)
            .stdin(Stdio::null())
            .env("PATH", common::bare_path(&self.path("bin")))
            .env("BIN", BIN)
            .env("DB", &db)
            .env("CHAPERONE_START_WAIT", "1")
            .env_remove("DAISY_CLI_READONLY")
            .env_remove("CHAPERONE_LOCAL");
        cmd.output().unwrap()
    }

    fn on(&self, machine: &str, args: &[&str]) -> Value {
        let out = self.run(machine, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn ok(&self, args: &[&str]) -> Value {
        self.on("laptop", args)["data"].take()
    }

    fn refused(&self, args: &[&str]) -> String {
        let out = self.run("laptop", args);
        assert!(!out.status.success(), "{out:?}");
        let v: Value = serde_json::from_slice(&out.stderr).unwrap();
        v["error"]["message"].as_str().unwrap().to_string()
    }

    fn start(&self) -> String {
        let run = self.ok(&["bots", "run", "checks", "--repo", "o/r"]);
        run["key"].as_str().unwrap().to_string()
    }

    fn list(&self) -> (Vec<Value>, Value) {
        let mut v = self.on("laptop", &["bots", "list", "--live"]);
        let rows = v["data"]["items"].as_array().unwrap().clone();
        (rows, v["meta"]["source_freshness"].take())
    }
}

#[test]
fn a_run_is_an_ordinary_lane_with_the_task_chaperone_ships() {
    let s = Setup::new();
    let key = s.start();
    assert!(
        key.starts_with("bot/checks-") && key.ends_with("/o/r#1"),
        "{key}"
    );
    let item = &s.ok(&["queue", "next"])["start"][0];
    assert_eq!(
        (&item["key"], &item["stage"]),
        (&json!(key), &json!("ready"))
    );
    let (rows, _) = s.list();
    assert_eq!(rows[0]["runs"][0]["result"], "waits in the queue");

    let ran = s.ok(&["queue", "run"]);
    assert_eq!(ran["started"][0]["key"], json!(key), "{ran}");
    let spawned = std::fs::read_to_string(s.path("laptop/ledger.db.spawned")).unwrap();
    assert!(
        spawned.contains(&format!("--title {key}=Turn a written rule")),
        "{spawned}"
    );
    let lane = s.ok(&["work", "get", "1"]);
    assert_eq!(lane["source_key"], json!(key));
    assert_eq!(
        (&lane["repo_slug"], &lane["source"]),
        (&json!("o/r"), &json!("bot"))
    );
    assert_eq!(lane["title"], "Turn a written rule into a check");
    assert_eq!(lane["issue_text"], "chaperone");
    assert_eq!(s.ok(&["queue", "list"])["items"], json!([]));
    assert_eq!(s.ok(&["queue", "next"])["lanes"]["working"], 1);
    let text = chaperone_core::review::source_text(&s.ledger(), 1).unwrap();
    let task = text["body"].as_str().unwrap();
    assert!(task.contains("One rule, one PR"), "{task}");
    let item = s.ledger().work_get(1, &s.ledger().now().unwrap());
    let goal = chaperone_core::review::goal(&s.ledger(), &item.unwrap().unwrap()).unwrap();
    assert!(
        goal.contains(task) && !goal.contains("the owner's words"),
        "{goal}"
    );
    let (rows, _) = s.list();
    assert_eq!(rows[0]["running"]["on"], json!(key));
}

#[test]
fn nothing_but_bots_run_makes_a_run() {
    let s = Setup::new();
    let key = "bot/checks-261201010101001/o/r#1";
    for source in ["github", "linear", "issue", "bot", "manual"] {
        let create = ["work", "create", "--title=t", "--source", source];
        let who = ["--agent=lane", "--session=w"];
        let why = s.refused(&[&create[..], &["--source-id", key], &who].concat());
        assert!(why.contains("only `chaperone bots run`"), "{source}: {why}");
    }
    let own = [
        "work",
        "create",
        "--title=t",
        "--source=bot",
        "--source-id=x",
    ];
    let why = s.refused(&[&own[..], &["--agent=lane", "--session=w"]].concat());
    assert!(why.contains("not a valid bot id"), "{why}");
    let why = s.refused(&["queue", "add", key, "--repo", "o/r"]);
    assert!(why.contains("a queue key is"), "{why}");
    let why = s.refused(&["bots", "run", "sh -c true", "--repo", "o/r"]);
    assert!(why.contains("not found") || why.contains("no bot"), "{why}");
    assert!(s.ledger().bot_runs().unwrap().is_empty());
}

#[test]
fn a_run_waits_as_any_item_does() {
    let s = Setup::new();
    let elsewhere = s.ok(&["bots", "run", "checks", "--repo", "o/off"]);
    let why = elsewhere["will_not_start"].as_str().unwrap();
    assert!(why.contains("o/off is at off"), "{why}");
    s.start();
    s.ok(&["queue", "limit", "0", "--repo", "o/r"]);
    let waits = || {
        let next = s.ok(&["queue", "next"]);
        assert_eq!(next["start"], json!([]));
        let why = |i: usize| next["waiting"][i]["waiting"].to_string();
        (why(0), why(1))
    };
    let (off, full) = waits();
    assert!(off.contains("o/off is at off"), "{off}");
    assert!(full.contains("at its limit of 0"), "{full}");
}

#[test]
fn a_paused_bot_starts_nothing_until_it_is_resumed() {
    let s = Setup::new();
    let key = s.start();
    s.ok(&["bots", "pause", "checks"]);
    assert_eq!(s.list().0[0]["paused"], true);
    let why = s.refused(&["bots", "run", "checks", "--repo", "o/r"]);
    assert!(why.contains("`chaperone bots resume checks`"), "{why}");
    let ran = s.ok(&["queue", "run"]);
    assert_eq!(ran["started"], json!([]));
    s.ok(&["bots", "resume", "checks"]);
    assert_eq!(s.list().0[0]["paused"], false);
    assert_eq!(s.ok(&["queue", "run"])["started"][0]["key"], json!(key));
    let why = s.refused(&["bots", "pause", "gone"]);
    assert!(why.contains("gone"), "{why}");
}

#[test]
fn a_run_says_what_became_of_its_pr() {
    let s = Setup::new();
    s.start();
    s.ok(&["queue", "run"]);
    let conn = rusqlite::Connection::open(s.path("laptop/ledger.db")).unwrap();
    let run = |pr: &str| {
        let sql = "UPDATE lanes SET pr_ref = ?1, status = 'review' WHERE id = 1";
        conn.execute(sql, [pr]).unwrap();
        let (rows, fresh) = s.list();
        let run = &rows[0]["runs"][0];
        assert_eq!(run["opened"], pr);
        assert!(rows[0]["running"].is_null(), "it waits for its merge");
        json!([run["became"], fresh["github"]["status"]])
    };
    assert_eq!(run("o/r#9"), json!([null, "error"]));
    for (pr, state, became) in [
        ("o/r#7", "OPEN", "open"),
        ("o/r#8", "CLOSED", "closed without a change"),
    ] {
        let data = json!({ "data": { "p0": { "pullRequest": { "state": state } } } });
        s.script("bin/gh", &format!("echo '{data}'"));
        assert_eq!(run(pr), json!([became, "fresh"]));
    }
    s.script("bin/gh", "exit 1");
    let merged = json!({ "pr": "o/r#9", "merge_sha": "abc1234", "head_sha": "abc1235",
        "merged_at": "2026-12-27T00:00:00.000Z" });
    let merged = Mutation::Event {
        kind: EventKind::PrMerged,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(merged).unwrap(),
    };
    let ledger = s.ledger();
    let at = ledger.now().unwrap();
    ledger.apply(&who("owner"), None, &at, merged).unwrap();
    assert_eq!(run("o/r#9"), json!(["merged", null]));
}

#[test]
fn an_act_reaches_the_named_machine_alone() {
    let s = Setup::new();
    let both = "machine = 'laptop'\n[[remote]]\nmachine = 'server'\nssh = 'host'\n
        [repos]\n'o/s' = ['server']\n";
    std::fs::write(s.path("laptop/machines.toml"), both).unwrap();
    let run = ["bots", "--machine=server", "run", "checks", "--repo"];
    let done = s.ok(&[&run[..], &["o/s"]].concat());
    assert_eq!(done["machine"], "server");
    let why = s.refused(&["bots", "run", "checks", "--repo", "o/s"]);
    assert!(why.contains("may not run on laptop"), "{why}");
    s.ok(&["bots", "--machine=server", "pause", "checks"]);
    let (rows, _) = s.list();
    let on: Vec<_> = rows
        .iter()
        .map(|r| json!([r["machine"], r["repo"], r["paused"], r["runs"][0]["key"]]))
        .collect();
    assert_eq!(
        on,
        [
            json!(["laptop", "o/r", false, null]),
            json!(["server", "o/s", true, done["key"]])
        ]
    );
    s.script("bin/ssh", "echo 'no route' >&2; exit 255");
    let (rows, fresh) = s.list();
    assert!(
        rows[1]["age_secs"].is_u64(),
        "the last reading stays: {rows:?}"
    );
    let why = fresh["machines"]["server"]["error"].as_str().unwrap();
    assert!(why.contains("no route"), "{why}");
}

#[test]
fn a_repo_keeps_its_own_spelling_however_it_is_typed() {
    let s = Setup::new();
    let d = s.dir.path().display().to_string();
    let auto = Level::Auto;
    let set = s
        .ledger()
        .level_set(&who("owner"), "Own/Repo", auto, &d, None, false);
    set.unwrap().unwrap();
    assert_eq!(s.list().0[1]["repo"], "Own/Repo");
    let run = s.ok(&["bots", "run", "checks", "--repo", "own/repo"]);
    let key = run["key"].as_str().unwrap();
    assert!(key.ends_with("/Own/Repo#1"), "{key}");
    assert_eq!(s.ok(&["queue", "list"])["items"][0]["repo"], "Own/Repo");
    let (rows, _) = s.list();
    assert_eq!((rows.len(), &rows[1]["runs"][0]["key"]), (2, &json!(key)));
}

#[test]
fn a_run_that_cannot_start_says_how_to_run_it_again() {
    let s = Setup::new();
    s.script("bin/spawn", "echo 'spawn: no wifi' >&2; exit 1");
    let key = s.start();
    s.ok(&["queue", "run"]);
    s.ok(&["queue", "run"]);
    let next = s.ok(&["queue", "next"]);
    let why = next["waiting"][0]["waiting"].as_str().unwrap();
    let again =
        format!("`chaperone queue remove {key}`, then `chaperone bots run checks --repo o/r`");
    assert!(why.contains(&again), "{why}");
    let run = &s.list().0[0]["runs"][0];
    assert_eq!(
        (&run["ok"], &run["result"]),
        (&json!(false), &json!("spawn: no wifi"))
    );
}

#[test]
fn what_is_no_pr_is_not_asked_of_github() {
    let s = Setup::new();
    let both = "machine = 'laptop'\n[[remote]]\nmachine = 'server'\nssh = 'host'\n";
    std::fs::write(s.path("laptop/machines.toml"), both).unwrap();
    let old = json!({ "ok": true, "meta": {}, "data": { "items": [
        { "id": "old", "machine": "server", "runs": [{ "opened": "T-1" }] }] } });
    s.script("server/chaperone", &format!("echo '{old}'"));
    let (rows, fresh) = s.list();
    assert_eq!(rows[1]["runs"][0]["opened"], "T-1");
    assert!(fresh["github"].is_null(), "{fresh}");
}
