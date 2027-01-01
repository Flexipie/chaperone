//! Sample transcript and herdr log for #577.

mod common;

use std::path::PathBuf;
use std::process::Command;

use chaperone_core::holds::Hold;
use chaperone_core::ledger::{Actor, EventKind, Ledger, Mutation};
use chaperone_core::queue::Level;
use serde_json::{Value, json};

const SHA: &str = "1111111111111111111111111111111111111111";
/// After every handoff the tests make.
const AT: &str = "2099-01-01T00:01:00.000Z";
const LATER: &str = "2099-01-01T00:02:00.000Z";
const LAST: &str = "2099-01-01T00:03:00.000Z";
const APPROVE: [&str; 3] = ["approve", "--work", "1"];

struct Chat {
    dir: tempfile::TempDir,
    rows: Vec<Value>,
}

impl Chat {
    fn new() -> Chat {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("projects/p")).unwrap();
        let chat = Chat { dir, rows: vec![] };
        chat.log(&["2099-01-01T00:00:00.000000Z  INFO herdr::logging: start"]);
        chat.ok("lane", &["migrate"]);
        for (id, key, pr) in [("1", "o/r#1", "o/r#11"), ("2", "o/r#2", "o/r#12")] {
            let create = ["work", "create", "--title", "t", "--source", "github"];
            chat.ok("lane", &[&create[..], &["--source-id", key]].concat());
            chat.ok("lane", &["work", "claim", id, "--branch", key]);
            chat.hand_off(id, pr, SHA);
        }
        chat
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn hand_off(&self, id: &str, pr: &str, commit: &str) {
        let body = json!({"summary": "s", "commit": commit, "pull_request": pr});
        std::fs::write(self.path("handoff.json"), body.to_string()).unwrap();
        let file = self.path("handoff.json");
        self.ok("lane", &["work", "handoff", id, file.to_str().unwrap()]);
    }

    fn log(&self, lines: &[&str]) {
        std::fs::write(self.path("herdr-server.log"), lines.join("\n")).unwrap();
    }

    fn row(&mut self, mut row: Value) {
        row["uuid"] = json!(format!("m{}", self.rows.len()));
        self.rows.push(row);
        let text: Vec<_> = self.rows.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(self.path("projects/p/chat.jsonl"), text.concat()).unwrap();
    }

    fn asks(&mut self, text: &str) {
        let content = json!([{"type": "text", "text": text}]);
        let last = self.rows.iter().rev().find_map(|r| r["timestamp"].as_str());
        let at = last.map_or("2099-01-01T00:00", |t| &t[..16]);
        let at = format!("{at}:30.000Z");
        self.row(json!({"type": "assistant", "timestamp": at, "message": {"content": content}}));
    }

    fn types(&mut self, text: &str, at: &str) {
        self.row(
            json!({"type": "user", "timestamp": at, "promptSource": "typed",
            "origin": {"kind": "human"}, "message": {"content": text}}),
        );
    }

    fn queues(&mut self, text: &str, at: &str) {
        self.row(
            json!({"type": "queue-operation", "operation": "enqueue", "timestamp": at,
            "content": text}),
        );
    }

    fn delivers(&mut self, text: &str, at: &str) {
        self.row(
            json!({"type": "user", "timestamp": at, "promptSource": "queued",
            "origin": {"kind": "human"}, "message": {"content": text}}),
        );
    }

    fn run(&self, who: &str, args: &[&str]) -> (bool, Value) {
        self.run_with(who, args, &[])
    }

    fn run_with(&self, who: &str, args: &[&str], envs: &[(&str, &str)]) -> (bool, Value) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chaperone"));
        cmd.arg("--db").arg(self.path("ledger.db")).args(args);
        for var in common::SESSION {
            cmd.env_remove(var);
        }
        if !who.is_empty() {
            cmd.envs([("DAISY_AGENT", who), ("DAISY_SESSION", who)]);
        }
        cmd.env("CLAUDE_CONFIG_DIR", self.dir.path());
        cmd.env("CLAUDE_CODE_SESSION_ID", "chat");
        cmd.env("HERDR_SOCKET_PATH", self.path("herdr.sock"));
        let out = cmd.envs(envs.iter().copied()).output().unwrap();
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        (ok, v[if ok { "data" } else { "error" }].clone())
    }

    fn ok(&self, who: &str, args: &[&str]) -> Value {
        let (ok, out) = self.run(who, args);
        assert!(ok, "{args:?}: {out}");
        out
    }

    fn said(&self, args: &[&str], words: &str) -> Value {
        self.ok("orchestrator", &[args, &["--said", words]].concat())
    }

    fn refused(&self, args: &[&str], words: &str, why: &str) {
        let before = self.count("1");
        let args = [args, &["--said", words]].concat();
        let (ok, err) = self.run("orchestrator", &args);
        let said = err["message"].as_str().unwrap_or_default();
        assert!(!ok && said.contains(why), "{args:?}: {err}");
        assert_eq!(self.count("1"), before, "{args:?}");
    }

    fn count(&self, what: &str) -> i64 {
        let conn = rusqlite::Connection::open(self.path("ledger.db")).unwrap();
        let sql = format!("SELECT count(*) FROM events WHERE {what}");
        conn.query_row(&sql, [], |r| r.get(0)).unwrap()
    }

    fn approvals(&self) -> i64 {
        self.count("kind = 'merge.approved'")
    }

    fn ask(&self, reason: &str) -> String {
        let asked = [
            "ask",
            "--work",
            "1",
            "--to",
            "owner",
            "--reason",
            reason,
            "Drop the old table?",
            "--checked=c",
            "--recommend",
            "yes",
            "--option",
            "yes",
            "--option",
            "no",
            "--blocks",
            "all",
        ];
        self.ok("lane", &asked)["event_id"].to_string()
    }
}

#[test]
fn a_typed_yes_approves_the_merge_of_that_commit() {
    let mut chat = Chat::new();
    chat.types("yes", AT);
    let out = chat.said(&APPROVE, "yes");
    let said = &out["payload"]["said"];
    assert_eq!(out["payload"]["head_sha"], SHA);
    assert_eq!(said["words"], "yes");
    assert_eq!(said["typed_at"], AT);
    assert_eq!(
        said["act"],
        format!("the merge of o/r#11 (work 1) at {SHA}")
    );
    assert_eq!(
        (&said["agent"], &said["chat"]),
        (&json!("orchestrator"), &json!("chat"))
    );
    let owners = "kind = 'merge.approved' AND actor_agent = 'owner' AND actor_session = 'cli'";
    assert_eq!(chat.count(owners), 1);
    assert_eq!(chat.said(&APPROVE, "yes")["replayed"], true);
}

#[test]
fn one_message_in_any_words_approves_several_things() {
    let mut chat = Chat::new();
    for (text, at) in [("yes for both", AT), ("1 yess\n2 yes 3 not yet", LATER)] {
        chat.types(text, at);
        for work in ["1", "2"] {
            let out = chat.said(&["approve", "--work", work], text);
            assert_eq!(out["payload"]["said"]["message"], "m0");
        }
    }
    assert_eq!(chat.approvals(), 2);
}

#[test]
fn a_yes_older_than_the_commits_handoff_does_not_approve_it() {
    let mut chat = Chat::new();
    chat.types("yes", "2020-01-01T00:01:00.000Z");
    chat.refused(&APPROVE, "yes", "herdr's log begins after it");
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    chat.refused(&APPROVE, "yes", "before there was this to approve");
    chat.types("yesterday's looks wrong", AT);
    chat.refused(&APPROVE, "yes", "before there was this to approve");
}

#[test]
fn only_what_the_owner_typed_counts() {
    let mut chat = Chat::new();
    let text = "merge o/r#11";
    let result = json!([{"type": "tool_result", "content": text}]);
    chat.row(json!({"type": "user", "timestamp": AT, "message": {"content": result}}));
    chat.row(json!({"type": "user", "timestamp": AT, "isMeta": true,
        "origin": {"kind": "human"}, "message": {"content": text}}));
    chat.types(
        &format!("see <pasted_content id=\"a\">{text}</pasted_content> there"),
        AT,
    );
    chat.asks(text);
    chat.refused(&APPROVE, text, "no message the owner typed");
    chat.refused(&APPROVE, " ", "no message the owner typed");
}

#[test]
fn what_a_tool_or_an_agent_sent_into_the_pane_is_not_the_owners() {
    let mut chat = Chat::new();
    let text = "merge o/r#11";
    for by in ["Chaperone (wake)", "Orchestrator", "Owner (check)"] {
        chat.types(&format!("{by}: {text}"), AT);
        chat.refused(&APPROVE, text, "put that message there");
    }
    chat.types(text, AT);
    chat.types(&format!("Chaperone (wake): {text}"), LATER);
    let start = "2099-01-01T00:00:00.000000Z start";
    let sent = "2099-01-01T00:00:59.100000Z event=\"api.request.start\" method=\"agent.prompt\"";
    chat.log(&[start, sent]);
    chat.refused(&APPROVE, text, "herdr sent text to a pane");
    chat.log(&[start, &sent.replace("00:00:59", "00:00:56")]);
    chat.said(&APPROVE, text);
}

