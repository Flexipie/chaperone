//! `reviews record` runs
//! `daisy-cli reviews get`, before the
//! write opens its transaction. `check run` reads git in the lane's
//! worktree, and runs tests and the review's sessions in
//! a checkout of its commit, before its write, under the lane's run lock.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{DirBuilder, File};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::backend::{self, BACKENDS};
use chaperone_core::bots;
use chaperone_core::card::Card;
use chaperone_core::cases;
use chaperone_core::checks::{
    ATTEMPTS_WAIVER, Attached, AttentionInput, CheckInput, EscapeInput, FITS, FindingMove,
    HIGH_RISK, LaneFinding, NOTE_CHARS, RECHECK_WAIVER, ROUNDS_WAIVER, RunInput,
    SECOND_REVIEW_WAIVER, SIZE_WAIVER, SMALL_CHANGE, SMOKE_SKIP_LINES, evidence_ok, line_break,
    sha_ok,
};
use chaperone_core::child;
use chaperone_core::comments::{code_lines, only_comments};
use chaperone_core::extra::{self, Reviewer};
use chaperone_core::full_send::{Under, UnreadFix, Waived};
use chaperone_core::git::{self, ChangedFile};
use chaperone_core::github;
use chaperone_core::glob::glob;
use chaperone_core::ledger::{self, Actor, Evidence, Kept, Ledger, LedgerError, Refusal};
use chaperone_core::merge;
use chaperone_core::pipeline::{self, Check, Fact, FactBundle, Pipeline};
use chaperone_core::plan;
use chaperone_core::review::{self, Facts, HighRisk, Planned, Since};
use chaperone_core::risk::{Tier, orchestrates};
use chaperone_core::room::Login;
use chaperone_core::runner::{Agent, codex_login, session_var};
use chaperone_core::slot::{Entry, Held, Rule};
use chaperone_core::stats::{Cohort, Merge, Reverted, reverts, same_commit};
use chaperone_core::test_changes::{self, TestChange};
use chaperone_core::tidy;
use chaperone_core::verdict;
use chaperone_core::work::{UpdateInput, WorkItem, is_terminal};
use clap::ValueEnum;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::cli::{
    AttentionCmd, CheckCmd, FindingCmd, LabelArgs, OverturnKind, ReviewsCmd, RunKind, WaiveKind,
};
use crate::fits::default_base;
use crate::high_risk;
use crate::hook::starts_review;
use crate::machines::ran_on;
use crate::merge::risk;
use crate::orchestrate::wake_for_lane;
use crate::output::{CliError, ErrorBody, Meta, Outcome};
use crate::plans::claude_left;
use crate::said;
use crate::slot;
use crate::tail;
use crate::timer;
use crate::work::{items, observed_head, one, value};
use crate::worktree::{
    Companion, Required, Rerun, ReviewNotes, case_catalogue, code_globs, commands_in, declares,
    pr_rules, review_notes,
};

/// Where spawn and the skills call daisy (R15); `CHAPERONE_DAISY_CLI`
/// overrides it.
#[cfg(not(test))]
const DAISY_CLI: &str = "/Applications/daisy.app/Contents/MacOS/daisy-cli";
#[cfg(test)]
const DAISY_CLI: &str = "/nonexistent/daisy-cli";
const DAISY_TIMEOUT: Duration = Duration::from_secs(30);
/// Not code: docs and Markdown, unless the base profile's `[diff] code`
/// names the file. A lock file is code: a dependency bump changes what
/// runs.
const NOT_CODE: [&str; 2] = ["docs/**", "**/*.md"];
/// Snapshot files, beside the base profile's `[test_changes] snapshots`:
/// insta's, jest's and syrupy's.
const SNAPSHOTS: [&str; 2] = ["**/*.snap", "**/__snapshots__/**"];
/// Of a commit's test changes, the rows a payload and a refusal hold.
const TEST_CHANGES: usize = 30;
/// The git calls that read the lane's commit, its tree and its numstat.
pub(crate) const RUN_TIMEOUT: Duration = Duration::from_secs(10);
/// `check run tests`, when the profile names no `timeout_secs`.
pub(crate) const TESTS_TIMEOUT: Duration = Duration::from_secs(1800);
/// `check run review`'s checkout of the lane's commit, which fetches its
/// whole history.
pub(crate) const CHECKOUT_TIMEOUT: Duration = Duration::from_secs(600);
/// `pr open`'s push and each of its gh calls.
pub(crate) const FORGE_TIMEOUT: Duration = Duration::from_secs(120);
/// Of `pr open`'s `git status`: a large repo under load passed 10 s (#333).
const STATUS_TIMEOUT: Duration = FORGE_TIMEOUT;
/// Of each test command's stdout and stderr, the end kept as evidence.
const TAIL_BYTES: usize = 16 * 1024;
const NAMES_BYTES: usize = 4 * 1024 * 1024;
/// Of a failed `fits`, the last lines of stderr and of stdout its `why` holds.
const WHY_LINES: usize = 40;
/// A plan file: a document a person reads, far above any real one.
const PLAN_BYTES: usize = 64 * 1024;
/// A `CHAPERONE_PROFILE` file past this is refused, as the repo's profile is.
const USER_PROFILE_BYTES: usize = 1024 * 1024;
/// A smoke evidence file: a log or an output; the store keeps its end.
const EVIDENCE_BYTES: usize = 1024 * 1024;
/// The numstat's output; a cut list would count too little, so past it the
/// run fails.
pub(crate) const DIFF_BYTES: usize = 16 * 1024 * 1024;

pub fn check(ledger: &Ledger, db: &Path, cmd: CheckCmd) -> Result<Outcome, CliError> {
    match cmd {
        CheckCmd::Record {
            work,
            check,
            head,
            outcome,
            reason,
            decision,
            findings,
            evidence,
            run,
            note,
            actor,
        } => {
            let small_change = match (reason.as_deref() == Some(SMALL_CHANGE), note) {
                (true, Some(note)) => Some(small_change(ledger, work, &head, note)?),
                (false, None) => None,
                _ => {
                    return Err(refuse(format!(
                        "--note goes with a smoke skipped for {SMALL_CHANGE}, and is required there"
                    )));
                }
            };
            let input = CheckInput {
                work,
                check,
                head,
                outcome,
                reason,
                decision,
                findings,
                run: None,
                machine: None,
                small_change,
            };
            record(
                ledger,
                db,
                input,
                &evidence,
                run.as_deref(),
                &actor.resolve(),
            )
        }
        CheckCmd::Run {
            kind,
            work,
            file,
            again,
            actor,
        } => {
            if again && !matches!(kind, RunKind::Fits) {
                return Err(refuse("--again goes with fits only".into()));
            }
            let actor = actor.resolve();
            let name = kind.to_possible_value();
            let name = name.as_ref().map_or("check", |v| v.get_name());
            let _lock = ledger.lock_check(db, work, name)??;
            let _ = sweep(ledger, db);
            if let (RunKind::HighRiskReview, None) = (kind, &file) {
                let ran = high_risk::run(ledger, db, work, None, &actor);
                if ran.is_ok() {
                    wake_for_lane(ledger, db, work);
                }
                return ran;
            }
            let ran = match (kind, file) {
                (RunKind::Plan, Some(file)) => run_plan(ledger, db, work, &file, &actor),
                (RunKind::Plan | RunKind::HighRiskReview, None) | (_, Some(_)) => Err(refuse(
                    "--file <plan> goes with plan, and is required there".into(),
                )),
                (RunKind::Diff, None) => run_diff(ledger, db, work, &actor),
                (RunKind::Tests, None) => run_tests(ledger, db, work, &actor, "tests", false),
                (RunKind::Smoke, None) => run_tests(ledger, db, work, &actor, "smoke", false),
                (RunKind::Fits, None) => run_tests(ledger, db, work, &actor, FITS, again),
                (RunKind::Review, None) => run_review(ledger, db, work, &actor, &|| ()),
                (RunKind::Verdict, None) => run_verdict(ledger, db, work, &actor),
            };
            if let Err(CliError::Refused(Refusal::InvalidInput(why))) = &ran {
                no_room_stops(ledger, &actor, work, why)?;
            }
            ran
        }
        CheckCmd::Waive {
            kind,
            work,
            lines,
            rounds,
            reason,
            by,
            actor,
        } => {
            let (waiver, limit) = match (kind, lines, rounds) {
                (WaiveKind::Size, n, None) => (SIZE_WAIVER, n),
                (WaiveKind::Rounds, None, Some(n)) => (ROUNDS_WAIVER, Some(n)),
                (WaiveKind::Review, None, None) => (ATTEMPTS_WAIVER, None),
                (WaiveKind::Recheck, None, None) => (RECHECK_WAIVER, None),
                (WaiveKind::SecondReview, None, None) => (SECOND_REVIEW_WAIVER, None),
                (WaiveKind::Rounds, _, None) => {
                    return Err(refuse("check waive rounds needs --rounds".into()));
                }
                (_, Some(_), _) => return Err(refuse("--lines goes with size only".into())),
                (_, _, Some(_)) => return Err(refuse("--rounds goes with rounds only".into())),
            };
            let item = ledger.work_get(work, &ledger.now()?)??;
            let lists = |p: &&Pipeline| cases::send_backs(p) == 0;
            let pipeline = pipeline::by_id(item.pipeline_id.as_deref().unwrap_or_default());
            if let (WaiveKind::Size, Some(p)) = (kind, pipeline.filter(lists)) {
                return Err(refuse(format!(
                    "lane {work} is on {}, where size blocks nothing: there is nothing to waive; \
                     the PR and the merge page show it",
                    p.id
                )));
            }
            let head = lane_head(&item)?;
            let (actor, by) = (actor.resolve(), by.resolve());
            let what = Waived::Limit(waiver.0);
            if let Some(why) = ledger.taken_back_refusal(&actor, by, work, what)? {
                return Err(refuse(why));
            }
            let under = settles_under(ledger, &actor, work, what)?;
            let refused = match kind {
                WaiveKind::Recheck => {
                    let plan = review::plan(lane_pipeline(&item)?).map_err(refuse)?;
                    ledger.recheck_refusal(
                        work,
                        &plan,
                        orchestrates(&actor, by) && under.is_none(),
                    )?
                }
                WaiveKind::Size if under.is_some() || ledger.size_reason(work)? => None,
                _ => ledger.risk_refusal(&actor, by, work, &head, "waives its checks")?,
            };
            if let Some(why) = refused {
                return Err(refuse(why));
            }
            let under = under.as_ref();
            one(ledger.limit_waive_under(&actor, work, &head, waiver, limit, &reason, under)??)
        }
        CheckCmd::Overturn {
            kind: OverturnKind::Size,
            work,
            reason,
            by,
            actor,
        } => {
            let head = lane_head(&ledger.work_get(work, &ledger.now()?)??)?;
            let (actor, by) = (actor.resolve(), by.resolve());
            let what = "overturns its waivers";
            if let Some(why) = ledger.risk_refusal(&actor, by, work, &head, what)? {
                return Err(refuse(why));
            }
            one(ledger.size_overturn(&actor, work, &head, &reason)??)
        }
        CheckCmd::List { work } => items(ledger.lane_checks(work)?),
        CheckCmd::Prune => one(sweep(ledger, db)?),
    }
}

/// `check record` of `input` with its `evidence` files and a smoke claim's `run` script.
fn record(
    ledger: &Ledger,
    db: &Path,
    mut input: CheckInput,
    evidence: &[PathBuf],
    run: Option<&Path>,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    if evidence.is_empty() && run.is_none() {
        return one(ledger.check_record(actor, &input)??);
    }
    // Every rule before the script runs or any file is stored: the
    // files are read and named, the record is tried and rolled back
    // (the run as it would be if it passed), and only then does the
    // script run and are they written, before the record that names
    // them.
    evidence_ok(&input.check, evidence.len() + usize::from(run.is_some()))?;
    let item = ledger.work_get(input.work, &ledger.now()?)??;
    let wt = item.worktree_path.as_deref();
    let mut read: Vec<_> = run
        .into_iter()
        .chain(evidence.iter().map(PathBuf::as_path))
        .map(|path| attach(wt, path))
        .collect::<Result<_, _>>()?;
    let argv = || vec!["bash".into(), "--".into(), read[0].0.path.clone()];
    if run.is_some() {
        input.run = Some(json!({"argv": argv(), "exit": 0}));
        input.machine = Some(ran_on(db)?);
    }
    let files: Vec<_> = read.iter().map(|(file, _)| file.clone()).collect();
    ledger.check_record_with(actor, &input, &files, true)??;
    if run.is_some() {
        let (ran, exit) = run_script(&item, argv(), &read[0])?;
        input.run = Some(json!({"argv": argv(), "exit": exit, "script": read[0].0.sha256}));
        read[0] = ran;
    }
    let store = Evidence::beside(db);
    for (_, kept) in &read {
        store.write(kept).map_err(LedgerError::from)?;
    }
    let files: Vec<_> = read.iter().map(|(file, _)| file.clone()).collect();
    one(ledger.check_record_with(actor, &input, &files, false)??)
}

/// A smoke skip's `small_change` on lane `work`'s commit `head`: the lane's newest commit
/// whose smoke passed, the code lines added and removed since it (test files too) and `note`.
fn small_change(ledger: &Ledger, work: i64, head: &str, note: String) -> Result<Value, CliError> {
    let item = ledger.work_get(work, &ledger.now()?)??;
    let limit = review::limit(lane_pipeline(&item)?, SMOKE_SKIP_LINES).map_err(refuse)?;
    let wt = Path::new(item.worktree_path.as_deref().unwrap_or_default());
    real_base(item.repo_slug.as_deref(), wt, None)?;
    let (bin, deadline) = (Path::new("git"), Instant::now() + RUN_TIMEOUT);
    let Some(from) = verdict::passing_smoke(ledger, work, declares(bin, wt, "smoke", deadline)?)?
    else {
        return Err(refuse(
            "a skip never stands for the lane's first smoke: run one".into(),
        ));
    };
    let files = git::files_since(bin, wt, &from, head, deadline, DIFF_BYTES)
        .map_err(|e| refuse(format!("could not diff {from} to {head}: {e}")))?;
    let found = code_globs(bin, wt, deadline)?;
    let globs = found
        .as_ref()
        .map_or((&[][..], &[][..]), |f| (&f.code, &f.not_code));
    let (_, (added, removed), _) = code(&files, globs.0, globs.1, &[]);
    let lines = added + removed;
    if lines >= limit as u64 {
        return Err(refuse(format!(
            "{lines} code lines changed since the last passing smoke on {from}, not under the \
             limit of {limit}: run the smoke"
        )));
    }
    Ok(json!({"from": from, "code_lines": lines, "note": note}))
}

/// The commit lane `item`'s worktree is on.
fn lane_head(item: &WorkItem) -> Result<String, CliError> {
    let head = observed_head(item.worktree_path.as_deref(), item.branch.as_deref())?;
    head.ok_or_else(|| {
        refuse(format!(
            "work item {} has no worktree to read its commit in",
            item.id
        ))
    })
}

