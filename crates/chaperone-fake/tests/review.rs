//! `review::run`'s lenses, `review::verify`, `review::record`,
//! `verdict::record` and `plan::record` against the scripted agent, linked
//! as both `claude` and `codex`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chaperone_core::checks::{
    ATTEMPTS_WAIVER, BlockingFinding, CheckInput, FindingMove, Recorded, RunInput,
};
use chaperone_core::git::ChangedFile;
use chaperone_core::ledger::{Actor, Evidence, Findings, Kept, Ledger, Refusal};
use chaperone_core::pipeline::{Fact, Pipeline};
use chaperone_core::review::{self, Agents, Facts, Lens, PROMPT_DIFF_BYTES, Review, Ruling};
use chaperone_core::runner::Agent;
use chaperone_core::work::{Brief, ClaimInput, CreateInput, HandoffInput, LookAt};
use chaperone_core::{plan, verdict};
use serde_json::{Value, json};

const PIPELINE: &str = r#"
schema = 2
id = "review-test"
limits = { tokens = 150, timeout = 20, review_attempts = 2, verdict_attempts = 9, plan_attempts = 2, dispute_attempts = 2 }
runners.lens = { cli = "claude", model = "opus", tools = ["Read", "Grep"], tokens_limit = "tokens", timeout_limit = "timeout" }
runners.second = { cli = "codex", model = "gpt-5.5", tokens_limit = "tokens", timeout_limit = "timeout" }
checks.review_correctness = { runner = "lens", prompt = "correctness.md" }
checks.review_design_tests = { runner = "lens", prompt = "design_tests.md" }
checks.review_intent = { runner = "lens", prompt = "intent.md" }
checks.review_codex = { runner = "second", prompt = "codex.md" }
checks.review_verifier = { runner = "lens", prompt = "verifier.md" }
checks.verdict = { runner = "lens", prompt = "verdict.md" }
checks.plan = { runner = "lens", prompt = "plan.md" }
gate = [{ id = "a", fn = "eq", args = { field = "verdict.decision", value = "yes" } }]
transition = [{ id = "handoff", routes = ["code_pr"], to = "done", requires = ["a"] }]
"#;
const PROMPTS: &[(&str, &str)] = &[
    ("correctness.md", "LENS correctness"),
    ("design_tests.md", "LENS design_tests"),
    ("intent.md", "LENS intent"),
    ("codex.md", "LENS codex"),
    ("verifier.md", "LENS verifier"),
    ("verdict.md", "LENS verdict"),
    ("plan.md", "LENS plan"),
];

/// A result as Claude Code prints it, less the fields not read.
fn result(structured: Value) -> String {
    session("s", structured)
}

fn session(id: &str, structured: Value) -> String {
    json!({"type": "result", "subtype": "success", "is_error": false,
        "structured_output": structured, "session_id": id,
        "modelUsage": {"m": {"inputTokens": 1, "cacheCreationInputTokens": 2,
            "cacheReadInputTokens": 3, "outputTokens": 4}}})
    .to_string()
}

fn found(severity: &str, title: &str) -> Value {
    json!({"severity": severity, "title": title, "body": "why", "path": "src/a.rs", "line": null})
}

/// The fake as `claude` and `codex` in a new directory with these
/// scripts, the facts of a diff of `diff_bytes`, and the evidence store
/// beside a ledger there.
struct Env {
    dir: tempfile::TempDir,
    claude: Agent,
    codex: Agent,
    facts: Facts,
    store: Evidence,
}

fn env(claude: Value, codex: Value, diff_bytes: usize) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let agent = |name: &str, runs: Value| {
        let bin = dir.path().join(name);
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_chaperone-fake"), &bin).unwrap();
        let script = json!({"version": "1 (fake)", "runs": runs}).to_string();
        std::fs::write(dir.path().join(format!("{name}.json")), script).unwrap();
        Agent::probe(bin, [], Instant::now() + Duration::from_secs(20)).unwrap()
    };
    let (claude, codex) = (agent("claude", claude), agent("codex", codex));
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
        plan: String::new(),
        code_lines: None,
        assets: Vec::new(),
        over_cap: None,
        since: None,
        cases: String::new(),
        test_bar: None,
        stack: None,
        notes: None,
        max_nits: None,
        skipped: Vec::new(),
    };
    let store = Evidence::beside(&dir.path().join("ledger.db"));
    Env {
        dir,
        claude,
        codex,
        facts,
        store,
    }
}

impl Env {
    fn agents(&self) -> Agents<'_> {
        Agents {
            claude: Ok(&self.claude),
            codex: Ok(&self.codex),
        }
    }

    fn checkout(&self) -> PathBuf {
        self.dir.path().join("checkout")
    }
}

fn pipeline() -> Pipeline {
    Pipeline::load_with_prompts(PIPELINE, PROMPTS).unwrap()
}

/// The lenses run with `claude` and `codex` scripts, and how long they
/// took.
fn run(claude: Value, codex: Value, diff_bytes: usize) -> (Env, Review, Duration) {
    let env = env(claude, codex, diff_bytes);
    let pipeline = pipeline();
    let planned = review::lenses(&pipeline).unwrap();
    let started = Instant::now();
    let (dir, facts) = (env.checkout(), &env.facts);
    let review = review::run(&planned, true, true, &env.agents(), &dir, facts, &env.store).unwrap();
    (env, review, started.elapsed())
}

/// Each lens's call, by the lens its prompt names.
fn call(dir: &Path, cli: &str, lens: &str) -> Value {
    let log = std::fs::read_to_string(dir.join(format!("{cli}.log"))).unwrap();
    let starts = |c: &Value| {
        c["prompt"]
            .as_str()
            .unwrap()
            .starts_with(&format!("LENS {lens}"))
    };
    log.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .find(starts)
        .unwrap()
}