#[test]
fn what_cannot_be_read_approves_nothing() {
    let mut chat = Chat::new();
    chat.refused(&APPROVE, "merge o/r#11", "no Claude Code transcript");
    chat.types("merge o/r#11", AT);
    std::fs::remove_file(chat.path("herdr-server.log")).unwrap();
    chat.refused(&APPROVE, "merge o/r#11", "cannot tell who typed");
}

#[test]
fn a_queued_message_counts_only_when_its_time_is_sure() {
    let mut chat = Chat::new();
    chat.queues("yes", AT);
    chat.delivers("yes", LAST);
    let out = chat.said(&APPROVE, "yes");
    assert_eq!(out["payload"]["said"]["typed_at"], AT);

    let other = ["approve", "--work", "2"];
    chat.delivers("ok", LAST);
    chat.refused(&other, "ok", "when it was typed is not sure");
    chat.queues("ok", AT);
    chat.queues("ok", LATER);
    chat.delivers("ok", LAST);
    chat.refused(&other, "ok", "when it was typed is not sure");

    let textless = |at| json!({"type": "queue-operation", "operation": "enqueue", "timestamp": at});
    chat.queues("ok", AT);
    chat.row(textless(LATER));
    chat.delivers("ok", LAST);
    chat.refused(&other, "ok", "when it was typed is not sure");
    chat.row(textless(LATER));
    chat.delivers("fine", LAST);
    let out = chat.said(&other, "fine");
    assert_eq!(out["payload"]["said"]["typed_at"], LATER);

    let mid_turn = json!({"type": "queued_command", "prompt": "ok", "timestamp": AT,
        "origin": {"kind": "human"}});
    chat.row(json!({"type": "attachment", "timestamp": LATER, "attachment": mid_turn}));
    chat.said(&APPROVE, "ok");
}

#[test]
fn a_one_way_answer_takes_a_second_yes() {
    let mut chat = Chat::new();
    let id = chat.ask("question.one_way");
    let answer = ["answer", &id, "yes"];
    chat.asks("Drop it?");
    chat.types("yes", AT);
    chat.refused(&answer, "yes", "takes a second yes");
    chat.types("yes yes", LATER);
    chat.refused(&answer, "yes", "takes a second yes");
    chat.asks("This drops the table. Sure?");
    chat.queues("go", LATER);
    chat.delivers("go", LAST);
    chat.refused(&answer, "go", "takes a second yes");
    chat.types("sure", LAST);
    let out = chat.said(&answer, "sure");
    assert_eq!(
        (&out["payload"]["by"], &out["payload"]["note"]),
        (&json!("owner"), &json!("yes"))
    );
}

#[test]
fn an_answer_of_the_owners_takes_words_newer_than_the_question() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let id = chat.ask("question.scope");
    let answer = ["answer", &id, "Keep it"];
    let without = [&answer[..], &["--by", "owner"]].concat();
    assert!(!chat.run("orchestrator", &without).0);
    chat.types("keep it", "2020-01-01T00:01:00.000Z");
    chat.refused(&answer, "keep it", "before there was this to approve");
    chat.types("nah keep that tabel", AT);
    chat.said(&answer, "nah keep that tabel");
}

#[test]
fn queue_commands_of_the_owner_take_their_words() {
    let mut chat = Chat::new();
    chat.types("yes", "2020-01-01T00:01:00.000Z");
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    chat.refused(&["queue", "add", "o/r#5"], "yes", "goes with --direct");
    chat.ok("orchestrator", &["queue", "add", "o/r#5"]);
    let direct = ["queue", "direct", "o/r#5"];
    chat.refused(&direct, "yes", "before there was this to approve");
    let commands: [(&[&str], &str); 6] = [
        (&["queue", "direct", "o/r#5"], "send o/r#5 direct"),
        (&["queue", "full-send", "on", "o/r#5"], "full send o/r#5"),
        (
            &["queue", "add", "o/r#8", "--full-send"],
            "o/r#8, full send",
        ),
        (&["queue", "add", "o/r#6", "--direct"], "o/r#6 direct"),
        (
            &["queue", "add", "o/r#7", "--approve"],
            "queue o/r#7 with approve",
        ),
        (&["queue", "level", "off", "o/r"], "set o/r to off"),
    ];
    for (args, words) in commands {
        let refused = |(ok, err): (bool, Value)| {
            let why = err["message"].as_str().unwrap_or_default();
            assert!(!ok && why.contains("is the owner's"), "{args:?}: {err}");
        };
        refused(chat.run("orchestrator", args));
        for marker in ["CHAPERONE_WORK", "CHAPERONE_ORCHESTRATOR"] {
            refused(chat.run_with("owner", args, &[(marker, "1")]));
        }
        chat.types(words, AT);
        chat.said(args, words);
    }
    let marks = "kind = 'queue.marked' AND payload_json->>'$.said.words' IS NOT NULL";
    assert_eq!(chat.count(marks), 3);
    chat.ok("", &["queue", "level", "off", "o/r"]);
}

#[test]
fn words_typed_in_a_nameless_session_over_ssh_are_the_owners() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    chat.types("four lanes", AT);
    let ssh = [("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22")];
    let limit = ["queue", "limit", "4"];
    let (ok, err) = chat.run_with("", &limit, &ssh);
    assert!(!ok && err.to_string().contains("came over ssh"), "{err}");
    let words = [&limit[..], &["--said", "four lanes"]].concat();
    let (ok, out) = chat.run_with("", &words, &ssh);
    assert!(ok, "{out}");
    let owners = "actor_agent = 'owner' AND payload_json->>'$.said.words' = 'four lanes'
        AND kind = 'queue.limited'";
    assert_eq!(chat.count(owners), 1);
}

#[test]
fn a_waiver_is_the_owners_with_their_words() {
    let mut chat = Chat::new();
    let git = |args: &[&str]| {
        let mut ran = Command::new("git");
        ran.args(["-c", "user.name=a", "-c", "user.email=a"]);
        ran.args(args)
            .current_dir(chat.dir.path())
            .output()
            .unwrap()
    };
    git(&["init", "-q", "-b", "feat"]);
    git(&["commit", "-q", "--allow-empty", "-m", "a"]);
    let (at, claim) = (chat.dir.path().to_str().unwrap(), ["work", "claim", "3"]);
    chat.ok("lane", &["work", "create", "--title", "t"]);
    chat.ok(
        "lane",
        &[&claim[..], &["--worktree", at, "--branch", "feat"]].concat(),
    );
    common::restamp(&chat.path("ledger.db"), 3, "lean7");

    let rounds = [
        "check", "waive", "rounds", "--work", "3", "--rounds", "3", "--reason", "r",
    ];
    assert!(!chat.run("orchestrator", &rounds).0);
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let now = chat.ok("lane", &["work", "get", "3"])["updated_at"].clone();
    std::thread::sleep(std::time::Duration::from_millis(5));
    chat.types("yes", now.as_str().unwrap());
    chat.said(&rounds, "yes");
    let mut more = rounds;
    more[6] = "4";
    chat.refused(&rounds, "yes", "before there was this to approve");
    chat.refused(&more, "yes", "before there was this to approve");
    let owners = "actor_agent = 'owner' AND payload_json->>'$.check' = 'rounds_waiver'";
    assert_eq!(chat.count(owners), 1);

    let size = ["size", "--work", "3", "--reason", "r"];
    let waive = [&["check", "waive"], &size[..], &["--lines", "900"]].concat();
    let overturn = [&["check", "overturn"], &size[..]].concat();
    let at = chat.later();
    chat.types("yes", &at);
    chat.ok("fresh", &waive);
    chat.ok("fresh", &overturn);
    chat.refused(&waive, "yes", "before there was this to approve");
    let at = chat.later();
    chat.types("yes", &at);
    chat.said(&waive, "yes");
    let (ok, why) = chat.run_with("lane", &overturn, &WORK);
    assert!(!ok && why.to_string().contains("--said"), "{why}");
    chat.refused(&overturn, "yes", "before there was this to approve");
    chat.types("no, take that back", LAST);
    chat.said(&overturn, "no, take that back");
}

#[test]
fn another_machine_cannot_read_this_chat() {
    let chat = Chat::new();
    let toml = "this = \"laptop\"\n[server]\nssh = \"server\"\n";
    std::fs::write(chat.path("machines.toml"), toml).unwrap();
    let there = ["queue", "--machine", "server", "limit", "2"];
    chat.refused(&there, "yes", "another machine cannot read");
}

#[test]
fn only_the_owner_pauses_an_orchestrator_and_lets_it_go_on() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    let who = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let on = ledger.level_set(&who, "o/r", Level::Watch, "/c", None, false);
    on.unwrap().unwrap();
    let started = ledger.orchestrator_start(&who, "o/r", None, "w").unwrap();
    let session = json!(started.unwrap())["payload"]["session"].take();
    let session = session.as_str().unwrap();
    let envs = [
        ("CHAPERONE_ORCHESTRATOR", "o/r"),
        ("DAISY_SESSION", session),
    ];
    let run = |chat: &Chat, word: &str, said: &[&str]| {
        let args = [&["queue", word, "--orchestrator", "o/r"][..], said].concat();
        let (ok, out) = chat.run_with("orchestrator", &args, &envs);
        (ok, out["message"].as_str().unwrap_or_default().to_string())
    };
    let (ok, why) = run(&chat, "pause", &[]);
    assert!(!ok && why.contains("is the owner's"), "{why}");
    chat.types("stop for now", AT);
    chat.types("go on", "2020-01-01T00:00:00.000Z");
    assert!(run(&chat, "pause", &["--said", "stop for now"]).0);

    let (ok, why) = run(&chat, "resume", &["--said", "go on"]);
    assert!(!ok && why.contains("before there was this"), "{why}");
    assert!(!run(&chat, "resume", &[]).0);
    chat.types("ok, go on", LATER);
    assert!(run(&chat, "resume", &["--said", "ok, go on"]).0);
    let owners = "kind = 'orchestrator.paused' AND actor_agent = 'owner'
         AND payload_json->>'$.said.words' IS NOT NULL";
    assert_eq!(chat.count(owners), 2);
}

