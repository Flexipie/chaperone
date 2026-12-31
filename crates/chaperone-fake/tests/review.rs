//! `review::replay`, `review::record`, `review::recheck` and
//! `verdict::harness` against the scripted agent, linked as `claude`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chaperone_core::checks::{ATTEMPTS_WAIVER, Recorded, RunInput};
use chaperone_core::git::ChangedFile;
use chaperone_core::ledger::{Actor, Evidence, Ledger, Refusal};
use chaperone_core::pipeline;
use chaperone_core::review::{self, Facts, PROMPT_DIFF_BYTES};
use chaperone_core::runner::Agent;
use chaperone_core::verdict;
use chaperone_core::work::{ClaimInput, CreateInput};
use serde_json::{Value, json};

const REVIEW: &str = "# Review and merge verdict";
const RECHECK: &str = "# Recheck the fix";

/// A result as Claude Code prints it, less the fields not read.
fn session(id: &str, structured: Value) -> String {
    json!({"type": "result", "subtype": "success", "is_error": false,
        "structured_output": structured, "session_id": id,
        "modelUsage": {"m": {"inputTokens": 1, "cacheCreationInputTokens": 2,
            "cacheReadInputTokens": 3, "outputTokens": 4}}})
    .to_string()
}

fn found(severity: &str, title: &str) -> Value {
    json!({"severity": severity, "title": title, "body": "why", "path": "src/a.rs",
        "line": null, "kind": "behaviour"})
}

/// The review's run, finding `findings`.
fn finds(findings: Value) -> Value {
    let said = json!({"findings": findings, "decision": "no", "why": "w", "proven": [],
        "not_proven": []});
    json!({"when": REVIEW, "stdout": session("r", said)})
}

/// The fake as `claude` in a new directory with this script, the facts of a
/// diff of `diff_bytes`, and the evidence store beside a ledger there.
struct Env {
    dir: tempfile::TempDir,
    claude: Agent,
    facts: Facts,
    store: Evidence,
}

fn env(runs: Value, diff_bytes: usize) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("claude");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_chaperone-fake"), &bin).unwrap();
    rescript(dir.path(), runs);
    let claude = Agent::probe(bin, [], Instant::now() + Duration::from_secs(20)).unwrap();
    // `src/a.rs` is the change's; `src/b.rs` is code around it.
    std::fs::create_dir_all(dir.path().join("checkout/src")).unwrap();
    for f in ["a.rs", "b.rs"] {
        std::fs::write(dir.path().join("checkout/src").join(f), "fn f() {}\n").unwrap();
    }
    let file = ChangedFile {
        path: "src/a.rs".into(),
        added: Some(3),
        removed: Some(1),
        untracked: false,
    };
    let facts = Facts {
        base: "1".repeat(40),
        head: "2".repeat(40),
        files: vec![file],
        diff: "+x\n".repeat(diff_bytes / 3),
        goal: "GOAL add a widget".into(),
        plan_text: Some("PLAN step one".into()),
        smoke: json!({"harness": null, "lane_claim": {"outcome": "ran", "evidence_files": [
            {"path": "out.log", "end": "SMOKE SAW"}]}}),
        earlier: String::new(),
        assets: Vec::new(),
        over_cap: None,
        since: None,
        cases: String::new(),
        test_bar: None,
        stack: None,
        notes: None,
        max_nits: None,
        no_edit: Vec::new(),
        skipped: Vec::new(),
    };
    let store = Evidence::beside(&dir.path().join("ledger.db"));
    Env {
        dir,
        claude,
        facts,
        store,
    }
}

/// The fake's script in `dir`, replaced.
fn rescript(dir: &Path, runs: Value) {
    let script = json!({"version": "1 (fake)", "runs": runs}).to_string();
    std::fs::write(dir.join("claude.json"), script).unwrap();
}

impl Env {
    fn checkout(&self) -> PathBuf {
        self.dir.path().join("checkout")
    }

