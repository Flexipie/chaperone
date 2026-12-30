//! A suite only a Mac can run (#727), through the binary: the server's ledger waits, the laptop's
//! timer asks over a fake `ssh`, and a local repo stands for GitHub.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use chaperone_core::ledger::{Actor, EventKind, Ledger, Mutation};
use common::git_with as git;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");
const LAPTOP: &str = "machine = 'laptop'\n[[remote]]\nmachine = 'server'\nssh = 'host'\n\
    [repos]\n'o/r' = ['laptop', 'server']\n";
const PROFILE: &str = "[tests]\ncommands = [[\"true\"]]\n[[tests.suites]]\nname = \"mac\"\n\
    needs = { system = \"macos\" }\ncommands = [[\"sh\", \"suite.sh\"]]\n";

struct Setup {
    dir: tempfile::TempDir,
    head: String,
}

impl Setup {
    /// Lane 1 of o/r on the server, whose tests passed there but for the suite `mac`, handed off
    /// ready with a YES verdict.
    fn new() -> Setup {
        Setup::of(PROFILE)
    }

    fn of(profile: &str) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Setup {
            dir,
            head: String::new(),
        };
        let d = s.dir.path().display().to_string();
        for made in ["laptop", "server", "wt", "slots"] {
            std::fs::create_dir(s.path(made)).unwrap();
        }
        let url = format!("[url \"{d}/github\"]\ninsteadOf = https://github.com/o/r.git\n");
        std::fs::write(s.path("gitconfig"), url).unwrap();
        std::fs::write(s.path("laptop/machines.toml"), LAPTOP).unwrap();
        s.script("claude", "exit 1");
        s.script("herdr", &format!(
            "case $2 in list) cat {d}/agents 2>/dev/null || exit 1;; prompt) [ -e {d}/deaf ] && exit 1; echo \"$*\" >> {d}/prompts;; esac"
        ));
        s.script("ssh", &format!(
            "[ -e {d}/down ] && {{ echo 'no route' >&2; exit 255; }}\n\
             [ -e {d}/hang ] && case \"$*\" in *\"$(cat {d}/hang)\"*) exec sleep 50;; esac\nwhile [ \"$1\" != -- ]; do shift; done\nshift 2\nPATH={d}/there:$PATH; exec sh -c \"$*\""
        ));
        std::fs::create_dir(s.path("there")).unwrap();
        let real =
            format!("CHAPERONE_TEST_SYSTEM=linux exec '{BIN}' --db {d}/server/ledger.db \"$@\"");
        s.script("there/chaperone", &real);
        let suite = format!("echo x >> {d}/ran\n[ ! -e {d}/fails ]\n");
        let wt = s.path("wt");
        let files: &[(&str, &[u8])] = &[
            (".chaperone/profile.toml", profile.as_bytes()),
            ("suite.sh", suite.as_bytes()),
        ];
        git(&wt, &["init", "-q", "-b", "main"], files);
        git(&wt, &["add", "."], &[]);
        git(&wt, &["commit", "-qm", "base"], &[]);
        git(
            &wt,
            &["clone", "-q", "--bare", ".", &format!("{d}/github")],
            &[],
        );
        git(
            &wt,
            &["remote", "add", "origin", &format!("{d}/github")],
            &[],
        );
        git(&wt, &["checkout", "-qb", "feat"], &[]);
        s.head = s.commit("one");
        s.github("OPEN");
        for machine in ["laptop", "server"] {
            s.on(machine, &["migrate"]);
        }
        let create = [
            "work",
            "create",
            "--title=t",
            "--source=github",
            "--source-id=o/r#1",
        ];
        s.on("server", &[&create[..], &["--repo=o/r"]].concat());
        let wt = format!("--worktree={d}/wt");
        s.on("server", &["work", "claim", "1", &wt, "--branch=feat"]);
        s.ready();
        s
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }

    fn script(&self, name: &str, body: &str) {
        common::program(self.path(name), body);
    }

    fn commit(&self, text: &str) -> String {
        let wt = self.path("wt");
        git(&wt, &["add", "."], &[("a.rs", text.as_bytes())]);
        git(&wt, &["commit", "-qm", text], &[]);
        git(&wt, &["push", "-q", "origin", "feat"], &[]);
        git(&wt, &["rev-parse", "HEAD"], &[])
    }

    fn github(&self, state: &str) {
        let d = self.dir.path().display().to_string();
        let pr = json!({"state": state, "headRefOid": self.head, "mergedAt": "2026-12-24T10:00:00Z",
            "mergeCommit": {"oid": "e".repeat(40)}});
        std::fs::write(self.path("pr"), pr.to_string()).unwrap();
        let threads = json!({"data": {"p": {"pullRequest": {"state": "OPEN",
            "reviewThreads": {"totalCount": 0, "nodes": []}}}}});
        self.script(
            "gh",
            &format!(
                "case \"$*\" in *reviewThreads*) echo '{threads}'; exit;;\n\
             *'/pulls/9 '*) echo '{{\"base\":\"main\"}}'; exit;;\n\
             *defaultBranchRef*|*qualifiedName*) echo main $(git -C {d}/github rev-parse main); exit;; esac\n\
             case $2 in view) cat {d}/pr;; graphql) echo '{{\"isMergeQueueEnabled\":false}}';;\n\
             merge) sed -i.old s/OPEN/MERGED/ {d}/pr;; *) exit 1;; esac"
            ),
        );
    }

    fn command(&self, machine: &str, args: &[&str]) -> Command {
        let path = format!("{}:{}", self.dir.path().display(), common::path());
        let system = if machine == "laptop" {
            "macos"
        } else {
            "linux"
        };
        let mut cmd = Command::new(BIN);
        cmd.arg("--db")
            .arg(self.path(machine).join("ledger.db"))
            .args(args);
        cmd.env("PATH", path)
            .env("CHAPERONE_TEST_SYSTEM", system)
            .env("CHAPERONE_SLOT_DIR", self.path("slots"))
            .env("GIT_CONFIG_GLOBAL", self.path("gitconfig"));
        cmd
    }

    fn by(&self, machine: &str, who: &str, args: &[&str]) -> Output {
        let mut cmd = self.command(machine, args);
        cmd.envs([("DAISY_AGENT", who), ("DAISY_SESSION", who)]);
        cmd.output().unwrap()
    }

    fn on(&self, machine: &str, args: &[&str]) -> Value {
        let out = self.by(machine, "lane", args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take()
    }

    fn apply(&self, payloads: &[Value]) {
        let who = Actor {
            agent: Some("v".into()),
            session: Some("v".into()),
        };
        let ledger = Ledger::open(&self.path("server/ledger.db")).unwrap();
        for payload in payloads {
            let mut payload = payload.clone();
            payload["outcome"] = json!("ran");
            payload["producer"] = json!({"kind": "harness"});
            let check = Mutation::Event {
                kind: EventKind::CheckFinished,
                lane_id: Some(1),
                spec_id: None,
                payload: serde_json::from_value(payload).unwrap(),
            };
            ledger
                .apply(&who, None, &ledger.now().unwrap(), check)
                .unwrap();
        }
    }

    fn ready(&self) {
        let ran = self.on("server", &["check", "run", "tests", "--work=1"]);
        assert_eq!(ran["payload"]["not_run"][0]["name"], "mac", "{ran}");
        let head = &self.head;
        self.apply(&[
            json!({"check": "diff", "head_sha": head, "required_reviews": [], "code_lines": 1,
                "changes_code": true, "uncounted_files": 0}),
            json!({"check": "plan_check", "head_sha": head}),
            json!({"check": "tidy", "head_sha": head, "open": []}),
            json!({"check": "smoke", "head_sha": head, "result": "pass"}),
            json!({"check": "review", "head_sha": head, "complete": true, "open": []}),
            json!({"check": "merge_verdict", "head_sha": head, "decision": "yes"}),
        ]);
        let handoff = json!({"summary": "s", "commit": head, "pull_request": "o/r#9", "ready": true,
            "status": "review", "next_action": "needs you: review and merge o/r#9",
            "brief": {"problem": "p", "solution": "s"}});
        std::fs::write(self.path("handoff"), handoff.to_string()).unwrap();
        let file = self.path("handoff").display().to_string();
        self.on("server", &["work", "handoff", "1", &file]);
    }

    fn merge(&self) -> Result<Value, String> {
        let out = self.by("server", "owner", &["merge", "--work=1"]);
        let v = |of: &[u8]| serde_json::from_slice::<Value>(of).unwrap();
        match out.status.success() {
            true => Ok(v(&out.stdout)["data"].take()),
            false => Err(v(&out.stderr)["error"]["message"].as_str().unwrap().into()),
        }
    }

    /// The laptop's timer, and the end of what it started.
    fn timer(&self) -> Value {
        let out = self.command("laptop", &["queue", "run"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let did = serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"]["suites"].take();
        let until = Instant::now() + Duration::from_secs(60);
        while !did["started"].is_null()
            && self.board()["1:".to_owned() + &self.head + ":mac"]["taken"].is_object()
        {
            assert!(Instant::now() < until, "it never ended: {did}");
            std::thread::sleep(Duration::from_millis(50));
        }
        did
    }

    fn board(&self) -> Value {
        let text = std::fs::read(self.path("server/ledger.db.suites")).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    /// Every time in the server's file of offers, so many minutes earlier.
    fn earlier(&self, mins: u64) {
        fn back(v: &mut Value, secs: u64) {
            match v {
                Value::Object(map) => map.iter_mut().for_each(|(k, v)| match v.as_u64() {
                    Some(at) if k == "at" || k == "since" => *v = json!(at - secs),
                    _ => back(v, secs),
                }),
                Value::Array(list) => list.iter_mut().for_each(|v| back(v, secs)),
                _ => {}
            }
        }
        let mut board = self.board();
        back(&mut board, mins * 60);
        std::fs::write(self.path("server/ledger.db.suites"), board.to_string()).unwrap();
    }

    fn job(&self) -> Value {
        json!({"work_id": 1, "repo": "o/r", "head": self.head, "suite": "mac"})
    }

    /// `suite <command>` on the server as another machine's chaperone runs it, under `env`.
    fn suite(&self, command: &str, input: &Value, env: &[(&str, &str)]) -> Result<Value, String> {
        let mut cmd = self.command("server", &["suite", command]);
        cmd.env("CHAPERONE_LOCAL", "1").envs(env.iter().copied());
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let v = |of: &[u8]| serde_json::from_slice::<Value>(of).unwrap();
        match out.status.success() {
            true => Ok(v(&out.stdout)["data"].take()),
            false => Err(v(&out.stderr)["error"]["message"].as_str().unwrap().into()),
        }
    }

    /// Whether `machine`, which asks now, gets the suite.
    fn gets(&self, machine: &str, free: bool) -> bool {
        let offer = json!({"machine": {"name": machine, "system": "macos"}, "free": free,
            "jobs": [self.job()], "running": null});
        self.suite("offer", &offer, &[]).unwrap()["take"] == self.job()
    }

    fn report(&self, result: &str) -> Value {
        json!({"job": self.job(), "machine": {"name": "laptop", "system": "macos"}, "error": null,
            "result": result, "tree": "t", "profile": "p", "bin": "b", "version": "v",
            "text": "out", "fields": {"elapsed_ms": 5, "decision": "yes"}})
    }

    fn results(&self) -> Vec<Value> {
        let conn = rusqlite::Connection::open(self.path("server/ledger.db")).unwrap();
        let sql = "SELECT payload_json FROM events WHERE payload_json->>'$.only_suites' = 1";
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.map(|r| serde_json::from_str(&r.unwrap()).unwrap())
            .collect()
    }

    fn lane(&self) -> Value {
        self.on("server", &["lanes"])["items"][0].take()
    }

    fn inbox(&self) -> String {
        let out = self.by("server", "owner", &["inbox"]);
        String::from_utf8(out.stdout).unwrap()
    }

    fn runs(&self) -> usize {
        std::fs::read_to_string(self.path("ran"))
            .unwrap_or_default()
            .lines()
            .count()
    }
}

fn agents(s: &Setup, status: &str) {
    let list = json!({"result": {"agents": [{"name": "lane", "agent_status": status}]}});
    std::fs::write(s.path("agents"), list.to_string()).unwrap();
}

#[test]
fn a_mac_runs_the_suite_once_and_then_the_lane_merges() {
    let s = Setup::new();
    let why = s.merge().unwrap_err();
    assert!(
        why.starts_with("it waits for a Mac: mac has not run on "),
        "{why}"
    );
    let waits = "waits for a Mac: mac needs a Mac, and none is awake (none has asked yet)";
    let lane = s.lane();
    assert_eq!(
        (&lane["lane"], &lane["why"]),
        (&json!("in review"), &json!(waits))
    );
    let inbox = s.inbox();
    assert!(
        inbox.starts_with("waits for a Mac  o/r#1  mac needs a Mac"),
        "{inbox}"
    );
    let page = s.by("server", "owner", &["lane", "1"]).stdout;
    assert!(String::from_utf8(page).unwrap().contains(waits));

    let verdict = |d: &str| json!({"check": "merge_verdict", "head_sha": s.head, "decision": d});
    s.apply(&[verdict("no")]);
    let page = String::from_utf8(s.by("server", "owner", &["lane", "1"]).stdout).unwrap();
    assert!(
        page.contains("no longer holds") && !page.contains("waits for a Mac:"),
        "{page}"
    );
    s.apply(&[verdict("yes")]);

    let did = s.timer();
    assert_eq!(
        (&did["started"], &did["for"]),
        (&s.job(), &json!("server")),
        "{did}"
    );
    let ran = &s.results()[0];
    assert_eq!(ran["result"], "pass", "{ran}");
    assert_eq!(ran["head_sha"], json!(s.head));
    assert_eq!(ran["machine"], json!({"name": "laptop", "system": "macos"}));
    assert_eq!(
        (&ran["dirty"], &ran["suites"]),
        (&json!(false), &json!(["mac"]))
    );
    assert_eq!(s.timer()["started"], Value::Null);
    let again = s.on("server", &["check", "run", "tests", "--work=1"]);
    assert_eq!(again["replayed"], true);
    assert_eq!(
        (s.lane()["lane"].as_str(), s.runs()),
        (Some("needs you"), 1)
    );
    assert_eq!(s.merge().unwrap()["merge_sha"], "e".repeat(40));
}

#[test]
fn a_failed_suite_stops_the_merge_and_tells_the_lane_once() {
    let s = Setup::new();
    std::fs::write(s.path("fails"), "").unwrap();
    agents(&s, "idle");
    s.timer();
    assert_eq!(s.results()[0]["result"], "fail");
    let why = s.merge().unwrap_err();
    assert!(why.starts_with("the lane is not ready: "), "{why}");
    assert!(
        s.inbox()
            .starts_with("failed on a Mac  o/r#1  mac on laptop"),
        "{}",
        s.inbox()
    );
    let prompts = || std::fs::read_to_string(s.path("prompts")).unwrap_or_default();
    agents(&s, "blocked");
    s.on("server", &["queue", "run"]);
    assert_eq!(prompts(), "");
    agents(&s, "idle");
    std::fs::write(s.path("deaf"), "").unwrap();
    s.on("server", &["queue", "run"]);
    std::fs::remove_file(s.path("deaf")).unwrap();
    assert_eq!(prompts(), "");
    let lane = s.lane();
    let why = lane["why"].as_str().unwrap();
    assert!(
        lane["lane"] == "in review" && why.starts_with("failed on a Mac: mac on laptop"),
        "{lane}"
    );
    let page = s.by("server", "owner", &["lane", "1"]).stdout;
    assert!(
        String::from_utf8(page)
            .unwrap()
            .contains("failed on a Mac: mac on laptop")
    );
    s.on("server", &["queue", "run"]);
    s.on("server", &["queue", "run"]);
    let told = prompts();
    assert_eq!(
        told.matches("Chaperone (ci): mac failed on laptop").count(),
        1,
        "{told}"
    );
    std::fs::remove_file(s.path("fails")).unwrap();
    assert_eq!((s.timer()["started"].clone(), s.runs()), (Value::Null, 1));
    s.on("server", &["check", "run", "tests", "--work=1"]);
    assert!(
        s.merge()
            .unwrap_err()
            .starts_with("the lane is not ready: ")
    );
}

#[test]
fn only_a_result_the_lane_waits_for_is_recorded() {
    let mut s = Setup::new();
    let send = |s: &Setup, report: &Value| s.suite("record", report, &[]);
    let mut other = s.report("pass");
    other["job"]["suite"] = json!("windows");
    assert!(
        send(&s, &other)
            .unwrap_err()
            .contains("does not wait for windows")
    );
    let mut linux = s.report("pass");
    linux["machine"]["system"] = json!("linux");
    assert!(send(&s, &linux).unwrap_err().contains("runs linux"));
    assert!(
        send(&s, &s.report("yes"))
            .unwrap_err()
            .contains("is no result")
    );

    let lane = [("DAISY_AGENT", "lane"), ("DAISY_SESSION", "lane")];
    for env in [
        &lane[..],
        &[("CHAPERONE_WORK", "1")],
        &[("DAISY_AGENT", "owner"), ("DAISY_SESSION", "lane")],
    ] {
        s.suite("record", &s.report("pass"), env).unwrap_err();
    }
    let direct = s.by("server", "owner", &["suite", "record"]);
    assert!(!direct.status.success());

    let old = s.report("pass");
    s.commit("not handed off");
    assert!(!s.gets("laptop", true), "its result would be refused");
    s.head = s.commit("two");
    assert!(send(&s, &old).unwrap_err().contains("may have moved"));
    assert!(s.results().is_empty());
    s.ready();
    std::fs::rename(s.path("wt"), s.path("moved")).unwrap();
    assert!(
        s.gets("laptop", true),
        "a lane whose worktree is gone still merges"
    );
    let first = send(&s, &s.report("pass")).unwrap();
    let again = send(&s, &s.report("pass")).unwrap();
    assert_eq!(
        (&first["event_id"], &again["replayed"]),
        (&again["event_id"], &json!(true))
    );
    let stored = s.results();
    assert_eq!((stored.len(), &stored[0]["decision"]), (1, &Value::Null));
}

#[test]
fn one_machine_at_a_time_and_a_sleeping_one_loses_it() {
    let s = Setup::new();
    assert!(s.gets("a", true));
    assert!(!s.gets("b", true));
    assert!(s.gets("a", true), "one that starts again goes on with it");
    let why = s.lane()["why"].as_str().unwrap().to_string();
    assert!(
        why.contains("mac runs on a (awake, a free slot, never timed)"),
        "{why}"
    );
    s.earlier(10);
    let running = json!({"machine": {"name": "a", "system": "macos"}, "free": false,
        "jobs": [], "running": s.job()});
    s.suite("offer", &running, &[]).unwrap();
    s.earlier(10);
    assert!(!s.gets("b", true), "it was heard of 10 minutes ago");
    s.earlier(10);
    assert!(s.gets("b", true));
}

#[test]
fn a_free_machine_goes_first_then_the_quicker_one() {
    let s = Setup::new();
    let took = |machine: &str, ms: u64| {
        json!({"check": "tests", "head_sha": "b".repeat(40), "result": "pass", "only_suites": true,
            "suites": ["mac"], "elapsed_ms": ms, "machine": {"name": machine}})
    };
    s.apply(&[took("slow", 900_000), took("quick", 60_000)]);
    let forget = || std::fs::remove_file(s.path("server/ledger.db.suites")).unwrap();
    let offered = |machines: &[(&str, bool)]| {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let offers = machines
            .iter()
            .map(|(m, free)| (m.to_string(), json!({"at": at.as_secs(), "free": free})));
        let offers: serde_json::Map<_, _> = offers.collect();
        let id = format!("1:{}:mac", s.head);
        let board = json!({id: {"offers": offers, "taken": null, "error": null}});
        std::fs::write(s.path("server/ledger.db.suites"), board.to_string()).unwrap();
    };
    offered(&[("quick", true)]);
    assert!(!s.gets("slow", true));
    offered(&[("quick", false)]);
    assert!(s.gets("slow", true));
    offered(&[("quick", true)]);
    assert!(s.gets("new", true), "one never timed goes first");
    forget();
    std::fs::write(s.path("server/ledger.db.suites"), "{broken").unwrap();
    assert!(s.lane()["why"].as_str().unwrap().contains("none is awake"));
    assert!(
        !s.gets("slow", true),
        "the quicker one may not have asked yet"
    );
    s.earlier(7);
    assert!(s.gets("slow", true));
}

#[test]
fn the_owners_machine_is_the_only_one_that_gets_it() {
    let s = Setup::new();
    let fixed = "machine = 'server'\n[checks.'o/r']\nmac = 'mini'\n";
    std::fs::write(s.path("server/machines.toml"), fixed).unwrap();
    assert!(!s.gets("laptop", true));
    let why = s.lane()["why"].as_str().unwrap().to_string();
    assert!(
        why.contains("mac needs mini, as machines.toml says, which is not awake"),
        "{why}"
    );
    assert!(s.gets("mini", false));
}

#[test]
fn a_mac_runs_only_the_repos_its_owner_names_and_says_why_it_could_not() {
    let s = Setup::new();
    let file = s.path("laptop/machines.toml");
    for repos in ["", "[repos]\n'o/r' = ['server']\n"] {
        let text = LAPTOP.split("[repos]").next().unwrap().to_owned() + repos;
        std::fs::write(&file, text).unwrap();
        assert_eq!(s.timer()["started"], Value::Null, "{repos}");
    }
    assert_eq!(s.board(), Value::Null);
    std::fs::write(&file, LAPTOP).unwrap();
    let github: &Path = &s.path("github");
    std::fs::rename(github, s.path("gone")).unwrap();
    assert_eq!(s.timer()["started"], s.job());
    let why = s.lane()["why"].as_str().unwrap().to_string();
    assert!(
        why.contains("mac could not be run: laptop: git fetch"),
        "{why}"
    );
    assert_eq!((s.results().len(), s.runs()), (0, 0));
    std::fs::rename(s.path("gone"), github).unwrap();
    s.timer();
    assert_eq!(s.results()[0]["result"], "pass");
}

const TWO: &str = "[tests]\ncommands = [[\"true\"]]\n[[tests.suites]]\nname = \"mac\"\n\
    needs = { system = \"macos\" }\ncommands = [[\"sh\", \"suite.sh\"]]\n[[tests.suites]]\n\
    name = \"two\"\nneeds = { system = \"macos\" }\ncommands = [[\"true\"]]\n";

impl Setup {
    /// The suite `machine` gets when it offers both of [`TWO`].
    fn gets_of_two(&self, machine: &str) -> Value {
        let mut two = self.job();
        two["suite"] = json!("two");
        let offer = json!({"machine": {"name": machine, "system": "macos"}, "free": true,
            "jobs": [self.job(), two], "running": null});
        self.suite("offer", &offer, &[]).unwrap()["take"]["suite"].take()
    }
}

#[test]
fn a_suite_that_cannot_be_run_lets_the_others_go_first() {
    let s = Setup::of(TWO);
    assert_eq!(s.gets_of_two("a"), "mac");
    let mut report = s.report("");
    report["machine"]["name"] = json!("a");
    report["error"] = json!("no disk");
    s.suite("record", &report, &[]).unwrap();
    let why = s.lane()["why"].as_str().unwrap().to_string();
    assert!(why.contains("mac could not be run: a: no disk"), "{why}");
    assert_eq!(s.gets_of_two("a"), "two");
}

#[test]
fn a_machine_that_runs_a_suite_does_not_keep_the_next_from_an_idle_one() {
    let s = Setup::of(TWO);
    let took = |machine: &str, ms: u64| {
        json!({"check": "tests", "head_sha": "b".repeat(40), "result": "pass", "only_suites": true,
            "suites": ["two"], "elapsed_ms": ms, "machine": {"name": machine}})
    };
    s.apply(&[took("quick", 60_000), took("slow", 900_000)]);
    assert_eq!(s.gets_of_two("quick"), "mac");
    s.earlier(7);
    assert_eq!(s.gets_of_two("slow"), "two");
}

#[test]
fn what_a_machine_took_and_no_lane_waits_for_does_not_make_it_busy() {
    let s = Setup::new();
    assert!(s.gets("quick", true));
    let mut board = s.board();
    let old = board[format!("1:{}:mac", s.head)].take();
    let file = s.path("server/ledger.db.suites");
    std::fs::write(&file, json!({"1:old:mac": old}).to_string()).unwrap();
    assert!(s.gets("quick", true));
    assert_eq!(s.board()["1:old:mac"]["taken"], Value::Null);
}

#[test]
fn a_suite_that_runs_out_of_time_failed() {
    let profile = PROFILE.replacen("[tests]\n", "[tests]\ntimeout_secs = 5\n", 1);
    let s = Setup::of(&profile.replace("\"sh\", \"suite.sh\"", "\"sleep\", \"60\""));
    s.timer();
    let ran = s.results();
    assert_eq!(ran.len(), 1, "{}", s.lane());
    assert_eq!(
        (&ran[0]["result"], &ran[0]["timed_out"]),
        (&json!("fail"), &json!(true))
    );
}

#[test]
fn a_worktree_that_cannot_be_read_is_said_and_refuses_no_offer() {
    let s = Setup::new();
    std::fs::rename(s.path("wt/.git"), s.path("git")).unwrap();
    std::fs::write(s.path("wt/.git"), "gitdir: /nowhere").unwrap();
    assert_eq!(s.timer()["started"], Value::Null);
    let board = s.board().to_string();
    assert!(board.contains("could not read"), "{board}");
}

#[test]
fn a_mac_offers_while_the_read_of_all_lanes_times_out() {
    let s = Setup::new();
    std::fs::write(s.path("hang"), "'lanes'").unwrap();
    let out = s.command("laptop", &["queue", "run"]).output().unwrap();
    let ran = &serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"];
    let suites = json!({"started": s.job(), "for": "server", "errors": []});
    assert_eq!(ran["suites"], suites);
    let read = std::fs::read_to_string(s.path("laptop/machines-last/server-lanes.json")).unwrap();
    assert!(read.contains("nothing in 20s"), "{read}");
}

#[test]
fn the_timer_says_why_a_machine_was_not_offered_to() {
    let s = Setup::new();
    let errors = || s.timer()["errors"].to_string();
    let ledger = s.path("server/ledger.db").display().to_string();
    s.script(
        "there/chaperone",
        &format!("[ $2 = wanted ] && set -- suite none\nexec '{BIN}' --db {ledger} \"$@\""),
    );
    let old = errors();
    assert!(old.contains("update chaperone on server"), "{old}");
    s.script("there/chaperone", "echo '{\"ok\": true, \"data\": {}}'");
    let odd = errors();
    assert!(odd.contains("server: its suites that wait"), "{odd}");
    std::fs::write(s.path("hang"), "'wanted'").unwrap();
    let slow = errors();
    assert!(
        slow.contains("server did not answer: nothing in 20s, the link or server is too slow"),
        "{slow}"
    );
    assert_eq!(s.board(), Value::Null);
}

#[test]
fn what_waits_is_only_the_suites_not_run_on_the_lanes_commit_now() {
    let s = Setup::new();
    let wanted = |system: &str| {
        let mut read = s.command("server", &["suite", "wanted", "--system", system]);
        let out = read.env("DAISY_CLI_READONLY", "1").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"]["items"].take()
    };
    let mut job = s.job();
    job["needs"] = json!({"system": "macos", "tools": []});
    assert_eq!(wanted("macos"), json!([job]));
    assert_eq!(wanted("linux"), json!([]));
    s.commit("not handed off");
    assert_eq!(wanted("macos"), json!([]));
    git(&s.path("wt"), &["reset", "-q", "--hard", &s.head], &[]);
    s.suite("record", &s.report("pass"), &[]).unwrap();
    assert_eq!(wanted("macos"), json!([]));
}
