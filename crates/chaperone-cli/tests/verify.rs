//! `verify` through the binary on a lane, with `chaperone-fake` as
//! `claude`. The fake is the workspace's binary beside this
//! one, so these tests need the workspace built (`cargo nextest run
//! --workspace` builds it).

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chaperone_core::ledger::{Actor, Ledger, lock_lane};
use chaperone_core::review;
use common::boxes;
use common::git_with as git;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

const EXPLAIN: &str = "# The change in plain words";

/// Lane 1 in a ledger, its worktree, and the fake's directory.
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
        let json = json!({"summary": "s", "status": "review", "ready": true, "commit": self.head(),
            "brief": {"problem": "p", "solution": "s"}});
        std::fs::write(&file, json.to_string()).unwrap();
        self.run("lane", &["work", "handoff", "1", file.to_str().unwrap()])
    }

    fn sessions(&self) -> usize {
        let log = std::fs::read_to_string(self.dir.path().join("bin/claude.log"));
        let log = log.unwrap_or_default();
        log.lines()
            .filter(|l| !l.contains(EXPLAIN) && !l.contains("# Tidy: "))
            .count()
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
}

/// A Claude session's answer to the prompt that starts with `header`.
fn says(header: &str, answer: Value) -> Value {
    let result = json!({"type": "result", "subtype": "success", "is_error": false,
        "structured_output": answer, "session_id": header});
    json!({"when": header, "stdout": result.to_string()})
}

/// Claude's one review: it finds nothing and says yes.
fn clean() -> Value {
    lean("yes", json!([]), json!([]))
}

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

fn claimed_on(claude: Value, rules: &str) -> Lane {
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
    std::os::unix::fs::symlink(&fake, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), played(&claude)).unwrap();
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
    lane
}

fn on_lean7(claude: Value, rules: &str) -> Lane {
    let lane = claimed_on(claude, rules);
    common::restamp(&lane.db, 1, "lean7");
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

fn step<'a>(out: &'a Value, check: &str) -> &'a Value {
    let mut steps = out["steps"].as_array().unwrap().iter();
    steps.rfind(|s| s["check"] == check).unwrap()
}

