//! `queue` through the binary, `queue run` with a fake `spawn` on PATH.

mod common;

use std::path::PathBuf;
use std::process::{Command, Output};

use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::queue::Level;
use serde_json::{Value, json};

/// Creates and claims the lane of its key, as the real one does.
const CLAIM: &str = r#"for key; do :; done
id=$("$BIN" --db "$DB" work create --source github --source-id "$key" --title t --kind code \
  --pr-flow pr --agent lane --session w | sed -n 's/^ *"id": \([0-9]*\).*/\1/p')
"$BIN" --db "$DB" work claim "$id" --agent lane --session w >&2 || exit 1
"#;
const STARTED: &str = r#"echo '{"status":"started","why":"work 90% left"}'"#;

const TOOK: &str = r#""$BIN" --db "$DB" work heartbeat "$id" --agent lane --session w >&2"#;

struct Machine {
    dir: tempfile::TempDir,
}

impl Machine {
    /// A ledger with room for nine lanes and `o/r` switched on, whose
    /// `spawn` logs its arguments and runs `body`.
    fn new(body: &str) -> Machine {
        let dir = tempfile::tempdir().unwrap();
        let m = Machine { dir };
        let checkout = m.path("checkout");
        for args in [
            &["init", "-q", checkout.to_str().unwrap()][..],
            &[
                "-C",
                checkout.to_str().unwrap(),
                "remote",
                "add",
                "origin",
                "git@github.com:o/r.git",
            ],
        ] {
            assert!(Command::new("git").args(args).status().unwrap().success());
        }
        std::fs::create_dir(m.path("bin")).unwrap();
        m.claude("cat \"$LOG.usage\"");
        m.spawn(body);
        m.run(&["migrate"]);
        m.run(&["queue", "limit", "9"]);
        let ledger = Ledger::open(&m.path("ledger.db")).unwrap();
        let who = Actor {
            agent: Some("owner".into()),
            session: Some("s".into()),
        };
        let path = checkout.canonicalize().unwrap();
        let path = path.to_str().unwrap();
        let auto = ledger.level_set(&who, "o/r", Level::Auto, path, None, false);
        auto.unwrap().unwrap();
        let started = ledger.orchestrator_start(&who, "o/r", None, "w");
        let session = started.unwrap().unwrap().payload.rest["session"].clone();
        let woken = ledger.orchestrator_woken(&who, "o/r", session.as_str().unwrap(), &[]);
        woken.unwrap().unwrap();
        m
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn spawn(&self, body: &str) {
        let script = format!("echo \"$@\" >>\"$LOG\"\n{body}\n");
        common::program(self.path("bin/spawn"), script);
    }

    fn claude(&self, body: &str) {
        let script = format!("{body}\n");
        common::program(self.path("bin/claude"), script);
    }

    fn usage(&self, used: &str) {
        let week = format!(
            "Current week (all models): {used}% used · resets {} at 7pm (UTC)",
            common::in_days(3)
        );
        std::fs::write(self.path("log.usage"), week).unwrap();
        self.age_readings();
    }

    fn age_readings(&self) {
        for file in std::fs::read_dir(self.path("claude-usage"))
            .into_iter()
            .flatten()
        {
            let file = file.unwrap().path();
            if file.extension().is_some_and(|e| e == "json") {
                let mut kept: Value =
                    serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
                kept["tried_at"] = 0.into();
                std::fs::write(file, kept.to_string()).unwrap();
            }
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chaperone"));
        cmd.arg("--db")
            .arg(self.path("ledger.db"))
            .args(args)
            .envs([("DAISY_AGENT", "owner"), ("DAISY_SESSION", "s")])
            .env_remove("CHAPERONE_WORK")
            .env("BIN", env!("CARGO_BIN_EXE_chaperone"))
            .env("DB", self.path("ledger.db"))
            .env("LOG", self.path("log"))
            .env("CHAPERONE_START_WAIT", "1")
            .env("CHAPERONE_DAISY_CLI", self.path("daisy"))
            .env("PATH", common::bare_path(&self.path("bin")));
        cmd
    }

    fn run(&self, args: &[&str]) -> Value {
        data(args, self.command(args).output().unwrap())
    }

    fn inbox(&self) -> Vec<String> {
        let out = self.command(&["inbox"]).output().unwrap();
        let lines = String::from_utf8(out.stdout).unwrap();
        let lines = lines.lines().filter(|l| {
            let orchestrator = ["looked after  ", "not looked after  ", "not woken  "];
            !l.starts_with("  ") && !orchestrator.iter().any(|state| l.starts_with(state))
        });
        lines.map(String::from).collect()
    }

    fn calls(&self) -> usize {
        std::fs::read_to_string(self.path("log")).map_or(0, |log| log.lines().count())
    }
}

fn data(args: &[&str], out: Output) -> Value {
    assert!(out.status.success(), "{args:?}: {out:?}");
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone()
}

/// `queue add --agent` is the CLI that runs the lane, never the writer.
#[test]
fn the_agent_of_an_item_is_not_who_queued_it() {
    let m = Machine::new("");
    let tracker = ["core-7", "--repo", "o/r", "--agent", "codex", "--direct"];
    m.run(&[&["queue", "add"][..], &tracker].concat());
    let next = m.run(&["queue", "next"]);
    assert_eq!(next["start"][0]["key"], "CORE-7");
    assert_eq!(next["start"][0]["agent"], "codex");
}

#[test]
fn two_runs_at_once_start_an_item_once() {
    let hold = "touch \"$LOG.in\"; while [ ! -e \"$LOG.go\" ]; do sleep 0.02; done";
    let m = Machine::new(&format!("{hold}\n{CLAIM}{STARTED}"));
    m.run(&["queue", "add", "o/r#1", "--direct", "--agent", "claude"]);
    let first = m
        .command(&["queue", "run"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    while !m.path("log.in").exists() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let second = m.command(&["queue", "run"]).output().unwrap();
    assert_eq!(second.status.code(), Some(4), "{second:?}");
    std::fs::write(m.path("log.go"), "").unwrap();

    let ran = data(&["queue", "run"], first.wait_with_output().unwrap());
    assert_eq!(ran["started"][0]["key"], "o/r#1");
    let why = "next in the queue, with 0 of 9 lanes working; plan: work 90% left";
    assert_eq!(ran["started"][0]["why"], why);
    let checkout = std::fs::canonicalize(m.path("checkout")).unwrap();
    let call = format!(
        "--repo {} --no-focus --agent claude o/r#1\n",
        checkout.display()
    );
    assert_eq!(std::fs::read_to_string(m.path("log")).unwrap(), call);
    assert_eq!(m.run(&["queue", "list"])["items"], serde_json::json!([]));
}

#[test]
fn a_start_that_fails_twice_waits_for_someone() {
    let m = Machine::new("echo 'spawn: no wifi' >&2; exit 1");
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    assert_eq!(
        m.run(&["queue", "run"])["failed"][0]["why"],
        "spawn: no wifi"
    );
    assert_eq!(m.run(&["queue", "next"])["stops"], serde_json::json!([]));
    m.run(&["queue", "run"]);
    m.run(&["queue", "run"]);
    assert_eq!(m.calls(), 2);
    let stop = &m.run(&["queue", "next"])["stops"][0];
    assert_eq!(stop["key"], "o/r#1");
    let why = stop["why"].as_str().unwrap();
    assert!(
        why.starts_with("its start failed 2 times: spawn: no wifi"),
        "{why}"
    );
    assert_eq!(m.inbox(), [format!("not starting  o/r#1  {why}")]);
}

#[test]
fn a_spawn_that_claimed_no_lane_did_not_start_one() {
    let m = Machine::new(STARTED);
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"], serde_json::json!([]));
    let why = "spawn said it started, but no lane was claimed";
    assert_eq!(ran["failed"][0]["why"], why);
}

#[test]
fn an_item_queued_again_after_a_failed_start_can_be_claimed() {
    let keyed = CLAIM.replace("--pr-flow", "--idempotency-key \"lane:$key\" --pr-flow");
    let m = Machine::new(&keyed.replace("\"$BIN\" --db \"$DB\" work claim", "exit 1; :"));
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    assert_eq!(m.run(&["queue", "run"])["failed"][0]["key"], "o/r#1");
    m.run(&["queue", "remove", "o/r#1"]);
    assert_eq!(m.run(&["work", "get", "1"])["status"], "cancelled");
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    m.spawn(&format!("{keyed}{STARTED}"));
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"][0]["work_id"], 1, "{ran}");
}

#[test]
fn a_spawn_that_dies_after_the_claim_shows_until_the_lane_works() {
    let m = Machine::new(&format!("{CLAIM}echo 'spawn: no pane' >&2; exit 1"));
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    let id = m.run(&["queue", "run"])["failed"][0]["work_id"].to_string();
    let why = "spawn failed after work item 1 was claimed: spawn: no pane";
    assert_eq!(m.inbox(), [format!("not starting  o/r#1  {why}")]);
    let lane = m.run(&["work", "get", &id]);
    assert_eq!(lane["status"], "claimed", "it may be someone else's");

    let handoff = m.path("handoff.json");
    let active = r#"{"summary":"s","status":"active","next_action":"n","brief":{"goal":"g"}}"#;
    std::fs::write(&handoff, active).unwrap();
    let args = ["work", "handoff", &id, handoff.to_str().unwrap()];
    m.run(&[&args[..], &["--agent", "lane", "--session", "w"]].concat());
    assert_eq!(m.inbox(), [""; 0], "no stop is left");
}

#[test]
fn a_queued_slice_starts_with_its_parent_spec() {
    let m = Machine::new(&format!("{CLAIM}{STARTED}"));
    let body = m.path("spec.md");
    std::fs::write(&body, "## slice 1: s  (o/r#2)\ndone when: x\n").unwrap();
    let spec = ["--parent", "o/r#1", "--file"];
    m.run(&[&["spec", "create"][..], &spec, &[body.to_str().unwrap()]].concat());
    m.run(&["queue", "add", "o/r#2", "--direct"]);
    m.run(&["queue", "run"]);
    let log = std::fs::read_to_string(m.path("log")).unwrap();
    assert!(log.ends_with("--spec o/r#1 o/r#2\n"), "{log}");
}

#[test]
fn what_stops_every_start_is_recorded_once_and_charged_to_no_item() {
    let m = Machine::new("echo 'spawn: no plan with 15% left' >&2; exit 3");
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    m.run(&["queue", "add", "o/r#2", "--direct"]);
    let first = m.run(&["queue", "run"]);
    assert_eq!(first["stopped"], "spawn: no plan with 15% left");
    m.spawn("echo 'spawn: no plan with 14% left' >&2; exit 3");
    m.run(&["queue", "run"]);
    assert_eq!(m.calls(), 2, "a run ends at the first");
    let next = m.run(&["queue", "next"]);
    assert_eq!(next["stops"][0]["why"], "spawn: no plan with 15% left");
    assert_eq!(next["start"][0]["failed"], 0);
    let row = "not starting  the queue  spawn: no plan with 15% left";
    assert_eq!(m.inbox(), [row]);

    m.spawn(&format!("{CLAIM}{STARTED}"));
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"].as_array().unwrap().len(), 2);
    assert_eq!(m.run(&["queue", "next"])["stopped"], Value::Null);
}

#[test]
fn no_spawn_on_path_is_no_items_failure() {
    let m = Machine::new("");
    std::fs::remove_file(m.path("bin/spawn")).unwrap();
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    let stopped = m.run(&["queue", "run"])["stopped"].to_string();
    assert!(stopped.contains("spawn did not start"), "{stopped}");
    assert_eq!(m.run(&["queue", "next"])["start"][0]["failed"], 0);

    m.spawn("echo 'spawn: no plan' >&2; exit 3");
    m.run(&["queue", "run"]);
    let next = m.run(&["queue", "next"]);
    assert_eq!(next["stopped"], "spawn: no plan", "the reason now");
}

#[test]
fn a_run_follows_a_queue_that_changes_under_it() {
    let q = "\"$BIN\" --db \"$DB\" queue";
    let m = Machine::new(&format!("{q} remove o/r#1 >&2; echo gone >&2; exit 1"));
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    m.run(&["queue", "add", "o/r#2", "--direct"]);
    m.run(&["queue", "run"]);
    assert_eq!(m.calls(), 2, "o/r#2 is tried after o/r#1 was removed");

    m.run(&["queue", "add", "o/r#3", "--direct"]);
    m.spawn(&format!("{q} pause >&2\n{CLAIM}{STARTED}"));
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"][0]["key"], "o/r#2");
    assert_eq!(m.calls(), 3, "paused before o/r#3");
    m.run(&["queue", "resume"]);
    assert_eq!(m.run(&["queue", "next"])["start"][0]["key"], "o/r#3");
}

#[test]
fn a_repo_at_its_ready_cap_starts_nothing_and_says_so_once() {
    let m = Machine::new(&format!("{CLAIM}{STARTED}"));
    let checkout = m.path("checkout");
    let on = [
        "queue",
        "level",
        "auto",
        checkout.to_str().unwrap(),
        "--ready",
        "1",
    ];
    m.run(&on);
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    let id = m.run(&["queue", "run"])["started"][0]["work_id"].to_string();
    finish(&m, &id);
    m.run(&["queue", "add", "o/r#2", "--direct"]);
    m.run(&["queue", "add", "o/r#3", "--direct"]);

    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"], serde_json::json!([]));
    assert_eq!(m.calls(), 1);
    let stops = m.run(&["queue", "next"])["stops"].clone();
    let why = format!(
        "nothing can start: no lane works, and all that is queued (2) waits for you to merge or \
         answer; o/r: its ready PRs are at the cap of 1 (to change it: `chaperone queue level auto {} \
         --ready <n>`)",
        std::fs::canonicalize(&checkout).unwrap().display()
    );
    let one = serde_json::json!([{ "repo": null, "key": null, "why": why }]);
    assert_eq!(stops, one);
    let row = format!("not starting  the queue  {why}");
    assert_eq!(m.inbox()[1..], [row], "after the ready lane");
}

fn finish(m: &Machine, id: &str) {
    let lane = m.run(&["work", "get", id]);
    let at = lane["updated_at"].as_str().unwrap();
    let pr = ["--pr", "o/r#10", "--expected-updated-at", at];
    let who = ["--agent", "lane", "--session", "w"];
    m.run(&[&["work", "update", id][..], &pr, &who].concat());
    m.run(&["work", "ready", id, "--yes"]);
}

#[test]
fn a_ready_lane_leaves_its_place_and_takes_it_back_when_sent_back() {
    let m = Machine::new(&format!("{CLAIM}{STARTED}"));
    m.run(&["queue", "limit", "1"]);
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    let id = m.run(&["queue", "run"])["started"][0]["work_id"].to_string();
    m.run(&["queue", "add", "o/r#2", "--direct"]);
    m.run(&["queue", "add", "o/r#3", "--direct"]);
    assert_eq!(m.run(&["queue", "run"])["started"], serde_json::json!([]));

    finish(&m, &id);
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"][0]["key"], "o/r#2");
    assert_eq!(ran["started"].as_array().unwrap().len(), 1);
    let counts = serde_json::json!({ "working": 1, "waiting_for_merge": 1 });
    assert_eq!(m.run(&["queue", "next"])["lanes"], counts);
    let list = m.command(&["queue", "list"]).output().unwrap();
    let list: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(list["meta"]["lanes"], counts);

    finish(&m, "2");
    let sent = ["--type=sent_back", "--by=owner", "--round=1"];
    m.run(&[&["attention", "record", "--work", &id][..], &sent].concat());
    assert_eq!(m.run(&["queue", "run"])["started"], serde_json::json!([]));
    let waiting = m.run(&["queue", "next"])["waiting"][0].clone();
    let full = "the machine is at its limit of 1: o/r#1 works";
    assert_eq!(waiting["waiting"], full);
}

#[test]
fn a_run_records_merges_first_and_starts_lanes_whatever_gh_says() {
    let m = Machine::new(&format!("{CLAIM}{TOOK}\n{STARTED}"));
    m.run(&["queue", "limit", "1"]);
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    m.run(&["queue", "run"]);
    let due = || std::fs::remove_file(m.path("ledger.db.sweep")).unwrap();
    due();
    let who = ["--agent", "lane", "--session", "w"];
    let at = m.run(&["work", "get", "1"])["updated_at"].clone();
    let pr = ["--pr", "o/r#10", "--expected-updated-at"];
    let update = [&["work", "update", "1"][..], &pr, &[at.as_str().unwrap()]].concat();
    m.run(&[&update[..], &who].concat());
    m.run(&[&["work", "claim", "1", "--branch", "b"][..], &who].concat());
    m.run(&["queue", "add", "o/r#2", "--direct"]);

    let gh = |body: &str| {
        common::program(m.path("bin/gh"), body);
    };
    common::program(
        m.path("bin/herdr"),
        "[ $2 = list ] && echo '{\"result\":{\"agents\":[]}}'\n",
    );
    gh("echo no wifi >&2; exit 1");
    let ran = m.run(&["queue", "run"]);
    let error = ran["merges"]["errors"][0]["error"].as_str().unwrap();
    assert!(error.contains("no wifi"), "{ran}");
    assert_eq!(ran["stopped"], Value::Null);
    assert_eq!(m.run(&["work", "get", "1"])["status"], "claimed");
    m.run(&["queue", "limit", "2"]);
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"][0]["key"], "o/r#2");
    assert_eq!(ran["merges"], Value::Null, "one swept just now");
    due();

    m.run(&["queue", "limit", "1"]);
    m.run(&["queue", "add", "o/r#3", "--direct"]);
    let merged = r#"{"state":"MERGED","headRefName":"b","headRefOid":"1234567abc",
        "isCrossRepository":false,"mergeCommit":{"oid":"abcdef1"},"mergedAt":"2026-12-08T10:00:00Z"}"#;
    gh(&format!(
        "echo '{{\"data\":{{\"p0\":{{\"pullRequest\":{merged}}}}}}}'"
    ));
    m.run(&["work", "cancel", "2", "--agent", "lane", "--session", "w"]);
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["merges"]["recorded"][0]["done_by"], "sweep", "{ran}");
    assert_eq!(
        ran["started"][0]["key"], "o/r#3",
        "the merged lane made room"
    );
    assert_eq!(m.run(&["work", "get", "1"])["status"], "done");
}

fn started(status: Option<&str>, screen: &str) -> Machine {
    let m = Machine::new(&format!("{CLAIM}{STARTED}"));
    let herdr = r#"case "$1 $2" in
"agent list") cat "$LOG.agents" ;;
"agent read") cat "$LOG.screen" ;;
"pane list") echo '{"result":{"panes":[{"pane_id":"w:p1","workspace_id":"w"}]}}' ;;
"pane read") cat "$LOG.pane" ;;
"agent prompt") echo "$3 $4" >>"$LOG.prompts" ;;
esac"#;
    common::program(m.path("bin/herdr"), herdr);
    agent(&m, status);
    std::fs::write(m.path("log.screen"), screen).unwrap();
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    m
}

