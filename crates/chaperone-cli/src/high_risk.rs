//! The review a ready high-risk lane gets by itself (#736), on top of those in `verify`.

use std::path::Path;
use std::time::Instant;

use chaperone_core::checks::HIGH_RISK;
use chaperone_core::git::ChangedFile;
use chaperone_core::ledger::{Actor, Evidence, Ledger, LedgerError};
use chaperone_core::pipeline::{by_id, sha_prefix_eq};
use chaperone_core::review::{self, HighRisk, Review};
use chaperone_core::risk::Tier;
use chaperone_core::standing::UNCHANGED;
use chaperone_core::work::{LaneRow, UpdateInput, WorkItem, is_terminal};
use serde_json::{Value, json};

use crate::checks::{
    CHECKOUT_TIMEOUT, Run, change, changed, claude, diff, harness_git, lane_pipeline, merge_base,
    refuse, same_steps, since, start_run,
};
use crate::lanes::overlap;
use crate::orchestrate::detached;
use crate::output::{CliError, ErrorBody, Outcome};
use crate::work::{observed_head, one};

/// What the prompt carries of all the other pull requests' diffs together.
const OTHERS_BYTES: usize = 64 * 1024;
const SHARED: usize = 20;

/// Whether the commit `handed` the lane handed off still gets its review.
pub fn to_come(ledger: &Ledger, item: &WorkItem, handed: &str) -> Result<bool, CliError> {
    let pipeline = item.pipeline_id.as_deref().and_then(by_id);
    let pipeline = pipeline.filter(|p| p.checks.contains_key(HIGH_RISK));
    let Some(pipeline) = pipeline.filter(|_| handed.len() >= 7) else {
        return Ok(false);
    };
    if ledger.risk(item.id, handed)?.tier != Tier::High {
        return Ok(false);
    }
    let state = HighRisk::on(ledger, item.id, handed)?;
    let plan = review::plan(pipeline).map_err(refuse)?;
    Ok(!state.settled() && state.failed < plan.attempts)
}

/// [`to_come`], an hour at most: that is past any review's time limit, and one that cannot run
/// holds no lane back.
pub fn waits(ledger: &Ledger, item: &WorkItem, handed: &str) -> Result<bool, CliError> {
    Ok(item.updated_at > ledger.orchestrator_lease_ago()? && to_come(ledger, item, handed)?)
}

/// Each review runs in a process of its own: `queue run` ends long before it does.
pub fn start(ledger: &Ledger, db: &Path) -> Value {
    let started = || -> Result<Vec<Value>, CliError> {
        let mut started = Vec::new();
        for lane in ledger.lanes(&ledger.now()?, false, None)? {
            let free = lane.progress.running_check.is_none();
            let Some(head) = due(ledger, &lane)?.filter(|_| free) else {
                if let Err(e) = name_stale(ledger, db, &lane) {
                    let why = ErrorBody::from_cli(&e).message;
                    started.push(json!({"work_id": lane.item.id, "pr_body_error": why}));
                }
                continue;
            };
            let work = lane.item.id.to_string();
            let mut run = detached(db).map_err(LedgerError::from)?;
            run.args(["check", "run", "high-risk-review", "--work", &work]);
            run.args(["--agent", "queue", "--session", "run"]);
            run.env_remove("CHAPERONE_WORK");
            run.env_remove("CHAPERONE_ORCHESTRATOR");
            run.spawn().map_err(LedgerError::from)?;
            started.push(json!({"work_id": lane.item.id, "head": head}));
        }
        Ok(started)
    };
    started().map_or_else(
        |e| json!({"error": ErrorBody::from_cli(&e).message}),
        Value::from,
    )
}

/// Writes the PR text of a ready lane again while it lacks a line this review found out of date:
/// the review's own write comes once, and may have failed.
fn name_stale(ledger: &Ledger, db: &Path, lane: &LaneRow) -> Result<(), CliError> {
    let item = &lane.item;
    let (Some(handed), Some(pr)) = (handed(lane), item.pr_ref.as_deref()) else {
        return Ok(());
    };
    let mut found = ledger.lane_findings(item.id)?.into_iter();
    if !found.any(|f| f.check == HIGH_RISK && f.out_of_date.is_some()) {
        return Ok(());
    }
    match on_head(item, handed) {
        Some(head) => same_steps(ledger, db, item, pr, &head),
        None => Ok(()),
    }
}

/// The commit a ready lane with an open PR handed off.
fn handed(lane: &LaneRow) -> Option<&str> {
    let board = lane.board.as_ref().filter(|b| b.ready)?;
    let open = lane.item.pr_ref.is_some() && lane.merged_at.is_none();
    let commit = board.handoff.as_ref()?.handoff.commit.as_deref();
    commit.filter(|_| open)
}

