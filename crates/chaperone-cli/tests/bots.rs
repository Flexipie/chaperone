//! The owner's bots (#734) through the binary: a fake bots command on each of two machines, and a
//! fake `ssh` that runs what it is given against the server's own ledger.

mod common;

use std::path::PathBuf;
use std::process::{Command, Output};

use chaperone_core::ledger::{Actor, EventKind, Ledger, Mutation};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

struct Setup {
    dir: tempfile::TempDir,
}

fn bot(id: &str, runs: Value) -> Value {
    json!({ "id": id, "paused": false, "stopped": false, "runs": runs })
}

fn ran(at: &str, opened: Option<&str>) -> Value {
    json!({ "at": at, "ok": true, "result": "done", "opened": opened })
}

impl Setup {
    fn new() -> Setup {
        let s = Setup {
            dir: tempfile::tempdir().unwrap(),
        };
        let d = s.dir.path().display().to_string();
        s.script("gh", "exit 1");
        s.script(
            "ssh",
            &format!(
                "[ -e {d}/down ] && {{ echo 'no route' >&2; exit 255; }}
                 while [ \"$1\" != -- ]; do shift; done\nshift 2
                 PATH={d}/server:$PATH; exec sh -c \"$*\""
            ),
        );
        for machine in ["laptop", "server"] {
            std::fs::create_dir(s.path(machine)).unwrap();
            assert!(s.run(machine, &["migrate"]).status.success());
        }
        let real = format!("exec '{BIN}' --db {d}/server/ledger.db \"$@\"");
        s.script("server/chaperone", &real);
        s
    }

    fn two_machines(self) -> Setup {
        let both = "machine = 'laptop'\n[[remote]]\nmachine = 'server'\nssh = 'host'\n";
        std::fs::write(self.path("laptop/machines.toml"), both).unwrap();
        self
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }

    fn script(&self, name: &str, body: &str) {
        common::program(self.path(name), body);
    }

    /// `bots.toml` names a relative path, and the command logs what it is called with.
    fn command(&self, machine: &str, body: &str) {
        let set = "command = ['./bots', '--mine']\n";
        std::fs::write(self.path(&format!("{machine}/bots.toml")), set).unwrap();
        let body = format!("echo \"$*\" >> calls\n{body}");
        self.script(&format!("{machine}/bots"), &body);
    }

    fn bots(&self, machine: &str, bots: Value) {
        let file = self.path(&format!("{machine}/bots.json"));
        std::fs::write(file, json!({ "bots": bots }).to_string()).unwrap();
        self.command(machine, "[ \"$2\" != list ] || cat bots.json");
    }

    fn calls(&self, machine: &str) -> Vec<String> {
        let calls = std::fs::read_to_string(self.path(&format!("{machine}/calls")));
        let calls = calls.unwrap_or_default();
        let acts = calls.lines().filter(|c| *c != "--mine list");
        acts.map(String::from).collect()
    }

    fn run(&self, machine: &str, args: &[&str]) -> Output {
        let path = std::env::var("PATH").unwrap();
        let mut cmd = Command::new(BIN);
        cmd.arg("--db")
            .arg(self.path(machine).join("ledger.db"))
            .args(args)
            .env("PATH", format!("{}:{path}", self.dir.path().display()))
            .env_remove("DAISY_CLI_READONLY")
            .env_remove("CHAPERONE_LOCAL");
        cmd.output().unwrap()
    }

    fn list(&self) -> (Vec<Value>, Value) {
        let out = self.run("laptop", &["bots", "list", "--live"]);
        assert!(out.status.success(), "{out:?}");
        let mut v: Value = serde_json::from_slice(&out.stdout).unwrap();
        let rows = v["data"]["items"].as_array().unwrap().clone();
        (rows, v["meta"]["source_freshness"].take())
    }

    fn refused(&self, args: &[&str]) -> (String, String) {
        let out = self.run("laptop", args);
        assert!(!out.status.success(), "{out:?}");
        let v: Value = serde_json::from_slice(&out.stderr).unwrap();
        let text = |k: &str| v["error"][k].as_str().unwrap().to_string();
        (text("code"), text("message"))
    }

    fn ok(&self, args: &[&str]) {
        let out = self.run("laptop", args);
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
}

#[test]
fn without_the_setting_there_is_nothing_and_a_bad_one_is_an_error() {
    let s = Setup::new();
    let (rows, fresh) = s.list();
    assert_eq!((rows, fresh), (vec![], json!({ "machines": {} })));
    let (_, why) = s.refused(&["bots", "run", "sweep"]);
    assert!(why.contains("no bots.toml"), "{why}");
    let refused = |text: &[u8]| {
        std::fs::write(s.path("laptop/bots.toml"), text).unwrap();
        let (code, why) = s.refused(&["bots", "list"]);
        assert!(
            code == "invalid_input" && why.contains("bots.toml"),
            "{why}"
        );
    };
    refused(b"command = []");
    refused(b"command = 'bots --json'");
    refused(b"command = ['bots']\nother = 1");
    refused(b"\xff");
}

#[test]
fn a_command_that_fails_is_never_no_bots() {
    let s = Setup::new();
    let fails = |body: &str, with: &str| {
        s.command("laptop", body);
        let (code, why) = s.refused(&["bots", "list"]);
        assert_eq!(code, "runtime_unavailable");
        assert!(why.contains(with), "{why}");
    };
    fails(
        "echo first >&2; echo 'db is locked' >&2; exit 3",
        "db is locked",
    );
    fails("echo no json", "docs/bots.md");
    fails("echo '{}'", "missing field `bots`");
    fails("head -c 2000000 /dev/zero", "past 1048576 bytes");
    let lists = |bots: Value, with: &str| {
        s.bots("laptop", bots);
        let (_, why) = s.refused(&["bots", "list"]);
        assert!(why.contains(with), "{why}");
    };
    lists(
        json!([{ "id": "a", "paused": false, "stopped": false }]),
        "missing field `runs`",
    );
    lists(json!([bot("a", json!([])), bot("a", json!([]))]), "twice");
    for id in ["", "--all", "a b", "a\n"] {
        lists(json!([bot(id, json!([]))]), "is no id");
    }
}

#[test]
fn a_command_that_hangs_is_stopped() {
    let s = Setup::new();
    s.command("laptop", "sleep 60");
    let (_, why) = s.refused(&["bots", "list"]);
    assert!(why.contains("not done in 10s"), "{why}");
}

#[test]
fn each_machine_shows_its_own_and_one_that_fails_is_named() {
    let s = Setup::new().two_machines();
    let mut full = bot("sweep", json!([ran("2026-12-26T03:00:00Z", None)]));
    full["running"] = json!({ "since": "2026-12-27T03:00:00Z", "on": "o/r#1" });
    full["tokens_today"] = json!(5);
    s.bots("laptop", json!([full]));
    s.bots("server", json!([bot("sweep", json!([]))]));
    let (rows, fresh) = s.list();
    let on: Vec<_> = rows.iter().map(|r| (&r["id"], &r["machine"])).collect();
    let sweep = json!("sweep");
    assert_eq!(on, [(&sweep, &json!("laptop")), (&sweep, &json!("server"))]);
    assert_eq!(rows[0]["running"]["on"], "o/r#1");
    assert_eq!(
        rows[1],
        json!({ "id": "sweep", "title": null, "running": null, "paused": false, "stopped": false,
            "next_run_at": null, "tokens_today": null, "token_limit": null, "runs": [],
            "machine": "server", "age_secs": null })
    );
    assert_eq!(fresh["machines"]["server"]["status"], "fresh");

    std::fs::write(s.path("down"), "").unwrap();
    let (rows, fresh) = s.list();
    assert!(rows[0]["age_secs"].is_null() && rows[1]["age_secs"].is_u64());
    let why = fresh["machines"]["server"]["error"].as_str().unwrap();
    assert!(why.contains("no route"), "{why}");
    std::fs::remove_file(s.path("down")).unwrap();

    s.command("laptop", "echo broken >&2; exit 1");
    let (rows, fresh) = s.list();
    assert_eq!((rows.len(), &rows[0]["machine"]), (1, &json!("server")));
    let why = fresh["machines"]["laptop"]["error"].as_str().unwrap();
    assert!(why.contains("broken"), "{why}");
    s.command("server", "echo there too >&2; exit 1");
    let why = s.list().1["machines"]["server"]["error"].to_string();
    assert!(why.contains("there too"), "{why}");
}

#[test]
fn texts_and_lists_are_kept_to_their_limits() {
    let s = Setup::new();
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let mut runs: Vec<Value> = (10..21)
        .map(|day| ran(&format!("2026-12-{day}T03:00:00Z"), None))
        .collect();
    runs[10]["result"] = json!(format!("a\u{1b}[31m\n b {token}"));
    runs[10]["said"] = json!("é".repeat(501));
    let many = |n: usize| -> Vec<Value> {
        let bots = (0..n).map(|i| bot(&format!("b{i}"), json!(runs)));
        bots.collect()
    };
    s.bots("laptop", json!(many(50)));
    let (rows, _) = s.list();
    assert_eq!(rows.len(), 50);
    let shown = rows[0]["runs"].as_array().unwrap();
    assert_eq!(shown.len(), 10);
    assert_eq!(shown[0]["at"], "2026-12-20T03:00:00Z");
    assert_eq!(shown[9]["at"], "2026-12-11T03:00:00Z");
    let result = shown[0]["result"].as_str().unwrap();
    assert!(result.starts_with("a [31m b [redacted:"), "{result}");
    let said = shown[0]["said"].as_str().unwrap();
    assert_eq!((said.chars().count(), said.ends_with("é…")), (500, true));
    s.bots("laptop", json!(many(51)));
    let (_, why) = s.refused(&["bots", "list"]);
    assert!(why.contains("51 bots"), "{why}");
}

#[test]
fn what_a_run_opened_says_what_became_of_it() {
    let s = Setup::new().two_machines();
    for var in ["laptop", "server"] {
        let key = format!("o/{var}#1");
        let create = ["work", "create", "--title=t", "--source=github"];
        let ids = ["--source-id", &key, "--repo", key.trim_end_matches("#1")];
        let who = ["--agent=lane", "--session=lane"];
        for args in [
            &[&create[..], &ids, &who].concat()[..],
            &[&["work", "claim", "1"][..], &who].concat(),
        ] {
            assert!(s.run(var, args).status.success());
        }
    }
    s.ok(&["queue", "add", "o/r#1"]);
    let keyless = [
        "work",
        "create",
        "--title=t",
        "--agent=lane",
        "--session=lane",
    ];
    assert!(s.run("server", &keyless).status.success());
    let db = s.path("laptop/ledger.db");
    let sql = "UPDATE lanes SET pr_ref = 'o/laptop#9' WHERE id = 1";
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(sql, []).unwrap();
    let merged = json!({ "pr": "o/laptop#9", "merge_sha": "abc1234", "head_sha": "abc1235",
        "merged_at": "2026-12-27T00:00:00.000Z" });
    let merged = Mutation::Event {
        kind: EventKind::PrMerged,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(merged).unwrap(),
    };
    let who = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let ledger = Ledger::open(&db).unwrap();
    let at = ledger.now().unwrap();
    ledger.apply(&who, None, &at, merged).unwrap();
    let opened = [
        "O/R#1",
        "o/server#1",
        "o/laptop#1",
        "o/laptop#9",
        "o/r#2",
        "o/r#3",
        "o/r#4",
        "o/r#5",
        "o/r#6",
        "T-1",
    ];
    let runs: Vec<Value> = (opened.iter().enumerate())
        .map(|(i, key)| ran(&format!("2026-12-{}T03:00:00Z", 30 - i), Some(key)))
        .collect();
    let blank = ran("2026-12-30T03:00:00Z", Some(" "));
    s.bots(
        "laptop",
        json!([bot("sweep", json!(runs)), bot("idle", json!([blank]))]),
    );
    let became = || {
        let (rows, fresh) = s.list();
        assert!(rows[1]["runs"][0]["became"].is_null(), "{rows:?}");
        let runs = rows[0]["runs"].as_array().unwrap().clone();
        let became: Vec<Value> = runs.into_iter().map(|mut r| r["became"].take()).collect();
        (became, fresh["github"].clone())
    };
    let known = ["queued", "being built", "merged", "merged"];
    let (is, github) = became();
    assert_eq!(is[..4], known.map(Value::from));
    assert!(is[4..].iter().all(Value::is_null), "{is:?}");
    assert_eq!(github["status"], "error");

    let states = [
        json!({ "pr": "MERGED" }),
        json!({ "pr": "CLOSED" }),
        json!({ "issue": "OPEN", "stateReason": null }),
        json!({ "issue": "CLOSED", "stateReason": "NOT_PLANNED" }),
        json!({ "issue": "CLOSED", "stateReason": "COMPLETED" }),
    ];
    let data: serde_json::Map<String, Value> = (states.iter().enumerate())
        .map(|(i, is)| (format!("p{i}"), json!({ "issueOrPullRequest": is })))
        .collect();
    s.script("gh", &format!("echo '{}'", json!({ "data": data })));
    let (is, github) = became();
    let asked = [
        "merged",
        "closed without a change",
        "open",
        "closed without a change",
        "closed as completed",
    ];
    assert_eq!(is[4..9], asked.map(Value::from));
    assert!(is[9].is_null());
    assert_eq!(github["status"], "fresh");
}

#[test]
fn an_act_reaches_the_bots_own_machine_alone() {
    let s = Setup::new().two_machines();
    s.bots(
        "laptop",
        json!([bot("sweep", json!([])), bot("mine", json!([]))]),
    );
    s.bots("server", json!([bot("sweep", json!([]))]));
    for act in ["run", "pause", "resume"] {
        let out = s.run("laptop", &["bots", "--machine=server", act, "sweep"]);
        let done: Value = serde_json::from_slice(&out.stdout).unwrap();
        let is = json!({ "id": "sweep", "act": act, "machine": "server" });
        assert_eq!(done["data"], is);
    }
    assert_eq!(
        s.calls("server"),
        [
            "--mine run sweep",
            "--mine pause sweep",
            "--mine resume sweep"
        ]
    );
    assert!(s.calls("laptop").is_empty());
    s.ok(&["bots", "run", "mine"]);
    assert_eq!(s.calls("laptop"), ["--mine run mine"]);

    for args in [
        &["bots", "run", "gone"][..],
        &["bots", "--machine=server", "run", "mine"],
    ] {
        assert_eq!(s.refused(args).0, "not_found");
    }
    assert_eq!((s.calls("laptop").len(), s.calls("server").len()), (1, 3));
    s.command(
        "laptop",
        "[ \"$2\" = list ] && exec cat bots.json; echo 'over its limit' >&2; exit 1",
    );
    let (_, why) = s.refused(&["bots", "run", "mine"]);
    assert!(why.contains("over its limit"), "{why}");
}

#[test]
fn a_bot_never_passes_for_who_started_it() {
    let s = Setup::new().two_machines();
    s.bots("server", json!([bot("sweep", json!([]))]));
    s.command(
        "server",
        "[ \"$2\" = list ] && exec cat bots.json; env > env",
    );
    let path = std::env::var("PATH").unwrap();
    let out = Command::new(BIN)
        .arg("--db")
        .arg(s.path("laptop/ledger.db"))
        .args(["bots", "--machine=server", "run", "sweep"])
        .env("PATH", format!("{}:{path}", s.dir.path().display()))
        .envs([("DAISY_AGENT", "ana"), ("DAISY_SESSION", "s")])
        .envs([("CLAUDE_CODE_SESSION_ID", "chat"), ("CLAUDECODE", "1")])
        .envs([("CHAPERONE_FROM", "ui"), ("CODEX_HOME", "kept")])
        .envs([("CHAPERONE_SLOT", "1"), ("CHAPERONE_SLOT_DIR", "kept")])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let env = std::fs::read_to_string(s.path("server/env")).unwrap();
    let gone = [
        "CHAPERONE_LOCAL=",
        "CHAPERONE_FROM=",
        "CHAPERONE_SLOT=",
        "DAISY_AGENT=",
        "DAISY_SESSION=",
        "CLAUDECODE=",
        "CLAUDE_CODE_SESSION_ID=",
    ];
    let left = |l: &&str| gone.iter().any(|name| l.starts_with(name));
    assert_eq!(env.lines().find(left), None);
    assert!(env.contains("CODEX_HOME=kept") && env.contains("CHAPERONE_SLOT_DIR=kept"));
}

/// What `run` starts goes on after the command returned.
#[test]
fn a_bot_that_was_started_is_left_running() {
    let s = Setup::new();
    s.bots("laptop", json!([bot("sweep", json!([]))]));
    s.command(
        "laptop",
        "[ \"$2\" = list ] && exec cat bots.json; (sleep 1; echo x > ran) >/dev/null 2>&1 &",
    );
    s.ok(&["bots", "run", "sweep"]);
    assert!(!s.path("laptop/ran").exists());
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !s.path("laptop/ran").exists() {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