fn ready_in_a_worktree() -> Machine {
    let m = started(Some("working"), "");
    let wt = m.path("wt");
    let at = wt.to_str().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-qb", "b", at])
            .status()
            .unwrap()
            .success()
    );
    commit(&m);
    let claim = CLAIM.replace(
        "--session w >&2",
        &format!("--session w --worktree {at} --branch b >&2"),
    );
    m.spawn(&format!("{claim}{TOOK}\n{STARTED}"));
    m.run(&["queue", "limit", "1"]);
    m.run(&["queue", "run"]);
    let handoff =
        json!({"summary": "s", "status": "active", "next_action": "n", "commit": head(&m)});
    std::fs::write(m.path("handoff.json"), handoff.to_string()).unwrap();
    let file = m.path("handoff.json");
    let who = ["--agent", "lane", "--session", "w"];
    m.run(&[&["work", "handoff", "1", file.to_str().unwrap()][..], &who].concat());
    finish(&m, "1");
    m
}

fn git(m: &Machine, args: &[&str]) -> String {
    common::git(&m.path("wt"), args)
}

fn commit(m: &Machine) {
    git(m, &["commit", "-q", "--allow-empty", "-m", "c"]);
}

fn head(m: &Machine) -> String {
    git(m, &["rev-parse", "HEAD"])
}