pub fn verify(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    smoke: Option<PathBuf>,
    tail: Option<(Option<String>, bool)>,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    if let Some(why) = tail.as_ref().and_then(|_| timer::missing()) {
        return Err(refuse(format!(
            "--hand-off is `queue run`'s to finish: {why}. Without it: verify, then {BY_HAND}"
        )));
    }
    let since = ledger.newest_event()?;
    let lock = ledger.lock_check(db, work, "verify")??;
    let round = Instant::now();
    let _ = sweep(ledger, db);
    let mut from = None::<String>;
    let item = ledger.work_get(work, &ledger.now()?)??;
    let pipeline = lane_pipeline(&item)?;
    let spent = |head: &str| -> Result<bool, CliError> {
        let facts = ledger.project(work, Some(head))?;
        Ok(facts.get("review.spent") == &Fact::Bool(true))
    };
    let send_backs = cases::send_backs(pipeline);
    let mut would_meet = Vec::new();
    // A spent lane's no stops verify only after `cases`, so its cases still reach the owner.
    let mut spent_no = None;
    let mut alone = None;
    let mut tests_from = Value::Null;
    let beside = Cell::new(None);
    let (tidied, mut stopped) = match tidy::runs(pipeline) {
        true => tidy_step(ledger, db, work, actor, false)?,
        false => (None, Value::Null),
    };
    let mut steps = Vec::from_iter(tidied);
    if let Some(script) = smoke.as_ref().filter(|_| stopped.is_null()) {
        let head = lane_head(&item)?;
        let input = CheckInput {
            work,
            check: "smoke".into(),
            head: head.clone(),
            outcome: "ran".into(),
            reason: None,
            decision: None,
            findings: None,
            run: None,
            machine: None,
            small_change: None,
        };
        let step = Instant::now();
        match record(ledger, db, input, &[], Some(script), actor) {
            Ok(Outcome::One(recorded)) => {
                let exit = &recorded["payload"]["run"]["exit"];
                let mut row = step_row("smoke", &head, &recorded, *exit == 0);
                row["elapsed_ms"] = json!(step.elapsed().as_millis() as u64);
                steps.push(row);
                if *exit != 0 {
                    let why = format!("the smoke script exited {exit}: it claims nothing");
                    stopped = json!({"check": "smoke", "why": why});
                }
            }
            Err(CliError::Refused(Refusal::InvalidInput(why))) => {
                stopped = json!({"check": "smoke", "why": why});
            }
            other => return other,
        }
        from = Some(head);
    }
    for check in ["diff", "smoke", "review", "tests", "verdict", "cases"] {
        if !stopped.is_null() {
            break;
        }
        if check == "smoke" {
            let facts = ledger.project(work, from.as_deref())?;
            let wt = Path::new(item.worktree_path.as_deref().unwrap_or_default());
            let declared = declares(Path::new("git"), wt, "smoke", Instant::now() + RUN_TIMEOUT)?;
            if !declared || matches!(facts.get("smoke.from"), Fact::Str(_)) {
                continue;
            }
        }
        if check == "tests" {
            let facts = ledger.project(work, from.as_deref())?;
            if !runs_tests(&facts) {
                if facts.get("tests.carried") == &Fact::Bool(true) {
                    let head = from.as_deref().unwrap_or_default();
                    steps.push(json!({"check": "tests", "head": head,
                        "carried_from": tests_from, "passed": true}));
                } else if facts.get("tests.left_to_ci") == &Fact::Bool(true) {
                    steps.push(json!({"check": "tests", "head": from, "left_to_ci": tests_from}));
                }
                continue;
            }
        }
        if let Some(from) = &from {
            let item = ledger.work_get(work, &ledger.now()?)??;
            let (wt, branch) = (item.worktree_path.as_deref(), item.branch.as_deref());
            if let Some(now) = observed_head(wt, branch)?
                && now != *from
            {
                let why = format!("the lane moved from {from} to {now}");
                stopped = json!({"check": check, "why": why});
                break;
            }
        }
        let step = Instant::now();
        let ran = match check {
            "diff" => run_diff(ledger, db, work, actor),
            "review" => run_review(ledger, db, work, actor, &|| {
                let facts = ledger.project(work, from.as_deref());
                if facts.is_ok_and(|f| runs_tests(&f)) {
                    beside.set(Some(run_tests(ledger, db, work, actor, "tests", false)));
                }
            }),
            "verdict" => run_verdict(ledger, db, work, actor),
            "tests" | "smoke" => {
                let ran = beside.take();
                ran.unwrap_or_else(|| run_tests(ledger, db, work, actor, check, false))
            }
            _ => match run_cases(ledger, db, work, actor, send_backs, &would_meet).transpose() {
                Some(ran) => ran,
                None => break,
            },
        };
        let recorded = match ran {
            Ok(Outcome::One(recorded)) => recorded,
            Err(CliError::Refused(Refusal::InvalidInput(why))) => {
                stopped = json!({"check": check, "why": why});
                break;
            }
            other => return other,
        };
        let p = &recorded["payload"];
        let head = p["head_sha"].as_str().unwrap_or_default();
        from.get_or_insert_with(|| head.into());
        if check == "diff" {
            let left = p["tests_left_to_ci"].get("from");
            tests_from = left.unwrap_or(&p["tests_carried_from"]).clone();
        }
        if check == "verdict" {
            would_meet = serde_json::from_value(p["would_meet"].clone()).unwrap_or_default();
        }
        if check == "review" {
            alone = p
                .get(review::VERDICT_FROM)
                .map(|_| match p["lenses"] == json!([]) {
                    true => "second review",
                    false => "required reviews",
                });
        }
        if check == "review" {
            match high_risk::after_fix(ledger, db, work, head, actor) {
                Ok(None) => {}
                Ok(Some(ruled)) => {
                    wake_for_lane(ledger, db, work);
                    let answered = ruled["payload"]["complete"] == true;
                    steps.push(step_row(HIGH_RISK, head, &ruled, answered));
                    if !answered {
                        let why = "the high-risk review's session gave no answer on this commit, \
                                   so its findings stay open: verify again, with no new commit";
                        stopped = json!({"check": HIGH_RISK, "why": why});
                        break;
                    }
                }
                Err(CliError::Refused(Refusal::InvalidInput(why))) => {
                    stopped = json!({"check": HIGH_RISK, "why": why});
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        let mut unjudged = String::new();
        if p["after_review"] == true {
            let read = review::reviewed(ledger, work)?.unwrap_or_default();
            unjudged = match alone {
                None => format!("; nobody judged {head}: this repeats the verdict on {read}"),
                Some(read_by) => format!(
                    "; nobody judged {head} but its {read_by}: the rest repeats the verdict on \
                     {read}"
                ),
            };
        }
        let why = match check {
            // The gate's own count: complete harness reviews' findings only.
            "review" => match ledger
                .project(work, Some(head))?
                .get("findings.open_blocking")
            {
                Fact::Int(0) => String::new(),
                // A risk still open waits for a decision; the verdict does not go on the head.
                Fact::Int(_) if spent(head)? => risks_left(ledger, pipeline, work, head)?,
                Fact::Int(n) => {
                    format!("{n} finding(s) still block{}", at_cap(ledger, &item, work)?)
                }
                _ => "review not complete".into(),
            },
            "verdict" if p["decision"] != "yes" && spent(head)? => {
                let next = match review::plan(pipeline) {
                    Ok(plan) if review::rechecks_next(ledger, work, &plan)? => {
                        "; or first fix what holds: one more fix is still rechecked"
                    }
                    _ => "",
                };
                let why = format!(
                    "the verdict is not yes; the lane's reviews are spent: open the PR and hand \
                     off ready, which lists what is still open (the words' `merge_case` says why it \
                     may stay): {BY_HAND}{next}{unjudged}"
                );
                spent_no = Some(json!({"check": check, "why": why}));
                String::new()
            }
            "verdict" if p["decision"] != "yes" => format!("the verdict is not yes{unjudged}"),
            "tests" | "smoke" if p["result"] != "pass" => failed(check, p),
            "tests" | "smoke" => match verdict::newest(ledger, work, check, head)? {
                Some((_, old)) if old.rest.get("result") != Some(&json!("pass")) => format!(
                    "{}; that stands, as this run could not run {}",
                    failed(check, &json!(old)),
                    suites_said(&p["not_run"])
                ),
                _ => String::new(),
            },
            "cases" if p["sent_back"] == true => sent_back(p, head),
            _ => String::new(),
        };
        let used_up = ledger.stopped(work)?.map(|(_, note)| note);
        let used_up = used_up.filter(|note| note.starts_with(review::USED_UP));
        let why = match used_up {
            Some(used_up) if !why.is_empty() => format!("{why}: {used_up}"),
            _ => why,
        };
        let no = check == "verdict" && spent_no.is_some();
        let nits = match check {
            "review" => wording_open(ledger, work)?,
            _ => Vec::new(),
        };
        let mut row = step_row(check, head, &recorded, why.is_empty() && !no);
        if !unjudged.is_empty() {
            row["not_judged"] = json!(unjudged.trim_start_matches("; "));
        }
        if recorded["replayed"] == true {
            row["elapsed_ms"] = json!(step.elapsed().as_millis() as u64);
        } else {
            for k in ["elapsed_ms", "checkout_ms"] {
                if let Some(v) = p.get(k) {
                    row[k] = v.clone();
                }
            }
        }
        steps.push(row);
        if !why.is_empty() {
            stopped = json!({"check": check, "why": why});
            if check == "review" {
                show_blocking(ledger, work, &mut stopped)?;
                if !nits.is_empty() {
                    stopped["why"] = json!(format!("{why}; in the same commit, {NITS}"));
                    stopped["nits"] = json!(nits);
                }
            }
            break;
        }
        if !nits.is_empty() {
            let why = format!(
                "nothing blocks, but {} comment or doc finding(s) are open: in one commit, {NITS}; \
                 then verify, which starts no new review of the whole change",
                nits.len()
            );
            stopped = json!({"check": check, "why": why, "nits": nits});
            break;
        }
        if check == "review" && !tidy::applies(pipeline) {
            let (row, stop) = tidy_step(ledger, db, work, actor, true)?;
            steps.extend(row);
            stopped = stop;
        }
    }
    if let Some(head) = from.as_deref().filter(|_| stopped.is_null()) {
        stopped = no_second(ledger, pipeline, work, head)?;
    }
    if let Some(no) = spent_no.filter(|_| stopped.is_null()) {
        stopped = no;
    }
    no_room_stops(ledger, actor, work, stopped["why"].as_str().unwrap_or(""))?;
    // `pr open` takes it itself.
    drop(lock);
    let mut handed = Value::Null;
    if let (Some(pr), Some(head), true) = (tail, &from, stopped.is_null()) {
        match tail::start(
            ledger,
            db,
            &item,
            pr,
            smoke.as_deref(),
            (head, since),
            actor,
        ) {
            Ok(done) => handed = done,
            Err((check, why)) => stopped = json!({"check": check, "why": why}),
        }
    }
    let elapsed_ms = round.elapsed().as_millis() as u64;
    let rounds = pr_rounds(ledger, &item, work)?;
    one(
        json!({"work_id": work, "steps": steps, "stopped": stopped, "elapsed_ms": elapsed_ms,
               "pr_rounds": rounds, "unclosed_questions": ledger.answered_in_chat(work)?,
               "words": ask_words(ledger, work)?, "hand_off": handed}),
    )
}

fn runs_tests(facts: &FactBundle) -> bool {
    let is = |fact: &str| facts.get(fact) == &Fact::Bool(true);
    !is("tests.carried")
        && !is("tests.left_to_ci")
        && facts.get("commit.changes_code") != &Fact::Bool(false)
}

pub(crate) fn ask_words(ledger: &Ledger, work: i64) -> Result<Option<String>, CliError> {
    Ok(match ledger.lane_words(work)? {
        Some(words) => words.brief.no_card(work),
        None => Some(format!(
            "The lane has not said what its PR needs. Store it now, `verify` does not wait for \
             it: `chaperone work words {work} <file>` (its --help has the form). `pr open` and the \
             ready handoff use it."
        )),
    })
}

fn no_room_stops(ledger: &Ledger, actor: &Actor, work: i64, why: &str) -> Result<(), CliError> {
    if why.starts_with(review::USED_UP) {
        ledger.stop_full(actor, work, why)??;
    }
    Ok(())
}

const NITS: &str = "fix each of the `nits`, or keep it where it is wrong, and label it: `chaperone \
                    finding label <event> <key> --outcome fixed --commit <sha> --reason <what>`, \
                    or `--outcome wrong|intentional --reason <why it is wrong>`";
const KEPT: &str = "Tidy-kept";
const BY_HAND: &str = "`chaperone pr open`, `gh pr checks <n> --watch` in the background, and once \
                       that is green a ready `chaperone work handoff` (its --help has the form)";
const RULE_FILES: [&str; 8] = [
    ":(glob)**/AGENTS.md",
    ":(glob)**/CLAUDE.md",
    "CONTRIBUTING.md",
    "REVIEW.md",
    ".agents/rules",
    ".claude/rules",
    ".cursor/rules",
    "docs/CONTRIBUTING.md",
];

fn tidy_step(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    actor: &Actor,
    second: bool,
) -> Result<(Option<Value>, Value), CliError> {
    let recorded = match run_tidy(ledger, db, work, actor, second) {
        Ok(Some(recorded)) => recorded,
        Ok(None) => return Ok((None, Value::Null)),
        Err(CliError::Refused(Refusal::InvalidInput(why))) => {
            return Ok((None, json!({"check": tidy::CHECK, "why": why})));
        }
        Err(e) => return Err(e),
    };
    let recorded = serde_json::to_value(recorded).map_err(|e| CliError::Internal(e.to_string()))?;
    let p = &recorded["payload"];
    let head = p["head_sha"].as_str().unwrap_or_default();
    let open = p["open"].as_array().map_or(0, Vec::len);
    let holds = open > 0 && p["cut"].is_null();
    let mut row = step_row(tidy::CHECK, head, &recorded, !holds);
    row["elapsed_ms"] = p["elapsed_ms"].clone();
    if let Some(commit) = p.get("commit") {
        row["commit"] = commit.clone();
    }
    let silent = no_answer(p);
    if !silent.is_empty() {
        row["no_answer"] = json!(silent);
    }
    if !holds {
        return Ok((Some(row), Value::Null));
    }
    let why = format!(
        "{open} comment(s) or doc line(s) to fix: `cut` or `shorten` a comment (`text` is a \
         suggestion), correct a `stale` line (`text` is what is true now); do all in one commit, \
         with a trailer `{KEPT}: <path>:<line> <why>` for each you keep because the finding is \
         wrong (that it waits is no reason); then verify"
    );
    let stopped = json!({"check": tidy::CHECK, "items": p["open"], "why": why});
    Ok((Some(row), stopped))
}

fn run_tidy(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    actor: &Actor,
    second: bool,
) -> Result<Option<chaperone_core::checks::Recorded>, CliError> {
    let item = ledger.work_get(work, &ledger.now()?)??;
    let pipeline = lane_pipeline(&item)?;
    let planned = tidy::plan(pipeline).map_err(refuse)?;
    let Run {
        wt,
        item,
        mut input,
    } = start_run(ledger, db, work, tidy::CHECK)?;
    let past = tidy::past(ledger, work)?;
    let here = past.newest.clone().filter(|n| {
        let on = [n.payload.head_sha.as_deref(), tidy::made(&n.payload)];
        on.contains(&Some(&input.head)) && n.payload.rest.contains_key("open")
    });
    if let Some(here) = &here {
        let left = |key: &str| {
            here.payload
                .rest
                .get(key)
                .is_some_and(|v| *v != json!([]) && *v != json!(false))
        };
        if !second {
            return Ok(Some(here.clone()));
        }
        let more = past.passes < review::limit(pipeline, tidy::PASSES).map_err(refuse)?;
        if !more || !(left("unread") || left("docs_unread")) {
            return Ok(None);
        }
    }
    let (checkout, facts) = change(ledger, db, &wt, &item, &input.head)?;
    input.checkout_ms = Some(checkout.ms);
    let rules = comment_rules(&checkout.dir, &facts.base)?;
    let unread = unread_by_docs(&checkout.dir, past.docs_at.as_deref(), &facts)?;
    let kept = trailers(&wt, &facts.base, &input.head, KEPT)?;
    let applies = tidy::applies(pipeline);
    let held = match applies {
        true => held_lines(&wt, &facts, &input.head)?,
        false => Vec::new(),
    };
    let runs = match applies {
        true => unread.is_some() || !tidy::unread(&facts, &past).is_empty(),
        false => second || past.passes == 0,
    };
    let started = runs
        .then(|| claude(Some((ledger, db)), &planned))
        .transpose()?;
    let judged = input.head.clone();
    let apply = |cuts: &[tidy::Item]| commit_cuts(&wt, &item, &judged, cuts);
    let on = tidy::Change {
        dir: &checkout.dir,
        facts: &facts,
        rules: &rules,
        unread: unread.as_deref(),
        kept: &kept,
        held: &held,
        apply: applies.then_some(&apply),
    };
    let store = Evidence::beside(db);
    let recorded = tidy::record(
        ledger,
        actor,
        input,
        &planned,
        started.as_ref(),
        past,
        &on,
        &store,
    );
    let recorded = recorded??;
    ledger.stop_used_up(actor, &recorded)??;
    if let Some(commit) = tidy::made(&recorded.payload) {
        keep_skip(ledger, work, &judged, commit, actor)?;
    }
    Ok(Some(recorded))
}

fn keep_skip(
    ledger: &Ledger,
    work: i64,
    judged: &str,
    commit: &str,
    actor: &Actor,
) -> Result<(), CliError> {
    let facts = ledger.project(work, Some(judged))?;
    if facts.get("smoke.skipped") != &Fact::Bool(true) {
        return Ok(());
    }
    let skips = verdict::smoke_skips(ledger, work)?.into_iter().rev();
    let mut on = skips.filter(|(sha, _)| judged.starts_with(sha.as_str()));
    let input = CheckInput {
        work,
        check: "smoke".into(),
        head: commit.into(),
        outcome: "skipped".into(),
        reason: Some(SMALL_CHANGE.into()),
        decision: None,
        findings: None,
        run: None,
        machine: None,
        small_change: on.next().map(|(_, small)| small),
    };
    ledger.check_record(actor, &input)??;
    Ok(())
}

struct IndexLock(PathBuf);

impl IndexLock {
    fn take(at: PathBuf) -> Option<Self> {
        std::fs::File::create_new(&at).ok()?;
        Some(Self(at))
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn commit_cuts(
    wt: &Path,
    item: &WorkItem,
    head: &str,
    cuts: &[tidy::Item],
) -> Option<(String, Vec<tidy::Item>)> {
    let git = |args: &[&str]| {
        let ran = harness_git(wt, args, Instant::now() + RUN_TIMEOUT).ok();
        ran.filter(|(_, cut)| !cut).map(|(out, _)| out)
    };
    let branch = format!("refs/heads/{}", item.branch.as_deref()?);
    let here = || {
        let on = git(&["symbolic-ref", "HEAD"]).is_some_and(|b| b.trim() == branch);
        on && git(&["rev-parse", "HEAD"]).is_some_and(|h| h.trim() == head)
    };
    let clean = git(&["status", "--porcelain", "--untracked-files=no"])?.is_empty();
    let merge = git(&["rev-parse", "--verify", "--quiet", &format!("{head}^2")]).is_some();
    // `commit-tree` signs nothing.
    let signs = [
        "config",
        "--type=bool",
        "--default=false",
        "--get",
        "commit.gpgsign",
    ];
    let signs = git(&signs)?.trim() != "false";
    if !here() || !clean || merge || signs || item.status == "review" {
        return None;
    }
    let mut by_path: BTreeMap<&str, Vec<&tidy::Item>> = BTreeMap::new();
    for i in cuts {
        by_path.entry(&i.path).or_default().push(i);
    }
    let holds = |sha: &str, path: &str, text: &str| {
        text_at(wt, sha, path).is_some_and(|t| t.lines().eq(text.lines()))
    };
    let (mut files, mut made) = (Vec::new(), Vec::new());
    for (path, cuts) in by_path {
        let before = tidy::read(wt, path)?;
        let (after, cut) = tidy::uncommented(path, &before, &cuts);
        if !cut.is_empty() && holds(head, path, &before) {
            files.push((path, before, after));
            made.extend(cut);
        }
    }
    if files.is_empty() {
        return None;
    }
    let paths: Vec<_> = files.iter().map(|(path, ..)| *path).collect();
    // The lane may edit the file meanwhile: only the text expected there is written over.
    let swap = |path: &str, from: &str, to: &str| {
        let at = wt.join(path);
        if !std::fs::read(&at).is_ok_and(|now| now == from.as_bytes()) {
            return None;
        }
        let wrote = std::fs::write(&at, to);
        if wrote.is_err() {
            let _ = std::fs::write(&at, from);
        }
        wrote.ok()
    };
    let own = PathBuf::from(git(&["rev-parse", "--absolute-git-dir"])?.trim());
    let (cut, index) = (own.join("chaperone-cut"), own.join("chaperone-index"));
    // Git's own lock: while it is held the lane can stage and commit nothing.
    let lock = IndexLock::take(own.join("index.lock"))?;
    let no_hook = ["-c", "core.hooksPath=/dev/null"];
    let on_index = |args: &[&str]| {
        let args = [&no_hook[..], args].concat();
        let ran = git::git_on(&index, wt, &args, Instant::now() + RUN_TIMEOUT, 1024 * 1024).ok();
        ran.and_then(|(out, cut)| String::from_utf8(out).ok().filter(|_| !cut))
    };
    let entry = |path: &str, after: &str| {
        std::fs::write(&cut, after).ok()?;
        let filter = format!("--path={path}");
        let blob = git(&["hash-object", "-w", &filter, "--", cut.to_str()?])?;
        let mode = git(&["--literal-pathspecs", "ls-tree", head, "--", path])?;
        Some(format!(
            "{},{},{path}",
            mode.split(' ').next()?,
            blob.trim()
        ))
    };
    let commit = || {
        std::fs::copy(own.join("index"), &index).ok()?;
        for (path, _, after) in &files {
            let entry = entry(path, after)?;
            on_index(&["update-index", "--cacheinfo", &entry])?;
        }
        let tree = on_index(&["write-tree"])?;
        let message = "cut comments that restate the code";
        let commit = git(&["commit-tree", tree.trim(), "-p", head, "-m", message])?;
        let commit = commit.trim();
        let changed = git(&["diff", "--name-only", "--no-renames", "-z", head, commit])?;
        let changed: Vec<_> = changed.split_terminator('\0').collect();
        let mut each = files.iter();
        let same = each.all(|(path, _, after)| {
            holds(commit, path, after) && same_code(wt, head, commit, path)
        });
        if changed != paths || !same {
            return None;
        }
        for (path, before, after) in &files {
            here().then(|| swap(path, before, after))??;
        }
        // HEAD, not the branch: a switch to a new branch takes no lock.
        let moves = ["update-ref", "-m", message, "HEAD", commit, head];
        here().then(|| git(&[&no_hook[..], &moves].concat()))??;
        let _ = std::fs::rename(&index, own.join("index"));
        Some(commit.to_string())
    };
    let commit = commit();
    let _ = std::fs::remove_file(&cut);
    let _ = std::fs::remove_file(&index);
    if commit.is_none() {
        for (path, before, after) in &files {
            // A commit the lane made meanwhile may hold the cut already.
            if holds("HEAD", path, before) {
                swap(path, after, before);
            }
        }
    }
    drop(lock);
    Some((commit?, made))
}

/// The diff since `last`, the docs session's commit; the whole one after a rebase.
fn unread_by_docs(
    dir: &Path,
    last: Option<&str>,
    facts: &Facts,
) -> Result<Option<String>, CliError> {
    let Some(last) = last.filter(|last| ancestor(dir, last, &facts.head)) else {
        return Ok(Some(facts.diff.clone()));
    };
    let paths = facts.files.iter().map(|f| f.path.as_str());
    let paths: Vec<_> = paths
        .filter(|path| !same_code(dir, last, &facts.head, path))
        .collect();
    if paths.is_empty() {
        return Ok(None);
    }
    let diff = diff_of(dir, &[], last, &facts.head, &paths)?;
    Ok(Some(diff).filter(|d| !d.is_empty()))
}

fn text_at(dir: &Path, sha: &str, path: &str) -> Option<String> {
    let args = ["show", "--end-of-options", &format!("{sha}:{path}")];
    let deadline = Instant::now() + RUN_TIMEOUT;
    let (out, cut) = git::git(Path::new("git"), dir, &args, deadline, 4 * 1024 * 1024).ok()?;
    String::from_utf8(out).ok().filter(|_| !cut)
}

fn same_code(dir: &Path, from: &str, head: &str, path: &str) -> bool {
    let (before, after) = (text_at(dir, from, path), text_at(dir, head, path));
    before.is_some_and(|b| after.is_some_and(|a| a == b || only_comments(path, &b, &a)))
}

fn comment_rules(dir: &Path, base: &str) -> Result<String, CliError> {
    let args = ["grep", "-nIiwE", "comments|docstrings?|(code|doc) comment"];
    let args = [&args[..], &[base, "--"], &RULE_FILES].concat();
    let deadline = Instant::now() + RUN_TIMEOUT;
    match git::git(Path::new("git"), dir, &args, deadline, DIFF_BYTES) {
        Ok((out, _)) => Ok(String::from_utf8_lossy(&out)
            .lines()
            .take(60)
            .map(|l| l.chars().take(800).chain(['\n']).collect::<String>())
            .collect()),
        // Exit 1 with nothing on stderr: no line matches.
        Err(git::Failure::Other(e)) if e == "git grep: " => Ok(String::new()),
        Err(_) => Err(refuse(format!("could not read the repo's rules at {base}"))),
    }
}

fn no_answer(p: &Value) -> Vec<&str> {
    let rows = p["sessions"].as_array().into_iter().flatten();
    rows.filter(|r| r["ran"] != true)
        .filter_map(|r| r["lens"].as_str())
        .collect()
}

fn wording_open(ledger: &Ledger, work: i64) -> Result<Vec<Value>, CliError> {
    let found = ledger.lane_findings(work)?.into_iter();
    let open = found.filter(|f| f.wording() && f.status == "open" && f.outcome.is_none());
    Ok(open
        .map(|f| {
            json!({"event": f.check_event_id, "key": f.finding_key, "title": f.title,
                   "body": f.body, "path": f.path, "line": f.line})
        })
        .collect())
}

fn tidy_lines(ledger: &Ledger, item: &WorkItem, head: &str) -> Result<String, CliError> {
    let rows = tidy::page(ledger, item.id, head)?.into_iter();
    let rows: Vec<_> = rows.map(|(_, text)| text).collect();
    if rows.is_empty() {
        return Ok(String::new());
    }
    Ok(format!("- Comments and docs: {}\n", rows.join("; ")))
}

const PROVE: &str = "prove one wrong with `chaperone finding label <event> <key> --outcome wrong \
     --reason \"<the file:line, test or run that shows it>\"`, which the next verify rules on";

/// What verify adds to a review that leaves findings blocking when the lane
/// is at its limit on fresh reviews: no fix round is left.
fn at_cap(ledger: &Ledger, item: &WorkItem, work: i64) -> Result<String, CliError> {
    let pipeline = lane_pipeline(item)?;
    let Ok(plan) = review::plan(pipeline) else {
        return Ok(String::new());
    };
    let reviews = review::fresh(ledger, work)?;
    let cap = review::cap(ledger, work, &plan)?;
    if reviews < cap {
        return Ok(String::new());
    }
    let rounds = review::ROUNDS;
    let used = review::rechecks(ledger, work)?;
    let (_, limit) = plan.recheck;
    if used >= limit {
        return Ok(format!(
            "; the lane is at its {rounds} limit of {cap} fresh reviews: needs you"
        ));
    }
    let last = match plan.settles_risks {
        true => {
            &format!("or {PROVE}; after the last recheck a risk still open waits for a decision")
        }
        false => "after the last the lane hands off ready with what is still open",
    };
    Ok(format!(
        "; fix what holds and verify, which rechecks the fix ({used} of {limit} {} used, and once more past that for a fix no session read); \
         {last}",
        review::RECHECKS
    ))
}

/// What lets `actor` settle `what` on lane `work` for the owner: full send, or a fix no review is
/// left to read.
fn settles_under(
    ledger: &Ledger,
    actor: &Actor,
    work: i64,
    what: Waived<'_>,
) -> Result<Option<Under>, CliError> {
    if let Some(on) = ledger.full_send_lets(actor, work, what)? {
        return Ok(Some(on));
    }
    Ok(match ledger.unread_fix_lets(actor, work, what)? {
        Some(fix) if has_fix(ledger, work, &fix)? => Some(Under::UnreadFix(fix)),
        _ => None,
    })
}

/// Whether the lane is on the commit `fix` names, and its code of the file each finding names is
/// neither what the review read nor what merging the base alone makes of that: read from git, never
/// the lane's word. What git cannot tell is no fix.
fn has_fix(ledger: &Ledger, work: i64, fix: &UnreadFix) -> Result<bool, CliError> {
    let item = ledger.work_get(work, &ledger.now()?)??;
    let (wt, branch) = (item.worktree_path.as_deref(), item.branch.as_deref());
    if observed_head(wt, branch)?.as_deref() != Some(&*fix.head) {
        return Ok(false);
    }
    let wt = Path::new(wt.unwrap_or_default());
    let Some(merged) = only_merged(wt, &fix.read, &fix.head) else {
        return Ok(false);
    };
    let since = |from: &str| code_changed(wt, from, &fix.head, &fix.paths);
    let (Some(read), Some(own)) = (since(&fix.read), since(&merged)) else {
        return Ok(false);
    };
    let fixed: BTreeSet<_> = read.intersection(&own).collect();
    let answers = |path: &Option<String>| match path {
        Some(path) => fixed.contains(path),
        None => !fixed.is_empty(),
    };
    Ok(fix.paths.iter().all(answers))
}

/// What `read` is with only the merges up to `head` in it: `read` itself with none. None when one
/// conflicts, or `read` is not on the lane's own line of commits.
fn only_merged(wt: &Path, read: &str, head: &str) -> Option<String> {
    let git = |args: &[&str]| harness_git(wt, args, Instant::now() + RUN_TIMEOUT).ok();
    let range = format!("{read}..{head}");
    let (commits, cut) = git(&["rev-list", "--first-parent", "--parents", &range])?;
    let commits: Vec<Vec<&str>> = commits.lines().map(|l| l.split(' ').collect()).collect();
    if cut || commits.last()?.get(1) != Some(&read) {
        return None;
    }
    let mut merges = commits.iter().flat_map(|c| c.iter().skip(2));
    let Some(last) = merges.next() else {
        return Some(read.to_string());
    };
    if !merges.all(|earlier| ancestor(wt, earlier, last)) {
        return None;
    }
    let (tree, _) = git(&["merge-tree", "--write-tree", read, last])?;
    Some(tree.trim().to_string())
}

/// The files whose code differs between `from` and `to`: of `paths` only, unless one names none. A
/// file too large to read is left out.
fn code_changed(
    wt: &Path,
    from: &str,
    to: &str,
    paths: &[Option<String>],
) -> Option<BTreeSet<String>> {
    let args = [
        "diff",
        "--name-status",
        "--no-renames",
        "-z",
        from,
        to,
        "--",
    ];
    let mut args: Vec<_> = args.map(String::from).into();
    if let Some(paths) = paths.iter().cloned().collect::<Option<Vec<_>>>() {
        args.extend(paths.iter().map(|path| format!(":(top,literal){path}")));
    }
    let args: Vec<_> = args.iter().map(|arg| &**arg).collect();
    let (listed, cut) = harness_git(wt, &args, Instant::now() + RUN_TIMEOUT).ok()?;
    if cut {
        return None;
    }
    let listed: Vec<_> = listed.split_terminator('\0').collect();
    let differs = |status: &str, path: &str| {
        let text = |none: &str, sha: &str| match status == none {
            true => Some(String::new()),
            false => text_at(wt, sha, path),
        };
        let (before, after) = (text("A", from), text("D", to));
        before
            .zip(after)
            .is_some_and(|(before, after)| code_lines(path, &before) != code_lines(path, &after))
    };
    let changed = listed.chunks_exact(2).filter(|f| differs(f[0], f[1]));
    Some(changed.map(|f| f[1].to_string()).collect())
}

fn risks_left(
    ledger: &Ledger,
    pipeline: &Pipeline,
    work: i64,
    head: &str,
) -> Result<String, CliError> {
    let found = ledger.lane_findings(work)?;
    let left: Vec<_> = found.iter().filter(|f| f.blocks && f.risk()).collect();
    if left.is_empty() || !pipeline.settles_risks() {
        return Ok(String::new());
    }
    let n = left.len();
    let plan = review::plan(pipeline).map_err(refuse)?;
    let high_risk = HighRisk::on(ledger, work, head)?;
    let (next, used_up) = match left.iter().any(|f| f.check != HIGH_RISK) {
        true => (review::rechecks_next(ledger, work, &plan)?, true),
        false => (high_risk.rechecks_next(&plan), high_risk.used_up(&plan)),
    };
    if next {
        return Ok(format!(
            "{n} risk(s) are still open: one more fix is still rechecked, or {PROVE}; what is open \
             after that waits for a decision"
        ));
    }
    let mut owners = left.iter().any(|f| f.owners());
    for f in &left {
        owners |= ledger.taken_back(work, Waived::Finding(f.check_event_id, &f.finding_key))?;
    }
    let risk = ledger.risk(work, head)?;
    let high = risk.tier == Tier::High;
    let sent = high && !owners && ledger.waives_high(work, &risk)?;
    let mut fixed = high && !owners && !sent;
    for f in &left {
        let what = Waived::Finding(f.check_event_id, &f.finding_key);
        fixed = fixed
            && match ledger.unread_fix(work, what)? {
                Some(fix) => has_fix(ledger, work, &fix)?,
                None => false,
            };
    }
    // Under full send asked of the owner, so that it is theirs again once that is off.
    let (who, to, act) = match owners || high {
        true if sent => ("orchestrator", "owner", ""),
        true if fixed => ("orchestrator", "orchestrator", ""),
        true => (
            "owner",
            "owner",
            " --option \"yes, leave it\" --option \"no\" -- chaperone finding waive <event> <key> \
             --kind accepted --reason \"<why>\"",
        ),
        false => ("orchestrator", "orchestrator", ""),
    };
    let theirs = owners || sent || fixed || risk.orchestrator == Tier::None;
    let first = match high && used_up && !theirs && ledger.orchestrator_on(work)? {
        true => {
            "If one holds, commit its fix and verify again before you ask: a fix no review is left \
             to read is the orchestrator's to decide. "
        }
        false => "",
    };
    Ok(format!(
        "{n} risk(s) are still open and no recheck is left. A lane leaves none by itself: the {who} \
         decides. {first}Ask once for each: `chaperone ask --work {work} --to {to} --reason \
         question.verdict_no \"<the risk, and may it stay?>\" --recommend \"<your answer and why>\" \
         --checked \"<what you checked>\" --blocks ready{act}`; once it is waived, verify again"
    ))
}

/// `verify`'s stop on a high-risk change no second model answered on: the owner decides.
fn no_second(
    ledger: &Ledger,
    pipeline: &Pipeline,
    work: i64,
    head: &str,
) -> Result<Value, CliError> {
    let facts = ledger.project(work, Some(head))?;
    let high = facts.get("commit.risk") == &Fact::Str(Tier::High.name().into());
    let missing = facts.get("review.second") == &Fact::Bool(false);
    if !high || !missing || !pipeline.checks.contains_key(extra::SECOND) {
        return Ok(Value::Null);
    }
    let said = extra::second(ledger, work)?.said;
    let why = format!(
        "a high-risk change needs an answer from a second model (second review: {said}). The owner \
         decides whether it goes on without one. Ask once: `chaperone ask --work {work} --to owner \
         --reason question.verdict_no \"<what the change does, and may it go on with no second \
         review?>\" --recommend \"<your answer and why>\" --checked \"<what you checked>\" \
         --option \"yes, go on without it\" \
         --option \"no\" --blocks ready -- chaperone check waive second-review --work {work} \
         --reason \"<why>\"`; once it is waived, verify again"
    );
    Ok(json!({"check": extra::SECOND, "why": why}))
}

/// `verify`'s last step: [`cases::record`] on the lane's commit.
fn run_cases(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    actor: &Actor,
    send_backs: i64,
    would_meet: &[String],
) -> Result<Option<Outcome>, CliError> {
    let Run { input, .. } = start_run(ledger, db, work, cases::CHECK)?;
    let shown = cases::shown(ledger, &Evidence::beside(db), work, &input.head)?;
    let recorded = cases::record(ledger, actor, input, send_backs, shown, would_meet)??;
    recorded.map(one).transpose()
}

/// Of the findings a review stop shows, at most this many.
const SHOWN_FINDINGS: usize = 20;

/// Adds to a review's `stopped` the findings that still block as the gate counts them, oldest
/// first, at most [`SHOWN_FINDINGS`], and `more`, the count left out. Each one's `why` is the
/// newest ruling's on it ([`review::ruled`]), else the reason of its newest move.
fn show_blocking(ledger: &Ledger, work: i64, stopped: &mut Value) -> Result<(), CliError> {
    let blocking: Vec<_> = ledger
        .lane_findings(work)?
        .into_iter()
        .filter(|f| f.blocks && ["review", HIGH_RISK].contains(&&*f.check))
        .collect();
    if blocking.is_empty() {
        return Ok(());
    }
    let ruled = review::ruled(ledger, work)?;
    let shown = blocking.iter().take(SHOWN_FINDINGS).map(|f| {
        let at = (f.check_event_id, f.finding_key.clone());
        json!({"event": f.check_event_id, "key": f.finding_key, "severity": f.severity,
               "title": f.title, "body": f.body, "path": f.path, "line": f.line,
               "found_by": f.found_by, "why": ruled.get(&at).or(f.reason.as_ref())})
    });
    stopped["findings"] = shown.collect();
    if blocking.len() > SHOWN_FINDINGS {
        stopped["more"] = json!(blocking.len() - SHOWN_FINDINGS);
    }
    Ok(())
}

/// Verify's why for a `tests` or `smoke` step that did not pass: the command that
/// failed and the read of the run's output, so a
/// lane runs that one command, not the suite again.
pub(crate) fn none_here(check: &str, not_run: &Value) -> String {
    let suites = suites_said(not_run);
    format!("this machine can run none of the {check}: {suites}")
}

fn suites_said(not_run: &Value) -> String {
    let suites = not_run.as_array().into_iter().flatten();
    let suites = suites.map(|s| [&s["name"], &s["why"]].map(|v| v.as_str().unwrap_or("?")));
    let suites: Vec<_> = suites.map(|s| s.join(" ")).collect();
    suites.join(", ")
}

fn failed(check: &str, p: &Value) -> String {
    if p["outcome"] == "skipped" {
        return none_here(check, &p["not_run"]);
    }
    let last = p["commands"].as_array().and_then(|c| c.last());
    let what = match last.map(|c| (&c["argv"], &c["exit"])) {
        Some((argv, Value::Number(n))) if n.as_i64() != Some(0) => format!("{argv} exited {n}"),
        Some((argv, Value::Null)) => format!("{argv} did not exit (timed out or killed)"),
        _ => "the commands changed the checkout".to_string(),
    };
    let output = p["evidence_ref"].as_str().unwrap_or_default();
    format!("{check} failed: {what}; its output: chaperone evidence show {output}")
}

fn sent_back(p: &Value, head: &str) -> String {
    let cases = p["cases"].as_array().into_iter().flatten();
    let missing: Vec<_> = cases
        .filter(|c| c["shown"] == "missing")
        .filter_map(|c| c["id"].as_str().map(String::from))
        .collect();
    format!(
        "sent back once: {} have no line that is just `case <id>` in a smoke on {head}; run them \
         and record each smoke claim with --run (only a --run claim's output proves a case, and \
         every such claim on the commit counts; no commit needed), then verify; what is still not \
         shown then goes to the owner",
        missing.join(", ")
    )
}

fn step_row(check: &str, head: &str, rec: &Value, passed: bool) -> Value {
    let mut row = json!({"check": check, "head": head, "event_id": rec["event_id"],
        "replayed": rec["replayed"], "passed": passed});
    for k in [
        "carried_from",
        "carried_by",
        "not_run",
        "to_owner",
        "extra",
        extra::CHECK,
    ] {
        if let Some(v) = rec["payload"].get(k) {
            row[k] = v.clone();
        }
    }
    let unreliable = &rec["payload"]["unreliable"];
    if unreliable.as_array().is_some_and(|names| !names.is_empty()) {
        row["unreliable"] = unreliable.clone();
    }
    row
}

/// A PR new to the ledger is `pr.opened` on the commit.
pub fn pr_open(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    (title, draft, ci_fix): (Option<String>, bool, bool),
    gh: &Path,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    let _lock = ledger::lock_lane(db, work)??;
    let Run { wt, item, input } = start_run(ledger, db, work, "diff")?;
    let (head, branch) = (input.head, item.branch.clone().unwrap_or_default());
    // `start_run` reads HEAD when the branch is gone.
    let tip = format!("refs/heads/{branch}");
    let tip = git::commit(Path::new("git"), &wt, &tip, Instant::now() + RUN_TIMEOUT);
    let found = tree_after(&wt, &head, Instant::now() + STATUS_TIMEOUT)?;
    if tip.map_err(refuse)?.is_none() || found.dirty || found.head_moved || found.cut {
        return Err(refuse(format!(
            "pr open needs the worktree {} clean at the tip of the lane's branch ({branch}, \
             {head}): commit or stash the change, check out the branch, and run again",
            wt.display()
        )));
    }
    let rules = pr_rules(Path::new("git"), &wt, Instant::now() + RUN_TIMEOUT)?;
    let key = item.source_key.clone().unwrap_or_default();
    if (rules.title.is_some() || !rules.head.is_empty()) && item.source_key.is_none() {
        return Err(refuse(format!(
            "the base profile's [pr] title and head need a tracker key; work item {work} has none"
        )));
    }
    let off = |t: &str| {
        refuse(format!(
            "the title {t:?} does not fit the base profile's [pr] title {:?} (types {:?}, key \
             {key:?}): pass a --title that does",
            rules.title.as_deref().unwrap_or_default(),
            rules.types
        ))
    };
    if let Some(t) = title.as_deref().filter(|t| !rules.fits(t, &key)) {
        return Err(off(t));
    }
    let gh = |args: &[&str], input: Option<&[u8]>| {
        let failed = |why: &str| CliError::Internal(format!("gh {}: {why}", args[..2].join(" ")));
        let mut cmd = Command::new(gh);
        let deadline = Instant::now() + FORGE_TIMEOUT;
        match child::run_input(cmd.args(args).current_dir(&wt), input, deadline, 1 << 20) {
            Ok(done) if done.status.success() => {
                Ok(String::from_utf8_lossy(&done.out).into_owned())
            }
            Ok(done) => Err(failed(String::from_utf8_lossy(&done.err).trim())),
            Err(child::Failed::TimedOut) => Err(failed("timed out")),
            Err(child::Failed::Spawn(e) | child::Failed::Wait(e)) => Err(failed(&e.to_string())),
        }
    };
    if rules.title.is_some() && title.is_none() {
        let no_title = || {
            let why =
                "the base profile has a [pr] title: a lane with no PR passes a --title that fits";
            refuse(why.into())
        };
        let pr = item.pr_ref.as_deref().and_then(|pr| pr.rsplit_once('#'));
        let (repo, n) = pr.ok_or_else(no_title)?;
        let args = [
            "pr", "view", n, "--repo", repo, "--json", "title", "--jq", ".title",
        ];
        let now = gh(&args, None)?;
        if !rules.fits(now.trim_end_matches('\n'), &key) {
            return Err(off(now.trim_end_matches('\n')));
        }
    }
    // Before any push: a PR the ledger then refuses would go unrecorded.
    if item.pr_ref.is_none() {
        ledger.work_update(actor, work, &UpdateInput::default(), None, None, true)??;
    }
    let mut steps = Vec::new();
    let mut step = |check: &str, ran: Result<Outcome, CliError>| match ran? {
        Outcome::One(rec) if rec["payload"]["head_sha"] == head => {
            steps.push(step_row(check, &head, &rec, true));
            Ok(rec["payload"].clone())
        }
        _ => Err(refuse(format!("the lane moved from {head}; run again"))),
    };
    let diff = step("diff", run_diff(ledger, db, work, actor))?;
    let uncounted = &diff["uncounted_files"];
    if uncounted != 0 {
        return Err(refuse(format!(
            "the diff has {uncounted} uncounted (binary) files no `[assets]` glob names; \
             the pipeline allows none"
        )));
    }
    let base = diff["base"].as_str().unwrap_or_default();
    let merged = merge_base(&wt, base, &head)?;
    let reason = match review::pushed_before(ledger, work, &head)? {
        _ if ci_fix => Some(review::CI_FIX),
        Some(last) if base_merge(&wt, &last, &merged, &head)? => Some(review::BASE_MERGE),
        _ => None,
    };
    let base = git::base_ref(base);
    let args = ["rev-parse", "--abbrev-ref", &base];
    let (named, _) = harness_git(&wt, &args, Instant::now() + RUN_TIMEOUT)?;
    let no_origin = || refuse(format!("the base {base} is no origin branch"));
    let base = named.trim().strip_prefix("origin/").ok_or_else(no_origin)?;
    // One a run opened and never recorded.
    let listed = match item.pr_ref {
        Some(_) => None,
        None => pr_of(&gh(
            &[
                "pr", "list", "--head", &branch, "--json", "url", "--jq", ".[0].url",
            ],
            None,
        )?),
    };
    let held = item.pr_ref.clone().or(listed.clone());
    let body = rules.head(&key) + &pr_body(ledger, db, &item, held.as_deref(), &head, &diff)?;
    let push = format!("{head}:refs/heads/{branch}");
    harness_git(
        &wt,
        &["push", "origin", &push],
        Instant::now() + FORGE_TIMEOUT,
    )?;
    let title = title.or(held.is_none().then(|| item.title.clone()));
    let assignee = rules.assignee.as_ref().filter(|_| item.pr_ref.is_none());
    let on = held.as_deref().and_then(|pr| pr.rsplit_once('#'));
    let out = if let (Some((repo, n)), None) = (on, assignee) {
        // By REST: `gh pr edit` spends several GraphQL requests.
        let mut fields = json!({ "body": body });
        if let Some(title) = title {
            fields["title"] = json!(title);
        }
        let path = format!("repos/{repo}/pulls/{n}");
        let args = ["api", &path, "-X", "PATCH", "--silent", "--input", "-"];
        gh(&args, Some(fields.to_string().as_bytes()))?
    } else {
        let mut args = match on {
            Some((repo, n)) => vec!["pr", "edit", n, "--repo", repo],
            None => vec!["pr", "create", "--base", base, "--head", &branch],
        };
        if let Some(title) = &title {
            args.extend(["--title", title]);
        }
        if let Some(assignee) = assignee {
            let assign = if listed.is_some() {
                "--add-assignee"
            } else {
                "--assignee"
            };
            args.extend([assign, assignee]);
        }
        args.extend(["--body-file", "-"]);
        args.extend((draft && held.is_none()).then_some("--draft"));
        gh(&args, Some(body.as_bytes()))?
    };
    let pr = match held {
        Some(pr) => pr,
        None => pr_of(&out)
            .ok_or_else(|| CliError::Internal(format!("gh pr create: no PR URL in {out:?}")))?,
    };
    let input = UpdateInput {
        pr_ref: item.pr_ref.is_none().then(|| pr.clone()),
        head_sha: Some(head.clone()),
        reason: reason.map(Into::into),
        ..UpdateInput::default()
    };
    ledger.work_update(actor, work, &input, None, None, false)??;
    let created = item.pr_ref.is_none() && listed.is_none();
    let rounds = pr_rounds(ledger, &item, work)?;
    let mut out = json!({"work_id": work, "pr": pr, "head": head, "created": created, "steps": steps,
        "pr_rounds": rounds, "unclosed_questions": ledger.answered_in_chat(work)?});
    if starts_review(&item) {
        out["outside_review"] = json!(format!(
            "in the background, unless the push only fixes this review's findings: `daisy-cli \
             reviews wait --pr {pr} --timeout-secs 1200`, then `chaperone reviews record --work \
             {work} --job <job_id>`, or `--none \"<why>\"` when it failed or gave none in time. \
             Ready needs an outcome for each finding: `chaperone finding list --work {work}`, \
             `chaperone finding label`"
        ));
    }
    Ok(Outcome::One(out))
}

pub(crate) fn rewrite_body(
    ledger: &Ledger,
    db: &Path,
    item: &WorkItem,
    pr: &str,
    head: &str,
) -> Result<(), CliError> {
    let wt = Path::new(item.worktree_path.as_deref().unwrap_or_default());
    let rules = pr_rules(Path::new("git"), wt, Instant::now() + RUN_TIMEOUT)?;
    let diff = verdict::newest(ledger, item.id, "diff", head)?;
    let (_, diff) = diff.ok_or_else(|| CliError::Internal(format!("no diff check of {head}")))?;
    let diff = json!(diff);
    let body = rules.head(item.source_key.as_deref().unwrap_or_default())
        + &pr_body(ledger, db, item, Some(pr), head, &diff)?;
    write_body(pr, &body)
}

fn write_body(pr: &str, body: &str) -> Result<(), CliError> {
    let (repo, n) = pr.rsplit_once('#').unwrap_or_default();
    let (path, body) = (format!("repos/{repo}/pulls/{n}"), format!("body={body}"));
    let args = [
        "api",
        &path,
        "-X",
        "PATCH",
        "--silent",
        "--raw-field",
        &body,
    ];
    let done = child::cli("gh", OsStr::new("gh"), &args, FORGE_TIMEOUT, "");
    done.map(drop).map_err(CliError::Internal)
}

/// `rounds since pr open N of R`: the heads `pr open` pushed after the
/// first, not as `--ci-fix` nor only to merge the base ([`review::pr_rounds`]),
/// against the pipeline's `rechecks`; at the cap the lane hands off ready.
fn pr_rounds(ledger: &Ledger, item: &WorkItem, work: i64) -> Result<Option<String>, CliError> {
    let (_, cap) = review::plan(lane_pipeline(item)?).map_err(refuse)?.recheck;
    Ok(review::pr_rounds(ledger, work)?.map(|n| {
        let rounds = format!("rounds since pr open {n} of {cap}");
        match n >= cap {
            true => rounds + "; at the cap: hand off ready with what is open listed",
            false => rounds,
        }
    }))
}

// gh names a PR by its URL: https://github.com/<owner>/<repo>/pull/<n>.
pub(crate) fn pr_of(url: &str) -> Option<String> {
    let (repo, n) = url.trim().split_once("/pull/")?;
    let mut parts = repo.rsplit('/');
    let (name, owner) = (parts.next()?, parts.next()?);
    Some(format!("{owner}/{name}#{n}"))
}

pub(crate) fn request_reviewers(wt: &Path, pr: &str) -> Result<Vec<String>, String> {
    let rules = pr_rules(Path::new("git"), wt, Instant::now() + RUN_TIMEOUT);
    let mut reviewers = match rules {
        Ok(rules) => rules.reviewers,
        Err(crate::worktree::Error::Invalid(e) | crate::worktree::Error::Internal(e)) => {
            return Err(e);
        }
    };
    let Some((repo, n)) = pr.rsplit_once('#').filter(|_| !reviewers.is_empty()) else {
        return Ok(Vec::new());
    };
    let gh = |args: &[&str]| child::cli("gh", OsStr::new("gh"), args, FORGE_TIMEOUT, "");
    let fields = "author,reviewRequests,latestReviews";
    let out = gh(&["pr", "view", n, "--repo", repo, "--json", fields])?;
    let v: Value = serde_json::from_str(&out).map_err(|e| format!("gh pr view: {e}"))?;
    let requested = v["reviewRequests"].as_array().into_iter().flatten();
    let reviewed = v["latestReviews"].as_array().into_iter().flatten();
    let (teams, users): (Vec<_>, Vec<_>) = requested.partition(|r| r["__typename"] == "Team");
    let teams: Vec<&str> = (teams.iter().flat_map(|r| [&r["login"], &r["slug"]]))
        .filter_map(Value::as_str)
        .collect();
    let asked: Vec<&str> = (users.iter().map(|r| &r["login"]))
        .chain(reviewed.map(|r| &r["author"]["login"]))
        .chain([&v["author"]["login"]])
        .filter_map(Value::as_str)
        .collect();
    // A team is `org/team` to `--add-reviewer`; gh may list it by its slug alone.
    let team = |r: &str, t: &&str| {
        t.eq_ignore_ascii_case(r)
            || r.rsplit_once('/')
                .is_some_and(|(_, s)| t.eq_ignore_ascii_case(s))
    };
    reviewers.retain(|r| {
        !asked.iter().any(|a| a.eq_ignore_ascii_case(r)) && !teams.iter().any(|t| team(r, t))
    });
    if !reviewers.is_empty() {
        gh(&[
            "pr",
            "edit",
            n,
            "--repo",
            repo,
            "--add-reviewer",
            &reviewers.join(","),
        ])?;
    }
    Ok(reviewers)
}

/// Only once the caller has checked that the owner asks.
pub fn approve(ledger: &Ledger, work: i64, head: Option<&str>) -> Result<Outcome, CliError> {
    one(ledger.merge_approve(work, head)??)
}

const MADE_BY: &str = "Made by `chaperone pr open` from the ledger.";
const BY_HAND_HEAD: &str = "\nCheck by hand:\n";
const STALE_HEAD: &str = "\nOut of date, in files agents may not edit:\n";

fn by_hand(ledger: &Ledger, item: &WorkItem, head: &str) -> Result<String, CliError> {
    let steps = Card::of(ledger, item.id, Some(head))?.by_hand();
    let steps: String = steps.iter().map(|step| format!("- {step}\n")).collect();
    Ok(match steps.is_empty() {
        true => steps,
        false => BY_HAND_HEAD.to_string() + &steps,
    })
}

/// Not one the lane fixed or proved wrong: that is listed with its outcome, as any other.
fn still_stale(f: &LaneFinding) -> bool {
    f.out_of_date.is_some() && !matches!(f.outcome.as_deref(), Some("fixed" | "wrong"))
}

/// The lines the lane's reviews found out of date in files agents may not edit, each once.
fn out_of_date(ledger: &Ledger, work: i64) -> Result<String, CliError> {
    let (mut seen, mut lines) = (BTreeSet::new(), Vec::new());
    for f in ledger.lane_findings(work)?.into_iter().rev() {
        let unsettled =
            still_stale(&f) && ["open", "verified", "disputed"].contains(&f.status.as_str());
        let (Some(now), Some(path), Some(line)) = (f.out_of_date, f.path, f.line) else {
            continue;
        };
        if unsettled && seen.insert((path.clone(), line)) {
            lines.push(format!("- `{path}:{line}`: {}. Now: {now}\n", f.title));
        }
    }
    lines.reverse();
    Ok(match lines.is_empty() {
        true => String::new(),
        false => STALE_HEAD.to_string() + &lines.concat(),
    })
}

/// [`same_steps`] for a lane a review found such a line on: once it returns, the PR text has it.
pub(crate) fn name_stale(
    ledger: &Ledger,
    db: &Path,
    item: &WorkItem,
    pr: &str,
    head: &str,
) -> Result<(), CliError> {
    let mut found = ledger.lane_findings(item.id)?.into_iter();
    match found.any(|f| f.out_of_date.is_some()) {
        true => same_steps(ledger, db, item, pr, head),
        false => Ok(()),
    }
}

/// Writes the body `pr open` gave `pr` again when its steps by hand are not the card's, or its
/// lines out of date not those of [`out_of_date`]; to a text of someone else's it adds those.
pub(crate) fn same_steps(
    ledger: &Ledger,
    db: &Path,
    item: &WorkItem,
    pr: &str,
    head: &str,
) -> Result<(), CliError> {
    let stale = out_of_date(ledger, item.id)?;
    let opened = review::pr_rounds(ledger, item.id)?.is_some();
    if !opened && stale.is_empty() {
        return Ok(());
    }
    let (repo, n) = pr.rsplit_once('#').unwrap_or_default();
    let path = format!("repos/{repo}/pulls/{n}");
    let args = ["api", &path, "--jq", ".body // \"\""];
    let body = child::cli("gh", OsStr::new("gh"), &args, FORGE_TIMEOUT, "");
    let body = body.map_err(CliError::Internal)?.replace("\r\n", "\n");
    if !opened || !body.contains(MADE_BY) {
        return match body.contains(stale.trim_end()) {
            true => Ok(()),
            false => write_body(pr, &format!("{}\n{stale}", body.trim_end())),
        };
    }
    let hand = by_hand(ledger, item, head)?;
    let same = [(hand, BY_HAND_HEAD), (stale, STALE_HEAD)]
        .into_iter()
        .all(|(section, title)| match section.is_empty() {
            true => !body.contains(title),
            false => body.contains(&(section + "\n")),
        });
    match same {
        true => Ok(()),
        false => rewrite_body(ledger, db, item, pr, head),
    }
}

/// A GitHub lane's issue is closed as `#N` only when `pr` (the PR, once it
/// exists) is in the issue's repo.
fn pr_body(
    ledger: &Ledger,
    db: &Path,
    item: &WorkItem,
    pr: Option<&str>,
    head: &str,
    diff: &Value,
) -> Result<String, CliError> {
    let handoff = ledger.work_handoffs(item.id)?.pop().map(|h| h.handoff);
    let (brief, questions) = handoff.map_or((None, vec![]), |h| (h.brief, h.open_questions));
    let goal = brief.map(|b| b.goal).filter(|g| !g.is_empty());
    let mut body = match ledger.lane_words(item.id)? {
        None => goal.unwrap_or(item.title.clone()) + "\n\n",
        Some(words) => {
            let brief = words.brief;
            let mut said = format!("{}\n\n{}\n\n", brief.goal, words.summary);
            if !brief.decisions.is_empty() {
                let lines: Vec<String> =
                    brief.decisions.iter().map(|d| format!("- {d}\n")).collect();
                said += &format!("Decisions:\n{}\n", lines.concat());
            }
            if let Some(at) = words.commit.filter(|at| at != head) {
                said += &format!(
                    "The lane wrote this at {}, before the head.\n\n",
                    merge::short(&at)
                );
            }
            said
        }
    };
    if !questions.is_empty() {
        let lines: Vec<String> = questions.iter().map(|q| format!("- {q}\n")).collect();
        body += &format!("Open questions at merge:\n{}\n", lines.concat());
    }
    if let Some(key) = &item.source_key {
        // Bare, GitHub links the end of a bot's key as an issue.
        let code = if item.source == bots::SOURCE { "`" } else { "" };
        body += &format!("Tracker: {code}{key}{code}\n\n");
    }
    let issue = item
        .source_id
        .as_deref()
        .filter(|_| item.source == "github");
    let issue = issue.and_then(|id| id.split_once('#'));
    if let Some((repo, n)) = issue.filter(|(r, n)| r.contains('/') && n.parse::<u64>().is_ok()) {
        let pr_repo = pr.and_then(|pr| pr.split_once('#')).map(|(r, _)| r);
        let local = pr_repo.is_some_and(|r| r.eq_ignore_ascii_case(repo));
        body += &format!("Closes {}#{n}\n\n", if local { "" } else { repo });
    }
    let hand = by_hand(ledger, item, head)?;
    let stale = out_of_date(ledger, item.id)?;
    let mut reviewed = String::new();
    if let Some((_, v)) = verdict::newest(ledger, item.id, verdict::EVENT_CHECK, head)? {
        let why = v
            .rest
            .get("why")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let decision = v.rest.get("decision").and_then(Value::as_str);
        if v.rest.get("after_review") == Some(&json!(true)) {
            reviewed = format!("- Verdict: {why}\n");
        } else if let Some(no) = decision.filter(|d| *d != "yes") {
            reviewed = format!("- Verdict: {no}: {why}\n");
        }
    }
    let smoke = verdict::smoke(ledger, &Evidence::beside(db), item.id, head)?;
    let mut smokes = Vec::new();
    if let Some(result) = smoke["harness"]["result"].as_str() {
        smokes.push(format!("harness run {result}"));
    }
    let runs = [&smoke["harness"], &smoke["from"]["harness"]].map(|run| &run["not_run"]);
    if let Some(not_run) = runs.into_iter().find(|n| n.is_array()) {
        smokes.push(format!("not run: {}", suites_said(not_run)));
    }
    let claim = &smoke["lane_claim"];
    if let Some(outcome) = claim["outcome"].as_str() {
        let files = claim["evidence_files"].as_array().map_or(0, Vec::len);
        smokes.push(format!("session claim {outcome}, {files} evidence files"));
    }
    let skips: Vec<_> = verdict::smoke_skips(ledger, item.id)?
        .into_iter()
        .map(|(sha, s)| {
            let (from, note) = (s["from"].as_str(), s["note"].as_str());
            format!(
                "{} ({} code lines since {}): {}",
                merge::short(&sha),
                s["code_lines"],
                merge::short(from.unwrap_or_default()),
                note.unwrap_or_default()
            )
        })
        .collect();
    let skips = match skips.is_empty() {
        true => String::new(),
        false => format!("- Smoke skips: {}\n", skips.join("; ")),
    };
    let assets = diff["asset_files"].as_u64().filter(|n| *n > 0);
    let assets = assets.map_or_else(String::new, |n| format!(", {n} of them assets"));
    let removed = diff["removed_code"].as_u64();
    let removed = removed.map_or_else(String::new, |n| format!(", {n} removed,"));
    let mut tests: Vec<(&str, BTreeSet<&str>, &str)> = Vec::new();
    for c in diff["test_changes_list"].as_array().into_iter().flatten() {
        let [path, kind, why] = ["path", "kind", "reason"].map(|k| c[k].as_str().unwrap_or(""));
        match tests.iter_mut().find(|(p, ..)| *p == path) {
            Some((_, kinds, _)) => drop(kinds.insert(kind)),
            None => tests.push((path, BTreeSet::from([kind]), why)),
        }
    }
    let mut tests: Vec<_> = tests
        .into_iter()
        .map(|(path, kinds, why)| {
            let kinds: Vec<_> = kinds.into_iter().collect();
            format!("{} `{path}` ({why})", kinds.join(", "))
        })
        .collect();
    if diff["test_changes_truncated"] == json!(true) {
        tests.push(format!("{} changes in all", diff["test_changes"]));
    }
    let tests = match tests.is_empty() {
        true => String::new(),
        false => format!("- Test changes: {}\n", tests.join("; ")),
    };
    let unreliable = match ledger.unreliable_tests(item.id)? {
        none if none.is_empty() => String::new(),
        tests => format!(
            "- Unreliable tests (failed, then passed when run once more by themselves): {}\n",
            tests.join("; ")
        ),
    };
    let mut flakes = String::new();
    for (at, names) in ledger.ci_reruns(item.id)? {
        flakes += &format!(
            "- Known flakes that failed in CI on {}, rerun once: {names}\n",
            merge::short(&at)
        );
    }
    let tidied = tidy_lines(ledger, item, head)?;
    let pipeline = lane_pipeline(item)?;
    let cap = review::cut_cap(pipeline);
    // Every round's, the newest copy of a key (a lens's repeat of a point)
    // deciding; a `same_as` repeat leaves the point to its original.
    let mut seen = BTreeSet::new();
    let (mut blocking, mut listed) = (Vec::new(), Vec::new());
    for f in ledger.lane_findings(item.id)?.into_iter().rev() {
        if f.check != "review"
            || f.same_as.is_some()
            || still_stale(&f)
            || !seen.insert(f.finding_key.clone())
        {
            continue;
        }
        let unsettled = ["open", "verified", "disputed"].contains(&f.status.as_str());
        if f.blocks {
            blocking.push(finding_line(f));
        } else if unsettled && (tidied.is_empty() || !f.wording()) {
            listed.push(finding_line(f));
        }
    }
    let mut open = String::new();
    for (title, mut found) in [
        ("Blocking findings still open", blocking),
        ("Open findings, not blocking", listed),
    ] {
        found.reverse();
        if !found.is_empty() {
            open += &format!("\n{title}:\n{}", found.concat());
        }
    }
    let (daisy, none) = ledger.pr_review(item.id)?;
    if let Some(r) = daisy {
        open += &format!(
            "\nDaisy review: job {} on {}, score {}\n",
            r["job"],
            r["head_sha"].as_str().unwrap_or("unknown"),
            Some(&r["score"])
                .filter(|s| !s.is_null())
                .map_or("unknown".into(), Value::to_string)
        );
        for f in ledger.lane_findings(item.id)? {
            if f.check == "pr_review" {
                open += &finding_line(f);
            }
        }
    }
    if let Some(why) = none {
        open += &format!("\nNo daisy review of the head: {why}\n");
    }
    let (mut resolved, mut left) = (String::new(), String::new());
    for f in ledger.lane_findings(item.id)? {
        if f.check == HIGH_RISK && f.waived_by.is_none() {
            continue;
        }
        let risk = f.risk();
        let why = f.reason.unwrap_or_default();
        if let Some(who) = f.waived_by.filter(|_| risk) {
            let kind = f.waiver.unwrap_or_default();
            let at = f.waiver_ref.map_or_else(String::new, |r| format!(" {r}"));
            left += &format!(
                "- {}: {}: {kind}{at}, decided by {who}: {why} (`chaperone finding overturn {} {} --reason <why>` reopens it)\n",
                f.severity, f.title, f.check_event_id, f.finding_key
            );
            continue;
        }
        let how = match (f.status.as_str(), f.waiver.as_deref()) {
            ("waived", Some("deferred")) => format!(
                "deferred, still open: {}: {why}",
                f.waiver_ref.unwrap_or_default()
            ),
            _ => continue,
        };
        resolved += &format!(
            "- {}: {}: {how} (`chaperone finding overturn {} {} --reason <why>` reopens it)\n",
            f.severity, f.title, f.check_event_id, f.finding_key
        );
    }
    if !left.is_empty() {
        open += &format!("\nRisks left by decision:\n{left}");
    }
    let work = item.id;
    let costs = backend::lines(ledger, work)?;
    let costs: String = costs.iter().map(|l| format!("- {l}\n")).collect();
    let second = extra::second(ledger, work)?.said;
    let mut size_why = None;
    if let Some((p, by_lane)) = ledger.size_waiver(work)?
        && !p.rest.contains_key("reason")
    {
        let note = p.rest.get("note").and_then(Value::as_str);
        let note = note.unwrap_or_default();
        size_why = Some(note.to_string());
        if by_lane {
            resolved += &format!(
                "- size reason by the lane: {note} (`chaperone check overturn size --work {work} --reason <why>` reopens it)\n"
            );
        }
    }
    for (agent, what, why) in ledger.size_accepted(work)? {
        resolved += &format!("- {what} accepted by {agent}: {why}\n");
    }
    if !resolved.is_empty() {
        open += &format!("\nResolved without the owner:\n{resolved}");
    }
    let stats = ledger.stats(&Cohort::Work(vec![item.id]), false)??;
    let total = &stats["lanes"][0]["tokens"]["total"];
    let n = |k: &str| {
        total[k]
            .as_i64()
            .map_or("unknown".into(), |n| n.to_string())
    };
    let tokens = match total.is_null() {
        true => "none recorded".into(),
        false => format!(
            "{} fresh input, {} cache write, {} cache read, {} output, in {} sessions",
            n("uncached_input"),
            n("cache_write"),
            n("cache_read"),
            n("output"),
            n("sessions")
        ),
    };
    let over = cap.filter(|cap| diff["code_lines"].as_i64().is_some_and(|n| n > *cap));
    let over = over.map_or_else(String::new, |cap| {
        let why = match cases::send_backs(pipeline) {
            0 => String::new(),
            _ => format!(": {}", size_why.as_deref().unwrap_or("no reason recorded")),
        };
        format!(", over the cap of {cap}{why}")
    });
    let [tier, why] = ["tier", "why"].map(|k| diff["risk"][k].as_str().unwrap_or_default());
    let undo = match tier {
        "high" => {
            ", then undo by hand what a revert does not: data already migrated, a profile or \
                   workflow already in use"
        }
        _ => "",
    };
    body += &format!(
        "- Risk: {tier} ({why})\n- How to revert: `git revert <the commit this PR merges as>`{undo}\n\
         - Size: {} code lines added{removed} and {} test lines in {} files{assets}{over}\n\
         {tests}{tidied}{costs}- Second review: {second}\n- Tests: left to CI\n{unreliable}{flakes}- Smoke: {}\n{skips}{reviewed}- Tokens: {tokens}\n{hand}{stale}{open}\n\
         {MADE_BY}\n",
        diff["code_lines"],
        diff["test_lines"],
        diff["files"],
        if smokes.is_empty() {
            "none".into()
        } else {
            smokes.join("; ")
        },
    );
    Ok(body)
}

/// One finding as the PR body lists it, with the lane's outcome.
fn finding_line(f: LaneFinding) -> String {
    let at = f.path.map_or_else(String::new, |p| match f.line {
        Some(n) => format!(" `{p}:{n}`"),
        None => format!(" `{p}`"),
    });
    let outcome = match (f.outcome, f.reason) {
        (Some(o), why) => {
            let o = match &f.fixed_in {
                Some(sha) => format!("fixed in {}", merge::short(sha)),
                None => o.replace('_', " "),
            };
            format!("{o}: {}", why.unwrap_or_default())
        }
        (None, Some(why)) if f.status != "open" => {
            format!("no outcome given ({}: {why})", f.status)
        }
        (None, _) => "no outcome given".into(),
    };
    format!("- {}: {}{at}: {outcome}\n", f.severity, f.title)
}

/// A `check run` under way, its caller holding the lane's run lock: the
/// lane's worktree and work item, and the input with the commit the lane
/// is on (as a ready handoff reads it), its tree and this executable.
pub(crate) struct Run {
    pub(crate) wt: PathBuf,
    pub(crate) item: WorkItem,
    pub(crate) input: RunInput,
}

/// The name and commit of `branch` (the default branch when None) of `slug`
/// on the forge. No retry at GitHub's limit, which would refuse it too.
pub(crate) fn forge_tip(slug: &str, branch: Option<&str>) -> Result<(String, String), CliError> {
    let (owner, name) = slug.split_once('/').unwrap_or_default();
    let what = branch.map_or("defaultBranchRef".into(), |b| {
        format!("ref(qualifiedName: {})", json!(format!("refs/heads/{b}")))
    });
    let query = format!(
        "query=query {{ repository(owner: {}, name: {}) {{ r: {what} {{ name target {{ oid }} }} }} }}",
        json!(owner),
        json!(name)
    );
    let jq = r#".data.repository.r | "\(.name) \(.target.oid)""#;
    let args = ["api", "graphql", "-f", &query, "--jq", jq];
    let ask = || child::cli("gh", OsStr::new("gh"), &args, RUN_TIMEOUT, "");
    let mut told = ask();
    for wait in [3, 6] {
        if told.as_ref().is_err_and(|e| !github::is_limit(e)) {
            std::thread::sleep(Duration::from_secs(wait));
            told = ask();
        }
    }
    let of = branch.unwrap_or("default branch");
    let told = told.map_err(|e| {
        refuse(format!(
            "could not read {slug}'s {of} to check this clone's base against: {e}; run again"
        ))
    })?;
    match told.trim().split_once(' ') {
        Some((name, sha)) if name != "null" => Ok((name.into(), sha.into())),
        _ => Err(refuse(format!("{slug} has no {of} on the forge"))),
    }
}

/// Refuses unless the base in the clone `wt` is at the forge's commit:
/// `layer`, the branch of a stack's layer below, else the repo's default
/// branch. A ref that differs is fetched once and compared again. One that
/// matches is pinned ([`git::pin`]), so nothing the lane does to the ref
/// later in this process counts. The forge's repo is the ledger's, as the
/// clone's config is the lane's to edit; an item without one is not checked.
/// Not caught: a `gh` or binary the lane, the same user, put on its own `PATH` (#262).
pub(crate) fn real_base(
    slug: Option<&str>,
    wt: &Path,
    layer: Option<&str>,
) -> Result<(), CliError> {
    let Some(slug) = slug else {
        return Ok(());
    };
    let bin = Path::new("git");
    let layer_ref = layer.map(|b| format!("refs/remotes/origin/{b}"));
    let pinned = match &layer_ref {
        Some(full) => git::pinned(full).is_some(),
        None => git::BASES.iter().any(|b| git::pinned(b).is_some()),
    };
    if pinned {
        return Ok(());
    }
    let ours = || -> Result<Option<(String, String)>, CliError> {
        let deadline = Instant::now() + RUN_TIMEOUT;
        let Some(full) = &layer_ref else {
            let found = git::base_commit(bin, wt, deadline);
            let found = found
                .map_err(|_| refuse(format!("could not read the base refs in {}", wt.display())))?;
            return Ok(found.map(|(base, sha)| (base.into(), sha)));
        };
        let sha = git::commit(bin, wt, full, deadline).map_err(refuse)?;
        Ok(sha.map(|sha| (full.clone(), sha)))
    };
    let (mut branch, mut real) = forge_tip(slug, layer)?;
    let mut have = ours()?;
    let mut fetch_failed = String::new();
    if have.as_ref().is_none_or(|(_, sha)| *sha != real) {
        let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
        let args = ["fetch", "-q", "--no-tags", "origin", &refspec];
        if let Err(CliError::Refused(Refusal::InvalidInput(why))) =
            harness_git(wt, &args, Instant::now() + FORGE_TIMEOUT)
        {
            fetch_failed = format!(" ({why})");
        }
        (branch, real) = forge_tip(slug, layer)?;
        have = ours()?;
    }
    let is = match have {
        Some((base, sha)) if sha == real => {
            git::pin(&base, sha);
            return Ok(());
        }
        Some((base, sha)) => format!("{base} is {sha}"),
        None => "base ref is missing".into(),
    };
    Err(refuse(format!(
        "this clone's {is}, {slug}'s {branch} is {real}, after a fetch{fetch_failed}: \
         git fetch origin {branch} (and git remote set-head origin -a), then run again"
    )))
}

pub(crate) fn start_run(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    check: &str,
) -> Result<Run, CliError> {
    let item = ledger.work_get(work, &ledger.now()?)??;
    let wt = item.worktree_path.as_deref();
    let head = observed_head(wt, item.branch.as_deref())?.ok_or_else(|| {
        refuse(format!(
            "work item {work} has no worktree to measure (none recorded, not absolute, or gone)"
        ))
    })?;
    let wt = PathBuf::from(wt.unwrap_or_default());
    let tree = format!("{head}^{{tree}}");
    let args = ["rev-parse", "--verify", &tree];
    let tree = git::git(
        Path::new("git"),
        &wt,
        &args,
        Instant::now() + RUN_TIMEOUT,
        4096,
    )
    .map(|(out, _)| String::from_utf8_lossy(&out).trim().to_string())
    .map_err(|_| refuse(format!("could not read {tree} in {}", wt.display())))?;
    real_base(item.repo_slug.as_deref(), &wt, None)?;
    let mut input = run_input(work, check, head, tree)?;
    input.machine = Some(ran_on(db)?);
    Ok(Run { wt, item, input })
}

pub(crate) fn run_input(
    work: i64,
    check: &str,
    head: String,
    tree: String,
) -> Result<RunInput, CliError> {
    let bin = std::env::current_exe().map_err(LedgerError::from)?;
    Ok(RunInput {
        work,
        check: check.into(),
        head,
        tree,
        bin: bin.display().to_string(),
        version: match env!("CHAPERONE_GIT_SHA") {
            "" => env!("CARGO_PKG_VERSION").into(),
            sha => format!("{}+{sha}", env!("CARGO_PKG_VERSION")),
        },
        started: Some(Instant::now()),
        ..RunInput::default()
    })
}

pub(crate) fn refuse(why: String) -> CliError {
    Refusal::InvalidInput(why).into()
}

/// `check run diff`: the lane's commit (as a ready handoff reads it)
/// against the merge base, committed files only. The per-file list goes to
/// the evidence store, its totals in the payload.
pub(crate) fn run_diff(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    let Run {
        wt,
        item,
        mut input,
    } = start_run(ledger, db, work, "diff")?;
    let (base, files) = changed(ledger, &wt, &item, &input.head)?;
    let found = code_globs(Path::new("git"), &wt, Instant::now() + RUN_TIMEOUT)?;
    // The profile says what code is, so a changed one measures again; so
    // does a record from before one of these measures, and one of a stack's
    // layer before its PR was based on the layer below.
    let measure =
        |f: &crate::worktree::BaseCode| format!("{}+added+tc1+risk2+req1+dep1+why1", f.hash);
    let mut profile = found
        .as_ref()
        .map_or_else(|| "added+tc1+risk2+req1+dep1+why1".into(), measure);
    if base.starts_with("refs/remotes/") {
        profile += &format!("+{base}");
    }
    input.profile = Some(profile);
    let globs = found.as_ref().map_or(&[][..], |f| &f.code);
    let not_code = found.as_ref().map_or(&[][..], |f| &f.not_code);
    let rules = found.as_ref().map_or(&[][..], |f| &f.companions);
    companions(&wt, &base, &input.head, &files, rules)?;
    let snapshots = found.as_ref().map_or(&[][..], |f| &f.snapshots);
    let changes = changed_tests(&wt, &base, &input.head, &files, snapshots)?;
    let tests = found.as_ref().map_or(&[][..], |f| &f.tests);
    let (code, (code_lines, removed_code), test_lines) = code(&files, globs, not_code, tests);
    let asset_globs = found.as_ref().map_or(&[][..], |f| &f.assets);
    let assets = assets(&wt, &files, asset_globs, &base, &input.head)?;
    let required = required_lenses(&wt, &files)?.into_iter();
    let required: Vec<String> = required.map(|(name, _)| name).collect();
    let deploy = found.as_ref().map_or(&[][..], |f| &f.deploy).iter();
    let deploy = deploy.filter(|d| {
        let named = |f: &ChangedFile| d.when.iter().any(|g| glob(g, &f.path));
        files.iter().any(named)
    });
    let deploy: Vec<_> = deploy.map(|d| &d.order).collect();
    let added: u64 = files.iter().filter_map(|f| f.added).sum();
    let removed: u64 = files.iter().filter_map(|f| f.removed).sum();
    input.fields = Map::from_iter([
        ("base".into(), json!(base)),
        ("files".into(), json!(files.len())),
        ("added".into(), json!(added)),
        ("removed".into(), json!(removed)),
        ("code_lines".into(), json!(code_lines)),
        ("removed_code".into(), json!(removed_code)),
        ("test_lines".into(), json!(test_lines)),
        ("changes_code".into(), json!(!code.is_empty())),
        // Binary, or text an attributes rule (`-diff`) hides: no lines
        // counted, so a size gate can refuse rather than trust the totals.
        // An asset is a binary the owner named, so not one of them.
        (
            "uncounted_files".into(),
            json!(files.iter().filter(|f| f.added.is_none()).count() - assets.len()),
        ),
        ("asset_files".into(), json!(assets.len())),
        ("test_changes".into(), json!(changes.len())),
        (
            "test_changes_list".into(),
            json!(changes[..changes.len().min(TEST_CHANGES)]),
        ),
        (
            "test_changes_truncated".into(),
            json!(changes.len() > TEST_CHANGES),
        ),
        (
            "risk".into(),
            json!(risk(&files, &changes, found.as_ref().map(|f| &f.risk))),
        ),
        ("required_reviews".into(), json!(required)),
        ("deploy_order".into(), json!(deploy)),
    ]);
    // One row per line: the store keeps a long text's end, and a cut list
    // still reads line by line.
    let list: String = files
        .iter()
        .map(|f| {
            let mut row = json!({"path": f.path, "added": f.added, "removed": f.removed});
            if assets.contains(&f.path) {
                row["asset"] = json!(true);
            }
            row.to_string() + "\n"
        })
        .collect();
    let stored = Evidence::beside(db).put(&list).map_err(LedgerError::from)?;
    let truncated = json!(stored.truncated);
    input.fields.insert("files_truncated".into(), truncated);
    if let Some(f) = &found {
        let at = json!({"ref": f.base, "commit": f.commit});
        input.fields.insert("profile_base".into(), at);
    }
    input.evidence_ref = Some(stored.hash);
    if let Some(from) = verdict::passing_tests(ledger, work)?
        && from != input.head
    {
        let ci = found.as_ref().filter(|f| !f.mac_suite_here);
        let jobs = ci.map_or(&[][..], |f| &f.ci_tests);
        if no_code_since(&wt, &from, &input.head, globs, not_code, &[]) {
            input
                .fields
                .insert("tests_carried_from".into(), json!(from));
        } else if !jobs.is_empty() && !code.is_empty() {
            let merged = merge_base(&wt, &base, &input.head)?;
            let since = found.as_ref().map_or(&*merged, |f| &f.commit);
            let range = format!("{since}...{}", input.head);
            let args = ["diff", "--name-only", "--no-renames", "-z", &range, "--"];
            let (own, cut) = harness_git(&wt, &args, Instant::now() + RUN_TIMEOUT)?;
            let decides_ci = |path: &str| found.as_ref().is_some_and(|f| f.decides_ci(path));
            if !cut
                && !own.split_terminator('\0').any(decides_ci)
                && remerge(&wt, &from, &merged, &input.head, NO_CONTEXT)?
                    .is_some_and(|diff| diff.is_empty())
            {
                let left = json!({"from": from, "jobs": jobs});
                input.fields.insert("tests_left_to_ci".into(), left);
            }
        }
    }
    let declared = declares(Path::new("git"), &wt, "smoke", Instant::now() + RUN_TIMEOUT)?;
    if let Some(from) = verdict::passing_smoke(ledger, work, declared)?
        && from != input.head
        && no_code_since(&wt, &from, &input.head, globs, not_code, tests)
    {
        input
            .fields
            .insert("smoke_carried_from".into(), json!(from));
    }
    let failed = verdict::failed_smokes(ledger, work)?;
    if !failed.is_empty() {
        let merged = merge_base(&wt, &base, &input.head)?;
        let before = failed.iter().find(|sha| ancestor(&wt, sha, &merged));
        let before = before.map(|sha| ("smoke_failed_before".into(), json!(sha)));
        input.fields.extend(before);
    }
    let ran = ledger.check_run(actor, &input)??;
    if let Some(pr) = &item.pr_ref {
        carry_approval(ledger, db, &wt, &base, (work, pr), &input.head, actor)?;
    }
    one(ran)
}

/// The owner's approval of an earlier commit holds for `head` when only the default branch was
/// merged since, as GitHub has it: the lane can point its PR at a branch of its own. What cannot
/// be read carries none.
fn carry_approval(
    ledger: &Ledger,
    db: &Path,
    wt: &Path,
    base: &str,
    (work, pr): (i64, &str),
    head: &str,
    actor: &Actor,
) -> Result<(), CliError> {
    let found = ledger.approvals_to_carry(work, pr, head)?;
    if found.is_empty() || !git::BASES.contains(&base) {
        return Ok(());
    }
    let Ok(Some(tip)) = default_base(pr) else {
        return Ok(());
    };
    let Ok(base) = merge_base(wt, &tip, head) else {
        return Ok(());
    };
    for from in found {
        let since = (&*base, head);
        let diff = merged_again(db, wt, work, &from.head_sha, since, WHOLE_FILES);
        if matches!(diff, Ok(Some(diff)) if keeps_both_sides(&diff)) {
            ledger.carry_approval(actor, (work, pr), head, &from)??;
            break;
        }
    }
    Ok(())
}

/// A diff that fails or is cut changes some.
fn no_code_since(
    wt: &Path,
    from: &str,
    head: &str,
    globs: &[String],
    not_code: &[String],
    tests: &[String],
) -> bool {
    let args = ["diff", "--name-only", "--no-renames", from, head, "--"];
    let deadline = Instant::now() + RUN_TIMEOUT;
    let Ok((out, false)) = git::git(Path::new("git"), wt, &args, deadline, 1024 * 1024) else {
        return false;
    };
    !String::from_utf8_lossy(&out)
        .lines()
        .filter(|path| is_code(path, globs, not_code) && !tests.iter().any(|g| glob(g, path)))
        .any(|path| !same_code(wt, from, head, path))
}

/// Refuses a commit whose `files` break a companion rule (a file the
/// rule's `when` names changed, none its `needs` names did) unless a lane
/// commit, `base..head`, waives it with a `No-companion: <rule> <why>`
/// trailer whose why is not empty. The log is read only when a rule is broken.
fn companions(
    wt: &Path,
    base: &str,
    head: &str,
    files: &[ChangedFile],
    rules: &[Companion],
) -> Result<(), CliError> {
    let hit = |globs: &[String]| {
        files
            .iter()
            .find(|f| globs.iter().any(|g| glob(g, &f.path)))
    };
    let broken: Vec<_> = rules
        .iter()
        .filter_map(|r| Some((r, hit(&r.when)?)))
        .filter(|(r, _)| hit(&r.needs).is_none())
        .collect();
    if broken.is_empty() {
        return Ok(());
    }
    let given = trailers(wt, base, head, "No-companion")?;
    let waived = |name: &str| given.iter().any(|t| reason(t, name).is_some());
    let why: Vec<_> = broken
        .iter()
        .filter(|(r, _)| !waived(&r.name))
        .map(|(r, f)| {
            let needs = r.needs.join(" or ");
            format!(
                "companion rule {}: {} changed but not {needs}",
                r.name, f.path
            )
        })
        .collect();
    if why.is_empty() {
        return Ok(());
    }
    Err(refuse(format!(
        "{}; change it too, or add a trailer `No-companion: <rule> <why>` to a lane commit",
        why.join("; ")
    )))
}

/// The values of the lane commits' `<key>:` trailers, `base..head`, one per
/// trailer (`unfold`: a continuation line is no trailer of its own). A log
/// past the output limit refuses.
fn trailers(wt: &Path, base: &str, head: &str, key: &str) -> Result<Vec<String>, CliError> {
    let range = format!("{}..{head}", git::base_rev(base));
    let format = format!("--format=%(trailers:key={key},valueonly,unfold)");
    let args = ["log", &format, "--end-of-options", &range, "--"];
    let (log, cut) = harness_git(wt, &args, Instant::now() + RUN_TIMEOUT)?;
    if cut {
        return Err(refuse(format!(
            "the {key} trailer log is over the output limit, so a reason in it cannot be read"
        )));
    }
    Ok(log.lines().map(|l| l.trim().into()).collect())
}

fn held_lines(wt: &Path, facts: &Facts, head: &str) -> Result<Vec<tidy::Held>, CliError> {
    let range = format!("{}..{head}", git::base_rev(&facts.base));
    let format = format!("--format=%x00%H%n%(trailers:key={KEPT},valueonly,unfold)");
    let args = ["log", &format, "--end-of-options", &range, "--"];
    let (log, cut) = harness_git(wt, &args, Instant::now() + RUN_TIMEOUT)?;
    if cut {
        return Err(refuse(format!(
            "the log of {KEPT} trailers is over the output limit"
        )));
    }
    let mut held = Vec::new();
    for commit in log.split('\0') {
        let mut lines = commit.lines();
        let sha = lines.next().unwrap_or_default();
        for kept in lines {
            let mut files = facts.files.iter();
            let named = files.find_map(|f| {
                let (line, why) = kept
                    .strip_prefix(&f.path)?
                    .strip_prefix(':')?
                    .split_once(' ')?;
                Some((&f.path, line.parse::<usize>().ok()?, why.trim()))
            });
            let Some((path, line, why)) = named else {
                continue;
            };
            held.push(tidy::Held {
                path: path.clone(),
                line,
                text: text_at(wt, sha, path).unwrap_or_default(),
                why: why.into(),
            });
        }
    }
    Ok(held)
}

/// The why of a trailer `<name> <why>`; a bare name gives none.
fn reason<'a>(trailer: &'a str, name: &str) -> Option<&'a str> {
    let why = trailer.strip_prefix(name)?.trim_start_matches(':');
    (why.starts_with(char::is_whitespace) && !why.trim().is_empty()).then(|| why.trim())
}

/// What the commit does to tests its base already had
/// ([`test_changes::scan`]), and the snapshots it changes or deletes, each
/// as a payload row with its file's reason. Refuses while a file has none:
/// a `Test-change: <path> <why>` trailer on a lane commit. A diff or a log
/// that cannot be read whole refuses too.
fn changed_tests(
    wt: &Path,
    base: &str,
    head: &str,
    files: &[ChangedFile],
    snapshots: &[String],
) -> Result<Vec<Value>, CliError> {
    let snapshot = |path: &str| {
        SNAPSHOTS.iter().any(|g| glob(g, path)) || snapshots.iter().any(|g| glob(g, path))
    };
    let from = merge_base(wt, base, head)?;
    let options = ["--unified=100", "--src-prefix=a/", "--dst-prefix=b/"];
    let source = |path: &&str| {
        let name = path.rsplit('/').next().unwrap_or_default();
        test_changes::SOURCES.iter().any(|g| glob(g, name))
    };
    let sources: Vec<_> = files.iter().map(|f| &*f.path).filter(source).collect();
    let mut changes = match sources.is_empty() {
        true => Vec::new(),
        false => test_changes::scan(&diff_of(wt, &options, &from, head, &sources)?),
    };
    if files.iter().any(|f| snapshot(&f.path)) {
        let had = diff_of(
            wt,
            &["--name-only", "-z", "--diff-filter=a"],
            &from,
            head,
            &[],
        )?;
        changes.extend(had.split('\0').filter(|p| snapshot(p)).map(|p| TestChange {
            path: p.into(),
            line: None,
            kind: "snapshot_changed",
            name: None,
        }));
    }
    if changes.is_empty() {
        return Ok(Vec::new());
    }
    let given = trailers(wt, base, head, "Test-change")?;
    let mut missing = Vec::new();
    let mut rows = Vec::new();
    for c in &changes {
        match given.iter().find_map(|t| reason(t, &c.path)) {
            Some(why) => {
                let mut row = json!(c);
                row["reason"] = json!(why.chars().take(NOTE_CHARS).collect::<String>());
                rows.push(row);
            }
            None => {
                let line = c.line.map_or_else(String::new, |n| format!(":{n}"));
                let name = c.name.iter().map(|n| format!(" {n}")).collect::<String>();
                missing.push(format!("{} {}{line}{name}", c.kind, c.path));
            }
        }
    }
    if missing.is_empty() {
        return Ok(rows);
    }
    let more = match missing.len().saturating_sub(TEST_CHANGES) {
        0 => String::new(),
        n => format!("; and {n} more"),
    };
    missing.truncate(TEST_CHANGES);
    Err(refuse(format!(
        "test changes need a reason: {}{more}; add a trailer `Test-change: <path> <why>` to a \
         lane commit for each file",
        missing.join("; ")
    )))
}

/// Of `files`, the paths of the assets: no line counts, named by an
/// `[assets]` glob, and binary by git's own test (a NUL in the first 8000
/// bytes) of the blob at `head`, or at `base`'s merge base when deleted.
/// `cat-file` applies no attributes, so text an attributes rule hides is
/// never one; a blob neither side has is none either. Each read has a
/// deadline of its own, and one past it refuses rather than read as no
/// asset. No asset when the diff changes a `.gitattributes`.
pub(crate) fn assets(
    wt: &Path,
    files: &[ChangedFile],
    globs: &[String],
    base: &str,
    head: &str,
) -> Result<Vec<String>, CliError> {
    let attributes = |f: &ChangedFile| f.path.rsplit('/').next() == Some(".gitattributes");
    let named = |f: &&ChangedFile| f.added.is_none() && globs.iter().any(|g| glob(g, &f.path));
    let named: Vec<_> = files.iter().filter(named).collect();
    if named.is_empty() || files.iter().any(attributes) {
        return Ok(Vec::new());
    }
    let base = merge_base(wt, base, head)?;
    let bin = git::git_bin(Instant::now() + RUN_TIMEOUT);
    let first = |rev: &str, path: &str| {
        let blob = format!("{rev}:{path}");
        let args = ["cat-file", "blob", "--end-of-options", &blob];
        match git::git(&bin, wt, &args, Instant::now() + RUN_TIMEOUT, 8000) {
            Ok((bytes, _)) => Ok(Some(bytes)),
            Err(git::Failure::TimedOut) => Err(refuse(format!("git cat-file {blob}: timed out"))),
            Err(_) => Ok(None),
        }
    };
    let mut found = Vec::new();
    for f in named {
        let blob = match first(head, &f.path)? {
            Some(bytes) => Some(bytes),
            None => first(&base, &f.path)?,
        };
        if blob.is_some_and(|bytes| bytes.contains(&0)) {
            found.push(f.path.clone());
        }
    }
    Ok(found)
}

/// Of `files`, the code ones ([`is_code`]),
/// the lines added and the lines removed of those `tests` does not name,
/// and the lines added plus removed of those it does.
pub(crate) fn code<'a>(
    files: &'a [ChangedFile],
    globs: &[String],
    not_code: &[String],
    tests: &[String],
) -> (Vec<&'a str>, (u64, u64), u64) {
    let code = files.iter().filter(|f| is_code(&f.path, globs, not_code));
    code.fold(
        (Vec::new(), (0, 0), 0),
        |(mut paths, (add, rm), test), f| {
            paths.push(f.path.as_str());
            let (a, r) = (f.added.unwrap_or(0), f.removed.unwrap_or(0));
            if tests.iter().any(|g| glob(g, &f.path)) {
                (paths, (add, rm), test + a + r)
            } else {
                (paths, (add + a, rm + r), test)
            }
        },
    )
}

/// A code file: named by `globs` (`[diff] code`), else neither [`NOT_CODE`] nor `not_code`
/// (`[diff] not_code`) names it.
pub(crate) fn is_code(path: &str, globs: &[String], not_code: &[String]) -> bool {
    let named = |globs: &[String]| globs.iter().any(|g| glob(g, path));
    named(globs) || !(NOT_CODE.iter().any(|g| glob(g, path)) || named(not_code))
}

/// The files the commit `head` changes against the merge base, and the
/// base: `diff`'s numstat. A stack's layer is measured against the layer
/// below it ([`stack_base`]): its own commits only.
pub(crate) fn changed(
    ledger: &Ledger,
    wt: &Path,
    item: &WorkItem,
    head: &str,
) -> Result<(String, Vec<ChangedFile>), CliError> {
    let (bin, deadline) = (Path::new("git"), Instant::now() + RUN_TIMEOUT);
    let failed = |e: String| refuse(format!("could not diff {head} in {}: {e}", wt.display()));
    let Some(base) = stack_base(ledger, wt, item, head)? else {
        return commit_files(wt, item.base_sha.as_deref(), head);
    };
    let slug = item.repo_slug.as_deref();
    real_base(slug, wt, base.strip_prefix("refs/remotes/origin/"))?;
    let files = git::files_since(bin, wt, &base, head, deadline, DIFF_BYTES).map_err(failed)?;
    Ok((base, files))
}

/// [`changed`] against the first base this clone has, then `base_sha`.
pub(crate) fn commit_files(
    wt: &Path,
    base_sha: Option<&str>,
    head: &str,
) -> Result<(String, Vec<ChangedFile>), CliError> {
    let (bin, deadline) = (Path::new("git"), Instant::now() + RUN_TIMEOUT);
    git::commit_files(bin, wt, base_sha, head, deadline, DIFF_BYTES)
        .map_err(|e| refuse(format!("could not diff {head} in {}: {e}", wt.display())))
}

/// The remote-tracking ref of the layer below the lane's commit `head`:
/// the base of the open PR on the lane's branch when it is none of
/// [`git::BASES`]. With no PR, its ledger parent's branch
/// ([`Ledger::work_stack_parent`]), else the nearest other branch on origin
/// whose tip is one of the lane's own commits and has an open PR. None for
/// a lane on the base. A failed gh call, or a base or parent this clone has
/// not fetched, refuses: the lane's own lines are not known then.
fn stack_base(
    ledger: &Ledger,
    wt: &Path,
    item: &WorkItem,
    head: &str,
) -> Result<Option<String>, CliError> {
    let branch = item.branch.as_deref();
    if let Some(branch) = branch
        && on_origin(wt, branch)?.is_some()
        && let Some(base) = open_pr_base(wt, item, branch)?
    {
        if git::BASES.contains(&&*format!("origin/{base}")) {
            return Ok(None);
        }
        let missing = || {
            refuse(format!(
                "the PR on {branch} is based on {base}, which this clone has not fetched: \
                 git fetch origin {base}"
            ))
        };
        return on_origin(wt, &base)?.ok_or_else(missing).map(Some);
    }
    if let Some(parent) = ledger.work_stack_parent(item.id)? {
        let missing = || {
            refuse(format!(
                "the lane's stack parent is on {parent}, which this clone does not have on \
                 origin: push it, or git fetch origin {parent}"
            ))
        };
        return on_origin(wt, &parent)?.ok_or_else(missing).map(Some);
    }
    let deadline = Instant::now() + RUN_TIMEOUT;
    let refs = [
        "for-each-ref",
        "--format=%(objectname) %(refname:lstrip=3)",
        "refs/remotes/origin",
    ];
    let (refs, _) = harness_git(wt, &refs, deadline)?;
    let mut tips = BTreeMap::<&str, Vec<&str>>::new();
    for (sha, name) in refs.lines().filter_map(|l| l.split_once(' ')) {
        if name != "HEAD" && Some(name) != branch {
            tips.entry(sha).or_default().push(name);
        }
    }
    if tips.is_empty() {
        return Ok(None);
    }
    let not = git::BASES.map(|b| format!("^{}", git::base_rev(b)));
    let mut args = vec!["rev-list", "--topo-order", "--ignore-missing", head];
    args.extend(not.iter().map(String::as_str));
    let (own, _) = harness_git(wt, &args, deadline)?;
    for name in own
        .lines()
        .flat_map(|sha| tips.remove(sha).unwrap_or_default())
    {
        if open_pr_base(wt, item, name)?.is_some() {
            return Ok(Some(format!("refs/remotes/origin/{name}")));
        }
    }
    Ok(None)
}

/// `refs/remotes/origin/<branch>` when this clone has it.
fn on_origin(wt: &Path, branch: &str) -> Result<Option<String>, CliError> {
    let full = format!("refs/remotes/origin/{branch}");
    let found = git::commit(Path::new("git"), wt, &full, Instant::now() + RUN_TIMEOUT);
    Ok(found.map_err(refuse)?.map(|_| full))
}

/// gh fills `{owner}/{repo}` from the worktree. Encoded, as gh also replaces the `:repo` of a plain `head=o:repo-x`.
fn open_prs_on(slug: Option<&str>, branch: &str) -> String {
    let slug = slug.unwrap_or("{owner}/{repo}");
    let owner = slug.split('/').next().unwrap_or_default();
    let encoded = |b: u8| match b {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'/' => {
            char::from(b).to_string()
        }
        _ => format!("%{b:02X}"),
    };
    let branch: String = branch.bytes().map(encoded).collect();
    format!("repos/{slug}/pulls?state=open&head={owner}%3A{branch}")
}

/// The base branch of the open PR on `branch`, None when it has none.
fn open_pr_base(wt: &Path, item: &WorkItem, branch: &str) -> Result<Option<String>, CliError> {
    // Costs no GraphQL points.
    let path = open_prs_on(item.repo_slug.as_deref(), branch);
    let failed = |why: &str| CliError::Internal(format!("gh api {path}: {why}"));
    let mut cmd = Command::new("gh");
    cmd.args(["api", &path, "--jq", ".[0].base.ref // \"\""]);
    cmd.current_dir(wt);
    let deadline = Instant::now() + FORGE_TIMEOUT;
    let base = match child::run_input(&mut cmd, None, deadline, 4096) {
        Ok(done) if done.status.success() => String::from_utf8_lossy(&done.out).trim().to_string(),
        Ok(done) => return Err(failed(String::from_utf8_lossy(&done.err).trim())),
        Err(child::Failed::TimedOut) => return Err(failed("timed out")),
        Err(child::Failed::Spawn(e) | child::Failed::Wait(e)) => {
            return Err(failed(&e.to_string()));
        }
    };
    Ok(Some(base).filter(|b| !b.is_empty()))
}

/// `check run tests` (or `smoke` or `fits`, `check` naming the profile's table and
/// the event's check): the `[tests]` commands of the base branch's profile
/// (or its `changed` argv in their place, given the merge base, the head and
/// the changed paths), then those of its suites that are not among them, in order, in a fresh checkout of the lane's commit that
/// the harness makes and removes, then the checkout must still be at that
/// commit with no change or new untracked file. A suite this machine cannot
/// run is named in `not_run`; with nothing else to run, it is `skipped`. A pass on the same commit
/// and profile replays without running anything. A run that times out
/// failed: the tests did not pass on that tree. No profile or table, a
/// checkout that cannot be made or a command that cannot start writes
/// nothing. `fits` runs on the merge of that commit and the lane's base as
/// GitHub has it, and any result but of a command that never
/// exited replays for the two, unless a failed one is to run `again`.
fn run_tests(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    actor: &Actor,
    check: &str,
    again: bool,
) -> Result<Outcome, CliError> {
    let Run {
        wt,
        item,
        mut input,
    } = start_run(ledger, db, work, check)?;
    let base = commands_in(Path::new("git"), &wt, check, Instant::now() + RUN_TIMEOUT)?;
    input.profile = Some(base.hash.clone());
    let onto = (check == FITS)
        .then(|| base_tip(ledger, &wt, &item, &input.head))
        .transpose()?;
    if let Some(onto) = &onto {
        input.profile = Some(format!("{}+{onto}", base.hash));
        input.again = again;
    }
    // The merge base joins the run key: a moved base selects other tests.
    let selected = match &base.tests.changed {
        Some(argv) => {
            let (from, files) = changed(ledger, &wt, &item, &input.head)?;
            let from = merge_base(&wt, &from, &input.head)?;
            input.profile = Some(format!("{}+{from}", base.hash));
            Some((argv, from, files))
        }
        None => None,
    };
    let (suites, not_run) = base.tests.suites_here();
    if !not_run.is_empty() {
        // A machine that can run more since then runs them, not a replay.
        let without = Sha256::digest(json!(not_run).to_string());
        let profile = input.profile.unwrap_or_default();
        input.profile = Some(format!("{profile}-{without:x}"));
        input.fields.insert("not_run".into(), json!(not_run));
    }
    let key = ledger.run_key(&input)?;
    if let Some(stored) = ledger.run_replay(&key)? {
        return one(stored);
    }
    let base_at = json!({"ref": base.base, "commit": base.commit});
    input.fields.insert("profile_base".into(), base_at);
    if let Some(onto) = &onto {
        input.fields.insert("base".into(), json!(onto));
    }
    if base.tests.commands.is_empty() && suites.is_empty() {
        input.fields.insert("reason".into(), json!("machine"));
        return one(ledger.finish_run(actor, &input, false, &key)??);
    }
    let slot = (check != "smoke")
        .then(|| test_slot(actor, work, item.repo_slug.clone(), check))
        .transpose()?;
    let tests = &base.tests;
    let timeout = tests
        .timeout_secs
        .map_or(TESTS_TIMEOUT, Duration::from_secs);
    let deadline = Instant::now() + timeout;
    let db = std::path::absolute(db).map_err(LedgerError::from)?;
    let home = db.parent().unwrap_or(Path::new("/"));
    let name = format!("lane-{work}");
    let checkout = lane_checkout(&db, &wt, &name, &input.head, deadline)?;
    input.checkout_ms = Some(checkout.ms);
    let mut env: Vec<_> = tests
        .target_dir
        .as_ref()
        .map(|var| {
            let lane_target = home.join("targets").join(format!("lane-{work}"));
            (OsString::from(var), lane_target.into_os_string())
        })
        .into_iter()
        .collect();
    env.extend(
        slot.as_ref()
            .map(|(n, _, _)| ("CHAPERONE_SLOT".into(), n.into())),
    );
    if check == "smoke" {
        env.extend(slot::repo_env(&item));
    }
    let mut commands = match &selected {
        Some((argv, from, files)) => {
            let list = checkout.dir.join(".git").join("chaperone-changed");
            let paths: String = files.iter().map(|f| f.path.clone() + "\n").collect();
            std::fs::write(&list, paths).map_err(LedgerError::from)?;
            env.extend([
                ("CHAPERONE_BASE".into(), from.into()),
                ("CHAPERONE_HEAD".into(), (&input.head).into()),
                ("CHAPERONE_CHANGED".into(), list.into_os_string()),
            ]);
            vec![(*argv).clone()]
        }
        None => tests.commands.clone(),
    };
    let extra = suites.into_iter().filter(|c| !commands.contains(c));
    let extra: Vec<_> = extra.collect();
    commands.extend(extra);
    let edited = |names: &BTreeSet<String>| {
        let (base, _) = changed(ledger, &wt, &item, &input.head)?;
        edited(&wt, &base, &input.head, names)
    };
    let rerun = base.rerun.as_ref().map(|r| (r, &edited as &Edited));
    let (head, conflicts) = match &onto {
        Some(onto) => merge_in(&checkout.dir, &wt, onto, &input.head, deadline)?,
        None => (input.head.clone(), Vec::new()),
    };
    let ran = if conflicts.is_empty() {
        run_commands(&commands, &checkout.dir, env, deadline, rerun)?
    } else {
        let text = format!("files in conflict:\n{}\n", conflicts.join("\n"));
        Ran {
            why: text.clone(),
            text,
            ..Ran::default()
        }
    };
    let (passed, after, text) = left_clean(&ran, &checkout.dir, &head, deadline)?;
    drop(checkout);
    let slot = slot.map(|(_, _, fields)| fields);
    let stored = Evidence::beside(&db)
        .put(&text)
        .map_err(LedgerError::from)?;
    input.evidence_ref = Some(stored.hash);
    let suites = base.tests.suites.iter().filter(|suite| {
        let here = !not_run.iter().any(|s| s["name"] == suite.name);
        let started = |argv| ran.commands.iter().any(|c| c["argv"] == json!(argv));
        here && suite.commands.iter().any(started)
    });
    let suites: Vec<_> = suites.map(|suite| &suite.name).collect();
    if !suites.is_empty() {
        input.fields.insert("suites".into(), json!(suites));
    }
    let result = match (passed, conflicts.is_empty()) {
        (true, _) => "pass",
        (false, true) => "fail",
        (false, false) => "conflict",
    };
    input.fields.extend([
        ("result".into(), json!(result)),
        ("commands".into(), json!(ran.commands)),
        ("timed_out".into(), json!(ran.timed_out)),
        (
            "output_truncated".into(),
            json!(ran.cut || stored.truncated),
        ),
    ]);
    input.fields.extend(after);
    if let Some(slot) = slot {
        input.fields.insert("slot".into(), slot);
    }
    if check == "tests" {
        let scope = if selected.is_some() {
            "changed"
        } else {
            "full"
        };
        input.fields.insert("scope".into(), json!(scope));
        let unreliable = json!(ran.unreliable);
        input.fields.insert("unreliable".into(), unreliable);
    }
    if let Some((_, from, _)) = selected {
        input.fields.insert("changed_base".into(), json!(from));
    }
    if onto.is_some() && !ran.passed {
        input.fields.insert("why".into(), json!(ran.why));
    }
    one(ledger.check_run(actor, &input)??)
}

/// Whether `ran` passed and left the checkout `dir` at `head` and clean, the event's fields on
/// that, and the text to store.
pub(crate) fn left_clean(
    ran: &Ran,
    dir: &Path,
    head: &str,
    deadline: Instant,
) -> Result<(bool, Map<String, Value>, String), CliError> {
    let mut after = Map::from_iter(
        ["dirty", "head_moved", "ignored_files", "status_cut"].map(|k| (k.into(), Value::Null)),
    );
    if !ran.passed {
        return Ok((false, after, ran.text.clone()));
    }
    let found = tree_after(dir, head, deadline)?;
    after.extend([
        ("dirty".into(), json!(found.dirty)),
        ("head_moved".into(), json!(found.head_moved)),
        ("ignored_files".into(), json!(found.ignored)),
        ("status_cut".into(), json!(found.cut)),
    ]);
    let passed = !(found.dirty || found.head_moved || found.cut);
    // First: the store keeps a long text's end, the commands' output.
    Ok((passed, after, found.listing + &ran.text))
}

/// The commit the base of lane `item` is at on GitHub.
fn base_tip(ledger: &Ledger, wt: &Path, item: &WorkItem, head: &str) -> Result<String, CliError> {
    if item.repo_slug.is_none() {
        return Err(refuse(format!(
            "work item {} has no repo, so its base cannot be compared with GitHub's",
            item.id
        )));
    }
    let base = git::base_rev(&changed(ledger, wt, item, head)?.0);
    git::commit(Path::new("git"), wt, &base, Instant::now() + RUN_TIMEOUT)
        .map_err(refuse)?
        .ok_or_else(|| refuse(format!("{} has no commit {base}", wt.display())))
}

/// Merges `base`, read from the clone `lane`, into the checkout `dir` at `head`: the commit it
/// is at then, or the files in conflict, with nothing merged.
fn merge_in(
    dir: &Path,
    lane: &Path,
    base: &str,
    head: &str,
    deadline: Instant,
) -> Result<(String, Vec<String>), CliError> {
    let lane = lane.to_string_lossy();
    harness_git(dir, &["fetch", "-q", "--no-tags", &lane, base], deadline)?;
    let conflicts = git::conflicts(Path::new("git"), dir, base, head, deadline).map_err(refuse)?;
    if !conflicts.is_empty() {
        return Ok((head.into(), conflicts));
    }
    for args in [
        &["config", "user.name", "chaperone"][..],
        &["config", "user.email", "chaperone@localhost"],
        &[
            "merge",
            "-q",
            "--no-ff",
            "--no-gpg-sign",
            "--no-verify-signatures",
            "-m",
            FITS,
            base,
        ],
    ] {
        harness_git(dir, args, deadline)?;
    }
    let (now, _) = harness_git(dir, &["rev-parse", "--verify", "HEAD"], deadline)?;
    Ok((now.trim().into(), conflicts))
}

/// The first of the failed tests `names` that the lane's diff added or
/// changed, or that no source file is seen to define.
pub(crate) fn edited(
    wt: &Path,
    base: &str,
    head: &str,
    names: &BTreeSet<String>,
) -> Result<Option<String>, CliError> {
    const WHOLE: [&str; 3] = ["--unified=1000000", "--src-prefix=a/", "--dst-prefix=b/"];
    let patch = diff_of(wt, &WHOLE, &merge_base(wt, base, head)?, head, &[])?;
    let args = ["hash-object", "-t", "tree", "--stdin"];
    let (empty, _) = harness_git(wt, &args, Instant::now() + RUN_TIMEOUT)?;
    for name in names {
        let mut yes = test_changes::edited(&patch, name);
        if yes.is_none() {
            let last = name.rsplit([':', '>']).next().unwrap_or_default().trim();
            let holding = format!("-S{last}");
            let options = [&WHOLE[..], &[&holding]].concat();
            let holds = diff_of(wt, &options, empty.trim(), head, &[])?;
            yes = test_changes::edited(&holds, name).map(|_| false);
        }
        if yes != Some(false) {
            return Ok(Some(name.clone()));
        }
    }
    Ok(None)
}

/// One of the machine's heavy slots for lane `work`, one at a time on its
/// `repo` (none inside a slot already), the slot number its commands run
/// inside, and the event's `slot`. Taken before the deadline is set, so the wait
/// is not timed (#306).
pub(crate) fn test_slot(
    actor: &Actor,
    work: i64,
    repo: Option<String>,
    check: &str,
) -> Result<(String, Option<Held>, Value), CliError> {
    if let Some(n) = slot::inherited() {
        let fields = json!({"slots": slot::limit()?, "wait_ms": 0, "inherited": n});
        return Ok((n, None, fields));
    }
    let started = Instant::now();
    let command = format!("check run {check} --work {work}");
    let held = slot::take(&Entry {
        repo,
        rule: Some(Rule::Alone),
        ..Entry::new(actor.agent.clone().unwrap_or_else(|| "-".into()), command)
    })?;
    let wait_ms = started.elapsed().as_millis() as u64;
    let fields = json!({"slots": held.limit, "wait_ms": wait_ms});
    Ok((held.n.to_string(), Some(held), fields))
}

/// `check run review`: the lane's reviews (`review::record`) in the harness's
/// checkout of the lane's commit, on the files `diff` counts. A diff past
/// 16 MiB writes nothing.
fn run_review(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    actor: &Actor,
    meanwhile: &dyn Fn(),
) -> Result<Outcome, CliError> {
    let Run {
        wt,
        item,
        mut input,
    } = start_run(ledger, db, work, "review")?;
    let pipeline = lane_pipeline(&item)?;
    let mut plan = review::plan(pipeline).map_err(refuse)?;
    let (base, files) = changed(ledger, &wt, &item, &input.head)?;
    let (required, not_needed) = extra_lenses(pipeline, &wt, &input.head, &files)?;
    let bar = test_bar(&wt)?;
    let notes = notes(&wt)?.map(|n| n.text);
    plan.require(pipeline, &required, bar.as_deref(), notes.as_deref());
    plan.not_needed = not_needed;
    if ledger.risk(work, &input.head)?.tier == Tier::High {
        plan.second = review::second(pipeline).map_err(refuse)?;
    }
    insert_patch_id(ledger, db, &wt, &base, &mut input)?;
    let lines = after_review_lines(ledger, &wt, work, (&base, &files), &input.head)?;
    input
        .fields
        .insert(review::AFTER_REVIEW_LINES.into(), lines);
    if let Some(stored) = review::replay(ledger, actor, &mut input, &plan)?? {
        return one(stored);
    }
    can_pass(ledger, &wt, work, &input.head)?;
    let (checkout, mut facts) = change(ledger, db, &wt, &item, &input.head)?;
    input.checkout_ms = Some(checkout.ms);
    let recheck = input.fields.contains_key(review::RECHECKED_FROM);
    let last = review::reviewed(ledger, work)?;
    facts.since = since(&checkout.dir, last, &facts, recheck)?;
    facts.cases = review::cases(ledger, &Evidence::beside(db), work, &input.head)?;
    facts.cases += &tidy::doubts(ledger, work, &checkout.dir)?;
    facts.test_bar = bar;
    let claude = claude(Some((ledger, db)), &plan.lenses)?;
    plan.extra = extra_reviewers(Some(ledger), &wt)?;
    for reviewer in &mut plan.extra {
        reviewer.again = plan.second.is_some();
    }
    let store = Evidence::beside(db);
    let recorded = review::record(
        ledger,
        actor,
        input,
        &plan,
        &claude,
        &checkout.dir,
        &facts,
        &store,
        meanwhile,
    )??;
    ledger.stop_used_up(actor, &recorded)??;
    one(recorded)
}

/// Tests that never ran do not refuse: `verify` runs them after the review, so no decision is
/// caused by running early.
fn can_pass(ledger: &Ledger, wt: &Path, work: i64, head: &str) -> Result<(), CliError> {
    let facts = ledger.project(work, Some(head))?;
    let Fact::Bool(changes_code) = *facts.get("commit.changes_code") else {
        return Err(refuse(format!(
            "commit {head} has no harness diff: `chaperone check run diff --work {work}` first"
        )));
    };
    if let Fact::Int(n @ 1..) = facts.get("commit.uncounted_files") {
        return Err(refuse(format!(
            "commit {head} has {n} uncounted (binary) files no `[assets]` glob names; the \
             pipeline allows none, so no review runs on it"
        )));
    }
    let needs_tests = changes_code && facts.get("tests.carried") != &Fact::Bool(true);
    for (check, needed) in [("smoke", true), ("tests", needs_tests)] {
        if needed && facts.get(&format!("{check}.passed")) == &Fact::Bool(false) {
            let run = verdict::newest(ledger, work, check, head)?;
            let why = run.map_or(format!("{check} failed"), |(_, p)| failed(check, &json!(p)));
            return Err(refuse(format!("no review runs on commit {head}: {why}")));
        }
    }
    if !changes_code || matches!(facts.get("smoke.from"), Fact::Str(_)) {
        return Ok(());
    }
    let (fact, lacks) = match declares(Path::new("git"), wt, "smoke", Instant::now() + RUN_TIMEOUT)?
    {
        true => (
            "smoke.passed",
            "a harness smoke that passed (`check run smoke`; the base profile declares `[smoke]`)"
                .into(),
        ),
        false => {
            let item = ledger.work_get(work, &ledger.now()?)??;
            let n = review::limit(lane_pipeline(&item)?, SMOKE_SKIP_LINES).map_err(refuse)?;
            let lacks = format!(
                "a smoke claim (`chaperone verify --smoke <script>`, or, under {n} changed code \
                 lines since the last passing smoke, `chaperone check record --work {work} --check \
                 smoke --head {head} --outcome skipped --reason small_change --note \"<why that \
                 smoke still shows the change>\"`)"
            );
            ("smoke.claimed", lacks)
        }
    };
    match facts.get(fact) {
        Fact::Bool(true) => Ok(()),
        _ => Err(refuse(format!(
            "commit {head} needs {lacks} first: its review decides the merge, so it runs after \
             the smoke"
        ))),
    }
}

/// The base profile's `[review] test_bar`.
fn test_bar(wt: &Path) -> Result<Option<String>, CliError> {
    let found = code_globs(Path::new("git"), wt, Instant::now() + RUN_TIMEOUT)?;
    Ok(found.and_then(|f| f.test_bar))
}

pub(crate) fn extra_reviewers(
    ledger: Option<&Ledger>,
    wt: &Path,
) -> Result<Vec<Reviewer>, CliError> {
    let found = code_globs(Path::new("git"), wt, Instant::now() + RUN_TIMEOUT)?;
    let (from, listed) = match found.and_then(|f| f.extra) {
        Some(listed) => ("[review] extra", listed),
        None => {
            let listed = std::env::var("CHAPERONE_EXTRA_REVIEWERS").unwrap_or_default();
            let names = listed.split(',').map(str::trim).filter(|n| !n.is_empty());
            let names = names.map(String::from).collect();
            ("CHAPERONE_EXTRA_REVIEWERS", names)
        }
    };
    let known = extra::names();
    if let Some(name) = listed.iter().find(|n| !known.contains(&n.as_str())) {
        let known = known.join(", ");
        return Err(refuse(format!("{from} names {name:?}, not one of {known}")));
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let reviewer = |name: String| {
        Ok(Reviewer {
            bin: on_path(&name),
            bwrap: on_path("bwrap"),
            home: home.clone(),
            resting: match ledger {
                Some(ledger) => extra::resting(ledger, &name)?,
                None => None,
            },
            again: false,
            name,
        })
    };
    let names = BTreeSet::from_iter(listed).into_iter();
    names.map(reviewer).collect()
}

/// The base branch's `REVIEW.md`.
pub(crate) fn notes(wt: &Path) -> Result<Option<ReviewNotes>, CliError> {
    Ok(review_notes(
        Path::new("git"),
        wt,
        Instant::now() + RUN_TIMEOUT,
    )?)
}

/// Of `files`, the paths `notes`' `skip` names.
pub(crate) fn skipped(files: &[ChangedFile], notes: Option<&ReviewNotes>) -> Vec<String> {
    let skip = notes.map_or(&[][..], |n| &n.skip);
    let named = |f: &&ChangedFile| skip.iter().any(|g| glob(g, &f.path));
    files.iter().filter(named).map(|f| f.path.clone()).collect()
}

/// What changed since the reviewed commit `last`. On a `recheck` of a [`base_merge`], only the
/// lane's own files.
pub(crate) fn since(
    dir: &Path,
    last: Option<String>,
    facts: &Facts,
    recheck: bool,
) -> Result<Option<Since>, CliError> {
    let (base, head) = (&facts.base, &facts.head);
    let Some(last) = reviewed_before(dir, last, head) else {
        return Ok(None);
    };
    let base_merge = recheck && base_merge(dir, &last, base, head)?;
    let diff = if base_merge {
        let own = own_files(dir, &last, base, &facts.files)?;
        let own: Vec<_> = own.iter().map(String::as_str).collect();
        match own.is_empty() {
            true => String::new(),
            false => diff_of(dir, &[], &last, head, &own)?,
        }
    } else if ancestor(dir, base, &last) {
        diff(dir, &last, head)?
    } else {
        return Ok(None);
    };
    Ok(Some(Since {
        last,
        diff,
        base_merge,
    }))
}

fn base_merge(dir: &Path, last: &str, base: &str, head: &str) -> Result<bool, CliError> {
    Ok(remerge(dir, last, base, head, NO_CONTEXT)?.is_some_and(|diff| only_resolves(&diff)))
}

const NO_CONTEXT: &str = "-U0";
const WHOLE_FILES: &str = "-U1000000000";

/// None for a diff git cannot make (before 2.35) or that is cut. Read from the commits alone,
/// never the lane's word.
fn remerge(
    dir: &Path,
    last: &str,
    base: &str,
    head: &str,
    context: &str,
) -> Result<Option<String>, CliError> {
    if !ancestor(dir, last, head) || ancestor(dir, base, last) {
        return Ok(None);
    }
    let not = [format!("^{last}"), format!("^{base}")];
    let range = [head, &not[0], &not[1]];
    let deadline = Instant::now() + RUN_TIMEOUT;
    let args = [&["rev-list", "--parents"][..], &range].concat();
    let (own, cut) = harness_git(dir, &args, deadline)?;
    if cut || own.lines().any(|l| l.split(' ').count() != 3) {
        return Ok(None);
    }
    // With diff3 in the user's config a resolution that puts the old lines back adds none.
    let args = [
        "-c",
        "merge.conflictStyle=merge",
        "log",
        "--remerge-diff",
        "--format=",
        context,
        "--inter-hunk-context=0",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--ignore-submodules=none",
    ];
    let args = [&args[..], &range].concat();
    let Ok((diff, false)) = git::git(Path::new("git"), dir, &args, deadline, DIFF_BYTES) else {
        return Ok(None);
    };
    Ok(Some(String::from_utf8_lossy(&diff).into_owned()))
}

/// Whether each file of a `-U0` `--remerge-diff` has hunks and each hunk
/// takes out a conflict marker.
fn only_resolves(diff: &str) -> bool {
    let marker = |l: &str| {
        ["-<<<<<<<", "-|||||||", "-=======", "->>>>>>>"]
            .iter()
            .any(|m| l.starts_with(m))
    };
    let files = format!("\n{diff}");
    files.split("\ndiff --git ").skip(1).all(|file| {
        let mut hunks = file.split("\n@@ ").skip(1).peekable();
        hunks.peek().is_some() && hunks.all(|h| h.lines().any(marker))
    })
}

/// Stricter than [`only_resolves`], on a [`WHOLE_FILES`] diff: a line goes only from inside a
/// conflict, and all that went from it, no more and no less, are added again there.
fn keeps_both_sides(diff: &str) -> bool {
    let files = format!("\n{diff}");
    files.split("\ndiff --git ").skip(1).all(|file| {
        let mut hunks = file.split("\n@@ ");
        let same_mode = hunks
            .next()
            .is_some_and(|header| !header.contains(" mode "));
        let lines: Vec<_> = hunks.flat_map(|h| h.split('\n').skip(1)).collect();
        same_mode && !lines.is_empty() && conflicts_only(&lines)
    })
}

fn conflicts_only(lines: &[&str]) -> bool {
    let (mut inside, mut may_add) = (false, false);
    // Of one conflict: git can show a line added before it shows it cut.
    let (mut cut, mut added) = (Vec::new(), Vec::new());
    let settled = |cut: &mut Vec<&str>, added: &mut Vec<&str>| {
        cut.sort_unstable();
        added.sort_unstable();
        let same = cut == added;
        cut.clear();
        added.clear();
        same
    };
    for line in lines {
        let ends = |l: &str| l.starts_with(">>>>>>> ");
        let fine = match line.split_at_checked(1) {
            Some(("-", l)) if inside => {
                inside = !ends(l);
                if inside && l != "=======" {
                    cut.push(l);
                }
                true
            }
            Some(("-", l)) => {
                (inside, may_add) = (true, true);
                l.starts_with("<<<<<<< ") && settled(&mut cut, &mut added)
            }
            Some(("+", l)) => {
                added.push(l);
                may_add
            }
            Some((" ", l)) if inside => !ends(l) && l != "=======",
            Some((" ", _)) => {
                may_add = false;
                true
            }
            _ => true,
        };
        if !fine {
            return false;
        }
    }
    !inside && settled(&mut cut, &mut added)
}

/// Whether `globs` name each file of a diff made without renames.
fn only_in(diff: &str, globs: &[String]) -> bool {
    let mut files = diff.lines().filter_map(|l| l.strip_prefix("diff --git "));
    files.all(|both| {
        let path = both.get(2..both.len() / 2).unwrap_or_default();
        both == format!("a/{path} b/{path}") && globs.iter().any(|g| glob(g, path))
    })
}

/// The files the lane changes at its head (`files`) or changed at `last`,
/// before it merged `base`: a merge that took the base's version of one
/// leaves it out of `files`.
fn own_files(
    dir: &Path,
    last: &str,
    base: &str,
    files: &[ChangedFile],
) -> Result<BTreeSet<String>, CliError> {
    let (bin, deadline) = (Path::new("git"), Instant::now() + RUN_TIMEOUT);
    let from = merge_base(dir, base, last)?;
    let before = git::files_since(bin, dir, &from, last, deadline, DIFF_BYTES)
        .map_err(|e| refuse(format!("could not diff {from} to {last}: {e}")))?;
    let all = files.iter().chain(&before);
    Ok(all.map(|f| f.path.clone()).collect())
}

/// The code lines added and removed from the commit a session of the lane
/// last reviewed ([`review::reviewed`]) to `head` in its worktree `wt`, as
/// `diff` counts code ([`code`]), after a merge of the lane's `base` only in
/// [`own_files`] (`own` those at `head`); null when that commit is not
/// [`reviewed_before`] it (after a rebase).
fn after_review_lines(
    ledger: &Ledger,
    wt: &Path,
    work: i64,
    (base, own): (&str, &[ChangedFile]),
    head: &str,
) -> Result<Value, CliError> {
    let base = merge_base(wt, base, head)?;
    let last = review::reviewed(ledger, work)?;
    let Some(last) = reviewed_before(wt, last, head) else {
        return Ok(Value::Null);
    };
    let (bin, deadline) = (Path::new("git"), Instant::now() + RUN_TIMEOUT);
    let mut files = git::files_since(bin, wt, &last, head, deadline, DIFF_BYTES)
        .map_err(|e| refuse(format!("could not diff {last} to {head}: {e}")))?;
    if !ancestor(wt, &base, &last) {
        let own = own_files(wt, &last, &base, own)?;
        files.retain(|f| own.contains(&f.path));
    }
    let found = code_globs(bin, wt, deadline)?;
    let globs = found.as_ref().map_or((&[][..], &[][..], &[][..]), |f| {
        (&f.code, &f.not_code, &f.tests)
    });
    let (_, (added, removed), _) = code(&files, globs.0, globs.1, globs.2);
    Ok(json!(added + removed))
}

/// The reviewed commit `last`, when it is not `head` and is an ancestor of
/// `head` in `dir`: none after a rebase.
fn reviewed_before(dir: &Path, last: Option<String>, head: &str) -> Option<String> {
    last.filter(|last| last != head && ancestor(dir, last, head))
}

/// Commit `a` is an ancestor of `b` in `dir`.
fn ancestor(dir: &Path, a: &str, b: &str) -> bool {
    let args = ["merge-base", "--is-ancestor", a, b];
    let deadline = Instant::now() + RUN_TIMEOUT;
    git::git(Path::new("git"), dir, &args, deadline, 4096).is_ok()
}

/// The base profile's `[[review.required]]` lenses whose `when` names one
/// of `files`, each `(name, prompt)`.
fn required_lenses(wt: &Path, files: &[ChangedFile]) -> Result<Vec<(String, String)>, CliError> {
    let found = code_globs(Path::new("git"), wt, Instant::now() + RUN_TIMEOUT)?;
    let hit = |r: &Required| {
        let named = |f: &ChangedFile| r.when.iter().any(|g| glob(g, &f.path));
        files.iter().any(named)
    };
    let rules = found.map_or_else(Vec::new, |f| f.required).into_iter();
    Ok(rules.filter(hit).map(|r| (r.name, r.prompt)).collect())
}

#[allow(clippy::type_complexity)]
pub(crate) fn extra_lenses(
    pipeline: &Pipeline,
    wt: &Path,
    head: &str,
    files: &[ChangedFile],
) -> Result<(Vec<(String, Check)>, Vec<(String, String)>), CliError> {
    let wanted = required_lenses(wt, files)?;
    let mut needed = review::required(pipeline, &wanted).map_err(refuse)?;
    let mut not_needed = Vec::new();
    let deadline = Instant::now() + RUN_TIMEOUT;
    for b in &BACKENDS {
        let Some(check) = pipeline.checks.get(&format!("review_{}", b.name)) else {
            continue;
        };
        if !b.used(wt, head, deadline).map_err(refuse)? {
            continue;
        }
        if b.touched(wt, head, files, deadline).map_err(refuse)? {
            needed.push((b.name.into(), check.clone()));
        } else {
            let why = format!(
                "not needed, the change touches no {} function or use of one",
                b.title
            );
            not_needed.push((b.name.into(), why));
        }
    }
    Ok((needed, not_needed))
}

/// [`remerge`] in the harness's checkout: the lane's clone may have a merge driver that hides a
/// conflict.
fn merged_again(
    db: &Path,
    wt: &Path,
    work: i64,
    last: &str,
    (base, head): (&str, &str),
    context: &str,
) -> Result<Option<String>, CliError> {
    if !ancestor(wt, last, head) || ancestor(wt, base, last) {
        return Ok(None);
    }
    let name = format!("lane-{work}");
    let checkout = lane_checkout(db, wt, &name, head, Instant::now() + CHECKOUT_TIMEOUT)?;
    remerge(&checkout.dir, last, base, head, context)
}

/// A merge of the base that is clean, or conflicts only in files `[generated]` names, keeps the
/// reviewed `patch_id`.
fn insert_patch_id(
    ledger: &Ledger,
    db: &Path,
    wt: &Path,
    base: &str,
    input: &mut RunInput,
) -> Result<(), CliError> {
    let (work, head) = (input.work, input.head.clone());
    let base = merge_base(wt, base, &head)?;
    if let Some((last, id)) = ledger.reviewed_patch(work)? {
        let merged = || -> Result<bool, CliError> {
            let Some(diff) = merged_again(db, wt, work, &last, (&base, &head), NO_CONTEXT)? else {
                return Ok(false);
            };
            let found = code_globs(Path::new("git"), wt, Instant::now() + RUN_TIMEOUT)?;
            let generated = found.map_or_else(Vec::new, |f| f.generated);
            Ok(only_resolves(&diff) && only_in(&diff, &generated))
        };
        if last == head || merged()? {
            input.fields.insert("patch_id".into(), json!(id));
            return Ok(());
        }
    }
    let deadline = Instant::now() + RUN_TIMEOUT;
    let id = git::patch_id(
        Path::new("git"),
        wt,
        &base,
        &input.head,
        deadline,
        DIFF_BYTES,
    );
    let id = id.map_err(|_| refuse(format!("could not diff {base} {}", input.head)))?;
    if let Some(id) = id {
        input.fields.insert("patch_id".into(), json!(id));
    }
    Ok(())
}

/// A commit without a harness `diff` and a complete `review` writes nothing;
/// its tests are left to the repo's CI.
fn run_verdict(ledger: &Ledger, db: &Path, work: i64, actor: &Actor) -> Result<Outcome, CliError> {
    let Run { wt, item, input } = start_run(ledger, db, work, verdict::EVENT_CHECK)?;
    let pipeline = lane_pipeline(&item)?;
    let (head, store) = (input.head.clone(), Evidence::beside(db));
    let (_, files) = changed(ledger, &wt, &item, &head)?;
    let (required, _) = extra_lenses(pipeline, &wt, &head, &files)?;
    let mut lenses = review::plan(pipeline).map_err(refuse)?;
    let notes = notes(&wt)?.map(|n| n.text);
    lenses.require(
        pipeline,
        &required,
        test_bar(&wt)?.as_deref(),
        notes.as_deref(),
    );
    let smoke = declares(Path::new("git"), &wt, "smoke", Instant::now() + RUN_TIMEOUT)?;
    let stands_in = matches!(
        ledger.project(work, Some(&head))?.get("smoke.from"),
        Fact::Str(_)
    );
    let smoke = smoke && !stands_in;
    let harness = verdict::harness(ledger, &store, work, &head, &lenses.hash, smoke)?;
    let harness = harness.map_err(|lacks| {
        refuse(format!(
            "commit {head} has no harness {lacks}; a verdict runs only on a clean commit: a \
             `check run diff`, a complete `review` and, when the base profile declares \
             `[smoke]`, a `smoke` that passes"
        ))
    })?;
    one(verdict::from_review(
        ledger, actor, input, pipeline, &harness,
    )??)
}

/// Stored redacted; the review is sent this copy.
fn run_plan(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    file: &Path,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    let Run { wt, item, input } = start_run(ledger, db, work, plan::EVENT_CHECK)?;
    let pipeline = lane_pipeline(&item)?;
    let head = input.head.clone();
    let (_, files) = changed(ledger, &wt, &item, &head)?;
    let found = code_globs(Path::new("git"), &wt, Instant::now() + RUN_TIMEOUT)?;
    let (globs, not_code) = found.map_or_else(Default::default, |f| (f.code, f.not_code));
    no_code(&files, &globs, &not_code, &head)?;
    let user = user_profile()?;
    let user = user.as_ref().map(|(at, text)| (at.as_path(), &**text));
    let catalogue = case_catalogue(Path::new("git"), &wt, user, Instant::now() + RUN_TIMEOUT)?;
    let kept = Kept::of(&plan_text(file)?);
    let (hash, store) = (&pipeline.hash, Evidence::beside(db));
    let mut out = value(plan::keep(ledger, actor, input, hash, &kept, &store)??)?;
    let cases = out["payload"]["cases"].as_array().map_or(0, Vec::len);
    let sized = !out["payload"]["estimate"].is_null();
    if cases == 0 || !sized || !catalogue.is_empty() {
        let size = if sized { "a" } else { "no" };
        out["next"] = json!(format!(
            "read {cases} case line(s) and {size} size line (`check run --help` has their form): where \
             one is missing, or a state in `catalogue` applies and has no case, add it and store the \
             plan again before any code"
        ));
        out["catalogue"] = json!(catalogue);
    }
    Ok(Outcome::One(out))
}

/// The plan is stored before any code.
fn no_code(
    files: &[ChangedFile],
    globs: &[String],
    not_code: &[String],
    head: &str,
) -> Result<(), CliError> {
    let (code, (added, removed), _) = code(files, globs, not_code, &[]);
    let lines = added + removed;
    if code.is_empty() {
        return Ok(());
    }
    let (n, some) = (code.len(), code[..code.len().min(3)].join(", "));
    Err(refuse(format!(
        "commit {head} changes code against its base ({n} code file(s), {lines} lines: \
         {some}): the plan is stored before any code. Go on without it: the review and verify \
         then have no cases to hold."
    )))
}

/// The file `CHAPERONE_PROFILE` names and its text, none when it is unset
/// or empty: a regular file of at most [`USER_PROFILE_BYTES`], by an
/// absolute path, so the directory it is run from never picks the file. The lane's own shell
/// can set it: fine only while what is read from it (`[cases]`) gates nothing (#363).
fn user_profile() -> Result<Option<(PathBuf, String)>, CliError> {
    let path = std::env::var_os("CHAPERONE_PROFILE").filter(|p| !p.is_empty());
    let Some(path) = path.map(PathBuf::from) else {
        return Ok(None);
    };
    let text = match path.is_absolute() {
        true => text_file(&path, USER_PROFILE_BYTES),
        false => Err("not an absolute path".into()),
    };
    match text {
        Ok(text) => Ok(Some((path, text))),
        Err(why) => Err(refuse(format!(
            "CHAPERONE_PROFILE {}: {why}",
            path.display()
        ))),
    }
}

/// The plan at `path`: a regular file (a link to one is followed) of at
/// most [`PLAN_BYTES`] of UTF-8 text that is not blank. It may sit outside
/// the worktree, as plans are kept in the agent's own folder; it is the
/// lane's text, given to the reviewer as fenced data and stored redacted.
fn plan_text(path: &Path) -> Result<String, CliError> {
    let bad = |why: &str| refuse(format!("plan {}: {why}", path.display()));
    match text_file(path, PLAN_BYTES) {
        Ok(text) if !text.trim().is_empty() => Ok(text),
        Ok(_) => Err(bad("empty")),
        Err(why) => Err(bad(&why)),
    }
}

/// Smoke evidence `path` for the lane whose worktree is `wt`, by R13's
/// rules: its real path (links resolved) inside the worktree's and not
/// under `.git` or `.chaperone` there, a regular file of at most
/// [`EVIDENCE_BYTES`] of UTF-8 text with no NUL. A relative path is read
/// from the worktree's root, whoever records it. Named as the store will
/// keep it (redacted), not yet written.
fn attach(wt: Option<&str>, path: &Path) -> Result<(Attached, Kept), CliError> {
    let bad = |why: &str| refuse(format!("evidence {}: {why}", path.display()));
    let wt = wt.map(Path::new).filter(|w| w.is_absolute());
    let wt = wt.and_then(|w| w.canonicalize().ok());
    let wt = wt.ok_or_else(|| bad("the work item has no worktree to read it in"))?;
    let real = wt
        .join(path)
        .canonicalize()
        .map_err(|e| bad(&e.to_string()))?;
    let inside = real
        .strip_prefix(&wt)
        .map_err(|_| bad("outside the lane's worktree"))?;
    if inside
        .components()
        .any(|c| matches!(c.as_os_str().to_str(), Some(".git" | ".chaperone")))
    {
        return Err(bad("under .git or .chaperone"));
    }
    let text = text_file(&real, EVIDENCE_BYTES).map_err(|why| bad(&why))?;
    if text.contains('\0') {
        return Err(bad("not UTF-8 text"));
    }
    let kept = Kept::of(&text);
    let stored = &kept.stored;
    let file = Attached {
        path: inside.display().to_string(),
        sha256: stored.hash.clone(),
        bytes: text.len() as u64,
        truncated: stored.truncated,
        redactions: stored.redactions,
    };
    Ok((file, kept))
}

/// Runs as `check run` does; a script that cannot start writes nothing.
fn run_script(
    item: &WorkItem,
    argv: Vec<String>,
    (script, read): &(Attached, Kept),
) -> Result<((Attached, Kept), Value), CliError> {
    let dir = Path::new(item.worktree_path.as_deref().unwrap_or_default());
    let deadline = Instant::now() + TESTS_TIMEOUT;
    let env = slot::repo_env(item).into_iter().collect();
    let argvs = std::slice::from_ref(&argv);
    let ran = run_commands(argvs, dir, env, deadline, None)?;
    let exit = ran.commands[0]["exit"].clone();
    let end = if ran.timed_out { " (timed out)" } else { "" };
    let text = format!("{}\n{}\nexit {exit}{end}\n", read.text, ran.text);
    let kept = Kept::of(&text);
    let stored = &kept.stored;
    let file = Attached {
        path: argv[2].clone(),
        sha256: stored.hash.clone(),
        bytes: text.len() as u64,
        truncated: stored.truncated || ran.cut,
        redactions: stored.redactions + script.redactions,
    };
    Ok(((file, kept), exit))
}

/// The UTF-8 text of the regular file at `path`, at most `max` bytes, or
/// why not. The type is checked before the open: opening a FIFO would wait
/// for a writer, with the lane's lock held. Between the check and the open
/// a file could be swapped for one; this guards against accidents, not a
/// lane racing its own check (no non-blocking open without libc).
pub(crate) fn text_file(path: &Path, max: usize) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    let read = file.take(max as u64 + 1).read_to_end(&mut bytes);
    read.map_err(|e| e.to_string())?;
    if bytes.len() > max {
        return Err(format!("over {max} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| "not UTF-8 text".into())
}

/// The pipeline the lane is stamped with, as this binary loads it.
pub(crate) fn lane_pipeline(item: &WorkItem) -> Result<&'static Pipeline, CliError> {
    pipeline::by_id(item.pipeline_id.as_deref().unwrap_or_default()).ok_or_else(|| {
        refuse(format!(
            "work item {} has no pipeline this binary loads",
            item.id
        ))
    })
}

pub(crate) fn executable(dir: &Path, name: &str) -> bool {
    let runs = |p: PathBuf| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
    };
    match name.contains('/') {
        true => runs(dir.join(name)),
        false => std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|d| runs(dir.join(d).join(name))),
    }
}

/// Keeps the full path, so the event names the binary.
fn agent(account: Option<&Account>) -> Agent {
    let path = account.and_then(|a| a.path.as_ref());
    let dir = path.filter(|p| p.is_dir());
    let program = path.filter(|_| dir.is_none());
    let env = std::env::vars_os()
        .filter(|(k, _)| !git::repo_var(k) && (dir.is_none() || k != "CLAUDE_CONFIG_DIR"))
        .chain(dir.map(|d| ("CLAUDE_CONFIG_DIR".into(), d.into())));
    let found = program.cloned().or_else(|| on_path("claude"));
    let mut agent = Agent::new(found.unwrap_or("claude".into()), env);
    agent.account = account.and_then(|a| a.name.clone());
    if let (Some(_), Some(name)) = (program, &agent.account) {
        agent.shown = name.clone();
    }
    agent
}

fn on_path(bin: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|d| d.join(bin))
        .find(|p| p.is_file())
}

pub(crate) fn claude<'a>(
    ledger: Option<(&Ledger, &Path)>,
    sessions: impl IntoIterator<Item = &'a Planned<'a>>,
) -> Result<Agent, CliError> {
    let accounts = ledger.map(|(l, _)| claude_accounts(l)).transpose()?;
    let accounts = accounts.unwrap_or_default();
    let mut first = agent(accounts.first());
    let others = accounts.iter().skip(1);
    first.next = others.map(|a| agent(Some(a))).collect();
    if let Some((_, db)) = ledger {
        let left = claude_left(db)?;
        first.login = Some(login(accounts.first(), db, left));
        for (agent, account) in first.next.iter_mut().zip(accounts.iter().skip(1)) {
            agent.login = Some(login(Some(account), db, left));
        }
        if let Some(why) = review::no_room(sessions, &first) {
            return Err(refuse(why));
        }
    }
    let version = first.ask_version(Instant::now() + RUN_TIMEOUT);
    first.version = version.map_err(|e| refuse(format!("could not start claude: {e}")))?;
    Ok(first)
}