#[test]
fn one_yes_runs_a_bot_once() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let run = ["bots", "run", "checks", "--repo", "o/r"];
    let (ok, err) = chat.run_with("lane", &run, &WORK);
    let why = err["message"].as_str().unwrap_or_default();
    assert!(!ok && why.contains("is the owner's"), "{err}");
    chat.types("run it now", "2020-01-01T00:01:00.000Z");
    let said = [&run[..], &["--said", "run it now"]].concat();
    let (ok, out) = chat.run_with("lane", &said, &WORK);
    assert!(ok, "{out}");
    let (ok, err) = chat.run_with("lane", &said, &WORK);
    let why = err["message"].as_str().unwrap_or_default();
    assert!(!ok && why.contains("before there was this"), "{err}");
    let queued = "kind = 'queue.added' AND actor_agent = 'owner'
        AND payload_json->>'$.key' LIKE 'bot/checks-%/o/r#1'";
    assert_eq!(chat.count(queued), 1);
}

#[test]
fn a_choice_is_overruled_with_words_newer_than_it() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let asked = chat.ask("question.scope");
    let answer = ["answer", &asked, "Cut it.", "--why", "nobody uses it"];
    let id = chat.ok("orchestrator", &answer)["event_id"].to_string();
    let overrule = ["overrule", &id, "Keep it."];
    assert!(!chat.run("orchestrator", &overrule).0);
    chat.types("no keep it", "2020-01-01T00:01:00.000Z");
    chat.refused(&overrule, "no keep it", "before there was this to approve");
    chat.types("no, keep it", AT);
    let out = chat.said(&overrule, "no, keep it");
    assert_eq!(out["payload"]["said"]["words"], "no, keep it");
}

const WORK: [(&str, &str); 1] = [("CHAPERONE_WORK", "1")];
const OLD: &str = "2020-01-01T00:01:00.000Z";

impl Chat {
    fn event(&self, kind: EventKind, lane: Option<i64>, payload: Value) -> String {
        let who = Actor {
            agent: Some("daisy".into()),
            session: Some("job".into()),
        };
        let event = Mutation::Event {
            kind,
            lane_id: lane,
            spec_id: None,
            payload: serde_json::from_value(payload).unwrap(),
        };
        let ledger = Ledger::open(&self.path("ledger.db")).unwrap();
        let now = ledger.now().unwrap();
        ledger.apply(&who, None, &now, event).unwrap();
        let conn = rusqlite::Connection::open(self.path("ledger.db")).unwrap();
        let sql = "SELECT max(id) FROM events";
        let id: i64 = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        id.to_string()
    }

    fn raise(&self, check: &str, findings: &[(&str, &str)]) -> String {
        let findings: Vec<_> = findings
            .iter()
            .map(|(k, s)| json!({"finding_key": k, "severity": s, "title": "t", "body": "b"}))
            .collect();
        let payload = json!({"check": check, "outcome": "ran", "head_sha": SHA,
            "producer": {"kind": "harness"}, "findings": findings});
        self.event(EventKind::CheckFinished, Some(1), payload)
    }

    /// A time after every event so far, and before every one to come.
    fn later(&self) -> String {
        let step = || std::thread::sleep(std::time::Duration::from_millis(5));
        step();
        let now = Ledger::open(&self.path("ledger.db"))
            .unwrap()
            .now()
            .unwrap();
        step();
        now
    }

    fn lane(&self, args: &[&str]) -> (bool, String) {
        let (ok, out) = self.run_with("lane", args, &WORK);
        (ok, out.to_string())
    }

    fn takes_words(&mut self, args: &[&str]) {
        let before = self.count("1");
        let with = |words| [args, &["--said", words]].concat();
        let (ok, why) = self.lane(&with("old yes"));
        assert!(
            !ok && why.contains("before there was this"),
            "{args:?}: {why}"
        );
        assert_eq!(self.count("1"), before, "{args:?}");
        let (ok, out) = self.lane(&with("new yes"));
        assert!(ok, "{args:?}: {out}");
        let owners = "actor_agent = 'owner' AND actor_session = 'cli'
             AND payload_json->>'$.said.agent' = 'lane'
             AND id = (SELECT max(id) FROM events)";
        assert_eq!(self.count(owners), 1, "{args:?}: {out}");
    }
}

fn spoken() -> Chat {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    chat.types("old yes", OLD);
    chat.types("new yes", AT);
    chat
}

#[test]
fn a_finding_moves_on_the_owners_words_in_the_lanes_own_session() {
    let mut chat = spoken();
    let review = chat.raise(
        "review",
        &[("a", "blocker"), ("b", "blocker"), ("q", "question")],
    );
    let waive = ["--reason", "r", "--kind", "accepted"];
    let waive = [&["finding", "waive", &review, "a"][..], &waive].concat();
    let (ok, why) = chat.lane(&waive);
    assert!(!ok && why.contains("--said"), "{why}");
    chat.takes_words(&waive);
    let overturn = ["finding", "overturn", &review, "a", "--reason", "r"];
    let (ok, why) = chat.lane(&overturn);
    assert!(
        !ok && why.contains("has held") && why.contains("--said"),
        "{why}"
    );
    chat.takes_words(&overturn);
    for (to, event, key) in [("dispute", &review, "b"), ("answer", &review, "q")] {
        chat.takes_words(&["finding", to, event, key, "--reason", "r"]);
    }
}

#[test]
fn a_yes_to_a_waiver_is_used_up_once_it_is_overturned() {
    let mut chat = Chat::new();
    let event = chat.raise("review", &[("a", "blocker")]);
    let get = |id: &str| chat.ok("lane", &["work", "get", id])["updated_at"].clone();
    get("1");
    let now = chat.later();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    chat.types("yes", &now);
    let waive = [
        "finding", "waive", &event, "a", "--reason", "r", "--kind", "accepted",
    ];
    chat.said(&waive, "yes");
    chat.ok(
        "fresh",
        &["finding", "overturn", &event, "a", "--reason", "r"],
    );
    chat.refused(&waive, "yes", "before there was this to approve");
}

#[test]
fn what_is_kept_for_the_owner_is_refused_without_words() {
    let chat = Chat::new();
    let event = chat.raise("review", &[("a", "blocker")]);
    let by = ["--reason", "r", "--kind", "accepted", "--by", "owner"];
    let before = chat.count("1");
    for args in [
        &[&["finding", "waive", &event, "a"][..], &by].concat()[..],
        &["work", "go-on", "1"],
        &["queue", "direct", "o/r#5"],
        &["queue", "add", "o/r#5", "--approve"],
        &["queue", "add", "o/r#5", "--full-send"],
        &["queue", "full-send", "on", "o/r#1"],
        &["queue", "level", "off", "o/r"],
        &["queue", "pause", "--orchestrator", "o/r"],
        &["work", "ready", "1", "--yes"],
        &["work", "rate", "1", "clean"],
        &["step", "done", "o/r#11", "rotate the key"],
        &["decision", "add", "w", "--why", "y", "--all-repos"],
        &["decision", "replace", "1", "w", "--why", "y"],
        &["decision", "withdraw", "1"],
        &["finding", "overturn", &event, "a", "--reason", "r"],
        &["merge", "--work", "1"],
        &[
            "check",
            "waive",
            "second-review",
            "--work",
            "1",
            "--reason",
            "r",
        ],
        &APPROVE,
    ] {
        let (ok, why) = chat.lane(args);
        assert!(!ok && why.contains("--said"), "{args:?}: {why}");
        assert!(!why.contains("terminal"), "{args:?}: {why}");
    }
    assert_eq!(chat.count("1"), before);
}

#[test]
fn an_agent_goes_on_without_words_where_it_may_today() {
    let mut chat = spoken();
    let event = chat.raise("review", &[("q", "question")]);
    let answer = ["finding", "answer", &event, "q", "--reason", "r"];
    for args in [&answer[..], &["queue", "limit", "2"]] {
        let (ok, out) = chat.lane(args);
        assert!(ok, "{args:?}: {out}");
        assert_eq!(chat.count("actor_agent = 'owner'"), 0, "{args:?}");
    }
    chat.takes_words(&["queue", "limit", "3"]);

    let unknown = [
        "finding", "waive", "999", "x", "--reason", "r", "--kind", "accepted",
    ];
    let before = chat.count("1");
    for (args, why) in [
        (&unknown[..], "finding 999/x"),
        (&["queue", "pause"], "goes with --orchestrator"),
        (&["queue", "add", "o/r#8"], "goes with --direct"),
    ] {
        let (ok, out) = chat.lane(&[args, &["--said", "new yes"]].concat());
        assert!(!ok && out.contains(why), "{args:?}: {out}");
    }
    assert_eq!(chat.count("1"), before);
}