fn settled(m: &Machine) -> Value {
    m.run(&["queue", "run"])["settled"].clone()
}

fn waits(m: &Machine) -> bool {
    m.run(&["queue", "next"])["running"][0]["waits_for_merge"] == true
}

fn a_while_after(m: &Machine, prompt: &str) {
    prompted(m, prompt);
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

#[test]
fn a_finished_lane_keeps_its_place_only_while_it_does_what_it_was_told() {
    let m = ready_in_a_worktree();
    let (waits_again, works) = (
        json!([{ "work_id": 1, "waits_for_merge": true }]),
        json!([{ "work_id": 1, "waits_for_merge": false }]),
    );
    assert!(waits(&m));

    prompted(&m, "Orchestrator: add a line to the PR");
    agent(&m, Some("idle"));
    let mut soon = m.command(&["queue", "run"]);
    soon.env("CHAPERONE_START_WAIT", "3600");
    let ran = data(&["queue", "run"], soon.output().unwrap());
    assert_eq!(ran["settled"], json!([]), "it may not have started on it");
    a_while_after(&m, "Orchestrator: and another");
    for status in [Some("working"), Some("blocked"), Some("napping"), None] {
        agent(&m, status);
        assert_eq!(settled(&m), json!([]), "{status:?}");
    }
    std::fs::write(m.path("log.agents"), "no socket").unwrap();
    assert_eq!(settled(&m), json!([]));
    agent(&m, Some("done"));
    std::fs::write(m.path("wt/half"), "done").unwrap();
    assert_eq!(settled(&m), json!([]), "it left work uncommitted");
    std::fs::remove_file(m.path("wt/half")).unwrap();
    assert!(!waits(&m));
    m.run(&["queue", "add", "o/r#2", "--direct"]);
    m.spawn(&format!("{CLAIM}{TOOK}\n{STARTED}"));
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["settled"], waits_again);
    assert_eq!(ran["started"][0]["key"], "o/r#2");
    assert!(waits(&m));
    assert_eq!(settled(&m), json!([]), "once");

    agent(&m, Some("working"));
    assert_eq!(settled(&m), works, "a task of its own woke it");
    assert!(!waits(&m));
    agent(&m, Some("idle"));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_eq!(settled(&m), waits_again);

    commit(&m);
    assert_eq!(settled(&m), works);
    assert!(!waits(&m));
    assert_eq!(settled(&m), json!([]));
}