fn login(account: Option<&Account>, db: &Path, left: f64) -> Login {
    let path = account.and_then(|a| a.path.clone());
    let path = path.filter(|p| on_path("claude").as_ref() != Some(p));
    let id = match path {
        Some(path) => path
            .canonicalize()
            .ok()
            .filter(|p| p.is_dir())
            .or(Some(path)),
        None => own_dir(),
    };
    Login {
        id: id.unwrap_or_default().display().to_string(),
        name: account.and_then(|a| a.name.clone()),
        home: db.parent().unwrap_or(Path::new("")).into(),
        left,
        read: true,
    }
}

struct Account {
    /// None for the caller's own login when the list does not name it.
    name: Option<String>,
    path: Option<PathBuf>,
}

/// Accounts not busy come first, so a review does not spend a building or spent
/// lane's account; busy ones follow, as they may still have room. A refused
/// entry is named by its place, never shown: it could be a pasted key.
fn claude_accounts(ledger: &Ledger) -> Result<Vec<Account>, CliError> {
    let Some(list) = std::env::var_os("CHAPERONE_CLAUDE_ACCOUNTS") else {
        return Ok(Vec::new());
    };
    let busy = ledger.accounts_busy(&ledger.now()?)?;
    let own = own_dir();
    let (mut free, mut later) = (Vec::new(), Vec::new());
    let mut names = BTreeSet::new();
    let (mut caller, mut own_listed) = (None, false);
    for (i, entry) in list.to_string_lossy().split(',').enumerate() {
        let bad = |why: &str| {
            let n = i + 1;
            refuse(format!("CHAPERONE_CLAUDE_ACCOUNTS entry {n} {why}"))
        };
        let named = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        let Some((name, path)) = entry
            .split_once('=')
            .filter(|(name, _)| !name.is_empty() && name.chars().all(named))
        else {
            return Err(bad(
                "is not name=path with a name of lowercase letters, digits and dashes",
            ));
        };
        if !names.insert(name.to_string()) {
            return Err(bad(&format!("lists {name} a second time")));
        }
        let path = PathBuf::from(path);
        let dir = path.is_dir();
        if !path.is_absolute() || !(dir || executable(Path::new("/"), &path.to_string_lossy())) {
            return Err(bad(&format!(
                "({name}) is not the absolute path of a directory or an executable file"
            )));
        }
        let is_own = match dir {
            true => own.is_some() && path.canonicalize().ok() == own,
            false => on_path("claude").as_ref() == Some(&path),
        };
        // One login may be listed as a directory and as a program.
        if is_own && std::mem::replace(&mut own_listed, true) {
            continue;
        }
        let is_busy = busy.iter().any(|b| b == name);
        let name = Some(name.to_string());
        let path = Some(path);
        match (is_busy, is_own) {
            (false, _) => free.push(Account { name, path }),
            (true, true) => caller = name,
            (true, false) => later.push(Account { name, path }),
        }
    }
    let own = Account {
        name: caller,
        path: None,
    };
    if free.is_empty() {
        free.push(own);
    } else if own.name.is_some() {
        later.push(own);
    }
    if names.len() > 1 {
        free.append(&mut later);
    }
    Ok(free)
}

