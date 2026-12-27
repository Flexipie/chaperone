mod common;

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

struct Repo {
    dir: tempfile::TempDir,
}

impl Repo {
    fn new() -> Repo {
        let r = Repo {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(r.at("bin")).unwrap();
        let at = r.dir.path().display();
        let herdr = format!(
            "[ $1 $2 = agentlist ] && exec cat {at}/agents.json\n[ -e {at}/refuse ] && exit 1\n\
             echo \"$*\" >> {at}/herdr.log"
        )
        .replace("$1 $2 =", "\"$1$2\" =");
        for (name, body) in [("gh", "echo '{\"state\": \"OPEN\"}'"), ("herdr", &herdr)] {
            let file = r.at("bin").join(name);
            common::program(&file, body);
        }
        r.git(".", &["init", "-q", "--bare", "-b", "main", "origin"]);
        r.git(".", &["clone", "-q", "origin", "main"]);
        r.git("main", &["checkout", "-q", "-B", "main"]);
        r.commit("main", "shared", "base\n");
        r.git("main", &["push", "-q", "origin", "main"]);
        r.git("main", &["remote", "set-head", "origin", "main"]);
        r.ok("o", &["migrate"]);
        for (n, file) in [("1", "shared"), ("2", "shared"), ("3", "own")] {
            let (wt, branch) = (format!("wt-{n}"), format!("b-{n}"));
            let add = ["worktree", "add", "-q", "-b", &branch, &format!("../{wt}")];
            r.git("main", &add);
            r.commit(&wt, file, &format!("lane {n}\n"));
            let (who, path) = (format!("lane-{n}"), r.at(&wt));
            r.ok(&who, &["work", "create", "--title", "t", "--repo", "o/r"]);
            let claim = ["work", "claim", n, "--branch", &branch, "--worktree"];
            r.ok(&who, &[&claim[..], &[path.to_str().unwrap()]].concat());
        }
        r.agents("idle");
        r
    }

    fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    fn agents(&self, status: &str) {
        self.agents_of(&[1, 2, 3], status);
    }

    fn agents_of(&self, lanes: &[i64], status: &str) {
        let agent = |n| json!({"name": format!("lane-{n}"), "agent_status": status});
        let agents: Vec<_> = lanes.iter().map(agent).collect();
        let list = json!({"result": {"agents": agents}});
        std::fs::write(self.at("agents.json"), list.to_string()).unwrap();
    }

    fn git(&self, dir: &str, args: &[&str]) -> String {
        common::git(&self.at(dir), args)
    }

    fn commit(&self, dir: &str, file: &str, text: &str) {
        std::fs::write(self.at(dir).join(file), text).unwrap();
        self.git(dir, &["add", "."]);
        self.git(dir, &["commit", "-qm", "c"]);
    }

    /// The base on GitHub moves to a commit no clone here has.
    fn merge(&self, text: &str) -> String {
        self.git("main", &["pull", "-q", "origin", "main"]);
        self.commit("main", "shared", text);
        let sha = self.git("main", &["rev-parse", "HEAD"]);
        self.git("main", &["push", "-q", "origin", "main"]);
        let old = ["update-ref", "refs/remotes/origin/main", "HEAD~1"];
        self.git("main", &old);
        sha
    }

    fn ok(&self, who: &str, args: &[&str]) -> Value {
        let path = format!("{}:{}", self.at("bin").display(), common::path());
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chaperone"));
        cmd.arg("--db").arg(self.at("ledger.db")).args(args);
        cmd.envs([("DAISY_AGENT", who), ("DAISY_SESSION", who)]);
        let out = cmd.env("PATH", path).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take()
    }

    fn ready(&self, lanes: &[&str]) {
        for n in lanes {
            self.ok("owner", &["work", "ready", n, "--yes"]);
        }
    }

    fn sql(&self, sql: &str) {
        let db = rusqlite::Connection::open(self.at("ledger.db")).unwrap();
        db.execute_batch(sql).unwrap();
    }

    fn sweep(&self) -> Value {
        self.ok("sweep", &["work", "sweep-merged"])["updates"].take()
    }

    fn told(&self, out: &Value) -> Vec<i64> {
        let rows = out["told"].as_array().unwrap().iter();
        rows.map(|r| r["work_id"].as_i64().unwrap()).collect()
    }

    fn recorded(&self) -> Vec<i64> {
        let db = rusqlite::Connection::open(self.at("ledger.db")).unwrap();
        let sql = "SELECT lane_id FROM events WHERE kind = 'attention.recorded'
             AND json_extract(payload_json, '$.type') = 'prompted' ORDER BY id";
        let mut stmt = db.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn prompts(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.at("herdr.log")).unwrap_or_default();
        log.lines().map(String::from).collect()
    }
}

#[test]
fn a_lane_that_no_longer_merges_is_told_once_per_base_commit() {
    let r = Repo::new();
    r.ready(&["2", "3"]);
    assert_eq!(r.sweep(), json!({"told": [], "waits": [], "errors": []}));

    r.git("wt-1", &["push", "-q", "origin", "b-1:main"]);
    let base = r.git("wt-1", &["rev-parse", "HEAD"]);
    let out = r.sweep();
    let row = json!({"work_id": 2, "base": base, "files": ["shared"]});
    assert_eq!(out, json!({"told": [row], "waits": [], "errors": []}));
    let prompts = r.prompts();
    let said = prompts[0].strip_prefix("agent prompt lane-2 Chaperone (update): ");
    let said = said.unwrap();
    assert!(said.contains(&base) && said.contains("Conflicts: shared."));
    assert!(said.contains(&format!("`git merge {base}`, never a rebase")));
    assert_eq!(r.told(&r.sweep()), [0i64; 0]);
    assert_eq!(r.prompts().len(), 1);
    assert_eq!(r.recorded(), [2]);

    let again = r.merge("moved\n");
    let out = r.sweep();
    assert_eq!(r.told(&out), [2]);
    assert_eq!(out["told"][0]["base"], again);

    let ours = ["merge", "-q", "--no-edit", "-X", "ours", "origin/main"];
    r.git("wt-2", &ours);
    r.git("main", &["commit", "-q", "--allow-empty", "-m", "other"]);
    r.git("main", &["push", "-q", "origin", "HEAD:main"]);
    let out = r.sweep();
    assert_eq!(out, json!({"told": [], "waits": [], "errors": []}));
}

#[test]
fn a_lane_that_cannot_be_told_now_is_told_by_a_later_sweep() {
    let r = Repo::new();
    r.ready(&["2", "3"]);
    r.git("wt-1", &["push", "-q", "origin", "b-1:main"]);
    let waits = |why: &str| {
        let out = r.sweep();
        assert_eq!(out["waits"], json!([{"work_id": 2, "why": why}]), "{out}");
        assert!(r.prompts().is_empty());
    };
    r.agents("working");
    waits("agent lane-2 is busy");
    r.agents("idle");
    let lock = std::fs::File::create(r.at("ledger.db.lane-2.lock")).unwrap();
    lock.lock().unwrap();
    waits("a check of it runs");
    drop(lock);
    std::fs::write(r.at("refuse"), "").unwrap();
    let out = r.sweep();
    assert_eq!(
        (&out["told"], &out["errors"][0]["work_id"]),
        (&json!([]), &json!(2))
    );
    assert_eq!(r.recorded(), [0i64; 0]);
    std::fs::remove_file(r.at("refuse")).unwrap();
    assert_eq!(r.told(&r.sweep()), [2]);
}

#[test]
fn a_base_that_cannot_be_fetched_is_an_error_of_each_lane() {
    let r = Repo::new();
    r.ready(&["1", "2", "3"]);
    std::fs::rename(r.at("origin"), r.at("gone")).unwrap();
    let out = r.sweep();
    let failed = out["errors"].as_array().unwrap();
    assert_eq!((failed.len(), &out["told"]), (3, &json!([])), "{out}");
    let why = failed[0]["error"].as_str().unwrap();
    assert!(why.starts_with("git fetch: "), "{why}");
}

const NONE: [i64; 0] = [];

#[test]
fn only_the_ready_lane_that_waited_longest_is_told() {
    let r = Repo::new();
    r.merge("moved\n");
    assert_eq!(r.told(&r.sweep()), NONE, "both still build");
    r.ready(&["2", "1"]);
    assert_eq!(r.told(&r.sweep()), [2]);

    r.ok("owner", &["work", "ready", "2", "--no"]);
    assert_eq!(r.told(&r.sweep()), NONE, "it merges the base");
    let ours = ["merge", "-q", "--no-edit", "-X", "ours", "origin/main"];
    r.git("wt-2", &ours);
    assert_eq!(r.told(&r.sweep()), NONE, "it verifies");
    r.ready(&["2"]);
    assert_eq!(r.told(&r.sweep()), NONE, "it is still the next");

    r.ok("lane-2", &["work", "cancel", "2"]);
    assert_eq!(r.told(&r.sweep()), [1], "the base did not move");
}

#[test]
fn a_lane_nobody_can_merge_now_is_passed_over() {
    let next = |hold: &dyn Fn(&Repo)| {
        let r = Repo::new();
        r.merge("moved\n");
        r.ready(&["2", "1"]);
        hold(&r);
        let out = r.sweep();
        assert_eq!(r.told(&out), [1], "{out}");
        r
    };
    let asked = "attention record --work 2 --type asked --by orchestrator --note q? --reason \
                 question.scope";
    let asked: Vec<_> = asked.split_whitespace().collect();
    next(&|r| drop(r.ok("lane-2", &asked)));
    next(&|r| r.agents_of(&[1, 3], "idle"));
    next(&|r| {
        let blocked = json!({"name": "lane-2", "agent_status": "blocked"});
        let idle = json!({"name": "lane-1", "agent_status": "idle"});
        let list = json!({"result": {"agents": [blocked, idle]}});
        std::fs::write(r.at("agents.json"), list.to_string()).unwrap();
    });
    next(&|r| {
        assert_eq!(r.told(&r.sweep()), [2]);
        r.ok("owner", &["work", "ready", "2", "--no"]);
        let ours = ["merge", "-q", "--no-edit", "-X", "ours", "origin/main"];
        r.git("wt-2", &ours);
        assert_eq!(r.told(&r.sweep()), NONE);
        r.agents_of(&[1, 3], "idle");
    });
    next(&|r| {
        let handed = r.git("wt-2", &["rev-parse", "HEAD"]);
        r.sql(&format!(
            "INSERT INTO events (lane_id, kind, payload_json, at) VALUES (2, 'lane.handed_off',
             '{{\"handoff\": {{\"ready\": true, \"commit\": \"{handed}\"}}}}', '')"
        ));
        assert_eq!(r.told(&r.sweep()), [2]);
        let ours = ["merge", "-q", "--no-edit", "-X", "ours", "origin/main"];
        r.git("wt-2", &ours);
        r.agents_of(&[1, 3], "idle");
    });
    next(&|r| std::fs::rename(r.at("wt-2"), r.at("gone")).unwrap());
    next(&|r| {
        assert_eq!(r.told(&r.sweep()), [2]);
        assert_eq!(r.told(&r.sweep()), NONE);
        let ago = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-31 minutes')";
        r.sql(&format!(
            "UPDATE events SET at = {ago} WHERE lane_id = 2;
             UPDATE lanes SET created_at = {ago}, last_heartbeat_at = {ago} WHERE id = 2"
        ));
    });
}

#[test]
fn an_order_goes_before_the_longest_wait() {
    let r = Repo::new();
    r.merge("moved\n");
    r.ready(&["2"]);
    r.sql(
        "INSERT INTO events (lane_id, kind, idempotency_key, payload_json, at)
         VALUES (1, 'orchestrator.decided', 'decided:ready:1:x', '{\"merge_before\": [2]}', '')",
    );
    assert_eq!(r.told(&r.sweep()), NONE, "the first still builds");
    r.ready(&["1"]);
    assert_eq!(r.told(&r.sweep()), [1]);
    r.agents_of(&[2, 3], "idle");
    assert_eq!(r.told(&r.sweep()), [2], "the first has no agent");
}
