//! `chaperone explain`: the merge page's plain-words text (cli-contract.md, `explain`).

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use chaperone_core::checks::{Recorded, RunInput};
use chaperone_core::explain::{self, Given};
use chaperone_core::git;
use chaperone_core::ledger::{self, Actor, Evidence, Ledger};
use chaperone_core::review::{self, Agents};
use chaperone_core::work::{MergePage, WorkItem};

use serde_json::json;

use crate::checks::{self, RUN_TIMEOUT, refuse};
use crate::output::{CliError, ErrorBody, Outcome};

/// Runs in a process of its own, so a ready handoff neither waits for it nor fails with it.
pub fn start(db: &Path, work: i64, actor: &Actor) -> std::io::Result<()> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("--db").arg(db.canonicalize()?);
    cmd.args(["explain", &work.to_string(), "--missing"]);
    for (flag, of) in [("--agent", &actor.agent), ("--session", &actor.session)] {
        cmd.args(of.iter().flat_map(|of| [flag, of]));
    }
    cmd.current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
}

pub fn run(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    missing: bool,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    ledger.work_get(work, &ledger.now()?)??;
    let _lock = ledger::lock_explain(db, work)?;
    let store = Evidence::beside(db);
    let story = ledger.lane_story(&work.to_string(), &ledger.now()?, &store)??;
    let head = story.merge_page.as_ref().and_then(|p| p.head.clone());
    let (Some(page), Some(head)) = (story.merge_page, head) else {
        return Err(refuse(format!(
            "lane {work} handed off no commit to explain"
        )));
    };
    if missing && explain::written(ledger, work, &head)? {
        return crate::work::one(json!({"work_id": work, "head_sha": head, "already": true}));
    }
    let mut input = checks::run_input(work, explain::CHECK, head, String::new())?;
    let recorded = match ask(ledger, &store, &story.item, &page, &mut input, actor) {
        Ok(recorded) => recorded,
        Err(e) => explain::failed(ledger, actor, input, &ErrorBody::from_cli(&e).message)??,
    };
    crate::work::one(recorded)
}

fn ask(
    ledger: &Ledger,
    store: &Evidence,
    item: &WorkItem,
    page: &MergePage,
    input: &mut RunInput,
    actor: &Actor,
) -> Result<Recorded, CliError> {
    let wt = item.worktree_path.as_deref().map(Path::new);
    let wt = wt.filter(|wt| wt.is_absolute() && wt.is_dir());
    let wt =
        wt.ok_or_else(|| refuse("the lane's worktree is gone, and its diff with it".into()))?;
    let deadline = Instant::now() + RUN_TIMEOUT;
    let head = git::commit(Path::new("git"), wt, &input.head, deadline).map_err(refuse)?;
    let missing = || refuse(format!("commit {} is not in {}", input.head, wt.display()));
    let head = head.ok_or_else(missing)?;
    let tree = format!("{head}^{{tree}}");
    let (tree, _) = checks::harness_git(wt, &["rev-parse", "--verify", &tree], deadline)?;
    (input.head, input.tree) = (head.clone(), tree.trim().into());

    let planned = explain::plan().map_err(refuse)?;
    let (base, files) = checks::changed(ledger, wt, item, &head)?;
    let base = checks::merge_base(wt, &base, &head)?;
    let given = Given {
        goal: &review::goal(ledger, item)?,
        page,
        base: &base,
        diff: &checks::diff(wt, &base, &head)?,
        skipped: &checks::skipped(&files, checks::notes(wt)?.as_ref()),
    };
    let started = checks::agents(Some(ledger), [&planned])?;
    let agents = Agents::of(&started);
    let input = input.clone();
    Ok(explain::record(
        ledger, actor, input, &planned, &agents, &given, store,
    )??)
}