fn own_dir() -> Option<PathBuf> {
    let set = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty());
    let dir = set.map(PathBuf::from).or_else(|| {
        let home = std::env::var_os("HOME")?;
        Some(Path::new(&home).join(".claude"))
    })?;
    dir.canonicalize().ok()
}

/// The merge base of `head` with `base` (as `changed` names it).
pub(crate) fn merge_base(wt: &Path, base: &str, head: &str) -> Result<String, CliError> {
    let args = ["merge-base", "--end-of-options", &git::base_rev(base), head];
    let (base, _) = harness_git(wt, &args, Instant::now() + RUN_TIMEOUT)?;
    Ok(base.trim().to_string())
}

/// What a session is shown of commit `head` and the checkout it reads it
/// in: the files `diff` counts, their merge base, and the diff read in the
/// harness's fresh checkout (removed when it drops), where the lane's git
/// config does not reach, with the lane's goal and the commit's smoke from
/// the ledger.
pub(crate) fn change(
    ledger: &Ledger,
    db: &Path,
    wt: &Path,
    item: &WorkItem,
    head: &str,
) -> Result<(Checkout, Facts), CliError> {
    let (base, files) = changed(ledger, wt, item, head)?;
    let stack = match base.strip_prefix("refs/remotes/origin/") {
        Some(b) => Some(
            match ledger.work_key_on_branch(item.repo_slug.as_deref(), b)? {
                Some(key) => format!("`{b}` ({key})"),
                None => format!("`{b}`"),
            },
        ),
        None => None,
    };
    let base = merge_base(wt, &base, head)?;
    let name = format!("lane-{}{BESIDE}", item.id);
    let checkout = lane_checkout(db, wt, &name, head, Instant::now() + CHECKOUT_TIMEOUT)?;
    let diff = diff(&checkout.dir, &base, head)?;
    let found = code_globs(Path::new("git"), wt, Instant::now() + RUN_TIMEOUT)?;
    let globs = found.as_ref().map_or(&[][..], |f| &f.assets);
    let assets = assets(wt, &files, globs, &base, head)?;
    // A count that leaves files out is no size to hold to the cap.
    let measured = ledger.project(item.id, Some(head))?;
    let added = match (
        measured.get("commit.code_lines"),
        measured.get("commit.uncounted_files"),
    ) {
        (Fact::Int(n), Fact::Int(0)) => Some(*n),
        _ => None,
    };
    let cap = review::cut_cap(lane_pipeline(item)?);
    let notes = notes(wt)?;
    let skipped = skipped(&files, notes.as_ref());
    let facts = Facts {
        base,
        head: head.into(),
        files,
        diff,
        goal: review::goal(ledger, item)?,
        plan_text: review::plan_text(ledger, &Evidence::beside(db), item.id)?,
        smoke: verdict::smoke(ledger, &Evidence::beside(db), item.id, head)?,
        earlier: review::earlier_section(&review::earlier(ledger, item.id)?),
        assets,
        over_cap: added.zip(cap).filter(|(n, cap)| n > cap),
        since: None,
        cases: String::new(),
        test_bar: None,
        stack,
        skipped,
        max_nits: notes.as_ref().and_then(|n| n.max_nits),
        no_edit: notes.as_ref().map_or(Vec::new(), |n| n.no_edit.clone()),
        notes: notes.map(|n| n.text),
    };
    Ok((checkout, facts))
}