#[test]
fn a_lanes_own_state_changes_on_the_owners_words() {
    let mut chat = spoken();
    chat.takes_words(&["work", "ready", "1", "--yes"]);
    let hold = Hold {
        on: true,
        session: "lane".into(),
        agent: "lane".into(),
        work: Some(1),
        ..Hold::default()
    };
    let (ok, why) = chat.lane(&["work", "go-on", "1", "--said", "new yes"]);
    assert!(!ok && why.contains("is not stopped"), "{why}");
    let lane = Actor {
        agent: Some("lane".into()),
        session: Some("lane".into()),
    };
    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    ledger.session_hold(&lane, &hold).unwrap().unwrap();
    chat.takes_words(&["work", "go-on", "1"]);
    let merged = json!({"pr": "o/r#11", "head_sha": SHA, "merge_sha": SHA, "merged_at": OLD});
    chat.event(EventKind::PrMerged, Some(1), merged);
    chat.takes_words(&["work", "rate", "1", "clean"]);
}

#[test]
fn words_do_not_undo_what_was_decided_after_them() {
    let mut chat = Chat::new();
    let event = chat.raise("review", &[("a", "blocker")]);
    let merged = json!({"pr": "o/r#11", "head_sha": SHA, "merge_sha": SHA, "merged_at": OLD});
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let older = "before there was this to approve";
    let reason = ["--reason", "r"];
    let waive = [
        &["finding", "waive", &event, "a", "--kind", "accepted"][..],
        &reason,
    ]
    .concat();

    let at = chat.later();
    chat.types("ok one", &at);
    chat.ok("fresh", &waive);
    chat.ok(
        "fresh",
        &["finding", "overturn", &event, "a", "--reason", "r"],
    );
    chat.refused(&waive, "ok one", older);

    chat.ok("fresh", &["work", "ready", "1", "--no"]);
    chat.refused(&["work", "ready", "1", "--yes"], "ok one", older);

    chat.event(EventKind::PrMerged, Some(1), merged);
    let at = chat.later();
    chat.types("ok two", &at);
    chat.ok("fresh", &["work", "rate", "1", "bad"]);
    chat.refused(&["work", "rate", "1", "clean"], "ok two", older);
}

const YES_OR_NO: [&str; 2] = ["yes, do it", "no"];

impl Chat {
    fn asks_to(&self, reason: &str, options: &[&str], command: &[&str]) -> (bool, Value) {
        let ask = ["ask", "--work", "1", "--to", "owner", "--reason", reason];
        let rest = [
            "May I?",
            "--recommend",
            "yes",
            "--checked=c",
            "--blocks",
            "all",
        ];
        let options = options.iter().flat_map(|o| ["--option", o]).collect();
        let command = match command {
            [] => vec![],
            command => [&["--", "chaperone"], command].concat(),
        };
        self.run_with(
            "lane",
            &[ask.to_vec(), rest.to_vec(), options, command].concat(),
            &WORK,
        )
    }

    fn asked(&self, command: &[&str]) -> String {
        let (ok, out) = self.asks_to("question.scope", &YES_OR_NO, command);
        assert!(ok, "{command:?}: {out}");
        out["event_id"].to_string()
    }