/// The lane's head in full, when it is still on `handed`.
fn on_head(item: &WorkItem, handed: &str) -> Option<String> {
    let head = observed_head(item.worktree_path.as_deref(), item.branch.as_deref());
    let head = head.ok().flatten();
    head.filter(|head| sha_prefix_eq(handed, head, 7..=40, false))
}

fn due(ledger: &Ledger, lane: &LaneRow) -> Result<Option<String>, CliError> {
    let Some(handed) = handed(lane) else {
        return Ok(None);
    };
    if !to_come(ledger, &lane.item, handed)? {
        return Ok(None);
    }
    Ok(on_head(&lane.item, handed))
}

/// `check run high-risk-review`, its caller holding the lane's run lock: on the commit `verify`
/// is on, else only on one [`due`] it, so nobody starts one past its limits.
pub fn run(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    verified: Option<&str>,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    let Run {
        wt,
        item,
        mut input,
    } = start_run(ledger, db, work, HIGH_RISK)?;
    if is_terminal(&item.status) || ledger.work_pr_merged(work)? {
        return Err(refuse(format!("lane {work} is over: nothing to review")));
    }
    let pipeline = lane_pipeline(&item)?;
    let Some(p) = review::high_risk(pipeline).map_err(refuse)? else {
        let id = &pipeline.id;
        return Err(refuse(format!("pipeline {id} has no {HIGH_RISK}")));
    };
    let plan = review::plan(pipeline).map_err(refuse)?;
    review::replay_high_risk(ledger, actor, work)??;
    let state = HighRisk::on(ledger, work, &input.head)?;
    if state.settled() {
        return one(
            json!({"work_id": work, "head": input.head, "did": "nothing",
            "why": "this review read the commit already"}),
        );
    }
    let owed = match verified {
        Some(head) => Some(head.to_string()),
        None => {
            let mut lanes = ledger.lanes(&ledger.now()?, false, None)?.into_iter();
            let lane = lanes.find(|l| l.item.id == work);
            lane.map(|l| due(ledger, &l)).transpose()?.flatten()
        }
    };
    if owed.as_ref() != Some(&input.head) {
        return Err(refuse(format!(
            "lane {work} gets this review only on the high-risk commit it handed off ready, or by \
             verify on a fix, and at most {} times on one with no answer",
            plan.attempts
        )));
    }
    let (checkout, mut facts) = change(ledger, db, &wt, &item, &input.head)?;
    input.checkout_ms = Some(checkout.ms);
    let last = state.last.as_ref().map(|(_, sha)| sha.clone());
    facts.since = since(&checkout.dir, last, &facts, true)?;
    if facts.since.as_ref().is_some_and(|s| s.diff.is_empty()) && !state.has_proof() {
        let none = Review {
            lenses: Vec::new(),
            said: None,
            skipped: Vec::new(),
            one_way: Some(json!(UNCHANGED)),
            diff_bytes: 0,
            diff_cut: false,
            raised: Vec::new(),
        };
        return one(review::finish(ledger, actor, input, &facts, &none, None)??);
    }
    let known = review::earlier_of(ledger, work, &["review", HIGH_RISK])?;
    facts.earlier =
        review::earlier_section(&known) + &others(ledger, &item, &checkout.dir, &facts.files)?;
    let claude = claude(Some((ledger, db)), [&p])?;
    let head = input.head.clone();
    let store = Evidence::beside(db);
    let recorded = review::record_high_risk(
        ledger,
        actor,
        input,
        (&plan, &p),
        &state,
        &claude,
        &checkout.dir,
        &facts,
        &store,
    )??;
    // The hand-off's still says to merge it, which would also keep the quiet prompt from the lane.
    let found = ledger.lane_findings(work)?.into_iter();
    let found: Vec<_> = found.filter(|f| f.check == HIGH_RISK).collect();
    let left = found.iter().filter(|f| f.blocks).count();
    let item = ledger.work_get(work, &ledger.now()?)??;
    if left > 0 && verified.is_none() && item.status == "review" {
        let holder = Actor {
            agent: item.agent.clone(),
            session: item.session.clone(),
        };
        let next = format!(
            "fix or disprove the {left} finding(s) of the high-risk review (`chaperone finding list \
             --work {work}`), then verify again"
        );
        let input = UpdateInput {
            next_action: Some(next),
            ..UpdateInput::default()
        };
        let _ = ledger.work_update(&holder, work, &input, None, None, false)?;
    }
    let mut out = json!(recorded);
    // The PR was opened before this review.
    if found.iter().any(|f| f.out_of_date.is_some())
        && let Some(pr) = item.pr_ref.as_deref()
        && let Err(e) = same_steps(ledger, db, &item, pr, &head)
    {
        out["pr_body_error"] = json!(ErrorBody::from_cli(&e).message);
    }
    one(out)
}

