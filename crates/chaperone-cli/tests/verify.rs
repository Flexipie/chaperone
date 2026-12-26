//! `verify` through the binary on a v21 lane, with `chaperone-fake` as
//! `claude` and `codex`. The fake is the workspace's binary beside this
//! one, so these tests need the workspace built (`cargo nextest run
//! --workspace` builds it).

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chaperone_core::ledger::{Evidence, lock_lane};
use chaperone_core::review;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

/// A git call in `wt`, after writing `files` there.
fn git(wt: &Path, args: &[&str], files: &[(&str, &[u8])]) -> String {
    for (path, bytes) in files {
        std::fs::create_dir_all(wt.join(path).parent().unwrap()).unwrap();
        std::fs::write(wt.join(path), bytes).unwrap();
    }
    let mut cmd = Command::new("git");
    cmd.env("PATH", common::path());
    cmd.arg("-C").arg(wt);
    let out = cmd.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
    let out = out.args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

const EXPLAIN: &str = "# The change in plain words";

/// Lane 1 on v21 in a ledger, its worktree, and the fake's directory.
struct Lane {
    dir: tempfile::TempDir,
    db: PathBuf,
    wt: PathBuf,
}

impl Lane {
    /// `chaperone <args>` as session `who` with the fake first on `PATH`:
    /// the exit code, and `data` on success or `error` on a refusal.
    fn run(&self, who: &str, args: &[&str]) -> (i32, Value) {
        self.run_env(who, args, &[])
    }

    /// [`Lane::run`] with `env` set too.
    fn run_env(&self, who: &str, args: &[&str], env: &[(&str, &str)]) -> (i32, Value) {
        let path = common::path();
        let fake = self.dir.path().join("bin");
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&self.db)
            .args(args)
            .args(["--agent", who, "--session", who])
            .env_remove("CHAPERONE_PROFILE")
            .envs(env.iter().copied())
            .env("PATH", format!("{}:{path}", fake.display()))
            .env("CHAPERONE_SLOT_DIR", self.dir.path().join("slots"))
            .env_remove("CHAPERONE_SLOT")
            // A caller's diff options, which no harness diff may take.
            .env("GIT_DIFF_OPTS", "--unified=0")
            .output()
            .unwrap();
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        (
            out.status.code().unwrap(),
            v[if ok { "data" } else { "error" }].clone(),
        )
    }

    fn verify(&self) -> Value {
        let (code, out) = self.run("lane", &["verify", "--work", "1"]);
        assert_eq!(code, 0, "{out}");
        out
    }

    /// `finding list --work 1`'s items.
    fn findings(&self) -> Vec<Value> {
        let mut list = Command::new(BIN);
        let list = list.arg("--db").arg(&self.db);
        let out = list.args(["finding", "list", "--work", "1"]).output();
        let out: Value = serde_json::from_slice(&out.unwrap().stdout).unwrap();
        out["data"]["items"].as_array().unwrap().clone()
    }

    /// Session `who` makes `verb` (`accept`, `dispute`, `waive`) on the
    /// plan check's one finding, reason `r`.
    fn answer(&self, who: &str, verb: &str) {
        let plan = &self.findings()[0];
        let (event, key) = (&plan["check_event_id"], plan["finding_key"].as_str());
        let mut args = format!("finding {verb} {event} {} --reason r", key.unwrap());
        if verb == "waive" {
            args += " --kind disproved --ref t.rs:1";
        }
        let args: Vec<_> = args.split(' ').collect();
        assert_eq!(self.run(who, &args).0, 0);
    }

    /// `check run plan` on `text`: the result.
    fn plan(&self, text: &str) -> Value {
        let plan = self.dir.path().join("plan.md");
        std::fs::write(&plan, text).unwrap();
        let args = ["check", "run", "plan", "--work", "1", "--file"];
        let (code, out) = self.run("lane", &[&args[..], &[plan.to_str().unwrap()]].concat());
        assert_eq!(code, 0, "{out}");
        out
    }

    /// The lane's one code commit.
    fn commit(&self) {
        git(
            &self.wt,
            &["commit", "-qam", "feat"],
            &[("lib.rs", b"a\nb\n")],
        );
    }

    fn head(&self) -> String {
        git(&self.wt, &["rev-parse", "HEAD"], &[])
    }

    /// The lane's smoke claim on its commit, its command run.
    fn smoke(&self) {
        self.claim("echo it ran\n");
    }

    /// The lane's smoke claim on its commit, running `script`.
    fn claim(&self, script: &str) {
        std::fs::write(self.wt.join("smoke.sh"), script).unwrap();
        let claim = format!(
            "check record --work 1 --check smoke --head {} --outcome ran --run smoke.sh",
            self.head()
        );
        let claim: Vec<_> = claim.split(' ').collect();
        assert_eq!(self.run("lane", &claim).0, 0);
    }

    /// A ready handoff of the lane's commit.
    fn handoff(&self) -> (i32, Value) {
        let file = self.dir.path().join("handoff.json");
        let json =
            json!({"summary": "s", "status": "review", "ready": true, "commit": self.head()});
        std::fs::write(&file, json.to_string()).unwrap();
        self.run("lane", &["work", "handoff", "1", file.to_str().unwrap()])
    }

    /// Excludes the detached explain session a ready handoff starts, which runs on its own.
    fn sessions(&self) -> usize {
        let log =
            |cli: &str| std::fs::read_to_string(self.dir.path().join(format!("bin/{cli}.log")));
        ["claude", "codex"]
            .map(|cli| {
                let log = log(cli).unwrap_or_default();
                log.lines().filter(|l| !l.contains(EXPLAIN)).count()
            })
            .iter()
            .sum()
    }

    /// The prompts of the Claude sessions the fake started that hold
    /// `header`, oldest first.
    fn prompts(&self, header: &str) -> Vec<String> {
        let log = std::fs::read_to_string(self.dir.path().join("bin/claude.log"));
        let calls = log.unwrap_or_default();
        let calls = calls
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap());
        let prompts = calls.map(|c| c["prompt"].as_str().unwrap_or_default().to_string());
        prompts.filter(|p| p.contains(header)).collect()
    }

    /// The lane's newest handoff as `work handoffs` prints it.
    fn last_handoff(&self) -> Value {
        let mut list = Command::new(BIN);
        let list = list.arg("--db").arg(&self.db);
        let out = list.args(["work", "handoffs", "1"]).output();
        let out: Value = serde_json::from_slice(&out.unwrap().stdout).unwrap();
        out["data"]["items"].as_array().unwrap().last().unwrap()["handoff"].clone()
    }

    /// The ledger's events that match `filter`.
    fn events(&self, filter: &str) -> i64 {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        let sql = format!("SELECT count(*) FROM events WHERE {filter}");
        conn.query_row(&sql, [], |r| r.get(0)).unwrap()
    }

    /// The newest review's payload.
    fn review(&self) -> Value {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        let sql = "SELECT payload_json FROM events WHERE payload_json->>'check' = 'review'
                     ORDER BY id DESC LIMIT 1";
        let p: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        serde_json::from_str(&p).unwrap()
    }

    /// The newest review's codex row and whether the review is complete.
    fn codex(&self) -> (Value, Value) {
        let p = self.review();
        let rows = p["lenses"].as_array().unwrap();
        let codex = rows.iter().find(|r| r["lens"] == "codex").unwrap();
        (codex.clone(), p["complete"].clone())
    }
}

/// A Claude session's answer to the prompt that starts with `header`.
fn says(header: &str, answer: Value) -> Value {
    let result = json!({"type": "result", "subtype": "success", "is_error": false,
        "structured_output": answer, "session_id": header});
    json!({"when": header, "stdout": result.to_string()})
}

/// Claude's runs where `correctness` is the correctness lens's answer and
/// the verifier rules `rulings`; the plan check raises a risk, every other
/// lens finds nothing and the verdict says yes.
fn claude(correctness: Value, rulings: Value) -> Value {
    lenses(correctness, json!({"findings": []}), rulings)
}

/// [`claude`] with `intent` the intent lens's answer.
fn lenses(correctness: Value, intent: Value, rulings: Value) -> Value {
    let none = json!({"findings": []});
    let yes = json!({"decision": "yes", "why": "w", "proven": ["p"], "not_proven": []});
    let risk = json!({"findings": [{"severity": "risk", "title": "r", "body": "why",
        "path": "lib.rs", "line": null}]});
    json!([
        says("# Plan check", risk),
        says(
            "# Verify the review's findings",
            json!({"rulings": rulings})
        ),
        says("# Merge verdict", yes),
        says("# Review: correctness", correctness),
        says("# Review: design and tests", none.clone()),
        says("# Review: the change against its goal", intent),
    ])
}

/// Lane 1, claimed on v21 by session `lane` on branch `feat`, its plan
/// checked before its one code commit.
fn lane(claude: Value) -> Lane {
    lane_on(claude, "")
}

/// [`lane`] with `rules` added to the base profile.
fn lane_on(claude: Value, rules: &str) -> Lane {
    let lane = claimed_on(claude, rules);
    lane.plan("1. do it\n");
    lane.commit();
    lane
}

/// Lane 1, claimed on v21 by session `lane` on branch `feat`, with no
/// commit of its own; the base profile's tests pass and it declares no
/// smoke. The fake plays `claude` for Claude and finds nothing as Codex.
fn claimed(claude: Value) -> Lane {
    claimed_on(claude, "")
}

/// [`claimed`] with `rules` added to the base profile.
fn claimed_on(claude: Value, rules: &str) -> Lane {
    claimed_in("v21", claude, rules)
}

/// [`claimed_on`] on `pipeline`.
fn claimed_in(pipeline: &str, claude: Value, rules: &str) -> Lane {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, bin) = (
        dir.path().join("ledger.db"),
        dir.path().join("wt"),
        dir.path().join("bin"),
    );
    std::fs::create_dir(&wt).unwrap();
    std::fs::create_dir(&bin).unwrap();
    let fake = Path::new(BIN).with_file_name("chaperone-fake");
    // Else `claude` on PATH, a real one, would run.
    assert!(fake.is_file(), "no {}: build the workspace", fake.display());
    let codex =
        json!([{"when": "# Review: a second reader", "write": {"-o": r#"{"findings": []}"#}}]);
    for (cli, runs) in [("claude", claude), ("codex", codex)] {
        std::os::unix::fs::symlink(&fake, bin.join(cli)).unwrap();
        let script = json!({"version": "1 (fake)", "runs": runs}).to_string();
        std::fs::write(bin.join(format!("{cli}.json")), script).unwrap();
    }
    let profile =
        format!("[tests]\ncommands = [[\"true\"]]\n[size]\ntests = [\"tests/**\"]\n{rules}");
    let files: &[(&str, &[u8])] = &[
        ("lib.rs", b"a\n"),
        (".chaperone/profile.toml", profile.as_bytes()),
    ];
    git(&wt, &["init", "-q", "-b", "main"], files);
    git(&wt, &["add", "."], &[]);
    git(&wt, &["commit", "-qm", "base"], &[]);
    git(
        &wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(&wt, &["checkout", "-qb", "feat"], &[]);
    let migrate = Command::new(BIN)
        .arg("--db")
        .arg(&db)
        .arg("migrate")
        .status();
    assert!(migrate.unwrap().success());
    let lane = Lane { dir, db, wt };
    let claim = format!(
        "work claim 1 --worktree {} --branch feat",
        lane.wt.display()
    );
    let claim: Vec<_> = claim.split(' ').collect();
    assert_eq!(lane.run("lane", &["work", "create", "--title", "t"]).0, 0);
    assert_eq!(lane.run("lane", &claim).0, 0);
    common::restamp(&lane.db, 1, pipeline);
    lane
}

/// Each step as (check, passed, replayed).
fn steps(out: &Value) -> Vec<(String, bool, bool)> {
    let steps = out["steps"].as_array().unwrap().iter();
    steps
        .map(|s| {
            (
                s["check"].as_str().unwrap().into(),
                s["passed"] == true,
                s["replayed"] == true,
            )
        })
        .collect()
}

/// With a smoke claimed, a clean verify runs every step, past the plan
/// check's risk (no review's finding), and the ready handoff passes; the same tree again replays every
/// step and starts no session. A new commit is refused ready until verify
/// runs on it.
#[test]
fn a_lane_is_ready_only_on_a_commit_verify_passed() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "accept");
    lane.smoke();
    let out = lane.verify();
    let all = |replayed| ["diff", "review", "verdict"].map(|c| (c.into(), true, replayed));
    assert_eq!(
        (steps(&out), &out["stopped"]),
        (all(false).into(), &Value::Null)
    );
    // The plan, three lenses and the verdict; nothing found, so no verifier,
    // and the one code line skips Codex.
    assert_eq!(lane.sessions(), 5);
    assert_eq!(steps(&lane.verify()), all(true));
    assert_eq!(lane.sessions(), 5);
    let (code, err) = lane.handoff();
    assert_eq!(code, 0, "{err}");

    git(
        &lane.wt,
        &["commit", "-qam", "more"],
        &[("lib.rs", b"a\nc\n")],
    );
    lane.smoke();
    let (code, err) = lane.handoff();
    assert_eq!((code, &err["code"]), (1, &json!("gate_denied")), "{err}");
    assert_eq!(steps(&lane.verify()), all(false));
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_ready_handoff_wakes_the_orchestrator() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "accept");
    lane.smoke();
    lane.verify();
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    conn.execute_batch(
        "UPDATE lanes SET repo_slug = 'o/r';
         INSERT INTO orchestrators (repo, path, max_context, session, woken_at, lease_expires_at)
         VALUES ('o/r', '/r', 1000, 's', '2020-01-01T00:00:00.000Z', '2099-01-01T00:00:00.000Z')",
    )
    .unwrap();
    let (herdr, prompts) = (lane.dir.path().join("bin/herdr"), lane.dir.path().join("p"));
    let agents = json!({"result": {"agents": [{"name": "orch-o-r", "agent_status": "idle"}]}});
    let stub = format!(
        "#!/bin/sh\n[ \"$2\" = list ] && echo '{agents}' && exit\necho \"$4\" >> {prompts:?}\n"
    );
    std::fs::write(&herdr, stub).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&herdr, mode).unwrap();

    assert_eq!(lane.handoff().0, 0);
    let woken = || lane.events("kind = 'orchestrator.woken'");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while woken() == 0 {
        assert!(std::time::Instant::now() < deadline, "nobody was woken");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let told = std::fs::read_to_string(&prompts).unwrap();
    assert!(told.contains("\n- ready:1:"), "{told}");
    println!("{told}");
}

/// `check list` shows a lane's waiver and smoke with their commit, time and
/// producer, and a ready handoff verify has not run for is refused with the
/// command that runs it.
#[test]
fn a_lane_lists_its_checks_and_a_denied_handoff_names_its_command() {
    let lane = claimed_in("lean4", claude(json!({"findings": []}), json!([])), "");
    lane.commit();
    let waive = "check waive rounds --work 1 --rounds 3 --reason why";
    let waive: Vec<_> = waive.split(' ').collect();
    assert_eq!(lane.run("owner", &waive).0, 0);
    lane.smoke();

    let mut list = Command::new(BIN);
    let list = list.arg("--db").arg(&lane.db);
    let out = list.args(["check", "list", "--work", "1"]).output();
    let out: Value = serde_json::from_slice(&out.unwrap().stdout).unwrap();
    let rows = out["data"]["items"].as_array().unwrap();
    let head = lane.head();
    let row = |r: &Value| {
        json!([
            r["check"],
            r["head_sha"],
            r["producer"],
            r["agent"],
            r["rounds"],
            r["note"],
            r["exit"]
        ])
    };
    assert_eq!(
        rows.iter().map(row).collect::<Vec<_>>(),
        [
            json!(["rounds_waiver", head, "session", "owner", 3, "why", null]),
            json!(["smoke", head, "session", "lane", null, null, 0]),
        ]
    );
    assert!(rows.iter().all(|r| r["at"].is_string()), "{out}");

    let (code, err) = lane.handoff();
    assert_eq!((code, &err["code"]), (1, &json!("gate_denied")), "{err}");
    let message = err["message"].as_str().unwrap();
    assert!(message.contains("`chaperone verify --work 1`"), "{err}");

    let done = lane.dir.path().join("done.json");
    let json = json!({"summary": "s", "status": "done", "commit": head});
    std::fs::write(&done, json.to_string()).unwrap();
    let (_, err) = lane.run("lane", &["work", "handoff", "1", done.to_str().unwrap()]);
    assert_eq!(err["details"]["gate"], "done_verdict", "{err}");
    let hint = err["details"]["hint"].as_str().unwrap();
    for command in [
        "PR not merged yet: hand off `review`",
        "`chaperone work merged 1 --pr",
        "no code changed: `chaperone check run diff --work 1`",
        "work dropped: `chaperone work cancel 1 --reason",
        "`chaperone verify --work 1`",
    ] {
        assert!(hint.contains(command), "{err}");
    }
}

/// v21 has no `tests_passed` gate: verify runs no local tests, and the
/// verdict runs on a commit with a complete review and no `tests` result.
/// A plan with no case and a verdict with nothing a user would meet write
/// no `cases` step.
#[test]
fn a_v21_lane_gets_a_verdict_with_no_local_test_run() {
    let lane = claimed_in("v21", claude(json!({"findings": []}), json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.answer("lane", "accept");
    lane.smoke();
    let out = lane.verify();
    let passed = ["diff", "review", "verdict"].map(|c| (c.into(), true, false));
    assert_eq!(
        (steps(&out), &out["stopped"]),
        (passed.into(), &Value::Null)
    );
    assert_eq!(lane.events("payload_json->>'check' = 'tests'"), 0);
    assert_eq!(lane.events("payload_json->>'check' = 'cases'"), 0);
    assert_eq!(lane.handoff().0, 0);
    // A profile with no reviewers asks gh nothing.
    let log = lane.dir.path().join("gh.log");
    let gh = lane.dir.path().join("bin/gh");
    std::fs::write(&gh, format!("#!/bin/sh\necho \"$*\" >> {log:?}\n")).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&gh, mode).unwrap();
    let file = lane.dir.path().join("handoff.json");
    let json = json!({"summary": "s", "status": "review", "ready": true,
        "commit": lane.head(), "pull_request": "o/r#7"});
    std::fs::write(&file, json.to_string()).unwrap();
    let (code, out) = lane.run("lane", &["work", "handoff", "1", file.to_str().unwrap()]);
    assert_eq!(
        (code, &out["reviewers"]),
        (0, &json!({"requested": []})),
        "{out}"
    );
    assert!(!log.exists());
    // A base profile that does not load is reported, the handoff kept.
    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    let files: &[(&str, &[u8])] = &[(".chaperone/profile.toml", b"[pr]\nreviewer = 1\n")];
    git(&lane.wt, &["commit", "-qam", "bad"], files);
    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    let (code, out) = lane.run("lane", &["work", "handoff", "1", file.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let error = out["reviewers"]["error"].as_str().unwrap_or_default();
    assert!(error.contains("unknown field"), "{out}");
    assert!(!log.exists());
}

/// Each harness record carries its run's `elapsed_ms`, and the review's
/// and verdict's their checkout's `checkout_ms`; verify prints them per step
/// with the round's total, and `stats` folds them per step. A second verify
/// replays every step (no time moved a key) and prints this round's time
/// for each; an amend's carried records add no time to `stats`.
#[test]
fn a_verify_round_records_and_prints_each_steps_time() {
    let lane = claimed_in("v21", claude(json!({"findings": []}), json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.answer("lane", "accept");
    lane.smoke();
    let asked = common::typed_after_a_question(&lane.db);
    let out = lane.verify();
    let unclosed = out["unclosed_questions"][0].as_str().unwrap();
    assert!(unclosed.contains(&format!("--answers {asked} ")), "{out}");
    assert!(out["elapsed_ms"].is_u64(), "{out}");
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    for step in out["steps"].as_array().unwrap() {
        let sql = "SELECT payload_json FROM events WHERE id = ?1";
        let p: String = conn
            .query_row(sql, [step["event_id"].as_i64()], |r| r.get(0))
            .unwrap();
        let p: Value = serde_json::from_str(&p).unwrap();
        assert!(p["elapsed_ms"].is_u64(), "{p}");
        assert_eq!(step["elapsed_ms"], p["elapsed_ms"]);
        assert_eq!(step["checkout_ms"], p["checkout_ms"]);
        assert_eq!(p["checkout_ms"].is_u64(), step["check"] != "diff", "{p}");
    }
    let rows = lane.review()["lenses"].as_array().unwrap().clone();
    let ran: Vec<_> = rows.iter().filter(|r| r["ran"] == true).collect();
    assert!(!ran.is_empty() && ran.iter().all(|r| r["elapsed_ms"].is_u64()));
    let read_stats = || {
        let mut stats = Command::new(BIN);
        stats
            .arg("--db")
            .arg(&lane.db)
            .args(["stats", "--work", "1"]);
        serde_json::from_slice::<Value>(&stats.output().unwrap().stdout).unwrap()["data"].clone()
    };
    let stats = &read_stats();
    for timing in [&stats["lanes"][0]["timing"], &stats["cohort"]["timing"]] {
        let mut keys = vec!["diff", "review", "merge_verdict", "checkout"];
        keys.extend(ran.iter().map(|r| r["lens"].as_str().unwrap()));
        for key in keys {
            let step = &timing[key];
            assert!(
                step["total_ms"].is_i64() && step["median_ms"].is_number(),
                "{key}: {timing}"
            );
        }
        assert_eq!(timing["diff"]["runs"], 1);
    }
    let sessions = lane.sessions();
    let again = lane.verify();
    let replayed = ["diff", "review", "verdict"].map(|c| (c.into(), true, true));
    assert_eq!(steps(&again), replayed);
    assert_eq!(lane.sessions(), sessions);
    for step in again["steps"].as_array().unwrap() {
        assert!(step["elapsed_ms"].is_u64() && step.get("checkout_ms").is_none());
    }
    git(
        &lane.wt,
        &["commit", "-q", "--amend", "-m", "same tree"],
        &[],
    );
    lane.smoke();
    let amend = lane.verify();
    assert!(amend["steps"][1].get("carried_from").is_some(), "{amend}");
    let timing = &read_stats()["lanes"][0]["timing"];
    for key in ["review", "merge_verdict", "checkout"] {
        assert_eq!(timing[key], stats["lanes"][0]["timing"][key], "{key}");
    }
}

/// The ready handoff asks the base profile's reviewers on the PR it names
/// (as the v21 `gh pr create` fallback does, as a URL or `owner/repo#N`), but the author and those who
/// reviewed: a failed request still records the handoff and says why, the
/// same handoff again asks them, and once GitHub lists them nobody is asked.
/// A handoff that does not enter ready, or a dry run, asks no one; a team
/// named `o/core` is not asked while GitHub lists it by its slug, and the
/// team `o/me` is asked though the author's login is `me`.
#[test]
fn a_ready_handoff_requests_the_reviewers_once() {
    let rules = "[pr]\nreviewers = [\"ana\", \"bo\", \"Me\", \"o/core\", \"o/me\"]\n";
    let lane = claimed_in("v21", claude(json!({"findings": []}), json!([])), rules);
    let (bin, gh) = (lane.dir.path().join("bin"), lane.dir.path().join("bin/gh"));
    let view = |mut requested: Vec<Value>| {
        requested.push(json!({"__typename": "Team", "slug": "core"}));
        let v = json!({"author": {"login": "me"}, "reviewRequests": requested,
            "latestReviews": [{"author": {"login": "BO"}}]});
        std::fs::write(bin.join("view.json"), v.to_string()).unwrap();
    };
    view(vec![json!({"login": "core"})]);
    let script = format!(
        "#!/bin/sh\necho \"$*\" >> {log:?}\ncase $2 in\nview) cat {view:?};;\n\
         edit) test ! -e {fail:?} || {{ echo down >&2; exit 1; }};;\nesac\n",
        log = bin.join("gh.log"),
        view = bin.join("view.json"),
        fail = bin.join("FAIL_GH"),
    );
    std::fs::write(&gh, script).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&gh, mode).unwrap();
    std::fs::write(bin.join("FAIL_GH"), "").unwrap();
    lane.plan("1. do it\n");
    lane.commit();
    lane.answer("lane", "accept");
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let handoff_as = |status: &str, ready: bool, dry: &[&str], pr: &str| {
        let file = lane.dir.path().join("handoff.json");
        let json = json!({"summary": "s", "status": status, "ready": ready,
            "commit": lane.head(), "pull_request": pr});
        std::fs::write(&file, json.to_string()).unwrap();
        let args = [&["work", "handoff", "1", file.to_str().unwrap()][..], dry].concat();
        let (code, out) = lane.run("lane", &args);
        assert_eq!(code, 0, "{out}");
        out["reviewers"].clone()
    };
    let url = "https://github.com/o/r/pull/7";
    let handoff = || handoff_as("review", true, &[], "o/r#7");
    let log = || std::fs::read_to_string(bin.join("gh.log")).unwrap_or_default();
    assert_eq!(handoff_as("active", false, &[], url), Value::Null);
    assert_eq!(handoff_as("review", true, &["--dry-run"], url), Value::Null);
    assert_eq!(log(), "");
    let view_call = "pr view 7 --repo o/r --json author,reviewRequests,latestReviews\n";
    let edit = "pr edit 7 --repo o/r --add-reviewer ana,o/me\n";
    let failed = json!({"error": "gh pr edit: down"});
    assert_eq!(handoff_as("review", true, &[], url), failed);
    assert_eq!(lane.events("kind = 'phase.entered'"), 1);
    std::fs::remove_file(bin.join("FAIL_GH")).unwrap();
    assert_eq!(handoff(), json!({"requested": ["ana", "o/me"]}));
    view(vec![
        json!({"login": "Ana"}),
        json!({"__typename": "Team", "login": "ME"}),
    ]);
    assert_eq!(handoff(), json!({"requested": []}));
    assert_eq!(
        log(),
        [view_call, edit, view_call, edit, view_call].concat()
    );
}

/// The Codex lens skips on the lane's measure, added, removed and test
/// lines together: a diff recorded before `removed_code` skips on its
/// `code_lines`, which held them, and a named asset counts none; a changed
/// line (two) and 198 test lines make v21's minimum of 200. A commit with a
/// file git counts no lines of gets no review session.
#[test]
fn the_codex_lens_skips_on_the_lanes_measure() {
    let rules = "[assets]\nglobs = [\"*.png\"]\n";
    let lane = claimed_on(claude(json!({"findings": []}), json!([])), rules);
    lane.plan("1. do it\n");
    let files: &[(&str, &[u8])] = &[("lib.rs", b"c\n"), ("logo.png", b"\0\x01")];
    git(&lane.wt, &["add", "logo.png"], files);
    git(&lane.wt, &["commit", "-qam", "feat"], &[]);
    lane.answer("lane", "accept");
    lane.run("lane", &["check", "run", "diff", "--work", "1"]);
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let old = "UPDATE events SET payload_json = json_set(json_remove(payload_json,
        '$.removed_code'), '$.code_lines', 3) WHERE payload_json->>'check' = 'diff'";
    conn.execute(old, []).unwrap();
    lane.run("lane", &["check", "run", "review", "--work", "1"]);
    let p = lane.review();
    let measured = (&p["uncounted_files"], &p["asset_files"]);
    assert_eq!(measured, (&json!(0), &json!(1)));
    let skipped = "3 code lines, under codex_min_code_lines 200";
    assert_eq!(lane.codex().0["skipped"], skipped);

    git(&lane.wt, &["add", "a.bin"], &[("a.bin", b"\0\x01")]);
    git(&lane.wt, &["commit", "-qm", "bin"], &[]);
    let sessions = lane.sessions();
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.contains("has 1 uncounted (binary) files"), "{why}");
    assert_eq!(lane.sessions(), sessions);

    let lines = "x\n".repeat(198);
    git(&lane.wt, &["rm", "-q", "a.bin"], &[]);
    git(
        &lane.wt,
        &["add", "tests/big.rs"],
        &[("tests/big.rs", lines.as_bytes())],
    );
    git(&lane.wt, &["commit", "-qm", "big"], &[]);
    lane.verify();
    let (codex, complete) = lane.codex();
    assert_eq!((&codex["ran"], complete), (&json!(true), json!(true)));
}

/// With `codex` down (a file first on `PATH` that cannot start), a small
/// diff is not refused: its Codex lens is skipped, so Codex is not needed.
/// At the minimum the lens falls back to Claude on Sonnet, said on its row,
/// and the review is complete.
#[test]
fn codex_down_falls_back_or_is_not_needed() {
    let mut runs = claude(json!({"findings": []}), json!([]));
    let second = says("# Review: a second reader", json!({"findings": []}));
    runs.as_array_mut().unwrap().push(second);
    let lane = lane(runs);
    let codex = lane.dir.path().join("bin/codex");
    std::fs::remove_file(&codex).unwrap();
    std::fs::write(&codex, "not a program").unwrap();
    lane.answer("lane", "accept");
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    let (row, complete) = lane.codex();
    assert_eq!(
        (&row["ran"], complete),
        (&json!(false), json!(true)),
        "{row}"
    );

    let lines = "x\n".repeat(199);
    let files: &[(&str, &[u8])] = &[("tests/big.rs", lines.as_bytes())];
    git(&lane.wt, &["add", "tests/big.rs"], files);
    git(&lane.wt, &["commit", "-qm", "big"], &[]);
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    let (row, complete) = lane.codex();
    let fell = json!([
        row["ran"],
        row["runner"],
        row["model"],
        row["fallback_from"],
        complete
    ]);
    let want = json!([
        true,
        "codex_fallback",
        "claude-sonnet-5-5",
        "codex_lens",
        true
    ]);
    assert_eq!(fell, want, "{row}");
    let error = row["fallback_error"].as_str().unwrap();
    assert!(error.starts_with("could not start codex"), "{error}");
}

/// A CLI that sessions need with no other engine and that cannot start
/// refuses the review, and nothing is written: fail closed.
#[test]
fn claude_down_refuses_the_review() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "accept");
    let claude = lane.dir.path().join("bin/claude");
    std::fs::remove_file(&claude).unwrap();
    std::fs::write(&claude, "not a program").unwrap();
    let (code, err) = review_of(&lane);
    assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
    let message = err["message"].as_str().unwrap();
    assert!(message.starts_with("could not start claude"), "{message}");
    assert_eq!(lane.events("payload_json->>'check' = 'review'"), 0);
}