#[test]
fn a_finished_lane_that_committed_what_it_was_told_keeps_its_place() {
    let m = ready_in_a_worktree();
    a_while_after(&m, "Orchestrator: fix the typo");
    commit(&m);
    agent(&m, Some("idle"));
    assert_eq!(settled(&m), json!([]));
    assert!(!waits(&m));
}

fn agent(m: &Machine, status: Option<&str>) {
    let row = |name: &str, s: &str| serde_json::json!({"name": name, "agent_status": s});
    let lane = status.map(|s| row("lane", s));
    let agents: Vec<_> = lane
        .into_iter()
        .chain([row("orch-o-r", "working")])
        .collect();
    let list = serde_json::json!({"result": {"agents": agents}});
    std::fs::write(m.path("log.agents"), list.to_string()).unwrap();
}

/// The lane's prompt hook, as Claude Code runs it.
fn prompted(m: &Machine, prompt: &str) {
    let mut hook = m.command(&["hook", "prompt"]);
    let envs = [
        ("DAISY_AGENT", "lane"),
        ("DAISY_SESSION", "w"),
        ("CHAPERONE_WORK", "1"),
    ];
    let mut hook = hook
        .envs(envs)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let input = serde_json::json!({ "prompt": prompt }).to_string();
    std::io::Write::write_all(&mut hook.stdin.take().unwrap(), input.as_bytes()).unwrap();
    assert!(hook.wait().unwrap().success());
}

#[test]
fn a_start_that_shows_a_dialog_is_not_one() {
    let m = started(
        Some("blocked"),
        "\u{256d}\u{2500}\u{256e}\n Trust this repository?\n\n 1. Yes\n",
    );
    let ran = m.run(&["queue", "run"]);
    let why = "its agent shows a prompt of its own; on its screen: Trust this repository? / 1. Yes";
    assert_eq!(ran["started"], serde_json::json!([]), "{ran}");
    assert_eq!(ran["failed"][0]["why"], why);
    let row = format!("not starting  o/r#1  work item 1 did not start: {why}");
    assert_eq!(m.inbox(), std::slice::from_ref(&row));
    assert_eq!(m.run(&["queue", "run"])["failed"], serde_json::json!([]));
    assert!(!m.path("log.prompts").exists());
    prompted(&m, "/mcp reconnect all");
    assert_eq!(m.inbox(), [row], "spawn's own command is no first prompt");
    prompted(&m, "/chaperone:lane o/r#1 --work 1");
    assert_eq!(m.inbox(), ["nothing needs you"]);
}

#[test]
fn a_quiet_start_is_prompted_once_more() {
    let m = started(Some("idle"), "> \n");
    let first = m.run(&["queue", "run"])["failed"][0]["why"].clone();
    assert_eq!(first, "its agent took no prompt and did nothing for 1s");
    assert!(!m.path("log.prompts").exists());
    assert_eq!(
        m.run(&["queue", "run"])["failed"].as_array().unwrap().len(),
        1
    );
    assert_eq!(m.run(&["queue", "run"])["failed"], serde_json::json!([]));
    let prompts = std::fs::read_to_string(m.path("log.prompts")).unwrap();
    assert_eq!(prompts, "lane /chaperone:lane o/r#1 --work 1\n");

    let m = started(Some("idle"), "");
    let failures = || m.run(&["queue", "run"])["failed"].as_array().unwrap().len();
    assert_eq!(failures(), 1);
    m.run(&["queue", "pause"]);
    assert_eq!(failures(), 0, "a retry not made is not used up");
    m.run(&["queue", "resume"]);
    assert_eq!(failures(), 1);
    assert!(m.path("log.prompts").exists());

    let m = started(None, "");
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["failed"][0]["why"], "no agent lane ran for 1s");
    assert_eq!(m.run(&["queue", "next"])["running"][0]["status"], "claimed");
}

#[test]
fn a_start_that_may_still_come_is_left_to_the_next_run() {
    let m = started(Some("idle"), "");
    std::fs::create_dir_all(m.path("wt/.herdr")).unwrap();
    let setup = m.path("wt/.herdr/setup-worktree.json");
    std::fs::write(&setup, r#"{"setup": ["npm ci"]}"#).unwrap();
    std::fs::write(m.path("log.pane"), "worktree-setup: running\n").unwrap();
    let at = m.path("wt");
    m.spawn(&format!(
        "{}{STARTED}",
        CLAIM.replace(
            "--session w >&2",
            &format!("--session w --worktree {} >&2", at.display())
        )
    ));
    let ran = m.run(&["queue", "run"]);
    assert_eq!(
        (&ran["started"][0]["key"], &ran["failed"]),
        (&"o/r#1".into(), &serde_json::json!([]))
    );
    agent(&m, Some("working"));
    std::fs::write(m.path("log.pane"), "worktree-setup: done\n").unwrap();
    assert_eq!(m.run(&["queue", "run"])["failed"], serde_json::json!([]));
    std::fs::write(m.path("log.agents"), "no socket").unwrap();
    assert_eq!(m.run(&["queue", "run"])["failed"], serde_json::json!([]));
    assert_eq!(m.inbox(), [""; 0], "no stop is left");
    agent(&m, Some("idle"));
    assert_eq!(
        m.run(&["queue", "run"])["failed"].as_array().unwrap().len(),
        1
    );
    std::fs::write(m.path("log.pane"), "worktree-setup: running\n").unwrap();
    m.run(&["queue", "run"]);
    assert!(!m.path("log.prompts").exists(), "no retry during its setup");
}

const NAMES: [&str; 2] = ["DAISY_AGENT", "DAISY_SESSION"];
const MARKERS: [&str; 2] = ["CHAPERONE_WORK", "CHAPERONE_ORCHESTRATOR"];

/// Ordered so each write runs after the writes it depends on.
fn typed(checkout: &str) -> [Vec<&str>; 10] {
    [
        vec!["level", "auto", checkout, "--ready", "2"],
        vec!["add", "o/r#1"],
        vec!["add", "o/r#2"],
        vec!["move", "o/r#2", "--before", "o/r#1"],
        vec!["direct", "o/r#1"],
        vec!["remove", "o/r#2"],
        vec!["limit", "4"],
        vec!["pause"],
        vec!["resume"],
        vec!["level", "off", "o/r"],
    ]
}

impl Machine {
    fn bare(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut cmd = self.command(&[&["queue"], args].concat());
        for var in NAMES.into_iter().chain(MARKERS) {
            cmd.env_remove(var);
        }
        cmd.envs(envs.iter().copied()).output().unwrap()
    }

    fn writers(&self, id: i64) -> Vec<(i64, String)> {
        let db = rusqlite::Connection::open(self.path("ledger.db")).unwrap();
        let sql = "SELECT id, actor_agent || '/' || actor_session FROM events WHERE id > ?1";
        let mut rows = db.prepare(sql).unwrap();
        let rows = rows.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)));
        rows.unwrap().map(Result::unwrap).collect()
    }
}