/// `verify`'s: its open findings keep the lane out of ready, so no `queue run` starts it on a fix.
/// Not while the main review still blocks, as that asks for another commit.
pub fn after_fix(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    head: &str,
    actor: &Actor,
) -> Result<Option<Value>, CliError> {
    let pipeline = lane_pipeline(&ledger.work_get(work, &ledger.now()?)??)?;
    let plan = review::plan(pipeline).map_err(refuse)?;
    review::replay_high_risk(ledger, actor, work)??;
    let mut found = ledger.lane_findings(work)?.into_iter();
    if !HighRisk::on(ledger, work, head)?.rules(&plan)
        || found.any(|f| f.blocks && f.check != HIGH_RISK)
    {
        return Ok(None);
    }
    match run(ledger, db, work, Some(head), actor)? {
        Outcome::One(ruled) => Ok(Some(ruled)),
        _ => Ok(None),
    }
}

/// What the repo's other open pull requests change of `files`: the diffs of those with a lane
/// here, and what GitHub says of all.
fn others(
    ledger: &Ledger,
    item: &WorkItem,
    checkout: &Path,
    files: &[ChangedFile],
) -> Result<String, CliError> {
    let repo = |pr: &str| pr.split('#').next().unwrap_or_default().to_lowercase();
    let Some(ours) = item.pr_ref.as_deref().map(repo) else {
        let none =
            "\n## The other open pull requests\n\nNot read: this change has no pull request yet.\n";
        return Ok(none.into());
    };
    let (mut text, mut left) = (String::new(), OTHERS_BYTES);
    for lane in ledger.lanes(&ledger.now()?, false, None)? {
        let other = &lane.item;
        let over = other.id == item.id || is_terminal(&other.status) || lane.merged_at.is_some();
        let pr = other.pr_ref.as_deref().filter(|pr| repo(pr) == ours);
        let Some(pr) = pr.filter(|_| !over) else {
            continue;
        };
        text += &match beside(ledger, other, checkout, files) {
            Ok(None) => continue,
            Ok(Some((shared, diff))) => {
                let shown = review::whole_lines(&diff, left);
                left -= shown.len();
                let cut = match shown.len() < diff.len() {
                    true => format!(
                        " Only the first {} of its {} bytes are below.",
                        shown.len(),
                        diff.len()
                    ),
                    false => String::new(),
                };
                format!(
                    "\n### {pr}\n\nThe files both change, then its diff.{cut}\n\n{}\n{}",
                    review::fenced("", &shared),
                    review::fenced("diff", shown)
                )
            }
            Err(e) => format!(
                "\n### {pr}\n\nIts diff could not be read, so whether it changes the same files is \
                 not known:\n\n{}",
                review::fenced("", &ErrorBody::from_cli(&e).message)
            ),
        };
    }
    if text.is_empty() {
        text = "\nNone of this machine's lanes changes a file this one does.\n".into();
    }
    let paths = files.iter().map(|f| f.path.clone()).collect();
    let all = overlap(item.pr_ref.as_deref(), Some(paths))
        .into_iter()
        .map(|p| p.text);
    let all = review::fenced("", &all.collect::<Vec<_>>().join("\n"));
    Ok(format!(
        "\n## The other open pull requests\n{text}\n### On GitHub\n\nOf every open pull request, \
         those with no diff above too:\n\n{all}"
    ))
}

fn beside(
    ledger: &Ledger,
    other: &WorkItem,
    checkout: &Path,
    files: &[ChangedFile],
) -> Result<Option<(String, String)>, CliError> {
    let path = other.worktree_path.as_deref();
    let head = observed_head(path, other.branch.as_deref())?;
    let (Some(path), Some(head)) = (path, head) else {
        return Err(refuse("its worktree is gone".into()));
    };
    let wt = Path::new(path);
    let (base, theirs) = changed(ledger, wt, other, &head)?;
    let both = theirs
        .iter()
        .filter(|t| files.iter().any(|f| f.path == t.path));
    let both: Vec<&str> = both.map(|f| f.path.as_str()).collect();
    if both.is_empty() {
        return Ok(None);
    }
    let base = merge_base(wt, &base, &head)?;
    let fetch = ["fetch", "-q", "--no-tags", path, &head];
    harness_git(checkout, &fetch, Instant::now() + CHECKOUT_TIMEOUT)?;
    let mut shared = both[..both.len().min(SHARED)].join("\n");
    if both.len() > SHARED {
        shared += &format!("\nand {} more", both.len() - SHARED);
    }
    Ok(Some((shared, diff(checkout, &base, &head)?)))
}
