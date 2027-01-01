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
        common::git(s.dir.path(), &["init", "-q"]);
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
        let mut rows = v["data"]["items"].as_array().unwrap().clone();
        // Each repo has a row for the other bot too.
        rows.retain(|r| r["id"] != "changes");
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
    assert!(task.contains("one small PR brings one find"), "{task}");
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

const ON: &str = "every_days = 7\ntoken_limit = 1000\n";

impl Setup {
    /// `o/r` as a clone whose base branch has `profile`.
    fn profile(&self, profile: &str) {
        let (origin, clone) = (self.path("origin"), self.path("clone"));
        if !origin.exists() {
            std::fs::create_dir(&origin).unwrap();
            common::git(&origin, &["init", "-q", "-b", "main"]);
            self.commit(profile);
            let to = clone.to_str().unwrap();
            common::git(&origin, &["clone", "-q", ".", to]);
            self.auto("laptop", "o/r", to);
            return;
        }
        self.commit(profile);
    }

    fn commit(&self, profile: &str) {
        let origin = self.path("origin");
        std::fs::create_dir_all(origin.join(".chaperone")).unwrap();
        std::fs::write(origin.join(".chaperone/profile.toml"), profile).unwrap();
        common::git(&origin, &["add", "."]);
        common::git(&origin, &["commit", "-q", "--allow-empty", "-m", "profile"]);
    }

    fn auto(&self, machine: &str, repo: &str, path: &str) {
        let ledger = Ledger::open(&self.path(machine).join("ledger.db")).unwrap();
        let set = ledger.level_set(&who("owner"), repo, Level::Auto, path, None, false);
        set.unwrap().unwrap();
    }

    /// What the timer queued, and why it did not read a setting.
    fn tick(&self) -> (usize, Value) {
        let mut bots = self.ok(&["queue", "run"])["bots"].take();
        let queued = bots["queued"].as_array().unwrap().len();
        (queued, bots["unread"].take())
    }

    fn row(&self) -> Value {
        let mut rows = self.list().0;
        rows.retain(|r| r["machine"] != "server" && r["repo"] == "o/r");
        rows.remove(0)
    }

    fn sql(&self, sql: &str) {
        let conn = rusqlite::Connection::open(self.path("laptop/ledger.db")).unwrap();
        conn.execute_batch(sql).unwrap();
    }

    fn days_pass(&self, days: u32) {
        self.sql(&format!(
            "UPDATE events SET at = strftime('%Y-%m-%dT%H:%M:%fZ', at, '-{days} days')
             WHERE kind = 'queue.added'"
        ));
    }

