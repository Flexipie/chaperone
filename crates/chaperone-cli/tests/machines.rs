//! Two machines (#492) through the binary: a fake `ssh` first on `PATH` runs
//! the command it is given in a shell, against the server's own ledger. `--live`
//! wherever a test needs the reading of that moment.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chaperone_core::ledger::{Actor, EventKind, Ledger, Mutation};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");
const BOTH: &str = "machine = 'laptop'\n[[remote]]\nmachine = 'server'\nssh = 'host'\n";
const ASK: [&str; 6] = [
    "ask",
    "--work=1",
    "--to=owner",
    "--reason=question.scope",
    "--recommend=x",
    "--blocks=all",
];

struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    /// A ledger each on laptop and server, with a claimed lane o/<machine>#1.
    fn new(config: &str) -> Setup {
        let s = Setup {
            dir: tempfile::tempdir().unwrap(),
        };
        let d = s.dir.path().display().to_string();
        s.script("herdr", "exit 1");
        s.script("gh", "exit 1");
        let ssh = format!(
            "echo \"$*\" >> {d}/calls\n[ -e {d}/down ] && {{ echo 'no route' >&2; exit 255; }}
             while [ -e {d}/hang ]; do sleep 0.1; done
             while [ \"$1\" != -- ]; do shift; done\nshift 2\n
             PATH={d}/server:$PATH; [ -e {d}/cut ] || exec sh -c \"$*\"
             sh -c \"$*\" > /dev/null; echo 'connection reset' >&2; exit 255"
        );
        s.script("ssh", &ssh);
        for machine in ["laptop", "server"] {
            std::fs::create_dir(s.path(machine)).unwrap();
            s.on(machine, &["migrate"]);
            let key = format!("o/{machine}#1");
            let create = ["work", "create", "--title=t", "--source=github"];
            let ids = ["--source-id", &key, "--repo", key.trim_end_matches("#1")];
            s.on(machine, &[create, ids].concat());
            s.on(machine, &["work", "claim", "1"]);
        }
        let real = format!("exec '{BIN}' --db {d}/server/ledger.db \"$@\"");
        s.script("server/chaperone", &real);
        s.config("laptop", config);
        s
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }

    fn script(&self, name: &str, body: &str) {
        let path = self.path(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    }

    fn config(&self, machine: &str, text: &str) {
        std::fs::write(self.path(machine).join("machines.toml"), text).unwrap();
    }

    fn down(&self, down: bool) {
        if down {
            std::fs::write(self.path("down"), "").unwrap();
        } else {
            std::fs::remove_file(self.path("down")).unwrap();
        }
    }

    fn calls(&self) -> usize {
        let calls = std::fs::read_to_string(self.path("calls")).unwrap_or_default();
        calls.lines().count()
    }

    fn run(&self, machine: &str, agent: &str, args: &[&str]) -> Output {
        let db: &Path = &self.path(machine).join("ledger.db");
        let path = std::env::var("PATH").unwrap();
        Command::new(BIN)
            .arg("--db")
            .arg(db)
            .args(args)
            .env("PATH", format!("{}:{path}", self.dir.path().display()))
            .envs([("DAISY_AGENT", agent), ("DAISY_SESSION", agent)])
            .env_remove("DAISY_CLI_READONLY")
            .env_remove("CHAPERONE_LOCAL")
            .output()
            .unwrap()
    }

    fn on(&self, machine: &str, args: &[&str]) -> Value {
        let out = self.run(machine, "lane", args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    }

    /// `args` on the laptop as the owner, refused: exit code, error code and
    /// message.
    fn refused(&self, args: &[&str]) -> (i32, String, String) {
        let out = self.run("laptop", "owner", args);
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        let text = |k: &str| err["error"][k].as_str().unwrap().to_string();
        (out.status.code().unwrap(), text("code"), text("message"))
    }

    fn verdict(&self, machine: &str, head: &str) {
        let verdict = json!({"check": "merge_verdict", "outcome": "ran", "head_sha": head,
            "decision": "yes", "producer": {"kind": "harness"}});
        let yes = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(1),
            spec_id: None,
            payload: serde_json::from_value(verdict).unwrap(),
        };
        let who = Actor {
            agent: Some("verdict".into()),
            session: Some("verdict".into()),
        };
        let ledger = Ledger::open(&self.path(machine).join("ledger.db")).unwrap();
        let at = ledger.now().unwrap();
        ledger.apply(&who, None, &at, yes).unwrap();
    }

    fn inbox(&self) -> String {
        let out = self.run("laptop", "owner", &["inbox", "--live"]);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn ask(&self, machine: &str, question: &str) -> i64 {
        let asked = self.on(machine, &[&ASK[..], &[question]].concat());
        asked["data"]["event_id"].as_i64().unwrap()
    }
}

/// Both ledgers give the question the same id. The text reaches the server's
/// shell as one word, and a second answer is the server's own refusal.
#[test]
fn an_answer_goes_to_the_ledger_that_asked() {
    let s = Setup::new(BOTH);
    let id = s.ask("laptop", "Here?");
    assert_eq!(s.ask("server", "There?"), id);
    assert_eq!(
        s.inbox(),
        format!(
            "question {id}  o/laptop#1  Here?  recommended: x  blocks: all\n\
             question server:{id}  o/server#1  There?  recommended: x  blocks: all\n"
        )
    );
    let (there, text) = (format!("server:{id}"), "it's $HOME; `id` \"ok\"");
    let out = s.run("laptop", "owner", &["answer", &there, text]);
    assert!(out.status.success(), "{out:?}");
    let on_server = s.on("server", &["inbox", "--json"])["data"]["items"][0].take();
    assert_eq!(on_server["answer"]["text"], text);
    assert_eq!(on_server["answer"]["by"], "owner");
    assert!(s.inbox().starts_with(&format!("question {id}  ")));
    let (exit, code, why) = s.refused(&["answer", &there, "No."]);
    assert_eq!((exit, code.as_str()), (4, "conflict"));
    assert!(why.starts_with("server: ") && why.contains("it's $HOME"));
    assert_eq!(s.refused(&["answer", "moon:1", "x"]).1, "invalid_input");
}

#[test]
fn an_unreachable_machine_shows_its_last_rows_and_takes_no_answer() {
    let s = Setup::new(BOTH);
    let id = s.ask("server", "There?");
    let off = ["orchestrate", "--repo", "o/server", "--off"];
    s.run("server", "owner", &off);
    s.on("server", &["queue", "add", "o/server#2"]);
    s.down(true);
    let never = s.inbox();
    assert!(never.contains("not read  server  it was never read"));
    assert!(never.contains("no route") && !never.contains("nothing needs you"));
    s.down(false);
    let views: [&[&str]; 3] = [
        &["inbox", "--json", "--live"],
        &["lanes", "--live"],
        &["queue", "list", "--live"],
    ];
    let read = |args: &&[&str]| {
        let mut out = s.on("laptop", args);
        let mut rows = std::mem::take(out["data"]["items"].as_array_mut().unwrap());
        rows.retain(|r| r["machine"] == "server");
        (
            rows,
            out["meta"]["source_freshness"]["machines"]["server"].take(),
        )
    };
    let fresh = views.each_ref().map(read);
    s.down(true);
    let kept = views.each_ref().map(read);
    for ((mut old, was), (new, is)) in kept.into_iter().zip(fresh) {
        assert_eq!((old.len(), new.len()), (1, 1));
        assert_eq!(
            (&was["status"], &is["status"]),
            (&json!("error"), &json!("fresh"))
        );
        assert!(old[0]["age_secs"].is_u64() && new[0]["age_secs"].is_null());
        old[0]["age_secs"] = Value::Null;
        assert_eq!(old, new);
    }
    let in_repo = |repo: &str| {
        let out = s.on("laptop", &["lanes", "--live", "--repo", repo]);
        out["data"]["items"].as_array().unwrap().len()
    };
    assert_eq!((in_repo("O/Server"), in_repo("o/else")), (1, 0));
    assert!(
        s.inbox()
            .contains("There?  recommended: x  blocks: all  (under 1m old)")
    );
    let there = format!("server:{id}");
    let (exit, code, _) = s.refused(&["answer", &there, "Yes."]);
    assert_eq!((exit, code.as_str()), (5, "runtime_unavailable"));
    s.down(false);
    assert!(s.inbox().contains(&format!("question server:{id}")));
}

#[test]
fn a_repo_is_queued_only_on_the_machines_it_names() {
    let s = Setup::new(BOTH);
    let add = ["queue", "--machine=server", "add", "o/r#1", "--label=it's"];
    let queued = |machine: &str| {
        let list = ["queue", "list", "--live", "--machine", machine];
        s.on("laptop", &list)["data"]["items"].clone()
    };
    assert_eq!(s.refused(&add).1, "invalid_input");
    assert_eq!(queued("server"), json!([]));
    s.config("laptop", &format!("{BOTH}[repos]\n'O/R' = ['server']\n"));
    assert_eq!(s.refused(&["queue", "add", "o/r#1"]).1, "invalid_input");
    s.on("laptop", &add);
    s.on(
        "laptop",
        &["queue", "--machine=server", "add", "o/r#2", "--after=o/r#1"],
    );
    s.on(
        "laptop",
        &[
            "queue",
            "--machine=server",
            "move",
            "o/r#2",
            "--before=o/r#1",
        ],
    );
    let limit = [
        "queue",
        "--machine=server",
        "limit",
        "2",
        "--format",
        "jsonl",
    ];
    assert!(s.run("laptop", "owner", &limit).status.success());
    let items = queued("server");
    assert_eq!(items[0]["after"], json!(["o/r#1"]));
    assert_eq!(items[1]["label"], "it's");
    assert_eq!(items[1]["machine"], "server");
    assert_eq!(queued("laptop"), json!([]));
    s.on("laptop", &["queue", "add", "o/mine#1"]);
    let all = s.on("laptop", &["queue", "list", "--live"])["data"]["items"].take();
    let machines: Vec<&Value> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["machine"])
        .collect();
    assert_eq!(machines, ["laptop", "server", "server"]);
}

/// The server names the laptop back: one call, not a circle.
#[test]
fn only_the_machine_asked_connects_out() {
    let s = Setup::new(BOTH);
    let back = BOTH.replace("laptop", "x").replace("'server'", "'laptop'");
    s.config("server", &back);
    s.on("laptop", &["queue", "list", "--live"]);
    assert_eq!(s.calls(), 1);
    std::fs::remove_file(s.path("laptop/machines.toml")).unwrap();
    let out = s.on("laptop", &["lanes"]);
    assert_eq!(out["data"]["items"][0]["machine"], "local");
    assert_eq!(s.calls(), 1);
}

#[test]
fn a_machines_file_that_does_not_fit_is_refused() {
    let s = Setup::new(BOTH);
    for bad in [
        "name = 'laptop'",
        "machine = 'a/b'",
        &BOTH.replace("server", "laptop"),
        "machine = 'laptop'\n[repos]\n'o/r' = ['moon']\n",
        &format!("{BOTH}terminal = 'telnet'\n"),
    ] {
        s.config("laptop", bad);
        let (_, code, why) = s.refused(&["inbox"]);
        assert_eq!(code, "invalid_input", "{bad}");
        assert!(why.contains("machines.toml"), "{why}");
    }
}

#[test]
fn a_lane_there_is_shown_as_its_own_machine_prints_it() {
    let s = Setup::new(BOTH);
    let there = ["lane", "--machine=server", "1"];
    let text = s.run("laptop", "owner", &there);
    assert!(text.status.success(), "{text:?}");
    let own = s.run("server", "owner", &["lane", "1"]);
    assert_eq!(text.stdout, own.stdout);
    assert!(String::from_utf8_lossy(&own.stdout).starts_with("o/server#1  t\n"));
    let json = s.on("laptop", &[&there[..], &["--format=json"]].concat());
    assert_eq!(json["data"]["item"]["source_id"], "o/server#1");
    let (exit, code, why) = s.refused(&["lane", "--machine=server", "o/laptop#1"]);
    assert_eq!((exit, code.as_str()), (1, "not_found"));
    assert!(why.starts_with("server: "), "{why}");
    s.config("laptop", "name = 'x'");
    s.on("laptop", &["lane", "1", "--format=json"]);
}

#[test]
fn a_merge_there_follows_its_ledger_and_a_lost_one_is_safe_to_run_again() {
    let s = Setup::new(BOTH);
    let d = s.dir.path().display().to_string();
    let head = "a".repeat(40);
    let pr = |state: &str| {
        json!({"state": state, "headRefOid": head, "mergeCommit": {"oid": "e".repeat(40)},
            "mergedAt": "2026-12-24T10:00:00Z"})
        .to_string()
    };
    std::fs::write(s.path("pr"), pr("OPEN")).unwrap();
    std::fs::write(s.path("merged"), pr("MERGED")).unwrap();
    let gh = format!(
        "case $2 in view) cat {d}/pr;; graphql) echo false;;\n\
         merge) echo x >> {d}/merges; cp {d}/merged {d}/pr;; esac"
    );
    s.script("gh", &gh);
    let handoff = json!({"summary": "s", "commit": head, "pull_request": "o/server#9"});
    std::fs::write(s.path("handoff"), handoff.to_string()).unwrap();
    let file = s.path("handoff").display().to_string();
    s.on("server", &["work", "handoff", "1", &file]);
    let merge = |head: &str| {
        let head = format!("--head={head}");
        s.refused(&["merge", "--machine", "server", "--work=1", &head])
    };
    assert!(merge(&head).2.starts_with("server: the verdict is not YES"));
    s.verdict("server", &head);
    let ready = s.run("server", "owner", &["work", "ready", "1", "--yes"]);
    assert!(ready.status.success(), "{ready:?}");
    let (_, code, why) = merge(&"b".repeat(40));
    assert_eq!(code, "invalid_input");
    assert!(why.starts_with("server: the lane handed off"), "{why}");
    assert!(!s.path("merges").exists());
    let calls = s.calls();
    let moon = s.refused(&["merge", "--machine=moon", "--work=1"]);
    assert_eq!((&*moon.1, s.calls()), ("invalid_input", calls));

    std::fs::write(s.path("cut"), "").unwrap();
    let (exit, code, why) = merge(&head);
    assert_eq!((exit, code.as_str()), (5, "runtime_unavailable"));
    for part in ["connection reset", "merged is not known", "that is safe"] {
        assert!(why.contains(part), "no {part}: {why}");
    }
    std::fs::remove_file(s.path("cut")).unwrap();
    let again = s.run(
        "laptop",
        "owner",
        &["merge", "--machine=server", "--work=1"],
    );
    assert!(again.status.success(), "{again:?}");
    let again: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(again["data"]["merge_sha"], "e".repeat(40));
    assert_eq!(std::fs::read_to_string(s.path("merges")).unwrap(), "x\n");
    let mine = s.on("laptop", &["lane", "1", "--format=json"]);
    assert_eq!(mine["data"]["merged"], Value::Null);
}

/// Without `--live` a list never waits for ssh: it shows the last reading,
/// leaves one new one behind however often it is called, and the next call
/// shows that.
#[test]
fn a_hanging_machine_does_not_delay_a_list() {
    let s = Setup::new(BOTH);
    std::fs::write(s.path("hang"), "").unwrap();
    s.ask("server", "There?");
    let inbox = || {
        let out = s.run("laptop", "owner", &["inbox"]);
        String::from_utf8(out.stdout).unwrap()
    };
    let until = |what: &str, done: &dyn Fn() -> bool| {
        for _ in 0..300 {
            if done() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("never: {what}");
    };
    let first = inbox();
    assert!(
        first.starts_with("last read  server  it was never read"),
        "{first}"
    );
    until("a reading in the background", &|| s.calls() == 1);
    inbox();
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(s.calls(), 1);
    std::fs::remove_file(s.path("hang")).unwrap();
    until("its rows", &|| {
        inbox().contains("There?  recommended: x  blocks: all  (under 1m old)")
    });
}

#[test]
fn an_orchestrator_opens_on_the_machine_the_work_goes_to() {
    let s = Setup::new(&format!("{BOTH}[repos]\n'o/r' = ['server']\n"));
    let switched = |machine: &str| {
        let ledger = rusqlite::Connection::open(s.path(machine).join("ledger.db")).unwrap();
        let sql = "SELECT count(*) FROM events WHERE kind = 'orchestrator.switched'";
        ledger.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
    };
    let checkout = s.path("checkout");
    let dir = checkout.to_str().unwrap();
    let url = [
        "-C",
        dir,
        "remote",
        "add",
        "origin",
        "git@github.com:o/r.git",
    ];
    for args in [&["init", "-q", dir][..], &url] {
        assert!(Command::new("git").args(args).status().unwrap().success());
    }
    s.on("server", &["queue", "on", dir]);
    s.on("laptop", &["queue", "--machine=server", "add", "o/r#1"]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while switched("server") == 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(switched("laptop"), 0);
}