/// `git diff <base> <head>` in the harness's checkout `dir`, whole.
pub(crate) fn diff(dir: &Path, base: &str, head: &str) -> Result<String, CliError> {
    diff_of(dir, &[], base, head, &[])
}

/// [`diff`] with these options, of the files `paths` alone, each read
/// literally; of all for none.
fn diff_of(
    dir: &Path,
    options: &[&str],
    base: &str,
    head: &str,
    paths: &[&str],
) -> Result<String, CliError> {
    let args = [
        "--literal-pathspecs",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
    ];
    let args = [&args[..], options, &[base, head, "--"], paths].concat();
    let deadline = Instant::now() + RUN_TIMEOUT;
    match git::git(Path::new("git"), dir, &args, deadline, DIFF_BYTES) {
        Ok((out, false)) => Ok(String::from_utf8_lossy(&out).into_owned()),
        Ok((_, true)) => Err(refuse(format!("the diff is past {DIFF_BYTES} bytes"))),
        Err(_) => Err(refuse(format!(
            "could not diff {base} {head} in {}",
            dir.display()
        ))),
    }
}

/// A review's tests remake the other checkout while an extra reviewer still reads.
const BESIDE: &str = "-review";

/// Only the lane's run lock keeps one run to each checkout.
fn lane_checkout(
    db: &Path,
    wt: &Path,
    name: &str,
    head: &str,
    deadline: Instant,
) -> Result<Checkout, CliError> {
    let db = std::path::absolute(db).map_err(LedgerError::from)?;
    let home = db.parent().unwrap_or(Path::new("/"));
    let dir = home.join("checkouts").join(name);
    Checkout::fresh(wt, dir, head, deadline)
}