    /// The sessions started so far.
    fn calls(&self) -> Vec<Value> {
        let log = std::fs::read_to_string(self.dir.path().join("claude.log"));
        let log = log.unwrap_or_default();
        log.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

/// The session that claimed lane 1.
fn lane_session() -> Actor {
    Actor {
        agent: Some("a".into()),
        session: Some("s1".into()),
    }
}

/// The ledger beside `env`'s evidence, with lane 1 claimed by
/// [`lane_session`].
fn ledger(env: &Env) -> Ledger {
    let ledger = Ledger::open_and_migrate(&env.dir.path().join("ledger.db")).unwrap();
    let input = CreateInput {
        title: "t".into(),
        source: Some("manual".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let me = lane_session();
    ledger
        .work_create(&me, &input, None, false)
        .unwrap()
        .unwrap();
    ledger
        .work_claim(&me, 1, &ClaimInput::default(), None, false)
        .unwrap()
        .unwrap();
    ledger
}

/// Lane 1's `check` on its commit `head` of `tree`.
fn input(check: &str, head: &str, tree: &str) -> RunInput {
    RunInput {
        work: 1,
        check: check.into(),
        head: head.repeat(40),
        tree: tree.repeat(40),
        profile: Some(pipeline::current().hash.clone()),
        bin: "chaperone".into(),
        version: "0".into(),
        ..RunInput::default()
    }
}

/// `check run review` on lane 1's commit `head` of `tree` as the CLI runs
/// it, from the lane's own session.
fn reviewed(env: &Env, ledger: &Ledger, head: &str, tree: &str) -> Result<Recorded, Refusal> {
    let plan = review::plan(pipeline::current()).unwrap();
    let (dir, me) = (env.checkout(), lane_session());
    let mut input = input("review", head, tree);
    if let Some(stored) = review::replay(ledger, &me, &mut input, &plan).unwrap()? {
        return Ok(stored);
    }
    let got = review::record(
        ledger,
        &me,
        input,
        &plan,
        &env.claude,
        &dir,
        &env.facts,
        &env.store,
        &|| (),
    );
    got.unwrap()
}

/// The titles and statuses of the lane's findings that still block.
fn blocking(ledger: &Ledger) -> Vec<(String, String)> {
    let found = ledger.blocking_findings(1).unwrap();
    found.into_iter().map(|f| (f.title, f.status)).collect()
}

/// The session runs in the checkout with its runner's flags, and is shown
/// the goal, the plan and the smoke; its row counts the files read outside
/// the diff and names the agent binary, its prompt and answer are stored,
/// and its cost is a usage row. The same commit again starts no session.
#[test]
fn a_review_reads_the_facts_and_keeps_its_evidence() {
    // It reads the changed file, one around it twice, a directory and a file
    // that is not there: one file outside the diff.
    let tool = |name: &str, input: Value| json!({"type": "tool_use", "name": name, "input": input});
    let read = json!({"type": "assistant", "message": {"id": "m", "content": [
        tool("Read", json!({"file_path": "src/a.rs"})),
        tool("Read", json!({"file_path": "src/b.rs"})),
        tool("Grep", json!({"pattern": "f", "path": "./src/b.rs"})),
        tool("Grep", json!({"pattern": "f", "path": "src"})),
        tool("Read", json!({"file_path": "src/gone.rs"}))]}});
    let mut run = finds(json!([found("blocker", "b"), found("question", "q")]));
    let answer = run["stdout"].as_str().unwrap().to_string();
    run["stdout"] = json!(format!("{read}\n{answer}"));
    let env = env(json!([run]), 2 * PROMPT_DIFF_BYTES);
    let ledger = ledger(&env);
    let first = reviewed(&env, &ledger, "2", "3").unwrap();
    let p = &first.payload.rest;
    let row = &p["lenses"][0];
    assert_eq!(
        json!([
            p["complete"],
            row["ran"],
            row["findings"],
            row["files_read_outside_diff"]
        ]),
        json!([true, true, 2, 1])
    );
    let spent = json!({"uncached_input": 1, "cache_write": 2, "cache_read": 3, "output": 4});
    assert_eq!((&row["tokens"], &p["diff_cut"]), (&spent, &json!(true)));
    assert_eq!(blocking(&ledger), [("b".to_string(), "open".to_string())]);

    let calls = env.calls();
    assert_eq!(calls.len(), 1);
    let prompt = calls[0]["prompt"].as_str().unwrap();
    let checkout = env.checkout().canonicalize().unwrap();
    assert_eq!(Path::new(calls[0]["cwd"].as_str().unwrap()), checkout);
    for said in [
        "GOAL add a widget",
        "```markdown\nPLAN step one\n```",
        "SMOKE SAW",
    ] {
        assert!(prompt.contains(said), "{said}: {prompt}");
    }
    let args = calls[0]["args"].to_string();
    assert!(
        args.contains(r#""--output-format","stream-json""#),
        "{args}"
    );
    let stored = |field: &str| env.store.get(row[field].as_str().unwrap()).unwrap();
    assert_eq!(stored("prompt_ref"), prompt);
    assert_eq!(stored("answer_ref").trim_end(), answer);
    assert!(row["bin"].as_str().unwrap().ends_with("/claude"), "{row}");
    assert_eq!(row["version"], "1 (fake)");
    let usage = ledger.usage_get(1).unwrap().unwrap();
    assert_eq!(usage["totals"]["harness"]["messages"], 1);

    let again = reviewed(&env, &ledger, "2", "3").unwrap();
    assert_eq!((again.replayed, again.event_id), (true, first.event_id));
    assert_eq!(env.calls().len(), 1);
}

/// A session that exits non-zero, stops on a limit or answers with a
/// severity the ledger does not know is no complete review and says why; a
/// stop still says what it cost. The commit runs again up to the pipeline's
/// `review_attempts`; past it the run is refused and starts nothing until
/// the owner's `attempts_waiver` on that commit.
#[test]
fn a_session_with_no_answer_is_no_review_and_attempts_run_out() {
    let stopped = json!({"type": "result", "subtype": "error_max_turns", "is_error": true,
        "session_id": "d", "errors": ["Reached maximum turns (3)"],
        "modelUsage": {"m": {"outputTokens": 4}}});
    let stopped = json!({"when": REVIEW, "stdout": stopped.to_string(), "exit": 1});
    let env = env(json!([stopped]), 10);
    let ledger = ledger(&env);
    let fails = |why: &str| {
        let r = reviewed(&env, &ledger, "2", "3").unwrap();
        let p = &r.payload.rest;
        let row = &p["lenses"][0];
        let got = json!([p["complete"], row["ran"], row["error"]]);
        assert_eq!((r.replayed, got), (false, json!([false, false, why])));
    };
    fails("the session failed (error_max_turns): Reached maximum turns (3)");
    let usage = ledger.usage_get(1).unwrap().unwrap();
    assert_eq!(usage["sources"][0]["output"], 4, "{usage}");
    rescript(
        env.dir.path(),
        json!([{"when": REVIEW, "stderr": "boom", "exit": 3}]),
    );
    fails("exit Some(3): boom");

    let Refusal::InvalidInput(said) = reviewed(&env, &ledger, "2", "3").unwrap_err() else {
        panic!("not a refusal of the input");
    };
    let head = "2".repeat(40);
    assert_eq!(
        said,
        format!(
            "the tree {} of commit {head} has had 2 reviews by this pipeline, its limit \
             review_attempts; the owner can grant more with `chaperone check waive review \
             --work 1 --reason <why>`, which you run with `--said \"<their words>\"` once they \
             said yes in this chat, or waive the findings, or the lane can push a commit that \
             fixes the findings",
            "3".repeat(40)
        )
    );
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("o1".into()),
    };
    let waive = |who: &Actor, head: &str| {
        let head = head.repeat(40);
        ledger
            .limit_waive(who, 1, &head, ATTEMPTS_WAIVER, None, "capped")
            .unwrap()
    };
    let Err(Refusal::InvalidInput(said)) = waive(&lane_session(), "2") else {
        panic!("the lane waived its own attempts");
    };
    assert!(said.contains("has held lane 1"), "{said}");
    waive(&owner, "4").unwrap();
    assert!(reviewed(&env, &ledger, "2", "3").is_err());
    assert_eq!(env.calls().len(), 2);
    waive(&owner, "2").unwrap();
    rescript(
        env.dir.path(),
        json!([finds(json!([found("critical", "c")]))]),
    );
    fails(r#"unknown severity "critical""#);
}

/// Flipping between two commits of one tree carries the review once, with
/// no findings of its own, then every run replays: nothing more is appended
/// and no session starts.
#[test]
fn flipping_between_commits_of_a_tree_appends_nothing() {
    let env = env(json!([finds(json!([found("blocker", "b")]))]), 10);
    let ledger = ledger(&env);
    let first = reviewed(&env, &ledger, "a", "d").unwrap();
    // The session would now word another finding.
    rescript(
        env.dir.path(),
        json!([finds(json!([found("blocker", "DIFFERENT")]))]),
    );
    let carried = reviewed(&env, &ledger, "b", "d").unwrap();
    let p = &carried.payload;
    assert_eq!(p.rest["carried_from"], first.event_id);
    assert!(p.findings.is_none() && !carried.replayed);
    assert!(p.rest.get("carried_by").is_none(), "a same-tree carry");
    for (head, id) in [("a", first.event_id), ("b", carried.event_id)].repeat(2) {
        let r = reviewed(&env, &ledger, head, "d").unwrap();
        assert_eq!((r.replayed, r.event_id), (true, id), "{head}");
    }
    assert_eq!(env.calls().len(), 1);
    assert_eq!(blocking(&ledger), [("b".to_string(), "open".to_string())]);
}

/// A crash after a recheck's event and before its rulings: the next run
/// writes them from the event, and starts no session.
#[test]
fn a_crash_before_the_rulings_is_finished_by_a_rerun() {
    let env = env(json!([finds(json!([found("blocker", "b")]))]), 10);
    let ledger = ledger(&env);
    reviewed(&env, &ledger, "a", "d").unwrap();
    let plan = review::plan(pipeline::current()).unwrap();
    let (me, dir) = (lane_session(), env.checkout());
    let mut input = input("review", "b", "e");
    let stored = review::replay(&ledger, &me, &mut input, &plan).unwrap();
    assert!(stored.unwrap().is_none());
    let open = review::earlier(&ledger, 1).unwrap();
    let ruled = json!({"rulings": [{"key": open[0].finding_key, "verdict": "fixed", "why": "w"}],
        "findings": [], "decision": "yes", "why": "w", "proven": [], "not_proven": []});
    rescript(
        env.dir.path(),
        json!([{"when": RECHECK, "stdout": session("c", ruled)}]),
    );
    let (p, _) = &plan.recheck;
    let (review, v) = review::recheck(
        p,
        &env.claude,
        &dir,
        &env.facts,
        &open,
        true,
        true,
        false,
        "",
        &env.store,
    )
    .unwrap();
    let written = review::finish(&ledger, &me, input, &env.facts, &review, Some(&v));
    let written = written.unwrap().unwrap();
    assert_eq!(blocking(&ledger).len(), 1);

    let again = reviewed(&env, &ledger, "b", "e").unwrap();
    assert_eq!((again.replayed, again.event_id), (true, written.event_id));
    assert_eq!((blocking(&ledger).len(), env.calls().len()), (0, 2));
}

/// A commit without a harness diff and a complete review has no facts for a
/// verdict; with both, the digest reads those two events.
#[test]
fn a_verdict_needs_a_diff_and_a_complete_review() {
    let env = env(json!([{"when": REVIEW, "exit": 2}]), 10);
    let ledger = ledger(&env);
    let harness = || {
        let key = &pipeline::current().hash;
        verdict::harness(&ledger, &env.store, 1, &"2".repeat(40), key, false).unwrap()
    };
    let lacks = "complete review by the lenses the base profile requires now";
    assert_eq!(harness().err(), Some("diff"));
    let diff = RunInput {
        fields: json!({"files": 1, "code_lines": 4})
            .as_object()
            .unwrap()
            .clone(),
        ..input("diff", "2", "3")
    };
    let diff = ledger.check_run(&lane_session(), &diff).unwrap().unwrap();
    assert_eq!(harness().err(), Some(lacks));
    reviewed(&env, &ledger, "2", "3").unwrap();
    assert_eq!(harness().err(), Some(lacks));
    rescript(env.dir.path(), json!([finds(json!([]))]));
    let review = reviewed(&env, &ledger, "2", "3").unwrap();
    let read = json!({"diff": diff.event_id, "review": review.event_id});
    assert_eq!(harness().ok().unwrap().read, read);
}