    fn owner_answers(&self, id: &str, text: &str) {
        let db = self.path("ledger.db").display().to_string();
        let args = ["--db", &db, "answer", id, text];
        let mut cmd = common::in_terminal(env!("CARGO_BIN_EXE_chaperone"), &args);
        for var in common::SESSION.into_iter().chain(["CHAPERONE_LOCAL"]) {
            cmd.env_remove(var);
        }
        cmd.env("HERDR_SOCKET_PATH", self.path("herdr.sock"));
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    fn opens_nothing(&self, command: &[&str], why: &str) {
        let before = self.count("1");
        let (ok, said) = self.lane(command);
        assert!(!ok && said.contains(why), "{command:?}: {said}");
        assert_eq!(self.count("1"), before, "{command:?}");
    }

    fn takes_an_answer(&self, command: &[&str]) {
        let other = self.asked(&["queue", "limit", "77"]);
        let id = self.asked(command);
        for id in [&other, &id] {
            self.owner_answers(id, "Yes, do it");
        }
        let (ok, out) = self.lane(command);
        assert!(ok, "{command:?}: {out}");
        let theirs = format!("payload_json->>'$.said.question' = {id}");
        let owner = format!("{theirs} AND actor_agent = 'owner' AND actor_session = 'cli'");
        assert!(self.count(&owner) > 0, "{command:?}: {out}");
        assert_eq!(self.count(&owner), self.count(&theirs), "{command:?}");
        assert_eq!(self.used(&id), 1, "{command:?}");
        assert_eq!(self.used(&other), 0, "{command:?}");
        self.ok("lane", &["queue", "limit", "77"]);
    }

    fn used(&self, id: &str) -> i64 {
        self.count(&format!("idempotency_key = 'yes_used:{id}'"))
    }
}

/// (cases gates-stay, refused-keeps-yes)
#[test]
fn every_command_of_the_owner_runs_on_the_answer_to_its_question_alone() {
    let chat = Chat::new();
    let review = [("a", "blocker"), ("b", "blocker"), ("q", "question")];
    let review = chat.raise("review", &review);
    let reason = ["--reason", "r"];
    let find = |to, event, key| [&["finding", to, event, key][..], &reason].concat();
    let waive = [find("waive", &review, "a"), vec!["--kind", "accepted"]].concat();
    chat.takes_an_answer(&waive);
    for (to, event, key) in [
        ("overturn", &review, "a"),
        ("dispute", &review, "b"),
        ("answer", &review, "q"),
    ] {
        chat.takes_an_answer(&find(to, event, key));
    }

    let git = |args: &[&str]| {
        let mut ran = Command::new("git");
        ran.args(["-c", "user.name=a", "-c", "user.email=a"])
            .args(args);
        assert!(ran.current_dir(chat.dir.path()).status().unwrap().success());
    };
    git(&["init", "-q", "-b", "feat"]);
    git(&["commit", "-q", "--allow-empty", "-m", "a"]);
    let at = chat.dir.path().to_str().unwrap();
    chat.ok("lane", &["work", "create", "--title", "t"]);
    let claim = ["work", "claim", "3", "--worktree", at, "--branch", "feat"];
    chat.ok("lane", &claim);
    common::restamp(&chat.path("ledger.db"), 3, "lean7");
    let size = ["size", "--work", "3", "--reason", "r"];
    let waive = [&["check", "waive"], &size[..], &["--lines", "900"]].concat();
    chat.takes_an_answer(&waive);
    let second = ["second-review", "--work", "3", "--reason", "r"];
    let second = [&["check", "waive"], &second[..]].concat();
    let before = chat.count("1");
    let (ok, why) = chat.run_with("other", &second, &WORK);
    assert!(!ok && why.to_string().contains("--said"), "{why}");
    assert_eq!(chat.count("1"), before);
    chat.takes_an_answer(&second);
    chat.takes_an_answer(&[&["check", "overturn"], &size[..]].concat());

    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    let who = |name: &str, session: &str| Actor {
        agent: Some(name.into()),
        session: Some(session.into()),
    };
    let owner = who("owner", "cli");
    let on = ledger.level_set(&owner, "o/r", Level::Watch, "/c", None, false);
    on.unwrap().unwrap();
    let started = ledger.orchestrator_start(&owner, "o/r", None, "w");
    started.unwrap().unwrap();
    chat.ok("lane", &["queue", "add", "o/r#5"]);
    for command in [
        &["queue", "pause", "--orchestrator", "o/r"][..],
        &["queue", "resume", "--orchestrator", "o/r"],
        &["queue", "direct", "o/r#5"],
        &["queue", "add", "o/r#6", "--direct"],
        &["queue", "add", "o/r#7", "--approve"],
        &["queue", "add", "o/r#8", "--direct", "--full-send"],
        &["queue", "full-send", "on", "o/r#1"],
        &["queue", "limit", "3"],
        &["queue", "level", "off", "o/r"],
        &APPROVE,
        &["work", "ready", "1", "--yes"],
    ] {
        chat.takes_an_answer(command);
    }

    let question = chat.ask("question.scope");
    chat.takes_an_answer(&["answer", &question, "Keep it"]);
    let question = chat.ask("question.product");
    let choice = ["answer", &question, "Cut it.", "--why", "nobody uses it"];
    let choice = chat.ok("orchestrator", &choice)["event_id"].to_string();
    chat.takes_an_answer(&["overrule", &choice, "Keep it."]);

    let hold = Hold {
        on: true,
        session: "lane".into(),
        agent: "lane".into(),
        work: Some(1),
        ..Hold::default()
    };
    let held = ledger.session_hold(&who("lane", "lane"), &hold);
    held.unwrap().unwrap();
    chat.takes_an_answer(&["work", "go-on", "1"]);

    // These two are refused later, by the merge's own rules and for want of a gh.
    for command in [
        &["merge", "--work", "1"][..],
        &["work", "merged", "1", "--pr", "o/r#11"],
    ] {
        let id = chat.asked(command);
        chat.owner_answers(&id, "yes");
        let (ok, out) = chat.lane(command);
        let later = ["the verdict is not YES", "no test reaches the network"];
        assert!(!ok && later.iter().any(|why| out.contains(why)), "{out}");
        assert_eq!(chat.used(&id), 0, "a refused command leaves the yes");
    }

    let merged = json!({"pr": "o/r#11", "head_sha": SHA, "merge_sha": SHA, "merged_at": OLD});
    chat.event(EventKind::PrMerged, Some(1), merged);
    chat.takes_an_answer(&["work", "rate", "1", "clean"]);
}

#[test]
fn only_an_answer_the_owner_gave_themselves_opens_a_command() {
    let mut chat = Chat::new();
    let ready = ["work", "ready", "1", "--yes"];
    let unsure = "chaperone can tell the owner gave";
    for who in ["owner", "orchestrator"] {
        let id = chat.asked(&ready);
        let why: &[&str] = if who == "owner" { &[] } else { &["--why", "w"] };
        chat.ok(who, &[&["answer", &id, "yes"], why].concat());
        chat.opens_nothing(&ready, unsure);
    }
    let id = chat.asked(&ready);
    let typed = json!({"type": "prompted", "by": "owner", "body": "yes"});
    chat.event(EventKind::AttentionRecorded, Some(1), typed);
    let mut closes = vec!["attention", "record", "--work", "1", "--type", "answered"];
    closes.extend(["--by", "owner", "--answers", &id, "--note", "yes"]);
    chat.ok("lane", &closes);
    chat.opens_nothing(&ready, unsure);

    let tabs = adding("tabs", "o/r");
    let id = chat.asked(&tabs);
    chat.types("yes to the tabs", AT);
    chat.said(&["answer", &id, "yes"], "yes to the tabs");
    let (ok, out) = chat.lane(&tabs);
    assert!(ok, "{out}");
}

/// (cases question-gone, relayed-words)
#[test]
fn a_yes_typed_in_one_chat_lets_any_session_run_it_and_ends_the_question() {
    let mut chat = Chat::new();
    let merged = ["work", "merged", "1", "--pr", "o/r#11"];
    let id = chat.asked(&merged);
    let open = |chat: &Chat| {
        let inbox = chat.ok("owner", &["inbox", "--json"])["items"].clone();
        let rows = inbox.as_array().unwrap().iter();
        rows.filter(|r| r["group"] == "question" && r["state"] == "open")
            .count()
    };
    assert_eq!(open(&chat), 1);
    let relayed = "Orchestrator: the owner said yes";
    chat.types(relayed, AT);
    chat.refused(&merged, "the owner said yes", "put that message there");
    assert_eq!(
        (open(&chat), chat.count("payload_json->>'$.type' = 'yes'")),
        (1, 0)
    );

    // Refused later, for want of a gh: the yes stays, for whoever runs it next.
    chat.types("yes merged", LATER);
    let words = [&merged[..], &["--said", "yes merged"]].concat();
    let (ok, why) = chat.run("orchestrator", &words);
    assert!(
        !ok && why.to_string().contains("reaches the network"),
        "{why}"
    );
    assert_eq!(open(&chat), 0);
    let answers =
        format!("payload_json->>'$.answers' = {id} AND payload_json->>'$.type' = 'answered'");
    assert_eq!(chat.count(&answers), 1);
    for who in ["lane", "fresh"] {
        let (ok, why) = chat.run_with(who, &merged, &WORK);
        assert!(
            !ok && why.to_string().contains("reaches the network"),
            "{why}"
        );
    }
    let (ok, why) = chat.asks_to("question.scope", &YES_OR_NO, &merged);
    let why = why.to_string();
    assert!(
        !ok && why.contains("nothing to ask") && why.contains("orchestrator's chat"),
        "{why}"
    );
}

/// (cases other-agent, spent-once, yes-before-question)
#[test]
fn the_record_says_where_a_yes_was_typed_and_who_used_it() {
    let chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let id = chat.asked(&tabs);
    chat.owner_answers(&id, "yes");
    let (ok, out) = chat.run_with("fresh", &tabs, &WORK);
    assert!(ok, "{out}");
    let said = &out["payload"]["said"];
    assert_eq!(
        (&said["words"], &said["from"]),
        (&json!("yes"), &json!("terminal"))
    );
    let by = format!("idempotency_key = 'yes_used:{id}' AND payload_json->>'$.agent' = 'fresh'");
    assert_eq!(chat.count(&by), 1);
    for who in ["fresh", "lane"] {
        let (ok, why) = chat.run_with(who, &tabs, &WORK);
        assert!(!ok && why.to_string().contains("was already used"), "{why}");
    }
}

/// (case close-plan-refused)
#[test]
fn a_question_that_decides_a_plan_is_not_closed() {
    let chat = Chat::new();
    chat.ok("lane", &["queue", "add", "o/r#5"]);
    let create = ["work", "create", "--title", "t", "--source", "github"];
    chat.ok("lane", &[&create[..], &["--source-id", "o/r#5"]].concat());
    let ask = ["ask", "--work", "3", "--to", "owner", "--reason"];
    let rest = ["question.one_way", "Build it so?", "--recommend", "yes"];
    let last = ["--checked=c", "--blocks", "all"];
    let id = chat.ok("lane", &[&ask[..], &rest, &last].concat())["event_id"].to_string();
    let (ok, why) = chat.run("lane", &["close", &id, "--why", "it settled"]);
    assert!(
        !ok && why.to_string().contains("whether a plan is built"),
        "{why}"
    );
}

#[test]
fn the_yes_to_a_lanes_question_ends_with_the_lane() {
    let chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let id = chat.asked(&tabs);
    chat.owner_answers(&id, "yes");
    chat.ok("lane", &["work", "cancel", "1", "--reason", "r"]);
    for who in ["lane", "fresh"] {
        let (ok, why) = chat.run_with(who, &tabs, &WORK);
        assert!(!ok && why.to_string().contains("is the owner's"), "{why}");
    }
    assert_eq!(chat.count("kind = 'decision.recorded'"), 0);
}

/// (case two-at-once)
#[test]
fn of_two_agents_at_once_one_uses_the_yes() {
    let chat = Chat::new();
    for round in 0..4 {
        let what = format!("tabs {round}");
        let tabs = adding(&what, "o/r");
        let id = chat.asked(&tabs);
        chat.owner_answers(&id, "yes");
        let ran = std::thread::scope(|s| {
            let run = |who: &'static str| {
                let (chat, tabs) = (&chat, &tabs);
                s.spawn(move || chat.run_with(who, tabs, &WORK).0)
            };
            let both = [run("fresh"), run("lane")];
            both.map(|b| b.join().unwrap())
        });
        assert_eq!(ran.iter().filter(|ok| **ok).count(), 1);
        let made = format!("kind = 'decision.recorded' AND payload_json LIKE '%{what}%'");
        assert_eq!(chat.count(&made), 1);
    }
}

/// (cases withdrawn, later-no)
#[test]
fn a_yes_ends_when_the_owner_takes_it_back() {
    let mut chat = Chat::new();
    let back = |chat: &Chat, command: &[&str]| {
        let args = [&["withdraw", "--why", "no, wait", "--"], command].concat();
        chat.ok("fresh", &args);
    };
    let ended = "took their yes back";
    let tabs = adding("tabs", "o/r");
    let id = chat.asked(&tabs);
    chat.owner_answers(&id, "yes");
    back(&chat, &tabs);
    chat.opens_nothing(&tabs, ended);
    let id = chat.asked(&tabs);
    chat.owner_answers(&id, "yes");
    let (ok, out) = chat.lane(&tabs);
    assert!(ok, "a newer yes counts: {out}");

    let wide = adding("wide", "o/r");
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let at = chat.later();
    chat.types("ok wide", &at);
    back(&chat, &wide);
    chat.refused(&wide, "ok wide", ended);

    let id = chat.asked(&APPROVE);
    chat.owner_answers(&id, "yes");
    assert!(chat.lane(&APPROVE).0);
    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    assert!(ledger.merge_approved(1, "o/r#11", SHA).unwrap());
    back(&chat, &APPROVE);
    assert!(!ledger.merge_approved(1, "o/r#11", SHA).unwrap());
    chat.opens_nothing(&APPROVE, ended);
}