/// `check prune`, and the start of every `check run` and `verify`: removes
/// each directory `targets/lane-<id>` and `checkouts/lane-<id>[-review]` beside the
/// ledger whose lane is done, cancelled, merged (its current PR has a
/// `pr.merged`, whatever its status) or not in the ledger, holding that
/// lane's run lock. A done lane may still be run, so one whose lock is held
/// (the caller's own lane included) is skipped. A symlink or file of that
/// name is never touched; a lookup that fails ends the sweep.
/// `{removed: [path], skipped: [{path, why}]}`.
fn sweep(ledger: &Ledger, db: &Path) -> Result<Value, CliError> {
    let abs = std::path::absolute(db).map_err(LedgerError::from)?;
    let home = abs.parent().unwrap_or(Path::new("/"));
    let now = ledger.now()?;
    let (mut removed, mut skipped) = (Vec::new(), Vec::new());
    for dir in ["targets", "checkouts"] {
        let Ok(entries) = std::fs::read_dir(home.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let id = name.to_str().and_then(|n| n.strip_prefix("lane-"));
            let id = id.map(|d| d.strip_suffix(BESIDE).unwrap_or(d));
            let id = id.filter(|d| d.bytes().all(|b| b.is_ascii_digit()));
            let Some(id) = id.and_then(|d| d.parse::<i64>().ok()) else {
                continue;
            };
            let finished = match ledger.work_get(id, &now)? {
                Ok(item) => is_terminal(&item.status) || ledger.work_pr_merged(id)?,
                Err(Refusal::NotFound { .. }) => true,
                Err(refusal) => return Err(refusal.into()),
            };
            if !finished || !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let path = entry.path().display().to_string();
            let why = match ledger::lock_lane(db, id) {
                Ok(Ok(_lock)) => match std::fs::remove_dir_all(entry.path()) {
                    Ok(()) => {
                        removed.push(path);
                        continue;
                    }
                    Err(e) => e.to_string(),
                },
                Ok(Err(_)) => format!("lane {id} has a check run in progress"),
                Err(e) => e.to_string(),
            };
            skipped.push(json!({"path": path, "why": why}));
        }
    }
    Ok(json!({"removed": removed, "skipped": skipped}))
}