#[test]
fn a_plain_shell_writes_the_queue_as_the_owner() {
    let m = Machine::new("");
    let before = m.writers(0).last().unwrap().0;
    let checkout = m.path("checkout");
    let writes = typed(checkout.to_str().unwrap());
    for args in &writes {
        data(args, m.bare(args, &[]));
    }
    let wrote = m.writers(before);
    assert!(wrote.len() >= writes.len(), "{wrote:?}");
    assert!(wrote.iter().all(|(_, who)| who == "owner/cli"), "{wrote:?}");
}

#[test]
fn every_queue_write_takes_actor_agent_and_agent() {
    let m = Machine::new("");
    let checkout = m.path("checkout");
    for flag in ["--actor-agent", "--agent"] {
        for args in typed(checkout.to_str().unwrap()) {
            // The `--agent` of `queue add` is the lane's CLI.
            let flag = if args[0] == "add" {
                "--actor-agent"
            } else {
                flag
            };
            let before = m.writers(0).last().map_or(0, |(id, _)| *id);
            let args = [&args[..], &[flag, "ana", "--session", "s"]].concat();
            data(&args, m.bare(&args, &[]));
            let wrote = m.writers(before);
            assert!(
                wrote.iter().any(|(_, who)| who == "ana/s"),
                "{args:?}: {wrote:?}"
            );
        }
        m.run(&["queue", "remove", "o/r#1"]);
    }
}

#[test]
fn a_session_that_lost_its_names_is_not_the_owner() {
    let m = Machine::new("");
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    m.run(&["queue", "add", "o/r#2", "--direct"]);
    let before = m.writers(0).last().unwrap().0;
    let checkout = m.path("checkout");
    let refused = |args: &[&str], envs: &[(&str, &str)], says: &str| {
        let out = m.bare(args, envs);
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(!out.status.success(), "{args:?} {envs:?}");
        assert!(err.contains(says), "{args:?} {envs:?}: {err}");
    };
    let needs = "a write needs an agent and a session";
    for args in typed(checkout.to_str().unwrap()) {
        refused(&args, &[("CHAPERONE_WORK", "1")], needs);
        refused(&args, &[("CHAPERONE_ORCHESTRATOR", "o/r")], needs);
    }
    let limit = ["limit", "4"];
    let blank = [("CHAPERONE_WORK", "1"), (NAMES[0], " "), (NAMES[1], "")];
    refused(&limit, &blank, needs);
    refused(
        &limit,
        &[(NAMES[0], "a")],
        "the session is missing: set DAISY_SESSION",
    );
    refused(
        &limit,
        &[(NAMES[1], "s")],
        "the agent is missing: set DAISY_AGENT",
    );
    assert_eq!(m.writers(before), []);
}

#[test]
fn a_lane_waits_for_a_claude_account_with_room() {
    let m = Machine::new(&format!("{CLAIM}{STARTED}"));
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    m.run(&["queue", "add", "o/r#2", "--direct"]);
    m.usage("98");
    let ran = m.run(&["queue", "run"]);
    assert_eq!((&ran["started"], &ran["failed"]), (&json!([]), &json!([])));
    assert_eq!(m.calls(), 0);
    let waiting = "no Claude account has room for a lane: ";
    for rows in [
        &m.run(&["queue", "next"])["waiting"],
        &m.run(&["queue", "list"])["items"],
    ] {
        let why = rows[0]["waiting"].as_str().unwrap();
        assert!(
            why.starts_with(waiting) && why.contains("week at 98% used, resets at"),
            "{why}"
        );
    }
    let inbox = m.inbox();
    assert_eq!(inbox.len(), 1, "{inbox:?}");
    assert!(
        inbox[0].starts_with("account full  Claude account "),
        "{inbox:?}"
    );
    assert!(
        inbox[0].contains("2 queued item(s) and the check of 0 lane(s) wait"),
        "{inbox:?}"
    );

    m.usage("94");
    m.run(&["queue", "remove", "o/r#2"]);
    m.spawn("echo '{\"status\":\"none\"}'");
    m.run(&["queue", "run"]);
    assert_eq!(m.calls(), 1, "under 95% it starts");
    assert!(m.inbox().is_empty());

    m.usage("95");
    m.run(&["queue", "run"]);
    assert_eq!(m.calls(), 1, "at 95% it does not");
    std::fs::remove_file(m.path("log.usage")).unwrap();
    m.age_readings();
    m.run(&["queue", "run"]);
    let why = m.run(&["queue", "next"])["waiting"][0]["waiting"].to_string();
    assert!(why.contains("cannot be read now"), "{why}");

    m.usage("1");
    m.spawn(&format!("{CLAIM}{STARTED}"));
    assert_eq!(m.run(&["queue", "run"])["started"][0]["key"], "o/r#1");
}

/// An item of another agent waits for no Claude account.
#[test]
fn a_lane_goes_to_the_listed_account_with_room() {
    let m = Machine::new("echo '{\"status\":\"none\"}'");
    std::fs::create_dir(m.path("two")).unwrap();
    let two = m.path("two").display().to_string();
    let list = |more: &str| {
        let list = format!(
            "machine = 'm'\n{more}[[account]]\ntool = 'claude'\nname = 'work'\n\
             [[account]]\ntool = 'claude'\nname = 'personal'\nconfig_dir = '{two}'\n"
        );
        std::fs::write(m.path("plans.toml"), list).unwrap();
    };
    list("");
    m.claude(
        "used=98; [ -n \"$CLAUDE_CONFIG_DIR\" ] && used=$(cat \"$LOG.two\")\n\
         echo \"Current week (all models): $used% used\"",
    );
    let set = |used: &str| {
        std::fs::write(m.path("log.two"), used).unwrap();
        m.age_readings();
    };
    set("10");
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    m.run(&["queue", "run"]);
    let log = || std::fs::read_to_string(m.path("log")).unwrap();
    assert!(
        log().trim_end().ends_with("--account personal o/r#1"),
        "{}",
        log()
    );

    set("98");
    m.run(&["queue", "add", "o/r#2", "--direct", "--agent", "codex"]);
    m.run(&["queue", "run"]);
    assert!(
        log().trim_end().ends_with("--agent codex o/r#2"),
        "{}",
        log()
    );

    list("claude_limit = 0\n");
    let refused = m.command(&["queue", "next"]).output().unwrap();
    assert!(String::from_utf8_lossy(&refused.stderr).contains("claude_limit is a percent"));
}