/// (cases close-asker-only, close-is-no-yes, close-then-answer, close-lets-go)
#[test]
fn a_question_that_settled_itself_is_closed_by_its_asker_and_is_no_yes() {
    let chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let id = chat.asked(&tabs);
    let close = ["close", &id, "--why", "CI ran after all"];
    for who in ["fresh", "orchestrator", "owner"] {
        let (ok, why) = chat.run(who, &close);
        assert!(
            !ok && why.to_string().contains("only the session that asked"),
            "{why}"
        );
    }
    let (ok, why) = chat.run("lane", &["close", &id, "--why", " "]);
    assert!(!ok && why.to_string().contains("--why is one"), "{why}");
    chat.ok("lane", &close);
    assert_eq!(chat.ok("lane", &close)["replayed"], true);
    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    assert!(ledger.questions(None).unwrap().is_empty());
    chat.opens_nothing(&tabs, "is the owner's");

    let inbox = chat.ok("owner", &["inbox", "--json"])["items"].clone();
    let row = inbox
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["state"] == "closed");
    assert_eq!(row.unwrap()["settled"], "CI ran after all");
    let now = row.unwrap()["now"].as_str().unwrap();
    assert!(!now.contains("question"), "{now}");
    assert!(row.unwrap()["card"]["problem"].is_string());
    let lanes = chat.ok("owner", &["lanes"]);
    assert_eq!(lanes["items"][0]["asks"], serde_json::json!([]));
    chat.owner_answers(&id, "yes");
    let answered = ledger.questions(None).unwrap();
    assert!(answered[0].answer.as_ref().unwrap().unread);
    let (ok, why) = chat.run("lane", &["close", &id, "--why", "again"]);
    assert!(!ok && why.to_string().contains("already answered"), "{why}");
    let (ok, out) = chat.lane(&tabs);
    assert!(ok, "{out}");
    let id = chat.asked(&adding("b", "o/r"));
    chat.owner_answers(&id, "no");
    let (ok, why) = chat.run("lane", &["close", &id, "--why", "w"]);
    assert!(!ok && why.to_string().contains("already answered"), "{why}");
}

/// (case word-edge)
#[test]
fn of_the_options_only_the_yes_opens_the_command() {
    let chat = Chat::new();
    for (what, text, opens) in [
        ("4", "No", false),
        ("5", "yes,  do it", true),
        ("6", "fine by me", false),
        ("7", "no: not before the release", false),
        ("8", "yes", true),
        ("9", "\"OK\", go", true),
        ("10", "Approved.", true),
        ("11", "not now", false),
        ("12", "yesterday", false),
    ] {
        let add = adding(what, "o/r");
        let id = chat.asked(&add);
        chat.owner_answers(&id, text);
        match opens {
            true => assert!(chat.lane(&add).0, "{text}"),
            false => chat.opens_nothing(&add, "starts with yes or ok or approved"),
        }
    }
    let add = adding("13", "o/r");
    let (_, out) = chat.asks_to("question.scope", &["yes", "ok, but later"], &add);
    let id = out["event_id"].to_string();
    chat.owner_answers(&id, "ok, but later");
    chat.opens_nothing(&add, "only its yes option");
    let before = chat.count("1");
    for options in [&["no", "later"][..], &["yes", "yes, later"]] {
        let (ok, out) = chat.asks_to("question.scope", options, &["queue", "limit", "7"]);
        assert!(
            !ok && out.to_string().contains("exactly one --option"),
            "{out}"
        );
    }
    assert_eq!(chat.count("1"), before);
}

/// (cases changed-commit, changed-arguments)
#[test]
fn an_answer_opens_nothing_that_came_after_it_and_nothing_twice() {
    let chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let id = chat.asked(&tabs);
    chat.owner_answers(&id, "yes");
    assert!(chat.lane(&tabs).0);
    chat.opens_nothing(&tabs, "was already used");

    let id = chat.asked(&APPROVE);
    chat.owner_answers(&id, "yes");
    assert!(chat.lane(&APPROVE).0);
    let (ok, again) = chat.lane(&APPROVE);
    assert!(ok && again.contains("\"replayed\":true"), "{again}");
    chat.hand_off("1", "o/r#11", &"2".repeat(40));
    chat.opens_nothing(&APPROVE, "was to something else");
    chat.opens_nothing(&APPROVE, &format!("at {SHA}"));

    let event = chat.raise("review", &[("a", "blocker")]);
    let of = [&event, "a", "--reason", "r"];
    let waive = [&["finding", "waive"], &of[..], &["--kind", "accepted"]].concat();
    let id = chat.asked(&waive);
    chat.owner_answers(&id, "yes");
    let mut other = waive.clone();
    other[7] = "scope";
    chat.opens_nothing(&other, "--kind accepted");
    chat.ok("fresh", &other);
    chat.ok("fresh", &[&["finding", "overturn"], &of[..]].concat());
    chat.opens_nothing(&waive, "before there was this to approve");
}

#[test]
fn a_question_without_the_command_or_the_answer_opens_nothing() {
    let chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let plain = chat.ask("question.scope");
    chat.owner_answers(&plain, "yes");
    chat.opens_nothing(&tabs, "is the owner's");
    chat.asked(&tabs);
    chat.opens_nothing(&tabs, "is the owner's");

    let before = chat.count("1");
    for (command, why) in [
        (&["work", "get", "1"][..], "not one kept for the owner"),
        (&["no-such"], "unrecognized subcommand"),
    ] {
        let (ok, out) = chat.asks_to("question.scope", &YES_OR_NO, command);
        assert!(!ok && out.to_string().contains(why), "{out}");
    }
    assert_eq!(chat.count("1"), before);
}

/// (case one-way-two)
#[test]
fn a_one_way_act_takes_a_second_answer_or_words_after_the_first() {
    let mut chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let one_way = |chat: &Chat| {
        let (ok, out) = chat.asks_to("question.one_way", &YES_OR_NO, &tabs);
        assert!(ok, "{out}");
        out["event_id"].to_string()
    };
    let first = one_way(&chat);
    chat.owner_answers(&first, "yes");
    chat.opens_nothing(&tabs, "takes a second yes");
    let second = one_way(&chat);
    assert_ne!(first, second);
    chat.ok("lane", &["close", &second, "--why", "w"]);
    chat.opens_nothing(&tabs, "takes a second yes");
    chat.owner_answers(&second, "yes");
    assert!(chat.lane(&tabs).0);
    assert_eq!((chat.used(&first), chat.used(&second)), (1, 1));

    let question = chat.ask("question.one_way");
    let answer = ["answer", &question, "yes"];
    let id = chat.asked(&answer);
    chat.owner_answers(&id, "yes");
    chat.types("sure", AT);
    let words = [&answer[..], &["--said", "sure"]].concat();
    let (ok, why) = chat.lane(&words);
    assert!(!ok && why.contains("takes a second yes"), "{why}");
    chat.asks("This drops the table. Sure?");
    chat.types("sure", LATER);
    let (ok, out) = chat.lane(&words);
    assert!(ok, "{out}");
}

/// (cases old-yes, off-free)
#[test]
fn a_yes_turns_full_send_on_once() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let older = "before there was this to approve";
    let on = ["queue", "full-send", "on", "o/r#1"];
    chat.types("older than the lane", OLD);
    chat.refused(&on, "older than the lane", older);

    let at = chat.later();
    chat.types("full send it", &at);
    chat.said(&on, "full send it");
    chat.refused(&on, "full send it", older);
    let (ok, off) = chat.lane(&["queue", "full-send", "off", "o/r#1"]);
    assert!(ok, "{off}");
    chat.refused(&on, "full send it", older);

    let add = ["queue", "add", "o/r#5", "--full-send"];
    let at = chat.later();
    chat.types("queue 5 and send it", &at);
    let added = chat.said(&add, "queue 5 and send it");
    assert_eq!(added["full_send"]["payload"]["on"], true, "{added}");
    chat.ok("lane", &["queue", "remove", "o/r#5"]);
    chat.refused(&add, "queue 5 and send it", older);
    let item = ["queue", "full-send", "on", "o/r#5"];
    chat.ok("lane", &["queue", "add", "o/r#5"]);
    chat.refused(&item, "queue 5 and send it", older);
}

/// (cases approves-nothing, old-yes)
#[test]
fn a_decision_of_the_owners_approves_nothing() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let add = [
        "decision",
        "add",
        "merge it",
        "--why",
        "merge o/r#11, yes",
        "--repo",
        "o/r",
    ];
    chat.types("merge it", OLD);
    let first = chat.said(&add, "merge it");
    let said = &first["payload"]["said"];
    assert_eq!(
        (&said["words"], &said["chat"]),
        (&json!("merge it"), &json!("chat"))
    );
    let id = first["event_id"].to_string();
    let older = "before there was this to approve";
    chat.refused(&add, "merge it", older);

    chat.refused(&APPROVE, "merge it", older);
    let merge = ["merge", "--work", "1"];
    chat.refused(&merge, "merge it", older);
    for command in [&APPROVE[..], &merge] {
        let (ok, why) = chat.lane(command);
        assert!(!ok && why.contains("--said"), "{why}");
    }
    assert_eq!(chat.approvals(), 0);
    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    assert!(!ledger.merge_approved(1, "o/r#11", SHA).unwrap());

    let withdraw = ["decision", "withdraw", &id];
    let replace = ["decision", "replace", &id, "wait", "--why", "y"];
    chat.refused(&withdraw, "merge it", older);
    chat.refused(&replace, "merge it", older);
    let at = chat.later();
    chat.types("wait with it", &at);
    let second = chat.said(&replace, "wait with it")["event_id"].to_string();
    chat.takes_an_answer(&["decision", "withdraw", &second]);
    chat.takes_an_answer(&add);
}

/// `decision add <what> --why y`, on `on`: a repo, or `all`.
fn adding<'a>(what: &'a str, on: &'a str) -> Vec<&'a str> {
    let add = ["decision", "add", what, "--why", "y"];
    match on {
        "all" => [&add[..], &["--all-repos"]].concat(),
        repo => [&add[..], &["--repo", repo]].concat(),
    }
}