/// A fresh repository the harness owns at `dir` with the lane's commit
/// checked out, removed when it is dropped, however the run ends. Nothing
/// is kept between runs: test commands can write a repository's `.git`
/// (config, sparse checkout, excludes, index flags), so a kept one could
/// make a later commit's run read another tree. The lane's repository is
/// only read: `head` is fetched from it by sha, with no remote and no
/// other ref, so its hooks, config, filters, excludes and replace refs
/// never reach the checkout, and this repository runs no hook (not even
/// one a user's `init.templateDir` copied in).
pub(crate) struct Checkout {
    pub(crate) dir: PathBuf,
    pub(crate) ms: u64,
}

impl Checkout {
    pub(crate) fn fresh(
        lane: &Path,
        dir: PathBuf,
        head: &str,
        deadline: Instant,
    ) -> Result<Checkout, CliError> {
        let started = Instant::now();
        // What a killed run left, first; one that cannot go refuses.
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(refuse(format!("could not remove {}: {e}", dir.display())));
            }
            _ => {}
        }
        let mut owner_only = DirBuilder::new();
        owner_only.recursive(true).mode(0o700);
        owner_only.create(&dir).map_err(LedgerError::from)?;
        let mut checkout = Checkout { dir, ms: 0 };
        let lane = lane.to_string_lossy();
        for args in [
            &["init", "-q"][..],
            &["config", "core.hooksPath", "/dev/null"],
            &["fetch", "-q", "--no-tags", &lane, head],
            &["checkout", "-q", "--force", "--detach", head],
        ] {
            harness_git(&checkout.dir, args, deadline)?;
        }
        checkout.ms = started.elapsed().as_millis() as u64;
        Ok(checkout)
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The checkout after commands that all passed: whether `HEAD` is still
/// the commit under test, and `git status` with untracked and ignored
/// directories as one entry each, so its length does not grow with what a
/// build wrote. It targets accidental writes; an index flag such as
/// `assume-unchanged` hides a change from it.
struct After {
    head_moved: bool,
    dirty: bool,
    ignored: usize,
    /// The listing went past its cap: it is not read, and the run fails.
    cut: bool,
    listing: String,
}