/// With a smoke claimed, a clean verify runs every step and the ready handoff passes; the same tree again replays every
/// step and starts no session. A new commit is refused ready until verify
/// runs on it.
#[test]
fn a_lane_is_ready_only_on_a_commit_verify_passed() {
    let lane = lane(clean());
    lane.smoke();
    let out = lane.verify();
    let all = |replayed| {
        ["tidy", "diff", "review", "tests", "verdict"].map(|c| (c.into(), true, replayed))
    };
    assert_eq!(
        (steps(&out), &out["stopped"]),
        (all(false).into(), &Value::Null)
    );
    assert_eq!(lane.sessions(), 1);
    assert_eq!(steps(&lane.verify()), all(true));
    assert_eq!(lane.sessions(), 1);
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
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_ready_handoff_wakes_the_orchestrator() {
    let lane = lane(clean());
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
    let stub =
        format!("[ \"$2\" = list ] && echo '{agents}' && exit\necho \"$4\" >> {prompts:?}\n");
    common::program(&herdr, stub);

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
    let lane = claimed_on(clean(), "");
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

/// A plan with no case and a verdict with nothing a user would meet write
/// no `cases` step.
#[test]
fn a_plan_with_no_case_writes_no_cases_and_no_reviewers_asks_gh_nothing() {
    let lane = claimed_on(clean(), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lane.events("payload_json->>'check' = 'cases'"), 0);
    assert_eq!(lane.handoff().0, 0);
    // A profile with no reviewers asks gh nothing.
    let log = lane.dir.path().join("gh.log");
    let gh = lane.dir.path().join("bin/gh");
    common::program(&gh, format!("echo \"$*\" >> {log:?}\n"));
    let file = lane.dir.path().join("handoff.json");
    let json = json!({"summary": "s", "status": "review", "ready": true,
        "commit": lane.head(), "pull_request": "o/r#7", "brief": {"problem": "p", "solution": "s"}});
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
/// its checkout's `checkout_ms`; verify prints them per step
/// with the round's total, and `stats` folds them per step. A second verify
/// replays every step (no time moved a key) and prints this round's time
/// for each; an amend's carried review adds no time to `stats`.
#[test]
fn a_verify_round_records_and_prints_each_steps_time() {
    let lane = claimed_on(clean(), "");
    lane.plan("1. do it\n");
    lane.commit();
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
        if step["check"] != "tidy" {
            assert_eq!(step["checkout_ms"], p["checkout_ms"]);
            let checks_out = step["check"] == "review" || step["check"] == "tests";
            assert_eq!(p["checkout_ms"].is_u64(), checks_out, "{p}");
        }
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
    let replayed = ["tidy", "diff", "review", "tests", "verdict"].map(|c| (c.into(), true, true));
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
    assert!(
        step(&amend, "review").get("carried_from").is_some(),
        "{amend}"
    );
    let timing = &read_stats()["lanes"][0]["timing"];
    assert_eq!(timing["review"], stats["lanes"][0]["timing"]["review"]);
}

/// The ready handoff asks the base profile's reviewers on the PR it names
/// (as the `gh pr create` fallback does, as a URL or `owner/repo#N`), but the author and those who
/// reviewed: a failed request still records the handoff and says why, the
/// same handoff again asks them, and once GitHub lists them nobody is asked.
/// A handoff that does not enter ready, or a dry run, asks no one; a team
/// named `o/core` is not asked while GitHub lists it by its slug, and the
/// team `o/me` is asked though the author's login is `me`.
#[test]
fn a_ready_handoff_requests_the_reviewers_once() {
    let rules = "[pr]\nreviewers = [\"ana\", \"bo\", \"Me\", \"o/core\", \"o/me\"]\n";
    let lane = claimed_on(clean(), rules);
    let (bin, gh) = (lane.dir.path().join("bin"), lane.dir.path().join("bin/gh"));
    let view = |mut requested: Vec<Value>| {
        requested.push(json!({"__typename": "Team", "slug": "core"}));
        let v = json!({"author": {"login": "me"}, "reviewRequests": requested,
            "latestReviews": [{"author": {"login": "BO"}}]});
        std::fs::write(bin.join("view.json"), v.to_string()).unwrap();
    };
    view(vec![json!({"login": "core"})]);
    let script = format!(
        "echo \"$*\" >> {log:?}\ncase $2 in\nview) cat {view:?};;\n\
         edit) test ! -e {fail:?} || {{ echo down >&2; exit 1; }};;\nesac\n",
        log = bin.join("gh.log"),
        view = bin.join("view.json"),
        fail = bin.join("FAIL_GH"),
    );
    common::program(&gh, script);
    std::fs::write(bin.join("FAIL_GH"), "").unwrap();
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let handoff_as = |status: &str, ready: bool, dry: &[&str], pr: &str| {
        let file = lane.dir.path().join("handoff.json");
        let json = json!({"summary": "s", "status": status, "ready": ready,
            "commit": lane.head(), "pull_request": pr,
            "brief": {"problem": "p", "solution": "s"}});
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

/// A named asset is no uncounted file; a commit with a file git counts no
/// lines of gets no review session.
#[test]
fn a_commit_with_an_uncounted_file_gets_no_review_session() {
    let rules = "[assets]\nglobs = [\"*.png\"]\n";
    let lane = claimed_on(clean(), rules);
    let files: &[(&str, &[u8])] = &[("lib.rs", b"c\n"), ("logo.png", b"\0\x01")];
    git(&lane.wt, &["add", "logo.png"], files);
    git(&lane.wt, &["commit", "-qam", "feat"], &[]);
    git(&lane.wt, &["add", "a.bin"], &[("a.bin", b"\0\x01")]);
    git(&lane.wt, &["commit", "-qm", "bin"], &[]);
    lane.smoke();
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.contains("has 1 uncounted (binary) files"), "{why}");
    assert_eq!(lane.sessions(), 0);

    git(&lane.wt, &["rm", "-q", "a.bin"], &[]);
    git(&lane.wt, &["commit", "-qm", "no bin"], &[]);
    lane.smoke();
    assert_eq!(review_of(&lane).0, 0);
    let p = lane.review();
    let measured = (&p["uncounted_files"], &p["asset_files"]);
    assert_eq!(measured, (&json!(0), &json!(1)));
}

/// A Claude that cannot start refuses the review, and nothing is written: fail closed.
#[test]
fn claude_down_refuses_the_review() {
    let lane = lane(clean());
    lane.smoke();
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
    let lane = lane(clean());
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

/// Blockers stop verify after the review: no verdict runs or is written, and
/// the stop shows each, at most 20, with the count of the rest.
#[test]
fn a_blocking_finding_stops_verify_before_the_verdict() {
    for n in [1, 21] {
        let found: Vec<_> = (0..n)
            .map(|i| {
                json!({"severity": "blocker", "title": format!("b{i}"), "body": "why",
                "path": "lib.rs", "line": i + 1, "kind": "behaviour"})
            })
            .collect();
        let lane = lane(lean("no", json!(found), json!([])));
        lane.smoke();
        let out = lane.verify();
        let stopped = &out["stopped"];
        let why = stopped["why"].as_str().unwrap();
        assert!(
            why.starts_with(&format!("{n} finding(s) still block")),
            "{why}"
        );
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
        let more = (n > 20).then(|| json!(n - 20));
        assert_eq!(stopped.get("more"), more.as_ref());
        assert_eq!(steps(&out).len(), 3);
        assert_eq!(lane.events("payload_json->>'check' = 'merge_verdict'"), 0);
    }
}

/// The lane and the recheck read all of a long finding, its secrets redacted (#873).
#[test]
fn a_long_finding_reaches_the_lane_and_the_recheck_whole() {
    let secret = format!("ghp_{}", "a1B2".repeat(9));
    let body = |token: &str| {
        format!(
            "{} {token} Fix: the last words",
            "how it fails ".repeat(140)
        )
    };
    let mut found = risk("long");
    found[0]["body"] = json!(body(&secret));
    let runs = lean("no", found, json!([]));
    let lane = lane(runs.clone());
    lane.smoke();
    let shown = lane.verify()["stopped"]["findings"][0]["body"].clone();
    let shown = shown.as_str().unwrap();
    let (start, end) = shown.split_once("[redacted:").unwrap();
    assert!(
        start.len() > 1800 && end.ends_with("Fix: the last words"),
        "{shown}"
    );
    assert!(!shown.contains(&secret), "{shown}");
    let f = titled(&lane, "long");
    assert_eq!(
        (&f["body"], &f["body_truncated"]),
        (&json!(shown), &json!(false))
    );
    commit_lib(&lane, "a\nfixed\n");
    lane.smoke();
    recheck_raising(&lane, &runs, &[(&f, "fixed")], json!([]), "yes");
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let prompt = &lane.prompts("# Recheck the fix")[0];
    assert!(prompt.contains(shown), "{prompt}");
}

/// A finding the owner waived and then overturned shows the overturn's
/// reason at the next review stop, not the waiver's.
#[test]
fn a_review_stop_shows_the_owners_overturn_over_an_older_ruling() {
    let lane = lane(lean("no", risk("b"), json!([])));
    lane.smoke();
    assert_eq!(lane.verify()["stopped"]["check"], "review");
    waive(&lane, &titled(&lane, "b"), "scope");
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let f = titled(&lane, "b");
    let (event, key) = (f["check_event_id"].to_string(), f["finding_key"].clone());
    let overturn = ["finding", "overturn", &event, key.as_str().unwrap()];
    let overturn = [&overturn[..], &["--reason", "it is one"]].concat();
    assert_eq!(lane.run("owner", &overturn).0, 0);
    let out = lane.verify();
    assert_eq!(out["stopped"]["findings"][0]["why"], "it is one", "{out}");
}

#[test]
fn an_over_cap_diff_reaches_review_and_a_cut_blocks() {
    let lane = on_lean7(lean("no", risk("cut: the helper"), json!([])), "");
    lane.plan("1. do it\n");
    commit_lib(&lane, &format!("a\n{}", "b\n".repeat(401)));
    lane.smoke();
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.starts_with("1 finding(s) still block"), "{why}");
    let over = json!({"code_lines": 401, "cap": 400});
    assert_eq!(lane.review()["over_cap"], over);
    let prompt = &lane.prompts("## Over the size cap")[0];
    assert!(prompt.contains("`cut: <what>`"), "{prompt}");
}

#[test]
fn size_and_cases_are_listed_and_stop_nothing_on_lean8() {
    let over = |found: Value, decision: &str| {
        let lane = claimed_on(lean(decision, found, json!([])), "");
        lane.plan("- case gone (run): x\n");
        commit_lib(&lane, &format!("a\n{}", "b\n".repeat(401)));
        lane.smoke();
        let out = lane.verify();
        (lane, out)
    };
    let (lane, out) = over(risk("cut: the helper"), "yes");
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert!(lane.prompts("## Over the size cap")[0].contains("`cut: <what>`"));
    let review = lane.review();
    let cut = &review["findings"][0];
    let stored = (&cut["severity"], &cut["raised_as"]);
    assert_eq!(stored, (&json!("improvement"), &json!("risk")));
    let missing = json!(["gone (run): no case line in the smoke"]);
    assert_eq!(step(&out, "cases")["to_owner"], missing);
    let size = ["check", "waive", "size", "--work", "1", "--reason", "r"];
    let (code, err) = lane.run("lane", &size);
    let why = err["message"].as_str().unwrap();
    assert!(code == 1 && why.contains("nothing to waive"), "{err}");
    let (code, err) = lane.handoff();
    assert_eq!(code, 0, "{err}");
    assert_eq!(lane.last_handoff()["brief"]["check_by_hand"], missing);

    let (lane, out) = over(risks(&["cut: the helper", "cut: the flag"]), "no");
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.contains("open the PR and hand off ready"), "{why}");
    assert_eq!(lane.handoff().0, 0);
    let decision = || {
        lane.verify();
        newest(&lane, "merge_verdict")["decision"].clone()
    };
    assert_eq!(decision(), "no");
    waive(&lane, &titled(&lane, "cut: the helper"), "scope");
    assert_eq!(decision(), "no");
    waive(&lane, &titled(&lane, "cut: the flag"), "scope");
    assert_eq!(decision(), "yes");
    let f = titled(&lane, "cut: the flag");
    let (event, key) = (f["check_event_id"].to_string(), f["finding_key"].clone());
    let overturn = ["finding", "overturn", &event, key.as_str().unwrap()];
    let overturn = [&overturn[..], &["--reason", "split it"]].concat();
    assert_eq!(lane.run("owner", &overturn).0, 0);
    assert_eq!(decision(), "no");
    let again = ["finding", "waive", &event, key.as_str().unwrap()];
    let again = [&again[..], &["--kind", "scope", "--reason", "r"]].concat();
    assert_eq!(lane.run("boss", &again).0, 0);
    assert_eq!(decision(), "yes");

    let (_, out) = over(risks(&["cut: the helper", "loses a row"]), "no");
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.starts_with("1 finding(s) still block"), "{why}");
    assert_eq!(out["stopped"]["findings"][0]["title"], "loses a row");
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

/// The stored plan keeps the cases the harness read from it; a `[cases]`
/// that does not load refuses the plan check, writing nothing, and no other
/// check.
#[test]
fn a_plan_check_reads_the_cases() {
    let lane = claimed_on(clean(), "");
    let out = lane.plan(
        "1. do it\n## Cases\n- case `Gone` (run): deleted mid-run\n- **case edge (test)**: at \
         the cap\n- case screen (hand: a simulator screen): the call\n- case nowhy (hand): no \
         reason\n- case x (manual): not read\n- case y (test: x): not read\n- case z (run: \
         x): not read\n- case two words (run): not read\n- case (run): not read\n",
    );
    let read = json!([{"id": "gone", "how": "run"}, {"id": "edge", "how": "test"},
        {"id": "screen", "how": "hand", "why": "a simulator screen"}]);
    assert_eq!(out["payload"]["cases"], read);
    assert_eq!(lane.plan("1. do it\n")["payload"]["cases"], json!([]));

    let lane = claimed_on(clean(), "[cases]\ncatalogue = \"x\"\n");
    let plan = lane.dir.path().join("plan.md");
    std::fs::write(&plan, "1. do it\n").unwrap();
    let args = ["check", "run", "plan", "--work", "1", "--file"];
    let (code, err) = lane.run("lane", &[&args[..], &[plan.to_str().unwrap()]].concat());
    assert_ne!(code, 0);
    let why = err["message"].as_str().unwrap();
    assert!(why.contains("[cases]"), "{err}");
    assert_eq!(lane.events("payload_json->>'check' = 'plan'"), 0);
    let (code, out) = lane.run("lane", &["check", "run", "diff", "--work", "1"]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn a_stored_plan_is_told_what_was_read_of_it_and_the_states_the_profile_names() {
    let lane = claimed_on(clean(), "[cases]\ncatalogue = [\"CAT one\"]\n");
    let out = lane.plan("the cases: a deleted record\n");
    assert_eq!(out["catalogue"], json!(["CAT one"]), "{out}");
    let next = out["next"].as_str().unwrap();
    assert!(
        next.starts_with("read 0 case line(s) and no size line"),
        "{next}"
    );

    let lane = claimed_on(clean(), "");
    let whole = "case a (test): x\nEstimated added code lines: 9\n";
    assert_eq!(lane.plan(whole)["next"], Value::Null);
}

/// `CHAPERONE_PROFILE` set to a file that is missing, does not load or is
/// not named by an absolute path refuses the plan check naming the path,
/// writing nothing, with a repo catalogue too, and no other check reads it.
#[test]
fn a_bad_owners_own_file_refuses_the_plan_check() {
    let lane = claimed_on(clean(), "[cases]\ncatalogue = [\"CAT one\"]\n");
    let write = |name: &str, text: &str| {
        let path = lane.dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_string()
    };
    let file = write("plan.md", "1. do it\n");
    let missing = lane.dir.path().join("nope.toml");
    let missing = missing.to_str().unwrap();
    for bad in [
        missing,
        &write("text.toml", "not toml"),
        &write("type.toml", "[cases]\ncatalogue = \"x\"\n"),
        "own.toml",
    ] {
        let args = ["check", "run", "plan", "--work", "1", "--file", &file];
        let (code, err) = lane.run_env("lane", &args, &[("CHAPERONE_PROFILE", bad)]);
        assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
        assert!(err["message"].as_str().unwrap().contains(bad), "{err}");
    }
    assert_eq!(lane.events("payload_json->>'check' = 'plan'"), 0);
    let diff = ["check", "run", "diff", "--work", "1"];
    let (code, out) = lane.run_env("lane", &diff, &[("CHAPERONE_PROFILE", missing)]);
    assert_eq!(code, 0, "{out}");
}

/// A run case that no smoke on the commit printed a bare `case
/// <id>` line for (a script's own text, a claim without `--run` and a
/// `case <id>: FAILED` line prove nothing) stops
/// verify at `cases`, sending the lane back; a ready handoff straight
/// after carries it under check by hand. `--run` claims on the same commit
/// printing the lines, each counted, let verify pass with nothing for a ready handoff to add;
/// a later commit missing them is not sent
/// back again: they go to the owner.
#[test]
fn a_missing_run_case_sends_the_lane_back_once() {
    let lane = on_lean7(clean(), "");
    lane.plan("1. do it\n- case gone (run): x\n- case other (run): y\n");
    lane.commit();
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
    assert_eq!(step(&out, "cases")["to_owner"], missing);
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
    assert_eq!(step(&out, "cases")["to_owner"], json!([]));
    assert_eq!(lane.sessions(), 1);
    assert_eq!(lane.handoff().0, 0);
    let handoff = lane.last_handoff();
    assert_eq!(
        (&handoff["brief"]["check_by_hand"], &handoff["next_action"]),
        (&json!([]), &Value::Null)
    );

    git(
        &lane.wt,
        &["commit", "-qam", "more"],
        &[("lib.rs", b"a\nc\n")],
    );
    lane.smoke();
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(step(&out, "cases")["to_owner"], missing);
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
    let lane = on_lean7(clean(), "");
    let plan =
        "- case screen (hand: a simulator screen)\n- case gone (run): x\n- case edge (test): y\n";
    lane.plan(plan);
    lane.commit();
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
    assert_eq!(step(&out, "cases")["to_owner"], owner);
    assert_eq!(lane.sessions(), 1);

    let own: Vec<_> = (0..20).map(|i| format!("own {i}")).collect();
    let file = lane.dir.path().join("handoff.json");
    let json = json!({"summary": "s", "status": "review", "ready": true, "commit": lane.head(),
        "next_action": "watch CI", "brief": {"check_by_hand": own, "problem": "p", "solution": "s"}});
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
        "next_action": "check by hand: see the PR", "brief": {"check_by_hand": [&owner[1]], "problem": "p", "solution": "s"}});
    std::fs::write(&file, json.to_string()).unwrap();
    let (code, out) = lane.run("lane", &["work", "handoff", "1", file.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let handoff = lane.last_handoff();
    assert_eq!(handoff["brief"]["check_by_hand"], owner);
    assert_eq!(handoff["next_action"], "check by hand: see the PR");
}

#[test]
fn a_ready_handoff_takes_the_stored_words() {
    let lane = claimed_on(clean(), "");
    lane.plan("- case screen (hand: a simulator screen)\n");
    lane.commit();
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
        "decisions": ["d"], "check_by_hand": ["mine"], "problem": "p", "solution": "s"}});
    assert_eq!(write("words", words).0, 0);
    assert_eq!(lane.verify()["words"], Value::Null);
    let (code, out) = write("handoff", ready.clone());
    assert_eq!(code, 0, "{out}");
    let handoff = lane.last_handoff();
    assert_eq!(handoff["summary"], "stored");
    let by_hand = json!(["mine", "screen (hand: a simulator screen)"]);
    let brief = json!({"goal": "g", "merge_case": "m", "decisions": ["d"], "look_at": [],
        "check_by_hand": by_hand, "problem": "p", "solution": "s"});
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
    let lane = on_lean7(clean(), rules);
    lane.plan("- case gone (run): x\n- case other (run): y\n");
    lane.commit();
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

/// A case line counts when the output stored beside it ends without a newline: the claim's
/// stderr, or the harness smoke's first command.
#[test]
fn a_case_beside_output_without_a_newline_is_shown() {
    let to_owner = |rules: &str, script: Option<&str>| {
        let lane = claimed_on(clean(), rules);
        lane.plan("- case gone (run): x\n");
        lane.commit();
        if let Some(script) = script {
            lane.claim(script);
        }
        step(&lane.verify(), "cases")["to_owner"].clone()
    };
    let claim = "printf working >&2; echo case gone\n";
    assert_eq!(to_owner("", Some(claim)), json!([]));
    let rules = "[smoke]\ncommands = [[\"printf\", \"case gone\"], [\"true\"]]\n";
    assert_eq!(to_owner(rules, None), json!([]));
    let failed = "printf working >&2; echo 'case gone: FAILED'\n";
    let missing = json!(["gone (run): no case line in the smoke"]);
    assert_eq!(to_owner("", Some(failed)), missing);
}

/// A would-meet item goes to the owner with no send-back: no smoke could clear it.
#[test]
fn a_would_meet_item_goes_straight_to_the_owner() {
    let mut said = json!({"findings": [], "decision": "yes", "why": "w", "proven": ["p"],
        "not_proven": ["the empty list"]});
    said["would_meet"] = json!(["a user sees an empty list"]);
    let runs = json!([says("# Review and merge verdict", said)]);
    let run = |plan: &str| {
        let lane = on_lean7(runs.clone(), "");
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

/// A clean merge from main keeps the lane's diff, so its patch-id: the
/// review is carried to the merge, `carried_by` `patch_id`, and no session
/// starts. Moving the lane's line, or a whitespace-only edit to it, changes
/// the diff, whatever the caller's diff options: the review no longer
/// answers for it by its patch.
#[test]
fn a_clean_merge_from_main_carries_the_review() {
    let lane = lane(clean());
    let review = || {
        lane.smoke();
        let (code, out) = review_of(&lane);
        assert_eq!(code, 0, "{out}");
        out
    };
    let first = review();
    let sessions = lane.sessions();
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
        let after = review();
        assert_eq!(after["payload"]["carried_by"], "after_review", "{after}");
    }
}

#[test]
fn a_clean_merge_of_lines_beside_the_lanes_carries_the_review() {
    let lane = lane(clean());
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
        lane.smoke();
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
    assert_eq!(review()["carried_by"], "after_review");

    git(&lane.wt, &["config", "merge.mine.driver", "true"], &[]);
    let attributes = lane.wt.join(".git/info/attributes");
    std::fs::write(attributes, "near.rs merge=mine\n").unwrap();
    main(near("THEIRS", "AGAIN", "MAIN"));
    assert_eq!(review()["carried_by"], "after_review");
}

#[test]
fn a_conflict_only_in_generated_files_carries_the_review() {
    let snap = "snap/a.txt";
    let rule = "[generated]\nglobs = [\"snap/**\"]\n";
    for (rules, file, resolved, by, noprefix) in [
        (rule, snap, "1\nBOTH\n3\n4\n", "patch_id", "false"),
        (rule, snap, "1\nBOTH\n3\n4\n", "patch_id", "true"),
        (rule, snap, "1\nBOTH\n3\nEDIT\n", "after_review", "false"),
        (rule, "own.rs", "1\nBOTH\n3\n4\n", "after_review", "false"),
        ("", snap, "1\nBOTH\n3\n4\n", "after_review", "false"),
    ] {
        let lane = claimed_on(clean(), rules);
        let config = lane.dir.path().join("gitconfig");
        std::fs::write(&config, format!("[diff]\nnoprefix = {noprefix}\n")).unwrap();
        let env = [("GIT_CONFIG_GLOBAL", config.to_str().unwrap())];
        let commit = |text: &str| {
            std::fs::create_dir_all(lane.wt.join("snap")).unwrap();
            git(&lane.wt, &["add", file], &[(file, text.as_bytes())]);
            git(&lane.wt, &["commit", "-qm", "c"], &[]);
        };
        let reviewed = || {
            lane.smoke();
            for check in ["diff", "review"] {
                let args = ["check", "run", check, "--work", "1"];
                let (code, out) = lane.run_env("lane", &args, &env);
                assert_eq!(code, 0, "{out}");
            }
            lane.review()["carried_by"].clone()
        };
        lane.plan("1. do it\n");
        lane.commit();
        commit("1\nLANE\n3\n4\n");
        assert_eq!(reviewed(), Value::Null);
        git(&lane.wt, &["checkout", "-q", "main"], &[]);
        commit("1\nMAIN\n3\n4\n");
        let main = ["update-ref", "refs/remotes/origin/main", "HEAD"];
        git(&lane.wt, &main, &[]);
        git(&lane.wt, &["checkout", "-q", "feat"], &[]);
        let mut merge = Command::new("git");
        merge.arg("-C").arg(&lane.wt);
        merge.args(["-c", "user.name=t", "-c", "user.email=t@t", "merge", "main"]);
        let out = String::from_utf8(merge.output().unwrap().stdout).unwrap();
        assert!(out.contains("CONFLICT"), "{out}");
        commit(resolved);
        assert_eq!(reviewed(), by, "{rules}{file}: {resolved}{noprefix}");
    }
}

/// A rebase onto a newer main that keeps the lane's patch-id
/// carries the review, `carried_by` `patch_id`, and starts no session, nor does an amend after it (no `carried_by`
/// then); `merge --head` takes the rebased head. A
/// one-line change to the patch is not carried by it.
#[test]
fn a_rebase_that_keeps_the_patch_carries_the_review() {
    let lane = claimed_on(clean(), "");
    lane.plan("1. do it\n");
    lane.commit();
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
    let (row, from) = (step(&second, "review"), &step(&first, "review")["event_id"]);
    assert_eq!(
        (&row["carried_by"], &row["carried_from"]),
        (&json!("patch_id"), from),
    );

    git(
        &lane.wt,
        &["commit", "-q", "--amend", "-m", "same tree"],
        &[],
    );
    lane.smoke();
    let amend = lane.verify();
    assert_eq!(lane.sessions(), sessions);
    let row = step(&amend, "review");
    let carried = (row.get("carried_from").is_some(), row.get("carried_by"));
    assert_eq!(carried, (true, None), "{amend}");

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
        "echo \"$*\" >> {log:?}\n\
         case \"$*\" in *reviewThreads*) echo '{threads}'; exit;;\n\
         *'/pulls/1 '*) echo '{{\"base\":\"main\"}}'; exit;;\n\
         *defaultBranchRef*|*qualifiedName*)\n\
         echo main $(git -C {wt:?} rev-parse refs/remotes/origin/main); exit;; esac\n\
         case $2 in view) cat {view:?};; \
         graphql) echo '{{\"isMergeQueueEnabled\":false}}';; merge) cp {merged:?} {view:?};; esac\n",
        wt = lane.wt,
        log = bin.join("gh.log"),
        merged = bin.join("merged.json"),
    );
    for (cli, body) in [("gh", gh.as_str()), ("herdr", "")] {
        common::program(bin.join(cli), body);
    }
    let file = lane.dir.path().join("handoff.json");
    let ready = json!({"summary": "s", "status": "review", "ready": true, "commit": rebased,
        "pull_request": "o/r#1", "brief": {"problem": "p", "solution": "s"}});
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
    assert_eq!(step(&fresh, "review")["carried_by"], "after_review");
    assert_eq!(fresh["stopped"], Value::Null, "{fresh}");
}

/// A lane diff git cannot give is refused before any review, and writes
/// nothing.
#[test]
fn a_review_whose_patch_id_diff_fails_is_refused() {
    let lane = lane(clean());
    lane.smoke();
    // The fake's directory is first on PATH; the shim drops it to find git.
    let shim = "case \" $* \" in *' --binary '*) exit 1;; esac\n\
                PATH=${PATH#*:} exec git \"$@\"\n";
    assert_eq!(
        lane.run("lane", &["check", "run", "diff", "--work", "1"]).0,
        0
    );
    let bin = lane.dir.path().join("bin/git");
    common::program(&bin, shim);
    let before = lane.events("1 = 1");
    let (code, err) = lane.run("lane", &["check", "run", "review", "--work", "1"]);
    let why = err["message"].as_str().unwrap();
    assert!(code != 0 && why.starts_with("could not diff"), "{err}");
    assert_eq!((lane.events("1 = 1"), lane.sessions()), (before, 0));
}

/// A base profile's required lens, `when` to follow.
const LOSS: &str = "[review]\ndaisy = false\n[[review.required]]\nname = \"loss\"\nprompt = \"Can a line be lost?\"\nwhen = ";

/// A change to a file a `[[review.required]]` lens names gets that lens:
/// while it has not run (the fake has no answer for it) the review is not
/// complete, verify stops there and the lane cannot hand off ready; once
/// it answers, verify passes and the handoff is ready.
#[test]
fn a_required_lens_gates_ready_on_the_paths_it_names() {
    let lane = lane_on(clean(), &format!("{LOSS}[\"*.rs\"]\n"));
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

    let mut runs = clean();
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
/// the pipeline's review only, keyed by the pipeline's hash.
#[test]
fn a_required_lens_leaves_other_paths_alone() {
    let lane = lane_on(clean(), &format!("{LOSS}[\"store.rs\"]\n"));
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.sessions(), 1);
    let review = lane.review();
    let rows = review["lenses"].as_array().unwrap().iter();
    let names: Vec<_> = rows.map(|r| r["lens"].as_str().unwrap()).collect();
    assert_eq!(names, ["lean"]);
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let sql = "SELECT pipeline_hash FROM lanes WHERE id = 1";
    let hash: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(review["profile"], hash);
}

/// A required lens that does not load (no `when`, a name with a space or
/// `:`, a blank prompt, a field it does not know) or whose name is a
/// pipeline lens's or given twice: the review is refused,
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
        rule("lean", "p", any),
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
    let lane = lane(clean());
    lane.smoke();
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
    let lane = lane(clean());
    lane.smoke();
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

/// A lane has `review_rounds` (1) fresh reviews; only the owner raises it,
/// and the fresh review that gives is shown only the diff since the last
/// reviewed commit and the earlier findings, unless that commit is no longer
/// an ancestor (an amend or rebase) or the lane merged its base branch
/// since, whose diff since would show the base's changes as its own.
#[test]
fn an_owner_granted_review_reads_only_the_diff_since() {
    let nit = json!([{"severity": "nit", "title": "n", "body": "b", "path": "lib.rs",
        "line": null, "kind": "behaviour"}]);
    let lane = claimed_on(lean("yes", nit, json!([])), "");
    lane.plan("1. do it\n");
    let review = |rounds: usize| {
        lane.smoke();
        let (code, out) = review_of(&lane);
        assert_eq!(code, 0, "{out}");
        let prompts = lane.prompts("# Review and merge verdict");
        assert_eq!(prompts.len(), rounds);
        prompts.last().unwrap().clone()
    };
    let raise = |who: &str, n: &str| {
        let raise = ["check", "waive", "rounds", "--work", "1", "--rounds", n];
        lane.run(who, &[&raise[..], &["--reason", "r"]].concat()).0
    };
    let since = "## The diff since the last review";

    let first = commit_lib(&lane, "a\nKEEP\n1\n");
    assert!(!review(1).contains(since));
    commit_lib(&lane, "a\nKEEP\n2\n");
    review(1);
    assert_eq!(lane.review()["carried_by"], "after_review");

    assert_eq!((raise("lane", "2"), raise("owner", "2")), (1, 0));
    commit_lib(&lane, "a\nKEEP\n3\n");
    let shown = review(2);
    assert!(shown.contains(since) && shown.contains(&first), "{shown}");
    assert!(
        shown.contains("-1\n+3") && !shown.contains("+KEEP"),
        "{shown}"
    );
    assert!(shown.contains("## The lane's earlier review findings"));
    let p = lane.review();
    let row = (&p["round"], &p["reviewed_since"]);
    assert_eq!(row, (&json!(2), &json!(first)));

    assert_eq!(raise("owner", "4"), 0);
    let amend = ["commit", "-q", "--amend", "-am", "c"];
    git(&lane.wt, &amend, &[("lib.rs", b"a\nKEEP\n4\n")]);
    assert!(!review(3).contains(since), "an amend");
    assert_eq!(lane.review()["reviewed_since"], Value::Null);
    merge_main(&lane, "main.rs");
    commit_lib(&lane, "a\nKEEP\n5\n");
    let shown = review(4);
    assert!(
        !shown.contains(since) && !shown.contains("+MAIN"),
        "{shown}"
    );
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

/// Lane `l`'s `check run diff`, then its `check run review`.
fn review_of(l: &Lane) -> (i32, Value) {
    l.run("lane", &["check", "run", "diff", "--work", "1"]);
    l.run("lane", &["check", "run", "review", "--work", "1"])
}

/// Claude's runs: the one review
/// answers `decision` with `findings`, leaving `not_proven` unproven.
fn lean(decision: &str, findings: Value, not_proven: Value) -> Value {
    let said = json!({"findings": findings, "decision": decision, "why": "w", "proven": ["p"],
        "not_proven": not_proven});
    json!([says("# Review and merge verdict", said)])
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

/// A lane is reviewed once, after the smoke, and the review's decision is the
/// verdict, copied with no session. Its one session is shown the cases as the harness sees them, the smoke, the
/// test bar and the owner's findings; a lost smoke file is an error, never
/// "no case line". Past its one fresh review a new commit carries it.
#[test]
fn a_lane_is_reviewed_once_and_the_review_decides() {
    let yes = lean("yes", json!([]), json!([]));
    let lane = claimed_on(yes, "[review]\ntest_bar = \"BAR only\"\n");
    lane.plan("1. do it\n- case seen (run): x\n");
    lane.commit();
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
    assert_eq!(lane.sessions(), 1);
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
    assert_eq!(lane.sessions(), 1);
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
    std::fs::write(l.dir.path().join("bin/claude.json"), played(runs)).unwrap();
}

fn played(runs: &Value) -> String {
    let mut runs = runs.clone();
    runs.as_array_mut().unwrap().extend([
        says("# Tidy: comments", json!({"comments": []})),
        says("# Tidy: lines", json!({"lines": []})),
    ]);
    json!({"version": "1 (fake)", "runs": runs}).to_string()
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

/// A review that says no with a blocking risk stops verify, and the recheck
/// of the fix, shown only the diff since the review and that risk, rules it
/// fixed and says yes: two sessions in all.
/// An amend that keeps the tree carries the recheck, and each later commit
/// carries it with no session and the code lines since the rechecked
/// commit. An `owner:` risk ruled fixed does not hold the lane, but the
/// ready handoff names it for the owner to confirm.
#[test]
fn a_fix_is_rechecked_and_an_owner_finding_is_listed() {
    for title in ["r", "owner: drops a table"] {
        let runs = lean("no", risk(title), json!([]));
        let lane = claimed_on(runs.clone(), "");
        lane.plan("1. do it\n");
        lane.commit();
        lane.smoke();
        let first = lane.head();
        let why = lane.verify()["stopped"]["why"].clone();
        let note = "1 finding(s) still block; fix what holds and verify, which rechecks the fix";
        assert!(why.as_str().unwrap().starts_with(note), "{why}");
        let f = titled(&lane, title);
        let fixed = commit_lib(&lane, "a\nfixed\n");
        lane.smoke();
        recheck_raising(&lane, &runs, &[(&f, "fixed")], json!([]), "yes");
        let out = lane.verify();
        assert_eq!(out["stopped"], Value::Null, "{out}");
        assert_eq!(lane.sessions(), 2);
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
        for unsaid in ["## What the change is for", "## The plan", "test bar"] {
            assert!(!prompt.contains(unsaid), "{unsaid}: {prompt}");
        }
        assert_eq!(lane.handoff().0, 0);
        let handoff = lane.last_handoff();
        let owner = format!("{title}: the recheck says the fix answers it: lib.rs:2");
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
        assert_eq!(lane.sessions(), 2);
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

fn reopened(fix: bool, waived: bool) -> (Lane, Value, Value) {
    let lane = claimed_on(lean("no", risk("old"), json!([])), "");
    lane.commit();
    lane.smoke();
    lane.verify();
    let old = titled(&lane, "old");
    if waived {
        let waive = "check waive rounds --work 1 --rounds 3 --reason why";
        let waive: Vec<_> = waive.split(' ').collect();
        assert_eq!(lane.run("owner", &waive).0, 0);
    }
    common::restamp(&lane.db, 1, "v21");
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    let old_run = "UPDATE events SET idempotency_key = 'v21:' || idempotency_key,
                     payload_json = json_set(payload_json, '$.profile', 'v21')
                   WHERE payload_json->>'check' = 'review'";
    assert_eq!(db.execute(old_run, []).unwrap(), 1);
    if fix {
        commit_lib(&lane, "a\nfixed\n");
    }
    for status in ["cancelled", "queued"] {
        let sql = "SELECT updated_at FROM lanes WHERE id = 1";
        let at: String = db.query_row(sql, [], |r| r.get(0)).unwrap();
        let to = ["work", "update", "1", "--status", status];
        let (code, out) = lane.run("lane", &[&to[..], &["--expected-updated-at", &at]].concat());
        assert_eq!(code, 0, "{out}");
    }
    let claim = ["work", "claim", "1", "--branch", "feat", "--worktree"];
    let wt = lane.wt.to_str().unwrap();
    let (code, out) = lane.run("lane", &[&claim[..], &[wt]].concat());
    assert_eq!((code, &out["pipeline_id"]), (0, &json!("lean8")), "{out}");
    let runs = lean("yes", json!([]), json!([]));
    script(&lane, &runs);
    if fix {
        lane.smoke();
    }
    let out = lane.verify();
    assert_eq!(out["stopped"]["check"], "review", "{out}");
    assert_ne!(lane.handoff().0, 0);
    (lane, old, runs)
}

#[test]
fn a_blocker_of_a_gone_pipeline_holds_the_reopened_lane_until_rechecked() {
    let (lane, old, runs) = reopened(false, false);
    commit_lib(&lane, "a\nfixed\n");
    lane.smoke();
    recheck_raising(&lane, &runs, &[(&old, "fixed")], json!([]), "yes");
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(titled(&lane, "old")["status"], "fixed");
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_gone_pipelines_blocker_fixed_before_the_reopen_is_rechecked_on_that_commit() {
    let (lane, old, runs) = reopened(true, false);
    recheck_raising(&lane, &runs, &[(&old, "open")], json!([]), "no");
    let sessions = lane.sessions();
    // One recheck of the commit; the next run replays it.
    for _ in 0..2 {
        assert_eq!(lane.verify()["stopped"]["check"], "review");
        assert_eq!(lane.sessions(), sessions + 1);
    }
    commit_lib(&lane, "a\nfixed\nbetter\n");
    lane.smoke();
    recheck_raising(&lane, &runs, &[(&old, "fixed")], json!([]), "yes");
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lane.handoff().0, 0);

    for waived in [false, true] {
        let (lane, old, runs) = reopened(true, waived);
        let reviews = || lane.prompts("# Review and merge verdict").len();
        let before = reviews();
        recheck_raising(&lane, &runs, &[(&old, "fixed")], json!([]), "yes");
        let out = lane.verify();
        assert_eq!(out["stopped"], Value::Null, "{waived}: {out}");
        assert_eq!(reviews(), before, "{waived}");
        assert_eq!(lane.handoff().0, 0);
    }
}

/// An answer on a key the recheck was not offered, or with a blank why, is
/// no answer. After a merge of main the recheck is shown the whole change,
/// without main's; a commit after a later merge of main carries it with the count of lines since in the lane's own files.
#[test]
fn a_rechecks_stray_answer_is_none() {
    let runs = lean("no", risk("r"), json!([]));
    let lane = lane(runs.clone());
    lane.smoke();
    assert_eq!(lane.verify()["stopped"]["check"], "review");
    merge_main(&lane, "main.rs");
    commit_lib(&lane, "a\nfixed\n");
    lane.smoke();
    let f = titled(&lane, "r");
    for stray in [
        json!({"key": "1/nope", "verdict": "fixed", "why": "w"}),
        json!({"key": key(&f), "verdict": "fixed", "why": " "}),
    ] {
        let said = json!({"rulings": [stray], "findings": [], "decision": "yes", "why": "w", "proven": [],
            "not_proven": []});
        let mut stray = runs.clone();
        let stray_ = stray.as_array_mut().unwrap();
        stray_.insert(0, says("# Recheck the fix", said));
        script(&lane, &stray);
        let out = lane.verify();
        assert_eq!(out["stopped"]["why"], "review not complete", "{out}");
    }
    let grant = ["check", "waive", "review", "--work", "1", "--reason", "r"];
    let (code, out) = lane.run("owner", &grant);
    assert_eq!(code, 0, "{out}");
    recheck_raising(&lane, &runs, &[(&f, "fixed")], json!([]), "yes");
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let prompt = lane.prompts("# Recheck the fix").pop().unwrap();
    assert_eq!(titled(&lane, "r")["status"], "fixed");
    let log = std::fs::read_to_string(lane.dir.path().join("bin/claude.log")).unwrap();
    assert!(
        !log.contains("one_way"),
        "only the high-risk review is asked"
    );
    assert_eq!(lane.handoff().0, 0);
    let whole = prompt.contains("## The diff\n\n") && !prompt.contains("+MAIN");
    assert!(
        whole && !prompt.contains("since the reviewed commit"),
        "{prompt}"
    );
    merge_main(&lane, "later.rs");
    commit_lib(&lane, "a\nfixed\nmore\n");
    lane.smoke();
    let sessions = lane.sessions();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.sessions(), sessions);
    let review = lane.review();
    assert_eq!(review["carried_by"], "after_review");
    assert_eq!(review["code_lines_after_review"], 1);
}

#[test]
fn a_lane_is_ready_with_what_two_rechecks_left_open() {
    let runs = lean("no", risks(&["cut: r", "w"]), json!([]));
    let lane = claimed_on(runs.clone(), "");
    lane.plan("1. do it\n- case seen (run): x\n");
    let plan = newest(&lane, "plan");
    let kept = (&plan["outcome"], &plan["cases"][0]["id"]);
    assert_eq!(kept, (&json!("ran"), &json!("seen")));
    assert_eq!(lane.sessions(), 0);
    lane.commit();
    lane.claim("echo case seen\n");
    let why = lane.verify()["stopped"]["why"].clone();
    let note = "2 finding(s) still block; fix what holds and verify, which rechecks the fix \
                (0 of 2 rechecks used,";
    assert!(why.as_str().unwrap().starts_with(note), "{why}");
    assert!(lane.prompts("# Review and merge verdict")[0].contains("The lane's plan named"));
    waive(&lane, &titled(&lane, "w"), "scope");
    let f = titled(&lane, "cut: r");
    for (body, used) in [("a\nfix\n", 1), ("a\nfix\nagain\n", 2)] {
        commit_lib(&lane, body);
        lane.smoke();
        recheck_raising(&lane, &runs, &[(&f, "open")], json!([]), "no");
        let out = lane.verify();
        assert_eq!(lane.sessions(), 1 + used, "{out}");
        let why = out["stopped"]["why"].as_str().unwrap();
        match used {
            1 => assert!(why.contains("(1 of 2 rechecks used,"), "{why}"),
            _ => {
                let unshown = json!(["seen (run): no case line in the smoke"]);
                assert_eq!(step(&out, "cases")["to_owner"], unshown);
            }
        }
    }
    lane.claim("echo case seen\n");
    let why = lane.verify()["stopped"]["why"].clone();
    let spent = "the verdict is not yes; the lane's reviews are spent";
    assert!(why.as_str().unwrap().starts_with(spent), "{why}");
    assert_eq!(titled(&lane, "cut: r")["blocks"], true);
    assert_eq!(newest(&lane, "merge_verdict")["decision"], "no");
    assert_eq!(lane.handoff().0, 0);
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

#[test]
fn a_recheck_raises_the_fixs_own_bug_and_leaves_it_to_the_owner() {
    let runs = lean("no", risk("r"), json!([]));
    let lane = claimed_on(runs.clone(), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"]["check"], "review");
    let r = titled(&lane, "r");
    let refused = |f: &Value| {
        let event = f["check_event_id"].to_string();
        let key = f["finding_key"].as_str().unwrap();
        let args = ["finding", "waive", &event, key, "--kind", "deferred"];
        let args = [&args[..], &["--ref", "recheck", "--reason", "r"]].concat();
        let (code, out) = lane.run("lane", &args);
        assert_eq!(code, 1, "{out}");
        let says = "the lane fixes a review finding or asks the repo's orchestrator about it";
        assert!(out.to_string().contains(says), "{out}");
    };
    refused(&r);
    let fix = commit_lib(&lane, "a\nfix\n");
    lane.smoke();
    let raised = json!([blocker_at("b", 2), blocker_at("o", 1)]);
    recheck_raising(&lane, &runs, &[(&r, "fixed")], raised, "yes");
    let why = lane.verify()["stopped"]["why"].clone();
    assert!(
        why.as_str().unwrap().contains("(1 of 2 rechecks used,"),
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
    refused(&b);

    commit_lib(&lane, "a\nfix\nfix2\n");
    lane.smoke();
    recheck_raising(&lane, &runs, &[(&b, "open")], json!([]), "no");
    let why = lane.verify()["stopped"]["why"].clone();
    let next = "1 risk(s) are still open: one more fix is still rechecked, or prove one wrong";
    assert!(why.as_str().unwrap().starts_with(next), "{why}");
    let prompt = &lane.prompts("# Recheck the fix")[1];
    assert!(
        prompt.contains(&key(&b)) && !prompt.contains(&key(&r)),
        "{prompt}"
    );
    assert_eq!(lane.sessions(), 3);
    assert_eq!(titled(&lane, "b")["blocks"], true);
    refused(&b);
    let denied = lane.handoff();
    let gate = denied.1.to_string().contains("no_open_risks");
    assert!(denied.0 == 1 && gate, "{denied:?}");
    waive(&lane, &b, "scope");
    let left = titled(&lane, "b");
    assert_eq!(
        (&left["blocks"], &left["waived_by"]),
        (&json!(false), &json!("owner"))
    );
    lane.verify();
    assert_eq!(lane.handoff().0, 0);
}

fn prove(l: &Lane, f: &Value, proof: &str) -> (i32, Value) {
    let event = f["check_event_id"].to_string();
    let key = f["finding_key"].as_str().unwrap();
    let args = ["finding", "label", &event, key, "--outcome", "wrong"];
    l.run("lane", &[&args[..], &["--reason", proof]].concat())
}

/// #706.
#[test]
fn a_proof_gets_one_recheck_on_the_same_commit_and_settles_nothing_itself() {
    let runs = lean("no", risk("r"), json!([]));
    let lane = lane(runs.clone());
    lane.smoke();
    let rechecks = || lane.prompts("# Recheck the fix");
    let stop = || lane.verify()["stopped"].clone();
    assert_eq!(stop()["check"], "review");
    let r = titled(&lane, "r");
    assert_eq!(prove(&lane, &r, "lib.rs:1 stops it").0, 0);
    let labelled = titled(&lane, "r");
    assert_eq!(
        (&labelled["blocks"], &labelled["outcome"]),
        (&json!(true), &json!("wrong"))
    );
    assert_eq!(lane.handoff().0, 1, "the lane's word alone");

    assert_eq!(stop()["why"], "review not complete");
    recheck(&lane, &runs, std::slice::from_ref(&r), "open", "no");
    assert_eq!(stop()["findings"][0]["why"], "lib.rs:2 answers it");
    let asked = rechecks();
    assert_eq!(asked.len(), 2, "one gave no answer");
    let shown = [
        r#""lane_says_wrong":"lib.rs:1 stops it""#,
        "No code changed since the last review",
        "raise none",
    ];
    assert!(shown.iter().all(|s| asked[1].contains(s)), "{}", asked[1]);
    stop();
    assert_eq!(rechecks().len(), 2, "the same proof is not ruled on again");

    assert_eq!(prove(&lane, &r, "tests/a.rs shows it").0, 0);
    recheck(&lane, &runs, std::slice::from_ref(&r), "disproved", "yes");
    assert_eq!(stop(), Value::Null);
    let r = titled(&lane, "r");
    let ruled = (&r["status"], &r["blocks"], &r["reason"]);
    let why = json!("lib.rs:2 answers it");
    assert_eq!(ruled, (&json!("refuted"), &json!(false), &why));
    assert_eq!((rechecks().len(), lane.handoff().0), (3, 0));
}

/// #706.
#[test]
fn a_proof_on_a_commit_the_required_reviews_read_starts_none_of_them() {
    let mut runs = lean("no", risk("r"), json!([]));
    let loss = says("# Review: loss", json!({"findings": []}));
    runs.as_array_mut().unwrap().insert(0, loss);
    let lane = required_lane(&runs);
    let asked = || ["# Recheck the fix", "# Review: loss"].map(|h| lane.prompts(h).len());
    smoked(&lane);
    let r = titled(&lane, "r");
    assert_eq!(prove(&lane, &r, "lib.rs:1 stops it").0, 0);
    recheck(&lane, &runs, std::slice::from_ref(&r), "disproved", "yes");
    for _ in 0..2 {
        assert_eq!(smoked(&lane)["stopped"], Value::Null);
        assert_eq!(asked(), [1, 1]);
    }
    assert_eq!(lane.handoff().0, 0);
}

/// #706.
#[test]
fn a_waive_after_a_proof_recheck_with_no_answer_lets_the_lane_go_on() {
    let lane = lane(lean("yes", risk("r"), json!([])));
    lane.smoke();
    lane.verify();
    let r = titled(&lane, "r");
    assert_eq!(prove(&lane, &r, "lib.rs:1 stops it").0, 0);
    assert_eq!(lane.verify()["stopped"]["why"], "review not complete");
    waive(&lane, &r, "accepted");
    let sessions = lane.sessions();
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lane.sessions(), sessions, "the complete review stands");
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_recheck_disproves_only_what_the_lane_gave_proof_on() {
    let runs = lean("no", risk("r"), json!([]));
    let lane = lane(runs.clone());
    lane.smoke();
    lane.verify();
    let r = titled(&lane, "r");
    commit_lib(&lane, "a\nb\nfix\n");
    lane.smoke();
    recheck_raising(&lane, &runs, &[(&r, "disproved")], json!([]), "yes");
    assert_eq!(lane.verify()["stopped"]["why"], "review not complete");
    let raised = json!([blocker_at("own", 2), blocker_at("base", 1)]);
    recheck_raising(&lane, &runs, &[(&r, "fixed")], raised, "yes");
    lane.verify();
    let severity = |title: &str| titled(&lane, title)["severity"].clone();
    assert_eq!(
        (severity("own"), severity("base")),
        (json!("blocker"), json!("question"))
    );
}

/// #706.
#[test]
fn a_question_whose_yes_is_a_bug_is_a_risk() {
    let ask = |title: &str, bug: bool| {
        json!({"severity": "question", "title": title, "body": "b", "path": "lib.rs", "line": 1,
            "kind": "behaviour", "yes_is_bug": bug})
    };
    let found = json!([ask("loses a row?", true), ask("wanted here?", false)]);
    let lane = lane(lean("yes", found, json!([])));
    lane.smoke();
    let out = lane.verify();
    assert_eq!(out["stopped"]["findings"].as_array().unwrap().len(), 1);
    assert_eq!(out["stopped"]["findings"][0]["title"], "loses a row?");
    assert_eq!(lane.review()["findings"][0]["raised_as"], "question");
    let answer = |title: &str| {
        let f = titled(&lane, title);
        let event = f["check_event_id"].to_string();
        let key = f["finding_key"].as_str().unwrap();
        lane.run(
            "lane",
            &["finding", "answer", &event, key, "--reason", "no"],
        )
        .0
    };
    assert_eq!((answer("loses a row?"), answer("wanted here?")), (1, 0));
}

/// #706.
#[test]
fn a_risk_no_recheck_is_left_for_waits_for_who_may_decide() {
    for (title, high) in [("r", false), ("r", true), ("owner: drops a table", false)] {
        let rules = if high {
            "[risk]\nhigh = [\"lib.rs\"]\n"
        } else {
            ""
        };
        let runs = seconded(lean("no", risk(title), json!([])), json!([]));
        let lane = lane_on(runs.clone(), rules);
        lane.smoke();
        lane.verify();
        let r = titled(&lane, title);
        let one_way = title.starts_with("owner:");
        assert_eq!(prove(&lane, &r, "lib.rs:1").0, i32::from(one_way));
        for n in 1..=3 {
            commit_lib(&lane, &format!("a\n{}", "fix\n".repeat(n)));
            lane.smoke();
            match n {
                3 => recheck(&lane, &runs, std::slice::from_ref(&r), "open", "no"),
                _ => recheck_raising(&lane, &runs, &[(&r, "open")], json!([]), "no"),
            }
            lane.verify();
        }
        let sessions = lane.sessions();
        let out = lane.verify();
        let who = if one_way { "owner" } else { "orchestrator" };
        let why = out["stopped"]["why"].as_str().unwrap();
        let reason = if one_way { "product" } else { "verdict_no" };
        let asks = why.contains(&format!("--to {who} --reason question.{reason}"));
        assert!(asks && why.contains("finding waive") == one_way, "{why}");
        assert_eq!(lane.sessions(), sessions);
        let denied = lane.handoff().1.to_string();
        assert!(denied.contains("no_open_risks"), "{denied}");

        let event = r["check_event_id"].to_string();
        let key = r["finding_key"].as_str().unwrap();
        let waive = |who: &str| {
            let args = ["finding", "waive", &event, key, "--kind", "accepted"];
            let args = [
                &args[..],
                &["--reason", "rare, a retry heals it", "--by", who],
            ]
            .concat();
            lane.run(who, &args)
        };
        let other = [
            "finding",
            "waive",
            &event,
            key,
            "--kind",
            "disproved",
            "--ref",
            "a.rs:1",
            "--reason",
            "r",
        ];
        let (code, refused) = lane.run("other", &other);
        assert_eq!(code, 1, "{refused}");
        assert!(refused.to_string().contains("only the owner"), "{refused}");
        assert_eq!(waive("orchestrator").0, 1, "none is on");
        lane.orchestrated();
        assert_eq!(waive("orchestrator").0, i32::from(one_way), "{title}");
        if one_way {
            assert_eq!(waive("owner").0, 0);
        }
        let stopped = lane.verify()["stopped"].clone();
        let spent = "the verdict is not yes; the lane's reviews are spent";
        assert!(
            stopped["why"].as_str().unwrap().starts_with(spent),
            "{stopped}"
        );
        assert_eq!(lane.handoff().0, 0);
        let mut page = Command::new(BIN);
        let page = page.arg("--db").arg(&lane.db);
        let page = page.args(["lane", "1", "--merge"]);
        let page = page.env("PATH", lane.dir.path().join("bin")).output();
        let page = String::from_utf8(page.unwrap().stdout).unwrap();
        let row = format!("{title} (risk): waived by {who} (accepted), rare, a retry heals it");
        assert!(page.contains(&row), "{page}");
    }
}

#[test]
fn a_lean6_lane_gets_one_more_recheck_and_then_a_granted_one() {
    let runs = tidied(json!([]), json!([]), risks(&["r", "w"]));
    let lane = held_lane(runs.clone(), "a\nb\n");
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
    let early = grant("owner");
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
    assert_eq!(lane.run("orchestrator", &record).0, 2, "only `check waive`");
    lane.orchestrated();
    assert_eq!(grant("orchestrator"), (0, String::new()));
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
        let mut out = smoked(&lane);
        let prompt = &lane.prompts("# Recheck the fix")[2];
        assert!(prompt.contains("## The smoke this commit is judged on"));
        assert_eq!(titled(&lane, "r")["status"], "fixed");
        if left_out {
            let why = out["stopped"]["why"].as_str().unwrap();
            assert!(why.contains("no recheck is left"), "{why}");
            waive(&lane, &titled(&lane, "w"), "scope");
            out = smoked(&lane);
            assert_eq!(out["stopped"], Value::Null, "its no was about w");
            continue;
        }
        assert_eq!(
            newest(&lane, "merge_verdict")["decision"],
            decision,
            "{out}"
        );
    }
}

/// #365.
#[test]
fn a_merge_of_main_uses_no_recheck() {
    let runs = lean("no", risk("cut: r"), json!([]));
    let lane = claimed_on(runs.clone(), "");
    lane.plan("1. do it\n");
    git(&lane.wt, &["add", "own.rs"], &[("own.rs", b"LANE\n")]);
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"]["check"], "review");
    let first = lane.head();
    let r = titled(&lane, "cut: r");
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
        let used = format!("({n} of 2 rechecks used,");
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
    commit_lib(&lane, "a\nMAIN\nb\nfix3\n");
    lane.smoke();
    recheck(&lane, &runs, std::slice::from_ref(&r), "open", "no");
    lane.verify();
    let sessions = lane.sessions();
    conflict("a\nMAIN2\n", "later.rs", "a\nMAIN2\nb\nfix3\n");
    let why = lane.verify()["stopped"]["why"].clone();
    let spent = "the verdict is not yes; the lane's reviews are spent";
    assert!(why.as_str().unwrap().starts_with(spent), "{why}");
    assert_eq!(lane.sessions(), sessions);
    assert_eq!(lane.review()["code_lines_after_review"], 2);
}

/// The base branch's REVIEW.md (#270) decides, never the lane's own edit of it.
#[test]
fn review_md_on_the_base_shows_notes_skips_paths_and_caps_nits() {
    let nit = |t: &str| {
        json!({"severity": "nit", "title": t, "body": "b", "path": "lib.rs", "line": null,
            "kind": "comment"})
    };
    let runs = lean("yes", json!([nit("n1"), nit("n2"), nit("n3")]), json!([]));
    let lane = claimed_on(runs, "");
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
    let nits = &lane.verify()["stopped"]["nits"];
    assert_eq!(nits.as_array().unwrap().len(), 2, "{nits}");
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
    assert_eq!(step(&out, "review")["replayed"], false, "{out}");
    assert_eq!(lane.review()["carried_by"], "after_review");
}

/// `main` gets a doc and a `REVIEW.md` that says agents may not edit it, and `feat` goes on from there.
fn off_limits(l: &Lane) {
    let front = b"+++\nno_edit = [\"docs/spec.md\"]\nmax_nits = 0\n+++\nNotes.\n";
    let files: &[(&str, &[u8])] = &[("REVIEW.md", front), ("docs/spec.md", b"one\ntwo\n")];
    git(&l.wt, &["checkout", "-q", "main"], &[]);
    git(&l.wt, &["add", "."], files);
    git(&l.wt, &["commit", "-qm", "rules"], &[]);
    let main = ["update-ref", "refs/remotes/origin/main", "main"];
    git(&l.wt, &main, &[]);
    if !git(&l.wt, &["remote"], &[]).is_empty() {
        git(&l.wt, &["push", "-q", "origin", "main"], &[]);
    }
    git(&l.wt, &["checkout", "-q", "feat"], &[]);
    git(&l.wt, &["rebase", "-q", "main"], &[]);
}

/// A finding on line `line` of docs/spec.md that says only that the line is out of date.
fn stale(severity: &str, line: u64) -> Value {
    json!({"severity": severity, "title": format!("line {line} is old"), "body": "b",
        "path": "docs/spec.md", "line": line, "out_of_date": format!("it adds {line}")})
}

fn kinded(mut finding: Value, kind: &str) -> Value {
    finding["kind"] = json!(kind);
    finding
}

const STALE: &str = "Out of date, in files agents may not edit:\n";

#[test]
fn a_line_out_of_date_in_a_file_agents_may_not_edit_is_in_the_pr_text_and_blocks_nothing() {
    let lane = tail_lane_on("");
    off_limits(&lane);
    let found = json!([
        kinded(stale("risk", 1), "rule"),
        kinded(stale("nit", 2), "comment")
    ]);
    script(&lane, &lean("yes", found, json!([])));
    lane.words();
    lane.next_head();
    let one = titled(&lane, "line 1 is old");
    assert_eq!(
        (&one["severity"], &one["blocks"], &one["status"]),
        (&json!("improvement"), &json!(false), &json!("open"))
    );
    assert_eq!(lane.review()["findings"][0]["raised_as"], "risk");
    let prompt = &lane.prompts("# Review and merge verdict")[0];
    assert!(prompt.contains("## Files agents may not edit"), "{prompt}");
    let lines = format!(
        "{STALE}- `docs/spec.md:1`: line 1 is old. Now: it adds 1\n\
         - `docs/spec.md:2`: line 2 is old. Now: it adds 2\n"
    );
    let text =
        |name: &str| std::fs::read_to_string(lane.dir.path().join("bin").join(name)).unwrap();
    let body = text("body");
    assert!(body.contains(&lines), "{body}");
    assert!(!body.contains("Open findings"), "{body}");

    commit_lib(&lane, "a\nb\nc\n");
    lane.next_head();
    assert_eq!(lane.review()["carried_by"], "after_review");
    let patched: Value = serde_json::from_str(&text("patched")).unwrap();
    assert!(
        patched["body"].as_str().unwrap().contains(&lines),
        "{patched}"
    );

    // Handed off again with no new commit, the text follows each label. The last line goes first.
    for (n, left) in [(2, "Now: it adds 1\n"), (1, "")] {
        std::fs::remove_file(lane.dir.path().join("bin/gh.log")).unwrap();
        let f = titled(&lane, &format!("line {n} is old"));
        let event = f["check_event_id"].to_string();
        let key = f["finding_key"].as_str().unwrap();
        let label = ["finding", "label", &event, key, "--outcome", "wrong"];
        let label = [&label[..], &["--reason", "it holds"]].concat();
        assert_eq!(lane.run("lane", &label).0, 0);
        assert_eq!(lane.handoff().0, 0);
        let log = text("gh.log");
        assert!(log.contains("wrong: it holds"), "{n}: {log}");
        assert!(!log.contains(&format!("Now: it adds {n}")), "{n}: {log}");
        assert!(
            log.contains(left) && log.contains(STALE) != left.is_empty(),
            "{n}: {log}"
        );
    }
}

#[test]
fn a_lane_cannot_make_a_file_off_limits_and_its_own_edit_of_one_blocks() {
    let runs = lean("yes", json!([kinded(stale("risk", 1), "rule")]), json!([]));
    for on_base in [false, true] {
        let lane = claimed_on(runs.clone(), "");
        if on_base {
            off_limits(&lane);
        }
        lane.plan("1. do it\n");
        let own: &[(&str, &[u8])] = &[
            ("REVIEW.md", b"+++\nno_edit = [\"docs/**\"]\n+++\n"),
            ("docs/spec.md", b"mine\n"),
        ];
        let own = if on_base { &own[1..] } else { &own[..1] };
        git(&lane.wt, &["add", "."], own);
        lane.commit();
        lane.smoke();
        let out = lane.verify();
        assert_eq!(out["stopped"]["check"], "review", "{on_base}: {out}");
        let kept = titled(&lane, "line 1 is old");
        assert_eq!(
            (&kept["severity"], &kept["blocks"]),
            (&json!("risk"), &json!(true))
        );
        assert!(kept.get("out_of_date").is_none(), "{kept}");
    }
}

#[test]
fn a_recheck_that_finds_a_line_out_of_date_there_leaves_the_lane_free() {
    let runs = lean("yes", risk("r"), json!([]));
    let lane = claimed_on(runs.clone(), "");
    off_limits(&lane);
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"]["check"], "review");
    let r = titled(&lane, "r");
    commit_lib(&lane, "a\nfix\n");
    lane.smoke();
    recheck_raising(
        &lane,
        &runs,
        &[(&r, "fixed")],
        json!([stale("risk", 2)]),
        "yes",
    );
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let prompt = &lane.prompts("# Recheck the fix")[0];
    assert!(prompt.contains("## Files agents may not edit"), "{prompt}");
    let found = titled(&lane, "line 2 is old");
    assert_eq!(found["severity"], "improvement");
    assert_eq!(found["out_of_date"], "it adds 2");
}

/// The stand-in's finding, a blocker with no line, which the check of it says is only this, and the high-risk review's,
/// which comes after the PR is open.
#[test]
fn every_review_of_a_high_risk_change_may_find_such_a_line() {
    for main in [json!([]), json!([kinded(stale("risk", 1), "rule")])] {
        let same = main
            .get(0)
            .map(|_| found_key("lean", "docs/spec.md", "line 1 is old"));
        let lane = tail_lane_on(HIGH);
        off_limits(&lane);
        let mut other = stale("blocker", 1);
        other.as_object_mut().unwrap().remove("out_of_date");
        (other["line"], other["path"]) = (Value::Null, json!("lib.rs"));
        let key = found_key("claude", "lib.rs", "line 1 is old");
        let mut runs = checking(seconded(lean("yes", main, json!([])), json!([other])), &[]);
        let ruled = json!({"rulings": [{"key": key, "verdict": "verified", "why": "docs/spec.md:1",
        "same_as": same, "out_of_date": "it adds 1", "path": "docs/spec.md", "line": 1}]});
        runs[0] = says(CHECKS, ruled);
        let answer = says(HIGH_RISK, json!({"findings": [stale("risk", 2)]}));
        runs.as_array_mut().unwrap().insert(0, answer);
        script(&lane, &runs);
        lane.words();
        lane.next_head();
        let at = lane.dir.path().join("bin");
        let body = std::fs::read_to_string(at.join("body")).unwrap();
        let first = format!("{STALE}- `docs/spec.md:1`: line 1 is old. Now: it adds 1\n");
        assert!(body.contains(&first), "{body}");

        std::fs::write(at.join("nopatch"), "").unwrap();
        assert_eq!(lane.starts(), 1);
        lane.high_risk_ends(1);
        assert!(lane.is_ready());
        assert_eq!(lane.high("line 2 is old")["blocks"], false);

        // GitHub took no new text: the next `queue run` writes it.
        assert_eq!(lane.starts(), 1, "the error is listed");
        for left in ["nopatch", "gh.log"] {
            std::fs::remove_file(at.join(left)).unwrap();
        }
        assert_eq!(lane.starts(), 0);
        let log = std::fs::read_to_string(at.join("gh.log")).unwrap();
        let both = first + "- `docs/spec.md:2`: line 2 is old. Now: it adds 2\n";
        assert!(log.contains(&both), "{log}");
    }
}

/// The check says it is the main review's line, but names one in a file agents may edit.
#[test]
fn a_line_an_agent_may_correct_is_not_quieted_by_one_it_may_not() {
    let lane = claimed_on(json!([]), HIGH);
    off_limits(&lane);
    let main = json!([kinded(stale("risk", 1), "rule")]);
    let other = json!([{"severity": "risk", "title": "both are old", "body": "b",
        "path": "docs/api.md", "line": 5, "yes_is_bug": false}]);
    let ruled = json!({"rulings": [{"key": found_key("claude", "docs/api.md", "both are old"),
        "verdict": "verified", "why": "docs/api.md:5", "out_of_date": "it adds 5",
        "same_as": found_key("lean", "docs/spec.md", "line 1 is old"),
        "path": "docs/api.md", "line": 5}]});
    let mut runs = checking(seconded(lean("yes", main, json!([])), other), &[]);
    runs[0] = says(CHECKS, ruled);
    script(&lane, &runs);
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"]["check"], "review");
}

#[test]
fn a_tidy_pass_does_not_hold_a_lane_on_a_line_of_a_file_agents_may_not_edit() {
    let line = json!([{"path": "docs/spec.md", "line": 2, "quote": "two", "now": "it is three"}]);
    let runs = tidied(json!([]), line, json!([]));
    let lane = claimed_on(runs.clone(), "");
    on_lean6(&lane);
    off_limits(&lane);
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let tidy = newest(&lane, "tidy");
    assert_eq!(tidy["open"], json!([]));
    let page = merge_page(&lane);
    let told = "kept: stale docs/spec.md:2: agents may not edit this file. Now: it is three";
    assert!(page.contains(told), "{page}");

    // Where it holds nobody, the review still gets the line to rule on.
    let lane = claimed_on(runs, "");
    off_limits(&lane);
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(newest(&lane, "tidy")["open"][0]["line"], 2);
    let prompt = &lane.prompts("# Review and merge verdict")[0];
    assert!(
        prompt.contains(r#""line":2,"now":"it is three","path":"docs/spec.md""#),
        "{prompt}"
    );
}

#[test]
fn a_skipped_path_stays_out_of_every_prompt_with_noprefix_in_the_users_config() {
    let lane = claimed_on(
        tidied(json!([ruling("c1", "keep")]), json!([]), json!([])),
        "",
    );
    let notes: &[(&str, &[u8])] = &[("REVIEW.md", b"+++\nskip = [\"gen/**\"]\n+++\n")];
    git(&lane.wt, &["add", "REVIEW.md"], notes);
    git(&lane.wt, &["commit", "-qm", "notes"], &[]);
    let main = ["update-ref", "refs/remotes/origin/main", "HEAD"];
    git(&lane.wt, &main, &[]);
    lane.plan("1. do it\n");
    let files: &[(&str, &[u8])] = &[
        ("lib.rs", b"a\n// shown\n"),
        ("gen/x.rs", b"// hidden\nx\n"),
    ];
    git(&lane.wt, &["add", "."], files);
    git(&lane.wt, &["commit", "-qm", "feat"], &[]);
    std::fs::write(lane.wt.join("smoke.sh"), "true\n").unwrap();
    let config = lane.dir.path().join("gitconfig");
    std::fs::write(&config, "[diff]\nnoprefix = true\n").unwrap();
    let env = [("GIT_CONFIG_GLOBAL", config.to_str().unwrap())];
    let args = ["verify", "--work", "1", "--smoke", "smoke.sh"];
    let (code, out) = lane.run_env("lane", &args, &env);
    assert_eq!(code, 0, "{out}");
    for header in [
        "# Tidy: comments",
        "# Tidy: lines",
        "# Review and merge verdict",
    ] {
        let prompt = &lane.prompts(header)[0];
        assert!(prompt.contains("// shown"), "{prompt}");
        for skipped in ["gen/x.rs", "// hidden"] {
            assert!(!prompt.contains(skipped), "{skipped}: {prompt}");
        }
    }
}

#[test]
fn a_review_runs_its_pipelines_model_and_effort_and_records_them() {
    let (model, effort) = ("claude-opus-5-6", json!("high"));
    let lane = claimed_on(lean("yes", json!([]), json!([])), "");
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
    assert_eq!(asked("--model"), model);
    assert_eq!(asked("--effort"), effort);
    assert!(args.iter().any(|a| *a == "--safe-mode"));
    let row = &lane.review()["lenses"][0];
    assert_eq!((&row["model"], &row["effort"]), (&json!(model), &effort));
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
        let lane = claimed_on(lean("yes", json!([]), json!([])), "");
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
                    common::let_go(&lane.db, "third", "3");
                }
            }
            _ => {}
        }
        let bin = lane.dir.path().join("bin");
        std::fs::rename(bin.join("claude"), bin.join("agent")).unwrap();
        std::fs::rename(bin.join("claude.json"), bin.join("agent.json")).unwrap();
        let log = bin.join("config.log");
        let wrapper = format!(
            "echo \"$CLAUDE_CONFIG_DIR\" >> {}\nexec {} \"$@\"\n",
            log.display(),
            bin.join("agent").display()
        );
        common::program(bin.join("claude"), wrapper);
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
    let lane = claimed_on(lean("yes", json!([]), json!([])), "");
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
    calls
        .filter(|c: &Value| !c["prompt"].as_str().unwrap().contains("# Tidy: "))
        .collect()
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
fn a_recheck_no_account_could_run_says_so_beside_the_findings() {
    let all = "every listed Claude account is used up (one, two); the last one said: ";
    let runs = lean("no", risk("r"), json!([]));
    let lane = lane(runs.clone());
    lane.smoke();
    let bin = lane.dir.path().join("bin");
    let accounts = ["one", "two"].map(|name| {
        let fake = Path::new(BIN).with_file_name("chaperone-fake");
        std::os::unix::fs::symlink(fake, bin.join(name)).unwrap();
        format!("{name}={}", bin.join(name).display())
    });
    let list = accounts.join(",");
    let verify = |runs: &Value| {
        for name in ["one", "two"] {
            let script = json!({"version": "1", "runs": runs}).to_string();
            std::fs::write(bin.join(format!("{name}.json")), script).unwrap();
        }
        let env = [("CHAPERONE_CLAUDE_ACCOUNTS", list.as_str())];
        let (code, out) = lane.run_env("lane", &["verify", "--work", "1"], &env);
        assert_eq!(code, 0, "{out}");
        out["stopped"]["why"].as_str().unwrap().to_string()
    };
    let why = verify(&runs);
    assert!(why.starts_with("1 finding(s) still block"), "{why}");
    assert!(!why.contains(all), "{why}");

    commit_lib(&lane, "a\nc\n");
    lane.smoke();
    let why = verify(&json!([ended("s1", SPENT)]));
    assert!(why.contains(all), "{why}");
    assert_eq!(titled(&lane, "r")["blocks"], true);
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
    let one = "payload_json->>'account' = 'one' AND payload_json->>'session_id' = 's1'
        AND payload_json->>'output' = 4";
    assert_eq!(lane.events(one), 1);
    let spent = spent_on(&lane);
    assert_eq!(
        (&spent[0][0], spent[0][1].is_string()),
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
fn a_verify_waits_when_no_account_has_room_and_records_no_result() {
    let (lane, list) = listed(&[("one", answers("s1")), ("two", answers("s2"))]);
    uses(&lane, "one", 90);
    uses(&lane, "two", 98);
    let limit = lane.db.with_file_name("plans.toml");
    std::fs::write(&limit, "machine = 'm'\nclaude_limit = 90\n").unwrap();
    let env = [("CHAPERONE_CLAUDE_ACCOUNTS", list.as_str())];
    let verify = || lane.run_env("lane", &["verify", "--work", "1"], &env).1;
    let out = verify();
    assert_eq!(out["stopped"]["check"], "tidy");
    let why = out["stopped"]["why"].as_str().unwrap();
    for part in [
        "every listed Claude account is used up (one: week at 90% used, resets at ",
        "; two: week at 98% used, ",
        "nothing ran: run it again after 20",
    ] {
        assert!(why.contains(part), "{part}: {why}");
    }
    let ran = "kind = 'check.finished' AND payload_json->>'check' IN ('tidy', 'review')";
    assert_eq!(lane.events(ran), 0);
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
    assert_eq!(verify()["stopped"], Value::Null);
    assert_eq!(calls(&lane, "one").len(), 1);
}

#[test]
fn an_account_that_fills_during_a_verify_gets_no_more_sessions() {
    // The tidy session fills it, before the review's.
    let lane = tidy_lane(tidied(json!([]), json!([]), json!([])), "a\n// b\nb\n");
    lane.smoke();
    let bin = lane.dir.path().join("bin");
    std::fs::rename(bin.join("claude"), bin.join("agent")).unwrap();
    std::fs::rename(bin.join("claude.json"), bin.join("agent.json")).unwrap();
    let wrapper = format!(
        "cd {root}\nfor a; do :; done\n\
         if [ \"$a\" = /usage ]; then\n\
         used=$(cat used 2>/dev/null || echo 10)\n\
         echo \"Current week (all models): $used% used\"; exit\nfi\n\
         [ \"$a\" = --version ] && exec bin/agent --version\n\
         echo 98 > used\nsed -i.bak 's/\"tried_at\":[0-9]*/\"tried_at\":0/' {home}/claude-usage/*.json\n\
         exec bin/agent \"$@\"\n",
        root = lane.dir.path().display(),
        home = lane.db.parent().unwrap().display(),
    );
    common::program(bin.join("claude"), wrapper);
    let (_, out) = lane.run_env("lane", &["verify", "--work", "1"], &[]);
    assert!(out.to_string().contains("week at 98% used"), "{out}");
    assert_eq!(lane.events("payload_json->>'check' = 'tidy'"), 1);
    assert_eq!(lane.events("payload_json->>'check' = 'review'"), 0);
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

/// Failed tests hold a commit ready only when it changes code.
#[test]
fn a_commit_that_cannot_pass_gets_no_review_session() {
    for (check, code, holds) in [
        ("tests", true, true),
        ("tests", false, false),
        ("smoke", true, true),
    ] {
        let lane = claimed_on(lean("yes", json!([]), json!([])), "");
        let profile = format!("[{check}]\ncommands = [[\"test\", \"!\", \"-f\", \"docs/fail\"]]\n");
        base_profile(&lane, &profile);
        lane.plan("1. do it\n");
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
        if check == "smoke" {
            assert_eq!(run("diff").0, 0);
            assert_eq!(run("smoke").1["payload"]["result"], "pass");
        }
        let (exit, out) = review_of(&lane);
        assert_eq!(exit, 0, "{out}");
    }
}

#[test]
fn tests_no_machine_here_can_run_stop_verify_and_the_handoff() {
    let lane = claimed_on(lean("yes", json!([]), json!([])), "");
    let here = std::env::consts::OS;
    let other = if here == "macos" { "linux" } else { "macos" };
    let suite = format!(
        "[tests]\n[[tests.suites]]\nname = \"far\"\nneeds = {{ system = \"{other}\" }}\ncommands = [[\"true\"]]\n"
    );
    base_profile(&lane, &suite);
    lane.plan("1. do it\n");
    git(&lane.wt, &["add", "."], &[("lib.rs", b"changed\n")]);
    lane.commit();
    lane.smoke();
    let out = lane.verify();
    let why = format!(
        "this machine can run none of the tests: far needs {other}, this machine is {here}"
    );
    assert_eq!(out["stopped"], json!({"check": "tests", "why": why}));
    let row = step(&out, "tests");
    assert_eq!(
        (&row["passed"], &row["not_run"][0]["name"]),
        (&json!(false), &json!("far"))
    );
    let (code, refused) = lane.handoff();
    assert_eq!(code, 1, "{refused}");
    assert!(
        refused.to_string().contains("tests_or_no_code"),
        "{refused}"
    );
}

#[test]
fn verify_stops_on_a_failed_suite_this_run_could_not_run() {
    let rules = "[smoke]\ncommands = [[\"true\"]]\n[[smoke.suites]]\nname = \"tool\"\n\
                 needs = { tools = [\"some-tool\"] }\ncommands = [[\"some-tool\"]]\n";
    let lane = claimed_on(clean(), rules);
    lane.plan("1. do it\n");
    lane.commit();
    let tool = lane.dir.path().join("bin/some-tool");
    common::program(&tool, "exit 1");
    let (_, out) = lane.run("lane", &["check", "run", "smoke", "--work", "1"]);
    assert_eq!(out["payload"]["result"], "fail", "{out}");
    std::fs::remove_file(tool).unwrap();
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap_or_default();
    assert!(
        why.starts_with(r#"smoke failed: ["some-tool"] exited 1"#),
        "{out}"
    );
    let stands = "that stands, as this run could not run tool needs some-tool";
    assert!(why.contains(stands), "{why}");
}

#[test]
fn verify_runs_the_tests_on_the_ready_head() {
    let lane = claimed_on(lean("yes", json!([]), json!([])), "");
    let profile = "[tests]\ncommands = [[\"sh\", \"-c\", \"test ! -f fail\"]]\n";
    base_profile(&lane, profile);
    lane.plan("1. do it\n");
    git(&lane.wt, &["add", "fail"], &[("fail", b"x\n")]);
    lane.commit();
    let checks = |out: &Value| -> Vec<String> {
        steps(out)
            .into_iter()
            .map(|s| s.0)
            .filter(|c| c != "tidy")
            .collect()
    };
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
    let row = step(&out, "tests");
    assert_eq!(
        (&row["carried_from"], &row["passed"]),
        (&json!(fixed.trim()), &json!(true))
    );
    assert_eq!((tests_ran(), lane.handoff().0), (2, 0));
    commit_lib(&lane, "a\nb\nc\n");
    lane.smoke();
    let out = lane.verify();
    assert_eq!(
        (checks(&out), &step(&out, "tests")["carried_from"]),
        (all.map(String::from).into(), &Value::Null)
    );
    assert_eq!((tests_ran(), lane.handoff().0), (3, 0));
}

/// The repo's own commands keep what logs Codex in, and nothing else of the session's (#648).
#[test]
fn the_tests_see_codexs_login_and_not_the_session() {
    let sees = r#"test "$CODEX_HOME" = /codex && test -z "$CODEX_THREAD_ID$DAISY_SESSION""#;
    let commands = json!([["sh", "-c", sees]]);
    let lane = claimed_on(clean(), "");
    base_profile(&lane, &format!("[tests]\ncommands = {commands}\n"));
    lane.commit();
    let env = [
        ("CODEX_HOME", "/codex"),
        ("CODEX_THREAD_ID", "t"),
        ("DAISY_SESSION", "s"),
    ];
    let run = ["check", "run", "tests", "--work", "1"];
    let (code, out) = lane.run_env("lane", &run, &env);
    assert_eq!(
        (code, &out["payload"]["result"]),
        (0, &json!("pass")),
        "{out}"
    );
}

#[test]
fn verify_names_an_unreliable_test() {
    let lane = claimed_on(lean("yes", json!([]), json!([])), "");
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
    let row = step(&out, "tests");
    let got = (&row["check"], &row["passed"], &row["unreliable"]);
    assert_eq!(got, (&json!("tests"), &json!(true), &json!(["adds"])));
}

#[test]
fn a_no_whose_blockers_are_all_waived_counts_as_yes() {
    let lane = claimed_on(lean("no", risks(&["a", "b"]), json!([])), "");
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
    assert_eq!(lane.sessions(), 1);
}

#[test]
fn a_no_is_yes_only_when_it_had_blockers_and_all_are_settled() {
    for found in [json!([]), risk("r")] {
        let runs = lean("no", found.clone(), json!([]));
        let lane = claimed_on(runs.clone(), "");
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
        recheck_raising(&lane, &runs, &[(&f, "fixed")], json!([]), "no");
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
fn a_no_stays_no_while_an_earlier_rounds_blocker_is_open() {
    let lane = claimed_on(lean("no", risk("cut: x"), json!([])), "");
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
        "finding", "waive", &event, key, "--kind", kind, "--reason", "r", "--by", "owner",
    ];
    let claims = ["fixed", "disproved"].contains(&kind);
    let args = [&args[..], if claims { &["--ref", "lib.rs:1"] } else { &[] }].concat();
    assert_eq!(l.run("owner", &args).0, 0);
}

#[test]
fn a_lane_carries_or_skips_a_smoke() {
    let lane = claimed_on(lean("yes", json!([]), json!([])), "");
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
}

#[test]
fn a_review_sees_a_carried_or_skipped_smoke() {
    for skip in [false, true] {
        let lane = claimed_on(lean("yes", json!([]), json!([])), "");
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
    let lane = claimed_on(lean("yes", json!([]), json!([])), rules);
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

/// A finding of kind `test` never blocks, whatever severity the
/// session gave it: a `blocker` is stored as an `improvement` with the
/// severity it was raised as, and the lane is ready.
#[test]
fn a_test_finding_never_blocks() {
    let mut found = risk("add a test");
    (found[0]["severity"], found[0]["kind"]) = (json!("blocker"), json!("test"));
    let lane = claimed_on(lean("yes", found, json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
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

/// With `[smoke]` declared, a review waits for a harness smoke that
/// passed. A no that raises nothing the lane could fix stays no after a
/// fix. A required lens runs beside the one session, on its runner.
#[test]
fn a_no_without_a_finding_stays_no() {
    let mut runs = lean("no", json!([]), json!([]));
    let none = says("# Review: loss", json!({"findings": []}));
    runs.as_array_mut().unwrap().insert(0, none);
    let rules = format!("[smoke]\ncommands = [[\"true\"]]\n{LOSS}[\"lib.rs\"]\n");
    let lane = claimed_on(runs, &rules);
    lane.plan("1. do it\n");
    lane.commit();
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
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.starts_with("the verdict is not yes"), "{out}");
    let lenses: Vec<_> = lane.review()["lenses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["lens"].clone())
        .collect();
    assert_eq!(lenses, [json!("lean"), json!("loss")]);
    let prompt = &lane.prompts("# Review and merge verdict")[0];
    assert!(
        prompt.contains("The lane's plan named no cases"),
        "{prompt}"
    );
    commit_lib(&lane, "a\nfixed\n");
    assert_eq!(lane.run("lane", &smoke).0, 0);
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.starts_with("the verdict is not yes"), "{out}");
    assert_eq!(newest(&lane, "merge_verdict")["after_review"], true);
}

#[test]
fn one_verify_takes_the_lanes_smoke_script_to_the_result() {
    let lane = claimed_on(lean("yes", json!([]), json!([])), "");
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
        (vec!["tidy".into(), "smoke".into()], &stopped)
    );
    let out = verify("nope.sh");
    assert_eq!(
        (checks(&out).len(), &out["stopped"]["check"]),
        (1, &json!("smoke"))
    );
    let sessions = "payload_json->>'check' IN ('review', 'merge_verdict')";
    assert_eq!(lane.events(sessions), 0);
    std::fs::write(lane.wt.join("smoke.sh"), "echo it ran\n").unwrap();
    let out = verify("smoke.sh");
    let all = ["tidy", "smoke", "diff", "review", "tests", "verdict"];
    assert_eq!(
        (checks(&out), &out["stopped"]),
        (all.map(String::from).into(), &Value::Null)
    );
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_missing_smoke_names_the_script_and_the_skip() {
    let lane = claimed_on(lean("yes", json!([]), json!([])), "");
    lane.plan("1. do it\n");
    lane.commit();
    let out = lane.verify();
    let why = out["stopped"]["why"].as_str().unwrap();
    for want in [
        "verify --smoke <script>",
        "under 20 changed code lines",
        "small_change",
    ] {
        assert!(why.contains(want), "{want}: {why}");
    }
}

/// Where the base profile declares `[smoke]`, verify runs it after diff: a failing one stops
/// verify before the review; a commit that carries a passing one, or skips from it, runs none.
#[test]
fn verify_runs_a_declared_smoke_unless_one_is_carried() {
    let rules = "[smoke]\ncommands = [[\"sh\", \"-c\", \"test ! -f fail\"]]\n";
    let lane = claimed_on(lean("yes", json!([]), json!([])), rules);
    lane.plan("1. do it\n");
    git(&lane.wt, &["add", "fail"], &[("fail", b"x\n")]);
    lane.commit();
    let checks = |out: &Value| -> Vec<String> { steps(out).into_iter().map(|s| s.0).collect() };
    let out = lane.verify();
    assert_eq!(checks(&out), ["tidy", "diff", "smoke"], "{out}");
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(
        why.starts_with(r#"smoke failed: ["sh","-c","test ! -f fail"] exited 1"#),
        "{why}"
    );
    assert_eq!(lane.events("payload_json->>'check' = 'review'"), 0);
    git(&lane.wt, &["rm", "-q", "fail"], &[]);
    git(&lane.wt, &["commit", "-qm", "fix"], &[]);
    let out = lane.verify();
    let all = ["tidy", "diff", "smoke", "review", "tests", "verdict"];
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
    let lane = claimed_on(runs, "");
    lane.plan("1. do it\n");
    commit_lib(&lane, lib);
    lane
}

fn on_lean6(lane: &Lane) {
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    db.execute("UPDATE lanes SET pipeline_id = 'lean6'", [])
        .unwrap();
}

fn held_lane(runs: Value, lib: &str) -> Lane {
    let lane = tidy_lane(runs, lib);
    on_lean6(&lane);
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
    let lane = held_lane(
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
    let lane = held_lane(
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
    let lane = held_lane(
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
    let lane = held_lane(tidied(json!([]), twice, json!([])), "a\nb\n");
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

fn cut_lane(runs: Value, lib: &str) -> Lane {
    let lane = tidy_lane(runs, lib);
    for (key, value) in [("user.name", "Lane"), ("user.email", "lane@t")] {
        git(&lane.wt, &["config", key, value], &[]);
    }
    lane
}

fn said(lane: &Lane, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(&lane.wt)
        .args(args)
        .output();
    let out = out.unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

fn lib(lane: &Lane) -> String {
    std::fs::read_to_string(lane.wt.join("lib.rs")).unwrap()
}

#[test]
fn the_harness_commits_its_cuts_and_the_review_reads_them() {
    let lines = json!([{"path": "lib.rs", "line": 1, "quote": "a", "now": "it is c"}]);
    let rulings = json!([
        ruling("c1", "cut"),
        ruling("c2", "cut"),
        ruling("c3", "shorten"),
        ruling("c4", "cut")
    ]);
    let text = "a;\n// b is two\nb;\n/// Doc.\nc;\n// long\nd;\ne(); // e\n";
    let lane = cut_lane(tidied(rulings, lines, json!([])), text);
    let judged = said(&lane, &["rev-parse", "HEAD"]);
    let out = smoked(&lane);
    assert_eq!(out["stopped"], Value::Null, "{out}");
    let head = said(&lane, &["rev-parse", "HEAD"]);
    assert_eq!(said(&lane, &["rev-parse", "HEAD~1"]), judged);
    assert_eq!(out["steps"][0]["commit"], json!(head), "{out}");
    let later = out["steps"].as_array().unwrap()[1..].iter();
    assert!(later.into_iter().all(|s| s["head"] == json!(head)), "{out}");
    let show = ["show", "--format=%an %ae %cn", "--stat", "--oneline"];
    let shown = said(&lane, &[&show[..], &["--format=%an %ae %cn"]].concat());
    assert!(shown.starts_with("Lane lane@t Lane"), "{shown}");
    assert!(shown.contains("1 file changed, 1 deletion(-)"), "{shown}");
    assert_eq!(lib(&lane), text.replace("// b is two\n", ""));
    assert_eq!(said(&lane, &["status", "--porcelain"]), "?? smoke.sh");

    let prompt = &lane.prompts("# Review and merge verdict")[0];
    let doubts = prompt
        .split("## Lines a quick check doubts")
        .nth(1)
        .unwrap();
    for (part, there) in [
        (r#""kind":"stale","line":1"#, true),
        ("/// Doc.", true),
        ("e(); // e", true),
        ("// long", false),
        ("b is two", false),
    ] {
        let rows = doubts.split("```").nth(1).unwrap();
        assert_eq!(rows.contains(part), there, "{part}: {rows}");
    }
    let page = Command::new(BIN)
        .arg("--db")
        .arg(&lane.db)
        .args(["lane", "1", "--merge"])
        .output();
    let page = String::from_utf8(page.unwrap().stdout).unwrap();
    for part in ["lib.rs:2: // b is two", "open: shorten lib.rs:6"] {
        assert!(page.contains(part), "{part}: {page}");
    }

    let sessions = lane.prompts("# Tidy: ").len();
    let out = smoked(&lane);
    assert_eq!(out["steps"][0]["replayed"], true, "{out}");
    assert_eq!(lane.prompts("# Tidy: ").len(), sessions);
    assert_eq!(said(&lane, &["rev-parse", "HEAD"]), head);
    assert_eq!(lane.handoff().0, 0);
}

#[test]
fn a_comment_a_fix_adds_is_cut_before_its_recheck() {
    let blocker = json!([{"severity": "blocker", "title": "t", "body": "b", "path": "lib.rs",
        "line": 1, "kind": "behaviour"}]);
    let lane = cut_lane(tidied(json!([]), json!([]), blocker), "a\nb\n");
    assert_eq!(smoked(&lane)["stopped"]["check"], "review");
    script(
        &lane,
        &tidied(json!([ruling("c1", "cut")]), json!([]), json!([])),
    );
    commit_lib(&lane, "a;\n// new\nfixed;\n");
    let out = smoked(&lane);
    assert_eq!(lib(&lane), "a;\nfixed;\n", "{out}");
    let head = said(&lane, &["rev-parse", "HEAD"]);
    assert_eq!(newest(&lane, "review")["head_sha"], json!(head));
    assert!(!lane.review()["rechecked_from"].is_null());

    commit_lib(&lane, "a;\n// new\nfixed;\nc;\n");
    smoked(&lane);
    assert_eq!(
        lib(&lane),
        "a;\nfixed;\nc;\n",
        "one that comes back is cut again"
    );
}

#[test]
fn a_cut_leaves_an_uncommitted_edit_and_a_ready_lane_alone() {
    let cut = || tidied(json!([ruling("c1", "cut")]), json!([]), json!([]));
    let lane = cut_lane(cut(), "a;\n// x\nb;\n");
    let head = said(&lane, &["rev-parse", "HEAD"]);
    std::fs::write(lane.wt.join("lib.rs"), "a;\n// x\nmine;\n").unwrap();
    let out = smoked(&lane);
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lib(&lane), "a;\n// x\nmine;\n");
    assert_eq!(said(&lane, &["rev-parse", "HEAD"]), head);

    let lane = cut_lane(tidied(json!([]), json!([]), json!([])), "a\nb\n");
    assert_eq!(smoked(&lane)["stopped"], Value::Null);
    assert_eq!(lane.handoff().0, 0);
    script(&lane, &cut());
    let head = commit_lib(&lane, "a;\n// x\nb;\n");
    smoked(&lane);
    assert_eq!(said(&lane, &["rev-parse", "HEAD"]), head);
    assert_eq!(newest(&lane, "tidy")["cut"], json!([]));

    let lane = cut_lane(cut(), "a;\n// x\nb;\n");
    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    git(&lane.wt, &["add", "o.rs"], &[("o.rs", b"o\n")]);
    git(&lane.wt, &["commit", "-qm", "o"], &[]);
    let main = ["update-ref", "refs/remotes/origin/main", "HEAD"];
    git(&lane.wt, &main, &[]);
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    git(&lane.wt, &["merge", "-q", "--no-edit", "main"], &[]);
    let head = said(&lane, &["rev-parse", "HEAD"]);
    smoked(&lane);
    assert_eq!(said(&lane, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_kept_comment_is_not_cut() {
    let cut = || tidied(json!([ruling("c1", "cut")]), json!([]), json!([]));
    let kept = |lane: &Lane, body: &str, why: &str| {
        let trailer = format!("c\n\nTidy-kept: lib.rs:{why}");
        let body = [("lib.rs", body.as_bytes())];
        git(&lane.wt, &["commit", "-qam", &trailer], &body);
        smoked(lane);
        lib(lane)
    };
    let text = "a;\n// x\nb;\n";
    let lane = cut_lane(cut(), "a;\n");
    assert_eq!(kept(&lane, text, "2 a tool reads it"), text);
    let tidy = newest(&lane, "tidy");
    assert_eq!(tidy["kept"][0]["kept"], "a tool reads it", "{tidy}");
    assert_eq!((&tidy["cut"], &tidy["open"]), (&json!([]), &json!([])));
    let mut page = Command::new(BIN);
    let page = page.arg("--db").arg(&lane.db);
    let page = page.args(["lane", "1", "--merge"]).output().unwrap();
    let page = String::from_utf8(page.stdout).unwrap();
    assert!(page.contains("· kept: cut lib.rs:2: a tool"), "{page}");
    let moved = "a;\nc;\n// x\nb;\n";
    commit_lib(&lane, moved);
    smoked(&lane);
    assert_eq!(lib(&lane), moved);

    let block = "a;\n/*\n x is it\n */\nb;\n";
    let lane = cut_lane(cut(), "a;\n");
    assert_eq!(kept(&lane, block, "2 a tool reads it"), block);

    // Restored after its cut, further down, and named by the line it was cut from.
    let lane = cut_lane(cut(), text);
    smoked(&lane);
    assert_eq!(lib(&lane), "a;\nb;\n");
    assert_eq!(kept(&lane, moved, "2 a tool reads it"), moved);

    let lane = cut_lane(cut(), "a;\n");
    assert_eq!(kept(&lane, text, "2 later"), "a;\nb;\n");
}

#[test]
fn a_cut_never_overwrites_what_the_lane_does_meanwhile() {
    let text = "a;\n// x\nb;\n";
    let edit = "printf 'mine;\\n' >> lib.rs";
    let staged = "printf 'mine;\\n' >> lib.rs; PATH=${PATH#*:} git add lib.rs";
    let commit = "PATH=${PATH#*:} git commit -q --allow-empty -m mine";
    let switch = "PATH=${PATH#*:} git switch -q -c other";
    let locked = ": > \"$(PATH=${PATH#*:} git rev-parse --absolute-git-dir)/index.lock\"";
    let with_edit = "a;\n// x\nb;\nmine;\n";
    for (at, does, left, commits) in [
        ("--get commit.gpgsign", edit, with_edit, 0),
        ("--get commit.gpgsign", staged, with_edit, 0),
        ("--get commit.gpgsign", commit, text, 1),
        ("--get commit.gpgsign", locked, text, 0),
        ("write-tree", edit, with_edit, 0),
        ("update-ref", edit, "a;\nb;\nmine;\n", 1),
        ("update-ref", commit, "a;\nb;\n", 1),
        ("update-ref", switch, "a;\nb;\n", 1),
    ] {
        let lane = cut_lane(
            tidied(json!([ruling("c1", "cut")]), json!([]), json!([])),
            text,
        );
        let head = said(&lane, &["rev-parse", "HEAD"]);
        let (bin, once) = (
            lane.dir.path().join("bin/git"),
            lane.dir.path().join("once"),
        );
        let shim = format!(
            "case \" $* \" in *\" {at} \"*) if [ ! -e '{once}' ]; then : > '{once}'; \
             (unset GIT_INDEX_FILE; cd '{wt}' && {does}); fi;; esac\nPATH=${{PATH#*:}} exec git \"$@\"\n",
            once = once.display(),
            wt = lane.wt.display()
        );
        common::program(&bin, &shim);
        smoked(&lane);
        assert!(once.exists(), "{at}: never reached");
        assert_eq!(lib(&lane), left, "{at}: {does}");
        let range = format!("{head}..HEAD");
        let since = said(&lane, &["rev-list", "--count", &range]);
        assert_eq!(since, commits.to_string(), "{at}: {does}");
        let index = said(&lane, &["diff", "--cached", "--name-only"]);
        let theirs = if does == staged { "lib.rs" } else { "" };
        assert_eq!(index, theirs, "{at}: {does}");
        let cut = newest(&lane, "tidy")["cut"].as_array().unwrap().len();
        assert_eq!(cut, usize::from(at == "update-ref"), "{at}: {does}");
    }
}

#[test]
fn a_repo_that_signs_gets_its_cuts_as_findings() {
    let text = "a;\n// x\nb;\n";
    let lane = cut_lane(
        tidied(json!([ruling("c1", "cut")]), json!([]), json!([])),
        text,
    );
    git(&lane.wt, &["config", "commit.gpgsign", "true"], &[]);
    let head = said(&lane, &["rev-parse", "HEAD"]);
    smoked(&lane);
    assert_eq!(
        (said(&lane, &["rev-parse", "HEAD"]), lib(&lane)),
        (head, text.into())
    );
    let prompt = &lane.prompts("# Review and merge verdict")[0];
    assert!(prompt.contains(r#""kind":"cut","line":2"#), "{prompt}");
}

#[test]
fn a_smoke_skip_stands_on_the_harness_commit() {
    let lane = cut_lane(tidied(json!([]), json!([]), json!([])), "a\nb\n");
    assert_eq!(smoked(&lane)["stopped"], Value::Null);
    script(
        &lane,
        &tidied(json!([ruling("c1", "cut")]), json!([]), json!([])),
    );
    let head = commit_lib(&lane, "a;\n// x\nc;\n");
    let skip = "check record --work 1 --check smoke --outcome skipped --reason small_change";
    let skip: Vec<_> = skip.split(' ').collect();
    let args = [&skip[..], &["--head", &head, "--note", "one line"]].concat();
    assert_eq!(lane.run("lane", &args).0, 0);
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_ne!(said(&lane, &["rev-parse", "HEAD"]), head);
    assert_eq!(lane.handoff().0, 0);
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
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(
        why.contains("--outcome fixed --commit <sha> --reason"),
        "{why}"
    );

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
fn a_lane_on_lean9_runs_no_tidy_pass_and_its_review_still_holds_wording() {
    let nit = json!([{"severity": "nit", "title": "restates", "body": "b", "path": "lib.rs",
        "line": 2, "kind": "comment"}]);
    let page = |lane: &Lane| {
        let mut page = Command::new(BIN);
        page.arg("--db")
            .arg(&lane.db)
            .args(["lane", "1", "--merge"]);
        String::from_utf8(page.output().unwrap().stdout).unwrap()
    };
    for (found, holds) in [(json!([]), false), (nit, true)] {
        let runs = tidied(json!([ruling("c1", "cut")]), json!([]), found);
        let lane = cut_lane(runs, "a;\n// b is two\nb;\n");
        common::restamp(&lane.db, 1, "lean9");
        let head = said(&lane, &["rev-parse", "HEAD"]);
        let out = smoked(&lane);
        assert!(steps(&out).iter().all(|s| s.0 != "tidy"), "{out}");
        assert_eq!(lane.prompts("# Tidy: ").len(), 0);
        assert_eq!(lane.events("payload_json->>'check' = 'tidy'"), 0);
        assert_eq!(said(&lane, &["rev-parse", "HEAD"]), head);
        let nits = out["stopped"]["nits"].as_array().map_or(0, Vec::len);
        assert_eq!(nits, usize::from(holds), "{out}");
        assert_eq!(lane.handoff().0, i32::from(holds));
        let page = page(&lane);
        assert_eq!(page.contains("Comments and docs"), holds, "{page}");
        assert_eq!(page.contains("open: restates"), holds, "{page}");
    }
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
    let lane = claimed_on(runs.clone(), &format!("{LOSS}[\"new.rs\"]\n"));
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
    let lane = claimed_on(runs.clone(), &format!("{LOSS}[\"lib.rs\"]\n"));
    lane.plan("1. do it\n");
    on_lean6(&lane);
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
        let lane = claimed_on(runs, &format!("{LOSS}[\"lib.rs\"]\n"));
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

fn convex_lane(files: &[(&str, &[u8])], cost: Option<Value>) -> Lane {
    convex_lane_in(tidied(json!([]), json!([]), json!([])), files, cost)
}

fn convex_lane_in(mut runs: Value, files: &[(&str, &[u8])], cost: Option<Value>) -> Lane {
    runs.as_array_mut().unwrap().push(match cost {
        Some(answer) => says("# Review: Convex", answer),
        None => json!({"when": "# Review: Convex", "exit": 1, "stderr": "down"}),
    });
    let lane = claimed_on(runs, "");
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
    let mut runs = clean();
    runs.as_array_mut().unwrap().insert(0, run);
    let lane = lane(runs);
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
    let lane = claimed_on(runs.clone(), &format!("{LOSS}[\"lib.rs\"]\n"));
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
    on_lean6(&lane);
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

    lane.orchestrated();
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
    let (_, again) = grant("orchestrator");
    assert_eq!(again["replayed"], true, "one for one commit and reason");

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
        common::boxed_program(&bin, &format!("{reach}{says}"));
    }
    home.to_str().unwrap().to_string()
}

fn extra_lane(runs: &Value, rules: &str) -> (Lane, String) {
    let lane = claimed_on(runs.clone(), rules);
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
    assert_eq!(review["extra"][0]["ran"], boxes(), "{review}");
}

const SECOND: &str = "# A second review";
const HIGH: &str = "[risk]\nhigh = [\"lib.rs\"]\n";

fn seconded(mut runs: Value, findings: Value) -> Value {
    let answer = says(SECOND, json!({"findings": findings}));
    runs.as_array_mut().unwrap().insert(0, answer);
    runs
}

fn verify_listed(lane: &Lane, home: &str, listed: &str) -> Value {
    let env = [("HOME", home), ("CHAPERONE_EXTRA_REVIEWERS", listed)];
    let (code, out) = lane.run_env("lane", &["verify", "--work", "1"], &env);
    assert_eq!(code, 0, "{out}");
    out
}

fn merge_page(lane: &Lane) -> String {
    let mut page = Command::new(BIN);
    let page = page
        .arg("--db")
        .arg(&lane.db)
        .args(["lane", "1", "--merge"]);
    let page = page.env("PATH", lane.dir.path().join("bin")).output();
    String::from_utf8(page.unwrap().stdout).unwrap()
}

#[test]
fn claude_reviews_a_high_risk_change_no_extra_reviewer_answered_on() {
    let found = json!([{"severity": "risk", "title": "lost", "body": "b", "path": "lib.rs",
        "line": 1, "yes_is_bug": false}]);
    let key = found_key("claude", "lib.rs", "lost");
    for (listed, ruled) in [("", "refuted"), ("agy", "refuted"), ("agy", "verified")] {
        let runs = checking(seconded(clean(), found.clone()), &[(&*key, ruled, None)]);
        let (lane, home) = extra_lane(&runs, HIGH);
        let bin = lane.dir.path().join("bin/agy");
        common::boxed_program(&bin, "echo broken >&2; exit 1");
        let out = verify_listed(&lane, &home, listed);
        let review = lane.review();
        let rows = review["extra"].as_array().unwrap();
        assert_eq!(rows.len(), 1 + usize::from(!listed.is_empty()), "{review}");
        if rows.len() == 2 {
            assert_eq!(rows[0]["ran"], false);
            assert!(rows[0]["first_error"].is_string(), "{review}");
        }
        let claude = rows.last().unwrap();
        assert_eq!(
            (&claude["reviewer"], &claude["model"], &claude["ran"]),
            (&json!("claude"), &json!("claude-sonnet-5-6"), &json!(true))
        );
        let asked = lane.prompts(SECOND);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("+b"), "{}", asked[0]);
        assert_eq!(lane.prompts(CHECKS).len(), 1);
        if ruled == "verified" {
            assert_eq!(out["stopped"]["check"], "review", "{out}");
            let found = &out["stopped"]["findings"][0];
            assert_eq!(found["found_by"], json!(["claude"]));
            continue;
        }
        assert_eq!(out["stopped"], Value::Null, "{out}");
        assert_eq!(lane.handoff().0, 0);
        let page = merge_page(&lane);
        let by = "second review: by claude-sonnet-5-6 (claude)";
        assert!(page.contains(by), "{page}");
    }
}

#[test]
fn a_high_risk_change_nobody_answered_on_waits_for_the_owner() {
    let (lane, home) = extra_lane(&clean(), HIGH);
    let out = verify_listed(&lane, &home, "");
    assert_eq!(out["stopped"]["check"], "second_review", "{out}");
    let why = out["stopped"]["why"].as_str().unwrap();
    let ask = "chaperone ask --work 1 --to owner --reason question.verdict_no";
    let act = "-- chaperone check waive second-review --work 1";
    assert!(why.contains(ask) && why.contains(act), "{why}");
    assert!(steps(&out).iter().any(|s| s.0 == "verdict"), "{out}");
    let (code, denied) = lane.handoff();
    assert_eq!(
        (code, &denied["details"]["gate"]),
        (1, &json!("second_review"))
    );
    let hint = denied["details"]["hint"].as_str().unwrap();
    assert!(hint.contains("says what to ask the owner"), "{denied}");

    let waive = |who: &str, by: &[&str]| {
        let args = [
            "check",
            "waive",
            "second-review",
            "--work",
            "1",
            "--reason",
            "I read it",
        ];
        lane.run(who, &[&args[..], by].concat())
    };
    assert_eq!(waive("lane", &[]).0, 1);
    let (code, refused) = waive("orchestrator", &["--by", "orchestrator"]);
    assert!(
        code == 1 && refused.to_string().contains("only the owner"),
        "{refused}"
    );
    assert_eq!(waive("owner", &["--by", "owner"]).0, 0);
    assert_eq!(verify_listed(&lane, &home, "")["stopped"], Value::Null);
    assert_eq!(lane.prompts(SECOND).len(), 1, "a review is not run again");
    assert_eq!(lane.handoff().0, 0);
    let page = merge_page(&lane);
    let said =
        "claude-sonnet-5-6 (claude) did not answer; owner decided to go on without one: I read it";
    assert!(page.contains(said), "{page}");
}

#[test]
fn a_fix_that_makes_the_change_high_risk_gets_the_whole_change_reviewed() {
    let same = found_key("recheck", "lib.rs", "same");
    let mut again = blocker_at("same", 99);
    again["severity"] = json!("risk");
    for (raised, same, title) in [
        (json!([]), None, "lost"),
        (json!([again]), Some(&*same), "same"),
    ] {
        let runs = lean("no", risk("main found it"), json!([]));
        let (lane, home) = extra_lane(&runs, "[risk]\nhigh = [\"new.rs\"]\n");
        verify_listed(&lane, &home, "");
        assert_eq!(lane.prompts(SECOND).len(), 0, "medium");
        let r = titled(&lane, "main found it");
        git(&lane.wt, &["add", "new.rs"], &[("new.rs", b"x\n")]);
        git(&lane.wt, &["commit", "-qm", "fix"], &[]);
        lane.smoke();
        let lost = json!([{"severity": "risk", "title": "lost", "body": "b", "path": "lib.rs",
        "line": null, "yes_is_bug": false}]);
        let key = found_key("claude", "lib.rs", "lost");
        let runs = checking(seconded(runs, lost), &[(&*key, "verified", same)]);
        recheck_raising(&lane, &runs, &[(&r, "fixed")], raised, "yes");
        let out = verify_listed(&lane, &home, "");
        let asked = lane.prompts(SECOND);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("\n+b\n") && asked[0].contains("\n+x\n"));
        assert!(!asked[0].contains("main found it"), "{}", asked[0]);
        let stopped = &out["stopped"]["findings"][0];
        assert_eq!(
            (&stopped["title"], &stopped["severity"]),
            (&json!(title), &json!("risk"))
        );
        let page = merge_page(&lane);
        assert!(
            page.contains("second review: by claude-sonnet-5-6 (claude)"),
            "{page}"
        );
    }
}

#[test]
fn an_answer_from_before_the_change_was_high_risk_does_not_count() {
    let lost = json!([{"severity": "risk", "title": "lost", "body": "b", "path": "lib.rs",
        "line": null, "yes_is_bug": false}]);
    let key = found_key("claude", "lib.rs", "lost");
    let (before, after) = match boxes() {
        true => (
            "by cursor-agent",
            "cursor-agent answered before the change was high risk",
        ),
        false => (
            "none; cursor-agent did not answer",
            "cursor-agent did not answer",
        ),
    };
    for ruled in ["refuted", "verified"] {
        let runs = checking(seconded(clean(), lost.clone()), &[(&*key, ruled, None)]);
        let (lane, home) = extra_lane(&runs, "[risk]\nhigh = [\"new.rs\"]\n");
        let answer = r#"{"is_error":false,"result":"{\"findings\":[]}"}"#;
        let answers = format!("cat > /dev/null; echo '{answer}'");
        common::boxed_program(&lane.dir.path().join("bin/cursor-agent"), &answers);
        let out = verify_listed(&lane, &home, "cursor-agent");
        assert_eq!(out["stopped"], Value::Null, "{out}");
        let page = merge_page(&lane);
        assert!(page.contains(&format!("second review: {before}")), "{page}");

        git(&lane.wt, &["add", "new.rs"], &[("new.rs", b"x\n")]);
        git(&lane.wt, &["commit", "-qm", "more"], &[]);
        lane.smoke();
        let out = verify_listed(&lane, &home, "cursor-agent");
        let asked = lane.prompts(SECOND);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("\n+b\n") && asked[0].contains("\n+x\n"));
        let mains = lane.prompts("# Review and merge verdict").len();
        assert_eq!((mains, lane.prompts("# Recheck the fix").len()), (1, 0));
        let page = merge_page(&lane);
        let said = format!("second review: by claude-sonnet-5-6 (claude); {after}");
        assert!(page.contains(&said), "{page}");
        if ruled == "verified" {
            assert_eq!(out["stopped"]["findings"][0]["title"], "lost", "{out}");
            continue;
        }
        assert_eq!(out["stopped"], Value::Null, "{out}");
        assert_eq!(lane.handoff().0, 0);
        verify_listed(&lane, &home, "cursor-agent");
        assert_eq!(lane.prompts(SECOND).len(), 1, "once a commit");
    }
}

#[test]
fn a_missing_second_review_is_shown_and_holds_no_other_change() {
    let (lane, home) = extra_lane(&clean(), "");
    assert_eq!(verify_listed(&lane, &home, "")["stopped"], Value::Null);
    assert_eq!(lane.prompts(SECOND).len(), 0);
    assert_eq!(lane.handoff().0, 0);
    let page = merge_page(&lane);
    let none = "second review: none; no second reviewer is set up";
    assert!(page.contains(none), "{page}");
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
    finds_after(lane, name, "", found);
}

fn finds_after(lane: &Lane, name: &str, first: &str, found: &[(&str, &str)]) {
    let found = found.iter().map(|(severity, title)| {
        json!({"severity": severity, "title": title, "body": "b".repeat(4001), "path": "/repo/lib.rs",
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
    let script = format!("cat > /tmp/prompt\n{first}\ncat <<'END'\n{says}END\n");
    common::boxed_program(&lane.dir.path().join("bin").join(name), &script);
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
        &[("question", "real"), ("blocker", "wrong")],
        &[("risk", "shaky")],
    ];
    let out = verify_extra(&lane, &home, found);
    assert_eq!(out["stopped"]["check"], "review", "{out}");
    let stopped = out["stopped"]["findings"].as_array().unwrap();
    assert_eq!(stopped.len(), 1, "{out}");
    assert_eq!(stopped[0]["title"], "real");
    assert_eq!(stopped[0]["severity"], "risk", "a confirmed question");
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

fn verify_agy(lane: &Lane, home: &str) -> Value {
    let env = [("HOME", home), ("CHAPERONE_EXTRA_REVIEWERS", "agy")];
    let (code, out) = lane.run_env("lane", &["verify", "--work", "1"], &env);
    assert_eq!(code, 0, "{out}");
    out
}

#[test]
fn tests_do_not_wait_for_an_extra_reviewer_and_its_answer_is_stored_whatever_they_say() {
    if !boxes() {
        return;
    }
    let after_tests = "i=0; while [ ! -e /repo/ran ]; do i=$((i+1)); [ $i -lt 300 ] || exit 9; \
                       sleep 0.1; done; [ \"$(tail -1 /repo/lib.rs)\" = b ] || exit 8";
    let real = extra_key("agy", "real");
    for (tests, ruled, stops) in [
        ("true", "refuted", Value::Null),
        ("true", "verified", json!("review")),
        ("false", "refuted", json!("tests")),
    ] {
        let runs = checking(clean(), &[(&*real, ruled, None)]);
        let lane = claimed_on(runs, "");
        let run = format!("cp lib.rs ../lane-1-review/ran; {tests}");
        base_profile(
            &lane,
            &format!("[tests]\ncommands = [[\"sh\", \"-c\", \"{run}\"]]\n"),
        );
        lane.plan("1. do it\n");
        commit_lib(&lane, "a\nb\n");
        lane.smoke();
        let home = extra_tools(&lane);
        finds_after(&lane, "agy", after_tests, &[("risk", "real")]);
        let out = verify_agy(&lane, &home);
        assert_eq!(out["stopped"]["check"], stops, "{out}");
        let review = lane.review();
        assert_eq!(review["extra"][0]["ran"], true, "{review}");
        let status = &review["extra"][0]["findings"][0]["status"];
        let holds = if ruled == "verified" {
            "confirmed"
        } else {
            "dropped"
        };
        assert_eq!(status, holds, "{review}");
        assert_eq!(lane.events("payload_json->>'check' = 'tests'"), 1);
    }
}

#[test]
fn a_main_review_that_holds_the_lane_runs_no_tests_and_one_that_failed_waits_for_nobody() {
    if !boxes() {
        return;
    }
    let real = extra_key("agy", "real");
    let runs = checking(
        lean("no", risk("r"), json!([])),
        &[(&*real, "verified", None)],
    );
    let (lane, home) = extra_lane(&runs, "");
    finds_after(&lane, "agy", "sleep 1", &[("risk", "real")]);
    let out = verify_agy(&lane, &home);
    let found = out["stopped"]["findings"].as_array().unwrap().iter();
    let mut titles: Vec<_> = found.map(|f| f["title"].as_str().unwrap()).collect();
    titles.sort();
    assert_eq!(titles, ["r", "real"], "{out}");
    assert_eq!(lane.events("payload_json->>'check' = 'tests'"), 0);

    let runs = json!([says("# Review and merge verdict", json!({"bogus": 1}))]);
    let (lane, home) = extra_lane(&runs, "");
    finds_after(&lane, "agy", "sleep 60", &[]);
    let started = std::time::Instant::now();
    let out = verify_agy(&lane, &home);
    assert!(started.elapsed().as_secs() < 40, "it waited for agy");
    assert_eq!(out["stopped"]["why"], "review not complete");
    assert!(lane.review().get("extra").is_none());
    assert_eq!(lane.events("payload_json->>'check' = 'tests'"), 0);
}

#[test]
fn on_a_recheck_an_extra_reviewer_sees_the_fix_and_blocks_only_on_its_lines() {
    if !boxes() {
        return;
    }
    let no = lean("no", risk("r"), json!([]));
    let (lane, home) = extra_lane(&no, "");
    finds(&lane, "agy", &[]);
    verify_agy(&lane, &home);
    let mut r = titled(&lane, "r");
    let fix = r"grep -qF '\n+fix 0\n' /tmp/prompt && ! grep -qF '\n+b\n' /tmp/prompt || exit 7";
    let (off, on) = (extra_key("agy", "off"), extra_key("agy", "on"));
    let bodies = ["a\nb\nfix 0\n", "new\nb\nfix 0\n", "new\nb\nfix 0\nmore\n"];
    for (n, body) in bodies.iter().enumerate() {
        commit_lib(&lane, body);
        lane.smoke();
        let key = if n == 0 { &off } else { &on };
        let runs = checking(no.clone(), &[(&**key, "verified", None)]);
        recheck_raising(&lane, &runs, &[(&r, "open")], json!([]), "no");
        let title = if n == 0 { "off" } else { "on" };
        let first = if n == 0 { fix } else { "" };
        finds_after(&lane, "agy", first, &[("blocker", title)]);
        verify_agy(&lane, &home);
        let review = lane.review();
        if n == 2 {
            assert!(review.get("extra").is_none(), "{review}");
            break;
        }
        assert_eq!(review["extra"][0]["ran"], true, "{review}");
        let f = titled(&lane, title);
        let severity = if n == 0 { "question" } else { "blocker" };
        assert_eq!(
            (&f["severity"], &f["blocks"]),
            (&json!(severity), &json!(n == 1))
        );
        r = titled(&lane, "r");
    }
}

/// What a recheck's second reviewer finds again, by what became of the first finding.
#[test]
fn a_finding_raised_again_is_new_unless_the_first_is_waived_or_open() {
    if !boxes() {
        return;
    }
    let (real, again) = (extra_key("agy", "real"), extra_key("agy", "again"));
    let new = extra_key("agy", "new");
    for (case, ruled, beside, stored, stops) in [
        ("waived-as-fixed-again", "", "", vec!["again"], true),
        ("waived-question-again", "", "", vec!["again"], true),
        ("waived-nit-again", "", "", vec!["again"], true),
        ("repeat-of-refuted", "", "refuted", vec!["again"], true),
        ("waived-again", "", "", vec![], false),
        ("new-beside-waived", "", "verified", vec!["new"], true),
        ("open-again", "open", "", vec![], true),
        ("refuted-again", "disproved", "", vec!["again"], true),
        ("fixed-in-this-run", "fixed", "", vec!["again"], true),
        ("fixed-came-back", "fixed", "", vec!["again"], true),
    ] {
        let question = case == "waived-question-again";
        let mut main = risk("r");
        if question {
            let asks = json!({"severity": "question", "title": "real", "body": "b",
                "path": "lib.rs", "line": 1, "kind": "behaviour"});
            main.as_array_mut().unwrap().push(asks);
        }
        let no = lean("no", main, json!([]));
        let verdict = if question { "refuted" } else { "verified" };
        let first = checking(no.clone(), &[(&*real, verdict, None)]);
        let (lane, home) = extra_lane(&first, "");
        let nit = case == "waived-nit-again";
        finds(&lane, "agy", &[(if nit { "nit" } else { "risk" }, "real")]);
        verify_agy(&lane, &home);
        let asked = &lane.prompts(CHECKS)[0];
        assert!(!asked.contains("earlier review findings"), "no-earlier");
        let (r, f) = (titled(&lane, "r"), titled(&lane, "real"));
        assert_eq!(f["blocks"], !nit && !question, "no-earlier");

        let mut rulings = vec![(&r, "fixed"), (&f, ruled)];
        if ruled.is_empty() {
            let fixed = case == "waived-as-fixed-again";
            waive(&lane, &f, if fixed { "fixed" } else { "accepted" });
            rulings.pop();
        }
        if ruled == "disproved" {
            assert_eq!(prove(&lane, &f, "lib.rs:1 stops it").0, 0);
        }
        if case == "fixed-came-back" {
            commit_lib(&lane, "one\n");
            lane.smoke();
            recheck_raising(&lane, &no, &[(&r, "open"), (&f, "fixed")], json!([]), "no");
            finds(&lane, "agy", &[]);
            verify_agy(&lane, &home);
            assert_eq!(titled(&lane, "real")["status"], "fixed");
            rulings.pop();
        }
        commit_lib(&lane, "two\n");
        lane.smoke();
        let first = key(&f);
        let mut said = vec![(&*again, "verified", Some(&*first))];
        let mut found = vec![(if nit { "question" } else { "risk" }, "again")];
        if beside == "refuted" {
            said = vec![
                (&*again, "verified", Some(&*new)),
                (&*new, "refuted", Some(&*first)),
            ];
        } else if !beside.is_empty() {
            said.push((&*new, beside, None));
        }
        if !beside.is_empty() {
            found.push(("risk", "new"));
        }
        recheck_raising(&lane, &checking(no, &said), &rulings, json!([]), "yes");
        finds(&lane, "agy", &found);
        let out = verify_agy(&lane, &home);

        let review = lane.review();
        let titles = review["findings"].as_array().unwrap().iter();
        let titles: Vec<_> = titles.map(|f| f["title"].as_str().unwrap()).collect();
        assert_eq!(titles, stored, "{case}: {review}");
        assert_eq!(out["stopped"]["check"] == "review", stops, "{case}: {out}");
        let row = &review["extra"][0]["findings"][0];
        let (status, same) = match case {
            "waived-again" | "new-beside-waived" => ("dropped", json!(first)),
            "open-again" => ("confirmed", json!(first)),
            _ => ("confirmed", Value::Null),
        };
        assert_eq!(
            (&row["status"], &row["same_as"]),
            (&json!(status), &same),
            "{case}"
        );
        let asked = lane.prompts(CHECKS);
        let shown = asked[asked.len() - 1].contains(&format!("\"key\":\"{first}\""));
        assert!(shown, "{case}: {}", asked[asked.len() - 1]);
    }
}

fn tail_lane() -> Lane {
    let lane = unsmoked_tail_lane();
    lane.smoke();
    std::fs::remove_file(lane.wt.join("smoke.sh")).unwrap();
    lane
}

fn unsmoked_tail_lane() -> Lane {
    tail_lane_on("")
}

fn tail_lane_on(rules: &str) -> Lane {
    let lane = claimed_on(clean(), rules);
    let bin = lane.dir.path().join("bin");
    let at = bin.display();
    let gh = format!(
        r#"echo "$*" >> {at}/gh.log
case "$1 $2" in
"pr create") cat > {at}/body; [ ! -e {at}/during ] || sh {at}/during; echo https://github.com/o/r/pull/7;;
"api graphql") cat {at}/pr.json; [ ! -e {at}/once ] || rm {at}/pr.json;;
"api repos/o/r/pulls/7") cat > {at}/patched; [ "$3" != --jq ] || exec cat {at}/body; [ ! -e {at}/nopatch ] || exit 1;;
"run view") [ ! -e {at}/log ] || exec cat {at}/log
  printf 'test\tRun\t2026-01-01T00:00:00.0Z \033[31mFAIL\033[0m it_broke\n';;
"run rerun") [ ! -e {at}/norerun ] || {{ echo no rights >&2; exit 1; }};;
esac"#
    );
    let herdr = format!(
        r#"[ "$2" = list ] && exec cat {at}/agents.json
[ -e {at}/refuse ] && {{ sh {at}/refuse; exit 1; }}
echo "$4" >> {at}/prompts"#
    );
    let systemctl = format!("cat {at}/timer");
    let launchctl =
        format!("grep -qx active {at}/timer || {{ echo Could not find service >&2; exit 1; }}");
    for (name, body) in [
        ("gh", gh),
        ("herdr", herdr),
        ("systemctl", systemctl),
        ("launchctl", launchctl),
    ] {
        common::program(bin.join(name), body);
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
        let words = json!({"summary": "stored", "brief": {"goal": "g", "merge_case": "m",
            "problem": "p", "solution": "s"}});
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
                    "databaseId": 42,
                    "checkSuite": {"workflowRun": {"databaseId": 1, "workflow": {"databaseId": 5}}}}),
            })
            .collect();
        let mut pr = json!({"state": "OPEN", "mergeable": "MERGEABLE", "headRefOid": self.head(),
        "baseRef": {"branchProtectionRule": {"requiredStatusCheckContexts": ["test"]},
            "rules": {"nodes": []}},
        "commits": {"nodes": [{"commit": {
            "checkSuites": {"nodes": [{"status": "QUEUED", "workflowRun": null},
                {"status": suite.split(' ').next(), "conclusion": suite.split(' ').nth(1),
                        "workflowRun": {"databaseId": 1, "workflow": {"databaseId": 5}}}]},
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

const CI: &str = "[ci]\ntests = [\"test\"]\n";

fn merged_tail_lane() -> (Lane, String) {
    let lane = tail_lane_on(CI);
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let before = lane.head();
    merge_main(&lane, "main.rs");
    lane.smoke();
    std::fs::remove_file(lane.wt.join("smoke.sh")).unwrap();
    (lane, before)
}

#[test]
fn a_clean_merge_of_the_base_is_ready_once_ci_passed_its_tests() {
    let (lane, before) = merged_tail_lane();
    let ran = || lane.events("payload_json->>'check' = 'tests'");
    let left = |out: Value| {
        assert_eq!(out["stopped"], Value::Null, "{out}");
        assert_eq!(step(&out, "tests")["left_to_ci"], json!(before), "{out}");
    };
    left(lane.verify());
    assert_eq!(ran(), 1);
    let refused = |says: &str| {
        let (code, err) = lane.handoff();
        let why = err["message"].as_str().unwrap_or_default();
        assert!(code == 1 && why.contains(says), "{says}: {err}");
        assert_eq!(ran(), 1, "{says}");
    };
    refused("open the PR first");
    let (code, out) = lane.run("lane", &["pr", "open", "--work", "1"]);
    assert_eq!(code, 0, "{out}");
    refused("gh gave no o/r#7");
    let green: &[(&str, &str)] = &[("test", "SUCCESS"), ("lint", "SUCCESS")];
    lane.github(&[("test", "")], "IN_PROGRESS", json!({}));
    refused("test not finished");
    lane.github(&[("test", "FAILURE")], RUNS, json!({}));
    refused("CI is red: test");
    let file = lane.dir.path().join("done.json");
    let done = json!({"summary": "s", "status": "done", "commit": lane.head()});
    std::fs::write(&file, done.to_string()).unwrap();
    let done = ["work", "handoff", "1", file.to_str().unwrap()];
    let (code, err) = lane.run("lane", &done);
    let why = err["message"].as_str().unwrap_or_default();
    assert!(code == 1 && why.contains("CI is red: test"), "{err}");
    lane.github(green, RUNS, json!({"headRefOid": before}));
    refused("GitHub has the PR at");
    lane.github(&[("test", "SKIPPED"), ("lint", "SUCCESS")], RUNS, json!({}));
    refused("its job test did not run and pass");
    let free = json!({"baseRef": {"branchProtectionRule": null, "rules": {"nodes": []}}});
    lane.github(&[("lint", "SUCCESS")], RUNS, free);
    refused("its job test did not run and pass");

    lane.github(green, RUNS, json!({}));
    let (code, out) = lane.handoff();
    assert_eq!((code, ran()), (0, 2), "{out}");
    let tests = newest(&lane, "tests");
    assert_eq!(
        (&tests["head_sha"], &tests["result"], &tests["ci"]),
        (
            &json!(lane.head()),
            &json!("pass"),
            &json!({"pr": "o/r#7", "jobs": ["test"]})
        )
    );
    assert_eq!(tests["machine"], Value::Null);
    left(lane.verify());
    assert_eq!(ran(), 2);
    lane.github(green, RUNS, json!({"state": "MERGED"}));
    let (code, out) = lane.run("lane", &done);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn a_pr_named_by_url_is_read_and_an_unknown_item_is_not_found() {
    let (lane, _) = merged_tail_lane();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    let file = lane.dir.path().join("handoff.json");
    let json = json!({"summary": "s", "status": "review", "ready": true, "commit": lane.head(),
        "pull_request": "https://github.com/o/r/pull/7", "brief": {"problem": "p", "solution": "s"}});
    std::fs::write(&file, json.to_string()).unwrap();
    let hand_off = |id| lane.run("lane", &["work", "handoff", id, file.to_str().unwrap()]);
    assert_eq!(hand_off("999").1["code"], "not_found");
    let (code, out) = hand_off("1");
    assert_eq!(code, 0, "{out}");
    assert_eq!(newest(&lane, "tests")["ci"]["pr"], "o/r#7");
}

#[test]
fn queue_run_hands_off_a_merge_of_the_base_on_green_ci() {
    let (lane, _) = merged_tail_lane();
    lane.words();
    assert_eq!(lane.hands_off()["hand_off"]["did"], "waits for CI");
    lane.github(&[("test", "")], "IN_PROGRESS", json!({}));
    assert_eq!(lane.queue_run(), "waits");
    lane.github(&[("test", "SKIPPED")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "woken");
    let told = lane.told();
    assert!(told[0].contains("its job test did not run"), "{told:?}");
    lane.hands_off();
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    std::fs::write(lane.dir.path().join("bin/once"), "").unwrap();
    let did = lane.queue_run();
    assert_eq!(
        did,
        "handed off",
        "GitHub answers one read: {:?}",
        lane.told()
    );
    assert_eq!(newest(&lane, "tests")["ci"]["pr"], "o/r#7");
}

#[test]
fn a_first_review_starts_no_tests_left_to_ci() {
    let lane = claimed_on(clean(), CI);
    lane.plan("1. do it\n");
    lane.commit();
    assert_eq!(
        lane.run("lane", &["check", "run", "tests", "--work", "1"])
            .0,
        0
    );
    let before = lane.head();
    merge_main(&lane, "main.rs");
    lane.smoke();
    let home = extra_tools(&lane);
    finds_after(&lane, "agy", "", &[]);
    let out = verify_agy(&lane, &home);
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(lane.sessions(), 1);
    assert_eq!(step(&out, "tests")["left_to_ci"], json!(before), "{out}");
    assert_eq!(lane.events("payload_json->>'check' = 'tests'"), 1);
}

#[test]
fn a_mac_runs_its_suite_on_a_merge_of_the_base_itself() {
    let suite = "[[tests.suites]]\nname = \"mac\"\nneeds = { system = \"macos\" }\n\
                 commands = [[\"true\"]]\n";
    for (system, here) in [("macos", true), ("linux", false)] {
        let lane = claimed_on(clean(), &format!("{CI}{suite}"));
        lane.plan("1. do it\n");
        lane.commit();
        let check = |check: &str| {
            let args = ["check", "run", check, "--work", "1"];
            let (code, out) = lane.run_env("lane", &args, &[("CHAPERONE_TEST_SYSTEM", system)]);
            assert_eq!(code, 0, "{out}");
            out["payload"].clone()
        };
        assert_eq!(check("tests")["result"], "pass");
        merge_main(&lane, "main.rs");
        assert_eq!(
            check("diff")["tests_left_to_ci"].is_null(),
            here,
            "{system}"
        );
    }
}

#[test]
fn any_other_merge_runs_the_tests_here() {
    let lane = claimed_on(clean(), "");
    lane.plan("1. do it\n");
    lane.commit();
    lane.smoke();
    assert_eq!(lane.verify()["stopped"], Value::Null);
    merge_main(&lane, "main.rs");
    lane.smoke();
    let out = lane.verify();
    assert_eq!(out["stopped"], Value::Null, "{out}");
    assert_eq!(step(&out, "tests")["passed"], true, "no [ci]: {out}");
    assert_eq!(lane.events("payload_json->>'check' = 'tests'"), 2);

    let check = |lane: &Lane, check: &str| {
        let (code, out) = lane.run("lane", &["check", "run", check, "--work", "1"]);
        assert_eq!(code, 0, "{out}");
        out["payload"].clone()
    };
    const WORKFLOW: &str = ".github/workflows/ci.yml";
    const NEXTEST: &str = ".config/nextest.toml";
    const NAMED: &str = "tools/ci/filter";
    let blank = claimed_on(clean(), &format!("{CI}config = [\" \"]\n"));
    blank.commit();
    let (code, err) = blank.run("lane", &["check", "run", "diff", "--work", "1"]);
    let why = err["message"].as_str().unwrap_or_default();
    assert!(
        code == 1 && why.contains("[ci] config has a blank"),
        "{err}"
    );
    for case in [
        "clean",
        "the base's workflow",
        "the lane's workflow",
        "the base's test config",
        "the lane's test config",
        "the base's named path",
        "the lane's named path",
        "no pass",
        "untested commit",
        "edited",
        "conflict",
        "octopus",
        "another branch",
    ] {
        let lane = claimed_on(clean(), &format!("{CI}config = [\"tools/ci/**\"]\n"));
        lane.plan("1. do it\n");
        git(&lane.wt, &["checkout", "-qb", "topic"], &[]);
        git(&lane.wt, &["add", "."], &[("topic.rs", b"TOPIC\n")]);
        git(&lane.wt, &["commit", "-qm", "topic"], &[]);
        git(&lane.wt, &["checkout", "-q", "feat"], &[]);
        let config = match case.split_once("'s ") {
            Some((_, "workflow")) => WORKFLOW,
            Some((_, "test config")) => NEXTEST,
            _ => NAMED,
        };
        if case.starts_with("the lane's") {
            git(&lane.wt, &["add", "."], &[(config, b"LANE\n")]);
        }
        lane.commit();
        if case != "no pass" {
            assert_eq!(check(&lane, "tests")["result"], "pass");
        }
        let before = lane.head();
        if case == "untested commit" {
            commit_lib(&lane, "a\nb\nc\n");
        }
        if case == "conflict" {
            git(&lane.wt, &["checkout", "-q", "main"], &[]);
            commit_lib(&lane, "a\nMAIN\n");
            let main = ["update-ref", "refs/remotes/origin/main", "HEAD"];
            git(&lane.wt, &main, &[]);
            git(&lane.wt, &["checkout", "-q", "feat"], &[]);
            let mut merge = Command::new("git");
            merge.arg("-C").arg(&lane.wt).args(["merge", "main"]);
            assert!(!merge.output().unwrap().status.success());
            commit_lib(&lane, "a\nMAIN\nb\n");
        } else if case.starts_with("the base's") {
            merge_main(&lane, config);
        } else {
            merge_main(&lane, "main.rs");
        }
        if case == "octopus" {
            git(&lane.wt, &["reset", "-q", "--hard", &before], &[]);
            let both = ["merge", "-q", "--no-edit", "main", "topic"];
            git(&lane.wt, &both, &[]);
        }
        if case == "another branch" {
            git(&lane.wt, &["merge", "-q", "--no-edit", "topic"], &[]);
        }
        if case == "edited" {
            let fix: &[(&str, &[u8])] = &[("lib.rs", b"a\nb\nfix\n")];
            git(&lane.wt, &["commit", "-qa", "--amend", "-m", "merge"], fix);
        }
        let left = match case {
            "clean" => json!({"from": before, "jobs": ["test"]}),
            _ if case.starts_with("the base's") => json!({"from": before, "jobs": ["test"]}),
            _ => Value::Null,
        };
        assert_eq!(check(&lane, "diff")["tests_left_to_ci"], left, "{case}");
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
            &["CI is red: test", "FAIL it_broke", "verify with `--ci-fix`"],
        ),
        (
            &[("test", "")],
            json!({"mergeable": "CONFLICTING"}),
            0,
            &[
                "conflicts with its base",
                "never a rebase",
                "verify again",
                "go on from here",
            ],
        ),
        (
            &[("test", "")],
            json!({"state": "CLOSED"}),
            0,
            &["was closed", "; ask the owner."],
        ),
        (
            &[("test", "")],
            json!({}),
            60,
            &[
                "not done after 60 minutes: test not finished",
                "verify again to wait once more",
            ],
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
fn a_pr_that_conflicts_waits_for_its_turn() {
    let two_lanes = || {
        let lane = tail_lane();
        lane.words();
        lane.hands_off();
        lane.github(&[], RUNS, json!({"mergeable": "CONFLICTING"}));
        let db = rusqlite::Connection::open(&lane.db).unwrap();
        db.execute("UPDATE lanes SET repo_slug = 'o/r'", [])
            .unwrap();
        let create = ["work", "create", "--title", "t", "--repo", "O/R"];
        assert_eq!(lane.run("other", &create).0, 0);
        let claim = ["work", "claim", "2", "--branch", "b", "--worktree", "/gone"];
        assert_eq!(lane.run("other", &claim).0, 0);
        (lane, db)
    };
    let ready = |lane: &Lane| {
        let ready = ["work", "ready", "2", "--yes"];
        assert_eq!(lane.run("owner", &ready).0, 0);
    };
    let (lane, _) = two_lanes();
    ready(&lane);
    lane.later(61);
    assert_eq!(lane.queue_run(), "waits");
    assert_eq!(lane.queue_run(), "waits");
    assert_eq!(lane.told(), [""; 0], "neither woken nor nudged");
    assert_eq!(lane.run("other", &["work", "cancel", "2"]).0, 0);
    assert_eq!(lane.queue_run(), "woken");

    let (lane, _) = two_lanes();
    lane.agent("");
    assert_eq!(lane.queue_run(), "waits", "nobody to tell");
    ready(&lane);
    lane.agent("idle");
    assert_eq!(lane.queue_run(), "woken", "its turn had come");

    let (lane, _) = two_lanes();
    lane.agent("");
    let red: &[(&str, &str)] = &[("test", "FAILURE")];
    lane.github(red, RUNS, json!({}));
    assert_eq!(lane.queue_run(), "waits", "nobody to tell");
    ready(&lane);
    lane.github(red, RUNS, json!({"mergeable": "CONFLICTING"}));
    lane.agent("idle");
    assert_eq!(lane.queue_run(), "woken");
    let told = lane.told().pop().unwrap();
    let red = told.contains("CI is red: test");
    assert!(red && !told.contains("conflicts"), "{told}");

    let (lane, _) = two_lanes();
    lane.agent("");
    lane.github(&[("test", "")], "IN_PROGRESS", json!({}));
    lane.later(61);
    assert_eq!(lane.queue_run(), "waits", "nobody to tell");
    ready(&lane);
    let green: &[(&str, &str)] = &[("test", "SUCCESS")];
    lane.github(green, RUNS, json!({"mergeable": "CONFLICTING"}));
    lane.agent("idle");
    assert_eq!(lane.queue_run(), "woken", "not handed off ready");
    let told = lane.told().pop().unwrap();
    assert!(told.contains("another lane merges first"), "{told}");

    let (lane, db) = two_lanes();
    ready(&lane);
    db.execute_batch(
        "INSERT INTO lanes (title, source, repo_slug, kind, pr_flow, status, head_event_id,
           created_at, updated_at, lane_key, lane_pos, branch)
         SELECT 't', source, repo_slug, kind, pr_flow, 'claimed', 0, created_at, updated_at,
           's', 1, 'below' FROM lanes WHERE id = 1;
         UPDATE lanes SET lane_key = 's', lane_pos = 2 WHERE id = 1",
    )
    .unwrap();
    assert_eq!(lane.queue_run(), "woken", "a stacked lane has no turn");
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
    lane.github(&[("lint", "SUCCESS")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "waits", "a required check is not there");
    let rule = json!({"parameters": {"requiredStatusChecks": [{"context": "verdict"}]}});
    let rule =
        json!({"branchProtectionRule": null, "rules": {"nodes": [{"parameters": {}}, rule]}});
    lane.github(green, RUNS, json!({"baseRef": rule}));
    assert_eq!(
        lane.queue_run(),
        "waits",
        "one a ruleset requires is not there"
    );
    let free = json!({"baseRef": {"branchProtectionRule": null, "rules": {"nodes": []}}});
    lane.github(green, RUNS, free.clone());
    lane.later(9);
    assert_eq!(
        lane.queue_run(),
        "waits",
        "none is required, so more may come"
    );
    lane.github(&[], RUNS, free);
    assert_eq!(lane.queue_run(), "waits", "no check yet");
    assert_eq!(lane.events("kind = 'phase.entered'"), 0);
    assert_eq!(lane.told(), [""; 0]);
    lane.later(1);
    assert_eq!(lane.queue_run(), "handed off");
    let next = lane.last_handoff()["next_action"].take();
    assert!(next.as_str().unwrap().contains("has no checks"), "{next}");
}

#[test]
fn a_cancelled_run_is_red_unless_a_newer_one_replaced_it() {
    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    let run = |id: i64, how: &str| {
        json!({"status": "COMPLETED", "conclusion": how,
            "workflowRun": {"databaseId": id, "workflow": {"databaseId": 5}}})
    };
    let job = |run: i64, name: &str, how: &str| {
        json!({"name": name, "status": "COMPLETED", "conclusion": how, "databaseId": 42,
            "checkSuite": {"workflowRun": {"databaseId": run, "workflow": {"databaseId": 5}}}})
    };
    let jobs = |jobs: Value| {
        let file = lane.dir.path().join("bin/pr.json");
        let mut answer: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        answer["data"]["p0"]["pullRequest"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"]
            ["contexts"] = json!({"totalCount": jobs.as_array().unwrap().len(), "nodes": jobs});
        std::fs::write(file, answer.to_string()).unwrap();
    };
    let suites = |runs: Value| {
        lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
        let file = lane.dir.path().join("bin/pr.json");
        let mut answer: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        answer["data"]["p0"]["pullRequest"]["commits"]["nodes"][0]["commit"]["checkSuites"]["nodes"] =
            runs;
        std::fs::write(file, answer.to_string()).unwrap();
    };
    suites(json!([run(2, "CANCELLED"), run(1, "SUCCESS")]));
    assert_eq!(lane.queue_run(), "woken");
    assert!(
        lane.told()[0].contains("ended as CANCELLED"),
        "{:?}",
        lane.told()
    );
    lane.hands_off();
    suites(json!([run(1, "CANCELLED"), run(2, "SUCCESS")]));
    jobs(json!([
        job(1, "test", "SUCCESS"),
        job(1, "lint", "CANCELLED")
    ]));
    assert_eq!(
        lane.queue_run(),
        "waits",
        "the newer run has not listed `test`"
    );
    jobs(json!([
        job(1, "test", "CANCELLED"),
        job(1, "lint", "FAILURE"),
        job(2, "test", "SUCCESS")
    ]));
    assert_eq!(lane.queue_run(), "handed off");
    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    lane.github(
        &[("test", "SUCCESS"), ("lint", "CANCELLED")],
        RUNS,
        json!({}),
    );
    assert_eq!(lane.queue_run(), "woken", "no newer run");
}

#[test]
fn what_the_owner_says_during_a_wait_or_an_edit_stops_the_hand_off() {
    let green = |lane: &Lane| lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    let record = |lane: &Lane, who: &str, args: &str| {
        let args = format!("attention record --work 1 --note n {args}");
        let (code, out) = lane.run(who, &args.split_whitespace().collect::<Vec<_>>());
        assert_eq!(code, 0, "{out}");
        out["event_id"].to_string()
    };
    for by in ["owner", "orchestrator"] {
        let lane = tail_lane();
        lane.words();
        lane.hands_off();
        green(&lane);
        record(&lane, "lane", &format!("--type prompted --by {by}"));
        assert_eq!(lane.queue_run(), "", "{by}");
        assert_eq!(lane.events("kind = 'phase.entered'"), 0);
    }

    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    green(&lane);
    std::fs::write(lane.wt.join("lib.rs"), "half done\n").unwrap();
    assert_eq!(lane.queue_run(), "waits", "uncommitted");
    git(&lane.wt, &["checkout", "-q", "lib.rs"], &[]);
    let ask = "--type asked --by orchestrator --reason question.scope";
    let asked = record(&lane, "lane", ask);
    assert_eq!(lane.queue_run(), "waits", "an open question");
    let answer = format!("--type answered --by orchestrator --answers {asked}");
    record(&lane, "lane", &answer);
    assert_eq!(lane.queue_run(), "", "its answer");
    assert_eq!(lane.events("kind = 'phase.entered'"), 0);

    record(&lane, "lane", &format!("{ask} --idempotency-key again"));
    let out = lane.hands_off();
    let why = out["stopped"]["why"].as_str().unwrap();
    assert!(why.contains("is open: verify again"), "{out}");
    assert_eq!(lane.told(), [""; 0]);
}

#[test]
fn a_red_lane_nobody_can_be_told_of_is_in_the_inbox() {
    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    lane.agent("");
    let red = || -> Vec<Value> {
        let mut inbox = Command::new(BIN);
        let bin = lane.dir.path().join("bin");
        inbox.env("PATH", format!("{}:{}", bin.display(), common::path()));
        inbox.env("CHAPERONE_SLOT_DIR", lane.dir.path().join("slots"));
        let out = inbox
            .arg("--db")
            .arg(&lane.db)
            .args(["inbox", "--json"])
            .output();
        let out: Value = serde_json::from_slice(&out.unwrap().stdout).unwrap();
        let rows = out["data"]["items"]
            .as_array()
            .unwrap_or_else(|| panic!("{out}"));
        rows.iter()
            .filter(|r| r["state"] == "red CI")
            .cloned()
            .collect()
    };
    lane.github(&[("test", "")], "IN_PROGRESS", json!({}));
    lane.queue_run();
    assert_eq!(red(), [Value::Null; 0]);
    lane.github(&[("test", "FAILURE")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "waits");
    let events = lane.events("1");
    assert_eq!(lane.queue_run(), "waits");
    assert_eq!(lane.events("1"), events, "said once");
    let rows = red();
    assert_eq!(rows.len(), 1);
    let why = rows[0]["why"].as_str().unwrap();
    assert!(why.contains("CI is red: test; no agent lane runs"), "{why}");
    lane.agent("idle");
    assert_eq!(lane.queue_run(), "woken");
    assert_eq!(red(), [Value::Null; 0]);
}

#[test]
fn a_failed_pr_open_keeps_the_smoke_script_for_the_same_command_again() {
    let lane = unsmoked_tail_lane();
    lane.words();
    std::fs::write(lane.wt.join("s.sh"), "echo it ran\n").unwrap();
    let origin = lane.dir.path().join("origin.git");
    let away = lane.dir.path().join("away.git");
    std::fs::rename(&origin, &away).unwrap();
    let args = ["verify", "--work", "1", "--smoke", "s.sh", "--hand-off"];
    let out = lane.run("lane", &args).1;
    assert_eq!(out["stopped"]["check"], "pr open", "{out}");
    let text = std::fs::read_to_string(lane.wt.join("s.sh")).unwrap();
    assert_eq!(text, "echo it ran\n");
    std::fs::rename(&away, &origin).unwrap();
    let out = lane.run("lane", &args).1;
    assert_eq!(out["hand_off"]["did"], "waits for CI", "{out}");
    assert!(!lane.wt.join("s.sh").exists());
}

#[test]
fn a_wait_ends_when_a_gate_refuses_or_the_lane_moves_on() {
    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    // A later smoke that claims nothing: its gate no longer passes.
    std::fs::write(lane.wt.join("bad.sh"), "exit 1\n").unwrap();
    let head = lane.head();
    let smoke = "check record --work 1 --check smoke --outcome ran --run bad.sh --head";
    let smoke: Vec<_> = smoke.split(' ').chain([&*head]).collect();
    lane.run("lane", &smoke);
    std::fs::remove_file(lane.wt.join("bad.sh")).unwrap();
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
fn a_ready_handoff_gives_the_pr_the_steps_of_its_card() {
    for (step, mine, patch) in [
        ("first", true, false),
        ("second", true, true),
        ("second", false, false),
    ] {
        let lane = tail_lane();
        let words = |step: &str| {
            let file = lane.dir.path().join("words.json");
            let words = json!({"summary": "s", "brief": {"goal": "g", "merge_case": "m",
                "problem": "p", "solution": "s", "check_by_hand": [step]}});
            std::fs::write(&file, words.to_string()).unwrap();
            let args = ["work", "words", "1", file.to_str().unwrap()];
            assert_eq!(lane.run("lane", &args).0, 0);
        };
        words("first");
        lane.hands_off();
        let bin = lane.dir.path().join("bin");
        if !mine {
            std::fs::write(bin.join("body"), "a person wrote this").unwrap();
        }
        words(step);
        lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
        assert_eq!(lane.queue_run(), "handed off");
        let asked = std::fs::read_to_string(bin.join("gh.log")).unwrap();
        assert_eq!(asked.contains("PATCH"), patch, "{step} {mine}: {asked}");
        let new = "- before the merge, no deadline: second\n";
        assert_eq!(asked.contains(new), patch, "{step} {mine}: {asked}");
    }

    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    std::fs::remove_file(lane.dir.path().join("bin/body")).unwrap();
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    let ran = lane.run("lane", &["queue", "run"]).1.to_string();
    assert!(ran.contains("the steps in its PR may be older"), "{ran}");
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

    lane.hands_off();
    std::fs::write(
        lane.dir.path().join("bin/refuse"),
        lane.says("lane", PROMPTED),
    )
    .unwrap();
    assert_eq!(lane.queue_run(), "failed");
    assert_eq!(lane.queue_run(), "", "told while the prompt failed");
    assert_eq!(lane.told().len(), 1);
}

const PROMPTED: &str = "attention record --work 1 --type prompted --by owner --note n";

impl Lane {
    /// A shell line that runs `args` on this ledger.
    fn says(&self, who: &str, args: &str) -> String {
        let db = self.db.display();
        format!("'{BIN}' --db {db} {args} --agent {who} --session {who}\n")
    }
}

const ASKED_ID: &str = r#"id=$(sed -n 's/.*"event_id": *\([0-9]*\).*/\1/p' id)"#;

#[test]
fn what_the_lane_is_told_while_verify_runs_stops_the_hand_off() {
    let ask = "attention record --work 1 --type asked --by orchestrator --reason question.scope \
               --note q > id";
    for (kind, said) in [
        ("prompted", ""),
        ("sent_back", "--round 1"),
        ("answered", "--answers $id"),
    ] {
        let lane = unsmoked_tail_lane();
        lane.words();
        let said = format!("attention record --work 1 --type {kind} --by owner --note n {said}");
        let script = [
            format!("set -e; cd {}\n", lane.dir.path().display()),
            lane.says("lane", ask),
            format!("{ASKED_ID}\n"),
            lane.says("lane", &said),
        ];
        let script = if kind == "answered" {
            script.concat()
        } else {
            script[3].clone()
        };
        std::fs::write(lane.wt.join("s.sh"), script).unwrap();
        let args = ["verify", "--work", "1", "--smoke", "s.sh", "--hand-off"];
        let out = lane.run("lane", &args).1;
        assert_eq!(out["stopped"]["check"], "pr open", "{kind}: {out}");
        let why = out["stopped"]["why"].as_str().unwrap();
        assert!(why.contains("while verify ran"), "{kind}: {out}");
        assert!(!lane.dir.path().join("bin/gh.log").exists(), "{kind}");
        std::fs::remove_file(lane.wt.join("s.sh")).unwrap();
        assert_eq!(lane.hands_off()["hand_off"]["did"], "waits for CI");
    }

    let lane = tail_lane();
    lane.words();
    std::fs::write(
        lane.dir.path().join("bin/during"),
        lane.says("lane", PROMPTED),
    )
    .unwrap();
    lane.hands_off();
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "", "told while the PR opened");

    let lane = tail_lane();
    lane.words();
    lane.hands_off();
    let told =
        "INSERT INTO events (lane_id, kind, payload_json, at) VALUES (1, 'attention.recorded',
         '{\"type\": \"told\", \"by\": \"orchestrator\"}', '2099-01-01T00:00:00.000Z')";
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    db.execute(told, []).unwrap();
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    assert_eq!(
        lane.queue_run(),
        "",
        "told by the orchestrator while it waits"
    );
    assert_eq!(lane.events("kind = 'phase.entered'"), 0);
}

#[test]
fn only_the_lanes_own_handoff_lifts_an_overrule() {
    // As `overrule` tells a lane.
    let ask = "attention record --work 1 --type asked --by orchestrator --note instead \
               --reason question.done_ambiguous --idempotency-key overruled:9 > id";
    for when in [
        "before verify",
        "during verify",
        "the wait",
        "the wait, unsent",
    ] {
        let lane = unsmoked_tail_lane();
        lane.words();
        let cd = format!("set -e; cd {}\n", lane.dir.path().display());
        let asks = lane.says("owner", ask);
        let answers = format!("{ASKED_ID}\n{}", lane.says("owner", "answer $id Keep-it."));
        let db = lane.db.display();
        let reads = format!(
            "{ASKED_ID}\necho '{{\"prompt\":\"Chaperone (answer '$id'), from the owner: no\"}}' \
             | DAISY_AGENT=lane DAISY_SESSION=lane CHAPERONE_WORK=1 '{BIN}' --db {db} hook prompt\n"
        );
        let (before, during, after) = match when {
            "before verify" => ([&*asks, &answers].concat(), reads.clone(), String::new()),
            "during verify" => (
                String::new(),
                [&*asks, &answers, &reads].concat(),
                String::new(),
            ),
            "the wait" => (
                String::new(),
                String::new(),
                [&*asks, &answers, &reads].concat(),
            ),
            _ => (String::new(), String::new(), asks),
        };
        let sh = |script: &str| {
            let bin = lane.dir.path().join("bin");
            let path = format!("{}:{}", bin.display(), common::path());
            let mut sh = Command::new("sh");
            let out = sh.args(["-c", &(cd.clone() + script)]).env("PATH", path);
            let out = out.output().unwrap();
            assert!(out.status.success(), "{when}: {out:?}");
        };
        sh(&before);
        std::fs::write(lane.wt.join("s.sh"), cd.clone() + &during).unwrap();
        let args = ["verify", "--work", "1", "--smoke", "s.sh", "--hand-off"];
        let out = lane.run("lane", &args).1;
        let _ = std::fs::remove_file(lane.wt.join("s.sh"));
        let held = |out: &Value| {
            let why = out["stopped"]["why"].as_str().unwrap_or_default();
            assert!(why.contains("hand off yourself"), "{when}: {out}");
        };
        match when.starts_with("the wait") {
            true => assert_eq!(out["hand_off"]["did"], "waits for CI", "{when}: {out}"),
            false => held(&out),
        }
        sh(&after);
        lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
        let told = when == "the wait, unsent";
        assert_eq!(lane.queue_run(), if told { "woken" } else { "" }, "{when}");
        assert_eq!(
            lane.told().iter().any(|t| t.contains("hand off yourself")),
            told
        );
        if told {
            sh(&[answers, reads].concat());
        }
        held(&lane.hands_off());
        assert_eq!(lane.events("kind = 'phase.entered'"), 0, "{when}");
        let ledger = chaperone_core::ledger::Ledger::open(&lane.db).unwrap();
        let holds = || {
            ledger
                .overrule_holds(1, Some("o/r#7"), &lane.head())
                .unwrap()
        };
        assert!(holds(), "{when}");

        let file = lane.dir.path().join("ready.json");
        let ready = json!({"status": "review", "ready": true, "commit": lane.head(),
            "pull_request": "o/r#7"});
        std::fs::write(&file, ready.to_string()).unwrap();
        let (code, out) = lane.run("lane", &["work", "handoff", "1", file.to_str().unwrap()]);
        assert_eq!(code, 0, "{when}: {out}");
        assert_eq!(lane.events("kind = 'phase.entered'"), 1, "{when}");
        assert!(!holds(), "{when}");
    }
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

const FLAKES: &str = "[flakes]\njobs = [\"lint\"]\ntests = [\"a::slow\", \"b::net\"]\n\
                      failed = \"FAIL [*] {name}\"\n";
const RAN_RED: &str = "COMPLETED FAILURE";

impl Lane {
    fn waits_on(rules: &str) -> Lane {
        let lane = tail_lane_on(rules);
        lane.words();
        lane.smoke();
        std::fs::remove_file(lane.wt.join("smoke.sh")).unwrap();
        assert_eq!(lane.hands_off()["hand_off"]["did"], "waits for CI");
        lane
    }

    fn log(&self, lines: &[&str]) {
        let line = |l: &&str| format!("test\tRun\t2026-01-01T00:00:00.0Z {l}\n");
        let log: String = lines.iter().map(line).collect();
        std::fs::write(self.dir.path().join("bin/log"), log).unwrap();
    }

    fn gh_calls(&self, of: &str) -> usize {
        let asked = std::fs::read_to_string(self.dir.path().join("bin/gh.log")).unwrap();
        asked.lines().filter(|l| l.starts_with(of)).count()
    }
}

#[test]
fn a_known_flake_is_rerun_once_before_its_lane_is_woken() {
    let lane = Lane::waits_on(FLAKES);
    let red: &[(&str, &str)] = &[("test", "SUCCESS"), ("lint", "FAILURE")];
    lane.github(red, "IN_PROGRESS", json!({}));
    assert_eq!(lane.queue_run(), "waits", "GitHub reruns no unfinished run");
    assert_eq!(lane.gh_calls("run rerun"), 0);
    lane.later(50);
    lane.github(red, RAN_RED, json!({}));
    assert_eq!(lane.queue_run(), "reran");
    assert_eq!(lane.gh_calls("run rerun 1 --failed --repo o/r"), 1);
    assert_eq!(lane.told(), [""; 0]);

    lane.later(50);
    lane.github(&[("lint", "")], "IN_PROGRESS", json!({}));
    assert_eq!(
        lane.queue_run(),
        "waits",
        "the rerun has its own 60 minutes"
    );
    let events = lane.events("1");
    lane.github(red, RAN_RED, json!({}));
    assert_eq!(lane.queue_run(), "woken");
    assert_ne!(lane.events("1"), events);
    let told = lane.told();
    assert!(
        told[0].contains("CI is red: lint; known flakes were rerun once on it: lint"),
        "{told:?}"
    );
    assert!(told[0].contains("one that failed again"), "{told:?}");
    assert_eq!(lane.hands_off()["hand_off"]["did"], "waits for CI");
    assert_eq!(
        lane.queue_run(),
        "woken",
        "once per head, also in a new wait"
    );
    assert_eq!(lane.gh_calls("run rerun"), 1);

    let lane = Lane::waits_on(FLAKES);
    lane.github(red, RAN_RED, json!({}));
    assert_eq!(lane.queue_run(), "reran");
    lane.github(&[("test", "SUCCESS"), ("lint", "SUCCESS")], RUNS, json!({}));
    let nopatch = lane.dir.path().join("bin/nopatch");
    std::fs::write(&nopatch, "").unwrap();
    assert_eq!(lane.queue_run(), "waits", "the PR does not name the rerun");
    std::fs::remove_file(nopatch).unwrap();
    assert_eq!(lane.queue_run(), "handed off");
    let said = "- Known flakes that failed in CI on ";
    assert_eq!(lane.gh_calls(said), 2, "tried, then written");
    assert_eq!(lane.told(), [""; 0]);
}

#[test]
fn only_known_flakes_are_rerun() {
    let flaky = "FAIL [ 0.1s] a::slow";
    let test: &[(&str, &str)] = &[("test", "FAILURE")];
    type Case<'a> = (
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a [&'a str],
        &'a str,
        &'a str,
    );
    let cases: [Case; 7] = [
        (
            FLAKES,
            test,
            &["PASS [ 0.1s] c", flaky, "FAIL [ 2s] b::net", flaky],
            "reran",
            "",
        ),
        (
            FLAKES,
            test,
            &[flaky, "FAIL [ 0.1s] a::real"],
            "woken",
            "CI is red: test. ",
        ),
        (
            FLAKES,
            test,
            &["error: could not compile"],
            "woken",
            "CI is red: test. ",
        ),
        (
            FLAKES,
            &[("lint", "FAILURE"), ("doc", "FAILURE")],
            &["error"],
            "woken",
            "lint, doc. ",
        ),
        ("", test, &[flaky], "woken", "CI is red: test. "),
        (
            "[flakes]\njob = []\n",
            test,
            &[flaky],
            "woken",
            "[flakes] unknown field `job`",
        ),
        (
            FLAKES,
            &[("test", "FAILURE"), ("lint", "FAILURE")],
            &[flaky],
            "reran",
            "",
        ),
    ];
    for (rules, checks, log, did, says) in cases {
        let lane = Lane::waits_on(rules);
        lane.log(log);
        lane.github(checks, RAN_RED, json!({}));
        assert_eq!(lane.queue_run(), did, "{rules} {checks:?} {log:?}");
        assert_eq!(lane.gh_calls("run rerun"), usize::from(did == "reran"));
        let told = lane.told().concat();
        assert!(told.contains(says), "{says}: {told}");
    }
}

#[test]
fn a_flake_that_cannot_be_read_or_rerun_wakes_the_lane_with_why() {
    let lane = Lane::waits_on(FLAKES);
    let bin = lane.dir.path().join("bin");
    std::fs::create_dir(bin.join("log")).unwrap();
    lane.github(&[("test", "FAILURE")], "IN_PROGRESS", json!({}));
    assert_eq!(
        lane.queue_run(),
        "waits",
        "its log may come with the run's end"
    );
    lane.github(&[("test", "FAILURE")], RAN_RED, json!({}));
    assert_eq!(lane.queue_run(), "woken");
    let told = lane.told().concat();
    assert!(told.contains("the log of test was not read"), "{told}");
    assert_eq!(lane.gh_calls("run rerun"), 0);

    let lane = Lane::waits_on(FLAKES);
    lane.github(&[("lint", "FAILURE")], "IN_PROGRESS", json!({}));
    lane.later(60);
    assert_eq!(lane.queue_run(), "woken");
    let told = lane.told().concat();
    assert!(told.contains("a workflow run is not finished"), "{told}");

    let lane = Lane::waits_on(FLAKES);
    std::fs::write(lane.dir.path().join("bin/norerun"), "").unwrap();
    lane.github(&[("lint", "FAILURE")], RAN_RED, json!({}));
    assert_eq!(lane.queue_run(), "woken");
    let told = lane.told().concat();
    assert!(
        told.contains("not rerun: gh run rerun: no rights"),
        "{told}"
    );
    assert!(
        told.contains("; a known flake not rerun on this commit gets one `gh run rerun"),
        "{told}"
    );
    assert_eq!(lane.queue_run(), "");
    assert_eq!(lane.gh_calls("run rerun"), 1);
}

#[test]
fn a_green_verify_names_the_outside_review_where_the_repo_has_one() {
    for (profile, daisy, named) in [
        ("[review]\ndaisy = true\n", BIN, true),
        ("[review]\ndaisy = true\n", "/nonexistent/daisy-cli", false),
        ("[review]\ndaisy = false\n", BIN, false),
    ] {
        let lane = tail_lane_on(profile);
        lane.words();
        lane.smoke();
        std::fs::remove_file(lane.wt.join("smoke.sh")).unwrap();
        let args = ["verify", "--work", "1", "--hand-off"];
        let (_, out) = lane.run_env("lane", &args, &[("CHAPERONE_DAISY_CLI", daisy)]);
        let handed = &out["hand_off"];
        assert_eq!(handed["did"], "waits for CI", "{out}");
        let said = handed["outside_review"].as_str().unwrap_or_default();
        assert_eq!(said.contains("reviews wait --pr o/r#7"), named, "{out}");
    }
}

#[test]
fn a_pr_opened_by_hand_without_a_timer_names_the_outside_review_too() {
    let lane = tail_lane_on("[review]\ndaisy = true\n");
    lane.words();
    lane.smoke();
    std::fs::remove_file(lane.wt.join("smoke.sh")).unwrap();
    std::fs::write(lane.dir.path().join("bin/timer"), "inactive\n").unwrap();
    let (code, err) = lane.run("lane", &["verify", "--work", "1", "--hand-off"]);
    assert_eq!(code, 1, "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("chaperone pr open"),
        "{err}"
    );
    assert_eq!(lane.verify()["stopped"], Value::Null);
    let open = ["pr", "open", "--work", "1"];
    let (code, out) = lane.run_env("lane", &open, &[("CHAPERONE_DAISY_CLI", BIN)]);
    assert_eq!(code, 0, "{out}");
    let said = out["outside_review"].as_str().unwrap_or_default();
    assert!(said.contains("reviews wait --pr o/r#7"), "{out}");
}

#[test]
fn the_end_of_a_green_verify_starts_no_turn_while_ci_is_waited_for() {
    let lane = tail_lane_on("[review]\ndaisy = true\n");
    lane.words();
    let out = lane.dir.path().join("task.output");
    let ends_with = |daisy: &std::path::Path| {
        let file = out.display();
        let prompt = format!("<task-notification>\n<output-file>{file}</output-file>");
        let mut hook = Command::new(BIN);
        hook.arg("--db").arg(&lane.db).args(["hook", "prompt"]);
        hook.env("DAISY_AGENT", "lane").env("DAISY_SESSION", "lane");
        hook.env("CHAPERONE_DAISY_CLI", daisy);
        hook.env("CHAPERONE_WORK", "1")
            .stdin(std::process::Stdio::piped());
        let mut hook = hook.stdout(std::process::Stdio::piped()).spawn().unwrap();
        let input = json!({"prompt": prompt}).to_string();
        std::io::Write::write_all(&mut hook.stdin.take().unwrap(), input.as_bytes()).unwrap();
        String::from_utf8(hook.wait_with_output().unwrap().stdout).unwrap()
    };
    let ends = || ends_with(Path::new("/nonexistent/daisy-cli"));
    let verify = || {
        let data = lane.hands_off();
        let text = serde_json::to_string_pretty(&json!({"data": data, "ok": true})).unwrap();
        std::fs::write(
            &out,
            format!("chaperone: waits for a heavy slot\n{text}\n\n[exited with code 0]\n"),
        )
        .unwrap();
        data
    };
    assert!(!verify()["stopped"].is_null(), "no smoke yet");
    assert_eq!(ends(), "");
    lane.smoke();
    std::fs::remove_file(lane.wt.join("smoke.sh")).unwrap();
    assert_eq!(verify()["hand_off"]["did"], "waits for CI");
    assert!(ends().contains(r#""decision":"block""#), "{}", ends());
    assert_eq!(
        ends_with(Path::new(BIN)),
        "",
        "it starts the outside review"
    );
    std::fs::write(&out, "another task\n").unwrap();
    assert_eq!(ends(), "");
    verify();
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "handed off");
    assert_eq!(ends(), "", "it waits no more");
}

const LOST: &str = "COMPLETED FAILURE";

impl Lane {
    /// `test` passed and `mac` was cancelled after `steps` steps.
    fn cancelled(&self, steps: i64, others: &[(&str, &str)], suite: &str, change: Value) {
        self.github(&[others, &[("mac", "CANCELLED")]].concat(), suite, change);
        self.edit_check("mac", |mac| mac["steps"] = json!({"totalCount": steps}));
    }

    fn edit_check(&self, name: &str, edit: impl Fn(&mut Value)) {
        let file = self.dir.path().join("bin/pr.json");
        let mut answer: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let commit = &mut answer["data"]["p0"]["pullRequest"]["commits"]["nodes"][0]["commit"];
        let nodes = commit["statusCheckRollup"]["contexts"]["nodes"].as_array_mut();
        let mut nodes = nodes.unwrap().iter_mut();
        edit(nodes.find(|c| c["name"] == name).unwrap());
        std::fs::write(file, answer.to_string()).unwrap();
    }
}

#[test]
fn a_job_that_never_got_a_machine_is_rerun_until_it_gets_one() {
    let lane = Lane::waits_on("");
    let green: &[(&str, &str)] = &[("test", "SUCCESS")];
    lane.cancelled(0, green, "IN_PROGRESS", json!({}));
    assert_eq!(lane.queue_run(), "waits", "GitHub reruns no unfinished run");
    lane.cancelled(0, green, LOST, json!({"headRefOid": "0123456789"}));
    assert_eq!(lane.queue_run(), "waits", "another head's job");
    assert_eq!(lane.gh_calls("run rerun"), 0);

    lane.cancelled(0, green, LOST, json!({}));
    for sent in 1..=5 {
        lane.later(50);
        assert_eq!(lane.queue_run(), "reran", "{sent}");
        assert_eq!(
            lane.row()["step"],
            "waiting for CI",
            "its 60 minutes start again"
        );
    }
    assert_eq!(lane.gh_calls("run rerun 1 --failed --repo o/r"), 5);
    lane.later(44);
    let ci = lane.run("owner", &["queue", "run"]).1["ci"][0].take();
    assert_eq!(ci["did"], "waits");
    let why = "mac never got a machine; GitHub has none after 5 reruns, the next in 1 minutes";
    assert_eq!(ci["why"], why);
    lane.later(1);
    assert_eq!(lane.queue_run(), "reran");
    assert_eq!(lane.told(), [""; 0]);

    lane.github(&[("test", "SUCCESS"), ("mac", "SUCCESS")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "handed off");
}

#[test]
fn only_a_job_that_never_got_a_machine_is_no_red() {
    let green: &[(&str, &str)] = &[("test", "SUCCESS")];
    let red: &[(&str, &str)] = &[("test", "FAILURE")];
    for (steps, others, workflow, says) in [
        (8, green, true, "CI is red: mac. "),
        (0, green, false, "CI is red: mac. "),
        (0, red, true, "CI is red: test. "),
    ] {
        let lane = Lane::waits_on("");
        lane.cancelled(steps, others, LOST, json!({}));
        if !workflow {
            lane.edit_check("mac", |mac| mac["checkSuite"]["workflowRun"] = Value::Null);
        }
        assert_eq!(lane.queue_run(), "woken", "{says}");
        assert_eq!(lane.gh_calls("run rerun"), 0);
        let told = lane.told().concat();
        assert!(told.contains(says), "{says}: {told}");
    }
}

#[test]
fn a_rerun_github_refuses_is_not_counted_and_is_said_after_60_minutes() {
    let lane = Lane::waits_on("");
    std::fs::write(lane.dir.path().join("bin/norerun"), "").unwrap();
    lane.cancelled(0, &[("test", "SUCCESS")], LOST, json!({}));
    let events = lane.events("1");
    lane.later(59);
    assert_eq!(lane.queue_run(), "waits");
    assert_eq!(lane.events("1"), events);
    lane.later(1);
    assert_eq!(lane.queue_run(), "woken");
    let told = lane.told().concat();
    let why =
        "not done after 60 minutes: mac never got a machine; not rerun: gh run rerun: no rights";
    assert!(told.contains(why), "{told}");
}

#[test]
fn a_ready_lanes_job_that_never_got_a_machine_is_rerun_too() {
    let lane = Lane::waits_on("");
    let green: &[(&str, &str)] = &[("test", "SUCCESS")];
    lane.github(green, RUNS, json!({}));
    assert_eq!(lane.queue_run(), "handed off");
    let handoffs = lane.events("kind = 'lane.handed_off'");
    assert_eq!(lane.queue_run(), "", "nothing was lost");
    lane.cancelled(8, green, LOST, json!({}));
    assert_eq!(lane.queue_run(), "", "it ran");
    lane.cancelled(0, green, LOST, json!({}));
    let updated = || lane.run("lane", &["work", "get", "1"]).1["updated_at"].take();
    let at = updated();
    assert_eq!(lane.queue_run(), "reran");
    assert_eq!(lane.gh_calls("run rerun 1 --failed --repo o/r"), 1);
    assert_eq!(updated(), at, "what was decided about it stands");
    std::fs::remove_file(lane.dir.path().join("bin/pr.json")).unwrap();
    assert_eq!(lane.queue_run(), "", "GitHub gave no answer");
    assert_eq!(lane.row()["step"], "ready");
    assert_eq!(lane.events("kind = 'lane.handed_off'"), handoffs);
    assert_eq!(lane.told(), [""; 0]);
}

#[test]
fn a_lost_job_of_a_lane_handed_off_by_hand_is_rerun() {
    let lane = Lane::waits_on("");
    let file = lane.dir.path().join("ready.json");
    let ready = json!({"status": "review", "ready": true, "commit": &lane.head()[..7],
        "pull_request": "o/r#7"});
    std::fs::write(&file, ready.to_string()).unwrap();
    let (code, out) = lane.run("lane", &["work", "handoff", "1", file.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    lane.cancelled(0, &[("test", "SUCCESS")], LOST, json!({}));
    assert_eq!(lane.queue_run(), "reran");
}

#[test]
fn a_lane_the_owner_marked_ready_still_waits_for_its_ci() {
    let lane = Lane::waits_on("");
    let (code, out) = lane.run("owner", &["work", "ready", "1", "--yes"]);
    assert_eq!(code, 0, "{out}");
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "handed off");
}

const HIGH_RISK: &str = "# Review of a high-risk change";
const RECHECK: &str = "# Recheck the fix";

fn high_runs(findings: Value) -> Value {
    let mut runs = seconded(clean(), json!([]));
    let answer = says(HIGH_RISK, json!({"findings": findings}));
    runs.as_array_mut().unwrap().insert(0, answer);
    runs
}

/// Lane 1 handed off ready with its PR, by the `queue run` that also looks for a high-risk one.
fn handed_off(rules: &str, runs: &Value) -> Lane {
    let lane = tail_lane_on(rules);
    script(&lane, runs);
    lane.words();
    lane.next_head();
    lane
}

impl Lane {
    fn next_head(&self) {
        self.smoke();
        std::fs::remove_file(self.wt.join("smoke.sh")).unwrap();
        let out = self.hands_off();
        assert_eq!(out["stopped"], Value::Null, "{out}");
        self.github(&[("test", "SUCCESS")], RUNS, json!({}));
    }

    fn starts(&self) -> usize {
        let (code, out) = self.run("owner", &["queue", "run"]);
        assert_eq!(code, 0, "{out}");
        out["high_risk"].as_array().unwrap().len()
    }

    fn high_risk_ends(&self, n: usize) {
        let ended = || self.events("payload_json->>'check' = 'high_risk_review'") as usize;
        for _ in 0..400 {
            if ended() == n && lock_lane(&self.db, 1).unwrap().is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("{} of {n} ended", ended());
    }

    fn updated(&self, id: &str) -> String {
        let db = rusqlite::Connection::open(&self.db).unwrap();
        let sql = "SELECT updated_at FROM lanes WHERE id = ?1";
        db.query_row(sql, [id], |r| r.get(0)).unwrap()
    }

    fn is_ready(&self) -> bool {
        self.row()["step"] == "ready"
    }

    fn high(&self, title: &str) -> Value {
        let mut found = self.findings().into_iter();
        let ours = |f: &Value| f["title"] == title && f["check"] == "high_risk_review";
        found.find(ours).unwrap()
    }
}

#[test]
fn a_ready_high_risk_lane_is_reviewed_once_by_itself_and_no_other_is() {
    let lane = handed_off("", &high_runs(json!([])));
    assert_eq!((lane.starts(), lane.is_ready()), (0, true), "medium");

    let lane = handed_off(HIGH, &high_runs(json!([])));
    let page = |says: &str| {
        let page = merge_page(&lane);
        assert!(page.contains(says), "{page}");
    };
    assert_eq!(lane.starts(), 1);
    let (code, said) = lane.run("lane", &["check", "run", "high-risk-review", "--work", "1"]);
    let busy = said.to_string().contains("in progress");
    assert!(busy || said["did"] == "nothing", "{code}: {said}");
    lane.high_risk_ends(1);
    assert_eq!(lane.starts(), 0);
    let asked = lane.prompts(HIGH_RISK);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("\n+b\n") && asked[0].contains("The work item: t"));
    assert!(asked[0].contains("None of this machine's lanes changes a file"));
    assert!(lane.is_ready());
    page("the high-risk review read this commit");
}

#[test]
fn an_open_risk_of_the_high_risk_review_takes_the_lane_out_of_ready_until_its_reviewer_settles_it()
{
    let lane = handed_off(HIGH, &high_runs(json!([blocker_at("skips a gate", 2)])));
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(1);
    assert!(!lane.is_ready(), "its reviews are spent");
    assert_eq!(lane.starts(), 0);
    let f = lane.high("skips a gate");
    assert_eq!(f["blocks"], true);

    commit_lib(&lane, "a\nb\nfixed\n");
    lane.smoke();
    recheck_raising(
        &lane,
        &high_runs(json!([])),
        &[(&f, "open")],
        json!([]),
        "no",
    );
    let out = lane.verify();
    assert_eq!(out["stopped"]["findings"][0]["title"], "skips a gate");
    let asked = lane.prompts(RECHECK);
    assert_eq!(asked.len(), 1, "no recheck of the main review");
    let fix = asked[0].split("## What this review asks").next().unwrap();
    assert!(
        fix.contains("\n+fixed\n") && !fix.contains("\n+b\n"),
        "{fix}"
    );
    assert!(asked[0].contains("Can the owner be bypassed?"));

    commit_lib(&lane, "a\nb\nfixed well\n");
    recheck_raising(
        &lane,
        &high_runs(json!([])),
        &[(&f, "fixed")],
        json!([]),
        "yes",
    );
    lane.next_head();
    assert_eq!(lane.high("skips a gate")["status"], "fixed");
    assert_eq!(lane.starts(), 0, "verify's recheck read the commit");
    assert!(lane.is_ready());
    let whole = lane.prompts(HIGH_RISK).into_iter();
    assert_eq!(whole.filter(|p| !p.contains(RECHECK)).count(), 1);
}

/// (cases review-door, no-door-answer)
#[test]
fn the_high_risk_review_records_what_no_revert_undoes_of_each_part_it_reads() {
    let mut runs = high_runs(json!([]));
    let answer = json!({"findings": [blocker_at("x", 2)], "one_way": {"money": "yes"}});
    runs.as_array_mut().unwrap()[0] = says(HIGH_RISK, answer);
    let lane = handed_off(HIGH, &runs);
    let newest = || -> Value {
        let db = rusqlite::Connection::open(&lane.db).unwrap();
        let sql = "SELECT payload_json->'$.one_way' FROM events
            WHERE payload_json->>'$.check' = 'high_risk_review' ORDER BY id DESC LIMIT 1";
        let said: String = db.query_row(sql, [], |r| r.get(0)).unwrap();
        serde_json::from_str(&said).unwrap()
    };
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(1);
    assert_eq!(newest(), json!({"money": "yes"}));
    let f = lane.high("x");

    commit_lib(&lane, "a\nb\nfixed\n");
    let said = json!({"rulings": [{"key": key(&f), "verdict": "fixed", "why": "lib.rs:3"}],
        "findings": [], "one_way": {"money": "no"},
        "decision": "yes", "why": "w", "proven": [], "not_proven": []});
    let mut runs = high_runs(json!([]));
    runs.as_array_mut().unwrap().insert(0, says(RECHECK, said));
    script(&lane, &runs);
    lane.next_head();
    assert_eq!(lane.high("x")["status"], "fixed");
    assert_eq!(newest(), json!({"money": "no"}));
    let log = std::fs::read_to_string(lane.dir.path().join("bin/claude.log")).unwrap();
    let mut rechecks = log.lines().filter(|l| l.contains(RECHECK));
    assert!(
        rechecks.all(|l| l.contains("seen_by_others")),
        "its schema asks"
    );

    merge_main(&lane, "main.rs");
    lane.next_head();
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(3);
    assert_eq!(newest(), "unchanged", "no session ran");

    commit_lib(&lane, "a\nb\nfixed\nmore\n");
    lane.next_head();
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(4);
    assert_eq!(newest(), Value::Null, "an answer without it");
}

#[test]
fn a_proof_against_the_high_risk_review_is_ruled_on_by_it_alone() {
    let lane = handed_off(HIGH, &high_runs(json!([blocker_at("not so", 2)])));
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(1);
    let f = lane.high("not so");
    let (event, name) = (
        f["check_event_id"].to_string(),
        f["finding_key"].as_str().unwrap(),
    );
    let label = [
        "finding",
        "label",
        &event,
        name,
        "--outcome",
        "wrong",
        "--reason",
        "lib.rs:1",
    ];
    let (code, out) = lane.run("lane", &label);
    assert_eq!(code, 0, "{out}");
    let mut runs: Value = high_runs(json!([]));
    let said = json!({"rulings": [{"key": key(&f), "verdict": "disproved", "why": "lib.rs:1"}],
        "decision": "yes", "why": "w", "proven": [], "not_proven": []});
    runs.as_array_mut().unwrap().insert(0, says(RECHECK, said));
    script(&lane, &runs);
    let reviews = lane.events("payload_json->>'check' = 'review'");
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.high("not so")["status"], "refuted");
    assert_eq!(lane.events("payload_json->>'check' = 'review'"), reviews);
    assert_eq!(lane.prompts(RECHECK).len(), 1);
    lane.verify();
    assert_eq!(lane.prompts(RECHECK).len(), 1, "a proof is ruled on once");
}

#[test]
fn a_later_commit_gets_only_its_diff_read_and_a_merge_of_the_base_no_session() {
    let lane = handed_off(HIGH, &high_runs(json!([])));
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(1);
    commit_lib(&lane, "a\nb\nmore\n");
    assert_eq!(
        lane.starts(),
        0,
        "the lane moved past the commit it handed off"
    );
    lane.next_head();
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(2);
    let asked = lane.prompts(HIGH_RISK);
    assert!(
        asked[1].contains("\n+more\n") && !asked[1].contains("\n+b\n"),
        "{}",
        asked[1]
    );

    merge_main(&lane, "main.rs");
    lane.next_head();
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(3);
    assert_eq!(lane.prompts(HIGH_RISK).len(), 2);
    assert_eq!((lane.starts(), lane.is_ready()), (0, true));
}

#[test]
fn a_high_risk_review_with_no_answer_is_tried_twice() {
    let lane = handed_off(HIGH, &seconded(clean(), json!([])));
    for n in 1..=2 {
        assert_eq!(lane.starts(), 1);
        lane.high_risk_ends(n);
    }
    assert_eq!((lane.starts(), lane.is_ready()), (0, true));
    let page = merge_page(&lane);
    assert!(
        page.contains("the high-risk review has not read this change"),
        "{page}"
    );
}

#[test]
fn the_high_risk_review_is_shown_the_open_prs_that_share_a_file() {
    let lane = handed_off(HIGH, &high_runs(json!([])));
    let long = format!("a\n{}", "long line of the other\n".repeat(4000));
    for (id, file, text) in [
        ("2", "lib.rs", &*long),
        ("3", "own.rs", "x\n"),
        ("4", "lib.rs", "z\n"),
    ] {
        let (wt, branch) = (lane.dir.path().join(id), format!("b{id}"));
        let at = wt.to_str().unwrap();
        git(
            &lane.wt,
            &["worktree", "add", "-q", "-b", &branch, at, "origin/main"],
            &[],
        );
        git(&wt, &["add", file], &[(file, text.as_bytes())]);
        git(&wt, &["commit", "-qm", "theirs"], &[]);
        let ran = |args: &[&str]| {
            let (code, out) = lane.run("other", args);
            assert_eq!(code, 0, "{out}");
            out
        };
        ran(&["work", "create", "--title", "o"]);
        ran(&["work", "claim", id, "--worktree", at, "--branch", &branch]);
        let (pr, since) = (format!("o/r#{id}"), lane.updated(id));
        ran(&[
            "work",
            "update",
            id,
            "--pr",
            &pr,
            "--expected-updated-at",
            &since,
        ]);
        if id == "4" {
            std::fs::remove_dir_all(&wt).unwrap();
        }
    }
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(1);
    let asked = lane.prompts(HIGH_RISK).remove(0);
    let others = asked
        .split("## The other open pull requests")
        .nth(1)
        .unwrap();
    assert!(others.contains("### o/r#2") && others.contains("+long line of the other"));
    assert!(others.contains("Only the first") && others.len() < 80 * 1024);
    assert!(!others.contains("o/r#3"), "it shares no file");
    assert!(
        others.contains("not in GitHub's answer"),
        "said, not taken for none"
    );
    let unread = others.split("### o/r#4").nth(1).unwrap();
    assert!(unread.contains("could not be read"), "{unread}");
}

#[test]
fn a_lane_that_is_over_gets_no_high_risk_review() {
    let lane = handed_off(HIGH, &high_runs(json!([])));
    let since = lane.updated("1");
    let cancel = ["work", "cancel", "1", "--expected-updated-at", &since];
    let (code, out) = lane.run("lane", &cancel);
    assert_eq!(code, 0, "{out}");
    assert_eq!(lane.starts(), 0);
    let (code, err) = lane.run(
        "queue",
        &["check", "run", "high-risk-review", "--work", "1"],
    );
    assert!(code == 1 && err.to_string().contains("is over"), "{err}");
    assert_eq!(lane.prompts(HIGH_RISK).len(), 0);
}

/// The orchestrator's `ready:` line waits for the review, an hour at most.
#[test]
fn a_ready_line_waits_for_the_high_risk_review_an_hour_at_most() {
    let lane = handed_off(HIGH, &seconded(clean(), json!([])));
    let line = || {
        let out = lane.brief();
        assert_eq!(out["lanes"].as_array().unwrap().len(), 1, "{out}");
        out["judge"].to_string().contains("ready:1:")
    };
    assert_eq!(lane.queue_run(), "handed off");
    lane.high_risk_ends(1);
    assert!(lane.is_ready() && !line(), "one more try is to come");
    let (code, sent) = lane.run("owner", &["queue", "full-send", "on", "1"]);
    assert_eq!(code, 0, "{sent}");
    assert!(!line(), "full send does not skip the wait");
    let ledger = chaperone_core::ledger::Ledger::open(&lane.db).unwrap();
    let from = chaperone_core::risk::CarriedFrom {
        event: 1,
        head_sha: "a".repeat(40),
        tier: chaperone_core::risk::Tier::High,
    };
    let harness = chaperone_core::ledger::Actor {
        agent: Some("harness".into()),
        session: Some("harness".into()),
    };
    let carried = ledger.carry_approval(&harness, (1, "o/r#7"), &lane.head(), &from);
    carried.unwrap().unwrap();
    assert!(!line(), "nor does a yes carried from an earlier commit");
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(2);
    assert!(line(), "it is not tried again");

    let lane = handed_off(HIGH, &seconded(clean(), json!([])));
    assert_eq!(lane.queue_run(), "handed off");
    lane.high_risk_ends(1);
    let sql =
        "UPDATE lanes SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', updated_at, '-61 minutes')";
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    db.execute(sql, []).unwrap();
    let out = lane.brief();
    assert!(out["judge"].to_string().contains("ready:1:"), "{out}");
}

impl Lane {
    fn brief(&self) -> Value {
        let db = rusqlite::Connection::open(&self.db).unwrap();
        let slug = |to: Option<&str>| {
            db.execute("UPDATE lanes SET repo_slug = ?1", [to]).unwrap();
        };
        slug(Some("o/r"));
        let mut brief = Command::new(BIN);
        brief.arg("--db").arg(&self.db).env(
            "PATH",
            format!(
                "{}:{}",
                self.dir.path().join("bin").display(),
                common::path()
            ),
        );
        let out = brief
            .args(["brief", "--repo", "o/r", "--json"])
            .output()
            .unwrap();
        // The fake gh knows no default branch, which a check asks for once the repo is known.
        slug(None);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take()
    }
}

/// A high-risk lane out of ready for one open finding.
fn with_a_risk() -> (Lane, Value) {
    let lane = handed_off(HIGH, &high_runs(json!([blocker_at("x", 2)])));
    assert_eq!(lane.starts(), 1);
    lane.high_risk_ends(1);
    let f = lane.high("x");
    (lane, f)
}

#[test]
fn nobody_starts_a_high_risk_review_by_hand_on_a_commit_not_handed_off() {
    let (lane, _) = with_a_risk();
    commit_lib(&lane, "a\nb\nfixed\n");
    let by_hand = ["check", "run", "high-risk-review", "--work", "1"];
    let (code, err) = lane.run("lane", &by_hand);
    assert!(
        code == 1 && err.to_string().contains("only on the high-risk commit"),
        "{err}"
    );
    assert_eq!(lane.prompts(HIGH_RISK).len(), 1);
}

#[test]
fn a_high_risk_recheck_with_no_answer_says_so_and_then_waits_for_the_orchestrator() {
    let (lane, _) = with_a_risk();
    lane.orchestrated();
    commit_lib(&lane, "a\nb\nfixed\n");
    lane.smoke();
    for _ in 0..2 {
        script(&lane, &seconded(clean(), json!([])));
        let out = lane.verify();
        let why = out["stopped"]["why"].to_string();
        assert!(why.contains("gave no answer"), "{out}");
    }
    let out = lane.verify();
    let why = out["stopped"]["why"].to_string();
    assert!(
        why.contains("no recheck is left") && why.contains("--to orchestrator"),
        "{out}"
    );
    assert_eq!(lane.high("x")["status"], "open");
}

#[test]
fn a_granted_recheck_counts_for_the_high_risk_review() {
    let (lane, f) = with_a_risk();
    let grant = [
        "check", "waive", "recheck", "--work", "1", "--reason", "one line",
    ];
    let fix = |n: usize, verdict: &str| {
        commit_lib(&lane, &format!("a\nb\n{n}\n"));
        lane.smoke();
        let decision = if verdict == "open" { "no" } else { "yes" };
        recheck_raising(
            &lane,
            &high_runs(json!([])),
            &[(&f, verdict)],
            json!([]),
            decision,
        );
        lane.verify()
    };
    for n in 1..=3 {
        let (code, err) = lane.run("owner", &grant);
        assert!(
            code == 1 && err.to_string().contains("needs no grant"),
            "{err}"
        );
        fix(n, "open");
        assert_eq!(lane.prompts(RECHECK).len(), n);
    }
    let none_left = |out: &Value| {
        let why = out["stopped"]["why"].to_string();
        assert!(why.contains("no recheck is left"), "{why}");
        why
    };
    let why = none_left(&fix(4, "open"));
    assert!(
        why.contains("--to orchestrator") && !why.contains("--to owner"),
        "{why}"
    );
    assert_eq!(lane.prompts(RECHECK).len(), 3);
    let (code, out) = lane.run("owner", &grant);
    assert_eq!(code, 0, "{out}");
    lane.verify();
    assert_eq!(lane.prompts(RECHECK).len(), 4);

    none_left(&fix(5, "fixed"));
    lane.orchestrated();
    let (code, out) = lane.run("orchestrator", &grant);
    assert_eq!(code, 0, "{out}");
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.high("x")["status"], "fixed");
}

#[test]
fn a_proof_given_with_a_merge_of_the_base_is_ruled_on_at_once() {
    let (lane, f) = with_a_risk();
    let (event, name) = (
        f["check_event_id"].to_string(),
        f["finding_key"].as_str().unwrap(),
    );
    let label = [
        "finding",
        "label",
        &event,
        name,
        "--outcome",
        "wrong",
        "--reason",
        "lib.rs:1",
    ];
    assert_eq!(lane.run("lane", &label).0, 0);
    merge_main(&lane, "main.rs");
    lane.smoke();
    let mut runs = high_runs(json!([]));
    let said = json!({"rulings": [{"key": key(&f), "verdict": "disproved", "why": "lib.rs:1"}],
        "decision": "yes", "why": "w", "proven": [], "not_proven": []});
    runs.as_array_mut().unwrap().insert(0, says(RECHECK, said));
    script(&lane, &runs);
    assert_eq!(lane.verify()["stopped"], Value::Null);
    assert_eq!(lane.high("x")["status"], "refuted");
}

#[test]
fn a_lane_the_high_risk_review_stops_is_prompted_to_fix_it() {
    let (lane, _) = with_a_risk();
    let next = lane.row()["next_action"].to_string();
    assert!(next.contains("fix or disprove the 1 finding(s)"), "{next}");
    let says = "the high-risk review left 1 blocking finding(s) open, round 1: x";
    let shown = |out: Value| {
        let out = out["judge"].to_string();
        assert!(
            out.contains(says) && !out.contains("review and merge"),
            "{out}"
        );
    };
    shown(lane.brief());
    let stale = "UPDATE lanes SET next_action = 'needs you: review and merge o/r#7'";
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    db.execute(stale, []).unwrap();
    shown(lane.brief());
    db.execute("UPDATE lanes SET next_action = 'fix it'", [])
        .unwrap();
    assert!(lane.told().is_empty());
    lane.later(30);
    lane.starts();
    assert_eq!(lane.told().len(), 1);
}

#[test]
fn from_its_third_round_an_open_risk_is_shown_on_a_lane_at_work_too() {
    let (lane, f) = with_a_risk();
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    let at_work = || {
        db.execute("UPDATE lanes SET status = 'active'", [])
            .unwrap();
    };
    let line = || {
        let judge = lane.brief()["judge"].take();
        let mut lines = judge.as_array().unwrap().iter();
        let line = lines.find(|t| t["line"].to_string().contains("open risk"));
        line.map(|t| (t["id"].as_str().unwrap().to_string(), t["line"].to_string()))
    };
    let fix = |n: usize, runs: &Value| {
        commit_lib(&lane, &format!("a\nb\n{n}\n"));
        lane.smoke();
        recheck_raising(&lane, runs, &[(&f, "open")], json!([]), "no");
        lane.verify();
    };
    at_work();
    assert_eq!(line(), None, "round 1");
    fix(1, &high_runs(json!([])));
    assert_eq!(line(), None, "round 2");
    commit_lib(&lane, "a\nb\nno answer\n");
    lane.smoke();
    script(&lane, &seconded(clean(), json!([])));
    lane.verify();
    assert_eq!(line(), None, "no answer is no round");
    fix(2, &high_runs(json!([])));
    let (id, said) = line().unwrap();
    assert!(
        said.contains("1 blocking finding(s) open, round 3: x"),
        "{said}"
    );

    let decided = "INSERT INTO events (at, kind, idempotency_key, payload_json)
        VALUES (?1, 'orchestrator.decided', 'decided:' || ?2, '{}')";
    db.execute(decided, [&lane.updated("1"), &id]).unwrap();
    assert_eq!(line(), None, "decided");
    fix(3, &high_runs(json!([])));
    let (next, said) = line().unwrap();
    assert!(next != id && said.contains("round 4: x"), "{said}");
}

#[test]
fn verify_wakes_the_orchestrator_for_the_third_round() {
    let (lane, f) = with_a_risk();
    let agents = json!([{"name": "lane", "agent_status": "working"},
        {"name": "orch-o-r", "agent_status": "idle"}]);
    let list = json!({"result": {"agents": agents}}).to_string();
    std::fs::write(lane.dir.path().join("bin/agents.json"), list).unwrap();
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    // The fake gh knows no default branch, which verify asks for once the repo is known.
    db.execute_batch(
        "UPDATE lanes SET status = 'active';
         INSERT INTO orchestrators (repo, path, max_context, session, lease_expires_at, woken_at)
           VALUES ('o/r', '/', 1000, 's', '2999', '2026');
         CREATE TRIGGER known AFTER INSERT ON events
           WHEN new.payload_json->>'$.check' = 'high_risk_review'
           BEGIN UPDATE lanes SET repo_slug = 'o/r'; END",
    )
    .unwrap();
    for n in 1..=2 {
        db.execute("UPDATE lanes SET repo_slug = NULL", []).unwrap();
        commit_lib(&lane, &format!("a\nb\n{n}\n"));
        lane.smoke();
        recheck_raising(
            &lane,
            &high_runs(json!([])),
            &[(&f, "open")],
            json!([]),
            "no",
        );
        lane.verify();
    }
    for _ in 0..200 {
        if lane.told().concat().contains("round 3: x") {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("{:?}", lane.told());
}

#[test]
fn a_proof_with_no_answer_twice_waits_for_the_owner() {
    let (lane, f) = with_a_risk();
    let (event, name) = (
        f["check_event_id"].to_string(),
        f["finding_key"].as_str().unwrap(),
    );
    let label = [
        "finding",
        "label",
        &event,
        name,
        "--outcome",
        "wrong",
        "--reason",
        "lib.rs:1",
    ];
    assert_eq!(lane.run("lane", &label).0, 0);
    script(&lane, &seconded(clean(), json!([])));
    for says in ["gave no answer", "gave no answer", "no recheck is left"] {
        let out = lane.verify();
        assert!(
            out["stopped"]["why"].to_string().contains(says),
            "{says}: {out}"
        );
    }
}

#[test]
fn a_lane_taken_over_while_the_high_risk_review_ran_is_told_too() {
    let mut runs = high_runs(json!([blocker_at("x", 2)]));
    runs[0]["sleep_ms"] = json!(3000);
    let lane = handed_off(HIGH, &runs);
    assert_eq!(lane.starts(), 1);
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    let taken = "UPDATE lanes SET agent = 'other', session = 'other'";
    db.execute(taken, []).unwrap();
    lane.high_risk_ends(1);
    let next = lane.row()["next_action"].to_string();
    assert!(next.contains("fix or disprove the 1 finding(s)"), "{next}");
}

fn ledger_of(lane: &Lane) -> chaperone_core::ledger::Ledger {
    chaperone_core::ledger::Ledger::open(&lane.db).unwrap()
}

fn actor(agent: &str, session: &str) -> Actor {
    Actor {
        agent: Some(agent.into()),
        session: Some(session.into()),
    }
}

impl Lane {
    /// Session `orchestrator` holds the lease of the lane's repo.
    fn orchestrated(&self) {
        let db = rusqlite::Connection::open(&self.db).unwrap();
        db.execute_batch(
            "UPDATE lanes SET repo_slug = 'o/r';
             INSERT INTO orchestrators (repo, path, max_context, session)
               VALUES ('o/r', '/', 1000, 'orchestrator')",
        )
        .unwrap();
        let gh = self.dir.path().join("bin/gh");
        let was = std::fs::read_to_string(gh.with_extension("body")).unwrap_or_default();
        let tip = format!(
            "case \"$*\" in *defaultBranchRef*|*qualifiedName*) \
             echo main $(git -C {wt:?} rev-parse refs/remotes/origin/main); exit;; esac\n",
            wt = self.wt
        );
        common::program(&gh, tip + &was);
    }

    /// `queue resume` would start another session in the lease.
    fn paused(&self, on: bool) {
        let done = ledger_of(self).orchestrator_pause(&actor("owner", "cli"), "o/r", on, false);
        done.unwrap().unwrap();
    }

    /// `verify` with no recheck left: whom the lane asks.
    fn asks(&self) -> Vec<&'static str> {
        let out = self.verify();
        let why = out["stopped"]["why"].to_string();
        assert!(why.contains("no recheck is left"), "{out}");
        let mut whom = vec!["owner", "orchestrator"];
        whom.retain(|who| why.contains(&format!("--to {who} ")));
        whom
    }

    /// Commits `files` with a smoke of the commit.
    fn next(&self, files: &[(&str, &[u8])]) {
        for (path, bytes) in files {
            std::fs::write(self.wt.join(path), bytes).unwrap();
        }
        let paths: Vec<_> = files.iter().map(|(path, _)| *path).collect();
        git(&self.wt, &[&["add"], &paths[..]].concat(), &[]);
        git(&self.wt, &["commit", "-qm", "c"], &[]);
        self.smoke();
        std::fs::remove_file(self.wt.join("smoke.sh")).unwrap();
    }

    /// `finding waive` of `f` by the orchestrator, for `reason`.
    fn stands(&self, f: &Value, reason: &str) -> (i32, Value) {
        let event = f["check_event_id"].to_string();
        let key = f["finding_key"].as_str().unwrap();
        let args = ["finding", "waive", &event, key, "--kind", "accepted"];
        self.run(
            "orchestrator",
            &[&args[..], &["--reason", reason, "--by", "orchestrator"]].concat(),
        )
    }

    fn grant(&self) -> (i32, Value) {
        let args = ["check", "waive", "recheck", "--work", "1", "--reason", "r"];
        self.run("orchestrator", &args)
    }

    /// The orchestrator's waiver of `f`, refused for `why`.
    fn refused(&self, f: &Value, why: &str) {
        let waived = "payload_json->>'$.status' = 'waived'";
        let before = self.events(waived);
        let (code, out) = self.stands(f, "it is fixed");
        assert!(code == 1 && out.to_string().contains(why), "{out}");
        assert_eq!(self.events(waived), before, "a refusal waives nothing");
    }
}

/// A high-risk lane whose review raised a blocker `title` on lib.rs, which its rechecks, all used, left
/// open on the commit it is on. Its repo has an orchestrator.
fn out_of_rechecks(title: &str, rules: &str) -> (Lane, Value) {
    let lane = tail_lane_on(rules);
    let runs = seconded(lean("no", risk(title), json!([])), json!([]));
    script(&lane, &runs);
    lane.smoke();
    std::fs::remove_file(lane.wt.join("smoke.sh")).unwrap();
    let out = lane.verify();
    assert_eq!(out["stopped"]["check"], "review", "{out}");
    let f = titled(&lane, title);
    for n in 1..=3 {
        match n {
            1 | 2 => recheck_raising(&lane, &runs, &[(&f, "open")], json!([]), "no"),
            _ => recheck(&lane, &runs, std::slice::from_ref(&f), "open", "no"),
        }
        lane.next(&[("lib.rs", format!("a\nb\n{n}\n").as_bytes())]);
        lane.verify();
        assert_eq!(lane.prompts(RECHECK).len(), n);
    }
    let (code, out) = lane.run(
        "owner",
        &["check", "waive", "recheck", "--work", "1", "--reason", "r"],
    );
    assert_eq!(code, 0, "{out}");
    lane.next(&[("lib.rs", b"a\nb\n4\n")]);
    lane.verify();
    assert_eq!(lane.prompts(RECHECK).len(), 4);
    lane.orchestrated();
    (lane, f)
}

/// (cases recheck-again, lane-itself)
#[test]
fn the_orchestrator_grants_a_recheck_each_time_the_lane_has_none_left() {
    let (lane, _) = out_of_rechecks("x", HIGH);
    assert_eq!(lane.asks(), ["orchestrator"]);
    lane.paused(true);
    let (code, out) = lane.grant();
    assert_eq!(code, 1, "{out}");
    lane.paused(false);
    for ran in [5, 6] {
        lane.next(&[("lib.rs", format!("a\nb\nfix {ran}\n").as_bytes())]);
        let (code, granted) = lane.grant();
        assert_eq!(code, 0, "{granted}");
        let again = lane.grant();
        assert!(again.1.to_string().contains("needs no grant"), "{again:?}");
        lane.verify();
        assert_eq!(lane.prompts(RECHECK).len(), ran);
    }
}

/// (cases waive-high, overrule-from-card, taken-back, lane-itself)
#[test]
fn a_finding_the_orchestrator_waives_is_on_the_card_until_the_owner_overrules_it() {
    let none = "[risk]\nhigh = [\"lib.rs\"]\norchestrator = \"none\"\n";
    for rules in [HIGH, none] {
        let (lane, f) = out_of_rechecks("x", rules);
        lane.paused(true);
        lane.refused(&f, "only the session that runs the orchestrator");
        lane.paused(false);
        let (code, waived) = lane.stands(&f, "rare, and a retry heals it");
        assert_eq!(code, 0, "{waived}");
        assert_eq!(titled(&lane, "x")["blocks"], false);
        assert_eq!(lane.verify()["stopped"]["check"], "verdict");
        let (code, out) = lane.handoff();
        assert_eq!(code, 0, "{out}");
        let page = || {
            let page = Command::new(BIN)
                .arg("--db")
                .arg(&lane.db)
                .args(["lane", "1", "--merge"])
                .env("PATH", lane.dir.path().join("bin"))
                .output();
            String::from_utf8(page.unwrap().stdout).unwrap()
        };
        let id = waived["event_id"].to_string();
        let row = format!(
            "chosen for you: waived the finding: x (why: rare, and a retry heals it; to change \
             it: `chaperone overrule {id} "
        );
        assert!(page().contains(&row), "{}", page());

        let (code, out) = lane.run("owner", &["overrule", &id, "Take the line out."]);
        assert_eq!(code, 0, "{out}");
        assert!(!page().contains("chosen for you"), "{}", page());
        assert_eq!(titled(&lane, "x")["blocks"], true);
        assert_eq!(lane.asks(), ["owner"]);
        // The overrule started the next session.
        let db = rusqlite::Connection::open(&lane.db).unwrap();
        let ours = "UPDATE orchestrators SET session = 'orchestrator'";
        db.execute(ours, []).unwrap();
        lane.refused(&f, "the owner's now");
    }
}

/// (case owner-finding)
#[test]
fn an_owner_finding_is_asked_of_the_owner_as_the_choice_it_holds() {
    let (lane, f) = out_of_rechecks("Owner: drops a table", HIGH);
    assert_eq!(lane.asks(), ["owner"]);
    let why = lane.verify()["stopped"]["why"].to_string();
    assert!(
        why.contains("--reason question.product") && why.contains("not as a finding"),
        "{why}"
    );
    lane.refused(&f, "is an `owner:` one");
}

#[test]
fn verify_goes_on_beside_open_captures_and_the_ready_handoff_waits_for_them() {
    let listed = |lane: &Lane| {
        let mut lanes = Command::new(BIN);
        lanes.arg("--db").arg(&lane.db).args(["lanes", "--live"]);
        let path = format!(
            "{}:{}",
            lane.dir.path().join("bin").display(),
            common::path()
        );
        let out = lanes.env("PATH", path).output().unwrap();
        let lanes: Value = serde_json::from_slice(&out.stdout).unwrap();
        lanes["data"]["items"][0].clone()
    };
    let on = |failed: Option<&str>, slept: bool| {
        let lane = tail_lane_on("[ui]\npaths = [\"lib.rs\"]\n");
        lane.smoke();
        std::fs::remove_file(lane.wt.join("smoke.sh")).unwrap();
        let out = lane.hands_off();
        assert_eq!(out["stopped"]["check"], "diff", "{out}");
        let ask = |failed: Option<&str>| {
            let ask = json!({"at": lane.head(), "before": "b".repeat(40), "branch": "captures/feat",
                "screens": [{"label": "Home", "open": "/home", "new": false, "moves": null}],
                "needs": {"system": "macos", "tools": []}, "failed": failed});
            let ask = serde_json::from_value(ask).unwrap();
            let ledger = Ledger::open(&lane.db).unwrap();
            let stored = ledger.work_capture_ask(&actor("lane", "lane"), 1, &ask, false);
            stored.unwrap().unwrap();
        };
        ask(None);
        lane.words();
        let out = lane.hands_off();
        assert_eq!(out["hand_off"]["did"], "waits for CI", "{out}");
        lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
        assert_eq!(lane.queue_run(), "waits");
        // A machine that sleeps for a day is nothing the lane can act on.
        let conn = rusqlite::Connection::open(&lane.db).unwrap();
        let back = if slept { "-1 day" } else { "-5 minutes" };
        let sql = "UPDATE events SET at = strftime('%Y-%m-%dT%H:%M:%fZ', at, ?1)";
        conn.execute(sql, [back]).unwrap();
        assert_eq!(lane.queue_run(), "waits");
        lane.github(
            &[("test", "SUCCESS")],
            RUNS,
            json!({"mergeable": "UNKNOWN"}),
        );
        assert_eq!(lane.queue_run(), "waits");
        assert_eq!(lane.told(), Vec::<String>::new());
        let row = listed(&lane);
        let why = row["why"].as_str().unwrap();
        assert!(
            row["lane"] == "working" && why.contains("needs a Mac"),
            "{row}"
        );
        lane.agent("blocked");
        let asks = listed(&lane);
        assert_eq!(asks["lane"], "needs you", "{asks}");
        lane.agent("idle");
        if failed.is_some() {
            ask(failed);
        }
        lane
    };
    let lane = on(None, true);
    let captures = json!({"at": lane.head(), "shows": lane.head(), "commit": null, "branch": null,
        "files": [], "reason": null});
    let captures = serde_json::from_value(captures).unwrap();
    let ledger = Ledger::open(&lane.db).unwrap();
    let stored = ledger.work_captures(&actor("lane", "lane"), 1, &captures, false);
    stored.unwrap().unwrap();
    assert_eq!(lane.queue_run(), "waits", "CI has its own hour from here");
    let waits = listed(&lane);
    assert!(
        waits["lane"] == "working" && waits["why"] == "waiting for CI",
        "{waits}"
    );
    lane.github(&[("test", "SUCCESS")], RUNS, json!({}));
    assert_eq!(lane.queue_run(), "handed off");

    for slept in [false, true] {
        let lane = on(Some("laptop: the captures command failed"), slept);
        lane.agent("");
        lane.queue_run();
        let stuck = listed(&lane);
        let why = stuck["why"].as_str().unwrap();
        assert!(
            stuck["lane"] == "needs you" && why.contains("no agent") && why.contains("laptop: "),
            "{stuck}"
        );
        lane.agent("idle");
        assert_eq!(lane.queue_run(), "woken");
        let told = lane.told().join("\n");
        assert!(
            told.contains("no machine made its captures: laptop: "),
            "{told}"
        );
    }
}

#[test]
fn a_hung_ci_wakes_a_lane_that_dropped_the_ui_change_it_asked_captures_of() {
    let lane = tail_lane_on("[ui]\npaths = [\"lib.rs\"]\n");
    let ask = json!({"at": lane.head(), "before": "b".repeat(40), "branch": "captures/feat",
        "screens": [], "needs": {"system": "macos", "tools": []}, "failed": null});
    let ledger = Ledger::open(&lane.db).unwrap();
    let ask = serde_json::from_value(ask).unwrap();
    let stored = ledger.work_capture_ask(&actor("lane", "lane"), 1, &ask, false);
    stored.unwrap().unwrap();
    let files: &[(&str, &[u8])] = &[("lib.rs", b"a\n"), ("other.rs", b"o\n")];
    git(&lane.wt, &["add", "lib.rs", "other.rs"], files);
    git(&lane.wt, &["commit", "-qm", "no ui"], &[]);
    lane.smoke();
    std::fs::remove_file(lane.wt.join("smoke.sh")).unwrap();
    lane.words();
    let out = lane.hands_off();
    assert_eq!(out["hand_off"]["did"], "waits for CI", "{out}");
    lane.github(&[("test", "")], "IN_PROGRESS", json!({}));
    assert_eq!(lane.queue_run(), "waits");
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let sql = "UPDATE events SET at = strftime('%Y-%m-%dT%H:%M:%fZ', at, '-61 minutes')";
    conn.execute(sql, []).unwrap();
    assert_eq!(lane.queue_run(), "woken");
}