#[test]
fn an_item_that_waits_for_an_account_takes_no_place() {
    let of_repo = ["queue", "limit", "1", "--repo", "o/r"];
    for (limit, claude) in [
        (&["queue", "limit", "1"][..], &["o/r#1"][..]),
        (&of_repo, &["o/r#1"]),
        (&["queue", "limit", "2"], &["o/r#1", "o/r#2"]),
    ] {
        let m = Machine::new("echo '{\"status\":\"none\"}'");
        m.run(limit);
        for key in claude {
            m.run(&["queue", "add", key, "--direct"]);
        }
        m.run(&["queue", "add", "o/r#9", "--direct", "--agent", "codex"]);
        let run_and_next = |used: &str| {
            m.usage(used);
            m.run(&["queue", "run"]);
            let log = std::fs::read_to_string(m.path("log")).unwrap_or_default();
            std::fs::write(m.path("log"), "").unwrap();
            let spawned = log.lines().map(|l| l.rsplit(' ').next().unwrap().into());
            let next = m.run(&["queue", "next"]);
            let rows = |of: &str, field: &str| -> Vec<String> {
                let rows = next[of].as_array().unwrap().iter();
                rows.map(|r| r[field].as_str().unwrap().into()).collect()
            };
            assert_eq!(rows("start", "key"), spawned.collect::<Vec<String>>());
            (
                rows("start", "key"),
                rows("waiting", "key"),
                rows("waiting", "waiting"),
            )
        };

        let (start, waiting, why) = run_and_next("98");
        assert_eq!(start, ["o/r#9"], "{limit:?}: {why:?}");
        assert_eq!(waiting, claude);
        let account = "no Claude account has room for a lane: ";
        assert!(why.iter().all(|w| w.starts_with(account)), "{why:?}");

        let (start, waiting, why) = run_and_next("10");
        assert_eq!(start, claude, "{limit:?}: {why:?}");
        assert_eq!(waiting, ["o/r#9"]);
        assert!(why[0].contains("is at its limit of"), "{why:?}");
    }
}

const CLAIM_LINEAR: &str = r#"for key; do :; done
cat >"$LOG.text"
id=$("$BIN" --db "$DB" work create --source linear --source-id "$key" --title t --kind code \
  --pr-flow pr --agent lane --session w | sed -n 's/^ *"id": \([0-9]*\).*/\1/p')
"$BIN" --db "$DB" work claim "$id" --agent lane --session w --source-text-file "$LOG.text" >&2 || exit 1
"#;

impl Machine {
    fn add_text(&self, key: &str, text: &Value) -> Value {
        let args = ["queue", "add", key, "--repo=o/r", "--direct"];
        let mut cmd = self.command(&[&args[..], &["--source-text-stdin"]].concat());
        std::fs::write(self.path("text"), text.to_string()).unwrap();
        cmd.stdin(std::fs::File::open(self.path("text")).unwrap());
        data(&args, cmd.output().unwrap())
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    fn claimed_text(&self) -> Value {
        let db = rusqlite::Connection::open(self.path("ledger.db")).unwrap();
        let sql = "SELECT json_extract(payload_json, '$.source_text') FROM events
                   WHERE kind = 'lane.claimed'";
        let text: String = db.query_row(sql, [], |r| r.get(0)).unwrap();
        serde_json::from_str(&text).unwrap()
    }
}

#[test]
fn a_tracker_issue_starts_with_its_title_and_text_and_no_daisy() {
    let m = Machine::new(&format!("{CLAIM_LINEAR}{STARTED}"));
    let text = json!({"title": "seats = 2", "body": "é\n\"quoted\" $HOME"});
    let added = m.add_text("core-7", &text);
    assert_eq!(added["no_text"], Value::Null);
    let kept = &added["payload"]["source_text"];
    assert_eq!(kept, &json!({"title": "seats = 2"}), "the body is long");
    let item = m.run(&["queue", "list"])["items"][0].clone();
    assert_eq!(item["title"], "seats = 2");

    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"][0]["key"], "CORE-7", "{ran}");
    let args = "--title CORE-7=seats = 2 --source-text-stdin CORE-7\n";
    assert!(m.log().ends_with(args), "{}", m.log());
    let got = std::fs::read_to_string(m.path("log.text")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&got).unwrap(), text);
    assert_eq!(m.claimed_text()["body"], text["body"]);
}

#[test]
fn a_text_too_long_for_a_claim_is_cut_at_a_character() {
    let m = Machine::new(&format!("{CLAIM_LINEAR}{STARTED}"));
    let body = "京".repeat(60_000);
    m.add_text("CORE-7", &json!({"title": "t", "body": body}));
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"][0]["key"], "CORE-7", "{ran}");
    let kept = m.claimed_text()["body"].as_str().unwrap().to_string();
    assert!(kept.len() > 50_000 && body.starts_with(&kept));
}

#[test]
fn an_issue_nobody_gave_a_title_for_fails_and_says_how_to_give_one() {
    let m = Machine::new(STARTED);
    let how = "`chaperone queue add CORE-7 --repo o/r --title \"<title>\"`";
    let add = ["queue", "add", "CORE-7", "--repo", "o/r", "--direct"];
    let warned = m.run(&add)["no_text"].to_string().replace("\\\"", "\"");
    assert!(warned.contains(how), "{warned}");
    let why = m.run(&["queue", "run"])["failed"][0]["why"].clone();
    assert!(why.as_str().unwrap().contains(how), "{why}");
    assert_eq!(m.calls(), 0);

    m.run(&["queue", "remove", "CORE-7"]);
    let titled = [&add[..], &["--title", "seats"]].concat();
    assert_eq!(m.run(&titled)["no_text"], Value::Null);
    m.run(&["queue", "run"]);
    let log = m.log();
    assert!(log.ends_with("--title CORE-7=seats CORE-7\n"), "{log}");
}

#[test]
fn daisy_is_read_when_the_issue_is_queued_and_its_failure_refuses_nothing() {
    let m = Machine::new(STARTED);
    let daisy = |body: &str| {
        common::program(m.path("daisy"), body);
    };
    let add = |key| m.run(&["queue", "add", key, "--repo", "o/r"])["no_text"].clone();
    daisy(
        r#"[ "$*" = "linear get CORE-1" ] && echo '{"ok":true,"data":{"issue":{"title":"one","description":"d","url":"https://linear.app/acme/issue/CORE-1/one"}}}'"#,
    );
    assert_eq!(add("CORE-1"), Value::Null);
    let db = rusqlite::Connection::open(m.path("ledger.db")).unwrap();
    let sql = "SELECT payload_json->>'url' FROM events WHERE kind = 'queue.added'";
    let url: String = db.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(url, "https://linear.app/acme/issue/CORE-1/one");
    daisy("echo 'no socket' >&2; exit 1");
    let why = add("CORE-2").to_string();
    assert!(why.contains("no socket"), "{why}");
    let items = m.run(&["queue", "list"])["items"].clone();
    assert_eq!(items[0]["title"], "one");
    assert_eq!(items[1]["title"], Value::Null);
}

