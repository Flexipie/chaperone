mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

struct Merged {
    dir: tempfile::TempDir,
}

impl Merged {
    fn new() -> Merged {
        let m = Merged {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(m.at("bin")).unwrap();
        let at = m.dir.path().display();
        for (name, body) in [
            ("gh", format!("cat {at}/pr-$3.json")),
            (
                "herdr",
                format!("[ $2 = list ] && exec cat {at}/$1.json\necho \"$*\" >> {at}/herdr.log"),
            ),
        ] {
            let file = m.at("bin").join(name);
            std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(file, PermissionsExt::from_mode(0o755)).unwrap();
        }
        std::fs::create_dir(m.at("repo")).unwrap();
        m.git("repo", &["init", "-q", "-b", "main"]);
        std::fs::write(m.at("repo/.gitignore"), "/target\n").unwrap();
        m.commit("repo", "base");
        m.git("repo", &["update-ref", "refs/remotes/origin/main", "main"]);
        m.git("repo", &["worktree", "add", "-q", "-b", "b-1", "../wt"]);
        m.commit("wt", "work");
        m.ok("o", &["migrate"]);
        m.lane(1, "wt", "b-1");
        m.herdr(false, "idle");
        m
    }

    fn lane(&self, n: i64, wt: &str, branch: &str) {
        let (id, path) = (n.to_string(), self.at(wt));
        let path = path.to_str().unwrap();
        self.ok("lane", &["work", "create", "--title", "t", "--repo", "o/r"]);
        let claim = ["work", "claim", &id, "--worktree", path, "--branch", branch];
        self.ok("lane", &claim);
        let at = self.ok("lane", &["work", "get", &id])["updated_at"].clone();
        let pr = format!("o/r#{n}");
        let update = ["work", "update", &id, "--pr", &pr, "--expected-updated-at"];
        self.ok("lane", &[&update[..], &[at.as_str().unwrap()]].concat());
        common::let_go(&self.at("ledger.db"), "lane", &id);
        let view = json!({"state": "MERGED", "headRefName": branch, "isCrossRepository": false,
            "headRefOid": self.git(wt, &["rev-parse", "HEAD"]),
            "mergeCommit": {"oid": "e".repeat(40)}, "mergedAt": "2026-12-08T10:00:00Z"});
        std::fs::write(self.at(&format!("pr-{n}.json")), view.to_string()).unwrap();
    }

    fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    fn herdr(&self, focused: bool, status: &str) {
        let wt = self.at("wt");
        let spaces = json!({"result": {"workspaces": [
            {"workspace_id": "w0", "focused": !focused, "worktree": {"checkout_path": self.at("repo")}},
            {"workspace_id": "w1", "focused": focused, "worktree": {"checkout_path": wt}}]}});
        std::fs::write(self.at("workspace.json"), spaces.to_string()).unwrap();
        let agents = json!({"result": {"agents": [
            {"name": "other", "workspace_id": "w0", "agent_status": "working"},
            {"name": "x", "workspace_id": "w1", "agent_status": status}]}});
        std::fs::write(self.at("agent.json"), agents.to_string()).unwrap();
        self.panes("w1");
    }

    fn panes(&self, workspace: &str) {
        let panes = json!({"result": {"panes": [{"workspace_id": "w0", "cwd": self.at("repo")},
            {"workspace_id": workspace, "cwd": self.at("repo"), "foreground_cwd": self.at("wt")}]}});
        std::fs::write(self.at("pane.json"), panes.to_string()).unwrap();
    }

    fn git(&self, dir: &str, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        cmd.env("PATH", common::path()).arg("-C").arg(self.at(dir));
        cmd.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
        let out = cmd.args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn commit(&self, dir: &str, name: &str) {
        std::fs::write(self.at(dir).join(name), name).unwrap();
        self.git(dir, &["add", "."]);
        self.git(dir, &["commit", "-qm", name]);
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

    fn sweep(&self) -> Value {
        self.ok("sweep", &["work", "sweep-merged"])["cleanup"].take()
    }

    fn inbox(&self) -> Vec<String> {
        let rows = self.ok("owner", &["inbox", "--json"])["items"].take();
        let row = |r: &Value| {
            assert_eq!(r["state"], "not cleaned up", "{r}");
            r["why"].as_str().unwrap().to_string()
        };
        rows.as_array().unwrap().iter().map(row).collect()
    }

    fn untouched(&self) -> bool {
        !self.at("herdr.log").exists()
            && self.at("wt/work").exists()
            && !self.git("repo", &["branch", "--list", "b-1"]).is_empty()
    }

    fn stays(&self, why: &str) {
        for _ in 0..2 {
            let out = self.sweep();
            assert!(self.untouched(), "{out}");
            let inbox = self.inbox();
            assert!(inbox.len() == 1 && inbox[0].contains(why), "{inbox:?}");
        }
    }

    fn waits(&self, why: &str) {
        let out = self.sweep();
        assert_eq!(out["waits"][0]["why"], why, "{out}");
        assert!(self.untouched());
        assert_eq!(self.inbox(), [""; 0]);
    }

    fn removed(&self) {
        let out = self.sweep();
        assert_eq!(out["removed"][0]["work_id"], 1, "{out}");
        assert!(!self.at("wt").exists());
        assert_eq!(self.git("repo", &["branch", "--list", "b-1"]), "");
        let closed = std::fs::read_to_string(self.at("herdr.log")).unwrap();
        assert_eq!(closed, "workspace close w1\n");
        assert!(self.at("repo/base").exists());
        assert_eq!(self.inbox(), [""; 0]);
    }
}

#[test]
fn a_clean_merged_lane_is_removed_with_its_build_output_and_smoke_script() {
    let m = Merged::new();
    std::fs::create_dir(m.at("wt/target")).unwrap();
    std::fs::write(m.at("wt/target/out"), "built").unwrap();
    std::fs::write(m.at("wt/smoke-1.sh"), "true").unwrap();
    m.removed();
}

#[test]
fn a_branch_already_deleted_is_no_obstacle() {
    let m = Merged::new();
    m.git("wt", &["checkout", "-q", "--detach"]);
    m.git("wt", &["branch", "-D", "b-1"]);
    m.removed();
}

#[test]
fn uncommitted_work_is_kept_until_it_is_gone() {
    let m = Merged::new();
    std::fs::write(m.at("wt/notes"), "mine").unwrap();
    std::fs::write(m.at("wt/work"), "edited").unwrap();
    m.stays("uncommitted changes: work and 1 more");
    std::fs::remove_file(m.at("wt/notes")).unwrap();
    m.git("wt", &["checkout", "-q", "work"]);
    m.removed();
}

#[test]
fn a_commit_after_the_merge_is_kept() {
    let m = Merged::new();
    m.commit("wt", "later");
    m.stays("the PR merged from");

    m.git("wt", &["checkout", "-q", "--detach", "HEAD~1"]);
    m.stays("its branch b-1 is at");
}

#[test]
fn a_locked_worktree_is_kept() {
    let m = Merged::new();
    m.git("repo", &["worktree", "lock", "../wt"]);
    m.stays("locked");
}

#[test]
fn it_waits_for_the_owner_and_the_agent_to_leave() {
    let m = Merged::new();
    m.herdr(true, "idle");
    m.waits("its workspace is focused");
    m.herdr(false, "working");
    m.waits("its agent is working");
    m.herdr(false, "blocked");
    m.stays("is blocked");
    m.herdr(false, "done");
    m.removed();
}

#[test]
fn nothing_is_removed_while_herdr_cannot_be_read() {
    let m = Merged::new();
    std::fs::remove_file(m.at("workspace.json")).unwrap();
    m.stays("herdr workspace list");
    m.herdr(false, "idle");
    std::fs::write(m.at("agent.json"), "{}").unwrap();
    m.stays("herdr agent list");
    m.herdr(false, "idle");
    std::fs::remove_file(m.at("pane.json")).unwrap();
    m.stays("herdr pane list");
}

#[test]
fn a_terminal_of_a_workspace_herdr_does_not_tie_to_it_keeps_it() {
    let m = Merged::new();
    m.panes("w0");
    m.stays("a terminal of another workspace, w0, is in it");
    m.panes("w1");
    m.removed();
}

#[test]
fn every_merged_lane_of_a_shared_worktree_goes_whichever_was_worked_last() {
    let m = Merged::new();
    m.git("wt", &["checkout", "-qb", "b-2"]);
    m.commit("wt", "second");
    m.lane(2, "wt", "b-2");
    let head = m.git("wt", &["rev-parse", "HEAD"]);
    m.git("wt", &["checkout", "-q", "b-1"]);
    m.git("repo", &["branch", "-f", "b-2", "main"]);
    m.stays("its branch b-2 is at");
    m.git("repo", &["branch", "-f", "b-2", &head]);
    let out = m.sweep();
    assert_eq!(out["removed"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(m.git("repo", &["branch", "--list", "b-*"]), "");
}

#[test]
fn the_base_branch_switches_it_off() {
    let m = Merged::new();
    std::fs::create_dir(m.at("repo/.chaperone")).unwrap();
    let profile = |text: &str| {
        std::fs::write(m.at("repo/.chaperone/profile.toml"), text).unwrap();
        m.git("repo", &["add", "."]);
        m.git("repo", &["commit", "-qm", "profile"]);
        m.git("repo", &["update-ref", "refs/remotes/origin/main", "main"]);
    };
    profile("[lanes]\ncleanup = false\n");
    m.waits("the repo's profile switches it off");
    profile("[lanes]\ncleanup = \"no\"\n");
    m.stays("[lanes] cleanup must be true or false");
    profile("[lanes]\nenabled = true\n");
    m.removed();
}

#[test]
fn a_worktree_another_open_lane_names_is_that_lanes() {
    let m = Merged::new();
    m.lane(2, "wt", "b-2");
    let view = json!({"state": "OPEN"}).to_string();
    std::fs::write(m.at("pr-2.json"), view).unwrap();
    let out = m.sweep();
    assert_eq!(out, json!({"removed": [], "waits": [], "kept": []}));
    assert!(m.untouched());
    assert_eq!(m.ok("o", &["work", "get", "1"])["status"], "done");
}

#[test]
fn a_worktree_removed_by_hand_leaves_the_inbox() {
    let m = Merged::new();
    std::fs::write(m.at("wt/notes"), "mine").unwrap();
    m.stays("uncommitted changes: notes");
    m.git("repo", &["worktree", "remove", "--force", "../wt"]);
    assert_eq!(m.inbox(), [""; 0]);
    let out = m.sweep();
    assert_eq!(out, json!({"removed": [], "waits": [], "kept": []}));
}

#[test]
fn the_main_checkout_is_never_removed() {
    let m = Merged::new();
    m.git("repo", &["worktree", "remove", "../wt"]);
    m.lane(2, "repo", "main");
    let out = m.sweep();
    assert_eq!(out["waits"][0]["why"], "it is the repo's main checkout");
    assert!(m.at("repo/base").exists());
    assert_eq!(m.inbox(), [""; 0]);
}