/// The plugin's stop hook on a ready lane: nothing while the branch is at
/// the handoff, a block once it moves on, never with `stop_hook_active`,
/// and nothing once the lane hands off active to work again.
#[test]
fn stop_blocks_a_moved_head_until_the_lane_hands_off_active() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "accept");
    lane.smoke();
    lane.verify();
    assert_eq!(lane.handoff().0, 0);
    let stop = |active: bool| {
        let mut hook = Command::new(BIN);
        let hook = hook.arg("--db").arg(&lane.db).args(["hook", "stop"]);
        let hook = hook.env("CHAPERONE_WORK", "1").stdin(Stdio::piped());
        let hook = hook.env("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG", "1");
        let mut child = hook.stdout(Stdio::piped()).spawn().unwrap();
        let input = json!({"stop_hook_active": active}).to_string();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    };
    assert_eq!(stop(false), "");
    git(
        &lane.wt,
        &["commit", "-qam", "more"],
        &[("lib.rs", b"a\nc\n")],
    );
    let out: Value = serde_json::from_str(&stop(false)).unwrap();
    assert_eq!(out["decision"], "block");
    let reason = out["reason"].as_str().unwrap();
    assert!(reason.contains("chaperone verify --work 1"), "{reason}");
    assert_eq!(stop(true), "");
    let file = lane.dir.path().join("active.json");
    let json = json!({"summary": "s", "status": "active", "next_action": "fix the red check"});
    std::fs::write(&file, json.to_string()).unwrap();
    let handoff = ["work", "handoff", "1", file.to_str().unwrap()];
    assert_eq!(lane.run("lane", &handoff).0, 0);
    assert_eq!(stop(false), "");
}

/// Blockers the verifier verifies stop verify after the review: no verdict runs or is
/// written, and the stop shows each, at most 20, with the count of the rest.
#[test]
fn a_blocking_finding_stops_verify_before_the_verdict() {
    for n in [1, 21] {
        let found: Vec<_> = (0..n)
            .map(|i| {
                json!({"severity": "blocker", "title": format!("b{i}"), "body": "why",
                "path": "lib.rs", "line": i + 1})
            })
            .collect();
        let said = json!({ "findings": found });
        let rulings: Vec<_> = review::findings("correctness", said.clone())
            .unwrap()
            .iter()
            .map(|f| json!({"key": f.finding_key, "verdict": "verified", "why": "it is"}))
            .collect();
        let lane = lane(claude(said, json!(rulings)));
        lane.answer("lane", "accept");
        let out = lane.verify();
        let stopped = &out["stopped"];
        assert_eq!(stopped["why"], format!("{n} finding(s) still block"));
        let shown = stopped["findings"].as_array().unwrap();
        assert_eq!(shown.len(), n.min(20), "{out}");
        let first = &shown[0];
        let said = [
            &first["title"],
            &first["body"],
            &first["path"],
            &first["line"],
        ];
        assert_eq!(
            said,
            [&json!("b0"), &json!("why"), &json!("lib.rs"), &json!(1)]
        );
        assert_eq!(first["why"], "it is");
        let more = (n > 20).then(|| json!(n - 20));
        assert_eq!(stopped.get("more"), more.as_ref());
        assert_eq!(steps(&out).len(), 2);
        assert_eq!(lane.events("payload_json->>'check' = 'merge_verdict'"), 0);
    }
}

/// A finding the verifier refuted and the owner overturned shows the owner's reason at the
/// next review stop, not the refutation.
#[test]
fn a_review_stop_shows_the_owners_overturn_over_an_older_ruling() {
    let said = json!({"findings": [{"severity": "blocker", "title": "b", "body": "why",
        "path": "lib.rs", "line": 1}]});
    let key = review::findings("correctness", said.clone()).unwrap()[0]
        .finding_key
        .clone();
    let rulings = json!([{"key": key, "verdict": "refuted", "why": "not a bug"}]);
    let lane = lane(claude(said, rulings));
    lane.answer("lane", "accept");
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let f = titled(&lane, "b");
    let event = f["check_event_id"].to_string();
    let overturn = ["finding", "overturn", &event, &key, "--reason", "it is one"];
    assert_eq!(lane.run("owner", &overturn).0, 0);
    let out = lane.verify();
    assert_eq!(out["stopped"]["findings"][0]["why"], "it is one", "{out}");
}

/// On v21 a diff past the cap reaches review, which records it over the
/// cap, and the design and tests lens's `cut:` finding the verifier
/// verifies stops verify there, as any blocking finding does.
#[test]
fn an_over_cap_diff_on_v21_reaches_review_and_a_cut_blocks() {
    let cut = json!({"findings": [{"severity": "risk", "title": "cut: the helper",
        "body": "the goal does not need it", "path": "lib.rs", "line": 2}]});
    let key = review::findings("design_tests", cut.clone()).unwrap()[0]
        .finding_key
        .clone();
    let rulings = json!([{"key": key, "verdict": "verified", "why": "it is not needed"}]);
    // First match wins: the verifier is told about the cap too.
    let mut runs = vec![
        says(
            "# Verify the review's findings",
            json!({"rulings": rulings}),
        ),
        says("## Over the size cap", cut),
    ];
    runs.extend(
        claude(json!({"findings": []}), json!([]))
            .as_array()
            .unwrap()
            .clone(),
    );
    let lane = claimed_in("v21", json!(runs), "");
    lane.plan("1. do it\n");
    let big = format!("a\n{}", "b\n".repeat(401));
    git(
        &lane.wt,
        &["commit", "-qam", "feat"],
        &[("lib.rs", big.as_bytes())],
    );
    lane.answer("lane", "accept");
    let out = lane.verify();
    assert_eq!(out["stopped"]["why"], "1 finding(s) still block");
    let p = lane.review();
    assert_eq!(p["over_cap"], json!({"code_lines": 401, "cap": 400}));
    // Only the design and tests lens is asked what to cut, and the verifier
    // is told.
    let store = Evidence::beside(&lane.db);
    let lenses = p["lenses"].as_array().unwrap();
    for (lens, asked) in [
        ("correctness", false),
        ("intent", false),
        ("design_tests", true),
        ("verifier", true),
    ] {
        let row = match lens {
            "verifier" => &p["verifier"],
            _ => lenses.iter().find(|r| r["lens"] == lens).unwrap(),
        };
        let prompt = store.get(row["prompt_ref"].as_str().unwrap()).unwrap();
        assert_eq!(prompt.contains("`cut: <what>`"), asked, "{lens}");
    }
}

/// On v21 the design and tests lens is told a comment finding is a `nit`;
/// one that says so does not block, and verify passes to the verdict.
#[test]
fn a_comment_finding_on_v21_is_a_nit_that_never_blocks() {
    let nit = json!({"findings": [{"severity": "nit", "title": "comment restates the code",
        "body": "lib.rs:2 `// b`: delete", "path": "lib.rs", "line": 2}]});
    let none = json!({"findings": []});
    let yes = json!({"decision": "yes", "why": "w", "proven": ["p"], "not_proven": []});
    let risk = json!({"findings": [{"severity": "risk", "title": "r", "body": "why",
        "path": "lib.rs", "line": null}]});
    let runs = json!([
        says("# Plan check", risk),
        says("# Verify the review's findings", json!({"rulings": []})),
        says("# Merge verdict", yes),
        says("# Review: correctness", none.clone()),
        says("# Review: the change against its goal", none),
        says(
            "A comment (stale, wrong, restating the code, too long)",
            nit
        ),
    ]);
    let lane = claimed_in("v21", runs, "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.answer("lane", "accept");
    lane.smoke();
    let out = lane.verify();
    let passed = ["diff", "review", "verdict"].map(|c| (c.into(), true, false));
    assert_eq!(
        (steps(&out), &out["stopped"]),
        (passed.into(), &Value::Null)
    );
    let findings = lane.findings();
    let comment = findings.iter().find(|f| f["severity"] == "nit").unwrap();
    assert_eq!(comment["blocks"], false);
    assert_eq!(lane.handoff().0, 0);
}

/// While another run holds the lane's lock, verify is a conflict and
/// writes nothing; a lane that does not exist is not_found, as for
/// `check run`.
#[test]
fn a_second_verify_on_the_lane_is_a_conflict() {
    let lane = lane(json!([]));
    let held = lock_lane(&lane.db, 1).unwrap().unwrap();
    let before = lane.events("true");
    let (code, err) = lane.run("lane", &["verify", "--work", "1"]);
    let after = lane.events("true");
    assert_eq!((code, &err["code"], after), (4, &json!("conflict"), before));
    drop(held);
    let (code, err) = lane.run("lane", &["verify", "--work", "9"]);
    assert_eq!((code, &err["code"]), (1, &json!("not_found")));
}

/// The plan check's risk refuses diff (so verify) and review until the lane
/// answers it. Accepted, every lens is shown it with the answer, and an
/// intent lens that finds the diff does not address it blocks verify.
#[test]
fn an_accepted_plan_finding_the_diff_ignores_blocks() {
    let said = json!({"findings": [{"severity": "blocker", "title": "accepted r not done",
        "body": "why", "path": "lib.rs", "line": null}]});
    let key = review::findings("intent", said.clone()).unwrap()[0]
        .finding_key
        .clone();
    let rulings = json!([{"key": key, "verdict": "verified", "why": "it is"}]);
    let lane = lane(lenses(json!({"findings": []}), said, rulings));
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert_eq!(out["stopped"]["check"], "diff");
    assert!(
        why.starts_with("1 plan finding(s) have no answer: 4/plan-"),
        "{why}"
    );
    let (code, err) = lane.run("lane", &["check", "run", "review", "--work", "1"]);
    assert_eq!((code, err["message"].as_str()), (1, Some(why)));
    let plan = &lane.findings()[0];
    assert_eq!(
        (&plan["check"], &plan["status"], &plan["blocks"]),
        (&json!("plan_check"), &json!("open"), &json!(false))
    );

    lane.answer("lane", "accept");
    let plan = &lane.findings()[0];
    assert_eq!(
        (&plan["status"], &plan["reason"]),
        (&json!("accepted"), &json!("r"))
    );
    let out = lane.verify();
    assert_eq!(out["stopped"]["why"], "1 finding(s) still block");
    let log = std::fs::read_to_string(lane.dir.path().join("bin/claude.log")).unwrap();
    let shown = |header: &str| {
        let line = log
            .lines()
            .find(|l| l.contains(&format!(r#""prompt":"{header}"#)));
        line.unwrap()
            .contains(r#"\"status\":\"accepted\",\"title\""#)
    };
    assert!(shown("# Review: the change against its goal"));
    assert!(shown("# Review: correctness"));
    assert!(!shown("# Verify the review's findings"));
    assert!(!log.contains("The lane's earlier review findings"));
    // A new commit's lenses are shown the first review's finding.
    git(&lane.wt, &["commit", "-qam", "more"], &[("lib.rs", b"b\n")]);
    review_of(&lane);
    let log = std::fs::read_to_string(lane.dir.path().join("bin/claude.log")).unwrap();
    let lens = log
        .lines()
        .rfind(|l| l.contains(r##""prompt":"# Review: correctness"##));
    assert!(
        lens.unwrap()
            .contains("## The lane's earlier review findings")
    );
}

/// A changed plan answer on an unchanged commit reviews again: the stored
/// review replays only while the answers its lenses were shown stand. The
/// lane disputes the plan finding, then the owner waives it.
#[test]
fn a_changed_plan_answer_reviews_the_same_commit_again() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "dispute");
    let review = || {
        let (code, out) = review_of(&lane);
        assert_eq!(code, 0, "{out}");
        (out["event_id"].clone(), out["replayed"] == true)
    };
    let (first, _) = review();
    assert_eq!(review(), (first.clone(), true));
    lane.answer("owner", "waive");
    let sessions = lane.sessions();
    let (second, replayed) = review();
    assert!(second != first && !replayed, "{second} {first}");
    assert_eq!(lane.sessions(), sessions + 3);
}

/// Plan A (a risk), plan B (none), then A again: the replay starts no
/// session and makes A the current plan check again, so its risk, never
/// answered, refuses verify until the lane answers it.
#[test]
fn a_replayed_older_plan_is_the_current_one() {
    let mut runs = claude(json!({"findings": []}), json!([]));
    let none = says("PLAN-B", json!({"findings": []}));
    runs.as_array_mut().unwrap().insert(0, none);
    let lane = claimed(runs);
    let a = lane.plan("PLAN-A\n");
    assert!(lane.plan("PLAN-B\n")["event_id"] != a["event_id"]);
    let sessions = lane.sessions();
    let again = lane.plan("PLAN-A\n");
    assert_eq!(
        (&again["payload"]["carried_from"], lane.sessions()),
        (&a["event_id"], sessions)
    );
    lane.commit();
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    let named = format!("1 plan finding(s) have no answer: {}/plan-", a["event_id"]);
    assert!(why.starts_with(&named), "{why}");
    let plan = &lane.findings()[0];
    assert_eq!(
        (&plan["check_event_id"], &plan["status"]),
        (&a["event_id"], &json!("open"))
    );
    lane.answer("lane", "accept");
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
}

/// On lean1 only a `blocker` or `question` plan finding refuses the diff
/// check and the review; the review is shown the rest as open, not blocking.
#[test]
fn a_lean1_lane_answers_only_blocker_and_question_plan_findings() {
    let found = |s: &str| {
        json!({"severity": s, "title": s, "body": "why", "path": "lib.rs",
        "line": null})
    };
    let plan = json!({"findings": [found("risk"), found("question")]});
    let mut runs = lean("yes", json!([]), json!([]));
    runs.as_array_mut()
        .unwrap()
        .insert(0, says("# Plan check", plan));
    let lane = claimed_in("lean1", runs, "");
    lane.plan("1. do it\n");
    lane.commit();
    let diff = || lane.run("lane", &["check", "run", "diff", "--work", "1"]);
    let (code, err) = diff();
    let why = err["message"].as_str().unwrap();
    assert_eq!(code, 1, "{err}");
    assert!(
        why.starts_with("1 plan finding(s) have no answer: "),
        "{why}"
    );
    assert!(
        why.contains("(question)") && !why.contains("(risk)"),
        "{why}"
    );
    let q = lane
        .findings()
        .into_iter()
        .find(|f| f["title"] == "question");
    let q = q.unwrap();
    let (event, key) = (q["check_event_id"].to_string(), q["finding_key"].as_str());
    let args = ["finding", "answer", &event, key.unwrap(), "--reason", "r"];
    assert_eq!(lane.run("lane", &args).0, 0);
    assert_eq!(diff().0, 0);
    lane.smoke();
    assert_eq!(review_of(&lane).0, 0);
    let prompt = &lane.prompts("# Review and merge verdict")[0];
    assert!(prompt.contains("`open`: left unanswered as not blocking"));
}

/// On v21 the plan check is given the base profile's case catalogue and
/// the cases the harness read from the plan, which its event keeps; with
/// neither, the prompt says so; a `[cases]` that does not load refuses the
/// plan check, writing nothing, and no other check.
#[test]
fn a_v21_plan_check_is_given_the_catalogue_and_reads_the_cases() {
    let runs = claude(json!({"findings": []}), json!([]));
    let prompt = |lane: &Lane, out: &Value| {
        let store = Evidence::beside(&lane.db);
        let at = out["payload"]["session"]["prompt_ref"].as_str().unwrap();
        store.get(at).unwrap()
    };
    let rules = "[cases]\ncatalogue = [\"CAT one\", \"CAT two\"]\n";
    let lane = claimed_in("v21", runs.clone(), rules);
    let out = lane.plan(
        "1. do it\n## Cases\n- case `Gone` (run): deleted mid-run\n- **case edge (test)**: at \
         the cap\n- case screen (hand: a simulator screen): the call\n- case nowhy (hand): no \
         reason\n- case x (manual): not read\n- case y (test: x): not read\n- case z (run: \
         x): not read\n- case two words (run): not read\n- case (run): not read\n",
    );
    let read = json!([{"id": "gone", "how": "run"}, {"id": "edge", "how": "test"},
        {"id": "screen", "how": "hand", "why": "a simulator screen"}]);
    assert_eq!(out["payload"]["cases"], read);
    let said = prompt(&lane, &out);
    for part in [
        "```\n- gone (run)\n- edge (test)\n- screen (hand: a simulator screen)\n```",
        "```\n- CAT one\n- CAT two\n```",
        "`case: <the catalogue entry>`",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }

    let lane = claimed_in("v21", runs.clone(), "");
    let out = lane.plan("1. do it\n");
    assert_eq!(out["payload"]["cases"], json!([]));
    let said = prompt(&lane, &out);
    for part in [
        "None: the plan has no `case <id> (<how>)` line.",
        "The repo's profile has no case catalogue.",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }

    let lane = claimed_in("v21", runs, "[cases]\ncatalogue = \"x\"\n");
    let plan = lane.dir.path().join("plan.md");
    std::fs::write(&plan, "1. do it\n").unwrap();
    let args = ["check", "run", "plan", "--work", "1", "--file"];
    let (code, err) = lane.run("lane", &[&args[..], &[plan.to_str().unwrap()]].concat());
    assert_ne!(code, 0);
    let why = err["message"].as_str().unwrap();
    assert!(why.contains("[cases]"), "{err}");
    assert_eq!(lane.events("payload_json->>'check' = 'plan_check'"), 0);
    let (code, out) = lane.run("lane", &["check", "run", "diff", "--work", "1"]);
    assert_eq!(code, 0, "{out}");
}

/// With no `[cases]` on the base, the plan check is given the catalogue of
/// the file `CHAPERONE_PROFILE` names; the repo's replaces it. Set to a file
/// that is missing, does not load or is not named by an absolute path it
/// refuses naming the path, writing nothing, with a repo catalogue and on a
/// pipeline with no plan session too, and no other check reads it.
#[test]
fn the_catalogue_can_come_from_the_owners_own_file() {
    let own = "[cases]\ncatalogue = [\"OWN one\"]\n[tests]\nother = 1\n";
    let repo = "[cases]\ncatalogue = [\"CAT one\"]\n";
    let runs = claude(json!({"findings": []}), json!([]));
    let write = |lane: &Lane, name: &str, text: &str| {
        let path = lane.dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_string()
    };
    let plan = |lane: &Lane, profile: &str| {
        let file = write(lane, "plan.md", "1. do it\n");
        let args = ["check", "run", "plan", "--work", "1", "--file", &file];
        lane.run_env("lane", &args, &[("CHAPERONE_PROFILE", profile)])
    };
    let none = "The repo's profile has no case catalogue.";
    for (rules, file, shown, hidden) in [
        ("", Some(own), "```\n- OWN one\n```", none),
        (repo, Some(own), "```\n- CAT one\n```", "OWN one"),
        ("", Some("slug = \"x\"\n"), none, "OWN one"),
        ("", None, none, "OWN one"),
    ] {
        let lane = claimed_in("v21", runs.clone(), rules);
        let named = file.map_or_else(String::new, |text| write(&lane, "own.toml", text));
        let (code, out) = plan(&lane, &named);
        assert_eq!(code, 0, "{out}");
        let said = &lane.prompts("# Plan check")[0];
        assert!(said.contains(shown) && !said.contains(hidden), "{said}");
    }

    let lane = claimed_in("lean4", runs, repo);
    let missing = lane.dir.path().join("nope.toml");
    let missing = missing.to_str().unwrap();
    for bad in [
        missing,
        &write(&lane, "text.toml", "not toml"),
        &write(&lane, "type.toml", "[cases]\ncatalogue = \"x\"\n"),
        "own.toml",
    ] {
        let (code, err) = plan(&lane, bad);
        assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
        assert!(err["message"].as_str().unwrap().contains(bad), "{err}");
    }
    assert_eq!(lane.events("payload_json->>'check' = 'plan_check'"), 0);
    let diff = ["check", "run", "diff", "--work", "1"];
    let (code, out) = lane.run_env("lane", &diff, &[("CHAPERONE_PROFILE", missing)]);
    assert_eq!(code, 0, "{out}");
}

/// On v21 a run case that no smoke on the commit printed a bare `case
/// <id>` line for (a script's own text, a claim without `--run` and a
/// `case <id>: FAILED` line prove nothing) stops
/// verify at `cases`, sending the lane back; a ready handoff straight
/// after carries it under check by hand. `--run` claims on the same commit
/// printing the lines, each counted, reopen the verdict once, shown the
/// cases as run, and verify passes with nothing for a ready handoff to add;
/// a later commit missing them is not sent
/// back again: they go to the owner.
#[test]
fn a_missing_run_case_sends_the_lane_back_once() {
    let lane = claimed_in("v21", claude(json!({"findings": []}), json!([])), "");
    lane.plan("1. do it\n- case gone (run): x\n- case other (run): y\n");
    lane.commit();
    lane.answer("lane", "accept");
    std::fs::write(lane.wt.join("seen.txt"), "case gone\n").unwrap();
    let head = lane.head();
    let unrun = [
        "check", "record", "--work", "1", "--check", "smoke", "--head", &head,
    ];
    let unrun = [
        &unrun[..],
        &["--outcome", "skipped", "--reason", "attempt_failed"],
    ]
    .concat();
    let unrun = [&unrun[..], &["--evidence", "seen.txt"]].concat();
    let (code, out) = lane.run("lane", &unrun);
    assert_eq!(code, 0, "{out}");
    lane.claim(
        "cat >/dev/null <<'X'\ncase gone\n$ [\"bash\", \"--\", \"smoke.sh\"]\nX\necho 'case other: FAILED'\n",
    );
    let out = lane.verify();
    assert_eq!(out["stopped"]["check"], "cases", "{out}");
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.starts_with("sent back once: gone, other have no line that is just `case <id>`"));
    assert!(
        why.contains("only a --run claim's output proves a case"),
        "{why}"
    );
    let missing = json!([
        "gone (run): no case line in the smoke",
        "other (run): no case line in the smoke"
    ]);
    assert_eq!(out["steps"][3]["to_owner"], missing);
    let (code, err) = lane.handoff();
    assert_eq!(code, 0, "{err}");
    let handoff = lane.last_handoff();
    assert_eq!(handoff["brief"]["check_by_hand"], missing);
    let note = "check by hand: 2 case(s) the harness could not see shown";
    assert_eq!(handoff["next_action"], note);

    lane.claim("echo ' case Gone '\n");
    lane.claim("echo case other\n");
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(out["steps"][3]["to_owner"], json!([]));
    let flat = |p: &String| p.split_whitespace().collect::<String>();
    let prompts: Vec<_> = lane.prompts("# Merge verdict").iter().map(flat).collect();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[0].contains(r#""id":"gone","shown":"missing""#));
    for shown in [
        r#""id":"gone","shown":"run""#,
        r#""id":"other","shown":"run""#,
    ] {
        assert!(prompts[1].contains(shown), "{}", prompts[1]);
    }
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.prompts("# Merge verdict").len(), 2);
    assert_eq!(lane.handoff().0, 0);
    let handoff = lane.last_handoff();
    assert_eq!(
        (&handoff["brief"], &handoff["next_action"]),
        (&Value::Null, &Value::Null)
    );

    git(
        &lane.wt,
        &["commit", "-qam", "more"],
        &[("lib.rs", b"a\nc\n")],
    );
    lane.smoke();
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(out["steps"][3]["to_owner"], missing);
}

/// A `hand` case never sends the lane back; a run case still not shown
/// after the one send-back goes to the owner beside it, and verify passes.
/// A ready handoff whose own list is full is never refused: the items
/// land, the lane's own give way from the end, and `next_action` counts them.
/// A smoke's evidence the store lost stops verify, never reads as no line.
/// With the worktree gone, a handoff naming a short commit gets the items
/// too, each once, and a `next_action` that says check by hand is kept.
#[test]
fn a_case_that_cannot_run_goes_to_the_owner() {
    let lane = claimed_in("v21", claude(json!({"findings": []}), json!([])), "");
    let plan =
        "- case screen (hand: a simulator screen)\n- case gone (run): x\n- case edge (test): y\n";
    lane.plan(plan);
    lane.commit();
    lane.answer("lane", "accept");
    lane.smoke();
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.starts_with("sent back once: gone have"), "{why}");
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    let owner = json!([
        "screen (hand: a simulator screen)",
        "gone (run): no case line in the smoke"
    ]);
    assert_eq!(out["steps"][3]["to_owner"], owner);
    assert_eq!(lane.prompts("# Merge verdict").len(), 1);

    let own: Vec<_> = (0..20).map(|i| format!("own {i}")).collect();
    let file = lane.dir.path().join("handoff.json");
    let json = json!({"summary": "s", "status": "review", "ready": true, "commit": lane.head(),
        "next_action": "watch CI", "brief": {"check_by_hand": own}});
    std::fs::write(&file, json.to_string()).unwrap();
    let (code, out) = lane.run("lane", &["work", "handoff", "1", file.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let handoff = lane.last_handoff();
    let hand = &handoff["brief"]["check_by_hand"];
    let mut want = json!(own[..18]);
    want.as_array_mut()
        .unwrap()
        .extend(owner.as_array().unwrap().clone());
    assert_eq!(hand, &want);
    let note = "watch CI; check by hand: 2 case(s) the harness could not see shown";
    assert_eq!(handoff["next_action"], note);

    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let sql = "SELECT payload_json->'evidence_files'->0->>'sha256' FROM events
                 WHERE payload_json->>'check' = 'smoke'";
    let hash: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
    let store = lane.dir.path().join("evidence/sha256");
    std::fs::remove_file(store.join(&hash[..2]).join(&hash)).unwrap();
    let (code, err) = lane.run("lane", &["verify", "--work", "1"]);
    assert_ne!(code, 0, "{err}");

    let head = lane.head();
    std::fs::rename(&lane.wt, lane.dir.path().join("gone")).unwrap();
    let json = json!({"summary": "s", "status": "review", "ready": true, "commit": &head[..12],
        "next_action": "check by hand: see the PR", "brief": {"check_by_hand": [&owner[1]]}});
    std::fs::write(&file, json.to_string()).unwrap();
    let (code, out) = lane.run("lane", &["work", "handoff", "1", file.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let handoff = lane.last_handoff();
    assert_eq!(handoff["brief"]["check_by_hand"], owner);
    assert_eq!(handoff["next_action"], "check by hand: see the PR");
}

#[test]
fn a_ready_handoff_takes_the_stored_words() {
    let lane = claimed_in("v21", claude(json!({"findings": []}), json!([])), "");
    lane.plan("- case screen (hand: a simulator screen)\n");
    lane.commit();
    lane.answer("lane", "accept");
    lane.smoke();
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert!(out["words"].as_str().unwrap().contains("work words 1"));
    let file = lane.dir.path().join("words.json");
    let write = |command: &str, input: Value| {
        std::fs::write(&file, input.to_string()).unwrap();
        lane.run("lane", &["work", command, "1", file.to_str().unwrap()])
    };
    let ready = json!({"status": "review", "ready": true, "commit": lane.head()});
    let (code, err) = write("handoff", ready.clone());
    assert_eq!(
        (code, &err["message"]),
        (1, &json!("handoff summary is empty"))
    );

    let words = json!({"summary": "stored", "brief": {"goal": "g", "merge_case": "m",
        "decisions": ["d"], "check_by_hand": ["mine"]}});
    assert_eq!(write("words", words).0, 0);
    assert_eq!(lane.verify()["words"], Value::Null);
    let (code, out) = write("handoff", ready.clone());
    assert_eq!(code, 0, "{out}");
    let handoff = lane.last_handoff();
    assert_eq!(handoff["summary"], "stored");
    let by_hand = json!(["mine", "screen (hand: a simulator screen)"]);
    let brief = json!({"goal": "g", "merge_case": "m", "decisions": ["d"], "look_at": [],
        "check_by_hand": by_hand});
    assert_eq!(handoff["brief"], brief);

    let mut own = ready;
    own["summary"] = json!("own");
    own["brief"] = json!({"goal": "own"});
    assert_eq!(write("handoff", own).0, 0);
    let handoff = lane.last_handoff();
    assert_eq!(
        (&handoff["summary"], &handoff["brief"]["goal"]),
        (&json!("own"), &json!("own"))
    );
    assert_eq!(handoff["brief"]["decisions"], json!([]));
}

/// The harness smoke's output shows a run case; its command, though it
/// names one, does not.
#[test]
fn a_harness_smoke_shows_a_run_case() {
    let rules = "[smoke]\ncommands = [[\"sh\", \"-c\", \"echo case gone; : case other\"]]\n";
    let lane = claimed_in("v21", claude(json!({"findings": []}), json!([])), rules);
    lane.plan("- case gone (run): x\n- case other (run): y\n");
    lane.commit();
    lane.answer("lane", "accept");
    let (code, out) = lane.run("lane", &["check", "run", "smoke", "--work", "1"]);
    assert_eq!(
        (code, &out["payload"]["result"]),
        (0, &json!("pass")),
        "{out}"
    );
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.starts_with("sent back once: other have"), "{why}");
}

/// A yes verdict that names an unproven item a user would meet sends a
/// lane with no cases back once; after that the item goes to the owner.
#[test]
fn a_would_meet_item_sends_the_lane_back_once() {
    let mut runs = claude(json!({"findings": []}), json!([]));
    let yes = json!({"decision": "yes", "why": "w", "proven": ["p"],
        "not_proven": ["the empty list"], "would_meet": ["a user sees an empty list"]});
    runs[2] = says("# Merge verdict", yes);
    let lane = claimed_in("v21", runs, "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.answer("lane", "accept");
    lane.smoke();
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(
        why.contains("would meet them: a user sees an empty list;"),
        "{why}"
    );
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(
        out["steps"][3]["to_owner"],
        json!(["a user sees an empty list"])
    );
}

/// On lean4, whose verdict is the review's own, an item a user would meet
/// goes to the owner with no send-back, which no smoke could clear; a case
/// not shown still sends the lane back once, asking for that case alone.
#[test]
fn a_lean4_would_meet_item_goes_straight_to_the_owner() {
    let mut said = json!({"findings": [], "decision": "yes", "why": "w", "proven": ["p"],
        "not_proven": ["the empty list"]});
    said["would_meet"] = json!(["a user sees an empty list"]);
    let runs = json!([says("# Review and merge verdict", said)]);
    let run = |plan: &str| {
        let lane = claimed_in("lean4", runs.clone(), "");
        lane.plan(plan);
        lane.commit();
        lane.smoke();
        let out = lane.verify();
        (lane, out)
    };
    let (lane, out) = run("1. do it\n");
    assert_eq!(out["stopped"], Value::Null, "{out}");
    let cases = newest(&lane, "cases");
    let owner = json!(["a user sees an empty list"]);
    assert_eq!(
        (&cases["to_owner"], &cases["sent_back"], &cases["result"]),
        (&owner, &json!(false), &json!("pass"))
    );

    let (lane, out) = run("- case gone (run): x\n");
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.starts_with("sent back once: gone have"), "{why}");
    assert!(!why.contains("empty list"), "{why}");
    let both = json!([
        "gone (run): no case line in the smoke",
        "a user sees an empty list"
    ]);
    assert_eq!(newest(&lane, "cases")["to_owner"], both);
    lane.claim("echo case gone\n");
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(newest(&lane, "cases")["to_owner"], owner);
}

/// A plan answer changed after verify passed leaves the commit with no
/// review under the answers that stand: the ready handoff and the verdict
/// are refused until a review reads them.
#[test]
fn a_plan_answer_changed_after_verify_needs_a_new_review() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "dispute");
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    lane.answer("owner", "waive");
    let (code, err) = lane.handoff();
    assert_eq!((code, &err["code"]), (1, &json!("gate_denied")), "{err}");
    assert!(err.to_string().contains("review_complete"), "{err}");
    let (code, err) = lane.run("lane", &["check", "run", "verdict", "--work", "1"]);
    let why = err["message"].as_str().unwrap();
    assert!(
        code == 1 && why.contains("no harness complete review"),
        "{err}"
    );
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.handoff().0, 0);
}

/// A clean merge from main keeps the lane's diff, so its patch-id: the
/// review is carried to the merge, `carried_by` `patch_id`, and no session
/// starts. Moving the lane's line, or a whitespace-only edit to it, changes
/// the diff and runs a fresh review, whatever the caller's diff options.
#[test]
fn a_clean_merge_from_main_carries_the_review() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "accept");
    let review = || {
        let (code, out) = review_of(&lane);
        assert_eq!(code, 0, "{out}");
        out
    };
    let first = review();
    let mut sessions = lane.sessions();
    assert!(first["payload"]["patch_id"].is_string(), "{first}");

    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    git(&lane.wt, &["add", "other.rs"], &[("other.rs", b"x\n")]);
    git(&lane.wt, &["commit", "-qm", "main moves"], &[]);
    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    git(
        &lane.wt,
        &["merge", "-q", "--no-edit", "refs/remotes/origin/main"],
        &[],
    );
    let carried = review();
    let p = &carried["payload"];
    assert_eq!(
        (&p["head_sha"], &p["carried_from"], &p["carried_by"]),
        (&json!(lane.head()), &first["event_id"], &json!("patch_id"))
    );
    assert_eq!(lane.sessions(), sessions);
    let again = review();
    assert_eq!(
        (&again["event_id"], &again["replayed"]),
        (&carried["event_id"], &json!(true))
    );

    for (step, text) in [("moved", &b"b\na\n"[..]), ("space", b"b \na\n")] {
        git(&lane.wt, &["commit", "-qam", step], &[("lib.rs", text)]);
        let fresh = review();
        assert!(fresh["payload"].get("carried_from").is_none(), "{fresh}");
        assert!(lane.sessions() > sessions);
        sessions = lane.sessions();
    }
}

#[test]
fn a_clean_merge_of_lines_beside_the_lanes_carries_the_review() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "accept");
    let near = |two: &str, four: &str, six: &str| format!("1\n{two}\n3\n{four}\n5\n{six}\n7\n");
    let main = |text: String| {
        git(&lane.wt, &["checkout", "-q", "main"], &[]);
        git(
            &lane.wt,
            &["add", "near.rs", "other.rs"],
            &[("near.rs", text.as_bytes()), ("other.rs", text.as_bytes())],
        );
        git(&lane.wt, &["commit", "-qm", "main moves"], &[]);
        let to = ["update-ref", "refs/remotes/origin/main", "HEAD"];
        git(&lane.wt, &to, &[]);
        git(&lane.wt, &["checkout", "-q", "feat"], &[]);
        git(&lane.wt, &["merge", "-q", "--no-edit", "main"], &[]);
    };
    let review = || {
        let (code, out) = review_of(&lane);
        assert_eq!(code, 0, "{out}");
        out["payload"].clone()
    };
    main(near("2", "4", "6"));
    let own = near("LANE", "4", "6");
    git(
        &lane.wt,
        &["commit", "-qam", "own"],
        &[("near.rs", own.as_bytes())],
    );
    review();
    let sessions = lane.sessions();
    for text in [near("2", "MAIN", "6"), near("2", "MAIN", "MAIN")] {
        main(text);
        let carried = review();
        let row = (&carried["head_sha"], &carried["carried_by"]);
        assert_eq!(row, (&json!(lane.head()), &json!("patch_id")));
        assert_eq!(lane.sessions(), sessions);
    }

    main(near("2", "AGAIN", "MAIN"));
    let edit = near("EDIT", "AGAIN", "MAIN");
    let amend = ["commit", "-qa", "--amend", "-m", "merge"];
    git(&lane.wt, &amend, &[("near.rs", edit.as_bytes())]);
    assert_eq!(review()["carried_from"], Value::Null);
    assert!(lane.sessions() > sessions);

    git(&lane.wt, &["config", "merge.mine.driver", "true"], &[]);
    let attributes = lane.wt.join(".git/info/attributes");
    std::fs::write(attributes, "near.rs merge=mine\n").unwrap();
    main(near("THEIRS", "AGAIN", "MAIN"));
    assert_eq!(review()["carried_from"], Value::Null);
}