#[test]
fn a_github_issue_goes_to_spawn_without_its_text() {
    let m = Machine::new("cat >\"$LOG.text\"");
    let body = m.path("spec.md");
    std::fs::write(&body, "## slice 1: s  (o/r#2)\ndone when: x\n").unwrap();
    let spec = ["--parent", "o/r#1", "--file"];
    m.run(&[&["spec", "create"][..], &spec, &[body.to_str().unwrap()]].concat());
    let add = ["queue", "add", "o/r#2", "--direct"];
    let titled = [&add[..], &["--title", "t"]].concat();
    let refused = m.command(&titled).output().unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    m.run(&add);
    m.run(&["queue", "run"]);
    let log = m.log();
    assert!(log.ends_with("--no-focus --spec o/r#1 o/r#2\n"), "{log}");
    assert_eq!(std::fs::read(m.path("log.text")).unwrap(), b"");
}

#[test]
fn a_spawn_that_reads_no_text_keeps_its_own_reason() {
    let m = Machine::new("exec <&-; echo 'spawn: no plan' >&2; sleep 0.2; exit 3");
    let body = "x".repeat(48_000);
    m.add_text(
        "CORE-7",
        &json!({"title": "t", "body": body.replace('x', "\"")}),
    );
    assert_eq!(m.run(&["queue", "run"])["stopped"], "spawn: no plan");
}

#[test]
fn a_planned_issue_starts_under_its_heading_and_is_told_to_lack_its_text() {
    let m = Machine::new(STARTED);
    let body = m.path("spec.md");
    std::fs::write(&body, "## slice 1: seats  (CORE-7)\ndone when: x\n").unwrap();
    let spec = ["--parent", "CORE-1", "--file"];
    m.run(&[&["spec", "create"][..], &spec, &[body.to_str().unwrap()]].concat());
    let add = ["queue", "add", "CORE-7", "--repo", "o/r", "--direct"];
    let why = m.run(&add)["no_text"].to_string();
    assert!(why.contains("--source-text-stdin"), "{why}");
    m.run(&["queue", "run"]);
    let log = m.log();
    let args = "--spec CORE-1 --title CORE-7=seats CORE-7\n";
    assert!(log.ends_with(args), "{log}");
}

fn ago(mins: u64) -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.unwrap().as_secs() - mins * 60
}

impl Machine {
    fn gh(&self, body: Option<Value>) {
        let answer = match body {
            Some(body) => format!("echo '{body}'"),
            None => "echo 'gh: no route\nto host' >&2; exit 1".into(),
        };
        let script = format!("echo \"$@\" >>\"$LOG.gh\"\n{answer}\n");
        common::program(self.path("bin/gh"), script);
    }

    fn asked(&self) -> String {
        let log = std::fs::read_to_string(self.path("log.gh")).unwrap_or_default();
        let _ = std::fs::remove_file(self.path("log.gh"));
        let api = log.lines().filter(|l| l.starts_with("api "));
        api.map(|l| format!("{l}\n")).collect()
    }

    fn waiting(&self) -> String {
        let items = self.run(&["queue", "list"])["items"].take();
        items[0]["waiting"].as_str().unwrap_or_default().into()
    }

    fn answers(&self, edit: impl Fn(&mut Value)) {
        let file = self.path("ledger.db.github");
        let mut kept = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        edit(&mut kept);
        std::fs::write(file, kept.to_string()).unwrap();
    }
}

fn after_an_issue_elsewhere() -> Machine {
    let m = Machine::new(&format!("{CLAIM}{STARTED}"));
    m.gh(Some(json!({"state": "open", "state_reason": null})));
    m.run(&["queue", "add", "o/r#2", "--after", "O/x#1", "--direct"]);
    m
}

const ASKED: &str = "api repos/o/x/issues/1\n";

#[test]
fn an_item_after_an_issue_done_elsewhere_starts_once_github_says_so() {
    let m = after_an_issue_elsewhere();
    let drop = "(to drop the wait: `chaperone queue remove o/r#2 --after O/x#1`)";
    let never = "after O/x#1: not in the queue and never started";
    let not_asked = format!("{never}; the next `queue run` asks GitHub {drop}");
    assert_eq!(m.waiting(), not_asked);
    assert_eq!(m.asked(), "", "only `queue run` asks");

    assert_eq!(m.run(&["queue", "run"])["started"], json!([]));
    assert_eq!(m.asked(), ASKED);
    assert_eq!(m.waiting(), format!("{never}; open on GitHub {drop}"));
    m.gh(Some(
        json!({"state": "closed", "state_reason": "completed"}),
    ));
    m.answers(|kept| kept["o/x#1"]["at"] = json!(ago(14)));
    assert_eq!(m.run(&["queue", "run"])["started"], json!([]));
    assert_eq!(m.asked(), "", "asked 14 minutes ago");
    m.answers(|kept| kept["o/x#1"]["at"] = json!(ago(15)));
    m.run(&["queue", "pause"]);
    m.run(&["queue", "run"]);
    m.run(&["queue", "resume"]);
    assert_eq!((m.asked().as_str(), m.waiting().as_str()), (ASKED, ""));
    m.gh(None);
    m.answers(|kept| kept["o/x#1"]["at"] = json!(ago(60)));
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"][0]["key"], "o/r#2", "{ran}");
    assert_eq!(m.asked(), "", "completed is not asked again");
    m.run(&["queue", "run"]);
    m.answers(|kept| assert_eq!(*kept, json!({}), "nobody waits for it"));
}

#[test]
fn an_issue_github_does_not_call_completed_holds_and_says_what_it_is() {
    let pr = |merged_at: Value| json!({"state": "closed", "state_reason": null, "pull_request": {"merged_at": merged_at}});
    for (answer, says) in [
        (
            json!({"state": "closed", "state_reason": "not_planned"}),
            "closed on GitHub as not planned",
        ),
        (
            pr(Value::Null),
            "a pull request closed on GitHub without a merge",
        ),
        (json!({}), "GitHub not read for under 1m: gh api"),
        (pr(json!("2026-12-26T08:06:55Z")), ""),
    ] {
        let m = after_an_issue_elsewhere();
        m.gh(Some(answer));
        let started = m.run(&["queue", "run"])["started"].take();
        assert_eq!(started[0].is_null(), !says.is_empty(), "{started}");
        if !says.is_empty() {
            let why = m.waiting();
            assert!(
                why.contains(says) && why.contains("--after O/x#1`"),
                "{why}"
            );
        }
    }
}

#[test]
fn an_unreachable_github_holds_and_says_since_when() {
    let m = after_an_issue_elsewhere();
    m.gh(None);
    std::fs::write(m.path("ledger.db.github"), "{cut").unwrap();
    assert!(m.waiting().contains("the next `queue run` asks GitHub"));
    assert_eq!(m.run(&["queue", "run"])["started"], json!([]));
    let failed = "GitHub not read for under 1m: gh api repos/o/x/issues/1: gh: no route to host (";
    assert!(m.waiting().contains(failed), "{}", m.waiting());
    m.answers(|kept| {
        kept["o/x#1"] = json!({"at": ago(200), "completed": false, "is": "open on GitHub",
            "failed": [ago(130), "x"]});
    });
    m.run(&["queue", "run"]);
    let both = "; open on GitHub; GitHub not read for 2h: gh api";
    assert!(m.waiting().contains(both), "{}", m.waiting());
}