#[test]
fn words_from_before_a_decision_ended_do_not_add_it_again() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    chat.types("ok", OLD);
    let first = chat.said(&adding("a", "o/r"), "ok")["event_id"].to_string();
    chat.said(&adding("b", "o/r"), "ok");
    let theirs = chat.said(&adding("c", "o/s"), "ok")["event_id"].to_string();
    let every = chat.said(&adding("d", "all"), "ok")["event_id"].to_string();
    let question = chat.asked(&adding("e", "o/r"));
    chat.owner_answers(&question, "yes");

    let ended = "before a decision there was replaced or withdrawn";
    chat.ok("", &["decision", "withdraw", &first]);
    for on in ["o/r", "O/R", "all"] {
        chat.refused(&adding("a again", on), "ok", ended);
    }
    assert!(!question.is_empty());
    chat.opens_nothing(&adding("e", "o/r"), ended);
    chat.said(&adding("a", "o/s"), "ok");
    let replace = ["decision", "replace", &theirs, "c now", "--why", "y"];
    chat.ok("", &replace);
    chat.refused(&adding("c again", "o/s"), "ok", ended);
    chat.said(&adding("f", "o/t"), "ok");
    chat.ok("", &["decision", "withdraw", &every]);
    chat.refused(&adding("d again", "o/t"), "ok", ended);
}

#[test]
fn one_message_ends_a_decision_and_adds_others() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    chat.types("tabs", OLD);
    let tabs = chat.said(&adding("tabs", "o/r"), "tabs")["event_id"].to_string();
    let at = chat.later();
    chat.types("drop tabs, use spaces, and no emoji", &at);
    let between = chat.later();
    chat.types("hm", &between);
    chat.said(&["decision", "withdraw", &tabs], "drop tabs");
    for what in ["spaces", "no emoji"] {
        chat.said(&adding(what, "o/r"), "use spaces, and no emoji");
        let twice = "before there was this to approve";
        chat.refused(&adding(what, "o/r"), "use spaces, and no emoji", twice);
    }
    let ended = "before a decision there was replaced or withdrawn";
    chat.refused(&adding("tabs again", "o/r"), "hm", ended);

    let list = chat.ok("", &["decision", "list"]);
    let id = |n: usize| list["items"][n]["id"].to_string();
    let at = chat.later();
    chat.types("ok, and wide ones", &at);
    let old = chat.later();
    chat.types("sure", &old);
    let replace = |id: String, what: &str, words: &str| {
        let args = ["decision", "replace", &id, what, "--why", "y"];
        chat.run("orchestrator", &[&args[..], &["--said", words]].concat())
    };
    assert!(replace(id(0), "wide", "wide ones").0);
    let (ok, why) = replace(id(1), "tabs", "sure");
    assert!(!ok && why.to_string().contains(ended), "{why}");
    assert!(replace(id(1), "ok", "ok, and").0);
}

#[test]
fn a_message_that_ends_one_decision_does_not_bring_back_one_that_ended_after_it() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    chat.types("both", OLD);
    let add = |what| chat.said(&adding(what, "o/r"), "both")["event_id"].to_string();
    let (a, b) = (add("a"), add("b"));
    let at = chat.later();
    chat.types("ok", &at);
    chat.ok("", &["decision", "withdraw", &a]);
    chat.said(&["decision", "withdraw", &b], "ok");
    let ended = "before a decision there was replaced or withdrawn";
    chat.refused(&adding("a again", "o/r"), "ok", ended);
}

#[test]
fn a_repos_yes_to_a_commit_ends_with_an_overrule_its_use_or_another_commit() {
    let chat = Chat::new();
    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let on = ledger.level_set(&owner, "o/r", Level::Watch, "/c", None, false);
    on.unwrap().unwrap();
    let started = ledger.orchestrator_start(&owner, "o/r", None, "w").unwrap();
    let session = json!(started.unwrap())["payload"]["session"].take();
    let envs = [("DAISY_SESSION", session.as_str().unwrap())];
    let run = |args: &[&str]| {
        let (ok, out) = chat.run_with("orchestrator", args, &envs);
        assert!(ok, "{args:?}: {out}");
        out
    };
    let ask = ["ask", "--repo=o/r", "--to=owner", "--reason=question.scope"];
    let rest = [
        "May I?",
        "--recommend=yes",
        "--checked=c",
        "--blocks=all",
        "--",
    ];
    let question = chat.ask("question.product");
    let choice = ["answer", &question, "Cut it.", "--why", "nobody uses it"];
    let choice = run(&choice)["event_id"].to_string();
    let ask = [&ask[..], &rest, &APPROVE].concat();
    let refused = |why: &str| {
        let before = chat.approvals();
        let (ok, said) = chat.run_with("orchestrator", &APPROVE, &envs);
        assert!(!ok && said.to_string().contains(why), "{said}");
        assert_eq!(chat.approvals(), before);
    };
    let yes = || {
        let id = run(&ask)["event_id"].to_string();
        chat.owner_answers(&id, "yes");
        id
    };
    yes();
    chat.ok("owner", &["overrule", &choice, "Keep it."]);
    refused("before there was this");
    yes();
    run(&APPROVE);
    assert_eq!(run(&APPROVE)["replayed"], true);
    assert_eq!(chat.approvals(), 1);
    chat.hand_off("1", "o/r#11", &SHA.replace('1', "2"));
    refused("was to something else");
}

#[test]
fn a_closed_question_takes_no_older_words_and_one_way_still_two() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    chat.types("ok", "2020-01-01T00:01:00.000Z");
    let id = chat.asked(&adding("tabs", "o/r"));
    chat.ok("lane", &["close", &id, "--why", "w"]);
    let older = "before there was this to approve";
    chat.refused(&["answer", &id, "yes"], "ok", older);
    let id = chat.ask("question.one_way");
    chat.ok("lane", &["close", &id, "--why", "w"]);
    chat.types("sure", AT);
    chat.refused(&["answer", &id, "yes"], "sure", "takes a second yes");
}

#[test]
fn a_no_holds_after_the_lane_that_asked_has_ended() {
    let chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let first = chat.asked(&tabs);
    chat.owner_answers(&first, "yes");
    let ask = ["ask", "--work", "2", "--to", "owner", "--reason"];
    let rest = ["question.one_way", "Sure?", "--recommend", "yes"];
    let last = ["--checked=c", "--blocks", "all", "--"];
    let ask = [&ask[..], &rest, &last, &tabs].concat();
    let second = chat.ok("lane", &ask)["event_id"].to_string();
    chat.owner_answers(&second, "no");
    chat.opens_nothing(&tabs, "is no yes");
    chat.ok("lane", &["work", "cancel", "2", "--reason", "r"]);
    chat.opens_nothing(&tabs, "said no to it");
}

#[test]
fn a_question_closed_too_early_is_asked_anew() {
    let chat = Chat::new();
    let first = chat.ask("question.scope");
    chat.ok("lane", &["close", &first, "--why", "w"]);
    let again = chat.ask("question.scope");
    assert_ne!(first, again);
    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    assert_eq!(ledger.questions(None).unwrap()[0].id.to_string(), again);
}

#[test]
fn older_words_raise_no_limit_again_after_a_questions_yes_did() {
    let mut chat = Chat::new();
    let git = |args: &[&str]| {
        let mut ran = Command::new("git");
        ran.args(["-c", "user.name=a", "-c", "user.email=a"])
            .args(args);
        assert!(ran.current_dir(chat.dir.path()).status().unwrap().success());
    };
    git(&["init", "-q", "-b", "feat"]);
    git(&["commit", "-q", "--allow-empty", "-m", "a"]);
    let at = chat.dir.path().to_str().unwrap();
    chat.ok("lane", &["work", "create", "--title", "t"]);
    let claim = ["work", "claim", "3", "--worktree", at, "--branch", "feat"];
    chat.ok("lane", &claim);
    common::restamp(&chat.path("ledger.db"), 3, "lean7");
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let waive = |why| {
        [
            "check",
            "waive",
            "second-review",
            "--work",
            "3",
            "--reason",
            why,
        ]
    };
    let at = chat.later();
    chat.types("yes", &at);
    let id = chat.asked(&waive("x"));
    chat.owner_answers(&id, "yes");
    let (ok, out) = chat.lane(&waive("x"));
    assert!(ok, "{out}");
    chat.refused(&waive("y"), "yes", "before there was this to approve");
}