/// Every lens ran at once, in the checkout, with its runner's flags; each
/// got the goal and, on this first review, the plan; each row counts the
/// files read outside the diff; each prompt and answer is stored, and
/// each row names the agent binary and its version.
#[test]
fn every_lens_reviews_the_same_facts() {
    // Correctness reads the changed file, one around it twice, a directory
    // and a file that is not there: one file outside the diff.
    let tool = |name: &str, input: Value| json!({"type": "tool_use", "name": name, "input": input});
    let read = json!({"type": "assistant", "message": {"id": "m", "content": [
        tool("Read", json!({"file_path": "src/a.rs"})),
        tool("Read", json!({"file_path": "src/b.rs"})),
        tool("Grep", json!({"pattern": "f", "path": "./src/b.rs"})),
        tool("Grep", json!({"pattern": "f", "path": "src"})),
        tool("Read", json!({"file_path": "src/gone.rs"}))]}});
    let ran = |lens: &str, said: Value| {
        let lines = match lens {
            "correctness" => format!("{read}\n{}", result(said)),
            _ => result(said),
        };
        json!({"when": format!("LENS {lens}"), "sleep_ms": 800, "stdout": lines})
    };
    let claude = json!([
        ran("correctness", json!({"findings": [found("risk", "r")]})),
        ran(
            "design_tests",
            json!({"findings": [found("nit", "n"), found("blocker", "b")]})
        ),
        ran("intent", json!({"findings": [found("question", "q")]})),
    ]);
    let said = json!({"findings": [found("improvement", "i")]}).to_string();
    let command = json!({"type": "item.completed",
        "item": {"type": "command_execution", "command": "/bin/zsh -lc 'sed -n 1,9p src/b.rs'"}});
    let codex = json!([{"when": "LENS codex", "sleep_ms": 800, "write": {"-o": said},
        "stdout": format!("{command}\n")}]);
    let (env, review, took) = run(claude, codex, 2 * PROMPT_DIFF_BYTES);
    // Four sessions of 800 ms each: one after another would take 3.2 s.
    assert!(took < Duration::from_millis(2400), "{took:?}");
    let rows: Vec<_> = review.lenses.iter().map(|l| l.row()).collect();
    let counts: Vec<_> = rows
        .iter()
        .map(|r| {
            json!([
                r["lens"],
                r["ran"],
                r["findings"],
                r["files_read_outside_diff"]
            ])
        })
        .collect();
    let want = [
        json!(["correctness", true, 1, 1]),
        json!(["design_tests", true, 2, 0]),
        json!(["intent", true, 1, 0]),
        json!(["codex", true, 1, 1]),
    ];
    assert_eq!(counts, want);
    let design = review.lenses[1].outcome.as_ref().unwrap();
    assert_eq!((&*design[1].severity, &*design[1].title), ("blocker", "b"));
    assert_eq!(
        (&rows[0]["tokens"], &rows[3]["model"]),
        (
            &json!({"uncached_input": 1, "cache_write": 2, "cache_read": 3, "output": 4}),
            &json!("gpt-5.5")
        )
    );
    assert!(review.diff_cut && review.diff_bytes > 2 * PROMPT_DIFF_BYTES - 3);

    let checkout = env.checkout().canonicalize().unwrap();
    for (i, cli) in ["claude", "claude", "claude", "codex"]
        .into_iter()
        .enumerate()
    {
        let lens = &review.lenses[i].lens;
        let call = call(env.dir.path(), cli, lens);
        let prompt = call["prompt"].as_str().unwrap();
        assert_eq!(Path::new(call["cwd"].as_str().unwrap()), checkout);
        assert!(prompt.contains("GOAL add a widget"), "{lens}");
        assert!(prompt.contains("## Before you judge"), "{lens}");
        assert!(prompt.contains("```markdown\nPLAN step one\n```"), "{lens}");
        assert_eq!(prompt.contains("SMOKE SAW"), lens == "intent", "{lens}");
        let args = call["args"].to_string();
        let flags = match cli {
            "claude" => r#""--model","opus","--tools","Grep,Read""#,
            _ => r#""-m","gpt-5.5""#,
        };
        assert!(args.contains(flags), "{args}");
        assert_eq!(
            cli == "claude",
            args.contains(r#""--output-format","stream-json""#)
        );
        let stored = |field: &str| env.store.get(rows[i][field].as_str().unwrap()).unwrap();
        assert_eq!(stored("prompt_ref"), prompt);
        assert_eq!(
            stored("answer_ref"),
            review.lenses[i].run.as_ref().unwrap().raw
        );
        assert_eq!(rows[i]["evidence_truncated"], false);
        let bin = rows[i]["bin"].as_str().unwrap();
        assert!(bin.ends_with(&format!("/{cli}")), "{bin}");
        assert_eq!(rows[i]["version"], "1 (fake)");
    }
}

/// A lens that exits non-zero, hits a limit, or answers in prose or
/// with a severity the ledger does not know did not run, and says why; a
/// stop still says what it cost; the lens that ran keeps every finding.
#[test]
fn a_lens_with_no_answer_did_not_run() {
    let stopped = json!({"type": "result", "subtype": "error_max_turns", "is_error": true,
        "errors": ["Reached maximum turns (3)"],
        "modelUsage": {"m": {"inputTokens": 1, "outputTokens": 2}}});
    let claude = json!([
        {"when": "LENS correctness", "stderr": "boom", "exit": 3},
        {"when": "LENS design_tests", "stdout": stopped.to_string(), "exit": 1},
        {"when": "LENS intent", "stdout": result(json!({"findings": [found("critical", "c")]}))},
    ]);
    let said = json!({"findings": [found("risk", "a"), found("risk", "a"), found("nit", "b")]});
    let codex = json!([{"when": "LENS codex", "write": {"-o": said.to_string()}}]);
    let (_dir, review, _) = run(claude.clone(), codex, 10);
    let rows: Vec<_> = review.lenses.iter().map(|l| l.row()).collect();
    let ran: Vec<_> = rows.iter().map(|r| json!([r["ran"], r["error"]])).collect();
    let stopped = "the session failed (error_max_turns): Reached maximum turns (3)";
    let want = [
        json!([false, "exit Some(3): boom"]),
        json!([false, stopped]),
        json!([false, r#"unknown severity "critical""#]),
        json!([true, null]),
    ];
    assert_eq!(ran, want);
    assert_eq!(
        (&rows[1]["tokens"]["output"], &rows[0]["findings"]),
        (&json!(2), &json!(0))
    );
    assert!(!review.diff_cut);
    let codex = review.lenses[3].outcome.as_ref().unwrap();
    let titles: Vec<_> = codex.iter().map(|f| f.title.as_str()).collect();
    assert_eq!(titles, ["a", "a", "b"]);

    let prose = json!([{"when": "LENS codex", "write": {"-o": "Looks fine to me."}}]);
    let (_dir, review, _) = run(claude, prose, 10);
    let error = review.lenses[3].outcome.as_ref().unwrap_err();
    assert!(
        error.starts_with("unreadable answer: the last message is not JSON"),
        "{error}"
    );
}

/// The verifier is shown every finding by its key, with the lenses'
/// facts but not the goal, and rules by key; a ruling on a finding it was
/// not shown, or a session that fails, rules on nothing.
#[test]
fn the_verifier_rules_by_key() {
    let said = json!({"findings": [found("risk", "a"), found("nit", "b")]});
    let found = review::findings("correctness", said).unwrap();
    let (a, b) = (&found[0].finding_key, &found[1].finding_key);
    let verify = |run: Value| -> (Env, Lens<Vec<Ruling>>) {
        let env = env(json!([run]), json!([]), 10);
        let pipeline = pipeline();
        let p = review::verifier(&pipeline).unwrap();
        let (dir, facts) = (env.checkout(), &env.facts);
        let v = review::verify(&p, &env.agents(), &dir, facts, &found, &[], &env.store);
        (env, v.unwrap())
    };
    let ruled = json!({"rulings": [
        {"key": a, "verdict": "verified", "why": "it reads past the end"},
        {"key": b, "verdict": "refuted", "why": "the test covers it"},
    ]});
    let answer = |said: Value| json!({"when": "LENS verifier", "stdout": result(said)});
    let (env, v) = verify(answer(ruled.clone()));
    assert_eq!(json!(v.outcome.unwrap()), ruled["rulings"]);
    let call = call(env.dir.path(), "claude", "verifier");
    let prompt = call["prompt"].as_str().unwrap();
    assert!(!prompt.contains("GOAL") && prompt.contains("```diff\n+x\n"));
    // The findings are fenced data, and the harness's line comes last.
    assert!(prompt.contains("```jsonl\n{") && prompt.ends_with("in the schema you were given.\n"));
    let line = format!(r#""key":"{a}","lens":"correctness","line":null,"path":"src/a.rs""#);
    assert!(prompt.contains(&line), "{prompt}");
    // The schema names the keys it may rule on, and no other.
    let schema: Value = serde_json::from_str(call["args"][6].as_str().unwrap()).unwrap();
    let mut keys = [a, b];
    keys.sort();
    assert_eq!(
        schema["properties"]["rulings"]["items"]["properties"]["key"]["enum"],
        json!(keys)
    );

    let stray = json!({"rulings": [{"key": "correctness-0", "verdict": "verified", "why": "w"}]});
    let error = verify(answer(stray)).1.outcome.unwrap_err();
    assert!(
        error.starts_with(r#"a ruling on "correctness-0""#),
        "{error}"
    );
    // A nit does not block, so there is nothing to rule unproven.
    let nit = json!({"rulings": [{"key": b, "verdict": "unproven", "why": "no run"}]});
    let error = verify(answer(nit)).1.outcome.unwrap_err();
    assert!(error.starts_with(&format!("a ruling on {b:?}")), "{error}");
    let blank = json!({"rulings": [{"key": a, "verdict": "verified", "why": " "}]});
    let error = verify(answer(blank)).1.outcome.unwrap_err();
    assert!(
        error.starts_with("not a verifier answer: no why"),
        "{error}"
    );
    let failed = verify(json!({"when": "LENS verifier", "exit": 2})).1;
    assert_eq!(failed.row()["ran"], false);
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
    // Stamped lean1, as these tests were written under: lean2 refuses a lane's dispute.
    let claim = ClaimInput {
        pipeline: Some("lean1".into()),
        ..ClaimInput::default()
    };
    ledger
        .work_claim(&me, 1, &claim, None, false)
        .unwrap()
        .unwrap();
    ledger
}

/// The review of lane 1's commit, by `pipeline`.
fn input(pipeline: &Pipeline) -> RunInput {
    RunInput {
        work: 1,
        check: "review".into(),
        head: "2".repeat(40),
        tree: "3".repeat(40),
        profile: Some(pipeline.hash.clone()),
        bin: "chaperone".into(),
        version: "0".into(),
        ..RunInput::default()
    }
}

/// `check run review` as the CLI runs it, started by the lane's own
/// session: [`review::replay`], then [`review::record`].
fn record(env: &Env, ledger: &Ledger) -> Result<Recorded, Refusal> {
    reviewed(env, ledger, &env.facts.head, &"3".repeat(40))
}

/// [`record`] on lane 1's commit `head` of `tree`.
fn reviewed(env: &Env, ledger: &Ledger, head: &str, tree: &str) -> Result<Recorded, Refusal> {
    reviewed_on(env, ledger, &pipeline(), head, tree)
}

/// [`reviewed`] under `pipeline`.
fn reviewed_on(
    env: &Env,
    ledger: &Ledger,
    pipeline: &Pipeline,
    head: &str,
    tree: &str,
) -> Result<Recorded, Refusal> {
    let plan = review::plan(pipeline).unwrap();
    let (dir, agents, me) = (env.checkout(), env.agents(), lane_session());
    let mut input = RunInput {
        head: head.into(),
        tree: tree.into(),
        ..input(pipeline)
    };
    if let Some(stored) = review::replay(ledger, &me, &mut input, &plan).unwrap()? {
        return Ok(stored);
    }
    let got = review::record(
        ledger, &me, input, &plan, &agents, &dir, &env.facts, &env.store,
    );
    got.unwrap()
}

/// Sessions started so far, by both CLIs.
fn calls(env: &Env) -> usize {
    let log = |cli: &str| std::fs::read_to_string(env.dir.path().join(format!("{cli}.log")));
    ["claude", "codex"]
        .map(|c| log(c).unwrap_or_default().lines().count())
        .iter()
        .sum()
}

/// The lane's findings that still block, as (title, status).
fn blocking(ledger: &Ledger) -> Vec<(String, String)> {
    let found = ledger.blocking_findings(1).unwrap();
    found.into_iter().map(|f| (f.title, f.status)).collect()
}

/// Scripts where correctness finds a, b and c, and the verifier (whose
/// answer is `verifier`) is shown them; the other lenses find nothing.
fn scripts(verifier: impl Fn(&str, &str) -> Value) -> (Value, Value) {
    let said = json!({"findings": [found("risk", "a"), found("blocker", "b"), found("risk", "c")]});
    let keys = review::findings("correctness", said.clone()).unwrap();
    let (a, b) = (&keys[0].finding_key, &keys[1].finding_key);
    let none = json!({"findings": []});
    let ran = |lens: &str, said: &Value| json!({"when": format!("LENS {lens}"), "stdout": session(lens, said.clone())});
    let claude = json!([
        ran("correctness", &said),
        ran("design_tests", &none),
        ran("intent", &none),
        verifier(a, b)
    ]);
    let codex = json!([{"when": "LENS codex", "write": {"-o": none.to_string()}}]);
    (claude, codex)
}

fn rules(a: &str, b: &str) -> Value {
    let rulings = json!({"rulings": [
        {"key": a, "verdict": "verified", "why": "it reads past the end"},
        {"key": b, "verdict": "refuted", "why": "the test covers it"},
    ]});
    json!({"when": "LENS verifier", "stdout": session("verifier", rulings)})
}

/// One review event with every lens's row and the findings; the verifier,
/// run from the lane's own session, verifies a and refutes b, and c it
/// does not rule on stays open; each session's cost is a usage row. The
/// same commit again replays and starts no session.
#[test]
fn a_review_is_recorded_then_ruled() {
    let (claude, codex) = scripts(rules);
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let first = record(&env, &ledger).unwrap();
    let p = &first.payload;
    assert_eq!(
        (p.check.as_deref(), &p.rest["complete"]),
        (Some("review"), &json!(true))
    );
    let ran: Vec<_> = p.rest["lenses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| &l["ran"])
        .collect();
    assert_eq!(ran, [true; 4]);
    assert_eq!(p.rest["verifier"]["rulings"].as_array().unwrap().len(), 2);
    assert!(matches!(&p.findings, Some(Findings::List(l)) if l.len() == 3));
    let want = [("a", "verified"), ("c", "open")].map(|(t, s)| (t.to_string(), s.to_string()));
    assert_eq!(blocking(&ledger), want);
    let usage = ledger.usage_get(1).unwrap().unwrap();
    // Three Claude lenses and the verifier; Codex left no session id.
    assert_eq!(usage["totals"]["harness"]["messages"], 4);

    let before = calls(&env);
    let again = record(&env, &ledger).unwrap();
    assert_eq!((again.replayed, again.event_id), (true, first.event_id));
    assert_eq!(calls(&env), before);
}

/// A risk the verifier rules unproven is written as a question with its
/// lens's severity and the why, moves no status and does not block; the
/// proven risk a and the unruled blocker b still do.
#[test]
fn an_unproven_risk_does_not_block() {
    let (claude, codex) = scripts(|a, _| {
        let c = review::findings("correctness", json!({"findings": [found("risk", "c")]}));
        let c = &c.unwrap()[0].finding_key;
        let rulings = json!({"rulings": [
            {"key": a, "verdict": "verified", "why": "src/a.rs:3 reads past the end"},
            {"key": c, "verdict": "unproven", "why": "no run and no cited line"},
        ]});
        json!({"when": "LENS verifier", "stdout": session("verifier", rulings)})
    });
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let p = record(&env, &ledger).unwrap().payload;
    let want = [("a", "verified"), ("b", "open")].map(|(t, s)| (t.to_string(), s.to_string()));
    assert_eq!(blocking(&ledger), want);
    let Some(Findings::List(list)) = &p.findings else {
        panic!("no findings");
    };
    let c = list.iter().find(|f| f.title == "c").unwrap();
    assert_eq!(
        (
            c.severity.as_str(),
            &c.rest["raised_as"],
            &c.rest["unproven"]
        ),
        (
            "question",
            &json!("risk"),
            &json!("no run and no cited line")
        )
    );
    let a = list.iter().find(|f| f.title == "a").unwrap();
    assert!(a.severity == "risk" && !a.rest.contains_key("raised_as"));
}

/// A verifier that fails rules on nothing: every finding stays open and
/// the review is not complete, so the same commit runs again, up to the
/// pipeline's `review_attempts`; past it the run is refused and starts
/// nothing until the owner's `attempts_waiver` on that commit.
#[test]
fn a_verifier_that_fails_leaves_findings_open() {
    let (claude, codex) = scripts(|_, _| json!({"when": "LENS verifier", "exit": 2}));
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let first = record(&env, &ledger).unwrap();
    assert_eq!(first.payload.rest["complete"], false);
    assert_eq!(first.payload.rest["verifier"]["ran"], false);
    let open = ["a", "b", "c"].map(|t| (t.to_string(), "open".to_string()));
    assert_eq!(blocking(&ledger)[..3], open);
    let again = record(&env, &ledger).unwrap();
    assert!(!again.replayed && again.event_id > first.event_id);
    let before = calls(&env);
    let Refusal::InvalidInput(said) = record(&env, &ledger).unwrap_err() else {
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
        ledger.limit_waive(who, 1, head, ATTEMPTS_WAIVER, None, "capped on cache reads")
    };
    let Err(Refusal::InvalidInput(said)) = waive(&lane_session(), &head).unwrap() else {
        panic!("the lane waived its own attempts");
    };
    assert!(said.contains("has held lane 1"), "{said}");
    waive(&owner, &"4".repeat(40)).unwrap().unwrap();
    assert!(record(&env, &ledger).is_err());
    assert_eq!(calls(&env), before);
    waive(&owner, &head).unwrap().unwrap();
    let third = record(&env, &ledger).unwrap();
    assert!(third.event_id > again.event_id && calls(&env) > before);
}

/// One lens that stops on a limit makes the review not complete, and
/// the other lenses' findings are all in the event, ruled on; the stopped
/// session's cost is still a usage row.
#[test]
fn one_lens_failing_keeps_the_others_findings() {
    let (mut claude, codex) = scripts(rules);
    let stopped = json!({"type": "result", "subtype": "error_max_turns", "is_error": true,
        "session_id": "d", "errors": ["Reached maximum turns (3)"],
        "modelUsage": {"m": {"outputTokens": 4}}});
    claude[1] = json!({"when": "LENS design_tests", "stdout": stopped.to_string(), "exit": 1});
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let p = record(&env, &ledger).unwrap().payload;
    assert_eq!(
        (&p.rest["complete"], &p.rest["lenses"][1]["ran"]),
        (&json!(false), &json!(false))
    );
    assert!(matches!(&p.findings, Some(Findings::List(l)) if l.len() == 3));
    let want = [("a", "verified"), ("c", "open")].map(|(t, s)| (t.to_string(), s.to_string()));
    assert_eq!(blocking(&ledger), want);
    let usage = ledger.usage_get(1).unwrap().unwrap();
    let stopped = usage["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == "d");
    assert_eq!(stopped.unwrap()["output"], 4);
}

/// A review where no lens found anything starts no verifier session and
/// is complete.
#[test]
fn no_findings_start_no_verifier() {
    let (mut claude, codex) = scripts(rules);
    let none = json!({"findings": []});
    claude[0] = json!({"when": "LENS correctness", "stdout": session("correctness", none)});
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let p = record(&env, &ledger).unwrap().payload;
    assert_eq!(
        (&p.rest["complete"], &p.rest["verifier"]),
        (&json!(true), &Value::Null)
    );
    // Three Claude lenses and Codex: no fifth session.
    assert_eq!(calls(&env), 4);
}

/// [`PIPELINE`] with Codex on a timeout of limit `timeout`, falling back
/// to Claude on `sonnet`.
fn falls_back(timeout: &str) -> Pipeline {
    Pipeline::load_with_prompts(&fallback_src(timeout), PROMPTS).unwrap()
}

/// [`falls_back`]'s document.
fn fallback_src(timeout: &str) -> String {
    let second = r#"runners.second = { cli = "codex", model = "gpt-5.5", tokens_limit = "tokens", timeout_limit = "timeout" }"#;
    let to = format!(
        "{}, fallback = \"backup\" }}\nrunners.backup = {{ cli = \"claude\", model = \"sonnet\", \
         tokens_limit = \"tokens\", timeout_limit = \"timeout\" }}",
        second.replace(r#""timeout" }"#, &format!("{timeout:?}"))
    );
    let src = PIPELINE.replace(second, &to);
    src.replace(
        "dispute_attempts = 2 }",
        "dispute_attempts = 2, short = 1 }",
    )
}

/// A fallback is another runner with none of its own, and a Claude one
/// names a model, or the pipeline does not load or cannot review.
#[test]
fn a_fallback_is_checked_when_loaded() {
    let src = fallback_src("timeout");
    let load = |from: &str, to: &str| {
        let edited = src.replacen(from, to, 1);
        assert_ne!(edited, src, "{from}");
        Pipeline::load_with_prompts(&edited, PROMPTS)
    };
    let to = r#"fallback = "backup""#;
    for bad in ["nobody", "second"] {
        let e = load(to, &format!("fallback = {bad:?}"))
            .unwrap_err()
            .to_string();
        let want =
            format!("runner second: fallback {bad} is not another runner without a fallback");
        assert_eq!(e, want);
    }
    let chain = load(
        "runners.backup = { ",
        r#"runners.backup = { fallback = "second", "#,
    );
    let e = chain.unwrap_err().to_string();
    assert_eq!(
        e,
        "runner backup: fallback second is not another runner without a fallback"
    );
    let no_model = load(r#"model = "sonnet", "#, "").unwrap();
    let e = review::lenses(&no_model).unwrap_err();
    assert_eq!(e, "check review_codex: runner backup names no model");
}

/// A failed Codex turn falls back too, and its run still counts: a usage
/// row for its thread, and its transcript kept as `fallback_answer_ref`.
#[test]
fn a_failed_codex_turn_falls_back_and_still_counts() {
    let failed = concat!(
        r#"{"type":"thread.started","thread_id":"t1"}"#,
        "\n",
        r#"{"type":"turn.failed","error":{"message":"login expired"}}"#
    );
    let codex = json!([{"when": "LENS codex", "stdout": failed, "exit": 1}]);
    let none = json!({"findings": []});
    let backup = json!({"when": "LENS codex", "stdout": session("backup", none)});
    let env = env(quiet(backup), codex, 10);
    let (p, row) = review_with(&env, &falls_back("timeout"), Ok(&env.codex));
    assert_eq!(
        (&p["complete"], &row["runner"]),
        (&json!(true), &json!("backup"))
    );
    let error = "the session failed (turn.failed): login expired";
    assert_eq!(row["fallback_error"], error);
    let kept = env.store.get(row["fallback_answer_ref"].as_str().unwrap());
    assert!(kept.unwrap().contains("login expired"));
    let ledger = Ledger::open_and_migrate(&env.dir.path().join("ledger.db")).unwrap();
    let usage = ledger.usage_get(1).unwrap().unwrap();
    let sources = usage["sources"].as_array().unwrap();
    let codex = sources.iter().find(|s| s["session_id"] == "t1").unwrap();
    assert_eq!(codex["cli"], "codex", "{codex}");
}

/// Lane 1's review by `pipeline` with Codex as `codex`: its payload and the
/// codex row.
fn review_with(env: &Env, pipeline: &Pipeline, codex: Result<&Agent, &str>) -> (Value, Value) {
    let ledger = ledger(env);
    let plan = review::plan(pipeline).unwrap();
    let agents = Agents {
        claude: Ok(&env.claude),
        codex,
    };
    let (me, dir) = (lane_session(), env.checkout());
    let got = review::record(
        &ledger,
        &me,
        input(pipeline),
        &plan,
        &agents,
        &dir,
        &env.facts,
        &env.store,
    );
    let p = json!(got.unwrap().unwrap().payload);
    let row = p["lenses"][3].clone();
    (p, row)
}

/// Claude finding nothing as every lens, then `codex`: the run that answers
/// the Codex lens's prompt.
fn quiet(codex: Value) -> Value {
    let none = json!({"findings": []});
    let ran =
        |lens: &str| json!({"when": format!("LENS {lens}"), "stdout": session(lens, none.clone())});
    json!([
        ran("correctness"),
        ran("design_tests"),
        ran("intent"),
        codex
    ])
}

/// Codex that cannot start, or that exits non-zero (an expired login
/// arrives that way), falls back to its fallback runner: the review is
/// complete, and the row names the runner that answered and the one that
/// was down, with its error.
#[test]
fn a_codex_lens_that_cannot_start_falls_back() {
    let none = json!({"findings": []});
    let backup = json!({"when": "LENS codex", "stdout": session("backup", none)});
    let crash = json!([{"when": "LENS codex", "stderr": "not logged in", "exit": 1}]);
    let pipeline = falls_back("timeout");
    for (codex, down) in [
        (
            Err("could not start codex: gone"),
            "could not start codex: gone",
        ),
        (Ok(()), "exit Some(1): not logged in"),
    ] {
        let env = env(quiet(backup.clone()), crash.clone(), 10);
        let codex = codex.map(|()| &env.codex);
        let (p, row) = review_with(&env, &pipeline, codex);
        assert_eq!(p["complete"], true);
        let fell = json!([
            row["ran"],
            row["runner"],
            row["model"],
            row["fallback_from"],
            row["fallback_error"]
        ]);
        assert_eq!(fell, json!([true, "backup", "sonnet", "second", down]));
        let call = call(env.dir.path(), "claude", "codex");
        assert!(call["args"].to_string().contains(r#""--model","sonnet""#));
        // The other lenses name no fallback.
        assert!(p["lenses"][0].get("fallback_from").is_none());
    }
}

/// Codex down and its fallback failing too: the review is not complete.
#[test]
fn both_engines_down_is_an_incomplete_review() {
    let fails = json!({"when": "LENS codex", "stderr": "boom", "exit": 3});
    let env = env(quiet(fails), json!([]), 10);
    let (p, row) = review_with(
        &env,
        &falls_back("timeout"),
        Err("could not start codex: gone"),
    );
    assert_eq!(p["complete"], false);
    let fell = json!([row["ran"], row["error"], row["fallback_from"]]);
    assert_eq!(fell, json!([false, "exit Some(3): boom", "second"]));
}

/// A Codex lens that times out does not fall back: it did not run, and
/// Claude is never asked its prompt.
#[test]
fn a_codex_timeout_does_not_fall_back() {
    let slow = json!([{"when": "LENS codex", "sleep_ms": 3000, "write": {"-o": "{}"}}]);
    let env = env(quiet(json!({"when": "never"})), slow, 10);
    let (p, row) = review_with(&env, &falls_back("short"), Ok(&env.codex));
    assert_eq!(p["complete"], false);
    let ran = json!([row["ran"], row["error"], row["runner"]]);
    assert_eq!(ran, json!([false, "timed out", "second"]));
    assert!(row.get("fallback_from").is_none(), "{row}");
    let log = std::fs::read_to_string(env.dir.path().join("claude.log")).unwrap();
    assert!(!log.contains("LENS codex"));
}

/// A crash after the review event and before its rulings: the next run
/// writes them from the event, and starts no session.
#[test]
fn a_crash_before_the_rulings_is_finished_by_a_rerun() {
    let (claude, codex) = scripts(rules);
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let pipeline = pipeline();
    let plan = review::plan(&pipeline).unwrap();
    let (dir, agents, me) = (env.checkout(), env.agents(), lane_session());
    let run = review::run(
        &plan.lenses,
        true,
        true,
        &agents,
        &dir,
        &env.facts,
        &env.store,
    )
    .unwrap();
    let found: Vec<_> = run.found().cloned().collect();
    let verified = review::verify(
        plan.verifier.as_ref().unwrap(),
        &agents,
        &dir,
        &env.facts,
        &found,
        &[],
        &env.store,
    );
    let verified = verified.unwrap();
    let input = input(&pipeline);
    let written = review::finish(&ledger, &me, input, &env.facts, &run, Some(&verified));
    let written = written.unwrap().unwrap();
    assert_eq!(blocking(&ledger).len(), 3);

    let before = calls(&env);
    let again = record(&env, &ledger).unwrap();
    assert_eq!((again.replayed, again.event_id), (true, written.event_id));
    let want = [("a", "verified"), ("c", "open")].map(|(t, s)| (t.to_string(), s.to_string()));
    assert_eq!(blocking(&ledger), want);
    assert_eq!(calls(&env), before);
}

/// The next tree's verifier is shown the earlier review's findings that
/// still block, by that review, and its `fixed` ruling settles one; the
/// one it leaves still blocks. Once the owner waives that one, no earlier
/// finding is left to rule fixed, so a review that finds nothing starts no
/// verifier.
#[test]
fn the_verifier_rules_an_earlier_finding_fixed() {
    let (claude, codex) = scripts(rules);
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let first = record(&env, &ledger).unwrap().event_id;
    let said = json!({"findings": [found("risk", "a"), found("blocker", "b"), found("risk", "c")]});
    let keys = review::findings("correctness", said).unwrap();
    let earlier = |i: usize| format!("{first}/{}", keys[i].finding_key);
    let none = json!({"findings": []});
    let lens = |l: &str| json!({"when": format!("LENS {l}"), "stdout": session(l, none.clone())});
    let fixed = json!({"rulings": [
        {"key": earlier(0), "verdict": "fixed", "why": "src/a.rs:3 now stops at the end"}]});
    let verifier = json!({"when": "LENS verifier", "stdout": session("verifier", fixed)});
    let runs = [
        lens("correctness"),
        lens("design_tests"),
        lens("intent"),
        verifier,
    ];
    rescript(&env, "claude", json!(runs));
    let codex = json!([{"when": "LENS codex", "write": {"-o": none.to_string()}}]);
    rescript(&env, "codex", codex);
    let head = "4".repeat(40);
    reviewed(&env, &ledger, &head, &"5".repeat(40)).unwrap();
    let log = std::fs::read_to_string(env.dir.path().join("claude.log")).unwrap();
    let call: Value = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .rfind(|c: &Value| c["prompt"].as_str().unwrap().starts_with("LENS verifier"))
        .unwrap();
    let schema: Value = serde_json::from_str(call["args"][6].as_str().unwrap()).unwrap();
    let mut shown = [earlier(0), earlier(2)];
    shown.sort();
    let rulings = &schema["properties"]["rulings"]["items"]["properties"];
    assert_eq!(rulings["key"]["enum"], json!(shown));
    assert_eq!(blocking(&ledger), [("c".to_string(), "open".to_string())]);
    let c = ledger.blocking_findings(1).unwrap().remove(0);
    mv(&ledger, &owner(), &c, "waived");
    let before = calls(&env);
    let p = reviewed(&env, &ledger, &"6".repeat(40), &"7".repeat(40)).unwrap();
    assert_eq!(p.payload.rest["verifier"], Value::Null);
    assert_eq!(calls(&env), before + 4);
}

/// Every lens is shown the earlier review's findings with their status
/// and reason, and the verifier rules a reworded repeat of one the owner
/// waived `same`: it is written as a question with `same_as` and does not
/// block. A refuted earlier one is no `same_as` it may name.
#[test]
fn a_repeat_of_a_waived_finding_is_marked_same_and_does_not_block() {
    let (claude, codex) = scripts(rules);
    let mut env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let first = record(&env, &ledger).unwrap().event_id;
    let a = ledger.blocking_findings(1).unwrap().remove(0);
    mv(&ledger, &owner(), &a, "waived");
    let earlier = |key: &str| format!("{first}/{key}");
    let again = json!({"findings": [found("risk", "a, reworded")]});
    let key = review::findings("correctness", again.clone()).unwrap()[0]
        .finding_key
        .clone();
    let same = json!({"rulings": [{"key": key, "verdict": "same",
        "same_as": earlier(&a.finding_key), "why": "the same read past the end of src/a.rs"}]});
    let none = json!({"findings": []});
    let ran = |l: &str, said: &Value| json!({"when": format!("LENS {l}"), "stdout": session(l, said.clone())});
    let runs = [
        ran("correctness", &again),
        ran("design_tests", &none),
        ran("intent", &none),
        ran("verifier", &same),
    ];
    rescript(&env, "claude", json!(runs));
    let codex = json!([{"when": "LENS codex", "write": {"-o": none.to_string()}}]);
    rescript(&env, "codex", codex);
    env.facts.plan = review::earlier_section(&review::earlier(&ledger, 1).unwrap());
    let p = reviewed(&env, &ledger, &"4".repeat(40), &"5".repeat(40))
        .unwrap()
        .payload;

    let log = std::fs::read_to_string(env.dir.path().join("claude.log")).unwrap();
    let last = |lens: &str| -> Value {
        let mut calls = log
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap());
        calls
            .rfind(|c| c["prompt"].as_str().unwrap().starts_with(lens))
            .unwrap()
    };
    let prompt = last("LENS correctness")["prompt"].clone();
    let prompt = prompt.as_str().unwrap();
    assert!(prompt.contains("earlier review findings"), "{prompt}");
    assert!(prompt.contains(r#""reason":"said so","severity":"risk","status":"waived""#));
    assert!(prompt.contains(r#""waiver":"disproved""#), "{prompt}");
    let Some(Findings::List(found)) = &p.findings else {
        panic!("{p:?}")
    };
    let (f, to) = (&found[0], earlier(&a.finding_key));
    let got = json!([f.severity, f.rest["raised_as"], f.rest["same_as"]]);
    assert_eq!(got, json!(["question", "risk", to]));
    // Only c, open from the first review, still blocks.
    assert_eq!(blocking(&ledger), [("c".to_string(), "open".to_string())]);
    let call = last("LENS verifier");
    let schema: Value = serde_json::from_str(call["args"][6].as_str().unwrap()).unwrap();
    let ruling = &schema["properties"]["rulings"]["items"]["properties"];
    let c = &ledger.blocking_findings(1).unwrap()[0].finding_key;
    let mut settled = [earlier(&a.finding_key), earlier(c)];
    settled.sort();
    assert_eq!(ruling["same_as"]["enum"], json!(settled));

    // Refused, so ruling nothing: `same` as a refuted one, as one that does
    // not block, `same_as` on another verdict, and `same` as one the same
    // answer rules fixed. Allowed: `same` as a disputed one, which blocks.
    let b = keys_of(&ledger, "b");
    let found = review::findings("correctness", again).unwrap();
    let mut earlier_now = review::earlier(&ledger, 1).unwrap();
    let like_c = |key: &str, status: &str, blocks: bool| {
        let mut f = earlier_now.iter().find(|f| f.title == "c").unwrap().clone();
        f.finding_key = key.into();
        f.rest.extend([
            ("status".into(), json!(status)),
            ("blocks".into(), json!(blocks)),
        ]);
        f
    };
    let mut waived_nit = like_c("9/waived-nit", "waived", false);
    waived_nit.severity = "nit".into();
    let more = [
        like_c("9/nit", "open", false),
        like_c("9/disputed", "disputed", true),
        waived_nit,
    ];
    earlier_now.extend(more);
    let pipeline = pipeline();
    let plan = review::plan(&pipeline).unwrap();
    let r = |verdict: &str, to: &str| json!({"key": key, "verdict": verdict, "same_as": to, "why": "w"});
    let fixed = |k: &str| json!({"key": k, "verdict": "fixed", "why": "w"});
    for (rulings, ok) in [
        (json!([r("same", "9/disputed")]), true),
        (json!([r("same", "9/nit")]), false),
        (json!([r("same", "9/waived-nit")]), false),
        (json!([fixed("9/disputed")]), false),
        (json!([r("same", &b)]), false),
        (
            json!([{"key": earlier(c), "verdict": "same",
                "same_as": earlier(&a.finding_key), "why": "w"}]),
            false,
        ),
        (json!([r("verified", &earlier(&a.finding_key))]), false),
        (json!([r("same", &earlier(c)), fixed(&earlier(c))]), false),
    ] {
        let said = session("verifier", json!({"rulings": rulings}));
        rescript(
            &env,
            "claude",
            json!([{"when": "LENS verifier", "stdout": said}]),
        );
        let (dir, agents) = (env.checkout(), env.agents());
        let v = review::verify(
            plan.verifier.as_ref().unwrap(),
            &agents,
            &dir,
            &env.facts,
            &found,
            &earlier_now,
            &env.store,
        );
        assert_eq!(v.unwrap().outcome.is_ok(), ok, "{rulings}");
    }
}

/// Lane 57's order: a risk ruled `unproven` (a question that blocks
/// nothing) beside a verified blocker, then the same point raised again.
/// `same` is offered, as the blocker settles, but the unproven one settles
/// nothing and is no `same_as`: the repeat is ruled on its own and,
/// verified, blocks.
#[test]
fn a_repeat_of_an_unproven_finding_is_ruled_on_its_own() {
    let none = json!({"findings": []});
    let ran = |l: &str, said: &Value| json!({"when": format!("LENS {l}"), "stdout": session(l, said.clone())});
    let review = |said: Value, verdicts: &[&str]| {
        let keys = review::findings("correctness", said.clone()).unwrap();
        let rulings: Vec<_> = keys
            .iter()
            .zip(verdicts)
            .map(|(f, v)| json!({"key": f.finding_key, "verdict": v, "why": "w"}))
            .collect();
        let claude = json!([
            ran("correctness", &said),
            ran("design_tests", &none),
            ran("intent", &none),
            ran("verifier", &json!({"rulings": rulings})),
        ]);
        let codex = json!([{"when": "LENS codex", "write": {"-o": none.to_string()}}]);
        (claude, codex)
    };
    let first = json!({"findings": [found("blocker", "b"), found("risk", "c")]});
    let (claude, codex) = review(first, &["verified", "unproven"]);
    let mut env = env(claude, codex, 10);
    let ledger = ledger(&env);
    record(&env, &ledger).unwrap();
    let b = keys_of(&ledger, "b");

    let again = json!({"findings": [found("risk", "c, again")]});
    let (claude, codex) = review(again, &["verified"]);
    rescript(&env, "claude", claude);
    rescript(&env, "codex", codex);
    env.facts.plan = review::earlier_section(&review::earlier(&ledger, 1).unwrap());
    let p = reviewed(&env, &ledger, &"4".repeat(40), &"5".repeat(40))
        .unwrap()
        .payload;
    let log = std::fs::read_to_string(env.dir.path().join("claude.log")).unwrap();
    let call: Value = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .rfind(|c: &Value| c["prompt"].as_str().unwrap().starts_with("LENS verifier"))
        .unwrap();
    let schema: Value = serde_json::from_str(call["args"][6].as_str().unwrap()).unwrap();
    let ruling = &schema["properties"]["rulings"]["items"]["properties"];
    assert!(
        ruling["verdict"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("same"))
    );
    assert_eq!(ruling["same_as"]["enum"], json!([b]));
    let Some(Findings::List(found)) = &p.findings else {
        panic!("{p:?}")
    };
    let f = &found[0];
    assert_eq!((&*f.severity, f.rest.get("same_as")), ("risk", None));
    let want = [("b", "verified"), ("c, again", "verified")];
    assert_eq!(
        blocking(&ledger),
        want.map(|(t, s)| (t.to_string(), s.to_string()))
    );
}

/// The `<review>/<key>` of lane 1's earlier finding titled `title`.
fn keys_of(ledger: &Ledger, title: &str) -> String {
    let found = review::earlier(ledger, 1).unwrap();
    found
        .into_iter()
        .find(|f| f.title == title)
        .unwrap()
        .finding_key
}

/// The fake `cli`'s script, replaced.
fn rescript(env: &Env, cli: &str, runs: Value) {
    let script = json!({"version": "1 (fake)", "runs": runs}).to_string();
    std::fs::write(env.dir.path().join(format!("{cli}.json")), script).unwrap();
}

fn says(decision: &str) -> Value {
    let said = json!({"decision": decision, "why": "because", "proven": ["p"], "not_proven": []});
    json!([{"when": "LENS verdict", "stdout": session("v", said)}])
}

/// The harness's `checks` on lane 1's commit `head` of `tree`, as `check
/// run` records them from the lane's own session: a diff, passing tests,
/// and a complete review with one blocker.
fn measured(ledger: &Ledger, head: &str, tree: &str, checks: &[&str]) {
    for &check in checks {
        let mut input = RunInput {
            check: check.into(),
            head: head.into(),
            tree: tree.into(),
            ..input(&pipeline())
        };
        input.fields = match check {
            "diff" => json!({"files": 1, "added": 3, "removed": 1, "code_lines": 4}),
            "tests" => json!({"result": "pass", "commands": [{"argv": ["t"], "exit": 0, "ms": 9}]}),
            _ => json!({"complete": true}),
        }
        .as_object()
        .unwrap()
        .clone();
        if check == "review" {
            let said = json!({"findings": [found("blocker", "BLOCKER")]});
            let list = review::findings("correctness", said).unwrap();
            input.findings = Some(Findings::List(list));
        }
        ledger.check_run(&lane_session(), &input).unwrap().unwrap();
    }
}

/// `check run verdict` on lane 1's `head` of `tree`, as the CLI runs it
/// from the lane's own session: the harness's facts, [`verdict::replay`],
/// then [`verdict::record`].
fn judge(env: &Env, ledger: &Ledger, head: &str, tree: &str) -> Recorded {
    judge_with(env, ledger, head, tree, false)
}

/// [`judge`] with whether the base profile declares a smoke.
fn judge_with(env: &Env, ledger: &Ledger, head: &str, tree: &str, smoke: bool) -> Recorded {
    let pipeline = pipeline();
    let (p, attempts) = verdict::plan(&pipeline).unwrap();
    let me = lane_session();
    let harness = verdict::harness(ledger, &env.store, 1, head, &pipeline.hash, smoke, true);
    let harness = harness.unwrap().unwrap();
    let mut input = RunInput {
        head: head.into(),
        tree: tree.into(),
        ..input(&pipeline)
    };
    let key = (&*pipeline.hash, attempts);
    let stored = verdict::replay(ledger, &me, &mut input, key, &harness);
    if let Some(r) = stored.unwrap().unwrap() {
        return r;
    }
    let item = ledger.work_get(1, &ledger.now().unwrap()).unwrap().unwrap();
    let file = ChangedFile {
        path: "src/a.rs".into(),
        added: Some(1),
        removed: Some(0),
        untracked: false,
    };
    let facts = Facts {
        base: "1".repeat(40),
        head: head.into(),
        files: vec![file],
        diff: "+x\n".into(),
        goal: review::goal(ledger, &item).unwrap(),
        plan_text: None,
        smoke: Value::Null,
        plan: String::new(),
        code_lines: None,
        assets: Vec::new(),
        over_cap: None,
        since: None,
        cases: String::new(),
        test_bar: None,
        stack: None,
        notes: None,
        max_nits: None,
        skipped: Vec::new(),
    };
    let (dir, agents) = (env.checkout(), env.agents());
    let got = verdict::record(
        ledger, &me, input, &p, &agents, &dir, &facts, &harness, &env.store,
    );
    got.unwrap().unwrap()
}

/// The verdict is told the goal, the change and the harness's own results
/// (tests, review, the finding that blocks), never the lane's summary,
/// merge case or what to look at; it is recorded from the lane's own
/// session as the harness's `merge_verdict`, naming the events it read,
/// the agent and both evidence files, and its cost is a usage row.
#[test]
fn the_verdict_judges_from_the_harness_facts() {
    let env = env(says("yes"), json!([]), 10);
    let ledger = ledger(&env);
    let brief = Brief {
        goal: "GOAL ship it".into(),
        merge_case: "MERGE".into(),
        look_at: vec![LookAt {
            path: "LOOK".into(),
            ..LookAt::default()
        }],
        ..Brief::default()
    };
    let handoff = HandoffInput {
        summary: "SUMMARY".into(),
        brief: Some(brief),
        ..HandoffInput::default()
    };
    let me = lane_session();
    let done = ledger.work_handoff(&me, 1, &handoff, None, None, false);
    done.unwrap().unwrap();
    let (head, tree) = ("2".repeat(40), "3".repeat(40));
    measured(&ledger, &head, &tree, &["diff", "tests", "review"]);
    let p = judge(&env, &ledger, &head, &tree).payload;
    let got = (
        p.check.as_deref(),
        p.outcome.as_deref(),
        &p.rest["decision"],
    );
    assert_eq!(got, (Some("merge_verdict"), Some("ran"), &json!("yes")));
    assert_eq!(p.rest["producer"]["kind"], "harness");
    assert_eq!(p.rest["facts"], json!({"diff": 4, "tests": 5, "review": 6}));
    assert_eq!(p.rest["facts_sha256"].as_str().unwrap().len(), 64);
    let row = &p.rest["session"];
    assert!(row["bin"].as_str().unwrap().ends_with("/claude"));
    assert_eq!(
        (&row["version"], &row["ran"]),
        (&json!("1 (fake)"), &json!(true))
    );

    let call = call(env.dir.path(), "claude", "verdict");
    let prompt = call["prompt"].as_str().unwrap();
    assert_eq!(
        env.store.get(row["prompt_ref"].as_str().unwrap()).unwrap(),
        prompt
    );
    for said in [
        "GOAL ship it",
        "```diff\n+x\n",
        "\"result\": \"pass\"",
        "BLOCKER",
        "\"lane_claim\": null",
    ] {
        assert!(prompt.contains(said), "{said}: {prompt}");
    }
    for unsaid in ["SUMMARY", "MERGE", "LOOK"] {
        assert!(!prompt.contains(unsaid), "{unsaid}: {prompt}");
    }
    assert!(prompt.ends_with("in the schema you were given.\n"));
    let usage = ledger.usage_get(1).unwrap().unwrap();
    assert_eq!(usage["totals"]["harness"]["messages"], 1);
}

/// A NO stands for its tree: the same tree replays it whatever the model
/// would say now, and an amend that keeps the tree (its tests and review
/// run again) carries it to the new commit. Only a change in the harness's
/// facts, here the owner waiving the blocker, or a new tree starts a
/// session.
#[test]
fn a_no_stands_for_its_tree() {
    let env = env(says("no"), json!([]), 10);
    let ledger = ledger(&env);
    let (h1, h2, h3) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
    let (t1, t2) = ("d".repeat(40), "e".repeat(40));
    let all = ["diff", "tests", "review"];
    measured(&ledger, &h1, &t1, &all);
    let no = judge(&env, &ledger, &h1, &t1);
    let decided = |r: &Recorded| r.payload.rest["decision"].as_str().map(String::from);
    assert_eq!((decided(&no), calls(&env)), (Some("no".into()), 1));
    rescript(&env, "claude", says("yes"));
    let again = judge(&env, &ledger, &h1, &t1);
    assert_eq!((again.replayed, again.event_id), (true, no.event_id));

    measured(&ledger, &h2, &t1, &all);
    let carried = judge(&env, &ledger, &h2, &t1);
    let p = &carried.payload;
    assert!(!carried.replayed && carried.event_id > no.event_id);
    assert_eq!(
        (p.head_sha.as_deref(), decided(&carried)),
        (Some(&*h2), Some("no".into()))
    );
    assert_eq!(p.rest["carried_from"], no.event_id);
    assert_eq!(p.rest["facts_sha256"], no.payload.rest["facts_sha256"]);
    assert_eq!(calls(&env), 1);
    let replayed = judge(&env, &ledger, &h2, &t1);
    assert_eq!(
        (replayed.replayed, replayed.event_id),
        (true, carried.event_id)
    );

    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("o".into()),
    };
    for f in ledger.blocking_findings(1).unwrap() {
        let waive = FindingMove {
            check_event_id: f.check_event_id,
            finding_key: f.finding_key,
            status: "waived".into(),
            reason: Some("not for this PR".into()),
            head_sha: None,
            waiver_kind: Some("disproved".into()),
            waiver_ref: Some("t.rs:1".into()),
        };
        ledger
            .finding_update(&owner, &waive, false)
            .unwrap()
            .unwrap();
    }
    let waived = judge(&env, &ledger, &h2, &t1);
    assert_eq!((decided(&waived), calls(&env)), (Some("yes".into()), 2));
    measured(&ledger, &h3, &t2, &all);
    judge(&env, &ledger, &h3, &t2);
    assert_eq!(calls(&env), 3);
}

/// A commit without a harness diff, tests result and complete review has
/// no facts to judge. A session that errors or answers outside the schema
/// records a skipped verdict with no decision, which no fact reads as one
/// and the next run does not replay.
#[test]
fn no_answer_is_no_decision() {
    let env = env(json!([]), json!([]), 10);
    let ledger = ledger(&env);
    let (head, tree) = ("2".repeat(40), "3".repeat(40));
    let lacks = || {
        verdict::harness(&ledger, &env.store, 1, &head, &pipeline().hash, false, true)
            .unwrap()
            .err()
    };
    assert_eq!(lacks(), Some("diff"));
    measured(&ledger, &head, &tree, &["diff"]);
    assert_eq!(lacks(), Some("tests"));
    measured(&ledger, &head, &tree, &["tests"]);
    assert_eq!(
        lacks(),
        Some("complete review by the lenses the base profile requires now")
    );
    let mut partial = input(&pipeline());
    partial.fields = json!({"complete": false}).as_object().unwrap().clone();
    ledger
        .check_run(&lane_session(), &partial)
        .unwrap()
        .unwrap();
    assert_eq!(
        lacks(),
        Some("complete review by the lenses the base profile requires now")
    );
    measured(&ledger, &head, &tree, &["review"]);
    let said = |s: Value| json!([{"when": "LENS verdict", "stdout": session("v", s)}]);
    let answer = |decision: &str, why: &str| json!({"decision": decision, "why": why, "proven": [], "not_proven": []});
    let mut extra = answer("yes", "w");
    extra["score"] = json!(9);
    for (runs, error) in [
        (said(json!("Looks good.")), "not a verdict answer"),
        (said(answer("maybe", "w")), "unknown decision"),
        (said(extra), "unknown field"),
        (said(answer("yes", " ")), "no why"),
        (json!([{"when": "LENS verdict", "exit": 2}]), "exit Some(2)"),
    ] {
        rescript(&env, "claude", runs);
        let p = judge(&env, &ledger, &head, &tree).payload;
        let got = (p.outcome.as_deref(), &p.rest["reason"]);
        assert_eq!(got, (Some("skipped"), &json!("no_answer")));
        assert!(!p.rest.contains_key("decision"), "{error}");
        let row = &p.rest["session"];
        assert!(row["error"].as_str().unwrap().contains(error), "{row}");
        let facts = ledger.project(1, None).unwrap();
        assert_eq!(facts.get("verdict.decision"), &Fact::Absent);
    }
    rescript(&env, "claude", says("yes"));
    let p = judge(&env, &ledger, &head, &tree).payload;
    assert_eq!((p.outcome.as_deref(), calls(&env)), (Some("ran"), 6));
    let facts = ledger.project(1, None).unwrap();
    assert_eq!(facts.get("verdict.decision"), &Fact::Str("yes".into()));
}

/// `check run plan` on lane 1's commit for `text`, as the CLI runs it from
/// the lane's own session: the plan stored, [`plan::replay`], then
/// [`plan::record`].
fn attack(env: &Env, ledger: &Ledger, text: &str) -> Recorded {
    let pipeline = pipeline();
    let (p, attempts) = plan::plan(&pipeline).unwrap();
    let kept = Kept::of(text);
    let mut input = input(&pipeline);
    let key = (&*pipeline.hash, attempts);
    let stored = plan::replay(ledger, &lane_session(), &mut input, key, &kept.stored.hash);
    if let Some(stored) = stored.unwrap().unwrap() {
        return stored;
    }
    let (dir, agents) = (env.checkout(), env.agents());
    let given = plan::Given {
        goal: "GOAL add a widget",
        plan: &kept,
        base: "1111111",
        cap: Some(400),
        catalogue: &[],
    };
    let me = lane_session();
    let got = plan::record(ledger, &me, input, &p, &agents, &dir, &given, &env.store);
    got.unwrap().unwrap()
}

/// The plan reviewer is given the goal and the plan, fenced, and its
/// findings are the plan check's, recorded from the lane's own session as
/// the harness's `plan_check` with the plan as evidence and a usage row;
/// the same plan replays without a session and a new one runs; a session
/// with no answer records a skipped check with no findings.
#[test]
fn the_plan_check_attacks_the_plan() {
    let said = json!({"findings": [found("risk", "it races")]});
    let runs = json!([{"when": "LENS plan", "stdout": session("p", said)}]);
    let env = env(runs, json!([]), 10);
    let ledger = ledger(&env);
    let token = format!("ghp_{}", "a".repeat(20));
    let first = attack(&env, &ledger, &format!("PLAN step one {token}"));
    let p = &first.payload;
    let got = (
        p.check.as_deref(),
        p.outcome.as_deref(),
        &p.rest["producer"]["kind"],
    );
    assert_eq!(got, (Some("plan_check"), Some("ran"), &json!("harness")));
    let Some(Findings::List(found)) = &p.findings else {
        panic!("no findings list: {p:?}");
    };
    assert_eq!((found.len(), &*found[0].title), (1, "it races"));
    assert!(found[0].finding_key.starts_with("plan-"));
    let stored = env.store.get(p.rest["plan_ref"].as_str().unwrap()).unwrap();
    assert_eq!(stored, "PLAN step one [redacted:github_token]");
    let shown = review::plan_text(&ledger, &env.store, 1).unwrap();
    assert_eq!(shown.as_deref(), Some(&*stored));
    let call = call(env.dir.path(), "claude", "plan");
    let prompt = call["prompt"].as_str().unwrap();
    for said in [
        "```\nGOAL add a widget\n```",
        "```\nPLAN step one [redacted:github_token]\n```",
        "merge base is 1111111",
    ] {
        assert!(prompt.contains(said), "{said}: {prompt}");
    }
    assert!(!prompt.contains(&token));
    assert!(prompt.ends_with("in the schema you were given.\n"));
    assert_eq!(
        ledger.usage_get(1).unwrap().unwrap()["totals"]["harness"]["messages"],
        1
    );

    let again = attack(&env, &ledger, &format!("PLAN step one {token}"));
    assert_eq!(
        (again.replayed, again.event_id, calls(&env)),
        (true, first.event_id, 1)
    );
    rescript(
        &env,
        "claude",
        json!([{"when": "LENS plan", "stdout": "not json"}]),
    );
    let failed = attack(&env, &ledger, "PLAN step two").payload;
    let got = (
        failed.outcome.as_deref(),
        &failed.rest["reason"],
        &failed.findings,
    );
    assert_eq!(got, (Some("skipped"), &json!("no_answer"), &None));
    // The newest plan the lane recorded is the one a review is shown.
    let shown = review::plan_text(&ledger, &env.store, 1).unwrap();
    assert_eq!(shown.as_deref(), Some("PLAN step two"));
    assert_eq!(calls(&env), 2);
    let facts = ledger.project(1, None).unwrap();
    assert_eq!(
        facts.get("plan_check.outcome"),
        &Fact::Str("skipped".into())
    );
    // A second session with no answer reaches plan_attempts (2): the next
    // run on that plan is refused and starts nothing.
    attack(&env, &ledger, "PLAN step two");
    let pipeline = pipeline();
    let plan_ref = Kept::of("PLAN step two").stored.hash;
    let mut input = input(&pipeline);
    let me = lane_session();
    let refused = plan::replay(&ledger, &me, &mut input, (&pipeline.hash, 2), &plan_ref);
    let refused = refused.unwrap();
    let Err(Refusal::InvalidInput(why)) = refused else {
        panic!("past plan_attempts is refused: {refused:?}");
    };
    assert!(why.contains("its limit plan_attempts"), "{why}");
    assert_eq!(calls(&env), 3);
}

/// A plan estimated past the cap tells the session so; a `risk` titled
/// split (any case) is the size finding, an answer with none, or with a
/// split only as a `question`, gets the harness's split-or-keep risk, and a plan with no estimate records it
/// null and is asked nothing.
#[test]
fn an_over_cap_estimate_asks_split_or_keep() {
    let answer = |findings: Value| {
        let said = json!({"findings": findings});
        json!([{"when": "LENS plan", "stdout": session("p", said)}])
    };
    let env = env(
        answer(json!([found("risk", "Split: the stats in their own PR")])),
        json!([]),
        10,
    );
    let ledger = ledger(&env);
    let titles = |r: &Recorded| match &r.payload.findings {
        Some(Findings::List(f)) => f.iter().map(|f| f.title.clone()).collect::<Vec<_>>(),
        other => panic!("no findings list: {other:?}"),
    };
    let prompt = || {
        let log = std::fs::read_to_string(env.dir.path().join("claude.log")).unwrap();
        let last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        last["prompt"].as_str().unwrap().to_string()
    };

    let split = attack(&env, &ledger, "PLAN one\n- Estimated added code lines: 900");
    assert_eq!(split.payload.rest["estimate"], 900);
    assert_eq!(titles(&split), ["Split: the stats in their own PR"]);
    let asked = prompt();
    assert!(
        asked.contains("estimates 900 added code lines, past the pipeline's cap of 400"),
        "{asked}"
    );

    rescript(
        &env,
        "claude",
        answer(json!([found("question", "split: maybe")])),
    );
    let asked = attack(&env, &ledger, "PLAN one b\nEstimated added code lines: 450");
    assert_eq!(titles(&asked).len(), 2, "a question is no size answer");
    rescript(&env, "claude", answer(json!([found("nit", "a word")])));
    let silent = attack(&env, &ledger, "PLAN two\nEstimated added code lines: 450");
    assert_eq!(
        titles(&silent),
        [
            "a word",
            "split or keep: the plan estimates 450 added code lines, past the cap of 400"
        ]
    );
    let Some(Findings::List(found)) = &silent.payload.findings else {
        unreachable!()
    };
    assert_eq!(
        (
            &*found[1].severity,
            found[1].finding_key.starts_with("plan-")
        ),
        ("risk", true)
    );
    let open: Vec<_> = ledger
        .plan_findings(1)
        .unwrap()
        .into_iter()
        .map(|f| f.status)
        .collect();
    assert_eq!(open, ["open", "open"]);

    rescript(&env, "claude", answer(json!([])));
    let none = attack(&env, &ledger, "PLAN three, size not stated");
    assert_eq!(
        (&none.payload.rest["estimate"], titles(&none).len()),
        (&Value::Null, 0)
    );
    assert!(!prompt().contains("Over the size cap"));
}

/// An amend that keeps the tree carries the tree's complete review and
/// the verdict on it, though the lenses would now find something else: no
/// review session, no verdict session, and the NO stands. A change to the
/// tree starts both.
#[test]
fn an_amend_carries_the_review_and_the_verdict() {
    let (mut claude, codex) = scripts(rules);
    claude.as_array_mut().unwrap().push(says("no")[0].clone());
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let (h1, h2, h3) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
    let (t1, t2) = ("d".repeat(40), "e".repeat(40));
    measured(&ledger, &h1, &t1, &["diff", "tests"]);
    let first = reviewed(&env, &ledger, &h1, &t1).unwrap();
    let no = judge(&env, &ledger, &h1, &t1);
    let (before, blocking_before) = (calls(&env), blocking(&ledger));
    assert_eq!(no.payload.rest["decision"], "no");

    // The lenses would now word another finding, and the verdict say yes.
    let said = json!({"findings": [found("blocker", "DIFFERENT")]});
    let key = &review::findings("correctness", said.clone()).unwrap()[0].finding_key;
    let ruled = json!({"rulings": [{"key": key, "verdict": "verified", "why": "it does"}]});
    let none = json!({"findings": []});
    let ran = |lens: &str, said: &Value| json!({"when": format!("LENS {lens}"), "stdout": session(lens, said.clone())});
    let runs = json!([
        ran("correctness", &said),
        ran("design_tests", &none),
        ran("intent", &none),
        ran("verifier", &ruled),
        says("yes")[0],
    ]);
    rescript(&env, "claude", runs);

    measured(&ledger, &h2, &t1, &["diff", "tests"]);
    let carried = reviewed(&env, &ledger, &h2, &t1).unwrap();
    let p = &carried.payload;
    assert_eq!(
        (p.head_sha.as_deref(), &p.rest["carried_from"]),
        (Some(&*h2), &json!(first.event_id))
    );
    assert!(p.findings.is_none() && !carried.replayed);
    assert!(p.rest.get("carried_by").is_none(), "a same-tree carry");
    let amended = judge(&env, &ledger, &h2, &t1);
    assert_eq!(
        (
            &amended.payload.rest["decision"],
            &amended.payload.rest["carried_from"]
        ),
        (&json!("no"), &json!(no.event_id))
    );
    assert_eq!(
        (calls(&env), blocking(&ledger)),
        (before, blocking_before.clone())
    );

    measured(&ledger, &h3, &t2, &["diff", "tests"]);
    reviewed(&env, &ledger, &h3, &t2).unwrap();
    let changed = judge(&env, &ledger, &h3, &t2);
    assert_eq!(changed.payload.rest["decision"], "yes");
    // Three Claude lenses, Codex, the verifier and the verdict.
    assert_eq!(calls(&env), before + 6);
    assert!(blocking(&ledger).len() > blocking_before.len());
}

/// The owner, a session that never held lane 1.
fn owner() -> Actor {
    Actor {
        agent: Some("owner".into()),
        session: Some("o".into()),
    }
}

fn mv(ledger: &Ledger, who: &Actor, f: &BlockingFinding, to: &str) {
    let input = FindingMove {
        check_event_id: f.check_event_id,
        finding_key: f.finding_key.clone(),
        status: to.into(),
        reason: Some("said so".into()),
        head_sha: None,
        waiver_kind: (to == "waived").then(|| "disproved".into()),
        waiver_ref: (to == "waived").then(|| "t.rs:1".into()),
    };
    ledger.finding_update(who, &input, false).unwrap().unwrap();
}

/// A NO stands for (lane, tree, pipeline) whatever else moves: an amend,
/// tests and smoke re-run under another base profile, a dispute, another
/// tree's review leaving its blockers on the lane before a return to the
/// first tree (and a ruling on one of them), and a new smoke claim start no
/// session. A waive by the
/// owner, after the NO, of a finding the NO saw lets exactly one session
/// run; its YES then stands, and a later waive does not reopen it.
#[test]
fn a_no_is_reopened_only_by_a_waive_or_a_refutation() {
    let env = env(says("no"), json!([]), 10);
    let ledger = ledger(&env);
    let (h1, h2, h3) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
    let (t1, t2) = ("d".repeat(40), "e".repeat(40));
    let all = ["diff", "tests", "review"];
    measured(&ledger, &h1, &t1, &all);
    let no = judge(&env, &ledger, &h1, &t1);
    assert_eq!(
        (&no.payload.rest["decision"], calls(&env)),
        (&json!("no"), 1)
    );
    rescript(&env, "claude", says("yes"));
    let stands = |head: &str, tree: &str, smoke: bool| {
        let r = judge_with(&env, &ledger, head, tree, smoke);
        assert_eq!(
            (&r.payload.rest["decision"], calls(&env)),
            (&json!("no"), 1),
            "{head}"
        );
        r
    };

    measured(&ledger, &h2, &t1, &all);
    stands(&h2, &t1, false);
    // The base moved to a profile with other tests and a smoke: re-run.
    let mut other = RunInput {
        check: "tests".into(),
        head: h2.clone(),
        tree: t1.clone(),
        profile: Some("another profile".into()),
        ..input(&pipeline())
    };
    other.fields = json!({"result": "pass", "commands": [{"argv": ["other"], "exit": 0}]})
        .as_object()
        .unwrap()
        .clone();
    ledger.check_run(&lane_session(), &other).unwrap().unwrap();
    other.check = "smoke".into();
    ledger.check_run(&lane_session(), &other).unwrap().unwrap();
    stands(&h2, &t1, true);
    let seen = ledger.blocking_findings(1).unwrap();
    let before_no: Vec<_> = seen
        .iter()
        .filter(|f| f.check_event_id < no.event_id)
        .collect();
    mv(&ledger, &lane_session(), before_no[0], "disputed");
    stands(&h2, &t1, true);
    measured(&ledger, &h3, &t2, &all);
    stands(&h1, &t1, false);
    // A ruling on a finding raised after the NO (the other tree's) is no
    // ruling on what the NO saw.
    let after = ledger.blocking_findings(1).unwrap();
    let after = after
        .iter()
        .rfind(|f| f.check_event_id > no.event_id)
        .unwrap();
    mv(&ledger, &owner(), after, "refuted");
    stands(&h1, &t1, false);
    let claim = CheckInput {
        work: 1,
        check: "smoke".into(),
        head: h1.clone(),
        outcome: "ran".into(),
        run: Some(json!({"argv": ["bash", "s.sh"], "exit": 0})),
        ..CheckInput::default()
    };
    let fresh = Actor {
        agent: Some("a".into()),
        session: Some("fresh".into()),
    };
    ledger.check_record(&fresh, &claim).unwrap().unwrap();
    stands(&h1, &t1, false);

    mv(&ledger, &owner(), before_no[0], "waived");
    let yes = judge(&env, &ledger, &h1, &t1);
    assert_eq!(
        (&yes.payload.rest["decision"], calls(&env)),
        (&json!("yes"), 2)
    );
    let again = judge(&env, &ledger, &h1, &t1);
    assert_eq!(
        (again.replayed, again.event_id, calls(&env)),
        (true, yes.event_id, 2)
    );
    let later = ledger.blocking_findings(1).unwrap();
    mv(&ledger, &owner(), &later[0], "waived");
    let still = judge(&env, &ledger, &h1, &t1);
    assert_eq!((still.event_id, calls(&env)), (yes.event_id, 2));
}

/// Flipping between two commits of one tree carries the review and the
/// verdict once to each, then every run replays: nothing more is appended
/// and no session starts.
#[test]
fn flipping_between_commits_of_a_tree_appends_nothing() {
    let (mut claude, codex) = scripts(rules);
    claude.as_array_mut().unwrap().push(says("no")[0].clone());
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let (h1, h2, t) = ("a".repeat(40), "b".repeat(40), "d".repeat(40));
    let mut seen = std::collections::BTreeMap::new();
    for (round, head) in [&h1, &h2, &h1, &h2, &h1, &h2].into_iter().enumerate() {
        measured(&ledger, head, &t, &["diff", "tests"]);
        let review = reviewed(&env, &ledger, head, &t).unwrap();
        let verdict = judge(&env, &ledger, head, &t);
        let ids = (review.event_id, verdict.event_id);
        let first = *seen.entry(head.clone()).or_insert(ids);
        assert_eq!(ids, first, "round {round}");
        assert_eq!(
            review.replayed && verdict.replayed,
            round >= 2,
            "round {round}"
        );
    }
    // The first commit's four Claude sessions, Codex and the verdict.
    assert_eq!(calls(&env), 6);
}

/// The verifier's rulings script: the lenses find nothing, the verifier
/// answers `rulings`.
fn rule_only(env: &Env, rulings: Value) {
    let none = json!({"findings": []});
    let lens = |l: &str| json!({"when": format!("LENS {l}"), "stdout": session(l, none.clone())});
    let verifier = json!({"when": "LENS verifier", "stdout": session("verifier", rulings)});
    let runs = [
        lens("correctness"),
        lens("design_tests"),
        lens("intent"),
        verifier,
    ];
    rescript(env, "claude", json!(runs));
    rescript(
        env,
        "codex",
        json!([{"when": "LENS codex", "write": {"-o": none.to_string()}}]),
    );
}

/// The keys the newest verifier call may rule on.
fn offered(env: &Env) -> Value {
    let log = std::fs::read_to_string(env.dir.path().join("claude.log")).unwrap();
    let call: Value = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .rfind(|c: &Value| c["prompt"].as_str().unwrap().starts_with("LENS verifier"))
        .unwrap();
    let schema: Value = serde_json::from_str(call["args"][6].as_str().unwrap()).unwrap();
    schema["properties"]["rulings"]["items"]["properties"]["key"]["enum"].clone()
}

/// A lane's dispute is ruled by the next review's verifier: upheld, it is
/// refuted with the verifier's why and stops blocking. The owner's
/// overturn makes it block again, and the lane's dispute of it then is
/// the owner's: no verifier is offered it.
#[test]
fn the_verifier_rules_a_dispute_and_the_owner_can_overturn_it() {
    let (claude, codex) = scripts(rules);
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let first = record(&env, &ledger).unwrap().event_id;
    let a = ledger.blocking_findings(1).unwrap().remove(0);
    assert_eq!((a.title.as_str(), a.status.as_str()), ("a", "verified"));
    mv(&ledger, &lane_session(), &a, "disputed");
    let key = format!("{first}/{}", a.finding_key);
    let why = "src/a.rs:3 stops at the end\nas CONTRIBUTING.md says";
    rule_only(
        &env,
        json!({"rulings": [{"key": key, "verdict": "refuted", "why": why}]}),
    );
    reviewed(&env, &ledger, &"4".repeat(40), &"5".repeat(40)).unwrap();
    assert!(offered(&env).as_array().unwrap().contains(&json!(key)));
    let a_now = |l: &Ledger| {
        let all = l.lane_findings(1).unwrap();
        let f = all
            .into_iter()
            .find(|f| f.finding_key == a.finding_key)
            .unwrap();
        (f.status, f.reason, f.disputed, f.blocks)
    };
    let upheld = "src/a.rs:3 stops at the end as CONTRIBUTING.md says";
    assert_eq!(
        a_now(&ledger),
        ("refuted".into(), Some(upheld.into()), true, false)
    );
    mv(&ledger, &owner(), &a, "verified");
    assert!(a_now(&ledger).3);
    mv(&ledger, &lane_session(), &a, "disputed");
    rule_only(&env, json!({"rulings": []}));
    reviewed(&env, &ledger, &"6".repeat(40), &"7".repeat(40)).unwrap();
    assert!(!offered(&env).as_array().unwrap().contains(&json!(key)));
    assert_eq!(a_now(&ledger).0, "disputed");
}

/// A dispute on a tree whose review replays is ruled by the verifier alone,
/// recorded as a `dispute_ruling`; a rerun replays it and starts nothing.
/// A finding titled `owner:` is never offered. A ruling with no answer
/// is recorded incomplete, and past `dispute_attempts` the CLI is refused.
#[test]
fn a_dispute_on_a_replayed_tree_is_ruled_alone() {
    let said = json!({"findings": [found("risk", "a"), found("risk", "owner: drops a table")]});
    let keys = review::findings("correctness", said.clone()).unwrap();
    let none = json!({"findings": []});
    let ran =
        |l: &str, s: &Value| json!({"when": format!("LENS {l}"), "stdout": session(l, s.clone())});
    let quiet = json!({"rulings": []});
    let claude = json!([
        ran("correctness", &said),
        ran("design_tests", &none),
        ran("intent", &none),
        ran("verifier", &quiet)
    ]);
    let codex = json!([{"when": "LENS codex", "write": {"-o": none.to_string()}}]);
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    let first = record(&env, &ledger).unwrap().event_id;
    for f in ledger.blocking_findings(1).unwrap() {
        mv(&ledger, &lane_session(), &f, "disputed");
    }
    let pipeline = pipeline();
    let plan = review::plan(&pipeline).unwrap();
    let disputed = review::disputes(&ledger, 1, &plan).unwrap();
    let key = format!("{first}/{}", keys[0].finding_key);
    assert_eq!(
        disputed.iter().map(|f| &f.finding_key).collect::<Vec<_>>(),
        [&key]
    );
    let (dir, agents) = (env.checkout(), env.agents());
    let mut input = input(&pipeline);
    assert!(
        review::replay(&ledger, &lane_session(), &mut input, &plan)
            .unwrap()
            .unwrap()
            .is_some()
    );
    let rule = |input: &RunInput| {
        review::rule_disputes(
            &ledger,
            &lane_session(),
            input,
            &plan,
            &agents,
            &dir,
            &env.facts,
            &disputed,
            &env.store,
        )
        .unwrap()
    };
    rescript(
        &env,
        "claude",
        json!([{"when": "LENS verifier", "stdout": "not json"}]),
    );
    for _ in 0..2 {
        assert_eq!(rule(&input).unwrap().payload.rest["complete"], false);
    }
    assert!(format!("{:?}", rule(&input).unwrap_err()).contains("needs you, the owner rules"));
    let ruled = json!({"rulings": [{"key": key, "verdict": "verified", "why": "no ref"}]});
    rescript(&env, "claude", json!([ran("verifier", &ruled)]));
    input.head = "8".repeat(40);
    let recorded = rule(&input).unwrap();
    assert_eq!(
        recorded.payload.check.as_deref(),
        Some(review::DISPUTE_RULING)
    );
    let before = calls(&env);
    assert_eq!(rule(&input).unwrap().event_id, recorded.event_id);
    assert_eq!(calls(&env), before);
    let statuses: Vec<_> = blocking(&ledger)
        .into_iter()
        .map(|(t, s)| format!("{t} {s}"))
        .collect();
    assert_eq!(statuses, ["a verified", "owner: drops a table disputed"]);
}

/// A pipeline with no `dispute_attempts` (v20) offers its verifier no
/// dispute: a fresh review whose only earlier finding is disputed starts no
/// verifier, a ruling outside a review is refused, and no lens is told how
/// to title an owner's finding.
#[test]
fn a_pipeline_without_dispute_attempts_leaves_disputes_to_the_owner() {
    let (claude, codex) = scripts(rules);
    let env = env(claude, codex, 10);
    let ledger = ledger(&env);
    record(&env, &ledger).unwrap();
    for f in ledger.blocking_findings(1).unwrap() {
        mv(&ledger, &lane_session(), &f, "disputed");
    }
    let v21 = pipeline();
    let with = review::plan(&v21).unwrap();
    let disputed = review::disputes(&ledger, 1, &with).unwrap();
    assert_eq!(disputed.len(), 2);
    let src = PIPELINE.replace(", dispute_attempts = 2", "");
    let v20 = Pipeline::load_with_prompts(&src, PROMPTS).unwrap();
    let plan = review::plan(&v20).unwrap();
    assert!(review::disputes(&ledger, 1, &plan).unwrap().is_empty());
    rule_only(&env, json!({"rulings": []}));
    let before = calls(&env);
    reviewed_on(&env, &ledger, &v20, &"4".repeat(40), &"5".repeat(40)).unwrap();
    assert_eq!(calls(&env), before + 4, "the lenses, no verifier");
    let (dir, agents) = (env.checkout(), env.agents());
    let refused = review::rule_disputes(
        &ledger,
        &lane_session(),
        &input(&v20),
        &plan,
        &agents,
        &dir,
        &env.facts,
        &disputed,
        &env.store,
    );
    let refused = format!("{:?}", refused.unwrap().unwrap_err());
    assert!(refused.contains("its limit dispute_attempts"), "{refused}");
    assert_eq!(calls(&env), before + 4);
    let log = std::fs::read_to_string(env.dir.path().join("claude.log")).unwrap();
    let told: Vec<bool> = log
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|c| {
            c["prompt"]
                .as_str()
                .unwrap()
                .starts_with("LENS correctness")
        })
        .map(|c| {
            c["prompt"]
                .as_str()
                .unwrap()
                .contains("Findings only the owner settles")
        })
        .collect();
    assert_eq!(told, [true, false]);
    let left = ledger.blocking_findings(1).unwrap();
    assert!(left.iter().all(|f| f.status == "disputed"), "{left:?}");
}