#[test]
fn a_tracker_key_nobody_has_is_said_at_the_add_and_never_asked_about() {
    let m = after_an_issue_elsewhere();
    let add = ["queue", "add", "core-2", "--repo=o/r", "--title=t"];
    let added = m.run(&[&add[..], &["--after=core-1", "--after=o/x#1"]].concat());
    let said = added["unchecked"].as_array().unwrap();
    assert_eq!(said.len(), 1, "{said:?}");
    let how = "`chaperone queue remove CORE-2 --after CORE-1`";
    assert!(said[0].as_str().unwrap().contains(how), "{said:?}");
    m.run(&["queue", "run"]);
    assert_eq!(m.asked(), ASKED);
    m.run(&["queue", "remove", "CORE-2", "--after", "core-1"]);
    let items = m.run(&["queue", "list"])["items"].take();
    assert_eq!(items[1]["after"], json!(["o/x#1"]));
}

fn limited(m: &Machine, left: u64) {
    let reset = "$(($(date +%s) + 1800))";
    let gh = format!(
        r#"echo "$*" >>"$LOG.gh"
[ "$2" = rate_limit ] && {{ echo "{{\"resources\":{{\"graphql\":{{\"remaining\":{left},\"reset\":{reset}}}}}}}"; exit; }}
echo "GraphQL: API rate limit already exceeded for user ID 1." >&2; exit 1
"#
    );
    common::program(m.path("bin/gh"), gh);
}

#[test]
fn a_start_github_refused_for_its_limit_is_charged_to_no_item() {
    let m = Machine::new(
        "echo \"spawn: gh can't read o/r#1: GraphQL: API rate limit already exceeded\" >&2; exit 1",
    );
    m.run(&["queue", "add", "o/r#1", "--direct"]);
    limited(&m, 4807);
    let item = || m.run(&["queue", "list"])["items"][0].clone();
    for _ in 0..3 {
        let ran = m.run(&["queue", "run"]);
        assert_eq!(ran["failed"], json!([]), "{ran}");
        assert!(ran["unchecked"].to_string().contains("o/r#1 not started"));
        assert_eq!(item()["failed"], 0);
        let kept = json!({ "graphql": { "until": 1, "unknown": 1 } });
        std::fs::write(m.path("ledger.db.github-limit"), kept.to_string()).unwrap();
    }
    assert_eq!(m.calls(), 3);
    m.spawn(&format!("{CLAIM}{TOOK}\n{STARTED}"));
    let ran = m.run(&["queue", "run"]);
    assert_eq!(ran["started"][0]["key"], "o/r#1", "{ran}");
}

#[test]
fn under_the_limit_only_tracker_items_start_and_the_sweep_asks_nothing() {
    let claim = CLAIM.replace("--source github", "--source linear");
    let m = Machine::new(&format!("{claim}{TOOK}\n{STARTED}"));
    limited(&m, 0);
    m.run(&["queue", "limit", "2"]);
    m.run(&["work", "create", "--title=t", "--repo=o/r"]);
    m.run(&["work", "claim", "1", "--branch=b"]);
    let at = m.run(&["work", "get", "1"])["updated_at"].clone();
    let pr = ["--pr", "o/r#10", "--expected-updated-at"];
    m.run(&[&["work", "update", "1"][..], &pr, &[at.as_str().unwrap()]].concat());
    m.run(&["queue", "add", "o/r#2", "--direct"]);
    let add = ["queue", "add", "CORE-3", "--repo=o/r", "--title=t"];
    m.run(&[&add[..], &["--direct"]].concat());

    // The caller's own lane is not swept, so another session runs these.
    let run = || {
        let mut cmd = m.command(&["queue", "run"]);
        data(
            &["queue", "run"],
            cmd.env("DAISY_SESSION", "t").output().unwrap(),
        )
    };
    let ran = run();
    let waits = ran["merges"]["waits"].as_str().unwrap();
    assert!(waits.contains("resets at"), "{ran}");
    assert_eq!(ran["merges"]["errors"], json!([]));
    assert_eq!(ran["started"].as_array().unwrap().len(), 1, "{ran}");
    assert_eq!(ran["started"][0]["key"], "CORE-3");
    let next = m.run(&["queue", "next"]);
    let why = next["waiting"][0]["waiting"].as_str().unwrap();
    assert!(why.contains("GitHub's hourly limit is used up"), "{why}");

    std::fs::remove_file(m.path("log.gh")).unwrap();
    std::fs::remove_file(m.path("ledger.db.sweep")).unwrap();
    assert!(run()["merges"]["waits"].is_string());
    assert!(!m.path("log.gh").exists());
}

#[test]
fn another_services_limit_is_the_tracker_items_own_failure() {
    let m = Machine::new("echo 'Linear: API rate limit exceeded' >&2; exit 1");
    let add = ["queue", "add", "CORE-3", "--repo=o/r", "--title=t"];
    m.run(&[&add[..], &["--direct"]].concat());
    m.run(&["queue", "run"]);
    assert_eq!(m.run(&["queue", "list"])["items"][0]["failed"], 1);
    assert!(!m.path("ledger.db.github-limit").exists());
}

#[test]
fn a_github_issue_is_stored_with_its_text_and_queued_without_it_when_gh_fails() {
    let m = Machine::new(STARTED);
    let gh = |body: &str| {
        common::program(m.path("bin/gh"), body);
    };
    gh(
        r#"[ "$*" = "issue view 2 -R o/r --json title,body,author,createdAt" ] &&
        echo '{"title":"slow","body":"Ann waits.","author":{"login":"ann"},"createdAt":"2026-12-01T10:00:00Z"}'"#,
    );
    let added = m.run(&["queue", "add", "o/r#2"]);
    assert_eq!(added["no_text"], Value::Null, "{added}");
    let ledger = Ledger::open(&m.path("ledger.db")).unwrap();
    let text = ledger.queue_text("o/r#2").unwrap().unwrap();
    assert_eq!(
        (&*text.title, text.body.as_deref()),
        ("slow", Some("Ann waits."))
    );

    gh("echo 'no route' >&2; exit 1");
    let why = m.run(&["queue", "add", "o/r#3"])["no_text"].to_string();
    assert!(
        why.contains("no route") && why.contains("its lane reads them again"),
        "{why}"
    );
    let items = m.run(&["queue", "list"])["items"].clone();
    assert_eq!(
        (&items[0]["title"], &items[1]["key"]),
        (&json!("slow"), &json!("o/r#3"))
    );

    m.run(&[
        "work",
        "create",
        "--title=t",
        "--source=github",
        "--source-id=o/r#2",
    ]);
    m.run(&["work", "claim", "1"]);
    let claimed = m.claimed_text();
    let error = claimed["error"].as_str().unwrap();
    assert!(
        error.contains("no route") && claimed["body"].is_null(),
        "{claimed}"
    );
    let item = ledger.work_get(1, &ledger.now().unwrap()).unwrap().unwrap();
    let goal = chaperone_core::review::goal(&ledger, &item).unwrap();
    for said in [
        "could not be read when the lane was claimed",
        "from the issue as it was queued",
        "Ann waits.",
    ] {
        assert!(goal.contains(said), "no {said:?}: {goal}");
    }
    assert!(!goal.contains("as the tracker held it"), "{goal}");
}
