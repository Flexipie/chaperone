//! Sample transcript and herdr log for #577.

mod common;

use std::path::PathBuf;
use std::process::Command;

use chaperone_core::ledger::{Actor, Ledger};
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