#[test]
fn a_repos_question_ends_with_the_yes_given_elsewhere() {
    let mut chat = Chat::new();
    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let on = ledger.level_set(&owner, "o/r", Level::Watch, "/c", None, false);
    on.unwrap().unwrap();
    let started = ledger.orchestrator_start(&owner, "o/r", None, "w").unwrap();
    let session = json!(started.unwrap())["payload"]["session"].take();
    let envs = [("DAISY_SESSION", session.as_str().unwrap())];
    let ask = |command: &[&str]| {
        let on = ["ask", "--repo=o/r", "--to=owner", "--reason=question.scope"];
        let rest = [
            "May I?",
            "--recommend=yes",
            "--checked=c",
            "--blocks=all",
            "--",
        ];
        let (ok, out) = chat.run_with("orchestrator", &[&on[..], &rest, command].concat(), &envs);
        assert!(ok, "{out}");
        out["event_id"].to_string()
    };
    ask(&adding("tabs", "o/r"));
    // Refused as there is no such decision, so its yes stands.
    let gone = ["decision", "withdraw", "999"];
    let aside = ask(&gone);
    chat.types("yes to both", AT);
    chat.said(&adding("tabs", "o/r"), "yes to both");
    let words = [&gone[..], &["--said", "yes to both"]].concat();
    let (ok, why) = chat.lane(&words);
    assert!(!ok && !why.contains("is the owner's"), "{why}");
    let left = ledger.questions(None).unwrap();
    assert_eq!(left.len(), 1, "the one whose command ran is gone");
    let about = format!("answered:{aside}");
    let decide = ["decide", &about, "--why", "not now"];
    let (ok, out) = chat.run_with("orchestrator", &decide, &envs);
    assert!(ok, "{out}");
    chat.opens_nothing(&gone, "was put aside");
    let (ok, why) = chat.lane(&words);
    assert!(!ok && why.contains("was put aside"), "{why}");
    let off = ledger.level_set(&owner, "o/r", Level::Off, "/c", None, false);
    off.unwrap().unwrap();
    chat.opens_nothing(&gone, "was put aside");
}

#[test]
fn the_words_that_answered_a_question_run_its_command_once() {
    let mut chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let id = chat.asked(&tabs);
    chat.types("yes tabs", AT);
    chat.said(&["answer", &id, "yes"], "yes tabs");
    let (ok, out) = chat.lane(&tabs);
    assert!(ok, "{out}");
    let words = [&tabs[..], &["--said", "yes tabs"]].concat();
    let used = |chat: &Chat| {
        let (ok, why) = chat.lane(&words);
        assert!(!ok && why.contains("already used"), "{why}");
    };
    used(&chat);
    chat.ok("lane", &["work", "cancel", "1", "--reason", "r"]);
    used(&chat);
    assert_eq!(chat.count("kind = 'decision.recorded'"), 1);
}

/// A lane's question and one of the repo about the same command, and how the orchestrator runs.
fn two_questions(chat: &Chat, command: &[&str]) -> (String, String, String) {
    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let on = ledger.level_set(&owner, "o/r", Level::Watch, "/c", None, false);
    on.unwrap().unwrap();
    let started = ledger.orchestrator_start(&owner, "o/r", None, "w").unwrap();
    let session = json!(started.unwrap())["payload"]["session"].take();
    let session = session.as_str().unwrap().to_string();
    let of_lane = chat.asked(command);
    let ask = ["ask", "--repo=o/r", "--to=owner", "--reason=question.scope"];
    let rest = ["May I?", "--recommend=yes", "--checked=c", "--blocks=all"];
    let ask = [&ask[..], &rest, &["--"], command].concat();
    let envs = [("DAISY_SESSION", session.as_str())];
    let (ok, out) = chat.run_with("orchestrator", &ask, &envs);
    assert!(ok, "{out}");
    (of_lane, out["event_id"].to_string(), session)
}

fn put_aside(chat: &Chat, id: &str, session: &str) {
    let decide = ["decide", &format!("answered:{id}"), "--why", "not now"];
    let (ok, out) = chat.run_with("orchestrator", &decide, &[("DAISY_SESSION", session)]);
    assert!(ok, "{out}");
}

#[test]
fn a_yes_put_aside_through_another_question_is_over() {
    let chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let (of_lane, of_repo, session) = two_questions(&chat, &tabs);
    chat.owner_answers(&of_lane, "yes");
    put_aside(&chat, &of_repo, &session);
    chat.opens_nothing(&tabs, "was put aside");
}

#[test]
fn words_put_aside_as_an_answer_are_over_as_a_yes_too() {
    let mut chat = Chat::new();
    let gone = ["decision", "withdraw", "999"];
    let (of_lane, of_repo, session) = two_questions(&chat, &gone);
    chat.types("yes both", AT);
    chat.said(&["answer", &of_lane, "yes"], "yes both");
    // Refused as there is no such decision, so its yes stands.
    let (ok, why) = chat.lane(&[&gone[..], &["--said", "yes both"]].concat());
    assert!(!ok && why.contains("not found"), "{why}");
    put_aside(&chat, &of_repo, &session);
    chat.opens_nothing(&gone, "was put aside");
    chat.ok("lane", &["work", "cancel", "1", "--reason", "r"]);
    chat.opens_nothing(&gone, "was put aside");
}

#[test]
fn used_words_answer_no_closed_question_about_the_same_command() {
    let mut chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let id = chat.asked(&tabs);
    chat.ok("lane", &["close", &id, "--why", "w"]);
    chat.types("yes tabs", AT);
    chat.said(&tabs, "yes tabs");
    chat.refused(&["answer", &id, "yes"], "yes tabs", "already used");
    chat.opens_nothing(&tabs, "already used");
}

#[test]
fn an_answer_counts_from_when_the_owner_typed_it() {
    let mut chat = Chat::new();
    chat.log(&["2019-01-01T00:00:00.000000Z start"]);
    let tabs = adding("tabs", "o/r");
    let id = chat.asked(&tabs);
    let at = chat.later();
    chat.types("yes tabs", &at);
    std::thread::sleep(std::time::Duration::from_millis(5));
    let back = [&["withdraw", "--why", "no longer", "--"], &tabs[..]].concat();
    chat.ok("lane", &back);
    chat.said(&["answer", &id, "yes"], "yes tabs");
    chat.opens_nothing(&tabs, "took their yes back");
}

#[test]
fn a_yes_to_one_lanes_ready_readies_no_other_lane() {
    let chat = Chat::new();
    let ready = |id| ["work", "ready", id, "--yes"];
    let id = chat.asked(&ready("1"));
    chat.owner_answers(&id, "yes");
    let hook = |command: &str| {
        let mut run = Command::new(env!("CARGO_BIN_EXE_chaperone"));
        run.arg("--db").arg(chat.path("ledger.db"));
        run.args(["hook", "pre-bash"])
            .envs([("CHAPERONE_WORK", "1"), ("DAISY_AGENT", "lane")])
            .env("DAISY_SESSION", "lane")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let mut child = run.spawn().unwrap();
        let input = json!({"tool_input": {"command": command}}).to_string();
        let mut stdin = child.stdin.take().unwrap();
        std::io::Write::write_all(&mut stdin, input.as_bytes()).unwrap();
        drop(stdin);
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    };
    assert_eq!(hook("chaperone work ready 1 --yes"), "");
    for other in ["ready 2 --yes", "ready --yes 2", "ready $N --yes"] {
        let out = hook(&format!("chaperone work {other}"));
        assert!(out.contains("\"deny\""), "{other}: {out}");
    }
    let overridden = "kind = 'lane.ready_overridden'";
    let (ok, why) = chat.run_with("fresh", &ready("2"), &WORK);
    assert!(!ok && why.to_string().contains("is the owner's"), "{why}");
    assert_eq!(chat.count(overridden), 0);
    let (ok, out) = chat.run_with("fresh", &ready("1"), &WORK);
    assert!(ok, "{out}");
    let (ok, why) = chat.run_with("fresh", &ready("1"), &WORK);
    assert!(!ok && why.to_string().contains("already used"), "{why}");
    assert_eq!(chat.count(overridden), 1);
}

#[test]
fn a_yes_an_older_chaperone_used_stays_used() {
    let chat = Chat::new();
    let direct = ["queue", "add", "o/r#8", "--direct"];
    let id = chat.asked(&direct);
    chat.owner_answers(&id, "yes");
    let id: i64 = id.parse().unwrap();
    let ledger = Ledger::open(&chat.path("ledger.db")).unwrap();
    let act = ledger.questions(None).unwrap()[0].act.clone().unwrap();
    chat.ok("lane", &["queue", "add", "o/r#8"]);
    let added_at = ledger.queue().unwrap().items[0].added_at.clone();
    let said = |machine: Value| {
        json!({"words": "yes", "act": act, "question": id,
            "typed_at": OLD, "agent": "lane", "session": "lane", "machine": machine})
    };
    let marked = |said| {
        let mark = json!({"key": "o/r#8", "repo": "o/r", "added_at": added_at, "mark": "direct", "said": said});
        let before = chat.count("1");
        chat.event(EventKind::QueueMarked, None, mark);
        assert_eq!(chat.count("1"), before + 1);
    };
    let used = || ledger.yeses(&act).unwrap()[0].used;
    marked(said(json!("laptop")));
    assert!(!used(), "another machine's question has the same number");
    marked(said(Value::Null));
    assert!(used());
    chat.opens_nothing(&direct, "already used");
}

#[test]
fn an_answer_nobody_can_tell_is_the_owners_settles_no_other_question() {
    let chat = Chat::new();
    let tabs = adding("tabs", "o/r");
    let (of_lane, of_repo, _) = two_questions(&chat, &tabs);
    chat.ok("owner", &["answer", &of_lane, "yes"]);
    let settled = format!("payload_json->>'$.answers' = {of_repo}");
    assert_eq!(chat.count(&settled), 0);
    chat.owner_answers(&of_repo, "yes");
    let (ok, out) = chat.lane(&tabs);
    assert!(ok, "{out}");
}