/// On v21 a rebase onto a newer main that keeps the lane's patch-id
/// carries the review and the verdict, `carried_by` `patch_id` on each
/// step, and starts no session, nor does an amend after it (no `carried_by`
/// then); `merge --head` takes the rebased head. A
/// one-line change to the patch runs a fresh review and verdict.
#[test]
fn a_rebase_that_keeps_the_patch_carries_the_review_and_verdict() {
    let lane = claimed_in("v21", claude(json!({"findings": []}), json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.answer("lane", "accept");
    lane.smoke();
    let first = lane.verify();
    assert_eq!(first["stopped"], Value::Null, "{first}");
    let sessions = lane.sessions();

    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    git(&lane.wt, &["add", "other.rs"], &[("other.rs", b"x\n")]);
    git(&lane.wt, &["commit", "-qm", "main moves"], &[]);
    let main = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", &main],
        &[],
    );
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    git(&lane.wt, &["rebase", "-q", &main], &[]);
    lane.smoke();
    let second = lane.verify();
    assert_eq!(second["stopped"], Value::Null, "{second}");
    assert_eq!(lane.sessions(), sessions);
    let steps = second["steps"].as_array().unwrap();
    for (step, check) in steps[1..].iter().zip(["review", "verdict"]) {
        let first = first["steps"].as_array().unwrap().iter();
        let mut from = first
            .filter(|s| s["check"] == check)
            .map(|s| &s["event_id"]);
        assert_eq!(
            (
                &step["check"],
                &step["carried_by"],
                Some(&step["carried_from"])
            ),
            (&json!(check), &json!("patch_id"), from.next_back()),
        );
    }

    git(
        &lane.wt,
        &["commit", "-q", "--amend", "-m", "same tree"],
        &[],
    );
    lane.smoke();
    let amend = lane.verify();
    assert_eq!(lane.sessions(), sessions);
    let steps = amend["steps"].as_array().unwrap();
    for step in &steps[1..] {
        let carried = (step.get("carried_from").is_some(), step.get("carried_by"));
        assert_eq!(carried, (true, None), "{amend}");
    }

    let rebased = lane.head();
    let bin = lane.dir.path().join("bin");
    let view = bin.join("view.json");
    let pr = json!({"state": "OPEN", "headRefOid": rebased,
        "mergeCommit": {"oid": "e".repeat(40)}, "mergedAt": "2026-11-09T10:00:00Z"});
    std::fs::write(&view, pr.to_string()).unwrap();
    let merged = pr.to_string().replace("OPEN", "MERGED");
    std::fs::write(bin.join("merged.json"), merged).unwrap();
    let threads = json!({"data": {"p": {"pullRequest": {"state": "OPEN",
        "reviewThreads": {"totalCount": 0, "nodes": []}}}}});
    let gh = format!(
        "#!/bin/sh\necho \"$*\" >> {log:?}\n\
         case \"$*\" in *reviewThreads*) echo '{threads}'; exit;; esac\n\
         case $2 in view) cat {view:?};; \
         graphql) echo '{{\"isMergeQueueEnabled\":false}}';; merge) cp {merged:?} {view:?};; esac\n",
        log = bin.join("gh.log"),
        merged = bin.join("merged.json"),
    );
    for (cli, body) in [("gh", gh.as_str()), ("herdr", "#!/bin/sh\n")] {
        std::fs::write(bin.join(cli), body).unwrap();
        let chmod = Command::new("chmod").arg("+x").arg(bin.join(cli)).status();
        assert!(chmod.unwrap().success());
    }
    let file = lane.dir.path().join("handoff.json");
    let ready = json!({"summary": "s", "status": "review", "ready": true, "commit": rebased,
        "pull_request": "o/r#1"});
    std::fs::write(&file, ready.to_string()).unwrap();
    let (code, out) = lane.run("lane", &["work", "handoff", "1", file.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let (code, out) = lane.run("owner", &["merge", "--work", "1", "--head", &rebased]);
    assert_eq!(code, 0, "{out}");
    let log = std::fs::read_to_string(bin.join("gh.log")).unwrap();
    assert!(
        log.contains(&format!("--match-head-commit {rebased}")),
        "{log}"
    );

    git(
        &lane.wt,
        &["commit", "-qam", "one line"],
        &[("lib.rs", b"a\nb\nc\n")],
    );
    lane.smoke();
    let fresh = lane.verify();
    let steps = fresh["steps"].as_array().unwrap();
    assert!(
        steps.iter().all(|s| s.get("carried_by").is_none()),
        "{fresh}"
    );
    assert_eq!(fresh["stopped"], Value::Null, "{fresh}");
    assert_eq!(lane.sessions(), sessions + 4, "{fresh}");
}

/// A lane diff git cannot give is refused before any review, and writes
/// nothing.
#[test]
fn a_review_whose_patch_id_diff_fails_is_refused() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "accept");
    // The fake's directory is first on PATH; the shim drops it to find git.
    let shim = "#!/bin/sh\ncase \" $* \" in *' --binary '*) exit 1;; esac\n\
                PATH=${PATH#*:} exec git \"$@\"\n";
    assert_eq!(
        lane.run("lane", &["check", "run", "diff", "--work", "1"]).0,
        0
    );
    let bin = lane.dir.path().join("bin/git");
    std::fs::write(&bin, shim).unwrap();
    let chmod = Command::new("chmod").arg("+x").arg(&bin).status();
    assert!(chmod.unwrap().success());
    let before = lane.events("1 = 1");
    let (code, err) = lane.run("lane", &["check", "run", "review", "--work", "1"]);
    let why = err["message"].as_str().unwrap();
    assert!(code != 0 && why.starts_with("could not diff"), "{err}");
    assert_eq!((lane.events("1 = 1"), lane.sessions()), (before, 1));
}

/// A base profile's required lens, `when` to follow.
const LOSS: &str = "[review]\ndaisy = false\n[[review.required]]\nname = \"loss\"\nprompt = \"Can a line be lost?\"\nwhen = ";

/// A change to a file a `[[review.required]]` lens names gets that lens:
/// while it has not run (the fake has no answer for it) the review is not
/// complete, verify stops there and the lane cannot hand off ready; once
/// it answers, verify passes and the handoff is ready.
#[test]
fn a_required_lens_gates_ready_on_the_paths_it_names() {
    let none = || claude(json!({"findings": []}), json!([]));
    let lane = lane_on(none(), &format!("{LOSS}[\"*.rs\"]\n"));
    lane.answer("lane", "accept");
    lane.smoke();
    let out = lane.verify();
    let stopped = json!({"check": "review", "why": "review not complete"});
    assert_eq!(out["stopped"], stopped, "{out}");
    let review = lane.review();
    let rows = review["lenses"].as_array().unwrap();
    let loss = rows.iter().find(|r| r["lens"] == "loss").unwrap();
    assert_eq!(
        (&loss["ran"], &review["complete"]),
        (&json!(false), &json!(false))
    );
    let (code, err) = lane.handoff();
    assert_eq!((code, &err["code"]), (1, &json!("gate_denied")), "{err}");

    let mut runs = none();
    let loss = says("# Review: loss", json!({"findings": []}));
    runs.as_array_mut().unwrap().push(loss);
    let script = json!({"version": "1 (fake)", "runs": runs}).to_string();
    std::fs::write(lane.dir.path().join("bin/claude.json"), script).unwrap();
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lane.review()["complete"], true);
    assert_eq!(lane.handoff().0, 0);
}

/// A lane that changes no file a required lens names reviews as before:
/// the pipeline's lenses only, keyed by the pipeline's hash.
#[test]
fn a_required_lens_leaves_other_paths_alone() {
    let lane = lane_on(
        claude(json!({"findings": []}), json!([])),
        &format!("{LOSS}[\"store.rs\"]\n"),
    );
    lane.answer("lane", "accept");
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.sessions(), 5);
    let review = lane.review();
    let rows = review["lenses"].as_array().unwrap().iter();
    let names: Vec<_> = rows.map(|r| r["lens"].as_str().unwrap()).collect();
    assert_eq!(names, review::LENSES);
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let sql = "SELECT pipeline_hash FROM lanes WHERE id = 1";
    let hash: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(review["profile"], hash);
}

/// A required lens that does not load (no `when`, a name with a space or
/// `:`, a blank prompt, a field it does not know) or whose name is a
/// pipeline lens's, the verifier's or given twice: the review is refused,
/// naming it, and nothing is written.
#[test]
fn a_bad_required_lens_is_refused() {
    let rule = |name: &str, prompt: &str, when: &str| {
        format!("[[review.required]]\nname = \"{name}\"\nprompt = \"{prompt}\"\nwhen = {when}\n")
    };
    let any = "[\"*.rs\"]";
    let bad = [
        rule("loss", "p", "[]"),
        rule("a b", "p", any),
        rule("a:b", "p", any),
        rule("loss", " ", any),
        rule("loss", "p", any) + "runner = \"x\"\n",
        rule("correctness", "p", any),
        rule("verifier", "p", any),
        rule("loss", "p", any) + &rule("loss", "q", any),
        "[review]\ntest_bar = 1\n".into(),
    ];
    for rules in bad {
        // The plan check reads the profile too, so the lane commits unplanned.
        let lane = claimed_on(json!([]), &rules);
        lane.commit();
        let before = lane.events("1 = 1");
        let (code, err) = lane.run("lane", &["check", "run", "review", "--work", "1"]);
        assert_eq!(
            (code, &err["code"]),
            (1, &json!("invalid_input")),
            "{rules}: {err}"
        );
        let why = err["message"].as_str().unwrap();
        assert!(
            [
                "[[review.required]]",
                "unknown field `runner`",
                "test_bar is not text"
            ]
            .iter()
            .any(|w| why.contains(w)),
            "{err}"
        );
        assert_eq!(lane.events("1 = 1"), before);
    }
}

/// A rule that lands on the base after the lane's commit had a complete
/// review: the next review is keyed anew, so the old one neither replays
/// nor carries, and while the required lens has not run that newer,
/// incomplete review uncovers the old one: verify stops at the review and
/// the verdict refuses to run.
#[test]
fn a_rule_landing_after_a_complete_review_reviews_again() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "accept");
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let old = lane.review();
    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    let profile = std::fs::read_to_string(lane.wt.join(".chaperone/profile.toml")).unwrap();
    let profile = profile + LOSS + "[\"*.rs\"]\n";
    let files: &[(&str, &[u8])] = &[(".chaperone/profile.toml", profile.as_bytes())];
    git(&lane.wt, &["commit", "-qam", "rule"], files);
    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);

    let out = lane.verify();
    let stopped = json!({"check": "review", "why": "review not complete"});
    assert_eq!(out["stopped"], stopped, "{out}");
    let review = lane.review();
    assert_ne!(review["profile"], old["profile"]);
    assert_eq!(review["carried_from"], Value::Null);
    let (code, err) = lane.run("lane", &["check", "run", "verdict", "--work", "1"]);
    assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
    assert!(
        err["message"].as_str().unwrap().contains("complete review"),
        "{err}"
    );
}

/// A lane that forges its clone's base ref back to a profile without the
/// rule, reviews there (no required lens) and restores the ref gets no
/// verdict: the review's key is not the one the base profile requires now.
#[test]
fn a_review_under_a_forged_base_ref_gets_no_verdict() {
    let lane = lane(claude(json!({"findings": []}), json!([])));
    lane.answer("lane", "accept");
    let old = git(&lane.wt, &["rev-parse", "main"], &[]);
    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    let profile = std::fs::read_to_string(lane.wt.join(".chaperone/profile.toml")).unwrap();
    let profile = profile + LOSS + "[\"*.rs\"]\n";
    let files: &[(&str, &[u8])] = &[(".chaperone/profile.toml", profile.as_bytes())];
    git(&lane.wt, &["commit", "-qam", "rule"], files);
    let rule = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);

    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", &old],
        &[],
    );
    for check in ["diff", "tests", "review"] {
        let (code, out) = lane.run("lane", &["check", "run", check, "--work", "1"]);
        assert_eq!(code, 0, "{out}");
    }
    assert_eq!(lane.review()["complete"], true);
    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", &rule],
        &[],
    );
    let before = lane.events("1 = 1");
    let (code, err) = lane.run("lane", &["check", "run", "verdict", "--work", "1"]);
    assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
    let why = "no harness complete review by the lenses the base profile requires now";
    assert!(err["message"].as_str().unwrap().contains(why), "{err}");
    assert_eq!(lane.events("1 = 1"), before);
}

/// v21 caps a lane at `review_rounds` (3) fresh reviews; one from before
/// the cap (no `round`) counts for nothing, nor does a carried one. From the second review the
/// lenses are shown only the diff since the last reviewed commit, the
/// verifier still the whole change. At the cap a blocking finding is
/// needs-you, a new commit's review is refused until the owner raises the
/// limit, and a replay is never refused.
#[test]
fn review_rounds_cap_a_lane_and_rereview_only_the_diff_since() {
    let nit = json!({"findings": [{"severity": "nit", "title": "n", "body": "b",
        "path": "lib.rs", "line": null}]});
    let blocker = json!({"findings": [{"severity": "blocker", "title": "x", "body": "b",
        "path": "lib.rs", "line": null}]});
    let mut runs = claude(nit, json!([]));
    runs.as_array_mut()
        .unwrap()
        .insert(3, says("+BLOCK", blocker));
    let lane = claimed_in("v21", runs, "");
    lane.plan("1. do it\n");
    let review = || review_of(&lane);
    let commit = |body: &str| {
        git(
            &lane.wt,
            &["commit", "-qam", "c"],
            &[("lib.rs", body.as_bytes())],
        );
        lane.head()
    };
    let prompt = |header: &str| -> String {
        let log = std::fs::read_to_string(lane.dir.path().join("bin/claude.log")).unwrap();
        let calls = log
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap());
        let mut call = calls.filter(|c| c["prompt"].as_str().unwrap().starts_with(header));
        call.next_back().unwrap()["prompt"].as_str().unwrap().into()
    };
    let (lens, verifier) = ("# Review: correctness", "# Verify the review's findings");
    let since = "## The diff since the last review";

    let first = commit("a\nKEEP\n1\n");
    lane.answer("lane", "accept");
    assert_eq!(review().0, 0);
    assert!(!prompt(lens).contains(since));
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let old = "UPDATE events SET payload_json = json_remove(payload_json, '$.round')
        WHERE payload_json->>'check' = 'review'";
    conn.execute(old, []).unwrap();

    commit("a\nKEEP\n2\n");
    assert_eq!(review().0, 0);
    let shown = prompt(lens);
    assert!(shown.contains(since) && shown.contains(&first), "{shown}");
    assert!(
        shown.contains("-1\n+2") && !shown.contains("+KEEP"),
        "{shown}"
    );
    assert!(prompt(verifier).contains("+KEEP"));
    let p = lane.review();
    assert_eq!(
        (&p["round"], &p["reviewed_since"]),
        (&json!(1), &json!(first))
    );
    git(
        &lane.wt,
        &["commit", "-q", "--amend", "-m", "same tree"],
        &[],
    );
    let (code, carried) = review();
    assert!(
        code == 0 && carried["payload"]["carried_from"].is_number(),
        "{carried}"
    );

    commit("a\nKEEP\n3\n");
    assert_eq!(review().0, 0);
    assert_eq!(lane.review()["round"], json!(2));
    let third = commit("a\nKEEP\nBLOCK\n");
    let out = lane.verify();
    let why = "3 finding(s) still block; the lane is at its review_rounds limit of 3 fresh \
               reviews: needs you";
    assert_eq!(out["stopped"]["why"], why, "{out}");

    commit("a\nKEEP\nfixed\n");
    let (code, err) = review();
    assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
    let message = err["message"].as_str().unwrap();
    assert!(message.starts_with("lane 1 has had 3 fresh reviews, its limit review_rounds 3"));
    assert!(message.contains("`chaperone check waive rounds --work 1 --rounds <n>`"));
    let raise = [
        "check", "waive", "rounds", "--work", "1", "--rounds", "4", "--reason", "r",
    ];
    let (code, err) = lane.run("lane", &raise);
    assert_eq!(code, 1, "{err}");
    assert_eq!(lane.run("owner", &raise).0, 0);
    let (code, out) = review();
    assert_eq!(
        (code, &out["payload"]["reviewed_since"]),
        (0, &json!(third)),
        "{out}"
    );
    let (code, again) = review();
    assert_eq!((code, &again["replayed"]), (0, &json!(true)), "{again}");
}

/// `lib.rs` as `body` committed on lane `l`: the new head.
fn commit_lib(l: &Lane, body: &str) -> String {
    git(
        &l.wt,
        &["commit", "-qam", "c"],
        &[("lib.rs", body.as_bytes())],
    );
    l.head()
}

/// Lane `l` defers every finding raised on `head` that still blocks.
fn defer(l: &Lane, head: &str) {
    for f in l.findings() {
        if f["head_sha"] == head && f["blocks"] == true {
            let (event, key) = (f["check_event_id"].to_string(), f["finding_key"].as_str());
            let args = [
                "finding",
                "waive",
                &event,
                key.unwrap(),
                "--kind",
                "deferred",
            ];
            let args = [&args[..], &["--ref", "#9", "--reason", "outside the slice"]].concat();
            assert_eq!(l.run("lane", &args).0, 0);
        }
    }
}

/// Lane `l`'s `check run diff`, then its `check run review`.
fn review_of(l: &Lane) -> (i32, Value) {
    l.run("lane", &["check", "run", "diff", "--work", "1"]);
    l.run("lane", &["check", "run", "review", "--work", "1"])
}

/// Lane `l`'s harness `rounds_waiver`s.
fn grants(l: &Lane) -> i64 {
    l.events(
        "payload_json->>'check' = 'rounds_waiver' AND payload_json->>'$.producer.kind' = 'harness'",
    )
}

const AT_CAP: &str =
    "finding(s) still block; the lane is at its review_rounds limit of 3 fresh reviews";

/// A v21 lane at its cap of 3 whose round 3 is due an extra round (#341):
/// round 2's blockers were open at round 3's verify (needs you), then
/// deferred. A tree between them used its review_attempts (its lenses
/// fail). The lane and round 3's head.
fn due_an_extra_round() -> (Lane, String) {
    let mut runs = claude(json!({"findings": []}), json!([]));
    let runs_ = runs.as_array_mut().unwrap();
    runs_.insert(3, json!({"when": "+FLAKY", "exit": 2}));
    for mark in ["+BLOCK2", "+BLOCK3"] {
        let blocker = json!({"findings": [{"severity": "blocker", "title": "x",
            "body": "b", "path": "lib.rs", "line": null}]});
        runs_.insert(3, says(mark, blocker));
    }
    let lane = claimed_in("v21", runs, "");
    lane.plan("1. do it\n");
    lane.answer("lane", "accept");
    commit_lib(&lane, "a\n1\n");
    assert_eq!(review_of(&lane).0, 0);
    let second = commit_lib(&lane, "a\nBLOCK2\n");
    assert_eq!(review_of(&lane).0, 0);
    commit_lib(&lane, "a\nFLAKY\n");
    review_of(&lane);
    review_of(&lane);
    assert_eq!(lane.review()["complete"], json!(false));
    let third = commit_lib(&lane, "a\nBLOCK3\n");
    let out = lane.verify();
    let why = format!("6 {AT_CAP}: needs you");
    assert_eq!(out["stopped"]["why"], why, "{out}");
    defer(&lane, &second);
    let out = lane.verify();
    let why = format!(
        "3 {AT_CAP} and has one more by itself: round 3 settled every blocking finding of round 2"
    );
    assert_eq!(out["stopped"]["why"], why, "{out}");
    (lane, third)
}

/// At the cap a lane gets one fresh review more by itself when its newest
/// review left no blocking finding of the one before still blocking (#341):
/// a harness `rounds_waiver`, written only when nothing else refuses the
/// run, and once.
#[test]
fn review_rounds_grant_one_extra_round_on_progress() {
    let (lane, third) = due_an_extra_round();
    // The tree that used its attempts is refused, and the grant is not spent.
    commit_lib(&lane, "a\nFLAKY\n");
    let (code, err) = review_of(&lane);
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("its limit review_attempts"),
        "{err}"
    );
    assert_eq!((code, grants(&lane)), (1, 0));

    commit_lib(&lane, "a\nfixed\n");
    let (code, out) = review_of(&lane);
    assert_eq!(code, 0, "{out}");
    assert_eq!(lane.review()["round"], json!(4));
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let grant: String = conn
        .query_row(
            "SELECT payload_json FROM events WHERE payload_json->>'check' = 'rounds_waiver'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let grant: Value = serde_json::from_str(&grant).unwrap();
    assert_eq!(
        (&grant["producer"]["kind"], &grant["rounds"], &grant["note"]),
        (
            &json!("harness"),
            &json!(4),
            &json!("round 3 settled every blocking finding of round 2")
        )
    );

    // Round 4 settled round 3's findings too, but the extra round is one.
    defer(&lane, &third);
    commit_lib(&lane, "a\nagain\n");
    let (code, err) = review_of(&lane);
    assert_eq!(code, 1, "{err}");
    let message = err["message"].as_str().unwrap();
    assert!(message.starts_with("lane 1 has had 4 fresh reviews, its limit review_rounds 4"));
    assert_eq!(grants(&lane), 1);
}

