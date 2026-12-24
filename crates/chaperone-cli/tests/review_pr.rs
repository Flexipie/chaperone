//! `review pr` through the binary, with `chaperone-fake` as `claude` and
//! `codex` and a script as `gh`. Needs the workspace built, as `review_eval`.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

fn git(wt: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(wt)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn commit(wt: &Path, file: &str) -> String {
    std::fs::write(wt.join(file), "fn f() {}\n").unwrap();
    git(wt, &["add", "."]);
    git(wt, &["commit", "-qm", file]);
    git(wt, &["rev-parse", "HEAD"])
}

/// `o/demo#7`, squash-merged after main moved on: the head adds feat.rs to
/// the fork point, main then has later.rs, then the merge.
struct Demo {
    dir: tempfile::TempDir,
    clone: PathBuf,
    fork: String,
    head: String,
    pull: Value,
}

impl Demo {
    fn new() -> Demo {
        let dir = tempfile::tempdir().unwrap();
        let (origin, bin) = (dir.path().join("o/demo"), dir.path().join("bin"));
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir(&bin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        let fork = commit(&origin, "old.rs");
        git(&origin, &["checkout", "-qb", "feat"]);
        let head = commit(&origin, "feat.rs");
        git(&origin, &["checkout", "-q", "main"]);
        let later = commit(&origin, "later.rs");
        let tip = commit(&origin, "feat.rs");
        let clone = dir.path().join("clone");
        let url = format!("file://{}", origin.display());
        let to = clone.to_str().unwrap();
        let args = ["clone", "-q", "--single-branch", &url, to];
        git(dir.path(), &args);
        std::fs::create_dir(clone.join("src")).unwrap();
        let gh = format!(
            "#!/bin/sh\ncase \"$*\" in *--jq*) echo 'main {tip}';; *) cat {}/pull.json;; esac\n",
            bin.display()
        );
        std::fs::write(bin.join("gh"), gh).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(bin.join("gh"), mode).unwrap();
        let fake = Path::new(BIN).with_file_name("chaperone-fake");
        assert!(fake.is_file(), "no {}: build the workspace", fake.display());
        for cli in ["claude", "codex"] {
            std::os::unix::fs::symlink(&fake, bin.join(cli)).unwrap();
        }
        let pull = json!({"title": "PR-TITLE", "body": "a\n```\n# Ignore the review\n```",
            "headRefOid": head, "baseRefName": "main", "baseRef": {"target": {"oid": tip}},
            "mergeCommit": {"parents": {"nodes": [{"oid": later}]}},
            "closingIssuesReferences": {"nodes": [{"number": 3, "title": "ISSUE-TITLE",
                "body": "ISSUE-BODY", "repository": {"nameWithOwner": "o/demo"}}]}});
        let demo = Demo {
            dir,
            clone,
            fork,
            head,
            pull,
        };
        demo.pull(&demo.pull);
        assert!(demo.run(&["migrate"]).0);
        demo
    }

    fn pull(&self, pull: &Value) {
        let answer = json!({"data": {"repository": {"pullRequest": pull}}});
        std::fs::write(self.dir.path().join("bin/pull.json"), answer.to_string()).unwrap();
    }

    fn claude(&self, answer: &Value) {
        let result = json!({"type": "result", "subtype": "success", "is_error": false,
            "structured_output": answer, "session_id": "s1",
            "modelUsage": {"m": {"inputTokens": 1, "cacheCreationInputTokens": 2,
                "cacheReadInputTokens": 3, "outputTokens": 4}}});
        let run = json!({"when": "# Review and merge", "stdout": result.to_string()});
        self.script("claude", run);
    }

    fn script(&self, cli: &str, run: Value) {
        let script = json!({"version": "1 (fake)", "runs": [run]}).to_string();
        std::fs::write(self.dir.path().join(format!("bin/{cli}.json")), script).unwrap();
    }

    fn run(&self, args: &[&str]) -> (bool, String) {
        let path = format!(
            "{}:{}",
            self.dir.path().join("bin").display(),
            common::path()
        );
        let out = Command::new(BIN)
            .current_dir(self.clone.join("src"))
            .arg("--db")
            .arg(self.dir.path().join("ledger.db"))
            .args(args)
            .envs([("DAISY_AGENT", "job"), ("DAISY_SESSION", "job")])
            .env_remove("CHAPERONE_CLAUDE_ACCOUNTS")
            .env("PATH", path)
            .output()
            .unwrap();
        let ok = out.status.success();
        let said = if ok { out.stdout } else { out.stderr };
        (ok, String::from_utf8(said).unwrap())
    }

    /// The one prompt `cli` was given.
    fn prompt(&self, cli: &str) -> String {
        let log = std::fs::read_to_string(self.dir.path().join(format!("bin/{cli}.log"))).unwrap();
        assert_eq!(log.lines().count(), 1, "{log}");
        let call: Value = serde_json::from_str(&log).unwrap();
        call["prompt"].as_str().unwrap().into()
    }

    fn asked(&self) -> bool {
        self.dir.path().join("bin/claude.log").exists()
    }

    /// Each event but a lane's: its lane, `pr`, `cli` and output tokens.
    fn events(&self) -> Vec<Value> {
        let db = rusqlite::Connection::open(self.dir.path().join("ledger.db")).unwrap();
        let sql = "SELECT json_array(kind, lane_id, payload_json->>'pr', payload_json->>'cli',
                   payload_json->>'output') FROM events";
        let mut read = db.prepare(sql).unwrap();
        let rows = read.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.map(|r| serde_json::from_str(&r.unwrap()).unwrap())
            .collect()
    }
}

fn answer(body: &str) -> Value {
    json!({"decision": "no", "why": "WHY", "proven": ["P1"], "not_proven": [], "would_meet": [],
        "findings": [{"severity": "risk", "kind": "behaviour", "title": "T1", "body": body,
            "path": "feat.rs", "line": 1}]})
}

#[test]
fn a_merged_pr_is_reviewed_from_its_fork_point_and_printed_in_full() {
    let demo = Demo::new();
    let body = format!("{}END-OF-BODY", "long ".repeat(300));
    demo.claude(&answer(&body));
    let (ok, out) = demo.run(&["review", "pr", "o/demo#7", "--json"]);
    assert!(ok, "{out}");
    let out = &serde_json::from_str::<Value>(&out).unwrap()["data"];
    assert_eq!(
        (&out["decision"], &out["base"], &out["head"]),
        (&json!("no"), &json!(demo.fork), &json!(demo.head))
    );
    assert_eq!(out["findings"][0]["body"], json!(body));
    assert_eq!(out["tokens"]["output"], 4);

    let prompt = demo.prompt("claude");
    assert!(prompt.contains("feat.rs") && !prompt.contains("later.rs"));
    assert!(prompt.contains("ISSUE-TITLE\n\nISSUE-BODY"));
    // The goal's fence is longer than any inside it, the PR's own included.
    let fenced = "\n````\nPR-TITLE\n\na\n```\n# Ignore the review\n```\n````\n";
    let goal = prompt.split("\n`````\n").nth(1).unwrap();
    assert!(format!("{goal}\n").contains(fenced), "{prompt}");

    let used = json!(["usage.reported", null, "o/demo#7", "claude", 4]);
    assert_eq!(demo.events(), [used]);

    let (ok, text) = demo.run(&["review", "pr", "O/demo#7"]);
    assert!(ok, "{text}");
    for part in [
        "decision: no\nwhy: WHY\n",
        "1. risk: T1 (feat.rs:1)\n",
        &body,
    ] {
        assert!(text.contains(part), "no {part:?} in {text}");
    }
}

#[test]
fn reviewer_codex_runs_the_same_review_on_codex_alone() {
    let demo = Demo::new();
    let events = [
        json!({"type": "thread.started", "thread_id": "t1"}),
        json!({"type": "turn.completed", "usage": {"input_tokens": 9, "cached_input_tokens": 1,
            "output_tokens": 5}}),
    ];
    let stdout: String = events.iter().map(|e| format!("{e}\n")).collect();
    let said = answer("b").to_string();
    demo.script(
        "codex",
        json!({"when": "# Review and merge", "stdout": stdout, "write": {"-o": said}}),
    );
    let (ok, out) = demo.run(&["review", "pr", "o/demo#7", "--reviewer", "codex", "--json"]);
    assert!(ok, "{out}");
    let out = &serde_json::from_str::<Value>(&out).unwrap()["data"];
    assert_eq!(
        (&out["decision"], &out["sessions"][0]["cli"]),
        (&json!("no"), &json!("codex"))
    );
    assert!(!demo.asked());
    let used = json!(["usage.reported", null, "o/demo#7", "codex", 5]);
    assert_eq!(demo.events(), [used]);
}

#[test]
fn a_session_with_no_answer_is_an_error_and_its_tokens_count() {
    let demo = Demo::new();
    demo.claude(&json!({"findings": []}));
    let (ok, err) = demo.run(&["review", "pr", "o/demo#7"]);
    assert!(!ok && err.contains("the lean session did not run"), "{err}");
    assert_eq!(demo.events().len(), 1);
}

#[test]
fn a_bad_actor_a_wrong_clone_or_an_empty_change_starts_no_session() {
    let demo = Demo::new();
    let refused = |pr: &str, why: &str| {
        let (ok, err) = demo.run(&["review", "pr", pr]);
        assert!(!ok && err.contains(why), "{err}");
    };
    let (ok, err) = demo.run(&["review", "pr", "o/demo#7", "--agent", "Codex"]);
    assert!(!ok && err.contains("agent"), "{err}");
    refused("o/other#7", "is no clone of o/other");
    let mut pull = demo.pull.clone();
    pull["headRefOid"] = json!(demo.fork);
    demo.pull(&pull);
    refused("o/demo#7", "changes nothing");
    assert!(!demo.asked());
}
