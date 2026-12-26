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
    let commands: [(&[&str], &str); 4] = [
        (&["queue", "direct", "o/r#5"], "send o/r#5 direct"),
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
    let there = [&APPROVE[..], &["--machine", "server"]].concat();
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
    let plan = chat.raise("plan_check", &[("p", "blocker")]);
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
    for (to, event, key) in [
        ("dispute", &review, "b"),
        ("accept", &plan, "p"),
        ("answer", &review, "q"),
    ] {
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
        &["queue", "level", "off", "o/r"],
        &["queue", "pause", "--orchestrator", "o/r"],
        &["work", "ready", "1", "--yes"],
        &["work", "rate", "1", "clean"],
        &["finding", "overturn", &event, "a", "--reason", "r"],
        &["merge", "--work", "1"],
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
