use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chaperone_core::checks::{AttentionInput, NOTE_CHARS};
use chaperone_core::ledger::{Actor, Ledger, LedgerError, lock_lane};
use chaperone_core::merge::{prompt_agent, short};
use chaperone_core::{git, work::WorkItem};
use serde_json::{Value, json};

use crate::checks::harness_git;
use crate::cleanup::beside;
use crate::inbox::unbroken;
use crate::lanes::herdr_agents;
use crate::output::{CliError, ErrorBody};
use crate::work::observed_head;

const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const FILES: usize = 10;
pub const MERGE_ONLY: &str = "never a rebase. Keep both sides' behavior and change nothing else in \
                              the merge commit, or the review reads it as new work";

enum Seen {
    Quiet,
    Told(String, Vec<String>),
    Waits(String),
}

pub fn run(ledger: &Ledger, db: &Path, actor: &Actor) -> Result<Value, CliError> {
    let (mut told, mut waits, mut errors) = (vec![], vec![], vec![]);
    let mut bases = HashMap::new();
    for lane in ledger.lanes(&ledger.now()?, false, None)? {
        let item = &lane.item;
        let started = !matches!(item.status.as_str(), "queued" | "done");
        if !started || lane.merged_at.is_some() || ledger.work_stack_parent(item.id)?.is_some() {
            continue;
        }
        match look(ledger, db, actor, item, &mut bases) {
            Ok(Seen::Quiet) => {}
            Ok(Seen::Told(base, files)) => {
                told.push(json!({"work_id": item.id, "base": base, "files": files}));
            }
            Ok(Seen::Waits(why)) => waits.push(json!({"work_id": item.id, "why": why})),
            Err(e) => {
                let error = ErrorBody::from_cli(&e).message;
                errors.push(json!({"work_id": item.id, "error": error}));
            }
        }
    }
    Ok(json!({"told": told, "waits": waits, "errors": errors}))
}

fn look(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    item: &WorkItem,
    bases: &mut HashMap<PathBuf, Result<String, String>>,
) -> Result<Seen, CliError> {
    let head = observed_head(item.worktree_path.as_deref(), item.branch.as_deref())?;
    let (Some(head), Some(wt)) = (head, item.worktree_path.as_deref().map(Path::new)) else {
        return Ok(Seen::Quiet);
    };
    let until = Instant::now() + GIT_TIMEOUT;
    let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let (common, _) = harness_git(wt, &common, until)?;
    let base = bases.entry(common.trim().into());
    let base = base.or_insert_with(|| fetched(wt).map_err(|e| ErrorBody::from_cli(&e).message));
    let base = base.clone().map_err(CliError::Internal)?;
    let file = beside(db, &format!(".lane-{}.base", item.id));
    let told = || match std::fs::read_to_string(&file) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        read => read.map(|last| last == base).map_err(LedgerError::from),
    };
    if told()? {
        return Ok(Seen::Quiet);
    }
    let files = git::conflicts(Path::new("git"), wt, &base, &head, until);
    let files = files.map_err(CliError::Internal)?;
    if files.is_empty() {
        return Ok(Seen::Quiet);
    }
    let Ok(_lock) = lock_lane(db, item.id)? else {
        return Ok(Seen::Waits("a check of it runs".into()));
    };
    // Another sweep may have told it since.
    if told()? {
        return Ok(Seen::Quiet);
    }
    let name = item.agent.as_deref().unwrap_or_default();
    let (agents, _) = herdr_agents().map_err(CliError::Internal)?;
    let mut agents = agents.as_array().into_iter().flatten();
    match agents.find(|a| a["name"] == name) {
        Some(a) if matches!(a["agent_status"].as_str(), Some("idle" | "done")) => {}
        Some(_) => return Ok(Seen::Waits(format!("agent {name} is busy"))),
        None => return Ok(Seen::Waits(format!("no agent {name} runs"))),
    }
    let more = match files.len().saturating_sub(FILES) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    let named = files[..files.len().min(FILES)].join(", ");
    let prompt = unbroken(&format!(
        "Chaperone (update): the base branch is at {base}, and your branch at {} no longer merges \
         with it. Conflicts: {named}{more}. If you are ready or have a PR open, first hand off \
         `active`, next_action `merging the base`. Finish what is under way, then `git fetch \
         origin` and `git merge {base}`, {MERGE_ONLY}. Then go back to \
         where you were: a lane past building verifies and hands off ready again. Ask only if \
         both sides cannot stay; else nobody has to answer this.",
        short(&head)
    ));
    prompt_agent(OsStr::new("herdr"), name, &prompt).map_err(CliError::Internal)?;
    std::fs::write(&file, &base).map_err(LedgerError::from)?;
    let record = AttentionInput {
        work: item.id,
        kind: "prompted".into(),
        by: "orchestrator".into(),
        note: Some(prompt.chars().take(NOTE_CHARS).collect()),
        idempotency_key: Some(format!("update:{base}")),
        ..AttentionInput::default()
    };
    ledger.attention_record(actor, &record)??;
    Ok(Seen::Told(base, files))
}

pub fn base_branch(wt: &Path, base: &str, until: Instant) -> Result<String, CliError> {
    let full = git::base_ref(base);
    let (name, _) = harness_git(wt, &["rev-parse", "--abbrev-ref", &full], until)?;
    Ok(name.trim().trim_start_matches("origin/").into())
}

fn fetched(wt: &Path) -> Result<String, CliError> {
    let until = Instant::now() + GIT_TIMEOUT;
    let read = || -> Result<(&str, String), CliError> {
        git::base_commit(Path::new("git"), wt, until)
            .ok()
            .flatten()
            .ok_or_else(|| CliError::Internal(format!("no base branch in {}", wt.display())))
    };
    let branch = base_branch(wt, read()?.0, until)?;
    let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
    let fetch = ["fetch", "-q", "--no-tags", "origin", &refspec];
    harness_git(wt, &fetch, until)?;
    Ok(read()?.1)
}
