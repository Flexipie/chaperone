use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chaperone_core::checks::{AttentionInput, NOTE_CHARS};
use chaperone_core::git;
use chaperone_core::ledger::{Actor, Ledger, LedgerError, lock_lane};
use chaperone_core::merge::{prompt_agent, short};
use chaperone_core::overlap::MergeOrder;
use chaperone_core::pipeline::sha_prefix_eq;
use chaperone_core::work::{LaneRow, QUIET_MINS, WorkItem};
use serde_json::{Value, json};

use crate::checks::harness_git;
use crate::cleanup::beside;
use crate::holds;
use crate::hook;
use crate::inbox::{unbroken, waits};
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
    /// It cannot take its turn, for a reason a person should read or for none.
    Passed(Option<String>),
}

/// The lanes that can merge, the one that merges next first.
pub struct Turns {
    lanes: Vec<LaneRow>,
    /// Every open lane that nothing holds, also one still building.
    go_on: HashSet<i64>,
    orders: Vec<MergeOrder>,
}

impl Turns {
    pub fn read(ledger: &Ledger) -> Result<Turns, CliError> {
        let asked = ledger.questions(None)?.into_iter();
        let asked = asked
            .filter(|q| q.answer.is_none())
            .filter_map(|q| q.work_id);
        let held = holds::on(ledger)?.into_iter().filter_map(|h| h.work);
        let held: HashSet<i64> = asked.chain(held).collect();
        let (mut lanes, mut go_on) = (Vec::new(), HashSet::new());
        for lane in ledger.lanes(&ledger.now()?, false, None)? {
            let item = &lane.item;
            let started = !matches!(item.status.as_str(), "queued" | "done");
            if !started || lane.merged_at.is_some() || held.contains(&item.id) {
                continue;
            }
            let ready = lane.board.as_ref().filter(|b| b.ready);
            let stuck = match ready {
                Some(board) => {
                    let handed = board.handoff.as_ref();
                    let head = handed.and_then(|h| h.handoff.commit.as_deref());
                    let pr = item.pr_ref.as_deref();
                    lane.refused.is_some()
                        || ledger.overrule_holds(item.id, pr, head.unwrap_or_default())?
                }
                None => waits(ledger, &lane, false)?.is_some(),
            };
            if stuck {
                continue;
            }
            go_on.insert(item.id);
            let (since, told) = ledger.merge_turn(item.id)?;
            let can_merge = ready.is_some() || lane.progress.ci_wait.is_some() || told;
            if can_merge && ledger.work_stack_parent(item.id)?.is_none() {
                lanes.push(((since.is_none(), since, item.id), lane));
            }
        }
        lanes.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(Turns {
            lanes: lanes.into_iter().map(|(_, lane)| lane).collect(),
            go_on,
            orders: ledger.merge_orders()?,
        })
    }

    fn waits(&self, work: i64) -> bool {
        let mut before = self.orders.iter().filter(|o| o.then.0 == work);
        before.any(|o| self.go_on.contains(&o.first.0))
    }

    /// Whether another lane of `item`'s repo merges before it; a stacked lane has no turn.
    pub fn others_first(&self, ledger: &Ledger, item: &WorkItem) -> Result<bool, CliError> {
        let repo = |w: &WorkItem| w.repo_slug.as_ref().map(|r| r.to_lowercase());
        if repo(item).is_none() || ledger.work_stack_parent(item.id)?.is_some() {
            return Ok(false);
        }
        let ours = self.lanes.iter().filter(|l| repo(&l.item) == repo(item));
        let next = ours.map(|l| l.item.id).find(|id| !self.waits(*id));
        Ok(self.waits(item.id) || next.is_some_and(|id| id != item.id))
    }

    fn next(&mut self) -> Option<LaneRow> {
        let at = self.lanes.iter().position(|l| !self.waits(l.item.id))?;
        Some(self.lanes.remove(at))
    }
}