    /// herdr with `agents`, and no pane.
    fn agents(&self, agents: &str) {
        let list = format!(r#"{{"result":{{"agents":[{agents}],"panes":[]}}}}"#);
        self.script("bin/herdr", &format!("[ \"$2\" = list ] && echo '{list}'"));
    }

    fn pr_is(&self, state: &str) {
        let data = json!({ "data": { "p0": { "pullRequest": { "state": state } } } });
        self.script("bin/gh", &format!("echo '{data}'"));
    }
}

#[test]
fn a_bot_is_off_until_the_base_branch_or_the_owner_switches_it_on() {
    let s = Setup::new();
    s.profile("");
    assert_eq!(s.tick(), (0, json!({})));
    assert_eq!(s.row()["next_run_at"], Value::Null);
    let on = format!("[bots.checks]\n{ON}");
    std::fs::create_dir_all(s.path("clone/.chaperone")).unwrap();
    std::fs::write(s.path("clone/.chaperone/profile.toml"), &on).unwrap();
    assert_eq!(s.tick().0, 0, "a checkout's own file is no base branch");
    s.commit(&on);
    assert_eq!(s.tick(), (1, json!({})), "the timer fetches the base");
    let row = s.row();
    assert_eq!(
        (&row["every_days"], &row["token_limit"]),
        (&json!(7), &json!(1000))
    );
    assert_eq!(row["runs"][0]["token_limit"], 1000);

    let s = Setup::new();
    s.profile("");
    std::fs::write(s.path("laptop/bots.toml"), format!("['O/R'.checks]\n{ON}")).unwrap();
    assert_eq!(s.tick().0, 1);
}

#[test]
fn the_owners_file_wins_over_the_repos_and_the_pause_over_both() {
    let s = Setup::new();
    s.profile("");
    let twice = format!("['O/R'.checks]\n{ON}['o/r'.checks]\n{ON}");
    std::fs::write(s.path("laptop/bots.toml"), twice).unwrap();
    assert_eq!(s.row()["in_profile"], false, "the profile has it off");
    s.profile(&format!("[bots.checks]\n{ON}"));
    let own = "['o/r'.checks]\nevery_days = 30\ntoken_limit = 5\n";
    std::fs::write(s.path("laptop/bots.toml"), own).unwrap();
    let row = s.row();
    assert_eq!(
        (&row["every_days"], &row["token_limit"]),
        (&json!(30), &json!(5))
    );
    s.ok(&["bots", "pause", "checks"]);
    assert_eq!(s.tick().0, 0);
    s.ok(&["bots", "resume", "checks"]);
    assert_eq!(s.tick().0, 1);
}

#[test]
fn a_setting_that_cannot_be_read_is_said_and_starts_nothing() {
    let s = Setup::new();
    for (bad, says) in [
        ("[bots.checks]\nevery_days = 7\n", "token_limit"),
        (
            "[bots.checks]\nevery_days = 0\ntoken_limit = 1\n",
            "nonzero",
        ),
        (
            "[bots.checks]\nevery_days = 7\ntoken_limit = 1\ncommand = 'x'\n",
            "command",
        ),
        (
            "[bots.mine]\nevery_days = 7\ntoken_limit = 1\n",
            "ships no bot",
        ),
        ("bots = [", ".chaperone/profile.toml"),
    ] {
        s.profile(bad);
        let (queued, unread) = s.tick();
        let why = unread["o/r"].as_str().unwrap_or_default();
        assert!(queued == 0 && why.contains(says), "{bad}: {unread}");
        assert_eq!(s.row()["unread"], json!(why));
    }
    s.profile(&format!("[bots.checks]\n{ON}"));
    std::fs::write(s.path("laptop/bots.toml"), "command = ['x']").unwrap();
    let (queued, unread) = s.tick();
    assert!(
        queued == 0 && unread["o/r"].to_string().contains("bots.toml"),
        "{unread}"
    );
    let no_repo = format!("[bots.checks]\n{ON}");
    std::fs::write(s.path("laptop/bots.toml"), no_repo).unwrap();
    let (queued, unread) = s.tick();
    let why = unread["o/r"].to_string();
    assert!(queued == 0 && why.contains("is no repo"), "{unread}");
    std::fs::remove_file(s.path("laptop/bots.toml")).unwrap();
    std::fs::rename(s.path("origin"), s.path("gone")).unwrap();
    let (queued, unread) = s.tick();
    assert!(
        queued == 0 && unread["o/r"].is_string(),
        "not fetched: {unread}"
    );
}

#[test]
fn a_run_by_hand_is_refused_where_its_limit_cannot_be_read() {
    let s = Setup::new();
    s.profile("[bots.checks]\nevery_days = 7\n");
    let why = s.refused(&["bots", "run", "checks", "--repo", "o/r"]);
    assert!(
        why.contains("token_limit") && why.contains("no run was queued"),
        "{why}"
    );
    assert_eq!(s.row()["runs"], json!([]));

    let s = Setup::new();
    s.profile("");
    let run = s.ok(&["bots", "run", "checks", "--repo", "o/r"]);
    assert_eq!(run["token_limit"], Value::Null, "it is off, so it has none");
    assert!(
        run["key"].is_string() && run.get("unread").is_none(),
        "{run}"
    );
}

#[test]
fn a_due_bot_runs_once_however_long_the_machine_slept() {
    let s = Setup::new();
    s.profile(&format!("[bots.checks]\n{ON}"));
    assert_eq!(s.tick().0, 1);
    let end = "UPDATE lanes SET status = 'done'";
    s.sql(end);
    s.days_pass(6);
    assert_eq!(s.tick().0, 0);
    s.days_pass(60);
    assert_eq!(s.tick().0, 1);
    s.sql(end);
    assert_eq!(s.tick().0, 0, "not once per missed time");
    s.days_pass(8);
    let key = s.start();
    s.ok(&["queue", "remove", &key]);
    assert_eq!(s.tick().0, 0, "a removed run was the last one");
}

#[test]
fn a_due_bot_waits_for_its_last_run_and_its_pr() {
    let s = Setup::new();
    s.profile(&format!("[bots.checks]\n{ON}"));
    s.tick();
    s.days_pass(8);
    let waits = |says: &str| {
        assert_eq!(s.tick().0, 0, "{says}");
        let row = s.row();
        assert!(row["unread"].is_null(), "{says}: {row}");
        let why = row["waits"].to_string();
        assert!(why.contains(says), "{says}: {why}");
    };
    waits("is not over: being built");
    s.sql("UPDATE lanes SET status = 'done', pr_ref = 'o/r#7'");
    waits("whether its PR o/r#7 is still open is not known");
    s.pr_is("OPEN");
    waits("its PR o/r#7 is still open");
    std::fs::remove_file(s.path("laptop/ledger.db.github-read")).unwrap();
    s.pr_is("CLOSED");
    assert_eq!(s.tick().0, 1);
}

/// As the real one when herdr refuses to start the agent: the lane is claimed, and nothing runs.
const NO_AGENT: &str = r#"for key; do :; done
id=$("$BIN" --db "$DB" work create --title theirs --source-id "$key" --idempotency-key "lane:$key" \
  --agent lane --session w | sed -n 's/^ *"id": \([0-9]*\).*/\1/p')
"$BIN" --db "$DB" work claim "$id" --agent lane --session w >&2 || exit 1
echo '{"status":"started","why":"room"}'"#;

const NO_LEASE: &str = "UPDATE lanes SET lease_expires_at = '2026-01-01T00:00:00.000Z'";

/// A bot on in `o/r`, its first run claimed, herdr with `agents`.
fn unstarted(agents: &str) -> Setup {
    let s = Setup::new();
    s.profile(&format!("[bots.checks]\n{ON}"));
    s.script("bin/spawn", NO_AGENT);
    s.agents(agents);
    assert_eq!(s.tick().0, 1);
    s
}

const BLOCKED: &str = r#"{"name":"lane","agent_status":"blocked"}"#;

const DID_NOT: &str = "it did not start: no agent lane ran for 1s";

fn said(run: &Value) -> Value {
    json!([run["ok"], run["status"], run["result"]])
}

#[test]
fn a_run_with_no_agent_did_not_start_and_the_next_one_takes_its_place() {
    let s = unstarted("");
    s.ok(&["queue", "limit", "1"]);
    let late = "it has not started yet: no agent lane ran for 1s";
    assert_eq!(said(&s.row()["runs"][0]), json!([true, "claimed", late]));
    assert_eq!(s.tick().0, 0, "it is not due again");
    let row = s.row();
    assert_eq!(said(&row["runs"][0]), json!([false, "claimed", DID_NOT]));
    assert!(row["running"].is_null(), "{row}");

    s.days_pass(8);
    s.sql(NO_LEASE);
    s.script("bin/spawn", SPAWN);
    let ran = s.ok(&["queue", "run"]);
    let why = ran["started"][0]["why"].as_str().unwrap();
    assert!(why.contains("with 0 of 1 lanes working"), "{ran}");
    let runs = s.row()["runs"].take();
    assert_eq!(said(&runs[0]), json!([true, "claimed", "being built"]));
    assert_eq!(said(&runs[1]), json!([false, "cancelled", DID_NOT]));
}

#[test]
fn a_run_whose_agent_shows_a_dialog_may_still_start_and_keeps_its_place() {
    let s = unstarted(BLOCKED);
    s.ok(&["queue", "limit", "1"]);
    s.tick();
    s.days_pass(8);
    assert_eq!(s.tick().0, 0);
    let row = s.row();
    let why = "it has not started yet: its agent shows a prompt of its own";
    assert!(row["waits"].as_str().unwrap().contains(why), "{row}");
    assert!(row["running"].is_null(), "{row}");
    s.script("bin/spawn", SPAWN);
    s.start();
    assert_eq!(s.ok(&["queue", "run"])["started"], json!([]));
}

#[test]
fn a_run_whose_agent_comes_up_late_with_a_dialog_is_not_over() {
    let s = unstarted("");
    s.agents(BLOCKED);
    let failed = || s.ok(&["queue", "run"])["failed"].as_array().unwrap().len();
    assert_eq!((failed(), failed()), (1, 0), "the dialog is told once");
    let why = "it has not started yet: its agent shows a prompt of its own";
    assert_eq!(said(&s.row()["runs"][0]), json!([true, "claimed", why]));
    s.agents("");
    assert_eq!((failed(), failed()), (1, 0), "it was closed instead");
    assert_eq!(
        said(&s.row()["runs"][0]),
        json!([false, "claimed", DID_NOT])
    );
}

#[test]
fn a_run_whose_agent_is_never_ready_is_over_after_the_second_look() {
    let s = unstarted(r#"{"name":"lane","agent_status":"unknown"}"#);
    s.tick();
    let why = "it did not start: its agent took no prompt and did nothing for 1s";
    assert_eq!(said(&s.row()["runs"][0]), json!([false, "claimed", why]));

    let s = unstarted("");
    let wt = s.path("wt");
    std::fs::create_dir_all(wt.join(".herdr")).unwrap();
    let setup = r#"{"setup": ["npm ci"]}"#;
    std::fs::write(wt.join(".herdr/setup-worktree.json"), setup).unwrap();
    s.sql(&format!(
        "UPDATE lanes SET worktree_path = '{}'",
        wt.display()
    ));
    s.tick();
    let run = s.row()["runs"][0].take();
    assert_eq!(
        said(&run),
        json!([false, "claimed", DID_NOT]),
        "its workspace is gone"
    );
}

const IDLE: &str = r#"{"name":"lane","agent_status":"idle"}"#;

#[test]
fn a_run_whose_prompt_herdr_refuses_is_over_and_the_next_one_starts() {
    let s = unstarted(IDLE);
    s.tick();
    let run = s.row()["runs"][0].take();
    assert_eq!(said(&run)[0], json!(false), "{run}");
    let why = run["result"].as_str().unwrap();
    let says = "it did not start: herdr refused its prompt twice: ";
    assert!(why.starts_with(says), "{why}");
    s.days_pass(8);
    assert_eq!(s.tick().0, 1);
}

#[test]
fn a_prompt_herdr_refuses_once_is_no_failed_try() {
    let s = unstarted(IDLE);
    let list = format!(r#"{{"result":{{"agents":[{IDLE}],"panes":[]}}}}"#);
    let asked = s.path("asked");
    let beat = r#""$BIN" --db "$DB" work heartbeat 1 --agent lane --session w"#;
    s.script(
        "bin/herdr",
        &format!(
            "[ \"$2\" = list ] && echo '{list}' && exit
             [ \"$2\" = prompt ] || exit 1
             [ -e '{0}' ] || {{ touch '{0}'; exit 1; }}
             {beat}",
            asked.display()
        ),
    );
    let ran = s.ok(&["queue", "run"]);
    assert_eq!(ran["failed"], json!([]), "{ran}");
    let run = s.row()["runs"][0].take();
    assert_eq!(said(&run), json!([true, "claimed", "being built"]));
}

#[test]
fn a_run_that_took_no_prompt_is_over_with_its_lease_whatever_its_agent_does() {
    for status in ["blocked", "working"] {
        let s = unstarted(&format!(r#"{{"name":"lane","agent_status":"{status}"}}"#));
        s.days_pass(8);
        assert_eq!(s.tick().0, 0, "{status}");
        s.sql(NO_LEASE);
        let run = s.row()["runs"][0].take();
        assert_eq!(said(&run)[0], json!(false), "{status}: {run}");
        s.script("bin/spawn", SPAWN);
        assert_eq!(s.tick().0, 1, "{status}");
        let runs = s.row()["runs"].take();
        assert_eq!(said(&runs[0]), json!([true, "claimed", "being built"]));
        assert_eq!(runs[1]["status"], "cancelled", "{status}: {runs}");
    }
}

#[test]
fn a_run_whose_spawn_failed_makes_room_for_the_next_one() {
    let s = Setup::new();
    s.profile(&format!("[bots.checks]\n{ON}"));
    let fails = "echo 'spawn: no wifi' >&2; exit 1";
    s.script("bin/spawn", fails);
    s.tick();
    s.tick();
    s.days_pass(8);
    assert_eq!(s.tick().0, 1);
    let runs = s.row()["runs"].take();
    assert_eq!(runs.as_array().unwrap().len(), 1, "{runs}");

    let s = Setup::new();
    s.profile(&format!("[bots.checks]\n{ON}"));
    s.script("bin/spawn", &format!("{NO_AGENT}\n{fails}"));
    s.tick();
    let why = "it did not start: spawn: no wifi";
    assert_eq!(said(&s.row()["runs"][0]), json!([false, "claimed", why]));
}

#[test]
fn a_run_by_hand_starts_beside_one_with_no_agent_whose_lease_is_live() {
    let s = unstarted("");
    s.tick();
    s.ok(&["queue", "limit", "1"]);
    s.script("bin/spawn", SPAWN);
    let key = s.start();
    assert_eq!(s.ok(&["queue", "run"])["started"][0]["key"], json!(key));
    assert_eq!(s.row()["runs"][1]["status"], "claimed");
}

#[test]
fn a_run_whose_agent_was_only_slow_holds_the_next_one() {
    let s = unstarted("");
    s.tick();
    s.days_pass(8);
    let beat = [
        "work",
        "heartbeat",
        "1",
        "--agent",
        "lane",
        "--session",
        "w",
    ];
    s.ok(&beat);
    let run = s.row()["runs"][0].take();
    assert_eq!(
        (&run["ok"], &run["result"]),
        (&json!(true), &json!("being built"))
    );
    assert_eq!(s.tick().0, 0);
    let why = s.row()["waits"].to_string();
    assert!(why.contains("is not over: being built"), "{why}");
}

#[test]
fn of_two_machines_one_runs_the_bot() {
    let s = Setup::new();
    s.profile("");
    let (clone, theirs) = (s.path("clone"), s.path("theirs"));
    let theirs = theirs.to_str().unwrap();
    let origin = s.path("origin");
    common::git(&clone, &["clone", "-q", origin.to_str().unwrap(), theirs]);
    s.commit(&format!("[bots.checks]\n{ON}"));
    let file = "machine = 'laptop'\n[[remote]]\nmachine = 'server'\nssh = 'host'\n[repos]\n";
    let on = |machines: &str| {
        let text = format!("{file}'o/r' = {machines}\n");
        std::fs::write(s.path("laptop/machines.toml"), text).unwrap();
    };
    on("['laptop', 'server']");
    s.auto("server", "o/r", theirs);
    for _ in 0..2 {
        assert_eq!(s.tick().0, 0);
        assert_eq!(s.row()["waits"], "server runs it", "it has not fetched yet");
        let own = format!("['o/r'.checks]\n{ON}");
        std::fs::write(s.path("laptop/bots.toml"), own).unwrap();
    }
    s.script("bin/ssh", "echo 'no route' >&2; exit 255");
    std::fs::remove_dir_all(s.path("laptop/machines-last")).unwrap();
    assert_eq!(s.tick().0, 0);
    let why = s.row()["waits"].to_string();
    assert!(why.contains("whether server runs it is not known"), "{why}");
    on("['server']");
    assert_eq!(s.tick().0, 0);
    on("['laptop']");
    assert_eq!(s.tick().0, 1, "server may not run it");
    let ran = s.on("server", &["queue", "run"]);
    assert_eq!(ran["data"]["bots"]["queued"].as_array().unwrap().len(), 1);
}

const MACHINES: &str = "machine = 'laptop'\n[[remote]]\nmachine = 'server'\nssh = 'host'\n[repos]\n'o/r' = ['laptop', 'server']\n";

/// A merged lane with a question on it, in the ledger of `machine`.
fn merged(s: &Setup, machine: &str, repo: &str, key: &str) {
    let db = rusqlite::Connection::open(s.path(machine).join("ledger.db")).unwrap();
    let at = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hours')";
    let lane = format!(
        "INSERT INTO lanes (title, source, source_id, repo_slug, kind, pr_flow, pipeline_id, status,
           head_event_id, created_at, updated_at, claimed_at)
         VALUES ('a title', 'linear', ?1, ?2, 'code', 'pr', 'lean9', 'done', 0, {at}, {at}, {at})"
    );
    db.execute(&lane, [key, repo]).unwrap();
    let lane = db.last_insert_rowid();
    let now: String = db
        .query_row(&format!("SELECT {at}"), [], |r| r.get(0))
        .unwrap();
    let producer = json!({"kind": "harness", "version": "0.1.0+abc"});
    for (kind, payload) in [
        (
            "lane.claimed",
            json!({"changed": {"status": {"to": "claimed"}}}),
        ),
        (
            "check.finished",
            json!({"check": "diff", "outcome": "ran", "profile": "p1+added+refs/remotes/origin/DIARY-7-x", "unreliable": [format!("test of {repo}")], "producer": producer}),
        ),
        (
            "check.finished",
            json!({"check": "review", "complete": true, "producer": producer}),
        ),
        (
            "check.finished",
            json!({"check": "review", "complete": true, "carried_from": 1, "producer": producer}),
        ),
        (
            "attention.recorded",
            json!({"type": "asked", "by": "owner", "reason": "question.scope", "note": "what now?"}),
        ),
        (
            "lane.handed_off",
            json!({"handoff": {"ready": true}, "changed": {"pr_ref": {"to": format!("{repo}#1")}}}),
        ),
        (
            "pr.merged",
            json!({"pr": format!("{repo}#1"), "head_sha": "a", "merge_sha": "c", "merged_at": now}),
        ),
    ] {
        let sql = "INSERT INTO events (lane_id, kind, actor_session, payload_json, at) VALUES (?1, ?2, 's', ?3, ?4)";
        db.execute(sql, rusqlite::params![lane, kind, payload.to_string(), now])
            .unwrap();
    }
}

fn numbers(s: &Setup, machine: &str) -> Value {
    s.on(machine, &["bots", "numbers"])["data"].take()
}

/// The server's `bots list` as one with a bot on that reads every repo, or as one that has none.
fn server_has(s: &Setup, bot: Value) {
    let list = json!({"ok": true, "data": {"items": [bot]}, "meta": {}});
    let db = s.path("server/ledger.db");
    s.script(
        "server/chaperone",
        &format!(
            "echo \"$*\" >> \"$DB.asked\"\n[ \"$1 $2\" = 'bots list' ] && echo '{list}' && exit\n\
             exec '{BIN}' --db {db:?} \"$@\""
        ),
    );
}

const READS_ALL: &str = r#"{"id": "b", "reads_every_repo": true, "every_days": 2}"#;

#[test]
fn a_machine_with_a_bot_that_reads_every_repo_is_sent_no_text_of_a_repo_kept_from_it() {
    let s = Setup::new();
    merged(&s, "laptop", "o/r", "ABC-1");
    merged(&s, "laptop", "me/diary", "DIARY-7");
    let note = numbers(&s, "server")["note"].take();
    assert!(note.as_str().unwrap().contains("none ever sent"));
    std::fs::write(s.path("laptop/machines.toml"), MACHINES).unwrap();
    let send = || s.ok(&["bots", "send"])["server"].take();
    let off = "no bot that reads every repo is on there";
    assert_eq!(send(), off, "the real one, where none is on");
    for bot in [
        json!({"id": "checks", "every_days": 2}),
        json!({"id": "b", "reads_every_repo": true, "every_days": null}),
    ] {
        server_has(&s, bot);
        assert_eq!(send(), off);
    }
    let asked = std::fs::read_to_string(s.path("laptop/ledger.db.asked")).unwrap();
    assert!(!asked.contains("take"), "{asked}");

    server_has(&s, serde_json::from_str(READS_ALL).unwrap());
    s.ok(&["queue", "run"]);
    let file = s.path("server/machines-last/laptop-numbers.json");
    for _ in 0..200 {
        if s.path("laptop/machines-last/server-sent.json").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(
        send(),
        Value::Null,
        "the timer's did, and not again for hours"
    );

    let mut all = numbers(&s, "server");
    assert_eq!(all["note"], Value::Null);
    let laptop = all["machines"][1].take();
    assert_eq!(laptop["machine"], "laptop");
    assert!(laptop["age_secs"].as_u64().unwrap() < 60);
    let lanes = laptop["lanes"].as_array().unwrap();
    let of = |key: &Value| lanes.iter().find(|l| l["key"] == *key).unwrap();
    let ours = of(&json!("ABC-1"));
    assert_eq!(ours["repo"], "o/r");
    let hidden = of(&Value::Null);
    for lane in [ours, hidden] {
        let judged = json!([{"from": lane["claimed_at"], "version": "0.1.0+abc", "profile": "p1", "reviews": 1}]);
        assert_eq!(lane["claimed_to_ready_min"], 0.0);
        assert_eq!(lane["review_rounds"], 1);
        assert_eq!(
            (&lane["ready_to_merged_min"], &lane["judged_by"]),
            (&json!(0.0), &judged)
        );
        assert_eq!(lane["pipeline_id"], "lean9");
    }
    assert_eq!(laptop["questions"].as_array().unwrap().len(), 2);
    assert_eq!(
        laptop["reverts_unknown"], "the scan of a repo failed there",
        "gh fails here"
    );

    let kept = std::fs::read_to_string(file).unwrap();
    assert_eq!(kept.matches("what now?").count(), 1);
    assert_eq!(kept.matches("a title").count(), 1);
    for text in ["diary", "DIARY"] {
        assert!(!kept.contains(text), "{text} reached the server");
    }
    let kept: Value = serde_json::from_str(&kept).unwrap();
    let names = json!({"o/r": {"keys": ["ABC"], "authors": [], "people": []}});
    assert_eq!(kept["numbers"]["names"], names);
}

#[test]
fn the_names_sent_are_who_committed_there_and_say_when_they_could_not_be_read() {
    let s = Setup::new();
    let d = s.dir.path();
    let by = "--author=Ada Byron <7+adab@users.noreply.github.com>";
    common::git(d, &["commit", "-q", "--allow-empty", "-m", "x", by]);
    let names = |s: &Setup| {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(s.path("laptop/ledger.db"))
            .args(["bots", "numbers"])
            .env("CHAPERONE_LOCAL", "1")
            .output()
            .unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["data"]["names"]["o/r"]["people"].clone()
    };
    let ada = json!(["7+adab@users.noreply.github.com", "Ada Byron", "adab"]);
    assert_eq!(names(&s), ada);
    s.sql("DELETE FROM queue_repos");
    merged(&s, "laptop", "o/r", "ABC-1");
    assert_eq!(names(&s), Value::Null, "no checkout is known");
    s.auto("laptop", "o/r", d.to_str().unwrap());
    assert_eq!(names(&s), ada);
    std::fs::remove_dir_all(d.join(".git")).unwrap();
    assert_eq!(names(&s), Value::Null);
}

#[test]
fn the_machine_that_connects_out_asks_for_the_numbers_and_names_one_it_could_not_read() {
    let s = Setup::new();
    std::fs::write(s.path("laptop/machines.toml"), MACHINES).unwrap();
    merged(&s, "server", "o/r", "ABC-1");
    let all = numbers(&s, "laptop");
    assert_eq!(all["machines"][1]["machine"], "server");
    assert_eq!(all["machines"][1]["lanes"][0]["key"], "ABC-1");
    assert_eq!(all["machines"][1]["names"], Value::Null);
    assert_eq!(all["not_read"], json!([]));

    let old = r#"{"ok": false, "error": {"code": "usage", "message": "no such command"}}"#;
    s.script("server/chaperone", &format!("echo '{old}' >&2; exit 2"));
    let all = numbers(&s, "laptop");
    assert_eq!(
        all["machines"][1]["lanes"][0]["key"], "ABC-1",
        "as last read"
    );
    let why = all["not_read"][0]["why"].as_str().unwrap();
    assert!(why.contains("update chaperone there"), "{why}");

    s.script("bin/ssh", "echo 'no route' >&2; exit 255");
    std::fs::write(s.path("laptop/machines-last/server-numbers.json"), "{").unwrap();
    let all = numbers(&s, "laptop");
    assert_eq!(all["machines"].as_array().unwrap().len(), 1);
    let why = all["not_read"].to_string();
    assert!(
        why.contains("no route") && why.contains("cannot be read"),
        "{why}"
    );
}

#[test]
fn only_another_machines_timer_sends_numbers() {
    let s = Setup::new();
    let why = s.refused(&["bots", "take"]);
    assert!(why.contains("only another machine's timer"), "{why}");
}

#[test]
fn a_lane_that_began_before_the_days_keeps_all_its_reviews() {
    let s = Setup::new();
    merged(&s, "laptop", "o/r", "ABC-1");
    s.sql(
        "UPDATE events SET at = '2026-01-02T00:00:00.000Z' WHERE kind = 'check.finished';
         UPDATE lanes SET claimed_at = '2026-01-01T00:00:00.000Z'",
    );
    let lane = numbers(&s, "laptop")["machines"][0]["lanes"][0].take();
    assert_eq!(lane["review_rounds"], 1);
    assert_eq!(lane["judged_by"][0]["from"], "2026-01-02T00:00:00.000Z");
}

#[test]
fn a_revert_is_in_the_numbers_once_scanned_for_and_not_known_before() {
    let s = Setup::new();
    merged(&s, "laptop", "o/r", "ABC-1");
    let here = |args: &[&str]| {
        let args = [&["bots", "numbers"], args].concat();
        s.ok(&args)["machines"][0].take()
    };
    let before = here(&[]);
    assert_eq!(before["lanes"][0]["escapes"], json!([]));
    assert!(before["reverts_unknown"].is_string());
    let commit = json!(["b".repeat(40), "Revert \"t\"\n\nReverts o/r#1"]);
    let gh = format!("printf '%s\\n' '{commit}'");
    s.script("bin/gh", &gh);
    let after = here(&["--scan-reverts"]);
    assert_eq!(after["reverts_unknown"], Value::Null);
    assert_eq!(after["lanes"][0]["escapes"][0]["revert"], true);

    let s = Setup::new();
    merged(&s, "laptop", "a/gone", "GONE-1");
    merged(&s, "laptop", "o/r", "ABC-1");
    s.script(
        "bin/gh",
        &format!("case \"$*\" in *a/gone*) exit 1;; esac; {gh}"),
    );
    let after = s.ok(&["bots", "numbers", "--scan-reverts"])["machines"][0].take();
    let why = after["reverts_unknown"].as_str().unwrap();
    assert!(why.contains("a/gone") && !why.contains("o/r"), "{why}");
    let lanes = after["lanes"].as_array().unwrap();
    let ours = lanes.iter().find(|l| l["repo"] == "o/r").unwrap();
    assert_eq!(
        ours["escapes"][0]["revert"], true,
        "after the one that failed"
    );
}

#[test]
fn a_question_of_a_repo_is_in_the_numbers_with_its_answer() {
    let s = Setup::new();
    merged(&s, "laptop", "me/diary", "DIARY-7");
    let db = rusqlite::Connection::open(s.path("laptop/ledger.db")).unwrap();
    let now = s.ledger().now().unwrap();
    let add = |payload: Value| {
        let sql = "INSERT INTO events (kind, actor_agent, payload_json, at)
            VALUES ('attention.recorded', 'orch-o-r', ?1, ?2)";
        db.execute(sql, [&payload.to_string(), &now]).unwrap();
        db.last_insert_rowid()
    };
    let asked = json!({"type": "asked", "by": "owner", "repo": "o/r", "note": "merge it?"});
    let id = add(asked);
    add(json!({"type": "answered", "by": "owner", "repo": "o/r", "answers": id}));
    let all = numbers(&s, "laptop");
    let questions = all["machines"][0]["questions"].as_array().unwrap();
    assert_eq!(questions.len(), 2, "beside the one of a lane");
    let of_repo = questions.iter().find(|q| q["repo"] == "o/r").unwrap();
    assert_eq!(of_repo["work_id"], Value::Null);
    assert_eq!(
        (&of_repo["question"], &of_repo["answered_at"]),
        (&json!("merge it?"), &json!(now))
    );
}

#[test]
fn the_next_run_reads_what_a_stopped_one_without_a_pr_found() {
    let s = Setup::new();
    let run = s.ok(&["bots", "run", "changes", "--repo", "o/r"]);
    s.ok(&["queue", "run"]);
    let file = s.path("done.json");
    let found = json!({"status": "active", "summary": "too few to tell, look again on 4 January"});
    std::fs::write(&file, found.to_string()).unwrap();
    let who = ["--agent", "lane", "--session", "w"];
    s.ok(&[&["work", "handoff", "1", file.to_str().unwrap()], &who[..]].concat());
    s.ok(&[&["work", "cancel", "1"], &who[..]].concat());
    let runs = numbers(&s, "laptop")["machines"][0]["runs"].take();
    let one = (&runs[0]["key"], &runs[0]["status"], &runs[0]["said"]);
    assert_eq!(one, (&run["key"], &json!("cancelled"), &found["summary"]));
}

#[test]
fn a_run_proposes_one_issue_and_none_that_names_a_private_repo() {
    let s = Setup::new();
    merged(&s, "laptop", "acme/secret-app", "SEC-12");
    let why = numbers(&s, "laptop")["cannot_post"].take();
    assert!(why.as_str().unwrap().contains("acme/secret-app"), "{why}");
    let d = s.dir.path().display().to_string();
    s.auto("laptop", "acme/secret-app", &d);
    assert_eq!(numbers(&s, "laptop")["cannot_post"], Value::Null);
    s.ok(&["bots", "run", "changes", "--repo", "o/r"]);
    s.ok(&["queue", "run"]);
    s.script(
        "bin/gh",
        &format!(
            "case $2 in list) cat '{d}/issues' 2>/dev/null || echo '[]';;
             create) echo \"$*\" >> '{d}/created'; echo https://github.com/o/r/issues/9;; esac"
        ),
    );
    let text = s.path("text.md");
    let propose_as = |who: &str, work: &str, title: &str| {
        let db = s.path("laptop/ledger.db");
        let mut cmd = Command::new(BIN);
        cmd.arg("--db")
            .arg(&db)
            .args(["bots", "propose", "--title", title, "--file"]);
        cmd.arg(&text)
            .env("PATH", common::bare_path(&s.path("bin")));
        cmd.env("CHAPERONE_WORK", work)
            .env("DAISY_AGENT", who)
            .env("DAISY_SESSION", "w");
        let out = cmd.output().unwrap();
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
    };
    let propose = |work: &str, title: &str| propose_as("lane", work, title);
    std::fs::write(&text, "It got slower, as SEC-12 shows").unwrap();
    let run = s.ledger().bot_runs().unwrap().remove(0);
    let work = s.ok(&["work", "list"])["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["source"] == "bot")
        .unwrap()["id"]
        .to_string();
    assert!(propose(&work, "t").contains("sec-12"));
    std::fs::write(&text, "It got slower").unwrap();
    assert!(propose(&work, "in secret-app").contains("secret-app"));
    assert!(propose_as("other", "1", "t").contains("only the session of a run"));
    assert!(!s.path("created").exists(), "nothing was posted");

    assert!(propose(&work, "t").contains("issues/9"));
    let created = std::fs::read_to_string(s.path("created")).unwrap();
    assert!(
        created.contains("-R o/r --title t") && created.contains(&run.key),
        "{created}"
    );
    let listed = json!([{"url": "https://github.com/o/r/issues/9", "body": created}]);
    std::fs::write(s.path("issues"), listed.to_string()).unwrap();
    assert!(propose(&work, "t again").contains("\"created\": false"));
    assert_eq!(std::fs::read_to_string(s.path("created")).unwrap(), created);
}

/// Its asker closed both (#884), and the owner answered one of them after that.
#[test]
fn a_question_its_asker_closed_is_not_in_the_numbers_as_unanswered() {
    let s = Setup::new();
    merged(&s, "laptop", "me/diary", "DIARY-7");
    let db = rusqlite::Connection::open(s.path("laptop/ledger.db")).unwrap();
    let now = s.ledger().now().unwrap();
    let add = |key: Option<String>, payload: Value| {
        let sql = "INSERT INTO events (kind, actor_agent, idempotency_key, payload_json, at)
            VALUES ('attention.recorded', 'orch-o-r', ?1, ?2, ?3)";
        db.execute(sql, (key, payload.to_string(), &now)).unwrap();
        db.last_insert_rowid()
    };
    let asked_and_closed = |note: &str| {
        let asked = json!({"type": "asked", "by": "owner", "repo": "o/r", "note": note});
        let id = add(None, asked);
        let closed = json!({"type": "closed", "by": "orchestrator", "repo": "o/r", "answers": id, "note": "CI ran"});
        add(Some(format!("attention:closed:{id}")), closed);
        id
    };
    asked_and_closed("run CI again?");
    let id = asked_and_closed("merge it?");
    let answered = json!({"type": "answered", "by": "owner", "repo": "o/r", "answers": id});
    add(None, answered);
    let all = numbers(&s, "laptop");
    let questions = all["machines"][0]["questions"].as_array().unwrap();
    let of_repo = questions.iter().filter(|q| q["repo"] == "o/r");
    let of_repo: Vec<_> = of_repo
        .map(|q| (&q["question"], &q["answered_at"]))
        .collect();
    assert_eq!(of_repo, [(&json!("merge it?"), &json!(now))]);
}