/// The owner's limit is theirs: one set at the lane's count stops it, with
/// an extra round due by the pipeline's.
#[test]
fn review_rounds_grant_no_extra_round_past_the_owners_limit() {
    let (lane, _) = due_an_extra_round();
    let stop = [
        "check", "waive", "rounds", "--work", "1", "--rounds", "3", "--reason", "r",
    ];
    assert_eq!(lane.run("owner", &stop).0, 0);
    commit_lib(&lane, "a\nfixed\n");
    let (code, err) = review_of(&lane);
    assert_eq!(code, 1, "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("its limit review_rounds 3: needs you")
    );
    assert_eq!(grants(&lane), 0);
}

/// The lenses get the whole diff again when the last reviewed commit is
/// the head (a changed plan answer reviews it again), is not an ancestor
/// (an amend or rebase), or when the lane merged its base
/// branch since, whose diff since would show the base's changes as its own.
#[test]
fn a_rebase_or_a_merge_of_main_rereviews_the_whole_change() {
    let lane = claimed_in("v21", claude(json!({"findings": []}), json!([])), "");
    lane.plan("1. do it\n");
    let review = || review_of(&lane);
    let lens = || {
        let log = std::fs::read_to_string(lane.dir.path().join("bin/claude.log")).unwrap();
        let calls = log
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap());
        let mut lens = calls.filter(|c| {
            let p = c["prompt"].as_str().unwrap();
            p.starts_with("# Review: correctness")
        });
        lens.next_back().unwrap()["prompt"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let since = "## The diff since the last review";
    git(
        &lane.wt,
        &["commit", "-qam", "c"],
        &[("lib.rs", b"a\nKEEP\n1\n")],
    );
    lane.answer("lane", "dispute");
    assert_eq!(review().0, 0);
    lane.answer("owner", "waive");
    let (code, out) = review();
    assert!(code == 0 && out["replayed"] == false, "{out}");
    assert!(!lens().contains(since), "the same head");
    git(
        &lane.wt,
        &["commit", "-q", "--amend", "-am", "c"],
        &[("lib.rs", b"a\nKEEP\n2\n")],
    );
    assert_eq!(review().0, 0);
    assert!(!lens().contains(since), "an amend");
    assert_eq!(lane.review()["reviewed_since"], Value::Null);
    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    git(&lane.wt, &["add", "main.rs"], &[("main.rs", b"MAIN\n")]);
    git(&lane.wt, &["commit", "-qm", "m"], &[]);
    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    git(&lane.wt, &["merge", "-q", "--no-edit", "main"], &[]);
    assert_eq!(review().0, 0);
    let shown = lens();
    assert!(
        !shown.contains(since) && !shown.contains("+MAIN"),
        "{shown}"
    );
}

/// Claude's runs on lean1: the plan check raises a risk and the one review
/// answers `decision` with `findings`, leaving `not_proven` unproven.
fn lean(decision: &str, findings: Value, not_proven: Value) -> Value {
    let said = json!({"findings": findings, "decision": decision, "why": "w", "proven": ["p"],
        "not_proven": not_proven});
    let mut runs = claude(json!({"findings": []}), json!([]));
    let review = says("# Review and merge verdict", said);
    runs.as_array_mut().unwrap().insert(0, review);
    runs
}

/// A risk on lib.rs titled `title`, of kind `behaviour`.
fn risk(title: &str) -> Value {
    json!([{"severity": "risk", "title": title, "body": "b", "path": "lib.rs", "line": null,
        "kind": "behaviour"}])
}

/// A risk on lib.rs per title.
fn risks(titles: &[&str]) -> Value {
    json!(
        titles
            .iter()
            .map(|t| risk(t)[0].clone())
            .collect::<Vec<_>>()
    )
}

/// The newest `check` event's payload.
fn newest(l: &Lane, check: &str) -> Value {
    let conn = rusqlite::Connection::open(&l.db).unwrap();
    let sql = "SELECT payload_json FROM events WHERE payload_json->>'check' = ?1
                 ORDER BY id DESC LIMIT 1";
    let p: String = conn.query_row(sql, [check], |r| r.get(0)).unwrap();
    serde_json::from_str(&p).unwrap()
}

/// lean1 reviews once, after the smoke, and the review's decision is the
/// verdict, copied with no session: two sessions where v21 starts five. Its
/// one session is shown the cases as the harness sees them, the smoke, the
/// test bar and the owner's findings; a lost smoke file is an error, never
/// "no case line". Past its one fresh review a new commit carries it.
#[test]
fn a_lean1_lane_is_reviewed_once_and_the_review_decides() {
    let yes = lean("yes", json!([]), json!([]));
    let lane = claimed_in("lean1", yes, "[review]\ntest_bar = \"BAR only\"\n");
    lane.plan("1. do it\n- case seen (run): x\n");
    lane.commit();
    lane.answer("lane", "accept");
    let (code, err) = review_of(&lane);
    assert_eq!(code, 1, "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("needs a smoke claim"),
        "{err}"
    );
    lane.claim("echo case seen\n");
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let sql = "SELECT payload_json->'evidence_files'->0->>'sha256' FROM events
                 WHERE payload_json->>'check' = 'smoke'";
    let hash: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
    let store = lane.dir.path().join("evidence/sha256");
    std::fs::remove_file(store.join(&hash[..2]).join(&hash)).unwrap();
    assert_ne!(review_of(&lane).0, 0);
    assert_eq!(lane.events("payload_json->>'check' = 'review'"), 0);

    let first = commit_lib(&lane, "a\nb\nc\n");
    lane.claim("echo case seen\n");
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lane.sessions(), 2);
    let prompt = &lane.prompts("# Review and merge verdict")[0];
    let flat: String = prompt.split_whitespace().collect();
    for shown in [
        "BAR only",
        "## The smoke this commit is judged on",
        "## Findings only the owner settles",
    ] {
        assert!(prompt.contains(shown), "{shown}: {prompt}");
    }
    assert!(flat.contains(r#""id":"seen","shown":"run""#), "{prompt}");
    let review = lane.events("payload_json->>'check' = 'review'");
    let verdict = newest(&lane, "merge_verdict");
    assert_eq!(
        (&verdict["decision"], &verdict["after_review"]),
        (&json!("yes"), &json!(false))
    );
    assert_eq!(verdict["session"], Value::Null);
    assert_eq!(lane.handoff().0, 0);
    assert!(steps(&lane.verify()).iter().all(|s| s.2));
    assert_eq!(lane.events("payload_json->>'check' = 'review'"), review);

    let second = commit_lib(&lane, "a\nb\nd\n");
    lane.claim("echo case seen\n");
    assert_eq!(
        lane.run("lane", &["check", "run", "diff", "--work", "1"]).0,
        0
    );
    let (code, err) = lane.run("lane", &["check", "run", "verdict", "--work", "1"]);
    assert_eq!(code, 1, "{err}");
    assert!(
        err["message"].as_str().unwrap().contains("complete review"),
        "{err}"
    );
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.sessions(), 2);
    assert_eq!(lane.review()["carried_by"], "after_review");
    assert_eq!(lane.review()["code_lines_after_review"], 2);
    let verdict = newest(&lane, "merge_verdict");
    assert_eq!(
        (&verdict["head_sha"], &verdict["after_review"]),
        (&json!(second), &json!(true))
    );
    let why = format!("Reviewed at {first}, which said yes; commits after it are not rechecked");
    assert!(
        verdict["why"].as_str().unwrap().starts_with(&why),
        "{verdict}"
    );
    assert_eq!(lane.handoff().0, 0);
}

/// Lane `l`'s fake Claude plays `runs` from now on.
fn script(l: &Lane, runs: &Value) {
    let script = json!({"version": "1 (fake)", "runs": runs}).to_string();
    std::fs::write(l.dir.path().join("bin/claude.json"), script).unwrap();
}

/// Lane `l`'s review finding titled `title`.
fn titled(l: &Lane, title: &str) -> Value {
    let mut found = l.findings().into_iter();
    let found = found.find(|f| f["title"] == title && f["check"] == "review");
    found.unwrap()
}

/// The key a ruling names finding `f` by.
fn key(f: &Value) -> String {
    format!(
        "{}/{}",
        f["check_event_id"],
        f["finding_key"].as_str().unwrap()
    )
}

/// `runs` with the recheck ruling `verdict` on each of `found` and deciding
/// `decision`.
fn recheck(l: &Lane, runs: &Value, found: &[Value], verdict: &str, decision: &str) {
    let rulings: Vec<_> = found
        .iter()
        .map(|f| json!({"key": key(f), "verdict": verdict, "why": "lib.rs:2 answers it"}))
        .collect();
    let said = json!({"rulings": rulings, "decision": decision, "why": "w", "proven": ["p"],
        "not_proven": []});
    let mut runs = runs.clone();
    let recheck = says("# Recheck the fix", said);
    runs.as_array_mut().unwrap().insert(0, recheck);
    script(l, &runs);
}

/// Lane `l` defers finding `f`: the exit code.
fn defer_one(l: &Lane, f: &Value) -> i32 {
    deferral(l, f).0
}

/// Lane `l` defers finding `f`: the exit code and the output.
fn deferral(l: &Lane, f: &Value) -> (i32, Value) {
    let event = f["check_event_id"].to_string();
    let key = f["finding_key"].as_str().unwrap();
    let args = ["finding", "waive", &event, key, "--kind", "deferred"];
    let args = [&args[..], &["--ref", "recheck", "--reason", "r"]].concat();
    l.run("lane", &args)
}

/// A commit on main with `file`, merged into the lane's branch.
fn merge_main(l: &Lane, file: &str) {
    git(&l.wt, &["checkout", "-q", "main"], &[]);
    git(&l.wt, &["add", file], &[(file, b"MAIN\n")]);
    git(&l.wt, &["commit", "-qm", "m"], &[]);
    let main = ["update-ref", "refs/remotes/origin/main", "HEAD"];
    git(&l.wt, &main, &[]);
    git(&l.wt, &["checkout", "-q", "feat"], &[]);
    git(&l.wt, &["merge", "-q", "--no-edit", "main"], &[]);
}

/// A lean1 review that says no with a blocking risk gets one fix and one
/// recheck: verify stops at the review saying so, the lane cannot defer the
/// risk before the recheck, and the recheck, shown only the diff since the
/// review and that risk, rules it fixed and says yes: three sessions in all.
/// An amend that keeps the tree carries the recheck, and each later commit
/// carries it with no session and the code lines since the rechecked
/// commit. An `owner:` risk ruled fixed does not hold the lane, but the
/// ready handoff names it for the owner to confirm.
#[test]
fn a_lean1_fix_is_rechecked_once() {
    for title in ["r", "owner: drops a table"] {
        let runs = lean("no", risk(title), json!([]));
        let lane = claimed_in("lean1", runs.clone(), "");
        lane.plan("1. do it\n");
        lane.commit();
        lane.answer("lane", "accept");
        lane.smoke();
        let first = lane.head();
        let why = lane.verify()["stopped"]["why"].clone();
        let note = "1 finding(s) still block; the lane has had its review_rounds limit of 1 \
                    fresh reviews: one fix, then one recheck of it (rechecks)";
        assert!(why.as_str().unwrap().starts_with(note), "{why}");
        let f = titled(&lane, title);
        assert_eq!(defer_one(&lane, &f), 1);
        let fixed = commit_lib(&lane, "a\nfixed\n");
        lane.smoke();
        recheck(&lane, &runs, std::slice::from_ref(&f), "fixed", "yes");
        let out = lane.verify();
        assert_eq!(out["stopped"], Value::Null, "{out}");
        assert_eq!(lane.sessions(), 3);
        let review = lane.review();
        let row = (&review["rechecked_from"], &review["round"]);
        assert_eq!(row, (&f["check_event_id"], &Value::Null));
        assert_eq!(review["verifier"]["lens"], "recheck");
        assert_eq!(titled(&lane, title)["status"], "fixed");
        let prompt = &lane.prompts("# Recheck the fix")[0];
        assert!(
            prompt.contains(&format!("the diff from {first} to {fixed}")),
            "{prompt}"
        );
        assert!(prompt.contains(&key(&f)), "{prompt}");
        for unsaid in [
            "## What the change is for",
            "## The plan",
            "## The smoke",
            "test bar",
        ] {
            assert!(!prompt.contains(unsaid), "{unsaid}: {prompt}");
        }
        assert_eq!(lane.handoff().0, 0);
        let handoff = lane.last_handoff();
        let owner = format!("{title}: the recheck says the fix answers it: lib.rs:2 answers it");
        let hand = handoff["brief"]["check_by_hand"].to_string();
        let next = handoff["next_action"].to_string();
        let listed = (
            hand.contains(&owner),
            next.contains("for the owner to confirm"),
        );
        let want = title.starts_with("owner:");
        assert_eq!(listed, (want, want), "{handoff}");

        git(&lane.wt, &["commit", "-q", "--amend", "-m", "same"], &[]);
        lane.smoke();
        assert_eq!(lane.verify()["stopped"], Value::Null);
        let carried = lane.review()["carried_from"].clone();
        commit_lib(&lane, "a\nfixed\nmore\n");
        lane.smoke();
        assert_eq!(lane.verify()["stopped"], Value::Null);
        assert_eq!(lane.sessions(), 3);
        let review = lane.review();
        let row = (&review["carried_by"], &review["carried_from"]);
        assert_eq!(row, (&json!("after_review"), &carried));
        assert_eq!(review["code_lines_after_review"], 1);
        let why = format!("Reviewed at {fixed}, which said yes;");
        let verdict = newest(&lane, "merge_verdict");
        assert!(
            verdict["why"].as_str().unwrap().starts_with(&why),
            "{verdict}"
        );
        assert_eq!(lane.handoff().0, 0);
        commit_lib(&lane, "a\nfixed\nmore\nagain\n");
        lane.smoke();
        assert_eq!(lane.verify()["stopped"], Value::Null);
        assert_eq!(lane.review()["code_lines_after_review"], 2);
    }
}

/// What the recheck does not rule fixed stays open: one it leaves out stops
/// verify with the note to defer it, and the lane defers it; one titled
/// `owner:` it rules open stays the owner's, and the note does not say defer.
/// A disputed finding is not offered to it. An answer on a key it was not
/// offered, or with a blank why, is no answer and does not use the recheck
/// up. A recheck's no stays no, also after a merge of main, which shows it
/// the whole change; a commit after a later merge of main carries it with
/// the count of lines since in the lane's own files.
#[test]
fn a_lean1_recheck_leaves_open_what_it_does_not_rule_fixed() {
    let left = "1 finding(s) still block; the recheck left them open";
    for (title, verdict, decision) in [
        ("r", None, "yes"),
        ("owner: drops a table", Some("open"), "yes"),
        ("r", Some("fixed"), "no"),
    ] {
        let owner = title.starts_with("owner:");
        let mut found = risk(title);
        if owner {
            found.as_array_mut().unwrap().push(risk("d")[0].clone());
        }
        let runs = lean("no", found, json!([]));
        let lane = claimed_in("lean1", runs.clone(), "");
        lane.plan("1. do it\n");
        lane.commit();
        lane.answer("lane", "accept");
        lane.smoke();
        assert_eq!(lane.verify()["stopped"]["check"], "review");
        if owner {
            let d = titled(&lane, "d");
            let event = d["check_event_id"].to_string();
            let dispute = [
                "finding",
                "dispute",
                &event,
                d["finding_key"].as_str().unwrap(),
            ];
            let dispute = [&dispute[..], &["--reason", "lib.rs:1"]].concat();
            assert_eq!(lane.run("lane", &dispute).0, 0);
        }
        if decision == "no" {
            merge_main(&lane, "main.rs");
        }
        commit_lib(&lane, "a\nfixed\n");
        lane.smoke();
        let f = titled(&lane, title);
        let stray = match verdict {
            None => Some(json!({"key": "1/nope", "verdict": "fixed", "why": "w"})),
            Some("fixed") => Some(json!({"key": key(&f), "verdict": "fixed", "why": " "})),
            _ => None,
        };
        if let Some(stray) = stray {
            let said = json!({"rulings": [stray], "decision": "yes", "why": "w", "proven": [],
                "not_proven": []});
            let mut stray = runs.clone();
            stray
                .as_array_mut()
                .unwrap()
                .insert(0, says("# Recheck the fix", said));
            script(&lane, &stray);
            let out = lane.verify();
            assert_eq!(out["stopped"]["why"], "review not complete", "{out}");
        }
        let ruled = verdict.map_or(vec![], |_| vec![f.clone()]);
        recheck(&lane, &runs, &ruled, verdict.unwrap_or("fixed"), decision);
        let out = lane.verify();
        let why = out["stopped"]["why"].as_str().unwrap();
        let prompt = lane.prompts("# Recheck the fix").pop().unwrap();
        match (title, decision) {
            ("r", "yes") => {
                assert!(why.starts_with(left) && why.contains("defer each"), "{why}");
                assert_eq!(defer_one(&lane, &f), 0);
                assert_eq!(lane.verify()["stopped"], Value::Null);
                assert_eq!(lane.handoff().0, 0);
            }
            (_, "yes") => {
                let left = "2 finding(s) still block; the recheck left them open";
                assert!(why.starts_with(left) && !why.contains("defer"), "{why}");
                let shown = out["stopped"]["findings"].as_array().unwrap();
                let shown = shown.iter().find(|s| s["title"] == title).unwrap();
                assert_eq!(shown["why"], "lib.rs:2 answers it", "{out}");
                assert!(!prompt.contains(&key(&titled(&lane, "d"))), "{prompt}");
                assert_eq!(titled(&lane, title)["status"], "open");
                assert_eq!(defer_one(&lane, &f), 1);
                assert_eq!(lane.handoff().0, 1);
            }
            _ => {
                assert_eq!(why, "the verdict is not yes");
                assert_eq!(titled(&lane, title)["status"], "fixed");
                assert_eq!(lane.handoff().0, 1);
                let whole = prompt.contains("## The diff\n\n") && !prompt.contains("+MAIN");
                assert!(
                    whole && !prompt.contains("since the reviewed commit"),
                    "{prompt}"
                );
                merge_main(&lane, "later.rs");
                commit_lib(&lane, "a\nfixed\nmore\n");
                lane.smoke();
                let sessions = lane.sessions();
                let out = lane.verify();
                let why = out["stopped"]["why"].as_str().unwrap();
                assert!(
                    why.starts_with("the verdict is not yes; nobody judged "),
                    "{out}"
                );
                assert_eq!(lane.sessions(), sessions);
                let review = lane.review();
                assert_eq!(review["carried_by"], "after_review");
                assert_eq!(review["code_lines_after_review"], 1);
            }
        }
    }
}

/// lean2 stores the plan and its cases with no session, and a blocking
/// finding gets two fixes, each rechecked. A recheck that leaves it open
/// before the last stops verify at the review; after the last, verify
/// records the review's no on the head (the other blocker the owner waived
/// does not make it yes), still runs the cases step (which sends back a
/// case no smoke showed), and the lane hands off ready with the finding
/// still open, no waiver asked.
#[test]
fn a_lean2_lane_is_ready_with_what_two_rechecks_left_open() {
    let runs = lean("no", risks(&["r", "w"]), json!([]));
    let lane = claimed_in("lean2", runs.clone(), "");
    lane.plan("1. do it\n- case seen (run): x\n");
    let plan = newest(&lane, "plan_check");
    let kept = (&plan["outcome"], &plan["reason"], &plan["cases"][0]["id"]);
    assert_eq!(
        kept,
        (&json!("skipped"), &json!("no_session"), &json!("seen"))
    );
    assert_eq!(lane.sessions(), 0);
    lane.commit();
    lane.claim("echo case seen\n");
    let why = lane.verify()["stopped"]["why"].clone();
    let note = "2 finding(s) still block; fix what holds and verify, which rechecks the fix \
                (0 of 2 rechecks used)";
    assert!(why.as_str().unwrap().starts_with(note), "{why}");
    assert!(lane.prompts("# Review and merge verdict")[0].contains("The lane's plan named"));
    waive(&lane, &titled(&lane, "w"), "scope");
    let f = titled(&lane, "r");
    for (body, used) in [("a\nfix\n", 1), ("a\nfix\nagain\n", 2)] {
        commit_lib(&lane, body);
        lane.smoke();
        recheck(&lane, &runs, std::slice::from_ref(&f), "open", "no");
        let out = lane.verify();
        assert_eq!(lane.sessions(), 1 + used, "{out}");
        let why = out["stopped"]["why"].as_str().unwrap();
        match used {
            1 => assert!(why.contains("(1 of 2 rechecks used)"), "{why}"),
            // The cases step still runs after a spent no, and sends back the unshown case.
            _ => assert_eq!(out["stopped"]["check"], "cases", "{out}"),
        }
    }
    lane.claim("echo case seen\n");
    let why = lane.verify()["stopped"]["why"].clone();
    let spent = "the verdict is not yes; the lane's reviews are spent";
    assert!(why.as_str().unwrap().starts_with(spent), "{why}");
    assert_eq!(titled(&lane, "r")["blocks"], true);
    assert_eq!(newest(&lane, "merge_verdict")["decision"], "no");
    assert_eq!(lane.handoff().0, 0);
    assert_eq!(lane.events("payload_json->>'check' = 'tests'"), 0);
}

/// `runs` with the recheck ruling each `(finding, verdict)`, raising `raised` and deciding
/// `decision`.
fn recheck_raising(
    l: &Lane,
    runs: &Value,
    ruled: &[(&Value, &str)],
    raised: Value,
    decision: &str,
) {
    let rulings: Vec<_> = ruled
        .iter()
        .map(|(f, v)| json!({"key": key(f), "verdict": v, "why": "lib.rs:2"}))
        .collect();
    let said = json!({"rulings": rulings, "findings": raised, "decision": decision, "why": "w",
        "proven": ["p"], "not_proven": []});
    let mut runs = runs.clone();
    runs.as_array_mut()
        .unwrap()
        .insert(0, says("# Recheck the fix", said));
    script(l, &runs);
}

/// A blocker on lib.rs line `line` titled `title`.
fn blocker_at(title: &str, line: u64) -> Value {
    json!({"severity": "blocker", "title": title, "body": "lib.rs:2 fails on x", "path": "lib.rs",
        "line": line})
}

/// lean4 (#435): the recheck of a fix is shown the smoke and raises the fix's own bug on a line
/// the fix added, which blocks and makes its yes a no; one on a line the fix did not touch is
/// kept as a question. The lane cannot defer it; the next recheck is offered it, and when that
/// last recheck leaves it open the lane hands off ready with it open for the owner, no extra
/// round. lean3's recheck still raises nothing: an answer with findings is no answer.
#[test]
fn a_lean4_recheck_raises_the_fixs_own_bug_and_leaves_it_to_the_owner() {
    let runs = lean("no", risk("r"), json!([]));
    let lane = claimed_in("lean4", runs.clone(), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"]["check"], "review");
    let r = titled(&lane, "r");
    // A finding no recheck has ruled on is not deferred; one a recheck ruled on is refused by
    // lean4's own rule: the lane fixes it or leaves it to the owner.
    let refused = |f: &Value| {
        let (code, out) = deferral(&lane, f);
        assert_eq!(code, 1, "{out}");
        let out = out.to_string();
        let spends = "the lane fixes a review finding or leaves it open for the owner";
        match out.contains(spends) {
            true => "spends",
            false if out.contains("has not been rechecked") => "unrechecked",
            false => panic!("{out}"),
        }
    };
    assert_eq!(refused(&r), "unrechecked");
    let fix = commit_lib(&lane, "a\nfix\n");
    lane.smoke();
    let raised = json!([blocker_at("b", 2), blocker_at("o", 1)]);
    recheck_raising(&lane, &runs, &[(&r, "fixed")], raised, "yes");
    let why = lane.verify()["stopped"]["why"].clone();
    assert!(
        why.as_str().unwrap().contains("(1 of 2 rechecks used)"),
        "{why}"
    );
    let review = lane.review();
    assert_eq!(review["verdict"]["decision"], "no");
    let said = review["verdict"]["why"].as_str().unwrap();
    assert!(
        said.starts_with("It raised a blocker in the fix: b. "),
        "{said}"
    );
    let b = titled(&lane, "b");
    let o = review["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["title"] == "o");
    let o = o.unwrap();
    assert_eq!(
        (&b["severity"], &b["blocks"]),
        (&json!("blocker"), &json!(true))
    );
    assert_eq!(
        (&b["head_sha"], &review["rechecked_from"]),
        (&json!(fix), &r["check_event_id"])
    );
    let kept = (&o["severity"], &o["raised_as"], &o["outside_fix"]);
    assert_eq!(kept, (&json!("question"), &json!("blocker"), &json!(true)));
    assert_eq!(titled(&lane, "r")["status"], "fixed");
    let prompt = &lane.prompts("# Recheck the fix")[0];
    assert!(
        prompt.contains("## The smoke this commit is judged on"),
        "{prompt}"
    );
    assert_eq!(refused(&b), "unrechecked");

    commit_lib(&lane, "a\nfix\nfix2\n");
    lane.smoke();
    recheck_raising(&lane, &runs, &[(&b, "open")], json!([]), "no");
    let why = lane.verify()["stopped"]["why"].clone();
    let spent = "the verdict is not yes; the lane's reviews are spent";
    assert!(why.as_str().unwrap().starts_with(spent), "{why}");
    let prompt = &lane.prompts("# Recheck the fix")[1];
    assert!(
        prompt.contains(&key(&b)) && !prompt.contains(&key(&r)),
        "{prompt}"
    );
    assert_eq!(lane.sessions(), 3);
    assert_eq!(grants(&lane), 0);
    assert_eq!(titled(&lane, "b")["blocks"], true);
    assert_eq!(refused(&b), "spends");
    assert_eq!(lane.handoff().0, 0);
    waive(&lane, &b, "scope");
    assert_eq!(titled(&lane, "b")["blocks"], false);

    let lane = claimed_in("lean3", runs.clone(), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    lane.verify();
    let r = titled(&lane, "r");
    commit_lib(&lane, "a\nfix\n");
    lane.smoke();
    recheck_raising(
        &lane,
        &runs,
        &[(&r, "fixed")],
        json!([blocker_at("b", 2)]),
        "no",
    );
    assert_eq!(lane.verify()["stopped"]["why"], "review not complete");
    let prompt = &lane.prompts("# Recheck the fix")[0];
    assert!(!prompt.contains("## The smoke"), "{prompt}");
}

#[test]
fn a_lean6_lane_gets_one_more_recheck_and_then_a_granted_one() {
    let runs = tidied(json!([]), json!([]), risks(&["r", "w"]));
    let lane = tidy_lane(runs.clone(), "a\nb\n");
    assert_eq!(smoked(&lane)["stopped"]["check"], "review");
    let (r, w) = (titled(&lane, "r"), titled(&lane, "w"));
    let rechecks = || lane.prompts("# Recheck the fix").len();
    let fix = |n: usize| commit_lib(&lane, &format!("a\n{}", "fix\n".repeat(n)));
    let grant = |who: &str| {
        let args = [
            "check", "waive", "recheck", "--work", "1", "--reason", "one line",
        ];
        let (code, out) = lane.run(who, &args);
        (
            code,
            out["message"].as_str().unwrap_or_default().to_string(),
        )
    };
    let early = grant("orchestrator");
    assert!(early.1.contains("used 0 of its 3 rechecks"), "{early:?}");
    for n in 1..=2 {
        fix(n);
        let ruled = [(&r, "open"), (&w, if n == 1 { "fixed" } else { "open" })];
        let ruled = &ruled[..if n == 1 { 2 } else { 1 }];
        recheck_raising(&lane, &runs, ruled, json!([]), "no");
        smoked(&lane);
    }
    assert_eq!(rechecks(), 2);
    assert_eq!(lane.handoff().0, 0, "a judged commit is spent");
    let shown = |args: &[&str], field: &str| {
        let mut cmd = Command::new(BIN);
        let out = cmd.arg("--db").arg(&lane.db).args(args).output().unwrap();
        let mut out: Value = serde_json::from_slice(&out.stdout).unwrap();
        let row = &mut out["data"]["items"][0];
        assert_eq!(row["why"], "not mergeable: verdict no: w", "{args:?}");
        row[field].take()
    };
    assert_eq!(shown(&["inbox", "--json"], "state"), "needs you");
    assert_eq!(shown(&["lanes"], "lane"), "needs you");

    let third = fix(3);
    recheck(&lane, &runs, std::slice::from_ref(&r), "open", "no");
    let out = smoked(&lane);
    let prompts = lane.prompts("# Recheck the fix");
    assert_eq!(prompts.len(), 3, "{out}");
    assert!(prompts[2].contains("raise none") && !prompts[1].contains("raise none"));
    assert!(prompts[2].contains(&key(&r)) && !prompts[2].contains(&key(&w)));
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(
        why.contains("reviews are spent") && !why.contains("nobody"),
        "{why}"
    );

    let fourth = fix(4);
    let out = smoked(&lane);
    assert_eq!(rechecks(), 3, "{out}");
    let said = format!("nobody judged {fourth}: this repeats the verdict on {third}");
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.ends_with(&said), "{why}");
    let steps = out["steps"].as_array().unwrap();
    let verdict = steps.iter().find(|s| s["check"] == "verdict").unwrap();
    assert_eq!(verdict["not_judged"], said);

    assert_eq!(grant("lane").0, 1, "never its own");
    let record =
        format!("check record --work 1 --check recheck_waiver --head {fourth} --outcome ran");
    let record: Vec<_> = record.split(' ').collect();
    assert_eq!(lane.run("orchestrator", &record).0, 1, "only `check waive`");
    assert_eq!(grant("orchestrator").0, 0);
    let again = grant("owner");
    assert!(again.1.contains("used 3 of its 4 rechecks"), "{again:?}");
    script(&lane, &runs);
    assert_eq!(smoked(&lane)["stopped"]["why"], "review not complete");
    let failed = rechecks();
    recheck(&lane, &runs, std::slice::from_ref(&r), "open", "no");
    let out = smoked(&lane);
    assert_eq!(
        rechecks(),
        failed + 1,
        "one failed session is no lock: {out}"
    );
    let since = format!("the diff from {third} to {fourth}");
    assert!(lane.prompts("# Recheck the fix")[failed].contains(&since));
    let second = grant("orchestrator");
    assert!(second.1.contains("another is the owner's"), "{second:?}");
    assert_eq!(grant("owner").0, 0);
    fix(5);
    recheck(&lane, &runs, std::slice::from_ref(&r), "fixed", "yes");
    let out = smoked(&lane);
    assert_eq!(out["stopped"], Value::Null, "{out}");
    let none = grant("owner");
    assert!(none.1.contains("no finding blocks"), "{none:?}");
}

#[test]
fn the_last_recheck_sees_the_smoke_and_its_no_stands() {
    for (decision, left_out) in [("yes", false), ("no", false), ("no", true)] {
        let titles = if left_out { &["r", "w"][..] } else { &["r"] };
        let runs = tidied(json!([]), json!([]), risks(titles));
        let lane = tidy_lane(runs.clone(), "a\nb\n");
        smoked(&lane);
        let r = titled(&lane, "r");
        for n in 1..=2 {
            commit_lib(&lane, &format!("a\n{}", "fix\n".repeat(n)));
            recheck_raising(&lane, &runs, &[(&r, "open")], json!([]), "no");
            let why = smoked(&lane)["stopped"]["why"].clone();
            let next = why
                .as_str()
                .unwrap()
                .contains("one more fix is still rechecked");
            assert_eq!(next, n == 2, "{why}");
        }
        commit_lib(&lane, "a\nfix\nfix\nfix\n");
        recheck(&lane, &runs, std::slice::from_ref(&r), "fixed", decision);
        let out = smoked(&lane);
        let prompt = &lane.prompts("# Recheck the fix")[2];
        assert!(prompt.contains("## The smoke this commit is judged on"));
        assert_eq!(titled(&lane, "r")["status"], "fixed");
        assert_eq!(
            newest(&lane, "merge_verdict")["decision"],
            decision,
            "{out}"
        );
        if left_out {
            waive(&lane, &titled(&lane, "w"), "scope");
            assert_eq!(smoked(&lane)["stopped"], Value::Null, "its no was about w");
        }
    }
}

/// #365: a commit whose only change since the reviewed one is a merge of main, a conflict resolved
/// in the lane's file, is rechecked while a finding blocks, shown only what the merge changed in the
/// lane's files (one it gave up for main's version too), and uses no recheck; a blocker on main's
/// line is a question. A fix in the merge commit, outside a conflict, or in a commit beside it uses
/// one and is shown the whole change; with both used, a merge starts no session and carries its count of lines in the lane's
/// files.
#[test]
fn a_merge_of_main_uses_no_recheck_on_lean4() {
    let runs = lean("no", risk("r"), json!([]));
    let lane = claimed_in("lean4", runs.clone(), "");
    lane.plan("1. do it\n");
    git(&lane.wt, &["add", "own.rs"], &[("own.rs", b"LANE\n")]);
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"]["check"], "review");
    let first = lane.head();
    let r = titled(&lane, "r");
    let raised = json!([blocker_at("m", 2)]);
    recheck_raising(&lane, &runs, &[(&r, "open")], raised, "no");
    let conflict = |main: &str, other: &str, resolved: &str| {
        git(&lane.wt, &["checkout", "-q", "main"], &[]);
        let files = [
            ("lib.rs", main.as_bytes()),
            (other, b"OTHER\n"),
            ("own.rs", b"THEIRS\n"),
        ];
        git(&lane.wt, &["add", other, "own.rs"], &files);
        git(&lane.wt, &["commit", "-qam", "m"], &[]);
        let main = ["update-ref", "refs/remotes/origin/main", "HEAD"];
        git(&lane.wt, &main, &[]);
        git(&lane.wt, &["checkout", "-q", "feat"], &[]);
        let mut merge = Command::new("git");
        merge.arg("-C").arg(&lane.wt);
        merge.args(["-c", "user.name=t", "-c", "user.email=t@t", "merge", "main"]);
        let out = String::from_utf8(merge.output().unwrap().stdout).unwrap();
        assert!(out.contains("CONFLICT"), "{out}");
        let _ = std::fs::write(lane.wt.join("own.rs"), "THEIRS\n");
        commit_lib(&lane, resolved);
        lane.smoke();
    };
    let used = |n: i64| {
        let why = lane.verify()["stopped"]["why"].clone();
        let used = format!("({n} of 2 rechecks used)");
        assert!(why.as_str().unwrap().contains(&used), "{why}");
        lane.prompts("# Recheck the fix").pop().unwrap()
    };

    conflict("a\nMAIN\n", "other.rs", "a\nMAIN\nb\n");
    let prompt = used(0);
    let shown = prompt.contains("a merge of the base branch") && prompt.contains("\n+MAIN\n");
    assert!(shown && !prompt.contains("OTHER"), "{prompt}");
    assert!(prompt.contains("\n-LANE\n+THEIRS\n"), "{prompt}");
    let m = titled(&lane, "m");
    assert_eq!(
        (&m["severity"], &m["blocks"]),
        (&json!("question"), &json!(false))
    );
    recheck_raising(&lane, &runs, &[(&r, "open")], json!([]), "no");
    let review = lane.review();
    let row = (&review["base_merge"], &review["reviewed_since"]);
    assert_eq!(row, (&json!(true), &json!(first)));

    merge_main(&lane, "main.rs");
    let fix: &[(&str, &[u8])] = &[("lib.rs", b"a\nMAIN\nb\nfix\n")];
    git(&lane.wt, &["commit", "-qa", "--amend", "-m", "merge"], fix);
    lane.smoke();
    let prompt = used(1);
    assert!(prompt.contains("## The diff\n\n"), "{prompt}");
    assert_eq!(lane.review()["base_merge"], Value::Null);

    commit_lib(&lane, "a\nMAIN\nb\nfix2\n");
    merge_main(&lane, "more.rs");
    lane.smoke();
    lane.verify();
    assert_eq!(lane.review()["base_merge"], Value::Null);
    let sessions = lane.sessions();
    conflict("a\nMAIN2\n", "later.rs", "a\nMAIN2\nb\nfix2\n");
    let why = lane.verify()["stopped"]["why"].clone();
    let spent = "the verdict is not yes; the lane's reviews are spent";
    assert!(why.as_str().unwrap().starts_with(spent), "{why}");
    assert_eq!(lane.sessions(), sessions);
    assert_eq!(lane.review()["code_lines_after_review"], 2);
}

/// The base branch's REVIEW.md (#270) reaches the review: its notes are in the prompt, the files
/// its `skip` names leave the prompt's files and diff but still count as code, and nits past
/// `max_nits` are dropped, the first kept. The lane's own edit of it changes nothing; under a new
/// one on the base the review is not replayed (lean4's one round carries it instead).
#[test]
fn review_md_on_the_base_shows_notes_skips_paths_and_caps_nits() {
    let nit = |t: &str| {
        json!({"severity": "nit", "title": t, "body": "b", "path": "lib.rs", "line": null,
            "kind": "comment"})
    };
    let runs = lean("yes", json!([nit("n1"), nit("n2"), nit("n3")]), json!([]));
    let lane = claimed_in("lean4", runs, "");
    let notes =
        "+++\nskip = [\"gen/**\"]\nmax_nits = 2\n+++\nFailure here: it loses an annotation.\n";
    git(
        &lane.wt,
        &["add", "REVIEW.md"],
        &[("REVIEW.md", notes.as_bytes())],
    );
    git(&lane.wt, &["commit", "-qm", "notes"], &[]);
    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    lane.plan("1. do it\n");
    let files: &[(&str, &[u8])] = &[
        ("lib.rs", b"a\nb\n"),
        ("gen/x.rs", b"x\ny\nz\n"),
        ("REVIEW.md", b"No skips.\n"),
    ];
    git(&lane.wt, &["add", "."], files);
    git(&lane.wt, &["commit", "-qm", "feat"], &[]);
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let prompt = &lane.prompts("# Review and merge verdict")[0];
    for shown in [
        "## This repo's review notes",
        "it loses an annotation",
        "At most 2 nits are kept",
        "lib.rs",
    ] {
        assert!(prompt.contains(shown), "{shown}: {prompt}");
    }
    assert!(!prompt.contains("gen/x.rs"), "{prompt}");
    assert_eq!(newest(&lane, "diff")["code_lines"], 4);
    let nits: Vec<_> = lane.findings().iter().map(|f| f["title"].clone()).collect();
    assert_eq!(nits, [json!("n1"), json!("n2")]);

    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    let notes = notes.replace("max_nits = 2", "max_nits = 1");
    git(
        &lane.wt,
        &["add", "REVIEW.md"],
        &[("REVIEW.md", notes.as_bytes())],
    );
    git(&lane.wt, &["commit", "-qm", "notes"], &[]);
    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    let out = lane.verify();
    assert_eq!(steps(&out)[1], ("review".into(), true, false), "{out}");
    assert_eq!(lane.review()["carried_by"], "after_review");
}

/// lean5's reviewer runs Opus 5.6 at high effort, lean4's Opus 5.5 at xhigh and lean3's at the
/// CLI's default, each with no user CLAUDE.md (`--safe-mode`), and the review's row records both.
#[test]
fn a_review_runs_its_pipelines_model_and_effort_and_records_them() {
    for (pipeline, model, effort) in [
        ("lean5", "claude-opus-5-6", json!("high")),
        ("lean4", "claude-opus-5-5", json!("xhigh")),
        ("lean3", "claude-opus-5-5", Value::Null),
    ] {
        let lane = claimed_in(pipeline, lean("yes", json!([]), json!([])), "");
        lane.plan("1. do it\n");
        lane.commit();
        lane.smoke();
        let (code, out) = review_of(&lane);
        assert_eq!(code, 0, "{out}");
        let log = std::fs::read_to_string(lane.dir.path().join("bin/claude.log")).unwrap();
        let call: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        let args: Vec<_> = call["args"].as_array().unwrap().iter().collect();
        let asked = |flag: &str| {
            let at = args.iter().position(|a| *a == flag);
            at.map_or(Value::Null, |i| args[i + 1].clone())
        };
        assert_eq!(asked("--model"), model, "{pipeline}");
        assert_eq!(asked("--effort"), effort, "{pipeline}");
        assert!(args.iter().any(|a| *a == "--safe-mode"), "{pipeline}");
        let row = &lane.review()["lenses"][0];
        assert_eq!((&row["model"], &row["effort"]), (&json!(model), &effort));
    }
}

/// With `CHAPERONE_CLAUDE_ACCOUNTS`, the review's Claude runs on the first
/// account no lane holds a live lease on or stopped on `rate_limit` on
/// (until a lane is claimed onto it again), and its usage names that
/// account.
#[test]
fn a_review_runs_on_an_account_no_lane_is_building_on() {
    for (case, dir) in [
        ("work leased", "/b"),
        ("both leased", "/keep"),
        ("work spent", "/keep"),
        ("work back", "/a"),
    ] {
        let lane = claimed_in("lean4", lean("yes", json!([]), json!([])), "");
        assert_eq!(lane.run("other", &["work", "create", "--title", "u"]).0, 0);
        let claim = |who, work, account| {
            let claim = ["work", "claim", work, "--account", account];
            assert_eq!(lane.run(who, &claim).0, 0, "{case}");
        };
        claim("other", "2", "work");
        match case {
            "both leased" => claim("lane", "1", "personal"),
            "work spent" | "work back" => {
                let stop =
                    "attention record --work 2 --type stopped --by orchestrator --note rate_limit";
                assert_eq!(lane.run("other", &stop.split(' ').collect::<Vec<_>>()).0, 0);
                claim("other", "2", "personal");
                if case == "work back" {
                    assert_eq!(lane.run("third", &["work", "create", "--title", "v"]).0, 0);
                    claim("third", "3", "work");
                    assert_eq!(lane.run("third", &["work", "release", "3"]).0, 0);
                }
            }
            _ => {}
        }
        let bin = lane.dir.path().join("bin");
        std::fs::rename(bin.join("claude"), bin.join("agent")).unwrap();
        std::fs::rename(bin.join("claude.json"), bin.join("agent.json")).unwrap();
        let log = bin.join("config.log");
        let wrapper = format!(
            "#!/bin/sh\necho \"$CLAUDE_CONFIG_DIR\" >> {}\nexec {} \"$@\"\n",
            log.display(),
            bin.join("agent").display()
        );
        std::fs::write(bin.join("claude"), wrapper).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(bin.join("claude"), mode).unwrap();
        lane.plan("1. do it\n");
        lane.commit();
        lane.smoke();
        let diff = ["check", "run", "diff", "--work", "1"];
        assert_eq!(lane.run("lane", &diff).0, 0);
        let review = ["check", "run", "review", "--work", "1"];
        let root = lane.dir.path().to_str().unwrap();
        for dir in ["a", "b"] {
            std::fs::create_dir(lane.dir.path().join(dir)).unwrap();
        }
        let list = format!("work={root}/a,personal={root}/b");
        for (bad, says) in [
            (list.replace(',', ", "), "entry 2 is not name=path"),
            (format!("{list},work={root}/bin"), "entry 3 lists work a"),
            ("work=a".into(), "entry 1 (work) is not the absolute path"),
            (format!("{list}/gone"), "entry 2 (personal) is not"),
            (format!("work={root}/bin/agent.json"), "entry 1 (work) is"),
            (format!("{root}/a"), "entry 1 is not name=path"),
        ] {
            let bad = [("CHAPERONE_CLAUDE_ACCOUNTS", bad.as_str())];
            let (code, err) = lane.run_env("lane", &review, &bad);
            assert_ne!(code, 0, "{err}");
            let message = err["message"].as_str().unwrap();
            assert!(message.contains(says), "{says}: {message}");
            assert!(!message.contains(root), "{message}");
        }
        assert!(!log.exists());
        let env = [
            ("CHAPERONE_CLAUDE_ACCOUNTS", list.as_str()),
            ("CLAUDE_CONFIG_DIR", "/keep"),
        ];
        let (code, out) = lane.run_env("lane", &review, &env);
        assert_eq!(code, 0, "{out}");
        let dirs = std::fs::read_to_string(&log).unwrap().replace(root, "");
        assert!(
            !dirs.is_empty() && dirs.lines().all(|l| l == dir),
            "{case}: {dirs}"
        );
        let named =
            lane.events("kind = 'usage.reported' AND payload_json->>'account' = 'personal'");
        assert_eq!(named > 0, dir == "/b", "{case}");
        let named = lane.events("kind = 'usage.reported' AND payload_json->>'account' = 'work'");
        assert_eq!(named > 0, dir == "/a", "{case}");
    }
}

fn listed(accounts: &[(&str, Value)]) -> (Lane, String) {
    let lane = claimed_in("lean4", lean("yes", json!([]), json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    let diff = ["check", "run", "diff", "--work", "1"];
    assert_eq!(lane.run("lane", &diff).0, 0);
    let bin = lane.dir.path().join("bin");
    let mut list = Vec::new();
    for (name, run) in accounts {
        let program = bin.join(name);
        let fake = Path::new(BIN).with_file_name("chaperone-fake");
        std::os::unix::fs::symlink(fake, &program).unwrap();
        let script = json!({"version": format!("1 ({name})"), "runs": [run]}).to_string();
        std::fs::write(bin.join(format!("{name}.json")), script).unwrap();
        list.push(format!("{name}={}", program.display()));
    }
    (lane, list.join(","))
}

fn ended(id: &str, text: &str) -> Value {
    let usage = json!({"m": {"inputTokens": 3, "cacheReadInputTokens": 0,
        "cacheCreationInputTokens": 0, "outputTokens": 4}});
    let result = json!({"type": "result", "subtype": "success", "is_error": true, "result": text,
        "session_id": id, "modelUsage": usage});
    json!({"when": "", "stdout": result.to_string(), "exit": 1})
}

fn answers(id: &str) -> Value {
    let said = json!({"findings": [], "decision": "yes", "why": "w", "proven": ["p"],
        "not_proven": []});
    let result = json!({"type": "result", "subtype": "success", "is_error": false,
        "structured_output": said, "session_id": id});
    json!({"when": "", "stdout": result.to_string()})
}

const SPENT: &str = "You've hit your session limit · resets 3:45pm";

fn calls(l: &Lane, account: &str) -> Vec<Value> {
    let log = l.dir.path().join(format!("bin/{account}.log"));
    let log = std::fs::read_to_string(log).unwrap_or_default();
    let calls = log.lines().map(|c| serde_json::from_str(c).unwrap());
    calls.collect()
}

fn spent_on(l: &Lane) -> Value {
    let conn = rusqlite::Connection::open(&l.db).unwrap();
    let sql = "SELECT json_group_array(json_array(payload_json->>'account',
                 payload_json->>'session_id', payload_json->>'output')) FROM events
               WHERE kind = 'usage.reported' AND payload_json->>'phase' = 'review'";
    let rows: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
    serde_json::from_str(&rows).unwrap()
}

#[test]
fn a_used_up_stop_outlives_the_rulings_and_names_a_dispute() {
    let all = "every listed Claude account is used up (one, two); the last one said: ";
    let risk = json!({"findings": [{"severity": "risk", "title": "r", "body": "b",
        "path": "lib.rs", "line": null}]});
    let lane = lane(claude(risk.clone(), json!([])));
    lane.answer("lane", "accept");
    lane.smoke();
    let bin = lane.dir.path().join("bin");
    let accounts = ["one", "two"].map(|name| {
        let fake = Path::new(BIN).with_file_name("chaperone-fake");
        std::os::unix::fs::symlink(fake, bin.join(name)).unwrap();
        format!("{name}={}", bin.join(name).display())
    });
    let play = |runs: Value| {
        for name in ["one", "two"] {
            let script = json!({"version": "1", "runs": runs}).to_string();
            std::fs::write(bin.join(format!("{name}.json")), script).unwrap();
        }
    };
    let list = accounts.join(",");
    let verify = || {
        let env = [("CHAPERONE_CLAUDE_ACCOUNTS", list.as_str())];
        let (code, out) = lane.run_env("lane", &["verify", "--work", "1"], &env);
        assert_eq!(code, 0, "{out}");
        out["stopped"]["why"].as_str().unwrap().to_string()
    };
    play(claude(risk.clone(), json!([])));
    let why = verify();
    assert!(why.starts_with("1 finding(s) still block"), "{why}");
    assert!(!why.contains(all), "{why}");

    let f = titled(&lane, "r");
    let (event, found) = (f["check_event_id"].to_string(), f["finding_key"].clone());
    let dispute = ["finding", "dispute", &event, found.as_str().unwrap()];
    let dispute = [&dispute[..], &["--reason", "lib.rs:1"]].concat();
    assert_eq!(lane.run("lane", &dispute).0, 0);
    play(json!([ended("s1", SPENT)]));
    let why = verify();
    assert!(why.starts_with("1 finding(s) still block"), "{why}");
    assert!(why.contains(all), "{why}");

    commit_lib(&lane, "a\nc\n");
    lane.smoke();
    let ruling = json!([{"key": found, "verdict": "verified", "why": "lib.rs:2"}]);
    let mut runs = claude(risk.clone(), ruling);
    let mut design = ended("s2", SPENT);
    design["when"] = json!("# Review: design and tests");
    runs.as_array_mut().unwrap().insert(0, design);
    play(runs);
    let why = verify();
    assert_eq!(
        lane.events("kind = 'finding.updated' AND payload_json LIKE '%verified%'"),
        1
    );
    assert!(why.contains(all), "{why}");
}

const REVIEW: [&str; 5] = ["check", "run", "review", "--work", "1"];

#[test]
fn a_review_moves_to_the_next_account_when_one_is_used_up() {
    let (lane, list) = listed(&[
        ("personal", answers("s2")),
        ("work", ended("s1", SPENT)),
        ("third", answers("s3")),
    ]);
    let claim = ["work", "claim", "1", "--account", "personal"];
    assert_eq!(lane.run("lane", &claim).0, 0);
    let list = list.split(",third").next().unwrap();
    let env = [("CHAPERONE_CLAUDE_ACCOUNTS", list)];
    let (code, out) = lane.run_env("lane", &REVIEW, &env);
    assert_eq!(code, 0, "{out}");
    let review = lane.review();
    assert_eq!(review["complete"], true, "{review}");
    let (first, second) = (calls(&lane, "work"), calls(&lane, "personal"));
    assert_eq!((first.len(), second.len()), (1, 1));
    for same in ["args", "prompt", "cwd", "env"] {
        assert_eq!(first[0][same], second[0][same], "{same}");
    }
    let row = &review["lenses"][0];
    assert_eq!(row["bin"], "personal");
    assert_eq!(row["version"], "1 (personal)");
    assert_eq!(row["used_up"][0]["account"], "work");
    assert_eq!(row["used_up"][0]["error"], SPENT);
    let want = json!([["work", "s1", 4], ["personal", "s2", null]]);
    assert_eq!(spent_on(&lane), want);
    assert_eq!(lane.events("payload_json->>'type' = 'stopped'"), 0);
}

#[test]
fn a_lane_stops_when_every_account_is_used_up() {
    let bare = json!({"when": "", "stderr": format!("{SPENT}\n"), "exit": 1});
    let (lane, list) = listed(&[("one", ended("s1", SPENT)), ("two", bare)]);
    let env = [("CHAPERONE_CLAUDE_ACCOUNTS", list.as_str())];
    let (_, out) = lane.run_env("lane", &["verify", "--work", "1"], &env);
    let all =
        format!("every listed Claude account is used up (one, two); the last one said: {SPENT}");
    let stopped = json!({"check": "review", "why": format!("review not complete: {all}")});
    assert_eq!(out["stopped"], stopped);
    assert_eq!(
        (calls(&lane, "one").len(), calls(&lane, "two").len()),
        (1, 1)
    );
    let spent = spent_on(&lane);
    assert_eq!(spent[0], json!(["one", "s1", 4]));
    assert_eq!(
        (&spent[1][0], spent[1][1].is_string()),
        (&json!("two"), true)
    );
    let inbox = Command::new(BIN)
        .arg("--db")
        .arg(&lane.db)
        .args(["inbox", "--json"])
        .env("CHAPERONE_SLOT_DIR", lane.dir.path().join("slots"))
        .output()
        .unwrap();
    let inbox: Value = serde_json::from_slice(&inbox.stdout).unwrap();
    let rows = inbox["data"]["items"].as_array().unwrap();
    let row = rows.iter().find(|r| r["work_id"] == 1).unwrap();
    assert_eq!(
        (&row["state"], &row["why"]),
        (&json!("stopped"), &json!(all))
    );
}

fn uses(lane: &Lane, account: &str, used: u8) {
    let path = lane.dir.path().join(format!("bin/{account}.json"));
    let mut script: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    script["usage"] = json!(format!(
        "Current week (all models): {used}% used · resets {} at 7pm (UTC)",
        common::in_days(3)
    ));
    std::fs::write(path, script.to_string()).unwrap();
}

#[test]
fn a_review_starts_no_session_on_an_account_at_the_limit() {
    let (lane, list) = listed(&[("one", answers("s1")), ("two", answers("s2"))]);
    uses(&lane, "one", 98);
    uses(&lane, "two", 97);
    let env = [("CHAPERONE_CLAUDE_ACCOUNTS", list.as_str())];
    let (code, out) = lane.run_env("lane", &REVIEW, &env);
    assert_eq!(code, 0, "{out}");
    let ran = (calls(&lane, "one").len(), calls(&lane, "two").len());
    assert_eq!(ran, (0, 1));
    let row = &lane.review()["lenses"][0];
    assert_eq!((&row["bin"], &row["ran"]), (&json!("two"), &json!(true)));
    assert_eq!(row["used_up"][0]["account"], "one");
    assert_eq!(spent_on(&lane), json!([["two", "s2", null]]));
}

#[test]
fn a_review_waits_when_no_account_has_room_and_records_no_result() {
    let (lane, list) = listed(&[("one", answers("s1")), ("two", answers("s2"))]);
    uses(&lane, "one", 90);
    uses(&lane, "two", 98);
    let limit = lane.db.with_file_name("plans.toml");
    std::fs::write(&limit, "machine = 'm'\nclaude_limit = 90\n").unwrap();
    let env = [("CHAPERONE_CLAUDE_ACCOUNTS", list.as_str())];
    let verify = || lane.run_env("lane", &["verify", "--work", "1"], &env).1;
    let out = verify();
    assert_eq!(out["stopped"]["check"], "review");
    let why = out["stopped"]["why"].as_str().unwrap();
    for part in [
        "every listed Claude account is used up (one: week at 90% used, resets at ",
        "; two: week at 98% used, ",
        "nothing ran: run it again after 20",
    ] {
        assert!(why.contains(part), "{part}: {why}");
    }
    let reviews = "kind = 'check.finished' AND payload_json->>'check' = 'review'";
    assert_eq!(lane.events(reviews), 0);
    let inbox = || {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&lane.db)
            .arg("inbox")
            .env("CHAPERONE_SLOT_DIR", lane.dir.path().join("slots"))
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let text = inbox();
    let rows: Vec<&str> = text
        .lines()
        .filter(|l| !l.contains("looked after"))
        .collect();
    assert_eq!(rows.len(), 2, "{text}");
    for (row, name) in rows.iter().zip(["one", "two"]) {
        let starts = format!("account full  Claude account {name}  week at ");
        assert!(row.starts_with(&starts), "{text}");
        assert!(row.contains("the check of 1 lane(s) wait"), "{text}");
    }

    let past = why.rsplit_once(" 20").unwrap().0.to_string() + " 2026-01-01T00:00:00Z";
    let stop = ["attention", "record", "--work", "1", "--type", "stopped"];
    let stop = [&stop[..], &["--by", "orchestrator", "--note", &past]].concat();
    assert_eq!(lane.run("lane", &stop).0, 0);
    let text = inbox();
    assert!(text.contains("the check of 0 lane(s)"), "{text}");
    assert!(text.lines().any(|l| l.starts_with("stopped  ")), "{text}");

    std::fs::remove_file(limit).unwrap();
    assert_ne!(verify()["stopped"]["check"], "review");
    assert_eq!(calls(&lane, "one").len(), 1);
}

#[test]
fn an_account_that_fills_during_a_review_gets_no_more_sessions() {
    let risk = json!({"findings": [{"severity": "risk", "title": "r", "body": "b",
        "path": "lib.rs", "line": null}]});
    let lane = lane(claude(risk, json!([])));
    lane.answer("lane", "accept");
    lane.smoke();
    let bin = lane.dir.path().join("bin");
    std::fs::rename(bin.join("claude"), bin.join("agent")).unwrap();
    std::fs::rename(bin.join("claude.json"), bin.join("agent.json")).unwrap();
    let wrapper = format!(
        "#!/bin/sh\ncd {root}\nfor a; do :; done\n\
         if [ \"$a\" = /usage ]; then\n\
         used=$(cat used 2>/dev/null || echo 10)\n\
         echo \"Current week (all models): $used% used\"; exit\nfi\n\
         [ \"$a\" = --version ] && exec bin/agent --version\n\
         echo 98 > used\nsed -i.bak 's/\"tried_at\":[0-9]*/\"tried_at\":0/' {home}/claude-usage/*.json\n\
         exec bin/agent \"$@\"\n",
        root = lane.dir.path().display(),
        home = lane.db.parent().unwrap().display(),
    );
    std::fs::write(bin.join("claude"), wrapper).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(bin.join("claude"), mode).unwrap();
    let (_, out) = lane.run_env("lane", &["verify", "--work", "1"], &[]);
    let review = lane.review();
    assert_eq!(review["complete"], false, "{out}");
    let error = review["verifier"]["error"].as_str().unwrap();
    assert!(error.contains("week at 98% used"), "{error}");
}

/// The texts are of code.claude.com/docs/en/errors, "Usage limits".
#[test]
fn no_other_failure_moves_a_review() {
    let busy = "API Error: Request rejected (429) · this may be a temporary capacity issue.";
    let throttled = "API Error: Server is temporarily limiting requests (not your usage limit)";
    let gone = ended("s1", SPENT);
    for (case, first, alone, error) in [
        ("429", ended("s1", busy), false, busy),
        ("throttle", ended("s1", throttled), false, throttled),
        ("alone", gone.clone(), true, SPENT),
        ("missing", gone, false, "Claude account two did not start: "),
    ] {
        let (lane, mut list) = listed(&[("one", first), ("two", answers("s2"))]);
        if alone {
            list = list.split(',').next().unwrap().into();
        }
        if case == "missing" {
            std::fs::write(lane.dir.path().join("bin/two.json"), "").unwrap();
        }
        let env = [("CHAPERONE_CLAUDE_ACCOUNTS", list.as_str())];
        let (code, out) = lane.run_env("lane", &REVIEW, &env);
        assert_eq!(code, 0, "{case}: {out}");
        assert!(calls(&lane, "two").is_empty(), "{case}");
        let review = lane.review();
        assert_eq!(review["complete"], false, "{case}");
        let said = review["lenses"][0]["error"].as_str().unwrap();
        let want = match case {
            "missing" => error.into(),
            _ => format!("the session failed (success): {error}"),
        };
        assert!(said.starts_with(&want), "{case}: {said}");
        assert_eq!(
            lane.events("payload_json->>'type' = 'stopped'"),
            0,
            "{case}"
        );
    }
}

#[test]
fn the_callers_own_login_is_tried_once() {
    let (lane, list) = listed(&[("work", answers("s2"))]);
    let bin = lane.dir.path().join("bin");
    let script = json!({"version": "1", "runs": [ended("s1", SPENT)]}).to_string();
    std::fs::write(bin.join("claude.json"), script).unwrap();
    assert_eq!(lane.run("other", &["work", "create", "--title", "u"]).0, 0);
    for (who, work, account) in [("lane", "1", "personal"), ("other", "2", "work")] {
        let claim = ["work", "claim", work, "--account", account];
        assert_eq!(lane.run(who, &claim).0, 0);
    }
    let before = calls(&lane, "claude").len();
    let list = format!("{list},personal={}", bin.join("claude").display());
    let env = [("CHAPERONE_CLAUDE_ACCOUNTS", list.as_str())];
    let (code, out) = lane.run_env("lane", &REVIEW, &env);
    assert_eq!(code, 0, "{out}");
    assert_eq!(calls(&lane, "claude").len(), before + 1);
    let want = json!([["personal", "s1", 4], ["work", "s2", null]]);
    assert_eq!(spent_on(&lane), want);
}

/// Makes `profile` lane `l`'s base profile, before the lane commits.
fn base_profile(l: &Lane, profile: &str) {
    git(&l.wt, &["checkout", "-q", "main"], &[]);
    let files: &[(&str, &[u8])] = &[(".chaperone/profile.toml", profile.as_bytes())];
    git(&l.wt, &["commit", "-qam", "profile"], files);
    let base = ["update-ref", "refs/remotes/origin/main", "HEAD"];
    git(&l.wt, &base, &[]);
    git(&l.wt, &["checkout", "-q", "feat"], &[]);
    git(&l.wt, &["merge", "-q", "main"], &[]);
}

/// A review starts no session and writes nothing on a commit with no
/// harness diff, or whose harness tests or smoke failed, and names what
/// failed. Failed tests do not hold a commit ready takes without them: one
/// that changes no code, or on a pipeline with no tests gate.
#[test]
fn a_commit_that_cannot_pass_gets_no_review_session() {
    for (pipeline, check, code, holds) in [
        ("lean4", "tests", true, true),
        ("lean4", "tests", false, false),
        ("v21", "tests", true, false),
        ("v21", "smoke", true, true),
    ] {
        let lane = claimed_in(pipeline, lean("yes", json!([]), json!([])), "");
        let profile = format!("[{check}]\ncommands = [[\"test\", \"!\", \"-f\", \"docs/fail\"]]\n");
        base_profile(&lane, &profile);
        lane.plan("1. do it\n");
        if pipeline == "v21" {
            lane.answer("lane", "accept");
        }
        git(&lane.wt, &["add", "docs"], &[("docs/fail", b"x\n")]);
        let files: &[(&str, &[u8])] = &[("lib.rs", b"a\nb\n")];
        git(
            &lane.wt,
            &["commit", "-qam", "feat"],
            if code { files } else { &[] },
        );
        lane.smoke();
        let run = |check: &str| lane.run("lane", &["check", "run", check, "--work", "1"]);
        let refused = |says: &str| {
            let before = (lane.events("1 = 1"), lane.sessions());
            let (exit, err) = run("review");
            assert_eq!((exit, &err["code"]), (1, &json!("invalid_input")), "{err}");
            assert!(err["message"].as_str().unwrap().contains(says), "{err}");
            assert_eq!((lane.events("1 = 1"), lane.sessions()), before);
        };
        refused("has no harness diff");
        assert_eq!(run("diff").0, 0);
        assert_eq!(run(check).1["payload"]["result"], "fail");
        if holds {
            let failed = format!(r#"{check} failed: ["test","!","-f","docs/fail"] exited 1"#);
            refused(&failed);
            git(&lane.wt, &["rm", "-q", "docs/fail"], &[]);
            git(&lane.wt, &["commit", "-qm", "fix"], &[]);
            lane.smoke();
        }
        let (exit, out) = review_of(&lane);
        assert_eq!(exit, 0, "{out}");
    }
}

/// lean3 runs the base profile's tests once the review leaves nothing
/// blocking, and ready needs them on the head: a failure stops verify and
/// denies ready. A later commit that changes no code carries the pass; one
/// that changes code runs them again.
#[test]
fn a_lean3_lane_runs_the_tests_on_the_ready_head() {
    let lane = claimed_in("lean3", lean("yes", json!([]), json!([])), "");
    let profile = "[tests]\ncommands = [[\"sh\", \"-c\", \"test ! -f fail\"]]\n";
    base_profile(&lane, profile);
    lane.plan("1. do it\n");
    git(&lane.wt, &["add", "fail"], &[("fail", b"x\n")]);
    lane.commit();
    let checks = |out: &Value| -> Vec<String> { steps(out).into_iter().map(|s| s.0).collect() };
    let tests_ran = || lane.events("payload_json->>'check' = 'tests'");
    lane.smoke();
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    let read = why
        .strip_prefix(r#"tests failed: ["sh","-c","test ! -f fail"] exited 1; its output: "#)
        .unwrap_or_else(|| panic!("{why}"));
    let args: Vec<_> = read.split(' ').skip(1).collect();
    let mut shown = Command::new(BIN);
    let shown = shown.arg("--db").arg(&lane.db).args(&args).output();
    let shown = String::from_utf8(shown.unwrap().stdout).unwrap();
    assert!(
        shown.starts_with(r#"$ ["sh", "-c", "test ! -f fail"]"#),
        "{shown}"
    );
    let (code, err) = lane.handoff();
    assert_eq!(
        (code, &err["details"]["gate"]),
        (1, &json!("tests_or_no_code")),
        "{err}"
    );
    git(&lane.wt, &["rm", "-q", "fail"], &[]);
    git(&lane.wt, &["commit", "-qm", "fix"], &[]);
    lane.smoke();
    let out = lane.verify();
    let all = ["diff", "review", "tests", "verdict"];
    assert_eq!(
        (checks(&out), &out["stopped"]),
        (all.map(String::from).into(), &Value::Null)
    );
    assert_eq!((tests_ran(), lane.handoff().0), (2, 0));
    git(&lane.wt, &["add", "README.md"], &[("README.md", b"docs\n")]);
    git(&lane.wt, &["commit", "-qm", "docs"], &[]);
    lane.smoke();
    let fixed = git(&lane.wt, &["rev-parse", "HEAD~1"], &[]);
    let out = lane.verify();
    assert_eq!(checks(&out), all, "{out}");
    let row = &out["steps"][2];
    assert_eq!(
        (&row["carried_from"], &row["passed"]),
        (&json!(fixed.trim()), &json!(true))
    );
    assert_eq!((tests_ran(), lane.handoff().0), (2, 0));
    commit_lib(&lane, "a\nb\nc\n");
    lane.smoke();
    let out = lane.verify();
    assert_eq!(
        (checks(&out), &out["steps"][2]["carried_from"]),
        (all.map(String::from).into(), &Value::Null)
    );
    assert_eq!((tests_ran(), lane.handoff().0), (3, 0));
}

#[test]
fn verify_names_an_unreliable_test() {
    let lane = claimed_in("lean3", lean("yes", json!([]), json!([])), "");
    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    let test = b"#[test]\nfn adds() {\n    one();\n}\n";
    git(&lane.wt, &["add", "."], &[("tests/it.rs", test)]);
    git(&lane.wt, &["commit", "-qm", "test"], &[]);
    let runner = r#""sh", "-c", "[ $# = 1 ] || { echo FAIL adds; exit 1; }", "sh""#;
    let rerun = format!("[rerun]\ncommand = [{runner}]\nfailed = \"FAIL {{name}}\"\n");
    base_profile(&lane, &format!("[tests]\ncommands = [[{runner}]]\n{rerun}"));
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    let row = &out["steps"][2];
    let got = (&row["check"], &row["passed"], &row["unreliable"]);
    assert_eq!(got, (&json!("tests"), &json!(true), &json!(["adds"])));
}

/// Lane 241 (#407): a lean2 review says no on two risks and the owner
/// waives both. Verify on the same commit records the verdict yes, naming
/// both, and so does a later commit, carried with no session; the lane
/// hands off ready both times with no rounds waiver.
#[test]
fn a_lean2_no_whose_blockers_are_all_waived_counts_as_yes() {
    let lane = claimed_in("lean2", lean("no", risks(&["a", "b"]), json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"]["check"], "review");
    waive(&lane, &titled(&lane, "a"), "scope");
    waive(&lane, &titled(&lane, "b"), "deferred");
    let named = r#"every blocking finding it raised is settled since: "a" waived (scope), "b" waived (deferred)."#;
    for body in ["a\nb\nc\n", "a\nb\nd\n"] {
        assert_eq!(lane.verify()["stopped"], Value::Null);
        let verdict = newest(&lane, "merge_verdict");
        assert_eq!(verdict["decision"], "yes");
        assert!(
            verdict["why"].as_str().unwrap().contains(named),
            "{verdict}"
        );
        assert_eq!(lane.handoff().0, 0);
        commit_lib(&lane, body);
        lane.smoke();
    }
    assert_eq!(lane.review()["carried_by"], "after_review");
    assert_eq!((lane.sessions(), grants(&lane)), (1, 0));
}

/// A lean2 no that raised no blocking finding stays no; a recheck that
/// rules the one blocker fixed but says no is recorded yes.
#[test]
fn a_lean2_no_is_yes_only_when_it_had_blockers_and_all_are_settled() {
    for found in [json!([]), risk("r")] {
        let runs = lean("no", found.clone(), json!([]));
        let lane = claimed_in("lean2", runs.clone(), "");
        lane.plan("1. do it\n");
        lane.commit();
        lane.smoke();
        let out = lane.verify();
        if found == json!([]) {
            let why = out["stopped"]["why"].as_str().unwrap();
            assert!(why.starts_with("the verdict is not yes"), "{out}");
            continue;
        }
        let f = titled(&lane, "r");
        commit_lib(&lane, "a\nfix\n");
        lane.smoke();
        recheck(&lane, &runs, std::slice::from_ref(&f), "fixed", "no");
        assert_eq!(lane.verify()["stopped"], Value::Null);
        let verdict = newest(&lane, "merge_verdict");
        assert_eq!(verdict["decision"], "yes");
        let why = verdict["why"].as_str().unwrap();
        assert!(why.contains(r#"settled since: "r" fixed."#), "{why}");
    }
}

/// Past a rounds waiver, a second fresh review's no whose own blocker the
/// owner waived stays no while the first review's blocker is still open.
#[test]
fn a_lean2_no_stays_no_while_an_earlier_rounds_blocker_is_open() {
    let lane = claimed_in("lean2", lean("no", risk("x"), json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"]["check"], "review");
    let grant = [
        "check", "waive", "rounds", "--work", "1", "--rounds", "2", "--reason", "r",
    ];
    assert_eq!(lane.run("boss", &grant).0, 0);
    commit_lib(&lane, "a\nround2\n");
    lane.smoke();
    script(&lane, &lean("no", risk("z"), json!([])));
    assert_eq!(lane.verify()["stopped"]["check"], "review");
    assert_eq!(lane.review()["round"], 2);
    waive(&lane, &titled(&lane, "z"), "scope");
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.starts_with("the verdict is not yes"), "{out}");
    assert_eq!(newest(&lane, "merge_verdict")["decision"], "no");
}

/// The owner waives finding `f` as `kind`.
fn waive(l: &Lane, f: &Value, kind: &str) {
    let event = f["check_event_id"].to_string();
    let key = f["finding_key"].as_str().unwrap();
    let args = [
        "finding", "waive", &event, key, "--kind", kind, "--reason", "r",
    ];
    assert_eq!(l.run("owner", &args).0, 0);
}

/// lean3 carries the last passing smoke to a commit that changes no code, or only test files,
/// since it; a code delta needs a new smoke or the lane's skip with a note, refused for the
/// lane's first smoke and at 20 code lines since the last passing one. lean2 does neither.
#[test]
fn a_lean3_lane_carries_or_skips_a_smoke() {
    let lane = claimed_in("lean3", lean("yes", json!([]), json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
    let skip = |note: &[&str]| {
        let head = lane.head();
        let args = [
            "check", "record", "--work", "1", "--check", "smoke", "--head", &head,
        ];
        let skipped = ["--outcome", "skipped", "--reason", "small_change"];
        lane.run("lane", &[&args[..], &skipped, note].concat())
    };
    let refused = |note: &[&str], says: &str| {
        let (code, err) = skip(note);
        assert!(
            code == 1 && err["message"].as_str().unwrap().contains(says),
            "{err}"
        );
    };
    refused(&["--note", "n"], "first smoke");
    lane.smoke();
    let first = lane.head();
    lane.verify();
    assert_eq!(lane.handoff().0, 0);
    for (path, msg) in [("README.md", "docs"), ("tests/x.rs", "tests")] {
        git(&lane.wt, &["add", path], &[(path, b"x\n")]);
        git(&lane.wt, &["commit", "-qm", msg], &[]);
        assert_eq!(lane.verify()["stopped"], Value::Null);
        assert_eq!(newest(&lane, "diff")["smoke_carried_from"], *first, "{msg}");
        assert_eq!(lane.handoff().0, 0, "{msg}");
    }
    commit_lib(&lane, "a\nb\nc\n");
    lane.verify();
    assert_eq!(newest(&lane, "diff").get("smoke_carried_from"), None);
    let (code, err) = lane.handoff();
    assert_eq!(
        (code, &err["details"]["gate"]),
        (1, &json!("smoke_or_no_code"))
    );
    let hint = err["details"]["hint"].as_str().unwrap();
    assert!(
        hint.contains("`chaperone verify --work 1 --smoke <script>`"),
        "{err}"
    );
    refused(&[], "--note");
    assert_eq!(skip(&["--note", "one line"]).0, 0);
    let small = &newest(&lane, "smoke")["small_change"];
    assert_eq!(
        *small,
        json!({"from": first, "code_lines": 2, "note": "one line"})
    );
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.handoff().0, 0);
    commit_lib(&lane, &format!("a\nb\n{}", "c\n".repeat(19)));
    refused(&["--note", "n"], "20 code lines");
    common::restamp(&lane.db, 1, "lean2");
    refused(&["--note", "n"], "takes no smoke skip");
    git(&lane.wt, &["add", "NOTES.md"], &[("NOTES.md", b"x\n")]);
    git(&lane.wt, &["commit", "-qm", "docs"], &[]);
    assert_eq!(
        lane.run("lane", &["check", "run", "diff", "--work", "1"]).0,
        0
    );
    assert_eq!(newest(&lane, "diff").get("smoke_carried_from"), None);
}

/// A lean3 review of a commit that carries an earlier smoke, or skips from one, is shown that
/// smoke, the commit it ran on and the skip's note.
#[test]
fn a_lean3_review_sees_a_carried_or_skipped_smoke() {
    for skip in [false, true] {
        let lane = claimed_in("lean3", lean("yes", json!([]), json!([])), "");
        lane.plan("1. do it\n");
        lane.commit();
        lane.smoke();
        let first = lane.head();
        if skip {
            let head = commit_lib(&lane, "a\nb\nc\n");
            let args = [
                "check",
                "record",
                "--work",
                "1",
                "--check",
                "smoke",
                "--head",
                &head,
                "--outcome",
                "skipped",
                "--reason",
                "small_change",
                "--note",
                "one line",
            ];
            assert_eq!(lane.run("lane", &args).0, 0);
        } else {
            git(&lane.wt, &["add", "tests/x.rs"], &[("tests/x.rs", b"x\n")]);
            git(&lane.wt, &["commit", "-qm", "tests"], &[]);
        }
        assert_eq!(lane.verify()["stopped"], Value::Null);
        let prompt = lane.prompts("## The smoke this commit is judged on").pop();
        let flat: String = prompt.unwrap().split_whitespace().collect();
        for said in [
            lane.head(),
            format!(r#""commit":"{first}""#),
            r"itran\n\nexit0".into(),
        ] {
            assert!(flat.contains(&said), "{said}: {flat}");
        }
        assert_eq!(flat.contains(r#""note":"oneline""#), skip, "{flat}");
    }
}

/// Where the base profile declares `[smoke]`, only a commit whose harness smoke passed is
/// carried or skipped from: a lane claim there stands for no later commit.
#[test]
fn a_declared_smoke_carries_only_from_a_harness_pass() {
    let rules = "[smoke]\ncommands = [[\"true\"]]\n";
    let lane = claimed_in("lean3", lean("yes", json!([]), json!([])), rules);
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    let docs = |n: &str| {
        git(
            &lane.wt,
            &["add", "README.md"],
            &[("README.md", n.as_bytes())],
        );
        git(&lane.wt, &["commit", "-qm", "docs"], &[]);
        let diff = ["check", "run", "diff", "--work", "1"];
        assert_eq!(lane.run("lane", &diff).0, 0);
        newest(&lane, "diff").get("smoke_carried_from").cloned()
    };
    assert_eq!(docs("a\n"), None);
    let head = lane.head();
    let skip = [
        "check",
        "record",
        "--work",
        "1",
        "--check",
        "smoke",
        "--head",
        &head,
        "--outcome",
        "skipped",
        "--reason",
        "small_change",
        "--note",
        "n",
    ];
    let (code, err) = lane.run("lane", &skip);
    assert!(
        code == 1 && err["message"].as_str().unwrap().contains("first smoke"),
        "{err}"
    );
    assert_eq!(
        lane.run("lane", &["check", "run", "smoke", "--work", "1"])
            .0,
        0
    );
    assert_eq!(docs("b\n"), Some(json!(head)));
}

/// A lean1 finding of kind `test` never blocks, whatever severity the
/// session gave it: a `blocker` is stored as an `improvement` with the
/// severity it was raised as, and the lane is ready.
#[test]
fn a_lean1_test_finding_never_blocks() {
    let mut found = risk("add a test");
    (found[0]["severity"], found[0]["kind"]) = (json!("blocker"), json!("test"));
    let lane = claimed_in("lean1", lean("yes", found, json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.answer("lane", "accept");
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let f = titled(&lane, "add a test");
    let stored = (&f["severity"], &f["blocks"]);
    assert_eq!(stored, (&json!("improvement"), &json!(false)));
    let raised = &lane.review()["findings"][0];
    assert_eq!(
        (&raised["raised_as"], &raised["kind"]),
        (&json!("blocker"), &json!("test"))
    );
    assert_eq!(lane.handoff().0, 0);
}

/// With `[smoke]` declared, a lean1 review waits for a harness smoke that
/// passed. A no that raises nothing the lane could fix stays no after a
/// fix. A required lens runs beside the one session, on its runner.
#[test]
fn a_lean1_no_without_a_finding_stays_no() {
    let mut runs = lean("no", json!([]), json!([]));
    let none = says("# Review: loss", json!({"findings": []}));
    runs.as_array_mut().unwrap().insert(0, none);
    let rules = format!("[smoke]\ncommands = [[\"true\"]]\n{LOSS}[\"lib.rs\"]\n");
    let lane = claimed_in("lean1", runs, &rules);
    lane.plan("1. do it\n");
    lane.commit();
    lane.answer("lane", "accept");
    let (code, err) = review_of(&lane);
    assert_eq!(code, 1, "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("a harness smoke that passed")
    );
    let smoke = ["check", "run", "smoke", "--work", "1"];
    assert_eq!(lane.run("lane", &smoke).0, 0);
    let out = lane.verify();
    assert_eq!(out["stopped"]["why"], "the verdict is not yes", "{out}");
    let lenses: Vec<_> = lane.review()["lenses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["lens"].clone())
        .collect();
    assert_eq!(lenses, [json!("lean"), json!("loss")]);
    let prompt = &lane.prompts("# Review and merge verdict")[0];
    assert!(
        prompt.contains("The plan check ran and named no cases"),
        "{prompt}"
    );
    commit_lib(&lane, "a\nfixed\n");
    assert_eq!(lane.run("lane", &smoke).0, 0);
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(
        why.starts_with("the verdict is not yes; nobody judged "),
        "{out}"
    );
    assert_eq!(newest(&lane, "merge_verdict")["after_review"], true);
    assert_eq!(lane.handoff().0, 1);
}

/// `verify --smoke` on lean4 records the lane's claim first and goes on to the result in the
/// same call; a script that claims nothing, or that is missing, stops verify at the smoke. With
/// no script, no claim and no `[smoke]`, the review is refused as before.
#[test]
fn one_verify_takes_the_lanes_smoke_script_to_the_result() {
    let lane = claimed_in("lean4", lean("yes", json!([]), json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
    let checks = |out: &Value| -> Vec<String> { steps(out).into_iter().map(|s| s.0).collect() };
    let verify = |script: &str| {
        let args = ["verify", "--work", "1", "--smoke", script];
        let (code, out) = lane.run("lane", &args);
        assert_eq!(code, 0, "{out}");
        out
    };
    let out = lane.verify();
    assert_eq!(out["stopped"]["check"], "review", "{out}");
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.contains("a smoke claim"), "{why}");
    std::fs::write(lane.wt.join("smoke.sh"), "exit 3\n").unwrap();
    let out = verify("smoke.sh");
    let stopped = json!({"check": "smoke", "why": "the smoke script exited 3: it claims nothing"});
    assert_eq!(
        (checks(&out), &out["stopped"]),
        (vec!["smoke".into()], &stopped)
    );
    let out = verify("nope.sh");
    assert_eq!(
        (checks(&out).len(), &out["stopped"]["check"]),
        (0, &json!("smoke"))
    );
    let sessions = "payload_json->>'check' IN ('review', 'merge_verdict')";
    assert_eq!(lane.events(sessions), 0);
    std::fs::write(lane.wt.join("smoke.sh"), "echo it ran\n").unwrap();
    let out = verify("smoke.sh");
    let all = ["smoke", "diff", "review", "tests", "verdict"];
    assert_eq!(
        (checks(&out), &out["stopped"]),
        (all.map(String::from).into(), &Value::Null)
    );
    assert_eq!(lane.handoff().0, 0);
}

/// Where the base profile declares `[smoke]`, verify runs it after diff: a failing one stops
/// verify before the review; a commit that carries a passing one, or skips from it, runs none.
#[test]
fn verify_runs_a_declared_smoke_unless_one_is_carried() {
    let rules = "[smoke]\ncommands = [[\"sh\", \"-c\", \"test ! -f fail\"]]\n";
    let lane = claimed_in("lean4", lean("yes", json!([]), json!([])), rules);
    lane.plan("1. do it\n");
    git(&lane.wt, &["add", "fail"], &[("fail", b"x\n")]);
    lane.commit();
    let checks = |out: &Value| -> Vec<String> { steps(out).into_iter().map(|s| s.0).collect() };
    let out = lane.verify();
    assert_eq!(checks(&out), ["diff", "smoke"], "{out}");
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(
        why.starts_with(r#"smoke failed: ["sh","-c","test ! -f fail"] exited 1"#),
        "{why}"
    );
    assert_eq!(lane.events("payload_json->>'check' = 'review'"), 0);
    git(&lane.wt, &["rm", "-q", "fail"], &[]);
    git(&lane.wt, &["commit", "-qm", "fix"], &[]);
    let out = lane.verify();
    let all = ["diff", "smoke", "review", "tests", "verdict"];
    assert_eq!(
        (checks(&out), &out["stopped"]),
        (all.map(String::from).into(), &Value::Null)
    );
    assert_eq!(lane.handoff().0, 0);
    git(&lane.wt, &["add", "README.md"], &[("README.md", b"docs\n")]);
    git(&lane.wt, &["commit", "-qm", "docs"], &[]);
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert!(!checks(&out).contains(&"smoke".into()), "{out}");
    let head = commit_lib(&lane, "a\nb\nc\n");
    let skip = "check record --work 1 --check smoke --outcome skipped --reason small_change";
    let skip: Vec<_> = skip.split(' ').collect();
    let args = [&skip[..], &["--head", &head, "--note", "one line"]].concat();
    assert_eq!(lane.run("lane", &args).0, 0);
    let out = lane.verify();
    assert!(!checks(&out).contains(&"smoke".into()), "{out}");
}

fn tidied(rulings: Value, lines: Value, findings: Value) -> Value {
    let mut runs = lean("yes", findings, json!([]));
    let first = runs.as_array_mut().unwrap();
    first.insert(0, says("# Tidy: comments", json!({"comments": rulings})));
    first.insert(1, says("# Tidy: lines", json!({"lines": lines})));
    runs
}

fn ruling(id: &str, verdict: &str) -> Value {
    json!({"id": id, "why": "w", "verdict": verdict, "text": ""})
}

fn tidy_lane(runs: Value, lib: &str) -> Lane {
    let lane = claimed_in("lean6", runs, "");
    lane.plan("1. do it\n");
    commit_lib(&lane, lib);
    lane
}

fn smoked(l: &Lane) -> Value {
    std::fs::write(l.wt.join("smoke.sh"), "true\n").unwrap();
    let (code, out) = l.run("lane", &["verify", "--work", "1", "--smoke", "smoke.sh"]);
    assert_eq!(code, 0, "{out}");
    out
}

#[test]
fn a_tidy_item_holds_the_lane_until_it_is_fixed_or_kept() {
    let line =
        |path: &str, line: u64| json!({"path": path, "line": line, "quote": "q", "now": "n"});
    let lines = json!([
        line("lib.rs", 1),
        line("lib.rs", 99),
        line("../ledger.db", 1),
        line("/etc/hosts", 1)
    ]);
    let rulings = json!([ruling("c1", "cut"), ruling("c2", "keep")]);
    let lane = tidy_lane(
        tidied(rulings, lines, json!([])),
        "a\n// b is two\nb\n// kept\nc\n",
    );
    let out = smoked(&lane);
    assert_eq!(steps(&out), [("tidy".into(), false, false)], "{out}");
    let items = out["stopped"]["items"].as_array().unwrap();
    let got: Vec<_> = items
        .iter()
        .map(|i| (i["kind"].as_str().unwrap(), i["line"].as_u64().unwrap()))
        .collect();
    assert_eq!(got, [("cut", 2), ("stale", 1)], "{out}");
    assert_eq!(lane.prompts("# Review and merge verdict").len(), 0);
    assert_eq!(lane.events("payload_json->>'check' = 'smoke'"), 0);

    let commit = |body: &str, trailer: &str| {
        let message = format!("c\n\n{trailer}");
        let files: &[(&str, &[u8])] = &[("lib.rs", body.as_bytes())];
        git(&lane.wt, &["commit", "-qam", &message], files);
        smoked(&lane)
    };
    let open = |out: &Value| out["stopped"]["items"].as_array().map(Vec::len);
    let out = commit("a\n// b is two\nb\n// kept\nd\n", "");
    assert_eq!(open(&out), Some(2), "{out}");
    let (_, err) = lane.handoff();
    assert_eq!(err["details"]["gate"], "tidy_done", "{err}");
    let out = commit("a\nb\n// kept\nd\n", "Tidy-kept: lib.rs:1 out of scope");
    assert_eq!(open(&out), Some(1), "{out}");
    assert_eq!(lane.prompts("# Tidy: ").len(), 2);

    let kept = "Tidy-kept: lib.rs:1 a is still the first line";
    script(
        &lane,
        &tidied(json!([ruling("c1", "cut")]), json!([]), json!([])),
    );
    let out = commit("a\nb\n// kept\ne\n// new\n", kept);
    assert_eq!(out["stopped"]["check"], "tidy", "{out}");
    assert_eq!(out["stopped"]["items"][0]["line"], 5, "{out}");
    let asked = lane.prompts("# Tidy: comments");
    assert!(
        asked[1].contains("c1 lib.rs:5-5") && !asked[1].contains("c2 "),
        "{}",
        asked[1]
    );

    let out = commit("a\nb\n// kept\ne\n// late\n", "");
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lane.prompts("# Tidy: ").len(), 4);
    assert_eq!(lane.prompts("# Review and merge verdict").len(), 1);
    let tidy = newest(&lane, "tidy");
    assert_eq!(
        (&tidy["fixed"], &tidy["unread"]),
        (&json!(2), &json!(["lib.rs:5"]))
    );
    assert_eq!(tidy["kept"][0]["kept"], "a is still the first line");
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_tidy_item_is_settled_by_its_own_fix_or_reason() {
    let runs = |found: Value| tidied(found, json!([]), json!([]));
    let lane = tidy_lane(
        runs(json!([ruling("c1", "cut"), ruling("c2", "keep")])),
        "a\n// same\nb\n// same\nc\n",
    );
    let out = smoked(&lane);
    assert_eq!(out["stopped"]["items"][0]["line"], 2, "{out}");
    script(&lane, &runs(json!([ruling("c1", "cut")])));
    let commit = |body: &str, trailer: &str| {
        let message = format!("c\n\n{trailer}");
        let files: &[(&str, &[u8])] = &[("lib.rs", body.as_bytes())];
        git(&lane.wt, &["commit", "-qam", &message], files);
        smoked(&lane)
    };
    let why = "Tidy-kept: lib.rs:2 a vendor rule";
    let out = commit("a\n// other\nb\n// same\nd\n", why);
    let items = &out["stopped"]["items"];
    assert_eq!(
        (&items[0]["was"], &items[1]),
        (&json!("// other"), &Value::Null),
        "{out}"
    );
    let out = commit("a\n// other\nb\n// same\nd\n\n", why);
    assert_eq!(out["stopped"], Value::Null, "{out}");
}

#[test]
fn cutting_one_of_two_same_comments_leaves_the_other_open() {
    let both = json!([ruling("c1", "cut"), ruling("c2", "cut")]);
    let lane = tidy_lane(
        tidied(both, json!([]), json!([])),
        "a\n// same\nb\n// same\nc\n",
    );
    let open = |out: &Value| out["stopped"]["items"].as_array().map(Vec::len);
    assert_eq!(open(&smoked(&lane)), Some(2));
    commit_lib(&lane, "a\nb\n// same\nc\n");
    assert_eq!(open(&smoked(&lane)), Some(1));
    commit_lib(&lane, "a\nb\nc\n");
    assert_eq!(smoked(&lane)["stopped"], Value::Null);
}

#[test]
fn one_line_listed_twice_is_settled_by_one_fix() {
    let line = |now: &str| json!({"path": "lib.rs", "line": 1, "quote": "a", "now": now});
    let twice = json!([line("x"), line("y")]);
    let lane = tidy_lane(tidied(json!([]), twice, json!([])), "a\nb\n");
    let out = smoked(&lane);
    assert_eq!(
        out["stopped"]["items"].as_array().unwrap().len(),
        2,
        "{out}"
    );
    script(&lane, &tidied(json!([]), json!([]), json!([])));
    commit_lib(&lane, "x\nb\n");
    assert_eq!(smoked(&lane)["stopped"], Value::Null);
}

#[test]
fn a_tidy_session_with_no_answer_is_named_and_stops_nothing() {
    let mut runs = tidied(json!([]), json!([]), json!([]));
    runs[1] = json!({"when": "# Tidy: lines", "exit": 1, "stderr": "down"});
    let lane = tidy_lane(runs, "a\nb\n");
    let out = smoked(&lane);
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(out["steps"][0]["no_answer"], json!(["tidy_docs"]), "{out}");
    assert_eq!(lane.prompts("# Tidy: comments").len(), 0);
    let tidy = newest(&lane, "tidy");
    let said = (&tidy["outcome"], &tidy["reason"]);
    assert_eq!(said, (&json!("skipped"), &json!("no_answer")));
}

#[test]
fn a_wording_finding_holds_the_lane_until_it_has_an_outcome() {
    let nit = |title: &str, path: &str, kind: &str| json!({"severity": "nit", "title": title, "body": "b", "path": path, "line": 1, "kind": kind});
    let found = json!([
        nit("restates", "lib.rs", "comment"),
        nit("old name", "docs/x.md", "rule"),
        nit("naming", "lib.rs", "behaviour")
    ]);
    let lane = tidy_lane(tidied(json!([]), json!([]), found), "a\nb\n");
    let out = smoked(&lane);
    assert_eq!(out["stopped"]["check"], "review", "{out}");
    let nits = out["stopped"]["nits"].as_array().unwrap();
    let titles: Vec<_> = nits.iter().map(|n| n["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["restates", "old name"]);

    let head = commit_lib(&lane, "a\nb2\n");
    let out = smoked(&lane);
    assert_eq!(out["stopped"]["nits"].as_array().unwrap().len(), 2, "{out}");
    let label = |n: &Value, outcome: &str, reason: &str| {
        let event = n["event"].to_string();
        let mut args = vec!["finding", "label", &event, n["key"].as_str().unwrap()];
        args.extend(["--outcome", outcome, "--reason", reason]);
        if outcome == "fixed" {
            args.extend(["--commit", &head]);
        }
        lane.run("lane", &args).0
    };
    assert_eq!(label(&nits[0], "fixed", "cut"), 0);
    assert_ne!(label(&nits[1], "intentional", "in a follow-up"), 0);
    assert_ne!(label(&nits[1], "did_not_matter", "it is fine"), 0);
    assert_eq!(lane.handoff().0, 1);
    assert_eq!(label(&nits[1], "wrong", "x.md still has the name"), 0);
    let out = smoked(&lane);
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lane.prompts("# Review and merge verdict").len(), 1);
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_comment_only_commit_carries_the_tests() {
    let lane = tidy_lane(tidied(json!([]), json!([]), json!([])), "a\nb // x\n");
    script(
        &lane,
        &tidied(json!([ruling("c1", "keep")]), json!([]), json!([])),
    );
    assert_eq!(smoked(&lane)["stopped"], Value::Null);
    let runs = || lane.events("payload_json->>'check' = 'tests'");
    let before = runs();
    commit_lib(&lane, "a\nb\n");
    let out = lane.verify();
    assert_eq!((&out["stopped"], runs()), (&Value::Null, before), "{out}");
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_required_review_the_fix_calls_for_runs_on_lean6() {
    let mut runs = tidied(json!([]), json!([]), json!([]));
    let lost = json!([{"severity": "blocker", "title": "lost", "body": "b", "path": "new.rs",
        "line": 1}]);
    let loss = says("# Review: loss", json!({"findings": lost}));
    runs.as_array_mut().unwrap().push(loss);
    let lane = claimed_in("lean6", runs.clone(), &format!("{LOSS}[\"new.rs\"]\n"));
    lane.plan("1. do it\n");
    commit_lib(&lane, "a\nb\n");
    assert_eq!(smoked(&lane)["stopped"], Value::Null);
    assert_eq!(lane.prompts("# Review: loss").len(), 0);
    git(&lane.wt, &["add", "new.rs"], &[("new.rs", b"n\n")]);
    git(&lane.wt, &["commit", "-qm", "n"], &[]);
    let out = smoked(&lane);
    assert_eq!(out["stopped"]["findings"][0]["title"], "lost", "{out}");
    let whole = "# Review and merge verdict";
    let asked = |lane: &Lane| [whole, "# Review: loss"].map(|h| lane.prompts(h).len());
    assert_eq!(asked(&lane), [1, 1], "only the required review ran");
    assert_eq!(lane.handoff().0, 1);

    let clean = says("# Review: loss", json!({"findings": []}));
    let mut fixed = runs.clone();
    *fixed.as_array_mut().unwrap().last_mut().unwrap() = clean;
    let lost = titled(&lane, "lost");
    recheck_raising(&lane, &fixed, &[(&lost, "fixed")], json!([]), "yes");
    git(&lane.wt, &["commit", "-qam", "f"], &[("new.rs", b"m\n")]);
    let out = smoked(&lane);
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(asked(&lane), [1, 2], "it read the fix too");
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_required_review_reads_the_final_commit_alone_and_can_hold_it() {
    let mut runs = tidied(json!([]), json!([]), json!([]));
    let loss = |findings: Value| says("# Review: loss", json!({"findings": findings}));
    runs.as_array_mut().unwrap().push(loss(json!([])));
    let lane = claimed_in("lean6", runs.clone(), &format!("{LOSS}[\"lib.rs\"]\n"));
    lane.plan("1. do it\n");
    let first = commit_lib(&lane, "a\nb\n");
    assert_eq!(smoked(&lane)["stopped"], Value::Null);
    let asked = || {
        ["# Review and merge verdict", "# Recheck", "# Review: loss"].map(|h| lane.prompts(h).len())
    };
    let verdict = || {
        let conn = rusqlite::Connection::open(&lane.db).unwrap();
        let sql = "SELECT payload_json FROM events WHERE payload_json->>'check' = 'merge_verdict'
                     ORDER BY id DESC LIMIT 1";
        let p: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        serde_json::from_str::<Value>(&p).unwrap()
    };
    assert_eq!(asked(), [1, 0, 1]);

    commit_lib(&lane, "a\nb\nc\n");
    let out = smoked(&lane);
    assert_eq!(
        (&out["stopped"], asked()),
        (&Value::Null, [1, 0, 2]),
        "{out}"
    );
    let why = verdict()["why"].as_str().unwrap().to_string();
    let read = format!("Reviewed at {first}, which said yes; only the required reviews read");
    assert!(why.starts_with(&read), "{why}");
    assert_eq!(lane.handoff().0, 0);

    git(
        &lane.wt,
        &["commit", "-q", "--amend", "-m", "same tree"],
        &[],
    );
    assert_eq!(smoked(&lane)["stopped"], Value::Null);
    assert_eq!((asked(), lane.handoff().0), ([1, 0, 2], 0));
    let mut page = Command::new(BIN);
    let page = page
        .arg("--db")
        .arg(&lane.db)
        .args(["lane", "1", "--merge"]);
    let page = page
        .env("PATH", lane.dir.path().join("bin"))
        .output()
        .unwrap();
    let page = String::from_utf8(page.stdout).unwrap();
    assert!(page.contains("loss: read this commit"), "{page}");
    let unread = format!("? the review read {}; the commits after it", &first[..7]);
    assert!(page.contains(&unread), "{page}");

    let lost = json!([{"severity": "risk", "title": "lost", "body": "b", "path": "lib.rs",
        "line": 1}]);
    *runs.as_array_mut().unwrap().last_mut().unwrap() = loss(lost);
    script(&lane, &runs);
    for (body, rechecks) in [("a\nd\n", 0), ("a\ne\n", 1)] {
        commit_lib(&lane, body);
        let out = smoked(&lane);
        assert_eq!(out["stopped"]["findings"][0]["title"], "lost", "{out}");
        assert_eq!(asked()[1], rechecks, "{out}");
        assert_eq!(lane.handoff().0, 1);
        recheck_raising(&lane, &runs, &[], json!([]), "yes");
    }
    commit_lib(&lane, "a\nf\n");
    let out = smoked(&lane);
    assert_eq!(
        (&out["stopped"]["check"], asked()[1]),
        (&json!("verdict"), 2),
        "{out}"
    );
    let said = verdict();
    assert_eq!(said["decision"], "no", "{said}");
    let why = said["why"].as_str().unwrap();
    assert!(
        why.starts_with("A required review still blocks: lost"),
        "{why}"
    );
}

#[test]
fn a_required_review_an_older_binary_left_out_runs_on_the_same_commit() {
    let carried = "json_set(payload_json, '$.carried_by', 'after_review', '$.carried_from',
        payload_json->'$.verdict_from')";
    let rechecked = "json_remove(payload_json, '$.lenses[0]')";
    for (left, key) in [
        (carried, "'carried' || id"),
        (rechecked, "replace(idempotency_key, ':required', '')"),
    ] {
        let mut runs = tidied(json!([]), json!([]), json!([]));
        let loss = says("# Review: loss", json!({"findings": []}));
        runs.as_array_mut().unwrap().push(loss);
        let lane = claimed_in("lean6", runs, &format!("{LOSS}[\"lib.rs\"]\n"));
        lane.plan("1. do it\n");
        for body in ["a\nb\n", "a\nb\nc\n"] {
            commit_lib(&lane, body);
            assert_eq!(smoked(&lane)["stopped"], Value::Null);
        }
        git(
            &lane.wt,
            &["commit", "-q", "--amend", "-m", "same tree"],
            &[],
        );
        assert_eq!(smoked(&lane)["stopped"], Value::Null);
        let conn = rusqlite::Connection::open(&lane.db).unwrap();
        let sql = format!(
            "UPDATE events SET idempotency_key = {key},
               payload_json = json_remove({left}, '$.verdict_from')
              WHERE payload_json->>'verdict_from' IS NOT NULL"
        );
        assert_eq!(conn.execute(&sql, []).unwrap(), 2);
        for _ in 0..2 {
            let out = smoked(&lane);
            assert_eq!(out["stopped"], Value::Null, "{out}");
            let asked = ["# Review and merge verdict", "# Recheck", "# Review: loss"];
            assert_eq!(asked.map(|h| lane.prompts(h).len()), [1, 0, 3], "{left}");
        }
        assert_eq!(lane.handoff().0, 0);
    }
}

#[test]
fn lean5_has_no_tidy_step() {
    let nit = json!([{"severity": "nit", "title": "t", "body": "b", "path": "lib.rs", "line": 1,
        "kind": "comment"}]);
    let lane = claimed_in("lean5", tidied(json!([]), json!([]), nit), "");
    lane.plan("1. do it\n");
    commit_lib(&lane, "a\n// b\n");
    let out = smoked(&lane);
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lane.prompts("# Tidy: ").len(), 0);
}

fn convex_lane(files: &[(&str, &[u8])], cost: Option<Value>) -> Lane {
    convex_lane_in(tidied(json!([]), json!([]), json!([])), files, cost)
}

fn convex_lane_in(mut runs: Value, files: &[(&str, &[u8])], cost: Option<Value>) -> Lane {
    runs.as_array_mut().unwrap().push(match cost {
        Some(answer) => says("# Review: Convex", answer),
        None => json!({"when": "# Review: Convex", "exit": 1, "stderr": "down"}),
    });
    let lane = claimed_in("lean6", runs, "");
    git(&lane.wt, &["checkout", "-q", "main"], files);
    git(&lane.wt, &["add", "."], &[]);
    git(
        &lane.wt,
        &["commit", "-q", "--allow-empty", "-m", "base files"],
        &[],
    );
    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    git(&lane.wt, &["merge", "-q", "main"], &[]);
    lane.plan("1. do it\n");
    lane
}

fn change(l: &Lane, path: &str, body: &str) -> Value {
    git(&l.wt, &["add", "."], &[(path, body.as_bytes())]);
    git(&l.wt, &["commit", "-qm", "feat"], &[]);
    smoked(l)
}

fn costs(findings: Value) -> Value {
    json!({"documents": ["docs/convex.md"], "findings": findings, "compared": [
        {"function": "messages:list", "path": "convex/messages.ts", "line": 1, "before": "20 documents",
         "after": "20 documents", "result": "same", "numbers": "estimate"}]})
}

fn row(l: &Lane) -> Option<Value> {
    let rows = l.review()["lenses"].as_array().unwrap().clone();
    rows.into_iter().find(|r| r["lens"] == "convex")
}

fn cost_lines(l: &Lane) -> Value {
    let mut page = Command::new(BIN);
    let page = page.arg("--db").arg(&l.db);
    let out = page.args(["lane", "1", "--format", "json"]).output();
    let out: Value = serde_json::from_slice(&out.unwrap().stdout).unwrap();
    out["data"]["costs"].clone()
}

const PACKAGE: (&str, &[u8]) = (
    "app/package.json",
    b"{\"dependencies\": {\"convex\": \"1\"}}",
);

#[test]
fn a_convex_regression_blocks_beside_the_review_and_is_judged_once() {
    let worse = json!([{"severity": "risk", "title": "messages:list reads every message",
        "body": "b", "path": "convex/messages.ts", "line": 1}]);
    let lane = convex_lane(&[PACKAGE], Some(costs(worse)));
    let out = change(&lane, "app/convex/messages.ts", "export const list = 1;\n");
    assert_eq!(out["stopped"]["check"], "review", "{out}");
    let found = &out["stopped"]["findings"][0];
    assert_eq!(found["title"], "messages:list reads every message", "{out}");
    let asked = |l: &Lane, header| l.prompts(header).len();
    assert_eq!(asked(&lane, "# Review and merge verdict"), 1);
    assert!(lane.prompts("# Review: Convex")[0].contains("## The smoke this commit is judged on"));
    assert_eq!(lane.handoff().1["code"], "gate_denied");

    smoked(&lane);
    assert_eq!(asked(&lane, "# Review: Convex"), 1);
    let line = cost_lines(&lane)[0].as_str().unwrap().to_string();
    assert!(
        line.starts_with(
            "Convex cost: 1 finding(s) still block, 1 compared, the numbers are an estimate"
        ),
        "{line}"
    );
}

#[test]
fn a_client_that_uses_convex_gets_its_review() {
    let lane = convex_lane(&[PACKAGE], Some(costs(json!([]))));
    let body = "import { api } from \"../lib/api\";\nuseQuery(api.messages.list);\n";
    assert_eq!(
        change(&lane, "app/src/Screen.tsx", body)["stopped"],
        Value::Null
    );
    assert_eq!(row(&lane).unwrap()["cost"]["compared"][0]["result"], "same");
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_change_outside_convex_needs_no_convex_review() {
    let lane = convex_lane(&[PACKAGE], None);
    let out = change(&lane, "app/src/date.ts", "export const day = 1;\n");
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lane.prompts("# Review: Convex").len(), 0);
    assert_eq!(row(&lane).unwrap()["ran"], false);
    let line = cost_lines(&lane)[0].as_str().unwrap().to_string();
    assert!(line.starts_with("Convex cost: not needed"), "{line}");
}

#[test]
fn a_fix_that_first_touches_convex_gets_its_review() {
    for blocked in [false, true] {
        let lost = json!([{"severity": "risk", "title": "lost", "body": "b",
            "path": "app/src/date.ts", "line": 1, "kind": "behaviour"}]);
        let mut runs = tidied(json!([]), json!([]), json!([]));
        if blocked {
            let review = lean("no", lost, json!([]))[0].clone();
            runs.as_array_mut().unwrap().insert(0, review);
        }
        runs.as_array_mut()
            .unwrap()
            .push(says("# Review: Convex", costs(json!([]))));
        let lane = convex_lane_in(runs.clone(), &[PACKAGE], Some(costs(json!([]))));
        change(&lane, "app/src/date.ts", "export const day = 1;\n");
        assert_eq!(lane.prompts("# Review: Convex").len(), 0);
        if blocked {
            let lost = titled(&lane, "lost");
            recheck_raising(&lane, &runs, &[(&lost, "fixed")], json!([]), "yes");
        }
        let out = change(&lane, "app/convex/a.ts", "export const a = 1;\n");
        assert_eq!(out["stopped"], Value::Null, "{out}");
        assert_eq!(lane.prompts("# Review: Convex").len(), 1);
        assert_eq!(lane.prompts("its cost was reviewed too").len(), 0);
        let line = cost_lines(&lane)[0].as_str().unwrap().to_string();
        assert!(
            line.starts_with("Convex cost: no worse than before"),
            "{line}"
        );
        assert!(!line.contains("not read for cost"), "{line}");
        assert_eq!(lane.handoff().0, 0);
    }
}

#[test]
fn a_repo_without_convex_never_hears_of_it() {
    let lane = convex_lane(&[], None);
    let out = change(&lane, "convex/hull.ts", "export const hull = 1;\n");
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!((row(&lane), cost_lines(&lane)), (None, json!([])));
}

#[test]
fn a_convex_answer_in_an_unfinished_review_is_not_settled() {
    let mut runs = tidied(json!([]), json!([]), json!([]));
    let down = json!({"when": "# Review and merge verdict", "exit": 1, "stderr": "down"});
    runs.as_array_mut().unwrap().insert(0, down);
    let lane = convex_lane_in(runs, &[PACKAGE], Some(costs(json!([]))));
    let out = change(&lane, "app/convex/messages.ts", "export const list = 1;\n");
    assert_eq!(out["stopped"]["why"], "review not complete", "{out}");
    let line = cost_lines(&lane)[0].as_str().unwrap().to_string();
    assert!(line.starts_with("Convex cost: not settled"), "{line}");
}

#[test]
fn a_convex_session_with_no_answer_is_no_pass() {
    let lane = convex_lane(&[PACKAGE], None);
    let out = change(&lane, "app/convex/a.ts", "export const a = 1;\n");
    assert_eq!(out["stopped"]["why"], "review not complete", "{out}");
    let line = cost_lines(&lane)[0].as_str().unwrap().to_string();
    assert!(line.starts_with("Convex cost: not reviewed"), "{line}");
    assert_eq!(lane.handoff().1["code"], "gate_denied");
}

fn explained(run: Value) -> Lane {
    let mut runs = claude(json!({"findings": []}), json!([]));
    runs.as_array_mut().unwrap().insert(0, run);
    let lane = lane(runs);
    lane.answer("lane", "accept");
    lane.smoke();
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    lane
}

fn plain_words() -> Value {
    says(
        EXPLAIN,
        json!({"changes": "a second line", "risks": "none seen", "look_at": "the file",
            "merge": "yes", "why": "it is small"}),
    )
}

/// Holds no lock a verify needs: the detached session outlives the handoff.
#[test]
fn a_ready_handoff_gets_one_text_and_waits_for_none() {
    let mut run = plain_words();
    run["sleep_ms"] = json!(4000);
    let lane = explained(run);
    assert_eq!(lane.handoff().0, 0);
    let explains = "payload_json->>'check' = 'explain'";
    assert_eq!(lane.events(explains), 0);
    lane.verify();
    assert_eq!(lane.handoff().0, 0);
    let (code, out) = lane.run("lane", &["explain", "1", "--missing"]);
    assert_eq!(code, 0, "{out}");
    let prompts = lane.prompts(EXPLAIN);
    assert_eq!((lane.events(explains), prompts.len()), (1, 1));
    assert!(
        prompts[0].contains("+b\n") && prompts[0].contains("- Ok: the lane's own smoke passed")
    );
    let page = Command::new(BIN)
        .arg("--db")
        .arg(&lane.db)
        .args(["lane", "1", "--merge"])
        .env("PATH", lane.dir.path().join("bin"))
        .output()
        .unwrap();
    let page = String::from_utf8(page.stdout).unwrap();
    let first = "\nWhat changes\n· a second line\n· could go wrong: none seen\n";
    assert!(page.contains(first), "{page}");
}

#[test]
fn a_text_that_cannot_be_written_says_why() {
    let down = json!({"when": EXPLAIN, "exit": 1, "stderr": "no\nroom"});
    let lane = explained(down);
    assert_eq!(lane.handoff().0, 0);
    let explain = || {
        let (code, out) = lane.run("lane", &["explain", "1"]);
        assert_eq!(code, 0, "{out}");
        assert_eq!(out["payload"]["outcome"], "skipped", "{out}");
        out["payload"]["error"].as_str().unwrap().to_string()
    };
    let why = explain();
    assert!(why.contains("no room"), "{why}");
    std::fs::remove_dir_all(&lane.wt).unwrap();
    let why = explain();
    assert!(why.contains("worktree is gone"), "{why}");
}

/// A lane whose repo requires the `loss` review on lib.rs, its first review raising `r`.
fn required_lane(runs: &Value) -> Lane {
    let lane = claimed_in("lean6", runs.clone(), &format!("{LOSS}[\"lib.rs\"]\n"));
    lane.plan("1. do it\n");
    commit_lib(&lane, "a\nb\n");
    lane
}

#[test]
fn a_required_rerun_and_a_last_recheck_do_not_count_against_each_other() {
    let loss = |found: Value| says("# Review: loss", json!({"findings": found}));
    let with = |mut runs: Value, found: Value| {
        runs.as_array_mut().unwrap().insert(0, loss(found));
        runs
    };
    let runs = with(tidied(json!([]), json!([]), risks(&["r"])), json!([]));
    let lane = required_lane(&runs);
    let asked = |l: &Lane| ["# Recheck the fix", "# Review: loss"].map(|h| l.prompts(h).len());
    let why = |out: &Value| out["stopped"]["why"].as_str().unwrap().to_string();
    let fix = |l: &Lane, n: usize| commit_lib(l, &format!("a\n{}", "fix\n".repeat(n)));
    let grant = |who: &str| {
        let args = [
            "check", "waive", "recheck", "--work", "1", "--reason", "one line",
        ];
        lane.run(who, &args)
    };
    smoked(&lane);
    let r = titled(&lane, "r");
    let mut third = String::new();
    for n in 1..=3 {
        third = fix(&lane, n);
        match n {
            3 => recheck(&lane, &runs, std::slice::from_ref(&r), "open", "no"),
            _ => recheck_raising(&lane, &runs, &[(&r, "open")], json!([]), "no"),
        }
        smoked(&lane);
        assert_eq!(
            asked(&lane),
            [n, n + 1],
            "each recheck beside the required review"
        );
    }

    let fourth = fix(&lane, 4);
    let out = smoked(&lane);
    assert_eq!(asked(&lane), [3, 5], "the required review alone");
    let said = format!(
        "nobody judged {fourth} but its required reviews: the rest repeats the verdict on {third}"
    );
    assert!(why(&out).ends_with(&said), "{out}");
    assert_eq!(lane.handoff().0, 0);

    let (code, out) = grant("orchestrator");
    assert_eq!(code, 0, "the rerun used no recheck: {out}");
    script(&lane, &runs);
    assert_eq!(why(&smoked(&lane)), "review not complete");
    recheck(&lane, &runs, std::slice::from_ref(&r), "open", "no");
    let [before, _] = asked(&lane);
    let out = smoked(&lane);
    assert_eq!(
        asked(&lane)[0],
        before + 1,
        "the rerun is no attempt: {out}"
    );
    assert!(!why(&out).contains("nobody judged"), "{out}");
    let again = grant("orchestrator").1.to_string();
    assert!(again.contains("another is the owner's"), "{again}");

    // What the required review raises on a commit is no reason to recheck that commit.
    let runs = with(tidied(json!([]), json!([]), json!([])), json!([]));
    let lane = required_lane(&runs);
    assert_eq!(smoked(&lane)["stopped"], Value::Null);
    let lost = json!([{"severity": "risk", "title": "lost", "body": "b", "path": "lib.rs",
        "line": 1}]);
    script(&lane, &with(runs, lost));
    fix(&lane, 1);
    for _ in 0..2 {
        assert_eq!(smoked(&lane)["stopped"]["findings"][0]["title"], "lost");
        assert_eq!(asked(&lane), [0, 2]);
    }
}

#[test]
fn a_standing_no_stays_through_a_required_rerun() {
    let mut runs = tidied(json!([]), json!([]), risks(&["r"]));
    let loss = says("# Review: loss", json!({"findings": []}));
    runs.as_array_mut().unwrap().insert(0, loss);
    let lane = required_lane(&runs);
    smoked(&lane);
    let r = titled(&lane, "r");
    for (n, ruling) in ["open", "open", "fixed"].into_iter().enumerate() {
        commit_lib(&lane, &format!("a\n{}", "fix\n".repeat(n + 1)));
        match n {
            2 => recheck(&lane, &runs, std::slice::from_ref(&r), ruling, "no"),
            _ => recheck_raising(&lane, &runs, &[(&r, ruling)], json!([]), "no"),
        }
        smoked(&lane);
    }
    commit_lib(&lane, "a\nmore\n");
    let out = smoked(&lane);
    assert_eq!(lane.prompts("# Recheck the fix").len(), 3);
    assert_eq!(newest(&lane, "merge_verdict")["decision"], "no", "{out}");
}

/// With no working `bwrap` (macOS, some CI runners) none is started.
fn boxes() -> bool {
    let bwrap = Command::new("bwrap")
        .args(["--unshare-all", "--ro-bind", "/", "/", "true"])
        .output();
    bwrap.is_ok_and(|out| out.status.success())
}

fn extra_tools(lane: &Lane) -> String {
    let home = lane.dir.path().join("home");
    let agy = ".gemini/antigravity-cli/antigravity-oauth-token-unified";
    for file in [
        ".config/cursor/auth.json",
        agy,
        &format!("{agy}-session"),
        "private",
    ] {
        std::fs::create_dir_all(home.join(file).parent().unwrap()).unwrap();
        std::fs::write(home.join(file), "PRIVATE").unwrap();
    }
    let reach = r#"cat > /tmp/prompt
grep -q '/repo' /tmp/prompt && grep -q 'lib.rs' /tmp/prompt || exit 9
wrote=no; { echo x >> /repo/lib.rs; } 2>/dev/null && wrote=yes
title="here:$(ls) wrote:$wrote home:$(cat "$HOME/private" 2>/dev/null) secret:$SECRET_TOKEN repo:$(head -1 /repo/lib.rs)"
found="{\\\"findings\\\":[{\\\"severity\\\":\\\"blocker\\\",\\\"title\\\":\\\"$title\\\",\\\"body\\\":\\\"b\\\",\\\"path\\\":\\\"/repo/lib.rs\\\",\\\"line\\\":1}]}"
"#;
    let cursor = r#"printf '%s\n' "{\"is_error\":false,\"result\":\"Reading {it}. $found\",\"usage\":{\"inputTokens\":7}}""#;
    let agy = r#"printf '%s\n' '{"event":"init","init":{"agent":"extra-reviewer"}}' "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"$found\"}}""#;
    for (tool, says) in [("cursor-agent", cursor), ("agy", agy)] {
        let bin = lane.dir.path().join("bin").join(tool);
        std::fs::write(&bin, format!("#!/bin/sh\n{reach}{says}\n")).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&bin, mode).unwrap();
    }
    home.to_str().unwrap().to_string()
}

fn extra_lane(runs: &Value, rules: &str) -> (Lane, String) {
    let lane = claimed_in("lean4", runs.clone(), rules);
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    let home = extra_tools(&lane);
    (lane, home)
}

/// From inside, neither can write the checkout, read the home folder or the caller's variables,
/// nor start in the checkout.
#[test]
fn extra_reviewers_block_nothing_and_only_read() {
    let runs = lean("yes", json!([]), json!([]));
    let (plain, home) = extra_lane(&runs, "");
    let verify = ["verify", "--work", "1"];
    let env = |home: &str, listed: &str| {
        let pairs = [
            ("HOME", home),
            ("SECRET_TOKEN", "PRIVATE"),
            ("CHAPERONE_EXTRA_REVIEWERS", listed),
        ];
        pairs.map(|(k, v)| (k.to_string(), v.to_string()))
    };
    let run = |lane: &Lane, env: &[(String, String)]| {
        let env: Vec<_> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let (code, out) = lane.run_env("lane", &verify, &env);
        assert_eq!(code, 0, "{out}");
        out
    };
    let without = run(&plain, &env(&home, ""));
    assert!(plain.review().get("extra").is_none());

    let (lane, home) = extra_lane(&runs, "");
    let listed = env(&home, "agy, cursor-agent");
    let out = run(&lane, &listed);
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(steps(&out), steps(&without));
    assert_eq!(lane.review()["verdict"], plain.review()["verdict"]);
    assert_eq!(lane.findings().len(), plain.findings().len());
    let of_review = |out: &Value| {
        let steps = out["steps"].as_array().unwrap();
        steps
            .iter()
            .find(|s| s["check"] == "review")
            .unwrap()
            .clone()
    };
    let extra = of_review(&out)["extra"].clone();
    assert_eq!(extra, lane.review()["extra"]);
    for (row, (name, here, usage)) in extra.as_array().unwrap().iter().zip([
        ("agy", "", Value::Null),
        ("cursor-agent", "", json!({"inputTokens": 7})),
    ]) {
        assert_eq!(row["reviewer"], name);
        assert_eq!(row["ran"], boxes(), "{row}");
        if !boxes() {
            assert!(row["error"].as_str().unwrap().contains("bwrap"), "{row}");
            continue;
        }
        let f = &row["findings"][0];
        let title = format!("here:{here} wrote:no home: secret: repo:a");
        assert_eq!(f["title"], title, "{row}");
        assert_eq!(
            (&f["found_by"], &f["status"]),
            (&json!(name), &json!("unconfirmed"))
        );
        assert_eq!((&f["path"], &row["usage"]), (&json!("lib.rs"), &usage));
    }
    assert_eq!(of_review(&run(&lane, &listed))["extra"], extra);
    git(
        &lane.wt,
        &["commit", "-qam", "more"],
        &[("lib.rs", b"a\nc\n")],
    );
    lane.smoke();
    assert!(of_review(&run(&lane, &listed)).get("extra").is_none());
    assert!(lane.review().get("extra").is_none());

    let no = lean("no", risk("r"), json!([]));
    let (lane, home) = extra_lane(&no, "");
    let listed = env(&home, "agy");
    run(&lane, &listed);
    assert_eq!(lane.review()["extra"].as_array().unwrap().len(), 1);
    let f = titled(&lane, "r");
    commit_lib(&lane, "a\nfixed\n");
    lane.smoke();
    recheck_raising(&lane, &no, &[(&f, "fixed")], json!([]), "yes");
    run(&lane, &listed);
    let review = lane.review();
    assert_eq!(review["rechecked_from"], f["check_event_id"]);
    assert!(review.get("extra").is_none(), "{review}");
}

#[test]
fn the_repos_list_of_extra_reviewers_wins() {
    let runs = lean("yes", json!([]), json!([]));
    for (rules, listed, says) in [
        ("[review]\nextra = []\n", "agy", Ok(0)),
        ("[review]\nextra = [\"agy\"]\n", "cursor-agent", Ok(1)),
        (
            "[review]\nextra = [\"gemini\"]\n",
            "agy",
            Err("[review] extra names"),
        ),
        ("", "gemini", Err("CHAPERONE_EXTRA_REVIEWERS names")),
    ] {
        let (lane, home) = extra_lane(&runs, rules);
        let env = [
            ("HOME", home.as_str()),
            ("CHAPERONE_EXTRA_REVIEWERS", listed),
        ];
        let (code, out) = lane.run_env("lane", &["verify", "--work", "1"], &env);
        assert_eq!(code, 0, "{out}");
        match says {
            Ok(n) => {
                let review = lane.review();
                let rows = review["extra"].as_array().map_or(&[][..], Vec::as_slice);
                assert_eq!(rows.len(), n, "{review}");
                assert!(rows.iter().all(|r| r["reviewer"] == "agy"), "{review}");
            }
            Err(says) => {
                let why = out["stopped"]["why"].as_str().unwrap();
                assert!(why.contains(says), "{why}");
                assert!(why.contains("cursor-agent, agy"), "{why}");
                assert_eq!(lane.prompts("# Review and merge verdict").len(), 0);
            }
        }
    }
}

fn finds(lane: &Lane, name: &str, found: &[(&str, &str)]) {
    let found = found.iter().map(|(severity, title)| {
        json!({"severity": severity, "title": title, "body": "b".repeat(601), "path": "/repo/lib.rs",
            "line": 1})
    });
    let text = json!({"findings": found.collect::<Vec<_>>()}).to_string();
    let says = match name {
        "agy" => vec![
            json!({"event": "init", "init": {"agent": "extra-reviewer"}}),
            json!({"event": "result", "result": {"status": "SUCCESS", "response": text,
                "usage": {"total_tokens": 40}}}),
        ],
        _ => vec![json!({"is_error": false, "result": text, "usage": {"inputTokens": 7}})],
    };
    let says: String = says.iter().map(|l| format!("{l}\n")).collect();
    let script = format!("#!/bin/sh\ncat > /dev/null\ncat <<'END'\n{says}END\n");
    std::fs::write(lane.dir.path().join("bin").join(name), script).unwrap();
}

fn found_key(by: &str, path: &str, title: &str) -> String {
    let found = json!({"findings": [{"severity": "risk", "title": title, "body": "b",
        "path": path, "line": 1}]});
    review::findings(by, found).unwrap()[0].finding_key.clone()
}

fn extra_key(tool: &str, title: &str) -> String {
    found_key(tool, "/repo/lib.rs", title)
}

const CHECKS: &str = "# Check what other reviewers found";

fn checking(mut runs: Value, ruled: &[(&str, &str, Option<&str>)]) -> Value {
    let rulings = ruled.iter().map(|(key, verdict, same)| {
        json!({"key": key, "verdict": verdict, "why": format!("lib.rs:1 {verdict}"),
            "same_as": same})
    });
    let said = json!({"rulings": rulings.collect::<Vec<_>>()});
    runs.as_array_mut().unwrap().insert(0, says(CHECKS, said));
    runs
}

fn verify_extra(lane: &Lane, home: &str, found: [&[(&str, &str)]; 2]) -> Value {
    for (name, found) in ["agy", "cursor-agent"].iter().zip(found) {
        finds(lane, name, found);
    }
    let env = [
        ("HOME", home),
        ("CHAPERONE_EXTRA_REVIEWERS", "agy,cursor-agent"),
    ];
    let (code, out) = lane.run_env("lane", &["verify", "--work", "1"], &env);
    assert_eq!(code, 0, "{out}");
    out
}

#[test]
fn a_confirmed_extra_finding_blocks_and_a_dropped_one_keeps_its_reason() {
    if !boxes() {
        return;
    }
    let (real, wrong) = (extra_key("agy", "real"), extra_key("agy", "wrong"));
    let shaky = extra_key("cursor-agent", "shaky");
    let ruled = [
        (&*real, "verified", None),
        (&*wrong, "refuted", None),
        (&*shaky, "unproven", None),
    ];
    let runs = checking(lean("yes", json!([]), json!([])), &ruled);
    let (lane, home) = extra_lane(&runs, "");
    let found: [&[_]; 2] = [
        &[("risk", "real"), ("blocker", "wrong")],
        &[("risk", "shaky")],
    ];
    let out = verify_extra(&lane, &home, found);
    assert_eq!(out["stopped"]["check"], "review", "{out}");
    let stopped = out["stopped"]["findings"].as_array().unwrap();
    assert_eq!(stopped.len(), 1, "{out}");
    assert_eq!(stopped[0]["title"], "real");
    assert_eq!(stopped[0]["found_by"], json!(["agy"]));
    assert_eq!(titled(&lane, "real")["body_truncated"], true);
    let review = lane.review();
    let status = |row: usize, title: &str| {
        let found = review["extra"][row]["findings"].as_array().unwrap();
        let f = found.iter().find(|f| f["title"] == title).unwrap();
        (f["status"].clone(), f["reason"].clone())
    };
    assert_eq!(status(0, "real").0, "confirmed");
    let dropped = |why: &str| (json!("dropped"), json!(why));
    assert_eq!(status(0, "wrong"), dropped("lib.rs:1 refuted"));
    assert_eq!(status(1, "shaky"), dropped("lib.rs:1 unproven"));
    let out = lane.run("lane", &["stats", "--work", "1"]).1;
    let cohort = &out["cohort"]["extra_reviewers"];
    assert_eq!(*cohort, out["lanes"][0]["extra_reviewers"]);
    let agy = json!({"runs": 1, "skipped": 0, "answered": 1, "findings": 2, "confirmed": 1, "dropped": 1,
        "tokens": {"total_tokens": 40}});
    assert_eq!(cohort["agy"], agy);
    assert_eq!(cohort["cursor-agent"]["dropped"], 1);
}

#[test]
fn a_reviewer_that_missed_three_runs_is_skipped_and_said_to_be() {
    if !boxes() {
        return;
    }
    let runs = lean("yes", json!([]), json!([]));
    let (lane, home) = extra_lane(&runs, "");
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let miss = json!({"check": "review", "producer": {"kind": "harness"},
        "extra": [{"reviewer": "agy", "ran": false, "error": "no answer"}]});
    for _ in 0..3 {
        let sql = "INSERT INTO events (lane_id, kind, payload_json, at) VALUES
            (9, 'check.finished', ?1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))";
        conn.execute(sql, [miss.to_string()]).unwrap();
    }
    let out = verify_extra(&lane, &home, [&[("risk", "never raised")], &[]]);
    let steps = out["steps"].as_array().unwrap();
    let step = steps.iter().find(|s| s["check"] == "review").unwrap();
    let agy = &step["extra"][0];
    let why = agy["skipped"].as_str().unwrap();
    assert!(why.starts_with("no answer in its last 3 runs"), "{agy}");
    assert!(agy["since"].is_string() && agy.get("elapsed_ms").is_none());
    assert_eq!((&agy["ran"], &agy["findings"]), (&json!(false), &json!([])));
    assert_eq!(step["extra"][1]["ran"], true, "{step}");
    let stats = lane.run("lane", &["stats", "--work", "1"]).1;
    let agy = &stats["cohort"]["extra_reviewers"]["agy"];
    assert_eq!((&agy["runs"], &agy["skipped"]), (&json!(0), &json!(1)));
    assert_eq!(agy["resting"], format!("skipped, {why}"));
}

#[test]
fn a_bug_two_reviewers_found_is_stored_once_with_both() {
    if !boxes() {
        return;
    }
    let (a, c) = (extra_key("agy", "lost"), extra_key("cursor-agent", "gone"));
    for (ruled, main, names) in [
        (
            [(&*a, "verified", None), (&*c, "verified", Some(&*a))],
            json!([]),
            json!(["agy", "cursor-agent"]),
        ),
        (
            [(&*a, "verified", Some(&*c)), (&*c, "verified", None)],
            json!([]),
            json!(["agy", "cursor-agent"]),
        ),
        (
            [(&*a, "verified", Some(&*c)), (&*c, "verified", Some(&*a))],
            json!([]),
            json!(["agy", "cursor-agent"]),
        ),
        (
            [
                (&*a, "verified", Some(&*c)),
                (&*c, "verified", Some("MAIN")),
            ],
            risk("same"),
            json!(["lean", "agy", "cursor-agent"]),
        ),
        (
            [(&*a, "verified", Some("MAIN")), (&*c, "refuted", None)],
            json!([{"severity": "question", "title": "same", "body": "b", "path": "lib.rs",
                "line": 1, "kind": "behaviour"}]),
            json!(["lean", "agy"]),
        ),
    ] {
        let main_key = found_key("lean", "lib.rs", "same");
        let ruled = ruled
            .map(|(k, v, same)| (k, v, same.map(|s| if s == "MAIN" { &*main_key } else { s })));
        let runs = checking(lean("yes", main, json!([])), &ruled);
        let (lane, home) = extra_lane(&runs, "");
        let out = verify_extra(&lane, &home, [&[("risk", "lost")], &[("risk", "gone")]]);
        let review = lane.review();
        assert_eq!(review["findings"].as_array().unwrap().len(), 1, "{review}");
        let stopped = &out["stopped"]["findings"];
        assert_eq!(stopped.as_array().unwrap().len(), 1, "{out}");
        assert_eq!(stopped[0]["found_by"], names);
        assert_eq!(stopped[0]["severity"], "risk");
        assert_eq!(review["extra"][0]["findings"][0]["status"], "confirmed");
    }
}

#[test]
fn extra_findings_nothing_ruled_on_stay_unconfirmed() {
    if !boxes() {
        return;
    }
    let runs = lean("yes", json!([]), json!([]));
    let (lane, home) = extra_lane(&runs, "");
    let many = ["a", "b", "c", "d", "e", "f"].map(|t| ("question", t));
    let many = [&many[..], &[("blocker", "worst")]].concat();
    let out = verify_extra(&lane, &home, [&many, &[]]);
    assert_eq!(out["stopped"], Value::Null, "{out}");
    let review = lane.review();
    assert_eq!(review["complete"], true);
    assert_eq!(review["findings"], json!([]));
    assert_eq!(review["extra_check"]["ran"], false);
    assert!(review["extra_check"]["error"].is_string(), "{review}");
    let agy = &review["extra"][0];
    assert_eq!(agy["not_checked"], 2);
    let found = agy["findings"].as_array().unwrap();
    assert!(found.iter().all(|f| f["status"] == "unconfirmed"), "{agy}");
    let asked = lane.prompts(CHECKS);
    let offered = asked[0].split("## To rule on\n").nth(1).unwrap();
    assert_eq!(offered.matches("\"key\"").count(), 5, "{offered}");
    assert!(offered.contains("\"worst\""), "{offered}");

    let (lane, home) = extra_lane(&runs, "");
    verify_extra(&lane, &home, [&[], &[]]);
    assert_eq!(lane.prompts(CHECKS).len(), 0);
    assert!(lane.review().get("extra_check").is_none());
}

fn tail_lane() -> Lane {
    let lane = unsmoked_tail_lane();
    lane.smoke();
    std::fs::remove_file(lane.wt.join("smoke.sh")).unwrap();
    lane
}

/// Verified all the same: only the ready gate asks for a smoke.
fn unsmoked_tail_lane() -> Lane {
    let lane = claimed(claude(json!({"findings": []}), json!([])));
    let bin = lane.dir.path().join("bin");
    let at = bin.display();
    let gh = format!(
        r#"echo "$*" >> {at}/gh.log
case "$1 $2" in
"pr create") cat > /dev/null; echo https://github.com/o/r/pull/7;;
"api graphql") cat {at}/pr.json;;
"api repos/o/r/pulls/7") cat > /dev/null;;
"run view") printf 'test\tRun\t2026-01-01T00:00:00.0Z \033[31mFAIL\033[0m it_broke\n';;
esac"#
    );
    let herdr = format!(
        r#"[ "$2" = list ] && exec cat {at}/agents.json
[ -e {at}/refuse ] && exit 1
echo "$4" >> {at}/prompts"#
    );
    let systemctl = format!("cat {at}/timer");
    for (name, body) in [("gh", gh), ("herdr", herdr), ("systemctl", systemctl)] {
        let file = bin.join(name);
        std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&file, mode).unwrap();
    }
    std::fs::write(bin.join("timer"), "active\n").unwrap();
    lane.agent("idle");
    let origin = lane.dir.path().join("origin.git");
    let origin = origin.to_str().unwrap();
    git(
        &lane.wt,
        &["init", "-q", "--bare", "-b", "main", origin],
        &[],
    );
    git(&lane.wt, &["remote", "add", "origin", origin], &[]);
    git(&lane.wt, &["push", "-q", "origin", "main"], &[]);
    lane.plan("1. do it\n");
    lane.commit();
    lane.answer("lane", "accept");
    lane
}

const RUNS: &str = "COMPLETED SUCCESS";

impl Lane {
    fn agent(&self, status: &str) {
        let agent = json!([{"name": "lane", "agent_status": status}]);
        let agents = if status.is_empty() { json!([]) } else { agent };
        let list = json!({"result": {"agents": agents}}).to_string();
        std::fs::write(self.dir.path().join("bin/agents.json"), list).unwrap();
    }

    fn words(&self) {
        let file = self.dir.path().join("words.json");
        let words = json!({"summary": "stored", "brief": {"goal": "g", "merge_case": "m"}});
        std::fs::write(&file, words.to_string()).unwrap();
        let args = ["work", "words", "1", file.to_str().unwrap()];
        assert_eq!(self.run("lane", &args).0, 0);
    }

    fn hands_off(&self) -> Value {
        let (code, out) = self.run("lane", &["verify", "--work", "1", "--hand-off"]);
        assert_eq!(code, 0, "{out}");
        out
    }

    fn github(&self, checks: &[(&str, &str)], suite: &str, change: Value) {
        let checks: Vec<_> = checks
            .iter()
            .map(|(name, said)| match *said {
                "" => json!({"name": name, "status": "IN_PROGRESS", "conclusion": null}),
                _ => json!({"name": name, "status": "COMPLETED", "conclusion": said,
                    "databaseId": 42}),
            })
            .collect();
        let mut pr = json!({"state": "OPEN", "mergeable": "MERGEABLE", "headRefOid": self.head(),
        "commits": {"nodes": [{"commit": {
            "checkSuites": {"nodes": [{"status": "QUEUED", "workflowRun": null},
                {"status": suite.split(' ').next(), "conclusion": suite.split(' ').nth(1),
                        "workflowRun": {"databaseId": 1}}]},
            "statusCheckRollup": {"contexts": {"totalCount": checks.len(), "nodes": checks}},
        }}]}});
        for (key, value) in change.as_object().unwrap() {
            pr[key] = value.clone();
        }
        let answer = json!({"data": {"p0": {"pullRequest": pr}}}).to_string();
        std::fs::write(self.dir.path().join("bin/pr.json"), answer).unwrap();
    }

    fn queue_run(&self) -> String {
        let (code, out) = self.run("owner", &["queue", "run"]);
        assert_eq!(code, 0, "{out}");
        assert!(out["ci"].is_array(), "{out}");
        out["ci"][0]["did"].as_str().unwrap_or_default().into()
    }

    fn told(&self) -> Vec<String> {
        let prompts = std::fs::read_to_string(self.dir.path().join("bin/prompts"));
        prompts
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    fn later(&self, mins: i64) {
        let ago =
            |at: &str| format!("{at} = strftime('%Y-%m-%dT%H:%M:%fZ', {at}, '-{mins} minutes')");
        let sql = format!(
            "UPDATE events SET {}; UPDATE lanes SET {}, {}, {}",
            ago("at"),
            ago("last_heartbeat_at"),
            ago("claimed_at"),
            ago("created_at")
        );
        rusqlite::Connection::open(&self.db)
            .unwrap()
            .execute_batch(&sql)
            .unwrap();
    }

    fn row(&self) -> Value {
        let mut lanes = Command::new(BIN);
        let out = lanes.arg("--db").arg(&self.db).arg("lanes").output();
        let mut out: Value = serde_json::from_slice(&out.unwrap().stdout).unwrap();
        out["data"]["items"][0].take()
    }
}

#[test]
fn a_green_ci_hands_the_lane_off_with_no_turn_of_its_session() {
    let lane = unsmoked_tail_lane();
    lane.words();
    std::fs::write(lane.wt.join("s.sh"), "echo it ran\n").unwrap();
    let args = ["verify", "--work", "1", "--smoke", "s.sh", "--hand-off"];
    let out = lane.run("lane", &args).1;
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert!(!lane.wt.join("s.sh").exists());
    assert_eq!(out["hand_off"]["did"], "waits for CI", "{out}");
    assert_eq!(out["hand_off"]["pr"], "o/r#7");
    let origin = lane.dir.path().join("origin.git");
    assert_eq!(git(&origin, &["rev-parse", "feat"], &[]), lane.head());

    let events = lane.events("1");
    assert_eq!(lane.hands_off()["hand_off"]["did"], "nothing");
    assert_eq!(lane.events("1"), events);
    let asked = std::fs::read_to_string(lane.dir.path().join("bin/gh.log")).unwrap();
    assert_eq!(asked.matches("pr create").count(), 1);
    assert!(!asked.contains("PATCH"), "{asked}");

    lane.github(
        &[("test", ""), ("lint", "SUCCESS")],
        "IN_PROGRESS",
        json!({}),
    );
    lane.later(31);
    let row = lane.row();
    assert_eq!(
        (&row["step"], &row["lane"], &row["why"]),
        (
            &json!("waiting for CI"),
            &json!("working"),
            &json!("waiting for CI")
        )
    );
    assert_eq!(lane.queue_run(), "waits");
    assert_eq!(lane.told(), [""; 0], "it is not quiet");

    lane.agent("");
    lane.github(&[("test", "SUCCESS"), ("lint", "SKIPPED")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "handed off");
    let handoff = lane.last_handoff();
    assert_eq!(
        (
            &handoff["summary"],
            &handoff["commit"],
            &handoff["pull_request"]
        ),
        (&json!("stored"), &json!(lane.head()), &json!("o/r#7"))
    );
    assert_eq!(handoff["next_action"], "needs you: review and merge o/r#7");
    assert_eq!(lane.row()["step"], "ready");
    assert_eq!(lane.queue_run(), "");
    assert_eq!(lane.hands_off()["hand_off"]["did"], "nothing");
    assert_eq!(lane.events("kind = 'phase.entered'"), 1);
    assert_eq!(lane.told(), [""; 0]);
}

#[test]
fn a_lane_is_woken_once_when_its_ci_cannot_end_green() {
    type Case = (
        &'static [(&'static str, &'static str)],
        Value,
        i64,
        &'static [&'static str],
    );
    let cases: [Case; 4] = [
        (
            &[("test", "FAILURE"), ("lint", "")],
            json!({}),
            0,
            &["CI is red: test", "FAIL it_broke"],
        ),
        (
            &[("test", "")],
            json!({"mergeable": "CONFLICTING"}),
            0,
            &["conflicts with its base"],
        ),
        (
            &[("test", "")],
            json!({"state": "CLOSED"}),
            0,
            &["was closed"],
        ),
        (
            &[("test", "")],
            json!({}),
            60,
            &["not done after 60 minutes: test not finished"],
        ),
    ];
    for (checks, change, mins, says) in cases {
        let lane = tail_lane();
        lane.words();
        lane.hands_off();
        lane.github(checks, "IN_PROGRESS", change);
        if mins > 0 {
            lane.later(mins - 1);
            assert_eq!(lane.queue_run(), "waits");
            lane.later(1);
        }
        lane.agent("");
        assert_eq!(lane.queue_run(), "waits", "{says:?}: nobody to tell");
        lane.agent("idle");
        assert_eq!(lane.queue_run(), "woken", "{says:?}");
        assert_eq!(lane.queue_run(), "");
        let told = lane.told();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].starts_with("Chaperone (ci): o/r#7 at "), "{told:?}");
        for part in says {
            assert!(told[0].contains(part), "{part}: {told:?}");
        }
        assert_eq!(lane.events("kind = 'phase.entered'"), 0);
        assert_ne!(lane.row()["step"], "waiting for CI");
        // The lane may wait again on the same head, as after a rerun.
        assert_eq!(lane.hands_off()["hand_off"]["did"], "waits for CI");
    }
}

#[test]
fn a_ci_not_known_to_be_green_is_waited_for() {
    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    let green: &[(&str, &str)] = &[("test", "SUCCESS")];
    lane.github(green, RUNS, json!({"headRefOid": "0123456789"}));
    assert_eq!(lane.queue_run(), "waits", "another head's checks");
    lane.github(green, "IN_PROGRESS", json!({}));
    assert_eq!(lane.queue_run(), "waits", "a job that is not listed yet");
    lane.github(green, RUNS, json!({"mergeable": "UNKNOWN"}));
    assert_eq!(lane.queue_run(), "waits", "it may conflict");
    std::fs::remove_file(lane.dir.path().join("bin/pr.json")).unwrap();
    assert_eq!(lane.queue_run(), "waits", "GitHub gave no answer");
    lane.github(&[], RUNS, json!({}));
    lane.later(9);
    assert_eq!(lane.queue_run(), "waits", "no check yet");
    assert_eq!(lane.events("kind = 'phase.entered'"), 0);
    assert_eq!(lane.told(), [""; 0]);
    lane.later(1);
    assert_eq!(lane.queue_run(), "handed off");
    let next = lane.last_handoff()["next_action"].take();
    assert!(next.as_str().unwrap().contains("has no checks"), "{next}");
}

#[test]
fn a_wait_ends_when_a_gate_refuses_or_the_lane_moves_on() {
    let lane = unsmoked_tail_lane();
    lane.words();
    lane.hands_off();
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "woken");
    assert!(
        lane.told()[0].contains("the ready handoff was refused"),
        "{:?}",
        lane.told()
    );
    assert_eq!(lane.events("kind = 'phase.entered'"), 0);

    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    commit_lib(&lane, "a\nb\nc\n");
    assert_eq!(lane.queue_run(), "ended");
    assert_eq!(lane.queue_run(), "");
    assert_eq!(lane.events("kind = 'phase.entered'"), 0);
    assert_eq!(lane.told(), [""; 0]);

    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    lane.github(&[], RUNS, json!({"mergeable": "CONFLICTING"}));
    let told = "attention record --work 1 --type prompted --by orchestrator --note n \
                --idempotency-key update:abc";
    let told: Vec<_> = told.split_whitespace().collect();
    assert_eq!(lane.run("owner", &told).0, 0);
    assert_eq!(lane.queue_run(), "", "the update prompt said it");
    assert_eq!(lane.told(), [""; 0]);
}

#[test]
fn a_hand_off_nothing_would_finish_is_refused() {
    let lane = tail_lane();
    let out = lane.hands_off();
    assert_eq!(out["stopped"]["check"], "words", "{out}");
    assert!(
        out["stopped"]["why"]
            .as_str()
            .unwrap()
            .contains("work words 1")
    );
    lane.words();
    std::fs::write(lane.dir.path().join("bin/timer"), "inactive\n").unwrap();
    let events = lane.events("1");
    let (code, err) = lane.run("lane", &["verify", "--work", "1", "--hand-off"]);
    assert_eq!(code, 1, "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("chaperone timer install"),
        "{err}"
    );
    assert_eq!(lane.events("1"), events);
    assert!(!lane.dir.path().join("bin/gh.log").exists());
}

#[test]
fn a_workflow_that_could_not_start_is_red_and_a_lost_prompt_is_sent_again() {
    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    let green: &[(&str, &str)] = &[("bot", "SUCCESS")];
    lane.github(green, "COMPLETED STARTUP_FAILURE", json!({}));
    let refuse = lane.dir.path().join("bin/refuse");
    std::fs::write(&refuse, "").unwrap();
    assert_eq!(lane.queue_run(), "failed");
    std::fs::remove_file(refuse).unwrap();
    assert_eq!(lane.queue_run(), "woken");
    assert_eq!(lane.queue_run(), "");
    let told = lane.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("ended as STARTUP_FAILURE"), "{told:?}");
    assert_eq!(lane.events("kind = 'phase.entered'"), 0);
}

#[test]
fn a_blocked_lane_is_refused_and_a_reopened_one_waits_again() {
    let lane = tail_lane();
    lane.words();
    let update = |status: &str| {
        let args = ["work", "update", "1", "--status", status, "--reason", "r"];
        let conn = rusqlite::Connection::open(&lane.db).unwrap();
        let sql = "SELECT updated_at FROM lanes";
        let at: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        let at = ["--expected-updated-at", &at];
        let (code, out) = lane.run("lane", &[&args[..], &at].concat());
        assert_eq!(code, 0, "{out}");
    };
    update("active");
    update("blocked");
    let out = lane.hands_off();
    assert!(
        out["stopped"]["why"]
            .as_str()
            .unwrap()
            .contains("the lane is blocked"),
        "{out}"
    );
    assert!(!lane.dir.path().join("bin/gh.log").exists());
    update("active");
    lane.hands_off();
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "handed off");
    update("cancelled");
    update("queued");
    let wt = lane.wt.to_str().unwrap();
    let claim = ["work", "claim", "1", "--worktree", wt, "--branch", "feat"];
    assert_eq!(lane.run("lane", &claim).0, 0);
    lane.words();
    assert_eq!(lane.hands_off()["hand_off"]["did"], "waits for CI");
}