pub fn run(ledger: &Ledger, db: &Path, actor: &Actor) -> Result<Value, CliError> {
    let (mut told, mut waits, mut errors) = (vec![], vec![], vec![]);
    let (mut bases, mut taken) = (HashMap::new(), HashSet::new());
    let mut turns = Turns::read(ledger)?;
    while let Some(lane) = turns.next() {
        let item = &lane.item;
        let seen = look(ledger, db, actor, &lane, &mut bases, &mut taken);
        if matches!(seen, Ok(Seen::Passed(_)) | Err(_)) {
            turns.go_on.remove(&item.id);
        }
        match seen {
            Ok(Seen::Quiet | Seen::Passed(None)) => {}
            Ok(Seen::Told(base, files)) => {
                told.push(json!({"work_id": item.id, "base": base, "files": files}));
            }
            Ok(Seen::Waits(why) | Seen::Passed(Some(why))) => {
                waits.push(json!({"work_id": item.id, "why": why}))
            }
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
    lane: &LaneRow,
    bases: &mut HashMap<PathBuf, Result<String, String>>,
    taken: &mut HashSet<PathBuf>,
) -> Result<Seen, CliError> {
    let item = &lane.item;
    let head = observed_head(item.worktree_path.as_deref(), item.branch.as_deref())?;
    let (Some(head), Some(wt)) = (head, item.worktree_path.as_deref().map(Path::new)) else {
        return Ok(Seen::Passed(None));
    };
    let until = Instant::now() + GIT_TIMEOUT;
    let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let (common, _) = harness_git(wt, &common, until)?;
    let clone = PathBuf::from(common.trim());
    if taken.contains(&clone) {
        return Ok(Seen::Quiet);
    }
    let base = bases.entry(clone.clone());
    let base = base.or_insert_with(|| fetched(wt).map_err(|e| ErrorBody::from_cli(&e).message));
    let base = base.clone().map_err(CliError::Internal)?;
    let file = told_base(db, item.id);
    let files = git::conflicts(Path::new("git"), wt, &base, &head, until);
    let files = files.map_err(CliError::Internal)?;
    let handed = lane.board.as_ref().filter(|b| b.ready);
    let handed = handed.map(|b| b.handoff.as_ref().and_then(|h| h.handoff.commit.as_deref()));
    let on_head =
        |commit: Option<&str>| commit.is_none_or(|c| sha_prefix_eq(c, &head, 7..=40, false));
    let under_way = lane.progress.ci_wait.is_none() && !handed.is_some_and(on_head);
    if files.is_empty() && !under_way {
        taken.insert(clone);
        return Ok(Seen::Quiet);
    }
    let name = item.agent.as_deref().unwrap_or_default();
    let idle = match idle(name)? {
        Ok(idle) => idle,
        Err(why) => return Ok(Seen::Passed(Some(why))),
    };
    if files.is_empty() || told(&file, &base)? {
        let checks = lane.progress.running_check.is_some();
        if idle && !checks && lane.progress.idle_mins >= QUIET_MINS {
            let why =
                format!("agent {name} was told, and recorded no step for {QUIET_MINS} minutes");
            return Ok(Seen::Passed(Some(why)));
        }
        taken.insert(clone);
        return Ok(Seen::Quiet);
    }
    taken.insert(clone);
    let named = in_conflict(&files);
    let problem = format!("no longer merges with it. Conflicts: {named}");
    let prompt = prompt(&base, &head, &problem, "");
    let key = format!("update:{base}");
    Ok(
        match tell(ledger, db, actor, item, idle, (&file, &base), &prompt, key)? {
            Told::Now => Seen::Told(base, files),
            Told::Before => Seen::Quiet,
            Told::Waits(why) => Seen::Waits(why),
        },
    )
}

enum Told {
    Now,
    Before,
    Waits(String),
}

/// The base a lane was last told to merge.
fn told_base(db: &Path, work: i64) -> PathBuf {
    beside(db, &format!(".lane-{work}.base"))
}

fn told(file: &Path, what: &str) -> Result<bool, LedgerError> {
    match std::fs::read_to_string(file) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        read => Ok(read? == what),
    }
}

/// Whether the agent `name` waits for a prompt, or why it can take none.
fn idle(name: &str) -> Result<Result<bool, String>, CliError> {
    let (agents, _) = herdr_agents().map_err(CliError::Internal)?;
    let mut agents = agents.as_array().into_iter().flatten();
    let Some(agent) = agents.find(|a| a["name"] == name) else {
        return Ok(Err(format!("no agent {name} runs")));
    };
    Ok(match agent["agent_status"].as_str() {
        Some("blocked") => Err(format!("agent {name} shows a dialog")),
        status => Ok(matches!(status, Some("idle" | "done"))),
    })
}

fn in_conflict(files: &[String]) -> String {
    let more = match files.len().saturating_sub(FILES) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!("{}{more}", files[..files.len().min(FILES)].join(", "))
}

fn prompt(base: &str, head: &str, problem: &str, then: &str) -> String {
    unbroken(&format!(
        "Chaperone (update): the base branch is at {base}, and your branch at {} {problem}. If \
         you are ready or have a PR open, first hand off `active`, next_action `merging the \
         base`. Finish what is under way, then `git fetch origin` and `git merge {base}`, \
         {MERGE_ONLY}.{then} Then go back to where you were: a lane past building verifies and \
         hands off ready again. Ask only if both sides cannot stay; else nobody has to answer \
         this.",
        short(head)
    ))
}

/// Prompts the lane's agent once for what `file` then holds.
#[allow(clippy::too_many_arguments)]
fn tell(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    item: &WorkItem,
    idle: bool,
    (file, what): (&Path, &str),
    prompt: &str,
    key: String,
) -> Result<Told, CliError> {
    let Ok(_lock) = lock_lane(db, item.id)? else {
        return Ok(Told::Waits("a check of it runs".into()));
    };
    // Another sweep or merge may have told it since.
    if told(file, what)? {
        return Ok(Told::Before);
    }
    let name = item.agent.as_deref().unwrap_or_default();
    if !idle {
        return Ok(Told::Waits(format!("agent {name} is busy")));
    }
    prompt_agent(OsStr::new("herdr"), name, prompt).map_err(CliError::Internal)?;
    std::fs::write(file, what).map_err(LedgerError::from)?;
    let record = AttentionInput {
        work: item.id,
        kind: "prompted".into(),
        by: "orchestrator".into(),
        note: Some(prompt.chars().take(NOTE_CHARS).collect()),
        idempotency_key: Some(key),
        ..AttentionInput::default()
    };
    ledger.attention_record(actor, &record)??;
    Ok(Told::Now)
}

/// Tells lane `item`, once for the two commits, that its PR at `head` does not fit `base`.
/// What the merge says of that; `Err` says why the lane does not know yet.
pub fn tell_unfit(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    item: &WorkItem,
    (head, base): (&str, &str),
    problem: &str,
    conflict: bool,
) -> Result<String, String> {
    let said = |e: CliError| ErrorBody::from_cli(&e).message;
    let (file, what, then) = if conflict {
        (told_base(db, item.id), base.to_string(), String::new())
    } else {
        let then = format!(
            " Fix what fails in a commit after the merge (`chaperone check run fits --work {}` \
             has the end of the output).",
            item.id
        );
        let file = beside(db, &format!(".lane-{}.unfit", item.id));
        (file, format!("{head} {base}"), then)
    };
    let prompt = prompt(base, head, problem, &then);
    // It merges on the owner's words: this refusal is what tells it, as its agent is busy with it.
    if hook::spawned().is_some() && std::env::var("DAISY_AGENT").ok() == item.agent {
        return Ok(format!(
            "This is your own lane. {}",
            prompt.trim_end_matches('.')
        ));
    }
    let known = "The lane was told, and nobody else has to act";
    if told(&file, &what).map_err(|e| said(e.into()))? {
        return Ok(known.into());
    }
    let idle = idle(item.agent.as_deref().unwrap_or_default()).map_err(said)??;
    let key = if conflict {
        format!("update:{base}")
    } else {
        format!("unfit:{head}:{base}")
    };
    match tell(ledger, db, actor, item, idle, (&file, &what), &prompt, key).map_err(said)? {
        Told::Now | Told::Before => Ok(known.into()),
        Told::Waits(why) => Err(why),
    }
}

pub fn base_branch(wt: &Path, base: &str, until: Instant) -> Result<String, CliError> {
    let full = git::base_ref(base);
    let (name, _) = harness_git(wt, &["rev-parse", "--abbrev-ref", &full], until)?;
    Ok(name.trim().trim_start_matches("origin/").into())
}

/// The commit of the base branch in `wt`, fetched now.
pub fn fetched(wt: &Path) -> Result<String, CliError> {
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
