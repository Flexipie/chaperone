mod common;

use std::path::PathBuf;
use std::process::Command;

use chaperone_core::ledger::lock_lane;
use serde_json::{Value, json};

struct Merged {
    dir: tempfile::TempDir,
}

impl Merged {
    fn new() -> Merged {
        let m = Merged::no_lane();
        m.lane(1, "wt", "b-1");
        m
    }

    fn no_lane() -> Merged {
        let m = Merged {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(m.at("bin")).unwrap();
        let at = m.dir.path().display();
        for (name, body) in [
            ("gh", common::gh_views(&m.at("pr"))),
            (
                "herdr",
                format!(
                    "[ $1 = workspace ] && [ -e {at}/meanwhile ] && sh {at}/meanwhile >&2\n\
                     [ $2 = list ] && exec cat {at}/$1.json\n\
                     [ $2 = process-info ] && exec cat {at}/$4.json\n\
                     echo \"$*\" >> {at}/herdr.log"
                ),
            ),
        ] {
            let file = m.at("bin").join(name);
            common::program(&file, body);
        }
        std::fs::create_dir(m.at("repo")).unwrap();
        m.git("repo", &["init", "-q", "-b", "main"]);
        std::fs::write(m.at("repo/.gitignore"), "/target\n").unwrap();
        m.commit("repo", "base");
        m.git("repo", &["update-ref", "refs/remotes/origin/main", "main"]);
        m.git("repo", &["worktree", "add", "-q", "-b", "b-1", "../wt"]);
        m.commit("wt", "work");
        m.ok("o", &["migrate"]);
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

    fn without_pr(status: &str) -> Merged {
        let m = Merged::no_lane();
        m.git(".", &["init", "-q", "--bare", "origin"]);
        m.git("repo", &["remote", "add", "origin", "../origin"]);
        m.claim("b-1");
        m.sql(&format!("UPDATE lanes SET status = '{status}'"));
        m
    }

    fn of_each_kind() -> [Merged; 2] {
        let without_pr = Merged::without_pr("cancelled");
        without_pr.git("repo", &["update-ref", "refs/remotes/origin/main", "b-1"]);
        [Merged::new(), without_pr]
    }

    fn claim(&self, branch: &str) {
        self.ok("x", &["work", "create", "--title", "t", "--repo", "o/r"]);
        let wt = self.at("wt");
        let claim = ["work", "claim", "1", "--worktree", wt.to_str().unwrap()];
        self.ok("x", &[&claim[..], &["--branch", branch]].concat());
    }

    fn waiting(secs: i64) -> Merged {
        let m = Merged::no_lane();
        m.claim("b-1");
        m.sql("UPDATE lanes SET next_action = 'needs you: look'");
        m.idle(secs);
        std::fs::create_dir_all(m.at("wt/target/debug")).unwrap();
        let tag = "Signature: 8a477f597d28d172789f06886806bc55\n# by cargo";
        std::fs::write(m.at("wt/target/CACHEDIR.TAG"), tag).unwrap();
        std::fs::create_dir_all(m.at("targets/lane-1/debug")).unwrap();
        m
    }

    fn idle(&self, secs: i64) {
        let at = format!("strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-{secs} seconds')");
        self.sql(&format!("UPDATE events SET at = {at}"));
        self.sql(&format!(
            "UPDATE lanes SET created_at = {at}, updated_at = {at}, last_heartbeat_at = {at}"
        ));
    }

    fn sql(&self, sql: &str) {
        let db = rusqlite::Connection::open(self.at("ledger.db")).unwrap();
        db.execute_batch(sql).unwrap();
    }

    fn builds(&self) -> Value {
        self.ok("sweep", &["work", "sweep-merged"])["builds"].take()
    }

    fn has_builds(&self) -> [bool; 2] {
        ["wt/target/debug", "targets/lane-1/debug"].map(|p| self.at(p).exists())
    }

    fn keeps_builds(&self, why: &str) {
        let out = self.builds();
        assert_eq!(self.has_builds(), [true; 2], "{out}");
        let said = out["kept"][0]["why"].as_str().unwrap_or_default();
        assert!(said.contains(why), "{out}");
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
            {"workspace_id": workspace, "pane_id": "p1", "cwd": self.at("repo"),
                "foreground_cwd": self.at("wt")}]}});
        std::fs::write(self.at("pane.json"), panes.to_string()).unwrap();
        self.shell(json!(u32::MAX));
    }

    fn shell(&self, pid: Value) {
        let info = json!({"result": {"process_info": {"shell_pid": pid}}});
        std::fs::write(self.at("p1.json"), info.to_string()).unwrap();
    }

    fn git(&self, dir: &str, args: &[&str]) -> String {
        common::git(&self.at(dir), args)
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
    m.stays("its workspace is focused");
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

#[test]
fn a_focused_workspace_holds_a_lane_for_an_hour_after_its_end() {
    let m = Merged::new();
    m.herdr(true, "idle");
    m.idle(59 * 60);
    m.stays("its workspace is focused");
    m.idle(60 * 60);
    m.removed();
}

#[test]
fn a_lane_that_ended_without_a_pr_is_removed_once_the_base_has_its_commit() {
    for status in ["done", "cancelled"] {
        let m = Merged::without_pr(status);
        m.stays("it is at");
        m.git("repo", &["update-ref", "refs/remotes/origin/main", "b-1"]);
        std::fs::write(m.at("wt/notes"), "mine").unwrap();
        m.stays("uncommitted changes: notes");
        std::fs::rename(m.at("wt/notes"), m.at("wt/smoke-1.sh")).unwrap();
        m.stays("uncommitted changes: smoke-1.sh");
        std::fs::remove_file(m.at("wt/smoke-1.sh")).unwrap();
        m.removed();
    }
}

#[test]
fn a_commit_no_branch_or_base_has_keeps_a_lane_without_a_pr() {
    let m = Merged::without_pr("cancelled");
    m.git("repo", &["update-ref", "refs/remotes/origin/main", "b-1"]);
    m.commit("wt", "later");
    m.git("wt", &["checkout", "-q", "--detach", "HEAD~1"]);
    m.stays("its branch b-1 is at");
    m.git("repo", &["update-ref", "refs/remotes/origin/main", "b-1"]);
    m.git("wt", &["checkout", "-q", "b-1"]);
    m.git("wt", &["checkout", "-q", "--detach"]);
    m.commit("wt", "detached");
    m.stays("neither on the base nor pushed");
}

#[test]
fn a_pushed_commit_counts_only_while_its_branch_is_at_origin() {
    let m = Merged::without_pr("cancelled");
    m.git("wt", &["push", "-q", "origin", "b-1"]);
    m.git("origin", &["branch", "-D", "b-1"]);
    assert!(
        !m.git("repo", &["branch", "-r", "--list", "origin/b-1"])
            .is_empty()
    );
    m.stays("neither on the base nor pushed");
    std::fs::rename(m.at("origin"), m.at("gone")).unwrap();
    m.stays("git ls-remote");
    std::fs::rename(m.at("gone"), m.at("origin")).unwrap();
    m.git("wt", &["push", "-q", "origin", "b-1"]);
    m.removed();
}

#[test]
fn the_local_base_branch_outlives_a_lane_that_was_on_it() {
    let m = Merged::no_lane();
    m.git("repo", &["checkout", "-q", "--detach"]);
    m.git("wt", &["checkout", "-q", "main"]);
    m.claim("main");
    m.sql("UPDATE lanes SET status = 'done'");
    let out = m.sweep();
    assert_eq!(out["removed"][0]["work_id"], 1, "{out}");
    assert!(!m.git("repo", &["branch", "--list", "main"]).is_empty());
}

#[test]
fn a_worktree_a_lane_starts_in_while_it_is_checked_stays() {
    let reopen = "at=$(c work get 1 | sed -n 's/.*\"updated_at\": \"\\(.*\\)\".*/\\1/p')\n\
                  c work update 1 --status queued --expected-updated-at $at";
    let claim = "c work create --title t --repo o/r\nc work claim 2 --worktree $wt --branch b-2";
    for start in [reopen, claim] {
        for m in Merged::of_each_kind() {
            m.herdr(true, "idle");
            m.stays("its workspace is focused");
            m.herdr(false, "idle");
            let (exe, db, wt) = (
                env!("CARGO_BIN_EXE_chaperone"),
                m.at("ledger.db"),
                m.at("wt"),
            );
            let script = format!(
                "set -e\nexport DAISY_AGENT=x DAISY_SESSION=x\nrm {}\nwt={}\n\
                 c() {{ '{exe}' --db {} \"$@\"; }}\n{start}",
                m.at("meanwhile").display(),
                wt.display(),
                db.display()
            );
            std::fs::write(m.at("meanwhile"), script).unwrap();
            let out = m.sweep();
            let why = "its lanes changed while it was checked";
            assert_eq!(out["waits"][0]["why"], why, "{out}");
            assert!(m.untouched());
        }
    }
}

#[test]
fn a_worktree_with_another_one_in_an_ignored_folder_stays() {
    for m in Merged::of_each_kind() {
        let inner = ["worktree", "add", "-q", "--detach", "target/inner"];
        m.git("wt", &inner);
        m.stays("another worktree is in it: ");
        assert!(m.inbox()[0].contains("wt/target/inner ("));
        std::fs::remove_dir_all(m.at("wt/target/inner")).unwrap();
        m.removed();
    }
}

#[test]
fn a_file_hidden_from_git_status_stays_unless_a_sparse_checkout_left_it_out() {
    for m in Merged::of_each_kind() {
        m.git("wt", &["update-index", "--assume-unchanged", "base"]);
        m.git("wt", &["update-index", "--skip-worktree", "work"]);
        std::fs::write(m.at("wt/work"), "edited").unwrap();
        m.stays("hidden from git status (skip-worktree or assume-unchanged): base and 1 more");
        m.git("wt", &["update-index", "--no-assume-unchanged", "base"]);
        m.stays("assume-unchanged): work");
        std::fs::remove_file(m.at("wt/work")).unwrap();
        m.removed();
    }
}

#[test]
fn a_process_in_the_worktree_or_under_its_workspaces_shell_is_waited_for() {
    for m in Merged::of_each_kind() {
        for (dir, in_pane) in [("wt", false), ("repo", true)] {
            let mut job = Command::new("sleep");
            let mut job = job.arg("60").current_dir(m.at(dir)).spawn().unwrap();
            if in_pane {
                m.shell(json!(job.id()));
            }
            m.waits("a process runs in its worktree or workspace: sleep 60");
            job.kill().unwrap();
            job.wait().unwrap();
        }
        m.shell(Value::Null);
        m.stays("no shell_pid for p1");
        std::fs::remove_file(m.at("p1.json")).unwrap();
        m.stays("herdr pane process-info");
        m.panes("w1");
        m.removed();
    }
}

#[test]
fn a_lane_gives_back_its_builds_after_30_minutes_of_waiting() {
    let m = Merged::waiting(29 * 60 + 30);
    assert_eq!(m.builds(), json!({"removed": [], "kept": []}));
    assert_eq!(m.has_builds(), [true; 2]);
    m.idle(30 * 60);
    let out = m.builds();
    assert_eq!(out["removed"].as_array().unwrap().len(), 2, "{out}");
    assert!(!m.at("wt/target").exists());
    assert_eq!(std::fs::read_dir(m.at("targets")).unwrap().count(), 0);
    assert_eq!(m.git("wt", &["status", "--porcelain"]), "");
    assert!(m.at("wt/work").exists());
}

#[test]
fn a_lane_waits_for_an_answer_only_until_it_has_one() {
    let m = Merged::waiting(0);
    m.sql("UPDATE lanes SET next_action = 'step 4'");
    let ask = |question: &str| {
        let ask = ["ask", "--work", "1", "--to", "orchestrator", question];
        let why = [
            "--reason",
            "question.scope",
            "--recommend",
            "a",
            "--checked=c",
        ];
        m.ok("x", &[&ask[..], &why, &["--blocks", "all"]].concat())
    };
    let id = ask("a or b?")["event_id"].to_string();
    m.ok("orchestrator", &["answer", &id, "a", "--changes-nothing"]);
    m.idle(60 * 60);
    m.builds();
    assert_eq!(m.has_builds(), [true; 2]);

    ask("c or d?");
    m.idle(60 * 60);
    m.builds();
    assert_eq!(m.has_builds(), [false; 2]);
}

#[test]
fn a_check_an_agent_or_a_process_at_work_keeps_the_builds() {
    let m = Merged::waiting(60 * 60);
    let check = lock_lane(&m.at("ledger.db"), 1).unwrap().unwrap();
    m.keeps_builds("lane 1 has a check run in progress");
    drop(check);
    m.herdr(false, "working");
    m.keeps_builds("its agent is working");
    std::fs::write(m.at("agent.json"), "{}").unwrap();
    m.keeps_builds("herdr agent list");
    m.herdr(false, "idle");
    let mut build = Command::new("sleep");
    let mut build = build.arg("60").current_dir(m.at("wt")).spawn().unwrap();
    m.keeps_builds("a process runs in its worktree: sleep 60");
    build.kill().unwrap();
    build.wait().unwrap();
    m.builds();
    assert_eq!(m.has_builds(), [false; 2]);
}

#[test]
fn a_target_that_is_not_only_cargos_output_stays() {
    let m = Merged::waiting(60 * 60);
    std::fs::rename(m.at("wt/target"), m.at("outside")).unwrap();
    std::os::unix::fs::symlink(m.at("outside"), m.at("wt/target")).unwrap();
    m.builds();
    assert_eq!(m.has_builds(), [true, false]);
    std::fs::remove_file(m.at("wt/target")).unwrap();
    std::fs::rename(m.at("outside"), m.at("wt/target")).unwrap();

    m.git("wt", &["add", "-f", "target/CACHEDIR.TAG"]);
    m.git("wt", &["commit", "-qm", "tracked"]);
    m.builds();
    assert!(m.has_builds()[0]);
    m.git("wt", &["reset", "-q", "HEAD~1"]);

    let tag = m.at("wt/target/CACHEDIR.TAG");
    std::fs::rename(&tag, m.at("tag")).unwrap();
    m.builds();
    assert!(m.has_builds()[0]);
    std::fs::rename(m.at("tag"), tag).unwrap();
    m.builds();
    assert!(!m.has_builds()[0]);
}

#[test]
fn a_build_folder_a_stopped_sweep_left_is_removed() {
    let m = Merged::no_lane();
    std::fs::create_dir_all(m.at("targets/gone-7-1-0/debug")).unwrap();
    std::fs::create_dir_all(m.at("targets/other")).unwrap();
    m.builds();
    assert!(!m.at("targets/gone-7-1-0").exists());
    assert!(m.at("targets/other").exists());
}