fn tree_after(dir: &Path, head: &str, deadline: Instant) -> Result<After, CliError> {
    let (now, _) = harness_git(dir, &["rev-parse", "--verify", "HEAD"], deadline)?;
    let args = [
        "status",
        "--porcelain",
        "--untracked-files=normal",
        "--ignored",
    ];
    let (status, cut) = harness_git(dir, &args, deadline)?;
    let ignored = status.lines().filter(|l| l.starts_with("!! ")).count();
    Ok(After {
        head_moved: now.trim() != head,
        dirty: !cut && status.lines().count() > ignored,
        ignored,
        cut,
        listing: format!("$ git {}\n{status}", args.join(" ")),
    })
}

/// One git call in the harness's checkout: its output and whether it was
/// cut at 1 MiB. A failure refuses with git's own line.
pub(crate) fn harness_git(
    dir: &Path,
    args: &[&str],
    deadline: Instant,
) -> Result<(String, bool), CliError> {
    match git::git(Path::new("git"), dir, args, deadline, 1024 * 1024) {
        Ok((out, cut)) => Ok((String::from_utf8_lossy(&out).into_owned(), cut)),
        Err(git::Failure::TimedOut) => Err(refuse(format!("git {}: timed out", args[0]))),
        Err(git::Failure::BadRevision) => Err(refuse(format!("git {}: no such commit", args[0]))),
        Err(git::Failure::Other(e)) => Err(refuse(e)),
    }
}

/// What the test commands did: a row for each that ran, the end of each
/// one's output, and whether all passed and whether the time ran out.
#[derive(Default)]
pub(crate) struct Ran {
    pub(crate) commands: Vec<Value>,
    pub(crate) text: String,
    pub(crate) passed: bool,
    pub(crate) timed_out: bool,
    /// The last lines of each stream of the last command.
    why: String,
    /// Some command's output lost its start.
    pub(crate) cut: bool,
    pub(crate) unreliable: BTreeSet<String>,
}

pub(crate) type Edited<'a> = dyn Fn(&BTreeSet<String>) -> Result<Option<String>, CliError> + 'a;

/// Only the end of each stream is kept while it runs.
pub(crate) fn run_commands(
    commands: &[Vec<String>],
    dir: &Path,
    extra: Vec<(OsString, OsString)>,
    deadline: Instant,
    rerun: Option<(&Rerun, &Edited)>,
) -> Result<Ran, CliError> {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| (!session_var(k) || codex_login(k)) && !git::repo_var(k))
        .collect();
    env.extend(extra);
    let mut ran = Ran {
        commands: Vec::new(),
        text: String::new(),
        why: String::new(),
        passed: true,
        timed_out: false,
        cut: false,
        unreliable: BTreeSet::new(),
    };
    for argv in commands {
        let (exit, printed) = run_one(&mut ran, argv, dir, &env, deadline)?;
        if exit == Some(0) {
            continue;
        }
        let rerun = rerun.filter(|(r, _)| exit.is_some() && r.command.starts_with(argv));
        if let Some((rerun, edited)) = rerun {
            let names = printed.lines().filter_map(|l| rerun.name(l));
            let names: BTreeSet<String> = names.map(Into::into).collect();
            let why = match names.is_empty() {
                true => Some("no failed test's name was read".into()),
                false => match edited(&names) {
                    Ok(own) => own.map(|own| format!("the lane's diff may have changed {own}")),
                    Err(e) => Some(format!(
                        "no diff to judge them by: {}",
                        ErrorBody::from_cli(&e).message
                    )),
                },
            };
            if let Some(why) = why {
                ran.text += &format!("no second run of the failed tests: {why}\n");
            } else {
                let again: Vec<_> = rerun.command.iter().chain(&names).cloned().collect();
                if run_one(&mut ran, &again, dir, &env, deadline)?.0 == Some(0) {
                    ran.unreliable.extend(names);
                    continue;
                }
            }
        }
        ran.passed = false;
        break;
    }
    Ok(ran)
}

fn run_one(
    ran: &mut Ran,
    argv: &[String],
    dir: &Path,
    env: &[(OsString, OsString)],
    deadline: Instant,
) -> Result<(Option<i32>, String), CliError> {
    // Checked first: nice's own exit of 126 or 127 would read as a failed run (#306).
    if !executable(dir, &argv[0]) {
        return Err(refuse(format!(
            "could not start {argv:?}: not an executable file"
        )));
    }
    let started = Instant::now();
    let mut cmd = Command::new("nice");
    cmd.args(["-n", "10"])
        .args(argv)
        .current_dir(dir)
        .env_clear()
        .envs(env.iter().cloned());
    ran.text += &format!("$ {argv:?}\n");
    ran.why.clear();
    let mut printed = String::new();
    // A command killed by a signal has no exit code: a failure.
    let exit = match child::run_tail(&mut cmd, deadline, NAMES_BYTES) {
        Ok(done) => {
            for stream in [&done.err, &done.out] {
                let end = stream.len().saturating_sub(TAIL_BYTES);
                let kept = String::from_utf8_lossy(&stream[end..]);
                let lines: Vec<_> = kept.lines().collect();
                for line in &lines[lines.len().saturating_sub(WHY_LINES)..] {
                    ran.why += line;
                    ran.why.push('\n');
                }
                ran.text += &kept;
                // Else its last line and what is added next read as one.
                if !kept.is_empty() && !kept.ends_with('\n') {
                    ran.text.push('\n');
                }
                ran.cut |= end > 0;
                printed += &String::from_utf8_lossy(stream);
                printed.push('\n');
            }
            // A partial list of names would rerun only some failed tests.
            if done.cut {
                printed.clear();
            }
            ran.cut |= done.cut;
            ran.timed_out |= done.timed_out;
            done.status.code().filter(|_| !done.timed_out)
        }
        Err(child::Failed::TimedOut) => {
            ran.timed_out = true;
            None
        }
        Err(child::Failed::Spawn(e)) => {
            return Err(refuse(format!("could not start {argv:?}: {e}")));
        }
        Err(child::Failed::Wait(e)) => {
            return Err(CliError::Internal(format!("{argv:?}: {e}")));
        }
    };
    let ms = started.elapsed().as_millis() as u64;
    ran.commands
        .push(json!({"argv": argv, "exit": exit, "ms": ms}));
    Ok((exit, printed))
}

pub fn reviews(ledger: &Ledger, cmd: ReviewsCmd) -> Result<Outcome, CliError> {
    match cmd {
        ReviewsCmd::Record {
            work,
            job: Some(job),
            actor,
            ..
        } => {
            let view = daisy_review(job)?;
            one(ledger.review_record(&actor.resolve(), work, job, &view)??)
        }
        ReviewsCmd::Record {
            work, none, actor, ..
        } => {
            let item = ledger.work_get(work, &ledger.now()?)??;
            let head = observed_head(item.worktree_path.as_deref(), item.branch.as_deref())?;
            let head = head.ok_or_else(|| {
                refuse(format!(
                    "work item {work} has no worktree to read its head from"
                ))
            })?;
            let why = none.unwrap_or_default();
            one(ledger.review_none(&actor.resolve(), work, &head, &why)??)
        }
    }
}

pub fn attention(ledger: &Ledger, cmd: AttentionCmd) -> Result<Outcome, CliError> {
    match cmd {
        AttentionCmd::Record {
            work,
            kind,
            by,
            reason,
            round,
            answers,
            note,
            idempotency_key,
            actor,
        } => {
            let input = AttentionInput {
                work,
                kind,
                by,
                reason,
                round,
                answers,
                note,
                idempotency_key,
                ..AttentionInput::default()
            };
            one(ledger.attention_record(&actor.resolve(), &input)??)
        }
    }
}

/// Records, as `escape.recorded` with `revert`, each commit on a merged
/// PR's repo's default branch since its repo's oldest merge that reverts
/// one of `merges` not yet recorded as reverted (`stats::reverts`). Read
/// through `gh api`; a repeat of the scan replays.
pub fn scan_reverts(ledger: &Ledger, actor: &Actor, merges: Vec<Merge>) -> Result<(), CliError> {
    let mut by_repo: BTreeMap<String, Vec<Merge>> = BTreeMap::new();
    for m in merges {
        if let Some((repo, _)) = m.pr.rsplit_once('#') {
            by_repo.entry(repo.to_lowercase()).or_default().push(m);
        }
    }
    for (repo, mut merges) in by_repo {
        let since = merges.iter().map(|m| m.merged_at.as_str()).min();
        let path = format!(
            "repos/{repo}/commits?since={}&per_page=100",
            since.unwrap_or_default()
        );
        let jq = ".[] | [.sha, .commit.message] | @json";
        let args = ["api", "--paginate", &path, "--jq", jq];
        let out = child::cli("gh", OsStr::new("gh"), &args, FORGE_TIMEOUT, "")
            .map_err(CliError::Internal)?;
        for line in out.lines().filter(|l| !l.trim().is_empty()) {
            let commit: (String, String) = serde_json::from_str(line)
                .map_err(|e| CliError::Internal(format!("gh api commits: {e}")))?;
            let (sha, message) = commit;
            for reverted in reverts(&repo, &message) {
                let hit = merges.iter_mut().find(|m| {
                    !m.reverted
                        && match &reverted {
                            Reverted::Sha(s) => same_commit(s, &m.merge_sha),
                            Reverted::Pr(pr) => *pr == m.pr.to_lowercase(),
                        }
                });
                let Some(m) = hit else { continue };
                m.reverted = true;
                let subject = message.lines().next().unwrap_or_default();
                let subject: String = subject
                    .chars()
                    .map(|c| if line_break(c) { ' ' } else { c })
                    .take(NOTE_CHARS)
                    .collect();
                let input = EscapeInput {
                    pr: m.pr.clone(),
                    fix: sha.clone(),
                    note: Some(subject.trim())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("revert")
                        .into(),
                    reached_prod: false,
                    revert: true,
                };
                ledger.escape_record(actor, &input)??;
            }
        }
    }
    Ok(())
}

pub fn finding(ledger: &Ledger, cmd: FindingCmd, meta: &mut Meta) -> Result<Outcome, CliError> {
    let mut under = None;
    let (status, args, waiver) = match cmd {
        FindingCmd::Dispute(args) => ("disputed", args, None),
        FindingCmd::Waive(w) => {
            let (actor, by) = (w.finding.actor.resolve(), said::by(w.by.as_deref()));
            if let Some(lane) = ledger.finding_lane(w.finding.event, &w.finding.key)? {
                let finding = (w.finding.event, w.finding.key.as_str());
                let what = Waived::Finding(finding.0, finding.1);
                under = settles_under(ledger, &actor, lane, what)?;
                if !matches!(under, Some(Under::UnreadFix(_)))
                    && let Some(why) = ledger.finding_waive_refusal(&actor, by, lane, finding)?
                {
                    return Err(refuse(why));
                }
            }
            ("waived", w.finding, Some((w.kind, w.reference)))
        }
        FindingCmd::Answer(args) => ("answered", args, None),
        FindingCmd::Overturn(args) => ("verified", args, None),
        FindingCmd::List { work } => return items(ledger.lane_findings(work)?),
        FindingCmd::Label(LabelArgs {
            finding: args,
            outcome,
            commit,
        }) => {
            meta.dry_run = args.dry_run.then_some(true);
            let finding = (args.event, args.key.as_str());
            let head_sha = commit.map(|c| on_branch(ledger, finding, &c)).transpose()?;
            let input = FindingMove {
                check_event_id: args.event,
                finding_key: args.key,
                reason: Some(args.reason),
                head_sha,
                ..FindingMove::default()
            };
            let label = ledger.finding_label(&args.actor.resolve(), &input, &outcome, args.dry_run);
            return one(label??);
        }
    };
    let (waiver_kind, waiver_ref) = waiver.unzip();
    meta.dry_run = args.dry_run.then_some(true);
    let input = FindingMove {
        check_event_id: args.event,
        finding_key: args.key,
        status: status.into(),
        reason: Some(args.reason),
        head_sha: None,
        waiver_kind,
        waiver_ref: waiver_ref.flatten(),
        under,
    };
    one(ledger.finding_update(&args.actor.resolve(), &input, args.dry_run)??)
}

/// `commit` as git names it in full, when it is on the branch of the lane
/// that raised `finding` (an ancestor of its head, #418). An unknown
/// finding passes it on for the write to refuse.
fn on_branch(ledger: &Ledger, (event, key): (i64, &str), commit: &str) -> Result<String, CliError> {
    if !sha_ok(commit) {
        return Err(refuse(format!(
            "--commit {commit} is not 7 to 40 lowercase hex digits"
        )));
    }
    let Some(lane) = ledger.finding_lane(event, key)? else {
        return Ok(commit.into());
    };
    let item = ledger.work_get(lane, &ledger.now()?)??;
    let head = observed_head(item.worktree_path.as_deref(), item.branch.as_deref())?;
    let head = head.ok_or_else(|| {
        refuse(format!(
            "work item {lane} has no worktree to read its head from"
        ))
    })?;
    let wt = Path::new(item.worktree_path.as_deref().unwrap_or_default());
    let deadline = Instant::now() + RUN_TIMEOUT;
    let full = git::commit(Path::new("git"), wt, commit, deadline).map_err(refuse)?;
    full.filter(|c| ancestor(wt, c, &head)).ok_or_else(|| {
        refuse(format!(
            "commit {commit} is not on lane {lane}'s branch (an ancestor of {head})"
        ))
    })
}

fn daisy_review(job: i64) -> Result<Value, CliError> {
    let mut answer = daisy(&["reviews", "get", &job.to_string()])?;
    Ok(answer["data"].take())
}

fn daisy_cli() -> std::ffi::OsString {
    std::env::var_os("CHAPERONE_DAISY_CLI").unwrap_or_else(|| DAISY_CLI.into())
}

pub(crate) fn daisy_here() -> bool {
    Path::new(&daisy_cli()).is_file()
}

/// Daisy's exit 5 and `not_found` pass through; its other exit codes never
/// become Chaperone's (3 is this ledger's schema).
pub(crate) fn daisy(args: &[&str]) -> Result<Value, CliError> {
    let bin = daisy_cli();
    let failed = |message: String, details: Value| {
        CliError::Passed(ErrorBody {
            code: "internal",
            message: format!("daisy-cli {}: {message}", args.join(" ")),
            retryable: false,
            details: Some(details),
        })
    };
    let deadline = Instant::now() + DAISY_TIMEOUT;
    let child::Done {
        status, out, err, ..
    } = child::run(Command::new(&bin).args(args), deadline, usize::MAX).map_err(|e| match e {
        child::Failed::Spawn(e) => {
            failed(format!("could not run {}: {e}", bin.display()), json!({}))
        }
        child::Failed::TimedOut => failed(
            format!("no answer in {}s", DAISY_TIMEOUT.as_secs()),
            json!({}),
        ),
        child::Failed::Wait(e) => failed(e.to_string(), json!({})),
    })?;
    if status.success() {
        let env: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
        return match env.get("data") {
            Some(_) if env["ok"] == true => Ok(env),
            _ => Err(failed("not a daisy-cli envelope".into(), json!({}))),
        };
    }
    let exit = status.code();
    let error = serde_json::from_slice::<Value>(&err)
        .ok()
        .and_then(|v| v.get("error").cloned());
    let field = |k: &str| error.as_ref().and_then(|e| e.get(k)).cloned();
    let message = field("message")
        .and_then(|m| m.as_str().map(String::from))
        .unwrap_or_else(|| String::from_utf8_lossy(&err).trim().to_string());
    let code = field("code");
    let passed = if exit == Some(5) {
        Some("runtime_unavailable")
    } else if code.as_ref().and_then(Value::as_str) == Some("not_found") {
        Some("not_found")
    } else {
        None
    };
    match passed {
        Some(code) => Err(CliError::Passed(ErrorBody {
            code,
            message,
            retryable: field("retryable")
                .and_then(|r| r.as_bool())
                .unwrap_or(false),
            details: field("details"),
        })),
        None => Err(failed(message, json!({ "daisy": error, "exit": exit }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plan is a regular file of at most 64 KiB of UTF-8 text that is not
    /// blank; a directory or a FIFO is refused before it is opened, so a
    /// FIFO never blocks the run.
    #[test]
    fn a_plan_file_is_bounded_text() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let fifo = dir.path().join("fifo");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let said = |path: &Path| match plan_text(path) {
            Ok(text) => text,
            Err(CliError::Refused(Refusal::InvalidInput(why))) => why,
            Err(e) => format!("{e:?}"),
        };
        assert_eq!(said(&file("ok.md", b"1. do it\n")), "1. do it\n");
        for (path, why) in [
            (
                file("big.md", &vec![b'x'; PLAN_BYTES + 1]),
                "over 65536 bytes",
            ),
            (file("bin.md", &[0xff, 0xfe]), "not UTF-8 text"),
            (file("blank.md", b" \n"), "empty"),
            (dir.path().to_path_buf(), "not a regular file"),
            (fifo, "not a regular file"),
            (dir.path().join("gone.md"), "No such file"),
        ] {
            let got = said(&path);
            assert!(got.contains(why), "{why}: {got}");
        }
    }

    /// `[diff] not_code` makes a file no code, but `[diff] code` naming it wins.
    #[test]
    fn code_wins_over_not_code() {
        let not_code = ["notes/**".to_string()];
        assert!(!is_code("notes/a.txt", &[], &not_code));
        assert!(is_code("notes/a.txt", &["notes/a.txt".into()], &not_code));
        assert!(is_code("src/a.rs", &[], &not_code));
    }

    /// The plan check refuses a commit with code; docs and Markdown are no
    /// code.
    #[test]
    fn a_plan_check_refuses_code() {
        let file = |path: &str| ChangedFile {
            path: path.into(),
            added: Some(2),
            removed: Some(1),
            untracked: false,
        };
        let docs = [file("docs/a.md"), file("README.md")];
        assert!(no_code(&docs, &[], &[], "abc1234").is_ok());
        let code = [file("docs/x.md"), file("a.rs")];
        let refused = no_code(&code, &[], &[], "abc1234");
        assert!(
            matches!(refused, Err(CliError::Refused(Refusal::InvalidInput(_)))),
            "{refused:?}"
        );
    }

    #[test]
    fn a_resolution_keeps_exactly_its_conflicts_lines() {
        let file = |header: &str, hunks: &[&str]| {
            let hunks = hunks.iter().map(|h| format!("\n@@ -1 +1 @@ x\n{h}"));
            format!(
                "diff --git a/f b/f\n{header}index 1..2{}\n",
                hunks.collect::<String>()
            )
        };
        let sides = "-<<<<<<< a (l)\n-L\n-=======";
        let both = file("", &["-<<<<<<< a (l)", "-=======", "->>>>>>> b (m)"]);
        let moved = file("", &[sides, "->>>>>>> b (m)\n+L"]);
        let early = file(
            "",
            &["-<<<<<<< a (l)\n+M\n L\n-=======\n-M\n->>>>>>> b (m)"],
        );
        for fine in ["", &both, &moved, &early, &format!("{both}{moved}")] {
            assert!(keeps_both_sides(fine), "{fine}");
        }
        for changed in [
            file("", &[]),
            file("", &["-gone"]),
            file("", &["+new"]),
            file("", &["-old\n-<<<<<<< a (l)\n-=======\n->>>>>>> b (m)"]),
            file("", &[sides, "->>>>>>> b (m)"]),
            file("", &["-<<<<<<< a (l)", "-=======\n-M\n->>>>>>> b (m)"]),
            file("", &[sides, "-L\n->>>>>>> b (m)\n+L"]),
            file("", &[sides, "->>>>>>> b (m)"]) + &both,
            file("", &[sides, "->>>>>>> b (m)\n+L\n+L"]),
            file("", &[sides, "->>>>>>> b (m)\n+L\r"]),
            file("", &[sides, "->>>>>>> b (m)\n+======="]),
            file("", &[sides]),
            file("", &[sides, "->>>>>>> b (m)\n kept\n+L"]),
            file("", &["-<<<<<<< a (l)\n L\n =======\n->>>>>>> b (m)"]),
            file(
                "",
                &["-<<<<<<< a (l)\n >>>>>>> b (m)\n-kept\n->>>>>>> b (m)"],
            ),
            file("", &[sides, "->>>>>>> b (m)\n+L", "-after"]),
            file(
                "old mode 100644\nnew mode 100755\n",
                &[sides, "->>>>>>> b (m)\n+L"],
            ),
            both.clone() + &file("", &["+new"]),
        ] {
            assert!(!keeps_both_sides(&changed), "{changed}");
        }
    }

    #[test]
    fn a_branch_name_reaches_github_as_it_is() {
        let on = |branch| open_prs_on(Some("o/r"), branch);
        assert_eq!(on("repo-x"), "repos/o/r/pulls?state=open&head=o%3Arepo-x");
        let odd = "repos/o/r/pulls?state=open&head=o%3Aa/b%23c%26d%2B%7Brepo%7D";
        assert_eq!(on("a/b#c&d+{repo}"), odd);
    }
}
