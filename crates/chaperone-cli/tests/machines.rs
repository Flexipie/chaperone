//! Two machines (#492) through the binary: a fake `ssh` first on `PATH` runs
//! the command it is given in a shell, against the server's own ledger. `--live`
//! wherever a test needs the reading of that moment.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chaperone_core::checks::MergedInput;
use chaperone_core::ledger::{Actor, EventKind, Ledger, Mutation};
use chaperone_core::queue::Level;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");
const BOTH: &str = "machine = 'laptop'\n[[remote]]\nmachine = 'server'\nssh = 'host'\n";
const ASK: [&str; 7] = [
    "ask",
    "--work=1",
    "--to=owner",
    "--reason=question.scope",
    "--recommend=x",
    "--checked=c",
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
        s.script("claude", "exit 1");
        let ssh = format!(
            "echo \"$*\" >> {d}/calls\n[ -e {d}/down ] && {{ echo 'no route' >&2; exit 255; }}
             while [ -e {d}/hang ]; do sleep 0.1; done
             while [ \"$1\" != -- ]; do shift; done\nshift 2\n
             unset DAISY_AGENT DAISY_SESSION CHAPERONE_WORK CHAPERONE_ORCHESTRATOR CLAUDE_CONFIG_DIR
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
        common::program(self.path(name), body);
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
        self.command(machine, agent, args).output().unwrap()
    }

    fn command(&self, machine: &str, agent: &str, args: &[&str]) -> Command {
        let db: &Path = &self.path(machine).join("ledger.db");
        let path = std::env::var("PATH").unwrap();
        let mut cmd = Command::new(BIN);
        cmd.arg("--db")
            .arg(db)
            .args(args)
            .env("PATH", format!("{}:{path}", self.dir.path().display()))
            .env("CHAPERONE_START_WAIT", "1")
            .env("CHAPERONE_DAISY_CLI", self.path("daisy"))
            .envs([("DAISY_AGENT", agent), ("DAISY_SESSION", agent)])
            .env_remove("DAISY_CLI_READONLY")
            .env_remove("CHAPERONE_LOCAL")
            .env_remove("CHAPERONE_WORK");
        cmd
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
        self.verdict_of(machine, 1, head);
    }

    fn verdict_of(&self, machine: &str, lane: i64, head: &str) {
        let diff = json!({"check": "diff", "outcome": "ran", "head_sha": head,
            "required_reviews": [], "producer": {"kind": "harness"}});
        let verdict = json!({"check": "merge_verdict", "outcome": "ran", "head_sha": head,
            "decision": "yes", "producer": {"kind": "harness"}});
        self.checks_of(machine, lane, [diff, verdict]);
    }

    fn checks<const N: usize>(&self, machine: &str, payloads: [Value; N]) {
        self.checks_of(machine, 1, payloads);
    }

    fn checks_of<const N: usize>(&self, machine: &str, lane: i64, payloads: [Value; N]) {
        let who = Actor {
            agent: Some("verdict".into()),
            session: Some("verdict".into()),
        };
        let ledger = Ledger::open(&self.path(machine).join("ledger.db")).unwrap();
        let at = ledger.now().unwrap();
        for payload in payloads {
            let check = Mutation::Event {
                kind: EventKind::CheckFinished,
                lane_id: Some(lane),
                spec_id: None,
                payload: serde_json::from_value(payload).unwrap(),
            };
            ledger.apply(&who, None, &at, check).unwrap();
        }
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

fn until(what: &str, done: &dyn Fn() -> bool) {
    for _ in 0..300 {
        if done() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("never: {what}");
}

const WHY: &str = "not known: nobody recorded it, and the issue could not be \
    read: gh issue view:";

/// Both ledgers give the question the same id. The text reaches the server's
/// shell as one word, and a second answer is the server's own refusal.
#[test]
fn an_answer_goes_to_the_ledger_that_asked() {
    let s = Setup::new(BOTH);
    let id = s.ask("laptop", "Here?");
    assert_eq!(s.ask("server", "There?"), id);
    let inbox = s.inbox();
    let part = |key: &str| {
        format!(
            "\n  checked: c\n  a yes: runs no command, the lane reads your answer; what waits on it: \
             all\n  advice: x\n{key}"
        )
    };
    for said in [
        format!("question {id}  o/laptop#1  Here?\n  where: o/laptop#1, \"t\"\n  why: {WHY}"),
        format!("question server:{id}  o/server#1  There?\n  where: o/server#1, "),
        part("question server:"),
        part("not looked after  o/laptop  at off, timer never ran\n"),
        "not looked after  server:o/server  at off, timer never ran\n".into(),
    ] {
        assert!(inbox.contains(&said), "{said}\n{inbox}");
    }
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

    // Only an orchestrator says so: the refusal shows that the flag got there.
    let other = format!("server:{}", s.ask("server", "Which file?"));
    let (.., why) = s.refused(&["answer", &other, "Any.", "--changes-nothing"]);
    assert!(why.starts_with("server: "), "{why}");
}

#[test]
fn an_unreachable_machine_shows_its_last_rows_and_takes_no_answer() {
    let s = Setup::new(BOTH);
    let id = s.ask("server", "There?");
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
    for (((mut old, was), (new, is)), n) in kept.into_iter().zip(fresh).zip([2, 1, 1]) {
        assert_eq!((old.len(), new.len()), (n, n));
        assert_eq!(
            (&was["status"], &is["status"]),
            (&json!("error"), &json!("fresh"))
        );
        for (old, new) in old.iter_mut().zip(&new) {
            assert!(old["age_secs"].is_u64() && new["age_secs"].is_null());
            old["age_secs"] = Value::Null;
        }
        assert_eq!(old, new);
    }
    let in_repo = |repo: &str| {
        let out = s.on("laptop", &["lanes", "--live", "--repo", repo]);
        out["data"]["items"].as_array().unwrap().len()
    };
    assert_eq!((in_repo("O/Server"), in_repo("o/else")), (1, 0));
    assert!(s.inbox().contains("There?  (under 1m old)\n  where: "));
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

/// ssh passes no environment on, so the other machine is told what it runs in.
#[test]
fn only_a_plain_shell_is_the_owner_on_another_machine() {
    let s = Setup::new(BOTH);
    let id = s.ask("server", "Cut it?");
    let answer = ["answer", &format!("server:{id}"), "Yes."];
    let limit = ["queue", "--machine=server", "limit", "2"];
    let bare = |args: &[&str], marker: Option<&str>| {
        let mut cmd = s.command("laptop", "", args);
        for var in [
            "DAISY_AGENT",
            "DAISY_SESSION",
            "CHAPERONE_WORK",
            "CHAPERONE_ORCHESTRATOR",
        ] {
            cmd.env_remove(var);
        }
        cmd.envs(marker.map(|m| (m, "1"))).output().unwrap()
    };
    for args in [&answer[..], &limit] {
        for marker in ["CHAPERONE_WORK", "CHAPERONE_ORCHESTRATOR"] {
            let out = bare(args, Some(marker));
            let err = String::from_utf8(out.stderr).unwrap();
            assert!(err.contains("needs an agent and a session"), "{err}");
        }
        let out = bare(args, None);
        assert!(out.status.success(), "{out:?}");
    }
    let db = rusqlite::Connection::open(s.path("server/ledger.db")).unwrap();
    let sql = "SELECT count(*) FROM events WHERE actor_agent = 'owner' AND actor_session = 'cli'";
    let owners: i64 = db.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(owners, 2);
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
    let threads = json!({"data": {"p": {"pullRequest": {"state": "OPEN",
        "reviewThreads": {"totalCount": 0, "nodes": []}}}}});
    let gh = format!(
        "case \"$*\" in *reviewThreads*) echo '{threads}'; exit;; esac\n\
         case $2 in view) cat {d}/pr;; graphql) echo '{{\"isMergeQueueEnabled\":false}}';;\n\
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
        inbox().contains("There?  (under 1m old)\n  where: ")
    });
}

#[test]
fn a_repo_there_is_shown_with_its_age_and_one_that_says_nothing_is_not_known() {
    let s = Setup::new(BOTH);
    let ledger = Ledger::open(&s.path("server/ledger.db")).unwrap();
    let who = Actor {
        agent: Some("owner".into()),
        session: Some("s".into()),
    };
    let set = ledger.level_set(&who, "o/server", Level::Watch, "/tmp", None, false);
    set.unwrap().unwrap();
    let first = s.inbox();
    assert!(!first.contains("not read  server"), "{first}");
    s.down(true);
    let inbox = s.inbox();
    let line = |start: &str| {
        let line = inbox.lines().find(|l| l.starts_with(start));
        line.unwrap_or_else(|| panic!("no {start}: {inbox}"))
    };
    let why = line("not woken  server:o/server  ");
    assert!(why.contains("never ran") && why.contains("`chaperone timer install`"));
    let repo = line("not looked after  server:o/server  at watch, orchestrator not known, ");
    for row in [why, repo] {
        assert!(row.ends_with("(under 1m old)"), "{row}");
    }
    s.down(false);

    let older = r#"echo '{"ok":true,"data":{"items":[]}}'"#;
    s.script("server/chaperone", older);
    let inbox = s.inbox();
    assert!(inbox.starts_with("nothing needs you\n"), "{inbox}");
    assert!(inbox.contains("\nnot known  server:its repos  "), "{inbox}");
}

#[test]
fn a_level_is_set_and_opens_an_orchestrator_on_the_machine_it_names() {
    let s = Setup::new(&format!("{BOTH}[repos]\n'o/r' = ['server']\n"));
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
    s.script("herdr", "echo '{\"result\":{\"agents\":[]}}'");
    let levels = |machine: &str| s.on(machine, &["queue", "next"])["data"]["levels"].take();
    let level = |level: &str, repo: &str| {
        let args = ["queue", "--machine=server", "level", level, repo];
        let out = s.run("laptop", "owner", &args);
        assert!(out.status.success(), "{out:?}");
        let set: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(set["data"]["level"], level);
        assert_eq!(
            (levels("server"), levels("laptop")),
            (json!({"o/r": level}), json!({}))
        );
    };
    let add = |key: &str| {
        let mut added = s.on("laptop", &["queue", "--machine=server", "add", key]);
        added["data"]["will_not_start"].take().to_string()
    };
    let at_off = add("o/r#1");
    let command = "`chaperone queue --machine server level auto";
    assert!(
        at_off.contains(&format!("{command} <its checkout>`")),
        "{at_off}"
    );
    level("watch", dir);
    let at_watch = add("o/r#2");
    assert!(at_watch.contains(&format!("{command} o/r`")), "{at_watch}");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(s.started("server"), 0);

    std::fs::write(s.path("cut"), "").unwrap();
    let (_, _, why) = s.refused(&["queue", "--machine=server", "level", "auto", "o/r"]);
    assert!(why.contains("Set it again: that is safe"), "{why}");
    std::fs::remove_file(s.path("cut")).unwrap();
    level("auto", "o/r");
    assert_eq!(add("o/r#3"), "null");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while s.started("server") == 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(s.started("laptop"), 0);
}

const SHARED: &str = "[repos]\n'o/r' = ['laptop', 'server']\n";

impl Setup {
    fn shared(then: &str) -> Setup {
        let s = Setup::new(&format!("{BOTH}{SHARED}"));
        let checkout = s.path("checkout").display().to_string();
        let origin = "git@github.com:o/r.git";
        let remote = ["-C", &checkout, "remote", "add", "origin", origin];
        for args in [&["init", "-q", &checkout][..], &remote] {
            assert!(Command::new("git").args(args).status().unwrap().success());
        }
        let d = s.dir.path().display();
        let spawn = format!(
            "for key; do :; done\necho $key >> {d}/spawned
             lane() {{
               id=$('{BIN}' --db {d}/$1/ledger.db work create --source github --source-id $2 \\
                 --repo o/r --title t --agent l --session l | sed -n 's/^ *\"id\": \\([0-9]*\\).*/\\1/p')
               '{BIN}' --db {d}/$1/ledger.db work claim $id --agent l --session l >&2
             }}
             lane laptop $key\n{then}\necho '{{\"status\":\"started\"}}'"
        );
        s.script("spawn", &spawn);
        s.on("laptop", &["queue", "limit", "9"]);
        let ledger = Ledger::open(&s.path("laptop/ledger.db")).unwrap();
        let who = Actor {
            agent: Some("owner".into()),
            session: Some("owner".into()),
        };
        let auto = ledger.level_set(&who, "o/r", Level::Auto, &checkout, None, false);
        auto.unwrap().unwrap();
        s
    }

    fn read(&self) {
        self.on("laptop", &["lanes", "--live"]);
        self.on("laptop", &["queue", "list", "--live"]);
    }

    fn waiting(&self, key: &str) -> Value {
        let list = self.on("laptop", &["queue", "list", "--live", "--machine=laptop"]);
        let items = list["data"]["items"].as_array().unwrap();
        let item = items.iter().find(|i| i["key"] == key);
        item.unwrap_or_else(|| panic!("{key} is not queued"))["waiting"].clone()
    }

    fn started(&self, machine: &str) -> i64 {
        let db = rusqlite::Connection::open(self.path(machine).join("ledger.db")).unwrap();
        let sql = "SELECT count(*) FROM events WHERE kind = 'orchestrator.started'";
        db.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn sql(&self, machine: &str, sql: &str) {
        let db = rusqlite::Connection::open(self.path(machine).join("ledger.db")).unwrap();
        assert_eq!(db.execute(sql, []).unwrap(), 1);
    }
}

#[test]
fn a_key_another_machine_has_is_refused_by_name() {
    let s = Setup::shared("");
    s.on("server", &["queue", "add", "o/r#5"]);
    s.read();
    let (exit, code, why) = s.refused(&["queue", "add", "O/server#1"]);
    assert_eq!((exit, code.as_str()), (4, "conflict"));
    let lane = "O/server#1 is in a lane on server: work item 1 is claimed (read under 1m ago)";
    assert!(why.contains(lane), "{why}");
    let (_, code, why) = s.refused(&["queue", "add", "o/r#5"]);
    assert_eq!(code, "conflict");
    assert!(why.contains("o/r#5 is in the queue of server"), "{why}");
    let there = ["queue", "--machine=server", "add", "--repo=o/r"];
    let (_, code, why) = s.refused(&[&there[..], &["o/laptop#1"]].concat());
    assert_eq!(code, "conflict");
    assert!(why.contains("in a lane on laptop: work item 1"), "{why}");
    let mine = s.on("laptop", &["queue", "list", "--live"])["data"]["items"].take();
    assert_eq!(mine.as_array().unwrap().len(), 1, "only the server's own");

    s.on("server", &["work", "cancel", "1"]);
    s.read();
    let added = s.on("laptop", &["queue", "add", "o/server#1"]);
    assert_eq!(added["data"]["unchecked"], json!([]));
}

#[test]
fn an_unreadable_machine_refuses_no_key_and_is_named() {
    let s = Setup::shared("");
    std::fs::write(s.path("hang"), "").unwrap();
    let asked = std::time::Instant::now();
    let added = s.on("laptop", &["queue", "add", "o/r#1"]);
    assert!(asked.elapsed().as_secs() < 10, "it waited for ssh");
    let why = added["data"]["unchecked"][0].as_str().unwrap();
    assert!(why.starts_with("server not read: never read"), "{why}");
    std::fs::remove_file(s.path("hang")).unwrap();

    s.on("server", &["queue", "add", "o/r#5"]);
    s.read();
    s.down(true);
    let why = (0..100).find_map(|_| {
        s.read();
        let out = s.run("laptop", "owner", &["queue", "add", "o/r#5"]);
        let added: Value = serde_json::from_slice(&out.stdout).ok()?;
        added["data"]["unchecked"][0].as_str().map(String::from)
    });
    let why = why.expect("still refused with the server down");
    for part in ["no route", "last read ", "was in the queue of server then"] {
        assert!(why.contains(part), "no {part}: {why}");
    }
    assert_eq!(s.waiting("o/r#5"), "in the queue of server");
    for command in ["run", "next"] {
        let said = s.on("laptop", &["queue", command])["data"]["unchecked"].take();
        assert!(said[0].as_str().unwrap().contains("no route"), "{said}");
    }
}

#[test]
fn a_run_starts_nothing_another_machine_has() {
    let s = Setup::shared("[ $key != o/r#3 ] || lane server o/r#4");
    s.on("server", &["queue", "add", "o/r#1"]);
    for key in ["o/r#1", "o/r#2", "o/r#3", "o/r#4"] {
        s.on("laptop", &["queue", "add", key, "--direct"]);
    }
    s.on("server", &["queue", "add", "o/r#2"]);
    s.on("laptop", &["queue", "run"]);
    let spawned = std::fs::read_to_string(s.path("spawned")).unwrap();
    assert_eq!(spawned, "o/r#2\no/r#3\n", "o/r#4 got its lane mid-run");
    assert_eq!(s.waiting("o/r#1"), "in the queue of server");
    let lane = "in a lane on server: work item 2 is claimed";
    assert_eq!(s.waiting("o/r#4"), lane);
    let next = s.on("laptop", &["queue", "next"])["data"].take();
    assert_eq!(next["start"], json!([]));
    assert_eq!(next["waiting"][1]["waiting"], lane);
}

#[test]
fn an_item_after_a_lane_there_starts_once_that_is_done() {
    let s = Setup::shared("");
    let after = ["queue", "add", "o/r#2", "--after=o/server#1", "--direct"];
    s.on("laptop", &after);
    let held = "after o/server#1: work item 1 on server is claimed";
    assert_eq!(s.waiting("o/r#2"), held);
    let done = "UPDATE lanes SET status = 'done', updated_at = '2026-01-01T00:00:00.000Z'";
    s.sql("server", done);
    assert_eq!(s.waiting("o/r#2"), Value::Null);
    let gh = format!("echo \"$@\" >> {}", s.path("gh-calls").display());
    s.script("gh", &gh);
    let ran = s.on("laptop", &["queue", "run"]);
    assert_eq!(ran["data"]["started"][0]["key"], "o/r#2", "{ran}");
    let calls = std::fs::read_to_string(s.path("gh-calls")).unwrap_or_default();
    assert!(
        !calls.contains("api "),
        "the server's word is enough: {calls}"
    );
}

#[test]
fn a_wait_the_other_machine_cannot_see_is_said_at_the_add() {
    let s = Setup::new(&format!("{BOTH}[repos]\n'o/r' = ['server']\n"));
    let add = |key: &str, after: &str| {
        let there = [
            "queue",
            "--machine=server",
            "add",
            "--repo=o/r",
            "--title=t",
        ];
        let added = s.on("laptop", &[&there[..], &[key, "--after", after]].concat());
        added["data"]["unchecked"].to_string()
    };
    let said = add("CORE-2", "CORE-1");
    for part in [
        "after CORE-1: server knows no lane of it; CORE-2 waits",
        "`chaperone queue --machine server remove CORE-2 --after CORE-1`",
    ] {
        assert!(said.contains(part), "no {part}: {said}");
    }
    let seen = add("CORE-3", "CORE-2");
    assert!(!seen.contains("knows no lane"), "{seen}");
}

#[test]
fn the_command_for_an_item_there_works_from_here() {
    let s = Setup::shared("");
    let ledger = Ledger::open(&s.path("server/ledger.db")).unwrap();
    let who = Actor {
        agent: Some("owner".into()),
        session: Some("owner".into()),
    };
    let auto = ledger.level_set(&who, "o/r", Level::Auto, "/x", None, false);
    auto.unwrap().unwrap();
    let add = ["queue", "add", "o/r#2", "--after=o/x#1", "--direct"];
    s.on("server", &add);
    let list = ["queue", "list", "--live", "--machine=server"];
    let row = || s.on("laptop", &list)["data"]["items"][0].take();
    let why = row()["waiting"].to_string();
    let how = "`chaperone queue --machine server remove o/r#2 --after o/x#1`";
    assert!(why.contains(how), "{why}");
    let words: Vec<&str> = how.trim_matches('`').split(' ').skip(1).collect();
    s.on("laptop", &words);
    assert_eq!(row()["after"], json!([]));

    let both = "`chaperone queue remove o/r#2`, then `chaperone queue add o/r#2`";
    let failed = format!("UPDATE queue_items SET failed = 2, error = 'To give them: {both}'");
    s.sql("server", &failed);
    let why = row()["waiting"].to_string();
    assert!(why.contains(both), "both halves name one machine: {why}");
}

#[test]
fn a_wait_for_a_lane_done_long_ago_there_is_not_called_unknown() {
    let s = Setup::shared("");
    let lane = "UPDATE lanes SET source_id = 'CORE-1', source = 'linear', status = 'done',
        updated_at = '2026-01-01T00:00:00.000Z'";
    s.sql("server", lane);
    let add = |key: &str| {
        let add = ["queue", "add", key, "--repo=o/r", "--title=t"];
        let added = s.on(
            "laptop",
            &[&add[..], &["--after=CORE-1", "--dry-run"]].concat(),
        );
        added["data"]["unchecked"].to_string()
    };
    std::fs::write(s.path("hang"), "").unwrap();
    let never = add("CORE-2");
    let unread = "this machine knows no lane of it; server not read: never read; CORE-2 waits";
    assert!(never.contains(unread), "{never}");
    std::fs::remove_file(s.path("hang")).unwrap();
    s.on("laptop", &["lanes", "--all", "--live"]);
    assert!(!add("CORE-3").contains("knows no lane"));
}

#[test]
fn a_brief_shows_the_work_there_and_leaves_it_to_that_machine() {
    let s = Setup::shared("");
    s.on("server", &["queue", "add", "o/server#2", "--label=l"]);
    s.on("server", &["queue", "add", "o/r#9"]);
    let ledger = Ledger::open(&s.path("laptop/ledger.db")).unwrap();
    let who = Actor {
        agent: Some("owner".into()),
        session: Some("owner".into()),
    };
    let on = ledger.level_set(&who, "o/server", Level::Auto, "/x", None, false);
    on.unwrap().unwrap();
    let brief = || s.on("laptop", &["brief", "--repo=o/server", "--json"])["data"].take();
    let never = brief()["elsewhere"].take();
    assert!(never[0].as_str().unwrap().contains("never read"), "{never}");
    s.read();
    let brief = brief();
    let there = brief["elsewhere"].as_array().unwrap();
    let there: Vec<&str> = there.iter().filter_map(Value::as_str).collect();
    assert_eq!(there.len(), 3, "{there:?}");
    assert_eq!(there[0], "server read under 1m ago");
    let lane = "work 1  claimed  server:o/server#1  ";
    assert!(there[1].starts_with(lane), "{there:?}");
    assert!(there[2].starts_with("queued  server:o/server#2  [l]  "));
    assert!(there[1..].iter().all(|l| l.ends_with("(under 1m old)")));
    for own in ["judge", "lanes", "queue"] {
        assert_eq!(brief[own], json!([]), "{own}");
    }
    s.script("herdr", "echo '{\"result\":{\"agents\":[]}}'");
    let ran = s.on("laptop", &["queue", "run"]);
    assert_eq!(ran["data"]["orchestrators"][0]["did"], "idle", "{ran}");
}

#[test]
fn a_brief_shows_the_recorded_step_of_a_lane_there() {
    let s = Setup::new(BOTH);
    let review = json!({"check": "review", "outcome": "ran", "head_sha": "abc1234",
        "complete": true, "findings": [], "producer": {"kind": "harness"}});
    s.checks("server", [review]);
    let line = |next: &str| {
        let sql = format!("UPDATE lanes SET next_action = '{next}'");
        s.sql("server", &sql);
        s.read();
        let brief = s.on("laptop", &["brief", "--repo=o/server", "--json"]);
        brief["data"]["elsewhere"][1].as_str().unwrap().to_string()
    };
    let stale = line("step 3: plan");
    let step = "work 1  review 1  server:o/server#1  ";
    assert!(stale.starts_with(step), "{stale}");
    assert!(!stale.contains("step 3"), "{stale}");
    let waits = line("waiting for PR 9");
    assert!(
        waits.starts_with(&format!("{step}waiting for PR 9  ")),
        "{waits}"
    );
    let blocked = "UPDATE lanes SET status = 'blocked', blocker = 'no key'";
    s.sql("server", blocked);
    let blocked = line("question 9 open");
    let why = format!("{step}blocked: no key  ");
    assert!(blocked.starts_with(&why), "{blocked}");
}

#[test]
fn a_key_another_machine_holds_opens_no_orchestrator_here() {
    let s = Setup::shared("");
    s.on("server", &["queue", "add", "o/r#5"]);
    s.read();
    assert_eq!(s.refused(&["queue", "add", "o/r#5"]).1, "conflict");
    s.down(true);
    let looked = s.path("looked");
    let agents = r#"echo '{"result":{"agents":[]}}'"#;
    s.script(
        "herdr",
        &format!("echo x >> {}\n{agents}", looked.display()),
    );
    let added = (0..100).any(|_| {
        s.read();
        let _ = std::fs::remove_file(&looked);
        let add = s.run("laptop", "owner", &["queue", "add", "o/r#5"]);
        add.status.success()
    });
    assert!(added, "still refused with the server down");
    // The add starts a pass in the background, which asks herdr under this lock.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !looked.exists() {
        assert!(std::time::Instant::now() < deadline, "no pass ran");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let pass = std::fs::File::open(s.path("laptop/ledger.db.orchestrators.lock")).unwrap();
    pass.lock().unwrap();
    drop(pass);
    let ran = s.on("laptop", &["queue", "run"]);
    assert_eq!(ran["data"]["orchestrators"][0]["did"], "idle", "{ran}");
    assert_eq!(s.started("laptop"), 0);
    assert!(!s.path("spawned").exists());
    assert!(!s.inbox().contains("no orchestrator"));

    s.down(false);
    s.on("server", &["queue", "remove", "o/r#5"]);
    let ran = s.on("laptop", &["queue", "run"])["data"]["orchestrators"].take();
    let why = ran[0]["why"].to_string();
    assert!(why.contains("herdr"), "it tried to open one: {ran}");
}

/// (case remote-approve)
#[test]
fn an_approval_for_a_lane_there_is_recorded_there_alone() {
    let s = Setup::new(BOTH);
    let head = "a".repeat(40);
    let handoff = json!({"summary": "s", "commit": head, "pull_request": "o/server#9"});
    std::fs::write(s.path("handoff"), handoff.to_string()).unwrap();
    let file = s.path("handoff").display().to_string();
    s.on("server", &["work", "handoff", "1", &file]);
    let db = s.path("laptop/ledger.db").display().to_string();
    let approve = |terminal: bool, marker: Option<&str>| {
        let args = ["--db", &db, "approve", "--machine=server", "--work=1"];
        let mut cmd = match terminal {
            true => common::in_terminal(BIN, &args),
            false => Command::new(BIN),
        };
        if !terminal {
            cmd.args(args).stdin(std::process::Stdio::null());
        }
        for var in common::SESSION.into_iter().chain(["CHAPERONE_LOCAL"]) {
            cmd.env_remove(var);
        }
        let path = std::env::var("PATH").unwrap();
        cmd.env("PATH", format!("{}:{path}", s.dir.path().display()));
        let out = cmd.envs(marker.map(|m| (m, "1"))).output().unwrap();
        String::from_utf8([out.stdout, out.stderr].concat()).unwrap()
    };
    let approvals = |machine: &str| -> Vec<String> {
        let db = rusqlite::Connection::open(s.path(machine).join("ledger.db")).unwrap();
        let sql = "SELECT payload_json->>'$.head_sha' FROM events WHERE kind = 'merge.approved'";
        let mut stmt = db.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    };
    for marker in common::SESSION {
        let said = approve(true, Some(marker));
        assert!(said.contains("this is an agent's session"), "{said}");
    }
    assert!(!s.told_there().contains("chaperone 'approve'"));
    let calls = s.calls();
    let said = approve(false, None);
    assert!(said.contains("typed in a terminal"), "{said}");
    assert_eq!(s.calls(), calls);
    let said = approve(true, None);
    assert!(said.contains("merge.approved"), "{said}");
    assert_eq!(approvals("server"), [head]);
    assert!(approvals("laptop").is_empty());
}

#[test]
fn an_answer_for_a_lane_there_is_the_owners_only_when_they_typed_it_here() {
    let s = Setup::new(BOTH);
    let db = s.path("laptop/ledger.db").display().to_string();
    let answer = |terminal: bool, text: &str| {
        let ask = [
            "ask",
            "--work=1",
            "--to=owner",
            "--reason=question.scope",
            "May I?",
        ];
        let rest = [
            "--recommend=yes",
            "--checked=c",
            "--blocks=all",
            "--",
            "queue",
            "limit",
            text,
        ];
        let asked = s.on("server", &[&ask[..], &rest].concat());
        let id = format!("server:{}", asked["data"]["event_id"]);
        let args = ["--db", &db, "answer", &id, "yes"];
        let mut cmd = match terminal {
            true => common::in_terminal(BIN, &args),
            false => Command::new(BIN),
        };
        if !terminal {
            cmd.args(args).stdin(std::process::Stdio::null());
        }
        for var in common::SESSION.into_iter().chain(["CHAPERONE_LOCAL"]) {
            cmd.env_remove(var);
        }
        let path = std::env::var("PATH").unwrap();
        cmd.env("PATH", format!("{}:{path}", s.dir.path().display()));
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let ledger = rusqlite::Connection::open(s.path("server/ledger.db")).unwrap();
        let sql = "SELECT payload_json->>'$.from' FROM events
             WHERE payload_json->>'$.type' = 'answered' ORDER BY id DESC LIMIT 1";
        ledger
            .query_row(sql, [], |r| r.get::<_, Option<String>>(0))
            .unwrap()
    };
    assert_eq!(answer(true, "4").as_deref(), Some("terminal"));
    assert_eq!(answer(false, "5"), None);
}

const TYPED: &str = "2099-01-01T00:01:00.000Z";

impl Setup {
    fn chat(&self, messages: &[(bool, &str, &str)]) {
        std::fs::create_dir_all(self.path("projects/p")).unwrap();
        let log = "2019-01-01T00:00:00.000000Z start\n";
        std::fs::write(self.path("herdr-server.log"), log).unwrap();
        let row = |(typed, text, at): &(bool, &str, &str)| match typed {
            true => json!({"type": "user", "uuid": "m1", "timestamp": at, "promptSource": "typed",
                "origin": {"kind": "human"}, "message": {"content": text}}),
            false => json!({"type": "assistant", "timestamp": at, "message": {"content": text}}),
        };
        let rows: Vec<String> = messages.iter().map(|m| format!("{}\n", row(m))).collect();
        std::fs::write(self.path("projects/p/chat.jsonl"), rows.concat()).unwrap();
    }

    fn pass_on(&self, args: &[&str], words: &str) -> Result<Value, (String, String)> {
        self.by_agent("laptop", &[args, &["--said", words]].concat())
    }

    /// `args` as an orchestrator on `machine` runs them.
    fn by_agent(&self, machine: &str, args: &[&str]) -> Result<Value, (String, String)> {
        let mut cmd = self.command(machine, "orchestrator", args);
        cmd.env("CLAUDE_CONFIG_DIR", self.dir.path())
            .env("CLAUDE_CODE_SESSION_ID", "chat")
            .env("HERDR_SOCKET_PATH", self.path("herdr.sock"));
        let out = cmd.output().unwrap();
        if out.status.success() {
            return Ok(serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take());
        }
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        let text = |k: &str| err["error"][k].as_str().unwrap().to_string();
        Err((text("code"), text("message")))
    }

    fn told_there(&self) -> String {
        std::fs::read_to_string(self.path("calls")).unwrap_or_default()
    }

    fn answers_there(&self) -> Vec<(Value, String)> {
        let db = rusqlite::Connection::open(self.path("server/ledger.db")).unwrap();
        let sql = "SELECT payload_json, actor_agent FROM events
             WHERE payload_json->>'$.type' = 'answered' ORDER BY id";
        let mut stmt = db.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)));
        let rows = rows.unwrap().map(Result::unwrap);
        rows.map(|(p, who)| (serde_json::from_str(&p).unwrap(), who))
            .collect()
    }
}

#[test]
fn the_owners_words_here_answer_a_question_there() {
    let s = Setup::new(BOTH);
    let there = format!("server:{}", s.ask("server", "Keep it?"));
    let answer = ["answer", &there, "Keep the table"];
    s.chat(&[(true, "nah, keep that tabel", TYPED)]);
    s.pass_on(&answer, "keep that tabel").unwrap();
    let answers = s.answers_there();
    let (payload, who) = &answers[0];
    assert_eq!((who.as_str(), &payload["by"]), ("owner", &json!("owner")));
    assert_eq!(payload["note"], "Keep the table");
    let said = &payload["said"];
    for (field, is) in [
        ("words", "keep that tabel"),
        ("machine", "laptop"),
        ("agent", "orchestrator"),
        ("session", "orchestrator"),
        ("chat", "chat"),
        ("typed_at", TYPED),
    ] {
        assert_eq!(said[field], is, "{field}");
    }
    assert!(!s.told_there().contains("tabel"), "{}", s.told_there());

    let there = format!("server:{}", s.ask("server", "And this?"));
    let answer = ["answer", &there, "Yes"];
    let real = std::fs::read_to_string(s.path("server/chaperone.body")).unwrap();
    let lost = "case $1 in answer) exec >/dev/null;; esac";
    s.script("server/chaperone", &format!("{lost}\n{real}"));
    let (code, why) = s.pass_on(&answer, "keep that tabel").unwrap_err();
    assert_eq!(code, "runtime_unavailable", "{why}");
    s.script("server/chaperone", &real);
    let again = s.pass_on(&answer, "keep that tabel").unwrap();
    assert_eq!(again["replayed"], true, "{again}");
    assert_eq!(s.answers_there().len(), 2);
}

#[test]
fn the_owners_words_here_let_an_orchestrator_there_run_its_command() {
    let s = Setup::new(BOTH);
    let ledger = Ledger::open(&s.path("server/ledger.db")).unwrap();
    let who = |agent: &str, session: &str| Actor {
        agent: Some(agent.into()),
        session: Some(session.into()),
    };
    let owner = who("owner", "cli");
    let on = ledger.level_set(&owner, "o/server", Level::Watch, "/c", None, false);
    on.unwrap().unwrap();
    let started = ledger.orchestrator_start(&owner, "o/server", None, "w");
    let session = json!(started.unwrap().unwrap())["payload"]["session"].take();
    let there = |args: &[&str]| {
        let mut cmd = s.command("server", "orchestrator", args);
        let out = cmd.env("DAISY_SESSION", session.as_str().unwrap()).output();
        let out = out.unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take()
    };
    let limit = ["queue", "limit", "4"];
    let ask = [
        &["ask", "--repo=o/server"],
        &ASK[2..],
        &["Four?", "--"],
        &limit,
    ]
    .concat();
    let id = there(&ask)["event_id"].to_string();
    let shown = s.inbox();
    let first = format!("question server:{id}  o/server  Four?");
    assert!(shown.contains(&first), "{shown}");

    s.chat(&[(true, "yes, four", TYPED)]);
    let answer = ["answer", &format!("server:{id}"), "yes"];
    s.pass_on(&answer, "yes, four").unwrap();
    let ran = there(&limit);
    assert_eq!(ran["payload"]["said"]["question"].to_string(), id, "{ran}");
    assert!(!s.inbox().contains("Four?"));
}

#[test]
fn a_lost_reply_for_a_queued_item_there_is_safe_to_run_again() {
    let s = Setup::new(BOTH);
    let create = ["work", "create", "--title=t", "--source=github"];
    s.on(
        "server",
        &[&create[..], &["--source-id=o/server#2"]].concat(),
    );
    let ask = [&["ask", "--work=2"], &ASK[2..], &["Keep it?"]].concat();
    let there = format!("server:{}", s.on("server", &ask)["data"]["event_id"]);
    let answer = ["answer", &there, "Yes"];
    s.chat(&[(true, "keep it", TYPED)]);
    let real = std::fs::read_to_string(s.path("server/chaperone.body")).unwrap();
    let lost = "case $1 in answer) exec >/dev/null;; esac";
    s.script("server/chaperone", &format!("{lost}\n{real}"));
    let (_, why) = s.pass_on(&answer, "keep it").unwrap_err();
    assert!(why.contains("run the same again"), "{why}");
    s.script("server/chaperone", &real);
    let again = s.pass_on(&answer, "keep it").unwrap();
    assert_eq!(again["replayed"], true, "{again}");
    assert_eq!(s.answers_there().len(), 1);
}

#[test]
fn words_that_do_not_answer_a_question_there_are_never_sent() {
    let s = Setup::new(BOTH);
    let id = s.ask("server", "Keep it?");
    let (there, none) = (format!("server:{id}"), format!("server:{}", id + 100));
    let refused = |id: &str, words: &str, why: &str| {
        let (code, said) = s.pass_on(&["answer", id, "Yes"], words).unwrap_err();
        assert!(said.contains(why), "{said}");
        let told = s.told_there();
        assert!(
            !told.contains("'take'") && !told.contains("chaperone 'answer'"),
            "{told}"
        );
        assert!(s.answers_there().is_empty());
        code
    };
    s.chat(&[(true, "keep it", "2020-01-01T00:01:00.000Z")]);
    refused(&there, "drop it", "no message the owner typed");
    refused(&there, "keep it", "before there was this to approve");
    s.chat(&[(true, "keep it", TYPED)]);
    refused(&none, "keep it", "not found");
    s.down(true);
    let code = refused(&there, "keep it", "server did not answer");
    assert_eq!(code, "runtime_unavailable");
    s.down(false);
    let overrule = s.pass_on(&["overrule", &there, "Yes"], "keep it");
    assert!(overrule.unwrap_err().1.contains("not found"));
}

#[test]
fn a_one_way_question_there_takes_a_second_yes_here() {
    let s = Setup::new(BOTH);
    let asked = [&ASK[..3], &["--reason=question.one_way"], &ASK[4..]].concat();
    let asked = s.on("server", &[&asked[..], &["Drop it?"]].concat());
    let there = format!("server:{}", asked["data"]["event_id"]);
    let answer = ["answer", &there, "yes"];
    let first = (true, "yes", TYPED);
    s.chat(&[first]);
    let (_, why) = s.pass_on(&answer, "yes").unwrap_err();
    assert!(why.contains("takes a second yes"), "{why}");
    let sure = (false, "Sure?", "2099-01-01T00:02:00.000Z");
    s.chat(&[first, sure, (true, "sure", "2099-01-01T00:03:00.000Z")]);
    s.pass_on(&answer, "sure").unwrap();
    assert_eq!(s.answers_there().len(), 1);
}

#[test]
fn an_older_chaperone_there_answers_nothing() {
    let s = Setup::new(BOTH);
    let there = format!("server:{}", s.ask("server", "Keep it?"));
    s.chat(&[(true, "keep it", TYPED)]);
    let error = json!({"ok": false, "error": {"code": "usage",
        "message": "error: unrecognized subcommand 'yes'"}});
    let error = error.to_string().replace('\'', "'\\''");
    let db = s.path("server/ledger.db").display().to_string();
    let older = format!(
        "case $1 in yes) echo '{error}' >&2; exit 2;; esac
         exec '{BIN}' --db {db} \"$@\""
    );
    s.script("server/chaperone", &older);
    let (_, why) = s
        .pass_on(&["answer", &there, "Yes"], "keep it")
        .unwrap_err();
    assert!(why.contains("update chaperone on server"), "{why}");
    assert!(s.answers_there().is_empty());
}

#[test]
fn the_machine_asked_checks_the_words_against_its_own_question() {
    let s = Setup::new(BOTH);
    let id = s.ask("server", "Keep it?").to_string();
    let take = |link: bool, act: &str, typed_at: &str| {
        let said = json!({"words": "keep it", "act": act, "typed_at": typed_at,
            "agent": "a", "session": "s", "machine": "laptop"});
        let given = json!({"to": "server", "act": act, "said": said, "terms": {}});
        let told = json!({"sync": {"machine": "laptop", "views": [], "backs": []}, "input": given});
        std::fs::write(s.path("said"), told.to_string()).unwrap();
        let args = ["yes", "take", "--", "answer", "--", &id, "Yes"];
        let mut cmd = s.command("server", "", &args);
        for var in common::SESSION {
            cmd.env_remove(var);
        }
        cmd.envs(link.then_some(("CHAPERONE_LOCAL", "1")));
        cmd.stdin(std::fs::File::open(s.path("said")).unwrap());
        let out = cmd.output().unwrap();
        (out.status.success(), String::from_utf8(out.stderr).unwrap())
    };
    let act = format!("the answer \"Yes\" to question {id}, by `answer {id} Yes`");
    let old = "2020-01-01T00:01:00.000Z";
    for (link, act, at, why) in [
        (false, &*act, TYPED, "only another machine's chaperone"),
        (
            true,
            "the answer to another",
            TYPED,
            "was to something else",
        ),
        (true, &act, old, "before there was this to approve"),
    ] {
        let (ok, err) = take(link, act, at);
        assert!(!ok && err.contains(why), "{err}");
    }
    let (ok, err) = take(true, &act, TYPED);
    assert!(ok, "{err}");
    assert!(s.answers_there().is_empty());
}

#[test]
fn an_unnamed_answer_over_ssh_is_not_the_owners() {
    let s = Setup::new(BOTH);
    let db = s.path("server/ledger.db").display().to_string();
    let answer = |ssh: bool, link: bool, terminal: bool| {
        let question = format!("Keep it, {ssh} {link} {terminal}?");
        let id = s.ask("server", &question).to_string();
        let args = ["--db", &db, "answer", &id, "Yes"];
        let mut cmd = match terminal {
            true => common::in_terminal(BIN, &args),
            false => Command::new(BIN),
        };
        if !terminal {
            cmd.args(args).stdin(std::process::Stdio::null());
        }
        for var in common::SESSION.into_iter().chain(["CHAPERONE_LOCAL"]) {
            cmd.env_remove(var);
        }
        cmd.envs(ssh.then_some(("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22")));
        cmd.envs(link.then_some(("CHAPERONE_LOCAL", "1")));
        let out = cmd.output().unwrap();
        String::from_utf8([out.stdout, out.stderr].concat()).unwrap()
    };
    let said = answer(true, false, false);
    assert!(said.contains("came over ssh with no name"), "{said}");
    assert!(s.answers_there().is_empty());
    for (n, (ssh, link, terminal)) in [
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ]
    .into_iter()
    .enumerate()
    {
        let said = answer(ssh, link, terminal);
        assert_eq!(s.answers_there().len(), n + 1, "{said}");
    }
}

impl Setup {
    fn nameless(&self, on: &str, terminal: bool, envs: &[(&str, &str)], args: &[&str]) -> String {
        let db = self.path(on).join("ledger.db").display().to_string();
        let args = [&["--db", &db], args].concat();
        let mut cmd = match terminal {
            true => common::in_terminal(BIN, &args),
            false => Command::new(BIN),
        };
        if !terminal {
            cmd.args(&args).stdin(std::process::Stdio::null());
        }
        for var in common::SESSION.into_iter().chain(["CHAPERONE_LOCAL"]) {
            cmd.env_remove(var);
        }
        let path = std::env::var("PATH").unwrap();
        cmd.env("PATH", format!("{}:{path}", self.dir.path().display()))
            .env("CHAPERONE_START_WAIT", "1");
        let out = cmd.envs(envs.iter().copied()).output().unwrap();
        String::from_utf8([out.stdout, out.stderr].concat()).unwrap()
    }

    fn events(&self, machine: &str) -> i64 {
        let db = rusqlite::Connection::open(self.path(machine).join("ledger.db")).unwrap();
        let sql = "SELECT count(*) FROM events";
        db.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

const SSH: (&str, &str) = ("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22");

#[test]
fn no_command_of_the_owners_runs_for_a_nameless_call_over_ssh() {
    let s = Setup::new(BOTH);
    let d = s.dir.path().display().to_string();
    s.script("gh", &format!("echo x >> {d}/gh.log; exit 1"));
    let id = s.ask("server", "Keep it?").to_string();
    s.on("server", &["queue", "add", "o/server#5"]);
    let commands: [(&str, &[&str]); 17] = [
        ("bots run", &["bots", "run", "checks", "--repo=o/server"]),
        ("answer", &["answer", &id, "Yes"]),
        ("overrule", &["overrule", "1", "No"]),
        ("merge", &["merge", "--work=1"]),
        ("step", &["step", "done", "o/server#9", "s"]),
        ("orchestrate", &["orchestrate", "--repo=o/server"]),
        ("draft", &["draft", "--repo=o/server", "--start", "Do it"]),
        ("work merged", &["work", "merged", "1", "--pr=o/server#9"]),
        ("work go-on", &["work", "go-on", "1"]),
        ("queue add", &["queue", "add", "o/server#6"]),
        ("queue direct", &["queue", "direct", "o/server#5"]),
        ("queue move", &["queue", "move", "o/server#5", "--last"]),
        ("queue limit", &["queue", "limit", "3"]),
        ("queue level", &["queue", "level", "off", "o/server"]),
        ("queue pause", &["queue", "pause"]),
        ("queue resume", &["queue", "resume"]),
        ("queue remove", &["queue", "remove", "o/server#5"]),
    ];
    let _ = std::fs::remove_file(s.path("gh.log"));
    let before = s.events("server");
    for (name, args) in commands {
        let said = s.nameless("server", false, &[SSH], args);
        let why = format!("`{name}` came over ssh with no name");
        assert!(said.contains(&why), "{name}: {said}");
        let takes_words = [
            "bots run",
            "answer",
            "overrule",
            "merge",
            "step",
            "work merged",
            "work go-on",
            "queue direct",
            "queue limit",
            "queue level",
        ];
        assert_eq!(
            said.contains("--said"),
            takes_words.contains(&name),
            "{said}"
        );
    }
    assert_eq!(s.events("server"), before);
    assert!(!s.path("gh.log").exists());

    let named = [SSH, ("DAISY_AGENT", "ana"), ("DAISY_SESSION", "s")];
    let link = [SSH, ("CHAPERONE_LOCAL", "1")];
    for (terminal, envs) in [(false, &named[..]), (false, &link), (true, &[SSH])] {
        for (name, args) in commands {
            let said = s.nameless("server", terminal, envs, args);
            assert!(!said.contains("came over ssh"), "{name}: {said}");
        }
    }
    assert!(s.events("server") > before);
}

#[test]
fn a_nameless_call_over_ssh_is_not_sent_on_to_another_machine() {
    let s = Setup::new(BOTH);
    let there = format!("server:{}", s.ask("server", "Keep it?"));
    let (calls, before) = (s.calls(), s.events("server"));
    let commands: [&[&str]; 4] = [
        &["queue", "--machine=server", "limit", "3"],
        &["merge", "--machine=server", "--work=1"],
        &["answer", &there, "Yes"],
        &["overrule", &there, "No"],
    ];
    for args in commands {
        let said = s.nameless("laptop", false, &[SSH], args);
        assert!(said.contains("came over ssh with no name"), "{said}");
    }
    assert_eq!((s.calls(), s.events("server")), (calls, before));
    let said = s.nameless("laptop", true, &[SSH], commands[0]);
    assert!(said.contains("queue.limited"), "{said}");
}

#[test]
fn the_timers_run_needs_no_name() {
    let s = Setup::new(BOTH);
    for envs in [&[][..], &[SSH]] {
        let said = s.nameless("server", false, envs, &["queue", "run"]);
        assert!(said.contains("\"ok\": true"), "{said}");
    }
}

#[test]
fn an_answer_that_may_be_stored_there_is_shown_on_the_repeat() {
    let s = Setup::new(BOTH);
    let id = s.ask("server", "Keep it?");
    let there = format!("server:{id}");
    let answer = ["answer", &there, "Keep the table"];
    s.chat(&[(true, "nah, keep that tabel", TYPED)]);
    std::fs::write(s.path("cut"), "").unwrap();
    let typed = s.refused(&["overrule", &there, "No"]).2;
    assert!(
        typed.contains("The overrule may be stored there"),
        "{typed}"
    );
    let real = std::fs::read_to_string(s.path("server/chaperone.body")).unwrap();
    std::fs::remove_file(s.path("cut")).unwrap();
    let lost = "case $1 in answer) exec >/dev/null;; esac";
    s.script("server/chaperone", &format!("{lost}\n{real}"));
    let (_, why) = s.pass_on(&answer, "keep that tabel").unwrap_err();
    assert!(
        why.contains("The answer may be stored there: run the same again"),
        "{why}"
    );
    s.script("server/chaperone", &real);

    let ledger = Ledger::open(&s.path("server/ledger.db")).unwrap();
    let lane = Actor {
        agent: Some("lane".into()),
        session: Some("lane".into()),
    };
    assert_eq!(ledger.answers_read(&lane, 1, None).unwrap().len(), 1);
    let again = s.pass_on(&answer, "keep that tabel").unwrap();
    assert_eq!(again["replayed"], true, "{again}");
    let other = ["answer", &there, "Drop it"];
    let (_, why) = s.pass_on(&other, "keep that tabel").unwrap_err();
    assert!(
        why.contains("already answered, by the owner at") && why.contains(": Keep the table"),
        "{why}"
    );
    let never = format!("server:{}", id + 100);
    let (_, why) = s
        .pass_on(&["answer", &never, "Yes"], "keep that tabel")
        .unwrap_err();
    assert!(why.contains("not found"), "{why}");

    let own = s.ask("server", "And here?").to_string();
    let out = s.run("server", "owner", &["answer", &own, "Yes"]);
    assert!(out.status.success(), "{out:?}");
    let page = s.run("laptop", "owner", &["lane", "1", "--machine=server"]);
    let page = String::from_utf8(page.stdout).unwrap();
    let passed =
        "  answer: Keep the table\n  the owner's words, checked on laptop: keep that tabel\n";
    assert!(page.contains(passed), "{page}");
    assert_eq!(page.matches("the owner's words").count(), 1, "{page}");

    let mut older = s.on("server", &["lane", "1", "--format=json"]);
    for q in older["data"]["questions"].as_array_mut().unwrap() {
        q.as_object_mut().unwrap().remove("said").unwrap();
    }
    std::fs::write(s.path("older"), older.to_string()).unwrap();
    let print = format!("cat {}", s.path("older").display());
    s.script("server/chaperone", &print);
    let page = s.run("laptop", "owner", &["lane", "1", "--machine=server"]);
    let page = String::from_utf8(page.stdout).unwrap();
    assert!(page.contains("  answer: Keep the table\n"), "{page}");
}

#[test]
fn an_issues_text_reaches_another_machine_on_stdin_alone() {
    let s = Setup::new(&format!("{BOTH}[repos]\n'o/r' = ['server']\n"));
    s.script(
        "daisy",
        r#"echo '{"ok":true,"data":{"title":"its title","body":"its text"}}'"#,
    );
    let add = ["queue", "--machine=server", "add", "CORE-7", "--repo=o/r"];
    assert_eq!(s.on("laptop", &add)["data"]["no_text"], Value::Null);
    let given = [&add[..3], &["CORE-8", "--repo=o/r", "--title", "a title"]].concat();
    s.on("laptop", &given);
    let calls = std::fs::read_to_string(s.path("calls")).unwrap();
    assert!(
        !calls.contains("its t") && !calls.contains("a title"),
        "{calls}"
    );
    let items = s.on("server", &["queue", "list"])["data"]["items"].take();
    assert_eq!(items[0]["title"], "its title");
    assert_eq!(items[1]["title"], "a title");
    let ledger = Ledger::open(&s.path("server/ledger.db")).unwrap();
    let text = ledger.queue_text("CORE-7").unwrap().unwrap();
    assert_eq!(text.body.as_deref(), Some("its text"));

    let older = "error: unexpected argument '--source-text-stdin' found";
    let error = json!({"ok": false, "error": {"code": "usage", "message": older}});
    s.script(
        "server/chaperone",
        &format!(
            "echo '{}' >&2; exit 2",
            error.to_string().replace('\'', "'\\''")
        ),
    );
    let (_, _, why) = s.refused(&[&add[..3], &["CORE-9", "--repo=o/r"]].concat());
    assert!(why.contains("update chaperone on server"), "{why}");
    let older = json!({"ok": false, "error": {"code": "usage",
        "message": "error: unexpected argument '--reason' found"}});
    let older = older.to_string().replace('\'', "'\\''");
    s.script("server/chaperone", &format!("echo '{older}' >&2; exit 2"));
    for key in ["CORE-9", "o/r#9"] {
        let (_, _, why) = s.refused(&[&add[..3], &[key, "--repo=o/r", "--reason=w"]].concat());
        assert!(why.contains("update chaperone on server"), "{why}");
        assert!(why.contains("nothing was queued"), "{why}");
    }
    std::fs::remove_file(s.path("daisy")).unwrap();
    let answer = json!({"ok": true, "data": {"payload": {"key": "CORE-9", "repo": "o/r"}}});
    s.script("server/chaperone", &format!("echo '{answer}'"));
    let added = s.on("laptop", &[&add[..3], &["CORE-9", "--repo=o/r"]].concat());
    let why = added["data"]["no_text"].to_string();
    assert!(
        why.contains("chaperone queue --machine server add CORE-9"),
        "{why}"
    );
}

fn merged_lanes(s: &Setup, machine: &str, day: &str, minutes_to_merge: &[i64]) {
    let db = rusqlite::Connection::open(s.path(machine).join("ledger.db")).unwrap();
    for min in minutes_to_merge {
        let at = |min: i64| format!("{day}T20:{min:02}:00.000Z");
        let sql =
            "INSERT INTO lanes (title, source, source_id, repo_slug, kind, pr_flow, pipeline_id,
                status, head_event_id, created_at, updated_at)
            VALUES ('t', 'github', ?2, 'o/r', 'code', 'pr', 'lean6', 'done', 0, ?1, ?1)";
        db.execute(sql, [&at(0), &format!("o/{machine}#{min}")])
            .unwrap();
        let lane = db.last_insert_rowid();
        let pr = format!("o/r#{lane}");
        let ready = json!({"handoff": {"ready": true}, "changed": {"status": {"to": "review"},
            "pr_ref": {"to": pr}}});
        let merged = json!({"pr": pr, "head_sha": "a", "merged_at": at(*min)});
        for (at, kind, payload) in [
            (
                at(0),
                "lane.claimed",
                json!({"changed": {"status": {"to": "claimed"}}}),
            ),
            (at(*min), "lane.handed_off", ready),
            (at(*min), "pr.merged", merged),
        ] {
            let sql = "INSERT INTO events (lane_id, kind, actor_session, payload_json, at)
                VALUES (?1, ?2, 's', ?3, ?4)";
            db.execute(sql, rusqlite::params![lane, kind, payload.to_string(), at])
                .unwrap();
        }
    }
}

/// The merged lanes, the PRs and the server's `source_freshness`.
fn daily(s: &Setup) -> (Value, Value, Value) {
    let mut out = s.on("laptop", &["stats", "--daily"]);
    let read = out["meta"]["source_freshness"]["machines"]["server"].take();
    let data = &mut out["data"];
    let lanes = data["total"]["week"]["now"]["merged"]["lanes"].take();
    (lanes, data["prs"].take(), read)
}

#[test]
fn the_daily_numbers_keep_those_last_read_of_a_machine_and_wait_for_none() {
    let s = Setup::new(BOTH);
    let db = rusqlite::Connection::open_in_memory().unwrap();
    let sql = "SELECT date('now', '-2 days')";
    let day: String = db.query_row(sql, [], |r| r.get(0)).unwrap();
    merged_lanes(&s, "laptop", &day, &[10]);
    merged_lanes(&s, "server", &day, &[20, 30]);
    std::fs::write(s.path("hang"), "").unwrap();
    let (lanes, _, read) = daily(&s);
    assert_eq!(lanes, json!([2]));
    assert_eq!(
        read,
        json!({"status": "kept", "error": null, "age_secs": null})
    );
    std::fs::remove_file(s.path("hang")).unwrap();
    let all = json!([2, "server:2", "server:3"]);
    until("its numbers", &|| daily(&s).0 == all);

    s.down(true);
    until("why it was not read", &|| daily(&s).2["status"] == "error");
    let (lanes, prs, read) = daily(&s);
    assert_eq!(lanes, all);
    assert!(read["error"].as_str().unwrap().contains("no route"));
    assert!(read["age_secs"].is_u64() && prs[1]["age_secs"].is_u64());
    assert_eq!(
        [&prs[0]["machine"], &prs[1]["machine"]],
        ["laptop", "server"]
    );

    s.down(false);
    let usage = r#"{"ok": false, "error": {"code": "usage", "message": "unexpected --rows"}}"#;
    s.script("server/chaperone", &format!("echo '{usage}' >&2; exit 2"));
    until("that it is too old", &|| {
        let why = daily(&s).2["error"].take();
        why == "server: unexpected --rows"
    });
    assert_eq!(daily(&s).0, all);
}

fn report(s: &Setup) -> (Value, String) {
    let day = ["report", "--day=2026-06-10"];
    let run = |args: &[&str]| {
        let out = s
            .command("laptop", "owner", args)
            .env("TZ", "UTC")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let json = run(&[&day[..], &["--format=json"]].concat());
    let mut json: Value = serde_json::from_str(&json).unwrap();
    (json["data"].take(), run(&day))
}

#[test]
fn a_report_is_over_the_lanes_of_every_machine() {
    let s = Setup::new(BOTH);
    let nine_hours_ahead = format!(
        "TZ=XYZ-9 exec '{BIN}' --db {}/ledger.db \"$@\"",
        s.path("server").display()
    );
    s.script("server/chaperone", &nine_hours_ahead);
    merged_lanes(&s, "laptop", "2026-06-10", &[10]);
    merged_lanes(&s, "server", "2026-06-10", &[20, 30, 40]);
    merged_lanes(&s, "server", "2026-06-09", &[12]);
    let (r, page) = report(&s);
    assert_eq!(
        (&r["machines"], &r["not_read"]),
        (&json!(["laptop", "server"]), &json!([]))
    );
    let silence = &r["times"]["longest_silence_min"];
    assert_eq!(
        (&silence["median"], &silence["worst"]),
        (&json!(25.0), &json!(40.0))
    );
    assert_eq!(silence["compared"]["median"]["day_before"], 12.0);
    assert!(
        page.contains("server:o/server#40  (4 of 4 known)"),
        "{page}"
    );
    assert!(page.contains("Machines: laptop, server\n"), "{page}");
}

#[test]
fn an_older_machines_merges_of_the_base_are_not_known() {
    let s = Setup::new(BOTH);
    let db = s.path("server").join("ledger.db");
    let old = format!(
        "'{BIN}' --db {} \"$@\" | sed -E 's/\"base_merges\": ?[0-9]+,?//g'",
        db.display()
    );
    s.script("server/chaperone", &old);
    merged_lanes(&s, "laptop", "2026-06-10", &[10]);
    merged_lanes(&s, "server", "2026-06-10", &[20, 30]);
    let (r, page) = report(&s);
    assert_eq!(
        (&r["counts"]["lanes"], &r["base_merges"]["known"]),
        (&json!(3), &json!(1))
    );
    assert!(page.contains("(1 of 3 known)"), "{page}");
}

#[test]
fn commands_are_summed_over_machines_and_compared_when_the_same_ones_counted() {
    let s = Setup::new(BOTH);
    let count = |machine: &str, day: &str, count: u64| {
        let dir = s.path(machine).join("ledger.db.counts");
        std::fs::create_dir_all(&dir).unwrap();
        let row = json!({"hour": 9, "command": "work get", "code": "not_found", "reason": "a", "count": count});
        let slow = json!({"hour": 9, "command": "verify", "count": 1, "longest_ms": count * 1000, "total_ms": count * 1000});
        let day_of = json!({"failed": [row], "slow": [slow]}).to_string();
        std::fs::write(dir.join(format!("2026-06-{day}.json")), day_of).unwrap();
    };
    for day in ["08", "09", "10"] {
        count("laptop", day, 3);
    }
    count("server", "10", 40);
    let r = report(&s).0;
    assert_eq!(r["refused"][0]["count"], 43);
    assert_eq!(
        r["refused"][0]["compared"]["count"]["day_before"],
        Value::Null
    );
    let slow = &r["slow_commands"][0];
    assert_eq!(
        (&slow["longest_ms"], &slow["total_ms"]),
        (&json!(40_000), &json!(43_000))
    );
    count("server", "08", 1);
    count("server", "09", 1);
    let r = report(&s).0;
    let compared = &r["refused"][0]["compared"]["count"];
    assert_eq!(
        (&compared["day_before"], &compared["worse"]),
        (&json!(4.0), &json!(true))
    );
}

#[test]
fn a_machine_a_report_cannot_read_is_named() {
    let s = Setup::new(BOTH);
    merged_lanes(&s, "laptop", "2026-06-10", &[10]);
    merged_lanes(&s, "server", "2026-06-10", &[20]);
    let usage = r#"{"ok": false, "error": {"code": "usage", "message": "unexpected argument"}}"#;
    let update = "server: its chaperone has no such report: update chaperone there";
    s.down(true);
    let mut expected = "server did not answer: no route";
    for there in [
        None,
        Some(format!("echo '{usage}' >&2; exit 2")),
        Some(r#"echo '{"ok": true, "data": {"days": [{"lanes": []}]}}'"#.to_string()),
    ] {
        if let Some(there) = there {
            s.script("server/chaperone", &there);
        }
        let (r, page) = report(&s);
        assert_eq!(
            r["not_read"],
            json!([{"machine": "server", "why": expected}])
        );
        assert_eq!(
            (&r["machines"], &r["counts"]["lanes"]),
            (&json!(["laptop"]), &json!(1))
        );
        let line = format!("NOT READ, in no number here: {expected}\n");
        assert!(page.contains(&line), "{page}");
        if expected != update {
            s.down(false);
            expected = update;
        }
    }
}

#[test]
fn a_merge_queue_is_read_once_for_the_lanes_of_both_machines() {
    let s = Setup::new(BOTH);
    for (machine, pr) in [("laptop", "o/r#1"), ("server", "o/r#2")] {
        let ledger = s.path(machine).join("ledger.db");
        let conn = rusqlite::Connection::open(ledger).unwrap();
        let set = "UPDATE lanes SET repo_slug = 'o/r', pr_ref = ?1";
        conn.execute(set, [pr]).unwrap();
    }
    s.on("laptop", &["lanes", "--live"]);
    let entry = |n: i64| {
        json!({"position": n, "state": "QUEUED", "enqueuedAt": "2026-01-01T00:00:00Z",
            "pullRequest": {"number": n, "title": "t", "author": null}})
    };
    let entries = json!({"totalCount": 2, "nodes": [entry(1), entry(2)], "pageInfo": {}});
    let answer = json!({"data": {"p": {"mergeQueue": {"entries": entries}}}});
    let asked = s.path("asked");
    s.script(
        "gh",
        &format!("echo x >> {}\necho '{answer}'", asked.display()),
    );
    for _ in 0..2 {
        let said = s.on("laptop", &["lanes", "--merge-queue", "--format=json"]);
        let rows = said["data"]["items"].as_array().unwrap().iter();
        let lanes: Vec<_> = rows
            .map(|r| json!([r["key"], r["machine"], r["own"]]))
            .collect();
        let both = json!([
            ["o/laptop#1", "laptop", true],
            ["o/server#1", "server", true]
        ]);
        assert_eq!(json!(lanes), both);
    }
    assert_eq!(std::fs::read_to_string(asked).unwrap(), "x\n");
}

/// (case old-machine)
#[test]
fn a_machine_too_old_for_full_send_is_named() {
    let s = Setup::new(&format!("{BOTH}[repos]\n'o/r' = ['server']\n"));
    let on = ["queue", "--machine=server", "full-send", "on", "o/server#1"];
    let add = ["queue", "--machine=server", "add", "o/r#5", "--full-send"];
    let owner = |args: &[&str]| {
        let out = s.run("laptop", "owner", args);
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        (out.status.success(), said)
    };
    let (ok, said) = owner(&on);
    assert!(ok, "{said}");
    let (ok, said) = owner(&add);
    assert!(ok, "{said}");
    let items = s.on("server", &["queue", "list"])["data"]["items"].take();
    assert_eq!(items[0]["full_send"]["by"], "owner", "{items}");

    let before = s.events("server");
    for (args, message) in [
        (on, "error: unrecognized subcommand 'full-send'"),
        (add, "error: unexpected argument '--full-send' found"),
    ] {
        let error = json!({"ok": false, "error": {"code": "usage", "message": message}});
        let error = error.to_string().replace('\'', "'\\''");
        s.script("server/chaperone", &format!("echo '{error}' >&2; exit 2"));
        let (ok, said) = owner(&args);
        assert!(!ok && said.contains("update chaperone on server"), "{said}");
        assert!(said.contains("too old to take full send"), "{said}");
    }
    assert_eq!(s.events("server"), before);
}

const KEPT_THERE: &str = "[repos]\n'o/r' = ['laptop', 'server']\n";

impl Setup {
    /// What `decision list` shows on `machine`, each as `<machine>:<id> <what>`, and how the server was read.
    fn decided(&self, machine: &str, args: &[&str]) -> (Vec<String>, Value) {
        let mut out = self.on(machine, &[&["decision", "list"], args].concat());
        let rows = out["data"]["items"].as_array().unwrap().iter();
        let text = |v: &Value| v.as_str().unwrap().to_string();
        let row = |d: &Value| format!("{}:{} {}", text(&d["machine"]), d["id"], text(&d["what"]));
        let rows = rows.map(row).collect();
        let read = out["meta"]["source_freshness"]["machines"]["server"].take();
        (rows, read)
    }

    fn decide(&self, machine: &str, args: &[&str]) -> String {
        let out = self.run(machine, "owner", &[&["decision"], args].concat());
        assert!(out.status.success(), "{args:?}: {out:?}");
        let done: Value = serde_json::from_slice(&out.stdout).unwrap();
        let on = done["data"]["machine"].as_str().unwrap();
        format!("{on}:{}", done["data"]["event_id"])
    }
}

#[test]
fn a_decision_made_on_one_machine_is_there_on_the_other() {
    let s = Setup::shared("");
    s.config("laptop", &format!("{BOTH}{KEPT_THERE}"));
    let checkout = s.path("checkout").display().to_string();
    let text = "it's $HOME; `id`";
    let ours = s.decide(
        "laptop",
        &["add", text, "--why=-y", &format!("--repo={checkout}")],
    );
    let every = s.decide("laptop", &["add", "every", "--why=y", "--all-repos"]);
    let own = s.decide("laptop", &["add", "own", "--why=y", "--repo=o/laptop"]);
    let there = s.decide("server", &["add", "there", "--why=y", "--repo=O/R"]);
    let there = there.replace("local:", "server:");
    assert!(ours.starts_with("server:") && every.starts_with("server:"));
    assert!(own.starts_with("laptop:"), "{own}");

    let row = |id: &str, what: &str| format!("{id} {what}");
    let all = [
        row(&there, "there"),
        row(&own, "own"),
        row(&every, "every"),
        row(&ours, text),
    ];
    assert_eq!(s.decided("laptop", &["--live"]).0, all);
    let of_repo = [&all[0], &all[2], &all[3]].map(String::as_str);
    assert_eq!(s.decided("laptop", &["--live", "--repo=o/r"]).0, of_repo);
    let on_server = s.decided("server", &[]).0;
    assert_eq!(on_server.len(), 3, "{on_server:?}");

    let new = s.decide("laptop", &["replace", &ours, "ours now", "--why=y"]);
    assert!(new.starts_with("server:"), "{new}");
    s.decide("laptop", &["withdraw", &every]);
    s.decide("laptop", &["withdraw", &own]);
    let left = [row(&new, "ours now"), row(&there, "there")];
    assert_eq!(s.decided("laptop", &["--live"]).0, left);
    assert_eq!(s.decided("laptop", &["--live", "--all"]).0.len(), 5);
    let (_, code, why) = s.refused(&["decision", "withdraw", &every]);
    assert!(
        code == "invalid_input" && why.starts_with("server: "),
        "{why}"
    );
    let (_, code, _) = s.refused(&["decision", "withdraw", "moon:1"]);
    assert_eq!(code, "invalid_input");
}

/// (cases never read, failed read)
#[test]
fn a_machine_that_does_not_answer_is_named_and_takes_no_decision() {
    let s = Setup::new(&format!(
        "{BOTH}[repos]\n'o/laptop' = ['laptop', 'server']\n"
    ));
    let lane = || s.on("laptop", &["work", "get", "1"])["data"]["owner_decisions"].take();
    let brief = || {
        let brief = s.on("laptop", &["brief", "--repo=o/laptop", "--json"]);
        brief["data"]["owner_decided"].clone()
    };
    s.down(true);
    let (rows, read) = s.decided("laptop", &["--live"]);
    assert!(rows.is_empty() && read["error"].as_str().unwrap().contains("no route"));
    assert_eq!(lane()["newest"], json!([]));
    assert_eq!(lane()["machines"]["server"]["age_secs"], Value::Null);
    let never = brief()[0].as_str().unwrap().to_string();
    assert!(never.starts_with("server not read: ") && never.contains("never read"));

    s.down(false);
    let kept = s.decide("laptop", &["add", "kept", "--why=y", "--all-repos"]);
    s.on("laptop", &["queue", "run"]);
    let decided = brief();
    assert_eq!(decided[0], "server read under 1m ago");
    let line = decided[1].as_str().unwrap();
    assert!(line.starts_with(&format!("{kept}  ")), "{line}");
    let shown = lane();
    assert_eq!(shown["newest"][0]["machine"], "server");
    assert_eq!(shown["newest"][0]["what"], "kept");

    s.down(true);
    let before = (s.events("laptop"), s.events("server"));
    for args in [
        &["decision", "add", "lost", "--why=y", "--all-repos"][..],
        &["decision", "replace", &kept, "lost", "--why=y"],
        &["decision", "withdraw", &kept],
    ] {
        let (exit, code, why) = s.refused(args);
        assert_eq!((exit, code.as_str()), (5, "runtime_unavailable"));
        assert!(why.contains("server did not answer: no route"), "{why}");
        assert!(why.contains("may not be stored"), "{why}");
    }
    assert_eq!((s.events("laptop"), s.events("server")), before);
    let (rows, read) = s.decided("laptop", &["--live"]);
    assert_eq!(rows, [format!("{kept} kept")]);
    assert!(read["age_secs"].is_u64() && read["error"].as_str().unwrap().contains("no route"));
    assert_eq!(lane()["newest"][0]["what"], "kept");
    assert!(
        brief()[0]
            .as_str()
            .unwrap()
            .starts_with("server not read: ")
    );
}

#[test]
fn an_older_chaperone_there_stores_no_decision() {
    let s = Setup::new(BOTH);
    let before = (s.events("laptop"), s.events("server"));
    s.chat(&[(true, "tabs", TYPED)]);
    let add = ["decision", "add", "tabs", "--why=y", "--all-repos"];
    for message in [
        "error: unrecognized subcommand 'decision'",
        "error: unrecognized subcommand 'yes'",
    ] {
        let error = json!({"ok": false, "error": {"code": "usage", "message": message}});
        let error = error.to_string().replace('\'', "'\\''");
        let db = s.path("server/ledger.db").display().to_string();
        let older = format!(
            "case \"$*\" in yes*|*' add '*) echo '{error}' >&2; exit 2;; esac
             exec '{BIN}' --db {db} \"$@\""
        );
        s.script("server/chaperone", &older);
        for why in [s.refused(&add).2, s.pass_on(&add, "tabs").unwrap_err().1] {
            assert!(why.contains("update chaperone on server"), "{why}");
            let nothing = ["nothing was stored", "nothing was done"];
            assert!(nothing.iter().any(|n| why.contains(n)), "{why}");
        }
    }
    assert_eq!((s.events("laptop"), s.events("server")), before);
}

#[test]
fn the_owners_words_here_decide_there_once() {
    let s = Setup::shared("");
    s.config("laptop", &format!("{BOTH}{KEPT_THERE}"));
    let repo = format!("--repo={}", s.path("checkout").display());
    let add = |what| ["decision", "add", what, "--why=y", &repo];
    s.chat(&[(true, "use tabs", TYPED)]);
    let bare = s.run("laptop", "orchestrator", &add("tabs"));
    let bare = String::from_utf8(bare.stderr).unwrap();
    assert!(bare.contains("--said"), "{bare}");
    let (_, why) = s.pass_on(&add("tabs"), "use spaces").unwrap_err();
    assert!(why.contains("no message the owner typed"), "{why}");
    let told = s.told_there();
    assert!(
        !told.contains("'take'") && !told.contains("chaperone 'decision' 'add'"),
        "{told}"
    );

    let first = s.pass_on(&add("tabs"), "use tabs").unwrap();
    let said = &first["payload"]["said"];
    for (field, is) in [
        ("words", "use tabs"),
        ("machine", "laptop"),
        ("chat", "chat"),
    ] {
        assert_eq!(said[field], is, "{field}");
    }
    assert_eq!(first["payload"]["repo"], "o/r");
    assert!(!s.told_there().contains("use tabs"), "{}", s.told_there());

    let id = format!("server:{}", first["event_id"]);
    let replace = ["decision", "replace", &id, "spaces", "--why=y"];
    let second = s.pass_on(&replace, "use tabs").unwrap();
    let id = format!("server:{}", second["event_id"]);
    s.decide("laptop", &["withdraw", &id]);
    assert!(s.decided("server", &[]).0.is_empty());

    s.chat(&[(true, "use tabs", "2020-01-01T00:01:00.000Z")]);
    let (_, why) = s.pass_on(&add("tabs again"), "use tabs").unwrap_err();
    let ended = "before a decision there was replaced or withdrawn";
    assert!(why.contains(ended), "{why}");
    let (_, why) = s.pass_on(&add("tabs"), "use tabs").unwrap_err();
    assert!(why.contains("before there was this"), "{why}");
    assert!(s.decided("server", &[]).0.is_empty());
}

#[test]
fn the_owners_answer_here_decides_there() {
    let s = Setup::new(BOTH);
    let decision = ["decision", "add", "tabs", "--why=y", "--all-repos"];
    let ask = [&ASK[..], &["Tabs?", "--"], &decision].concat();
    let id = s.on("laptop", &ask)["data"]["event_id"].to_string();
    let run = || {
        let mut cmd = s.command("laptop", "lane", &decision);
        cmd.env("CHAPERONE_WORK", "1").output().unwrap()
    };
    assert!(!run().status.success());
    let db = s.path("laptop/ledger.db").display().to_string();
    let mut cmd = common::in_terminal(BIN, &["--db", &db, "answer", &id, "yes"]);
    for var in common::SESSION.into_iter().chain(["CHAPERONE_LOCAL"]) {
        cmd.env_remove(var);
    }
    let path = std::env::var("PATH").unwrap();
    cmd.env("PATH", format!("{}:{path}", s.dir.path().display()));
    assert!(cmd.output().unwrap().status.success());
    let out = run();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(s.decided("server", &[]).0.len(), 1);
    assert!(!run().status.success());
    assert_eq!(s.decided("server", &[]).0.len(), 1);
}

#[test]
fn old_words_bring_back_no_decision_that_ended_on_the_other_machine() {
    let s = Setup::new(BOTH);
    let own = ["decision", "add", "own", "--why=y", "--repo=o/laptop"];
    let every = ["decision", "add", "every", "--why=y", "--all-repos"];
    let ended = "before a decision there was replaced or withdrawn";
    s.chat(&[(true, "ok", "2020-01-01T00:01:00.000Z")]);
    let there = s.decide("laptop", &every[1..]);
    s.decide("laptop", &["withdraw", &there]);
    let (_, why) = s.pass_on(&own, "ok").unwrap_err();
    assert!(why.contains(ended), "{why}");

    let s = Setup::new(BOTH);
    s.chat(&[(true, "ok", "2020-01-01T00:01:00.000Z")]);
    let here = s.decide("laptop", &own[1..]);
    let id = here.trim_start_matches("laptop:");
    s.decide("laptop", &["withdraw", id]);
    let (_, why) = s.pass_on(&every, "ok").unwrap_err();
    assert!(why.contains(ended), "{why}");
    s.chat(&[(true, "ok", TYPED)]);
    s.down(true);
    let (_, why) = s.pass_on(&own, "ok").unwrap_err();
    assert!(why.contains("server not read: "), "{why}");
    s.down(false);
    s.pass_on(&own, "ok").unwrap();
}

/// `TYPED` is far ahead of the server's clock.
#[test]
fn one_yes_decides_there_once_whatever_the_clocks_say() {
    let s = Setup::new(BOTH);
    let add = ["decision", "add", "tabs", "--why=y", "--all-repos"];
    s.chat(&[(true, "tabs", TYPED)]);
    s.pass_on(&add, "tabs").unwrap();
    let (_, why) = s.pass_on(&add, "tabs").unwrap_err();
    assert!(why.contains("already used"), "{why}");
    assert_eq!(s.decided("server", &[]).0.len(), 1);
}

#[test]
fn a_decision_here_is_not_replaced_where_the_other_machine_would_miss_it() {
    let s = Setup::new("machine = 'laptop'\n");
    let old = s.decide("laptop", &["add", "tabs", "--why=y", "--all-repos"]);
    let id = old.trim_start_matches("laptop:");
    s.config("laptop", BOTH);
    let (_, code, why) = s.refused(&["decision", "replace", id, "spaces", "--why=y"]);
    assert!(
        code == "invalid_input" && why.contains("decision add"),
        "{why}"
    );
    s.decide("laptop", &["add", "spaces", "--why=y", "--all-repos"]);
    s.decide("laptop", &["withdraw", id]);
    assert_eq!(s.decided("laptop", &["--live"]).0.len(), 1);
    assert_eq!(s.decided("server", &[]).0.len(), 1);
}

#[test]
fn a_machine_too_old_to_say_when_a_decision_ended_is_named() {
    let s = Setup::new(BOTH);
    let there = s.decide("laptop", &["add", "every", "--why=y", "--all-repos"]);
    s.decide("laptop", &["withdraw", &there]);
    let real = std::fs::read_to_string(s.path("server/chaperone.body")).unwrap();
    let real = real.replace("exec ", "");
    s.script(
        "server/chaperone",
        &format!("{} | grep -v '\"ended_'", real.trim()),
    );
    s.chat(&[(true, "ok", TYPED)]);
    let own = ["decision", "add", "own", "--why=y", "--repo=o/laptop"];
    let before = s.events("laptop");
    let (_, why) = s.pass_on(&own, "ok").unwrap_err();
    assert!(why.contains("update chaperone on server"), "{why}");
    assert_eq!(s.events("laptop"), before);
}

#[test]
fn a_github_issue_for_another_machine_is_read_there() {
    let s = Setup::new(&format!("{BOTH}[repos]\n'o/r' = ['server']\n"));
    let add = ["queue", "--machine=server", "add", "o/r#7"];
    let added = s.on("laptop", &add)["data"].take();
    let why = added["no_text"].as_str().unwrap();
    assert!(why.contains("its lane reads them again"), "{why}");
    let calls = std::fs::read_to_string(s.path("calls")).unwrap();
    assert!(!calls.contains("--source-text-stdin"), "{calls}");
    s.script("gh", r#"echo '{"title":"its title","body":"its text"}'"#);
    let added = s.on("laptop", &[&add[..3], &["o/r#8"]].concat());
    assert_eq!(added["data"]["no_text"], Value::Null);
    let ledger = Ledger::open(&s.path("server/ledger.db")).unwrap();
    let text = ledger.queue_text("o/r#8").unwrap().unwrap();
    assert_eq!(text.body.as_deref(), Some("its text"));
}

#[test]
fn a_ready_row_of_an_older_chaperone_says_it_has_no_card() {
    let s = Setup::new(BOTH);
    s.on(
        "server",
        &[
            "work",
            "update",
            "1",
            "--status=active",
            "--expected-updated-at",
            s.on("server", &["work", "get", "1"])["data"]["updated_at"]
                .as_str()
                .unwrap(),
        ],
    );
    let done = s.run("server", "owner", &["work", "ready", "1", "--yes"]);
    assert!(done.status.success(), "{done:?}");
    let row = |s: &Setup| {
        let inbox = s.on("laptop", &["inbox", "--live", "--json"]);
        let rows = inbox["data"]["items"].as_array().unwrap().clone();
        let mut ready = rows.into_iter().filter(|r| r["group"] == "ready");
        ready.next().unwrap()
    };
    let now = row(&s);
    assert!(now["card"]["problem"].is_string(), "{now}");
    assert_eq!(now["no_card"], Value::Null);

    let mut older = s.on("server", &["inbox", "--json"]);
    for r in older["data"]["items"].as_array_mut().unwrap() {
        r.as_object_mut().unwrap().remove("card");
    }
    std::fs::write(s.path("older"), older.to_string()).unwrap();
    s.script(
        "server/chaperone",
        &format!("cat '{}'", s.path("older").display()),
    );
    let said = row(&s)["no_card"].to_string();
    assert!(said.contains("is older, update it there"), "{said}");
    let text = s.run("laptop", "owner", &["inbox"]);
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("  note: no card: the chaperone"), "{text}");
}

#[test]
fn what_an_older_chaperone_wrote_says_so() {
    let s = Setup::new(BOTH);
    let ask = [&ASK[..], &["Cut it?"]].concat();
    s.on("server", &ask);
    let read = |args: &[&str]| s.on("laptop", args)["data"].take();
    let there = |rows: Value| -> Vec<Value> {
        let rows = rows["items"].as_array().unwrap().clone();
        let there = |r: &Value| r["machine"] == "server" && r["group"] != "repo";
        rows.into_iter().filter(there).collect()
    };
    let all = || {
        let mut rows = there(read(&["lanes", "--live"]));
        rows.extend(there(read(&["inbox", "--live", "--json"])));
        rows.push(read(&["lane", "1", "--machine=server", "--format=json"]));
        rows
    };
    let new = all();
    assert!(new.len() > 2, "{new:?}");
    assert!(
        new.iter()
            .all(|r| r["now"].is_string() && r["older"].is_null()),
        "{new:?}"
    );

    let strip = format!(
        "'{BIN}' --db '{}' \"$@\" | sed 's/\"now\":/\"then\":/g'",
        s.path("server/ledger.db").display()
    );
    s.script("server/chaperone", &strip);
    let old = all();
    assert_eq!(old.len(), new.len());
    let said = |r: &Value| r["older"].as_str().is_some_and(|o| o.contains("is older"));
    assert!(old.iter().all(said), "{old:?}");
}

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MOVED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const APPROVE_THERE: [&str; 3] = ["approve", "--machine=server", "--work=1"];
const MERGE_THERE: [&str; 3] = ["merge", "--machine=server", "--work=1"];

impl Setup {
    /// Lanes 1 and 2 on the server, ready with the PRs 1 and 2, whose CI passed.
    fn two_prs_there() -> Setup {
        let s = Setup::new(BOTH);
        let create = ["work", "create", "--title=t", "--source=github"];
        s.on(
            "server",
            &[&create[..], &["--source-id=o/server#2"]].concat(),
        );
        s.on("server", &["work", "claim", "2"]);
        for n in [1, 2] {
            s.hand_off_there(n, HEAD);
            s.verdict_of("server", n, HEAD);
            let ready = ["work", "ready", &n.to_string(), "--yes"];
            assert!(s.run("server", "owner", &ready).status.success());
            for state in ["OPEN", "MERGED"] {
                let pr = json!({"state": state, "headRefOid": HEAD,
                    "mergeCommit": {"oid": "e".repeat(40)}, "mergedAt": "2026-12-24T10:00:00Z",
                    "statusCheckRollup": [{"name": "test", "conclusion": "SUCCESS"}]});
                std::fs::write(s.path(&format!("{state}-{n}")), pr.to_string()).unwrap();
            }
        }
        let d = s.dir.path().display();
        let threads = json!({"data": {"p": {"pullRequest": {"state": "OPEN",
            "reviewThreads": {"totalCount": 0, "nodes": []}}}}});
        s.script(
            "gh",
            &format!(
                "case \"$*\" in *reviewThreads*) echo '{threads}'; exit;;\n\
                 *actions/runs*) echo '{{\"total\":0,\"runs\":[]}}'; exit;; esac\n\
                 case $2 in view) cat \"{d}/OPEN-$3\";;\n\
                 graphql) echo '{{\"isMergeQueueEnabled\":false}}';;\n\
                 merge) echo $3 >> \"{d}/merges\"; cp \"{d}/MERGED-$3\" \"{d}/OPEN-$3\";; esac"
            ),
        );
        s
    }

    fn hand_off_there(&self, work: i64, commit: &str) {
        let pr = format!("o/server#{work}");
        let handoff = json!({"summary": "s", "commit": commit, "pull_request": pr});
        std::fs::write(self.path("handoff"), handoff.to_string()).unwrap();
        let file = self.path("handoff").display().to_string();
        self.on("server", &["work", "handoff", &work.to_string(), &file]);
    }

    fn merges(&self) -> String {
        std::fs::read_to_string(self.path("merges")).unwrap_or_default()
    }

    fn approvals(&self, machine: &str) -> i64 {
        let db = rusqlite::Connection::open(self.path(machine).join("ledger.db")).unwrap();
        let sql = "SELECT count(*) FROM events WHERE kind = 'merge.approved'";
        db.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// `args` with `words` are refused for `why`, and neither merge nor approve ran there.
    fn never_sent(&self, args: &[&str], words: &str, why: &str) {
        let (_, said) = self.pass_on(args, words).unwrap_err();
        assert!(said.contains(why), "{said}");
        let told = self.told_there();
        assert!(!told.contains("--said"), "{told}");
        assert!(!told.contains("chaperone 'merge'"), "{told}");
        assert!(!told.contains("chaperone 'approve'"), "{told}");
    }

    /// The server's chaperone, with `before` run first for a command that starts with `what`.
    fn before(&self, what: &str, before: &str) -> String {
        let real = std::fs::read_to_string(self.path("server/chaperone.body")).unwrap();
        let first = format!("case \"$*\" in '{what}'*) {before};; esac\n{real}");
        self.script("server/chaperone", &first);
        real
    }
}

/// (case two-by-one-yes)
#[test]
fn one_yes_here_approves_and_merges_two_prs_there() {
    let s = Setup::two_prs_there();
    s.chat(&[(true, "yes, both", TYPED)]);
    for (work, act) in [
        (1, "the merge of o/server#1 (work 1)"),
        (2, "the merge of o/server#2 (work 2)"),
    ] {
        let work = format!("--work={work}");
        let approved = s
            .pass_on(&["approve", "--machine=server", &work], "yes, both")
            .unwrap();
        let said = &approved["payload"]["said"];
        assert_eq!(said["act"], format!("{act} at {HEAD}"));
        for (field, is) in [
            ("words", "yes, both"),
            ("machine", "laptop"),
            ("message", "m1"),
        ] {
            assert_eq!(said[field], is, "{field}");
        }
        let merged = s
            .pass_on(&["merge", "--machine=server", &work], "yes, both")
            .unwrap();
        assert_eq!(merged["merge_sha"], "e".repeat(40));
    }
    assert_eq!(s.merges(), "1\n2\n");
    assert_eq!((s.approvals("server"), s.approvals("laptop")), (2, 0));
    assert!(!s.told_there().contains("yes, both"), "{}", s.told_there());
}

/// (case head-moved-before-read, yes-older-than-handoff, same-commit-handed-off-again)
#[test]
fn a_yes_here_is_for_the_commit_handed_off_before_it() {
    let s = Setup::two_prs_there();
    let now = Ledger::open(&s.path("server/ledger.db"))
        .unwrap()
        .now()
        .unwrap();
    s.chat(&[(true, "yes", &now)]);
    std::thread::sleep(std::time::Duration::from_millis(5));
    s.hand_off_there(1, HEAD);
    s.pass_on(&APPROVE_THERE, "yes").unwrap();
    assert_eq!(s.approvals("server"), 1);

    std::fs::remove_file(s.path("calls")).unwrap();
    s.hand_off_there(1, MOVED);
    for args in [APPROVE_THERE, MERGE_THERE] {
        s.never_sent(&args, "yes", "before there was this to approve");
        s.never_sent(&args, "yes", MOVED);
    }
    assert_eq!((s.approvals("server"), &*s.merges()), (1, ""));
}

/// (case head-moved-after-read)
#[test]
fn a_commit_handed_off_while_the_words_are_on_their_way_is_refused_there() {
    for args in [APPROVE_THERE, MERGE_THERE] {
        let with_head = format!("--head={HEAD}");
        for args in [&args[..], &[&args[..], &[&with_head]].concat()] {
            let s = Setup::two_prs_there();
            s.chat(&[(true, "yes", TYPED)]);
            let handoff = json!({"summary": "s", "commit": MOVED, "pull_request": "o/server#1"});
            std::fs::write(s.path("moved"), handoff.to_string()).unwrap();
            let d = s.dir.path().display();
            let move_it = format!(
                "DAISY_AGENT=lane DAISY_SESSION=lane '{BIN}' --db '{d}/server/ledger.db' \
                 work handoff 1 '{d}/moved' >/dev/null </dev/null"
            );
            s.before("yes take", &move_it);
            let (code, why) = s.pass_on(args, "yes").unwrap_err();
            assert_eq!(code, "invalid_input", "{why}");
            assert!(why.contains(&MOVED[..7]), "{why}");
            assert_eq!((s.approvals("server"), &*s.merges()), (0, ""));
        }
    }
}

/// (case no-words-sends-nothing, words-not-in-chat-sends-nothing,
/// nothing-handed-off-there, machine-not-read)
#[test]
fn without_the_owners_words_nothing_is_approved_or_merged_there() {
    let s = Setup::two_prs_there();
    s.chat(&[(true, "yes", TYPED)]);
    std::fs::remove_file(s.path("calls")).ok();
    for (args, why) in [
        (APPROVE_THERE, "--said"),
        (MERGE_THERE, "merges nothing on its own"),
    ] {
        let mut cmd = s.command("laptop", "lane", &args);
        let out = cmd.env("CHAPERONE_WORK", "1").output().unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(!out.status.success() && err.contains(why), "{err}");
    }
    for args in [APPROVE_THERE, MERGE_THERE] {
        s.never_sent(&args, "do it", "no message the owner typed");
    }
    s.on(
        "server",
        &[
            "work",
            "create",
            "--title=t",
            "--source=github",
            "--source-id=o/server#3",
        ],
    );
    let none = ["merge", "--machine=server", "--work=3"];
    s.never_sent(&none, "yes", "no commit handed off");
    s.down(true);
    s.never_sent(&MERGE_THERE, "yes", "server did not answer");
    s.down(false);
    assert_eq!((s.approvals("server"), &*s.merges()), (0, ""));
}

/// (case older-chaperone-there)
#[test]
fn an_older_chaperone_there_merges_and_approves_nothing() {
    let s = Setup::two_prs_there();
    s.chat(&[(true, "yes", TYPED)]);
    let error = json!({"ok": false, "error": {"code": "usage",
        "message": "error: unrecognized subcommand"}});
    s.before("yes", &format!("echo '{error}' >&2; exit 2"));
    for args in [APPROVE_THERE, MERGE_THERE] {
        let (_, why) = s.pass_on(&args, "yes").unwrap_err();
        assert!(why.contains("update chaperone on server"), "{why}");
        assert!(why.contains("nothing was done"), "{why}");
    }
    assert_eq!((s.approvals("server"), &*s.merges()), (0, ""));
}

/// (case lost-answer-then-again)
#[test]
fn a_lost_answer_is_not_a_no_and_the_same_words_go_again() {
    let s = Setup::two_prs_there();
    s.chat(&[(true, "yes", TYPED)]);
    let real = std::fs::read_to_string(s.path("server/chaperone.body")).unwrap();
    for (args, unknown) in [
        (APPROVE_THERE, "approved is not known"),
        (MERGE_THERE, "merged is not known"),
    ] {
        s.script("server/chaperone", &real);
        s.before(args[0], "exec >/dev/null");
        let (code, why) = s.pass_on(&args, "yes").unwrap_err();
        assert_eq!(code, "runtime_unavailable");
        assert!(
            why.contains(unknown) && why.contains("that is safe"),
            "{why}"
        );
    }
    s.script("server/chaperone", &real);
    let merged = s.pass_on(&MERGE_THERE, "yes").unwrap();
    assert_eq!(merged["merge_sha"], "e".repeat(40));
    assert_eq!((s.approvals("server"), &*s.merges()), (1, "1\n"));
}

/// (case threads-flag-is-part-of-the-act)
#[test]
fn a_merge_there_over_threads_says_so_in_what_was_approved() {
    let s = Setup::two_prs_there();
    s.chat(&[(true, "yes", TYPED)]);
    s.pass_on(
        &[&MERGE_THERE[..], &["--despite-threads=old"]].concat(),
        "yes",
    )
    .unwrap();
    let db = rusqlite::Connection::open(s.path("server/ledger.db")).unwrap();
    let sql = "SELECT payload_json->>'$.said.act' FROM events WHERE kind = 'pr.merged'";
    let act: String = db.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(
        act,
        format!("the merge of o/server#1 (work 1) at {HEAD}, over people's threads")
    );
}

/// Lane 1 of `machine` with o/server#9 merged, its card with `steps` after the merge.
fn merged_with(s: &Setup, machine: &str, steps: Value) {
    let brief = json!({"goal": "g", "merge_case": "m", "problem": "p", "solution": "s",
        "steps": steps});
    let words = json!({"summary": "s", "brief": brief, "pull_request": "o/server#9"});
    let file = s.path("words.json");
    std::fs::write(&file, words.to_string()).unwrap();
    for store in ["handoff", "words"] {
        s.on(machine, &["work", store, "1", file.to_str().unwrap()]);
    }
    let ledger = Ledger::open(&s.path(machine).join("ledger.db")).unwrap();
    let who = Actor {
        agent: Some("sweep".into()),
        session: Some("sweep".into()),
    };
    let merged = MergedInput {
        work: 1,
        pr: "o/server#9".into(),
        merge_sha: "abcdef1".into(),
        head: "1234567".into(),
        merged_at: "2098-01-01T00:00:00.000Z".into(),
        patch_id: None,
    };
    ledger.work_merged(&who, &merged).unwrap().unwrap();
}

#[test]
fn a_step_after_a_merge_there_is_closed_from_here_in_the_owners_words() {
    let s = Setup::new(BOTH);
    let step = |what: &str| json!({"what": what, "when": "after", "deadline": "2020-01-02"});
    merged_with(
        &s,
        "server",
        json!([step("rotate ann's key"), step("--help ann")]),
    );
    let shown = s.inbox();
    let row = "overdue  server:o/server#1  by 2020-01-02, after the merge of o/server#9: \
        rotate ann's key (chaperone never runs it)";
    assert!(shown.contains(row), "{shown}");
    let close = r"chaperone step done server:o/server#9 'rotate ann'\''s key'";
    assert!(shown.contains(close), "{shown}");

    let done = ["step", "done", "server:o/server#9", "rotate ann's key"];
    let no_words = s.run("laptop", "orchestrator", &done);
    assert!(!no_words.status.success(), "{no_words:?}");
    s.chat(&[(true, "key is rotated", "2097-01-01T00:00:00.000Z")]);
    let (_, why) = s.pass_on(&done, "key is rotated").unwrap_err();
    assert!(why.contains("before there was this to approve"), "{why}");
    s.chat(&[(true, "key is rotated", TYPED)]);
    let stored = s.pass_on(&done, "key is rotated").unwrap();
    let said = &stored["payload"]["said"];
    assert_eq!(said["words"], "key is rotated", "{stored}");
    assert_eq!(said["machine"], "laptop");
    assert_eq!(
        s.pass_on(&done, "key is rotated").unwrap()["replayed"],
        true
    );

    assert!(
        shown.contains("server:o/server#9 -- '--help ann'"),
        "{shown}"
    );
    let own = [
        "step",
        "not_needed",
        "server:o/server#9",
        "--",
        "--help ann",
    ];
    let out = s.run("laptop", "owner", &own);
    assert!(out.status.success(), "{out:?}");
    let shown = s.inbox();
    assert!(!shown.contains("after the merge"), "{shown}");
}

impl Setup {
    /// What the CI of PR `n` says.
    fn ci(&self, n: i64, conclusion: &str) {
        let pr = json!({"state": "OPEN", "headRefOid": HEAD,
            "statusCheckRollup": [{"name": "test", "conclusion": conclusion}]});
        std::fs::write(self.path(&format!("OPEN-{n}")), pr.to_string()).unwrap();
    }

    fn as_lane(&self, args: &[&str]) -> (bool, String) {
        let mut cmd = self.command("laptop", "lane", args);
        let out = cmd.env("CHAPERONE_WORK", "1").output().unwrap();
        let text = [out.stdout, out.stderr].concat();
        (out.status.success(), String::from_utf8(text).unwrap())
    }
}

/// (case yes-there-used-from-here, question-gone-on-both)
#[test]
fn a_yes_there_is_used_from_here_and_answers_the_question_here() {
    let s = Setup::two_prs_there();
    let ask = [&ASK[..], &["Merge it?", "--"], &MERGE_THERE].concat();
    s.on("laptop", &ask);
    s.chat(&[(true, "yes", TYPED)]);
    s.ci(1, "FAILURE");
    let own = ["merge", "--work=1", "--said", "yes"];
    let (_, why) = s.by_agent("server", &own).unwrap_err();
    assert!(why.contains("CI"), "{why}");
    assert!(!s.inbox().contains("question "), "{}", s.inbox());

    s.ci(1, "SUCCESS");
    let (ok, out) = s.as_lane(&MERGE_THERE);
    assert!(ok, "{out}");
    let (ok, out) = s.as_lane(&["merge", "--machine=server", "--work=2"]);
    assert!(!ok && out.contains("merges nothing on its own"), "{out}");
    assert_eq!(s.merges(), "1\n");
}

#[test]
fn a_yes_taken_back_here_counts_there_no_more() {
    let s = Setup::two_prs_there();
    s.chat(&[(
        true,
        "yes",
        &Ledger::open(&s.path("server/ledger.db"))
            .unwrap()
            .now()
            .unwrap(),
    )]);
    s.ci(1, "FAILURE");
    s.pass_on(&MERGE_THERE, "yes").unwrap_err();
    s.ci(1, "SUCCESS");
    let back = [&["withdraw", "--why=no, wait", "--"], &MERGE_THERE[..]].concat();
    s.by_agent("laptop", &back).unwrap();
    let (ok, out) = s.as_lane(&MERGE_THERE);
    assert!(!ok && out.contains("took their yes back"), "{out}");
    s.by_agent("server", &["merge", "--work=1", "--said", "yes"])
        .unwrap_err();
    assert_eq!(s.merges(), "");
}

impl Setup {
    /// The owner types `text` in a terminal on the laptop, to a question of its lane with `command`.
    fn answers(&self, command: &[&str], text: &str) -> String {
        let question = format!("May I {}?", command.join(" "));
        let ask = [&ASK[..], &[&question, "--"], command].concat();
        let id = self.on("laptop", &ask)["data"]["event_id"].to_string();
        self.answer_here(&id, text)
    }

    fn answer_here(&self, id: &str, text: &str) -> String {
        let db = self.path("laptop/ledger.db").display().to_string();
        let mut cmd = common::in_terminal(BIN, &["--db", &db, "answer", id, text]);
        for var in common::SESSION.into_iter().chain(["CHAPERONE_LOCAL"]) {
            cmd.env_remove(var);
        }
        let path = std::env::var("PATH").unwrap();
        cmd.env("PATH", format!("{}:{path}", self.dir.path().display()));
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn as_lane_there(&self, args: &[&str]) -> (bool, String) {
        let mut cmd = self.command("server", "lane", args);
        let out = cmd.env("CHAPERONE_WORK", "1").output().unwrap();
        let text = [out.stdout, out.stderr].concat();
        (out.status.success(), String::from_utf8(text).unwrap())
    }
}

/// (case answer-here-to-a-question-about-there, thing-changed-says-what)
#[test]
fn an_answer_here_lets_one_merge_there_run() {
    let s = Setup::two_prs_there();
    s.answers(&MERGE_THERE, "yes");
    s.answers(&["merge", "--machine=server", "--work=2"], "yes");
    s.hand_off_there(2, MOVED);
    let (ok, out) = s.as_lane(&MERGE_THERE);
    assert!(ok, "{out}");
    let (ok, out) = s.as_lane(&["merge", "--machine=server", "--work=2"]);
    assert!(
        !ok && out.contains("was to something else") && out.contains(HEAD),
        "{out}"
    );
    assert_eq!(s.merges(), "1\n");
}

#[test]
fn an_answer_here_is_known_to_the_agents_there() {
    let s = Setup::two_prs_there();
    s.on(
        "server",
        &[&ASK[..], &["There?", "--", "merge", "--work=1"]].concat(),
    );
    s.answers(&MERGE_THERE, "yes");
    let there = s.run("server", "owner", &["inbox"]);
    let there = String::from_utf8(there.stdout).unwrap();
    assert!(!there.contains("question "), "{there}");
    let (ok, out) = s.as_lane_there(&["merge", "--work=1"]);
    assert!(ok, "{out}");
    assert_eq!(s.merges(), "1\n");
}

#[test]
fn a_no_here_ends_the_yes_there() {
    let s = Setup::two_prs_there();
    let ask = [&ASK[..], &["Merge it?", "--"], &MERGE_THERE].concat();
    let id = s.on("laptop", &ask)["data"]["event_id"].to_string();
    let now = Ledger::open(&s.path("server/ledger.db")).unwrap().now();
    s.chat(&[(true, "yes", &now.unwrap())]);
    s.ci(1, "FAILURE");
    s.by_agent("server", &["merge", "--work=1", "--said", "yes"])
        .unwrap_err();
    s.ci(1, "SUCCESS");
    s.answer_here(&id, "no, wait");
    let (ok, out) = s.as_lane_there(&["merge", "--work=1"]);
    assert!(!ok && out.contains("took their yes back"), "{out}");
    assert_eq!(s.merges(), "");

    let second = ["merge", "--machine=server", "--work=2"];
    let ask = [&ASK[..], &["Merge two?", "--"], &second].concat();
    let id = s.on("laptop", &ask)["data"]["event_id"].to_string();
    s.down(true);
    let out = s.answer_here(&id, "no");
    assert!(
        out.contains("does not know this answer: server did not answer"),
        "{out}"
    );
}

#[test]
fn a_yes_for_this_machines_command_is_none_for_the_same_one_there() {
    let s = Setup::new(BOTH);
    let level = ["queue", "level", "watch", "o/r"];
    s.answers(&level, "yes");
    let there = ["queue", "--machine=server", "level", "watch", "o/r"];
    let (ok, out) = s.as_lane(&there);
    assert!(!ok && out.contains("is the owner's"), "{out}");
    assert!(!s.told_there().contains("'take'"), "{}", s.told_there());
    s.on(
        "laptop",
        &[&ASK[..], &["There too?", "--"], &there].concat(),
    );
}

#[test]
fn a_yes_to_a_tracker_key_there_queues_it() {
    let s = Setup::new(&format!("{BOTH}[repos]\n'o/r' = ['server']\n"));
    s.chat(&[(true, "yes", TYPED)]);
    let add = [
        "queue",
        "--machine=server",
        "add",
        "CORE-7",
        "--repo=o/r",
        "--title=t",
        "--direct",
    ];
    s.pass_on(&add, "yes").unwrap();
    let list = ["queue", "list", "--live", "--machine=server"];
    assert_eq!(s.on("laptop", &list)["data"]["items"][0]["key"], "CORE-7");
}

#[test]
fn a_lane_whose_reading_fetched_its_answer_is_still_told() {
    let s = Setup::two_prs_there();
    s.on(
        "laptop",
        &[&ASK[..], &["Merge it?", "--"], &MERGE_THERE].concat(),
    );
    s.chat(&[(true, "yes", TYPED)]);
    s.ci(1, "FAILURE");
    s.by_agent("server", &["merge", "--work=1", "--said", "yes"])
        .unwrap_err();
    assert!(s.as_lane(&["inbox", "--live"]).0);
    let ledger = Ledger::open(&s.path("laptop/ledger.db")).unwrap();
    let lane = Actor {
        agent: Some("lane".into()),
        session: Some("lane".into()),
    };
    assert_eq!(ledger.answers_read(&lane, 1, None).unwrap().len(), 1);
}

/// (case kept-for-a-machine-that-cannot-be-called, machine-not-read-is-named, used-once-over-both,
/// words-machine-and-chat-kept)
#[test]
fn a_yes_typed_where_this_machine_cannot_be_called_is_fetched() {
    let s = Setup::new(BOTH);
    let steps = ["rotate the key", "tell ann"];
    let step = |what: &str| json!({"what": what, "when": "after", "deadline": "2020-01-02"});
    merged_with(&s, "laptop", json!(steps.map(step)));
    let done = |what: &'static str| ["step", "done", "o/server#9", what];
    s.on(
        "laptop",
        &[&ASK[..], &["Is the key done?", "--"], &done(steps[0])].concat(),
    );
    assert!(s.inbox().contains("Is the key done?"));

    s.down(true);
    let (ok, out) = s.as_lane(&done(steps[0]));
    assert!(!ok && out.contains("server did not answer"), "{out}");
    let (ok, out) = s.as_lane(&["decision", "add", "tabs", "--why=y", "--all-repos"]);
    assert!(!ok && out.contains("server did not answer"), "{out}");
    s.down(false);

    s.chat(&[(true, "both are done", TYPED)]);
    for what in steps {
        let there = [
            "step",
            "done",
            "laptop:o/server#9",
            what,
            "--said",
            "both are done",
        ];
        let (_, why) = s.by_agent("server", &there).unwrap_err();
        assert!(
            why.contains("cannot call laptop") && why.contains("kept here"),
            "{why}"
        );
    }
    let inbox = s.inbox();
    assert!(!inbox.contains("question "), "{inbox}");
    for what in steps {
        let (ok, out) = s.as_lane(&done(what));
        assert!(ok, "{out}");
        let out: Value = serde_json::from_str(&out).unwrap();
        let said = &out["data"]["payload"]["said"];
        for (field, is) in [
            ("words", "both are done"),
            ("machine", "server"),
            ("chat", "chat"),
        ] {
            assert_eq!(said[field], is, "{field}");
        }
        let (ok, out) = s.as_lane(&done(what));
        assert!(!ok && out.contains("was already used"), "{out}");
    }
    let before = s.events("laptop");
    s.inbox();
    assert_eq!(
        s.events("laptop"),
        before,
        "what was fetched is not fetched again"
    );
}

#[test]
fn a_kept_yes_that_was_taken_back_is_not_passed_on() {
    let s = Setup::new(BOTH);
    merged_with(&s, "laptop", json!([{"what": "tell ann", "when": "after"}]));
    s.chat(&[(true, "done", "2026-12-01T00:00:00.000Z")]);
    let there = ["step", "done", "laptop:o/server#9", "tell ann"];
    s.by_agent("server", &[&there[..], &["--said", "done"]].concat())
        .unwrap_err();
    let back = [&["withdraw", "--why=not yet", "--"], &there[..]].concat();
    let (_, why) = s.by_agent("server", &back).unwrap_err();
    assert!(why.contains("when it next reads this machine"), "{why}");
    let (ok, out) = s.as_lane(&["step", "done", "o/server#9", "tell ann"]);
    assert!(!ok && !out.contains("\\\"done\\\""), "{out}");
}

#[test]
fn the_owners_words_here_switch_what_runs_there() {
    let s = Setup::new(BOTH);
    s.chat(&[(true, "two at once", TYPED)]);
    let limit = ["queue", "--machine=server", "limit", "2"];
    s.pass_on(&limit, "two at once").unwrap();
    let (_, why) = s.pass_on(&limit, "two at once").unwrap_err();
    assert!(why.contains("already used"), "{why}");
    let moon = ["queue", "--machine=moon", "limit", "2"];
    let (_, why) = s.pass_on(&moon, "two at once").unwrap_err();
    assert!(why.contains("cannot call moon"), "{why}");
}

/// A merge of lane 1 on the laptop that the server's lane asks about, while the two can call each other.
fn asked_there_about_here(reason: &str, command: &[&str]) -> (Setup, String) {
    let s = Setup::two_prs_there();
    s.config(
        "server",
        "machine = 'server'\n[[remote]]\nmachine = 'laptop'\nssh = 'host'\n",
    );
    let real = std::fs::read_to_string(s.path("server/chaperone.body")).unwrap();
    s.script(
        "server/chaperone",
        &real.replace("/server/ledger.db", "/laptop/ledger.db"),
    );
    let handoff = json!({"summary": "s", "commit": HEAD, "pull_request": "o/laptop#1"});
    std::fs::write(s.path("handoff"), handoff.to_string()).unwrap();
    let file = s.path("handoff").display().to_string();
    s.on("laptop", &["work", "handoff", "1", &file]);
    let ask = [&ASK[..3], &[reason], &ASK[4..], &["May I?", "--"], command].concat();
    let asked = s.on("server", &ask);
    s.script("server/chaperone", &real);
    (s, format!("server:{}", asked["data"]["event_id"]))
}

#[test]
fn an_answer_from_here_to_a_question_there_about_a_thing_here_counts_here() {
    let approve = ["approve", "--machine=laptop", "--work=1"];
    let (s, id) = asked_there_about_here(ASK[3], &approve);
    let out = s.answer_here(&id, "yes");
    assert!(!out.contains("does not know this answer"), "{out}");
    let (ok, out) = s.as_lane(&["approve", "--work=1"]);
    assert!(ok, "{out}");

    let (s, id) = asked_there_about_here(ASK[3], &approve);
    let now = Ledger::open(&s.path("laptop/ledger.db")).unwrap().now();
    s.chat(&[(true, "yes", &now.unwrap())]);
    // No verdict on it yet, so the yes stays.
    s.by_agent("laptop", &["merge", "--work=1", "--said", "yes"])
        .unwrap_err();
    s.answer_here(&id, "no, wait");
    let (ok, out) = s.as_lane(&["approve", "--work=1"]);
    assert!(!ok && out.contains("took their yes back"), "{out}");
}

#[test]
fn taking_back_a_yes_for_this_machine_leaves_the_one_there() {
    let s = Setup::new(BOTH);
    let there = ["queue", "--machine=server", "level", "watch", "o/r"];
    s.answers(&there, "yes");
    let back = [
        "withdraw",
        "--why=not here",
        "--",
        "queue",
        "level",
        "watch",
        "o/r",
    ];
    s.on("laptop", &back);
    let (_, out) = s.as_lane(&there);
    assert!(!out.contains("took their yes back"), "{out}");
}

/// The first yes is too old for its thing, and the second is good.
#[test]
fn a_kept_yes_that_does_not_count_holds_up_no_other() {
    let s = Setup::new(BOTH);
    let steps = ["rotate the key", "tell ann"];
    let step = |what: &str| json!({"what": what, "when": "after"});
    merged_with(&s, "laptop", json!(steps.map(step)));
    for (words, at, what) in [
        ("old", "2097-01-01T00:00:00.000Z", steps[0]),
        ("new", TYPED, steps[1]),
    ] {
        s.chat(&[(true, words, at)]);
        let there = ["step", "done", "laptop:o/server#9", what, "--said", words];
        s.by_agent("server", &there).unwrap_err();
    }
    let (ok, out) = s.as_lane(&["decision", "add", "x", "--why=y", "--repo=o/laptop"]);
    assert!(!ok && !out.contains("No yes counts"), "{out}");
    let (ok, out) = s.as_lane(&["step", "done", "o/server#9", steps[0]]);
    assert!(
        !ok && out.contains("before there was this to approve"),
        "{out}"
    );
    let (ok, out) = s.as_lane(&["step", "done", "o/server#9", steps[1]]);
    assert!(ok, "{out}");
}

#[test]
fn a_yes_taken_back_there_answers_no_question_here() {
    let s = Setup::new(&format!("{BOTH}[repos]\n'o/r' = ['server']\n"));
    let add = ["add", "o/r#7", "--repo=o/r", "--direct"];
    let there = [&["queue", "--machine=server"], &add[..]].concat();
    s.on("laptop", &[&ASK[..], &["Queue it?", "--"], &there].concat());
    let own = [&["queue"], &add[..]].concat();
    let asked = s.on("server", &[&ASK[..], &["And here?", "--"], &own].concat());
    let id = asked["data"]["event_id"].to_string();
    let db = s.path("server/ledger.db").display().to_string();
    let mut cmd = common::in_terminal(BIN, &["--db", &db, "answer", &id, "yes"]);
    for var in common::SESSION.into_iter().chain(["CHAPERONE_LOCAL"]) {
        cmd.env_remove(var);
    }
    assert!(cmd.output().unwrap().status.success());
    s.on(
        "server",
        &[&["withdraw", "--why=wait", "--"], &own[..]].concat(),
    );
    let inbox = s.inbox();
    assert!(
        inbox.contains("question ") && inbox.contains("Queue it?"),
        "{inbox}"
    );
}

#[test]
fn an_answer_typed_in_another_folder_reaches_the_repo_that_was_asked_about() {
    let s = Setup::shared("");
    s.config("laptop", &format!("{BOTH}{KEPT_THERE}"));
    let repo = format!("--repo={}", s.path("checkout").display());
    let add = ["decision", "add", "tabs", "--why=y", &repo];
    let ask = [&ASK[..], &["Tabs?", "--"], &add].concat();
    let id = s.on("laptop", &ask)["data"]["event_id"].to_string();
    std::fs::rename(s.path("checkout"), s.path("elsewhere")).unwrap();
    let out = s.answer_here(&id, "yes");
    assert!(!out.contains("does not know this answer"), "{out}");
    let (ok, out) = s.as_lane_there(&["decision", "add", "tabs", "--why=y", "--repo=o/r"]);
    assert!(ok, "{out}");
}

/// Each machine keeps the other's decisions for all repos.
#[test]
fn a_decision_there_that_is_kept_here_takes_an_answer_from_here() {
    let add = ["decision", "add", "tabs", "--why=y", "--all-repos"];
    let (s, id) = asked_there_about_here(ASK[3], &add);
    let out = s.answer_here(&id, "yes");
    assert!(!out.contains("does not know this answer"), "{out}");
    let db = rusqlite::Connection::open(s.path("laptop/ledger.db")).unwrap();
    let sql = "SELECT count(*) FROM events WHERE payload_json->>'$.type' = 'yes'";
    assert_eq!(db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap(), 1);
}

#[test]
fn the_second_yes_to_a_one_way_there_may_be_an_answer_here() {
    let approve = ["approve", "--machine=laptop", "--work=1"];
    let (s, id) = asked_there_about_here("--reason=question.one_way", &approve);
    s.answer_here(&id, "yes");
    let (ok, out) = s.as_lane(&["approve", "--work=1"]);
    assert!(!ok && out.contains("takes a second yes"), "{out}");
    let ask = [&ASK[..3], &["--reason=question.one_way"], &ASK[4..]].concat();
    let sure = [&ask[..], &["Sure?", "--", "approve", "--work=1"]].concat();
    let id = s.on("laptop", &sure)["data"]["event_id"].to_string();
    s.answer_here(&id, "yes");
    let (ok, out) = s.as_lane(&["approve", "--work=1"]);
    assert!(ok, "{out}");

    let s = Setup::two_prs_there();
    let first = s.on(
        "server",
        &[&ask[..], &["One?", "--", "approve", "--work=1"]].concat(),
    );
    s.answer_here(&format!("server:{}", first["data"]["event_id"]), "yes");
    let second = [&ask[..], &["Two?", "--"], &APPROVE_THERE].concat();
    let second = s.on("laptop", &second)["data"]["event_id"].to_string();
    let (ok, _) = s.as_lane_there(&["approve", "--work=1"]);
    assert!(!ok);
    s.answer_here(&second, "yes");
    let (ok, out) = s.as_lane_there(&["approve", "--work=1"]);
    assert!(ok, "{out}");
}

#[test]
fn a_kept_yes_waits_for_a_machine_it_is_compared_with() {
    let box_there = "[[remote]]\nmachine = 'box'\nssh = 'box'\n";
    let s = Setup::new(&format!("{BOTH}{box_there}"));
    let ssh = std::fs::read_to_string(s.path("ssh.body")).unwrap();
    let only = |rest: &str| {
        let d = s.dir.path().display();
        format!(
            "case \"$*\" in *' box env'*) {rest};; esac\n{}",
            ssh.replace("$d", &d.to_string())
        )
    };
    s.script("ssh", &only("echo 'no route' >&2; exit 255"));
    let old = s.decide("laptop", &["add", "spaces", "--why=y", "--repo=o/laptop"]);
    let id = old.trim_start_matches("laptop:").to_string();
    let replace = ["decision", "replace", &id, "tabs", "--why=y"];
    let asked = s.run(
        "laptop",
        "lane",
        &[&ASK[..], &["Tabs?", "--"], &replace].concat(),
    );
    assert!(asked.status.success(), "{asked:?}");
    s.chat(&[(true, "tabs", TYPED)]);
    let there = [
        "decision", "replace", &old, "tabs", "--why=y", "--said", "tabs",
    ];
    let (_, why) = s.by_agent("server", &there).unwrap_err();
    assert!(why.contains("kept here"), "{why}");
    assert!(s.inbox().contains("question "), "{}", s.inbox());
    s.script(
        "ssh",
        &only("echo '{\"ok\": true, \"data\": {\"items\": []}}'; exit 0"),
    );
    let inbox = s.inbox();
    assert!(!inbox.contains("question "), "{inbox}");
}

/// The server cannot be reached when the owner gives the first yes here.
#[test]
fn a_first_yes_that_was_not_passed_on_goes_with_the_second() {
    let ask = [&ASK[..3], &["--reason=question.one_way"], &ASK[4..]].concat();
    let first = || {
        let s = Setup::two_prs_there();
        let one = [&ask[..], &["One?", "--"], &APPROVE_THERE].concat();
        let id = s.on("laptop", &one)["data"]["event_id"].to_string();
        std::fs::write(s.path("down"), "").unwrap();
        let out = s.answer_here(&id, "yes");
        assert!(out.contains("does not know this answer"), "{out}");
        std::fs::remove_file(s.path("down")).unwrap();
        s
    };
    for there in [true, false] {
        let s = first();
        let two = [&ask[..], &["Two?", "--"], &APPROVE_THERE].concat();
        let id = s.on("laptop", &two)["data"]["event_id"].to_string();
        s.answer_here(&id, "yes");
        let (ok, out) = match there {
            true => s.as_lane_there(&["approve", "--work=1"]),
            false => s.as_lane(&APPROVE_THERE),
        };
        assert!(ok, "{out}");
    }

    let s = first();
    let two = [&ask[..], &["Two?", "--", "approve", "--work=1"]].concat();
    let id = s.on("server", &two)["data"]["event_id"].to_string();
    s.answer_here(&format!("server:{id}"), "yes");
    let (ok, out) = s.as_lane(&APPROVE_THERE);
    assert!(ok, "{out}");
}

/// This ledger does not know that the server used them, so they go there again with the new one.
#[test]
fn a_used_yes_that_is_passed_on_again_stays_used() {
    let s = Setup::shared("");
    let checkout = s.path("checkout").display().to_string();
    s.on("server", &["queue", "level", "auto", &checkout]);
    let there = ["queue", "--machine=server", "level", "auto", "o/r"];
    let own = ["queue", "level", "auto", "o/r"];
    let ask = [&ASK[..3], &["--reason=question.one_way"], &ASK[4..]].concat();
    let yes_to = |question: &str| {
        let ask = [&ask[..], &[question, "--"], &there].concat();
        let id = s.on("laptop", &ask)["data"]["event_id"].to_string();
        let out = s.answer_here(&id, "yes");
        assert!(!out.contains("does not know this answer"), "{out}");
    };
    let yeses = || {
        let db = rusqlite::Connection::open(s.path("server/ledger.db")).unwrap();
        let sql = "SELECT count(*) FROM events WHERE payload_json->>'$.type' = 'yes'";
        db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
    };
    yes_to("One?");
    yes_to("Two?");
    let (ok, out) = s.as_lane_there(&own);
    assert!(ok, "{out}");
    assert_eq!(yeses(), 2);

    yes_to("Three?");
    assert_eq!(yeses(), 3, "the used ones are not stored anew");
    for (ok, out) in [s.as_lane_there(&own), s.as_lane(&there)] {
        assert!(!ok && out.contains("takes a second yes"), "{out}");
    }

    yes_to("Four?");
    let (ok, out) = s.as_lane_there(&own);
    assert!(ok, "{out}");
}

/// The server's own yes is an answer there. This machine fetched it for its question, and does not
/// know that the server used it since.
#[test]
fn a_yes_fetched_from_there_does_not_go_back_there() {
    for reason in ["--reason=question.one_way", "--reason=question.scope"] {
        let s = Setup::shared("");
        let checkout = s.path("checkout").display().to_string();
        s.on("server", &["queue", "level", "auto", &checkout]);
        let there = ["queue", "--machine=server", "level", "auto", "o/r"];
        let own = ["queue", "level", "auto", "o/r"];
        let ask = [&ASK[..3], &[reason], &ASK[4..]].concat();
        let asks = |machine: &str, question: &str, command: &[&str]| {
            let ask = [&ask[..], &[question, "--"], command].concat();
            s.on(machine, &ask)["data"]["event_id"].to_string()
        };
        asks("laptop", "Here?", &there);
        let one = asks("server", "One?", &own);
        s.answer_here(&format!("server:{one}"), "yes");
        if reason.ends_with("one_way") {
            let two = asks("server", "Two?", &own);
            let inbox = s.inbox();
            assert!(
                !inbox.contains("yes, said elsewhere"),
                "one yes of two: {inbox}"
            );
            s.answer_here(&format!("server:{two}"), "yes");
        }
        let inbox = s.inbox();
        assert!(inbox.contains("yes, said elsewhere"), "{inbox}");
        let (ok, out) = s.as_lane_there(&own);
        assert!(ok, "{out}");

        if reason.ends_with("one_way") {
            let id = asks("laptop", "Three?", &there);
            s.answer_here(&id, "yes");
            let (ok, out) = s.as_lane_there(&own);
            assert!(!ok && out.contains("takes a second yes"), "{out}");
        } else {
            s.on("server", &["work", "cancel", "1", "--reason=r"]);
        }
        let (ok, out) = s.as_lane(&there);
        assert!(!ok, "{reason}: {out}");
    }
}

/// Whoever sends it: as the one yes, and as an earlier one.
#[test]
fn a_machine_stores_no_copy_of_an_answer_given_on_it() {
    let s = Setup::shared("");
    let checkout = s.path("checkout").display().to_string();
    s.on("server", &["queue", "level", "auto", &checkout]);
    let own = ["queue", "level", "auto", "o/r"];
    let ask = [&ASK[..], &["One?", "--"], &own].concat();
    let one = s.on("server", &ask)["data"]["event_id"].as_i64().unwrap();
    s.answer_here(&format!("server:{one}"), "yes");
    let act = "`queue level auto o/r`";
    let given = |machine: &str, question: i64, earlier: Value| {
        let said = json!({"words": "yes", "act": act, "typed_at": TYPED, "machine": machine,
            "question": question});
        json!({"to": "server", "act": act, "said": said, "terms": {}, "earlier": earlier})
    };
    let take = |given: &Value| {
        let view = json!({"stands": [99], "no": null, "one_way": false});
        let sync = json!({"machine": "laptop", "views": [[act, view]], "backs": []});
        let told = json!({"sync": sync, "input": given});
        std::fs::write(s.path("given"), told.to_string()).unwrap();
        let args = [&["yes", "take", "--"], &own[..]].concat();
        let mut cmd = s.command("server", "", &args);
        for var in common::SESSION {
            cmd.env_remove(var);
        }
        cmd.env("CHAPERONE_LOCAL", "1");
        cmd.stdin(std::fs::File::open(s.path("given")).unwrap());
        let out = cmd.output().unwrap();
        (out.status.success(), String::from_utf8(out.stderr).unwrap())
    };
    let yeses = || {
        let db = rusqlite::Connection::open(s.path("server/ledger.db")).unwrap();
        let sql = "SELECT count(*) FROM events WHERE payload_json->>'$.type' = 'yes'";
        db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
    };
    let copy = given("server", one, json!([]));
    let (ok, err) = take(&copy);
    assert!(ok && yeses() == 0, "held unused: {err}");

    let (ok, out) = s.as_lane_there(&own);
    assert!(ok, "{out}");
    let (ok, err) = take(&copy);
    assert!(!ok && err.contains("counts no more"), "{err}");
    let (ok, err) = take(&given("laptop", 99, json!([copy])));
    assert!(ok, "{err}");
    assert_eq!(yeses(), 1, "only the one given on the laptop");
}

#[test]
fn a_used_yes_from_there_is_no_first_yes_to_words_typed_here() {
    let s = Setup::shared("");
    let checkout = s.path("checkout").display().to_string();
    s.on("server", &["queue", "level", "auto", &checkout]);
    let there = ["queue", "--machine=server", "level", "auto", "o/r"];
    let own = ["queue", "level", "auto", "o/r"];
    let ask = [&ASK[..3], &["--reason=question.one_way"], &ASK[4..]].concat();
    let asks = |machine: &str, question: &str, command: &[&str]| {
        let ask = [&ask[..], &[question, "--"], command].concat();
        s.on(machine, &ask)["data"]["event_id"].to_string()
    };
    asks("laptop", "Here?", &there);
    for question in ["One?", "Two?"] {
        let id = asks("server", question, &own);
        s.answer_here(&format!("server:{id}"), "yes");
        s.inbox();
    }
    let (ok, out) = s.as_lane_there(&own);
    assert!(ok, "{out}");
    s.on("server", &["work", "cancel", "1", "--reason=r"]);

    asks("laptop", "Again?", &there);
    let now = || {
        Ledger::open(&s.path("laptop/ledger.db"))
            .unwrap()
            .now()
            .unwrap()
    };
    s.chat(&[
        (false, "I am about to set it", &now()),
        (true, "yes", &now()),
    ]);
    let said = [&there[..], &["--said", "yes"]].concat();
    let (_, why) = s.by_agent("laptop", &said).unwrap_err();
    assert!(why.contains("second"), "{why}");
}

const LEVEL: [&str; 4] = ["queue", "level", "auto", "o/r"];
const LEVEL_THERE: [&str; 5] = ["queue", "--machine=server", "level", "auto", "o/r"];

/// The laptop and the server, where o/r has a level to set; with `back`, the server can call too.
fn level_there(back: bool) -> Setup {
    let s = Setup::shared("");
    let checkout = s.path("checkout").display().to_string();
    s.on("server", &["queue", "level", "auto", &checkout]);
    if back {
        let remote = "machine = 'server'\n[[remote]]\nmachine = 'laptop'\nssh = 'back'\n";
        s.config("server", remote);
        let real = std::fs::read_to_string(s.path("server/chaperone.body")).unwrap();
        let here = real.replace("/server/ledger.db", "/laptop/ledger.db");
        s.script("laptop/chaperone", &here);
        let ssh = std::fs::read_to_string(s.path("ssh.body")).unwrap();
        let d = s.dir.path().display();
        let to = format!("*) side=server;; esac\n{ssh}")
            .replace(&format!("PATH={d}/server:"), &format!("PATH={d}/$side:"));
        s.script(
            "ssh",
            &format!("case \"$*\" in *' back env'*) side=laptop;; {to}"),
        );
    }
    s
}

impl Setup {
    /// As the orchestrator of o/r on that machine, whose question is on no lane.
    fn as_orchestrator(&self, on: &str, args: &[&str]) -> Value {
        let ledger = Ledger::open(&self.path(on).join("ledger.db")).unwrap();
        let owner = Actor {
            agent: Some("owner".into()),
            session: Some("cli".into()),
        };
        let started = ledger.orchestrator_start(&owner, "o/r", None, "w");
        let session = match started.unwrap() {
            Ok(started) => json!(started)["payload"]["session"].clone(),
            Err(_) => json!(ledger.orchestrators().unwrap())[0]["session"].clone(),
        };
        let mut cmd = self.command(on, "orchestrator", args);
        let out = cmd.env("DAISY_SESSION", session.as_str().unwrap()).output();
        let out = out.unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    }

    fn asks(&self, on: &str, reason: &str) -> String {
        let command = match on {
            "server" => &LEVEL[..],
            _ => &LEVEL_THERE[..],
        };
        let at = Ledger::open(&self.path(on).join("ledger.db"))
            .unwrap()
            .now();
        let question = format!("May I, at {}?", at.unwrap());
        let reason = format!("--reason=question.{reason}");
        let ask = [
            &ASK[..3],
            &[&*reason],
            &ASK[4..],
            &[&*question, "--"],
            command,
        ]
        .concat();
        self.on(on, &ask)["data"]["event_id"].to_string()
    }

    /// The owner's answer, in a terminal of the laptop.
    fn owner_says(&self, on: &str, id: &str, text: &str) -> String {
        match on {
            "server" => self.answer_here(&format!("server:{id}"), text),
            _ => self.answer_here(id, text),
        }
    }

    /// In an agent's chat on `chat`, to the question `id` of the machine `of`.
    fn answers_in_chat(&self, chat: &str, of: &str, id: &str) {
        let now = Ledger::open(&self.path("server/ledger.db")).unwrap().now();
        self.chat(&[(true, "yes", &now.unwrap())]);
        let id = match chat == of {
            true => id.to_string(),
            false => format!("{of}:{id}"),
        };
        let done = self.by_agent(chat, &["answer", &id, "yes", "--said", "yes"]);
        let done = done.unwrap();
        assert!(done["not_passed_on"].is_null(), "{done}");
    }

    fn is_down(&self, down: bool) {
        match down {
            true => std::fs::write(self.path("down"), "").unwrap(),
            false => std::fs::remove_file(self.path("down")).unwrap(),
        }
    }

    fn runs(&self, on: &str) -> (bool, String) {
        match on {
            "server" => self.as_lane_there(&LEVEL),
            _ => self.as_lane(&LEVEL_THERE),
        }
    }

    fn says_there(&self, words: &str) -> Result<Value, (String, String)> {
        let now = Ledger::open(&self.path("server/ledger.db")).unwrap().now();
        self.chat(&[(true, words, &now.unwrap())]);
        self.by_agent("server", &[&LEVEL[..], &["--said", words]].concat())
    }
}

/// Each way a yes ends, with the question on the server, which has the thing: one ledger. Then with
/// the question on the laptop, run on either, where only the laptop calls the server or both do.
#[test]
fn a_yes_ends_on_two_machines_as_it_does_on_one() {
    // The last one cuts the line, once what needs it is done.
    type End = fn(&Setup, &str, &dyn Fn());
    let withdraw: End = |s, on, cut| {
        cut();
        let command = match on {
            "server" => &LEVEL[..],
            _ => &LEVEL_THERE[..],
        };
        let back = [&["withdraw", "--why=wait", "--"], command].concat();
        s.run(on, "owner", &back);
    };
    let no: End = |s, on, cut| {
        let id = s.asks(on, "one_way");
        cut();
        s.owner_says(on, &id, "no, wait");
    };
    let ends: [(&str, bool, End); 7] = [
        ("nothing", true, |_, _, _| ()),
        ("used", false, |s, on, _| {
            let (ok, out) = s.runs(on);
            assert!(ok, "{out}");
        }),
        ("used there", false, |s, _, _| {
            let (ok, out) = s.runs("server");
            assert!(ok, "{out}");
        }),
        ("its lane ended", false, |s, on, cut| {
            cut();
            s.on(on, &["work", "cancel", "1", "--reason=r"]);
        }),
        ("put aside", false, |s, on, _| {
            let ledger = Ledger::open(&s.path(on).join("ledger.db")).unwrap();
            let asked = ledger.questions(None).unwrap();
            let id = asked.iter().find(|q| q.work_id.is_none()).unwrap().id;
            s.as_orchestrator(on, &["decide", &format!("answered:{id}"), "--why=not now"]);
        }),
        ("taken back", false, withdraw),
        ("a later no", false, no),
    ];
    let mut wrong = Vec::new();
    for (end, stands, ends) in ends {
        let mut case = |name: &str, asked: &str, given: &str, run: &str, back: bool, down: bool| {
            let s = level_there(back);
            let id = match end {
                "put aside" => {
                    let command = match asked {
                        "server" => &LEVEL[..],
                        _ => &LEVEL_THERE[..],
                    };
                    let ask = [
                        &["ask", "--repo=o/r"],
                        &ASK[2..],
                        &["May I?", "--"],
                        command,
                    ];
                    s.as_orchestrator(asked, &ask.concat())["data"]["event_id"].to_string()
                }
                _ => s.asks(asked, "scope"),
            };
            match given {
                "terminal" => drop(s.owner_says(asked, &id, "yes")),
                chat => s.answers_in_chat(chat, asked, &id),
            }
            ends(&s, asked, &|| {
                if down {
                    s.is_down(true);
                }
            });
            if down {
                s.is_down(false);
            }
            // The server learns it when the laptop next reads it, or reads the laptop itself.
            if !back {
                s.inbox();
            }
            let (ran, out) = s.runs(run);
            if ran != stands {
                wrong.push(format!(
                    "{end}, {name}: ran {ran}: {}",
                    &out[..out.len().min(300)]
                ));
            }
        };
        case("one ledger", "server", "terminal", "server", false, false);
        case(
            "one ledger, a chat",
            "server",
            "server",
            "server",
            false,
            false,
        );
        for run in ["laptop", "server"] {
            for (given, back) in [
                ("terminal", false),
                ("terminal", true),
                ("laptop", false),
                ("laptop", true),
                ("server", true),
            ] {
                let name = format!("given in {given}, run on {run}, both call {back}");
                case(&name, "laptop", given, run, back, false);
            }
            // The server's own question, answered in a chat here.
            case(
                &format!("its own, run on {run}"),
                "server",
                "laptop",
                run,
                true,
                false,
            );
            if ["taken back", "a later no", "its lane ended"].contains(&end) {
                let name = format!("run on {run}, not reached");
                case(&name, "laptop", "terminal", run, false, true);
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Nothing but the question says it is one-way, and the one yes is typed on the server.
#[test]
fn a_question_here_makes_it_one_way_there() {
    for answered_no in [false, true] {
        for on in ["server", "laptop"] {
            let s = level_there(false);
            let id = s.asks(on, "one_way");
            if answered_no {
                s.owner_says(on, &id, "no, wait");
            }
            let (_, why) = s.says_there("yes").unwrap_err();
            assert!(why.contains("second yes"), "{on} {answered_no}: {why}");
        }
    }
}

/// On one ledger the run uses up every yes there is.
#[test]
fn a_yes_that_was_not_passed_on_is_spent_by_a_later_run_there() {
    let s = level_there(false);
    let id = s.asks("laptop", "scope");
    s.is_down(true);
    s.owner_says("laptop", &id, "yes");
    s.is_down(false);
    s.says_there("yes").unwrap();
    let (ok, out) = s.runs("laptop");
    assert!(!ok && out.contains("already used"), "{out}");
}

/// The answer to the server's question, in words typed on the laptop or on the server.
#[test]
fn a_copy_of_a_yes_ends_with_its_lane_there() {
    for typed_on in ["laptop", "server"] {
        let s = level_there(false);
        s.asks("laptop", "scope");
        let id = s.asks("server", "scope");
        let now = Ledger::open(&s.path("server/ledger.db")).unwrap().now();
        s.chat(&[(true, "yes", &now.unwrap())]);
        let of = match typed_on {
            "laptop" => format!("server:{id}"),
            _ => id,
        };
        s.by_agent(typed_on, &["answer", &of, "yes", "--said", "yes"])
            .unwrap();
        s.inbox();
        s.on("server", &["work", "cancel", "1", "--reason=r"]);
        let (ok, out) = s.runs("laptop");
        assert!(!ok, "{typed_on}: {out}");
        let id = s.asks("laptop", "one_way");
        s.owner_says("laptop", &id, "yes");
        let (ok, out) = s.runs("laptop");
        assert!(!ok && out.contains("second yes"), "{typed_on}: {out}");
    }
}

/// The server cannot call the laptop: what it kept for it is fetched, and so is that it ended.
#[test]
fn a_fetched_yes_ends_when_it_is_taken_back_where_it_was_kept() {
    let s = Setup::new(BOTH);
    merged_with(&s, "laptop", json!([{"what": "tell ann", "when": "after"}]));
    let now = Ledger::open(&s.path("laptop/ledger.db")).unwrap().now();
    s.chat(&[(true, "done", &now.unwrap())]);
    let there = ["step", "done", "laptop:o/server#9", "tell ann"];
    s.by_agent("server", &[&there[..], &["--said", "done"]].concat())
        .unwrap_err();
    s.inbox();
    let yeses = || {
        let db = rusqlite::Connection::open(s.path("laptop/ledger.db")).unwrap();
        let sql = "SELECT count(*) FROM events WHERE payload_json->>'$.type' = 'yes'";
        db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
    };
    assert_eq!(yeses(), 1, "fetched");
    let back = [&["withdraw", "--why=not yet", "--"], &there[..]].concat();
    s.by_agent("server", &back).unwrap_err();
    let (ok, out) = s.as_lane(&["step", "done", "o/server#9", "tell ann"]);
    assert!(!ok && out.contains("took their yes back"), "{out}");
}

/// The laptop asked about the same thing before, so the server has its view, which does not list the
/// server's own question.
#[test]
fn a_view_says_nothing_of_a_question_asked_elsewhere() {
    let s = level_there(true);
    let id = s.asks("laptop", "scope");
    s.owner_says("laptop", &id, "yes");
    let (ok, out) = s.runs("laptop");
    assert!(ok, "{out}");
    s.inbox();
    let id = s.asks("server", "scope");
    s.answers_in_chat("laptop", "server", &id);
    let (ok, out) = s.runs("server");
    assert!(ok, "{out}");
}

/// The thing is on the laptop, where the owner answers the server's questions about it.
#[test]
fn an_answer_to_a_machine_that_then_sleeps_counts() {
    let approve = ["approve", "--machine=laptop", "--work=1"];
    let (s, one) = asked_there_about_here("--reason=question.one_way", &approve);
    s.answer_here(&one, "yes");
    let real = std::fs::read_to_string(s.path("server/chaperone.body")).unwrap();
    let here = real.replace("/server/ledger.db", "/laptop/ledger.db");
    s.script("server/chaperone", &here);
    let ask = [&ASK[..3], &["--reason=question.one_way"], &ASK[4..]].concat();
    let two = s.on("server", &[&ask[..], &["Sure?", "--"], &approve].concat());
    s.script("server/chaperone", &real);
    s.answer_here(&format!("server:{}", two["data"]["event_id"]), "yes");
    s.is_down(true);
    let (ok, out) = s.as_lane(&["approve", "--work=1"]);
    assert!(ok, "{out}");
}
