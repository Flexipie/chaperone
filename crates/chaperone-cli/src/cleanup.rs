//! Removes a merged lane's herdr workspace, worktree and branch (#523). What
//! it leaves alone is kept in a file beside the ledger, for the inbox.

use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chaperone_core::ledger::{Ledger, LedgerError};
use chaperone_core::pipeline::sha_prefix_eq;
use chaperone_core::work::MergedWorktree;
use chaperone_core::{child, git, merge};
use serde_json::{Value, json};

use crate::checks::harness_git;
use crate::output::{CliError, ErrorBody};

const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// A worktree can hold gigabytes of build output.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(600);

enum Cleaned {
    Removed,
    /// Nothing for the owner to do: a later look may remove it.
    Waits(&'static str),
}

/// Cleans up after every merged lane whose worktree is on this machine.
/// `{removed, waits, kept}`, each a list of `{work_id, worktree}`, the last
/// two with `why`.
pub fn run(ledger: &Ledger, db: &Path) -> Result<Value, CliError> {
    let (mut removed, mut waits, mut kept) = (vec![], vec![], vec![]);
    for lane in ledger.work_merged_worktrees()? {
        if !is_here(&lane.worktree) {
            continue;
        }
        let row = |why: Option<String>| {
            let mut row = json!({"work_id": lane.work_id, "worktree": lane.worktree});
            if let Some(why) = why {
                row["why"] = json!(why);
            }
            row
        };
        match clean(ledger, &lane) {
            Ok(Cleaned::Removed) => removed.push(row(None)),
            Ok(Cleaned::Waits(why)) => waits.push(row(Some(why.into()))),
            Err(e) => kept.push(row(Some(ErrorBody::from_cli(&e).message))),
        }
    }
    let pending = beside(db, &format!(".kept.{}", std::process::id()));
    std::fs::write(&pending, json!(kept).to_string()).map_err(LedgerError::from)?;
    std::fs::rename(pending, beside(db, ".kept")).map_err(LedgerError::from)?;
    Ok(json!({"removed": removed, "waits": waits, "kept": kept}))
}

/// The lanes the last [`run`] left alone whose worktree is still here.
pub fn kept(db: &Path) -> Result<Vec<Value>, CliError> {
    let text = match std::fs::read(beside(db, ".kept")) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        read => read.map_err(LedgerError::from)?,
    };
    let mut rows: Vec<Value> = serde_json::from_slice(&text)
        .map_err(|e| CliError::Internal(format!("{}: {e}", beside(db, ".kept").display())))?;
    rows.retain(|r| r["worktree"].as_str().is_some_and(is_here));
    Ok(rows)
}

fn is_here(worktree: &str) -> bool {
    Path::new(worktree).is_absolute() && Path::new(worktree).is_dir()
}

fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(db);
    name.push(suffix);
    name.into()
}

/// An error is why the lane is left alone.
fn clean(ledger: &Ledger, lane: &MergedWorktree) -> Result<Cleaned, CliError> {
    let left = |why: String| Err(CliError::Internal(why));
    let wt = &Path::new(&lane.worktree)
        .canonicalize()
        .map_err(LedgerError::from)?;
    let until = Instant::now() + READ_TIMEOUT;
    let read = |args: &[&str]| harness_git(wt, args, until).map(|(out, _)| out);

    let dirs = ["--show-toplevel", "--absolute-git-dir", "--git-common-dir"];
    let dirs = read(&[&["rev-parse", "--path-format=absolute"], &dirs[..]].concat())?;
    let [top, git_dir, common] = dirs.lines().map(Path::new).collect::<Vec<_>>()[..] else {
        return left(format!("git rev-parse: unexpected answer {dirs:?}"));
    };
    if top != wt {
        return left("its folder is no longer a git worktree".into());
    }
    if git_dir == common {
        return Ok(Cleaned::Waits("it is the repo's main checkout"));
    }
    if !chaperone_graph::cleans_up(Path::new("git"), wt, until)? {
        return Ok(Cleaned::Waits("the repo's profile switches it off"));
    }
    if ledger.work_next_in_lane(lane.work_id)?.is_some() {
        return Ok(Cleaned::Waits("the lane's next item takes the worktree"));
    }

    let merged = |sha: &str| sha_prefix_eq(&lane.head, sha, 7..=40, false);
    let head = git::head(Path::new("git"), wt, until).map_err(CliError::Internal)?;
    if !merged(&head) {
        let (at, was) = (merge::short(&head), merge::short(&lane.head));
        return left(format!("it is at {at}, and the PR merged from {was}"));
    }
    let mut branch_here = None;
    if let Some(branch) = &lane.branch {
        let full = format!("refs/heads/{branch}");
        let format = "--format=%(objectname) %(worktreepath)";
        let tip = read(&["for-each-ref", format, &full])?;
        if let Some((tip, at)) = tip.trim_end_matches('\n').split_once(' ') {
            if !merged(tip) {
                let (at, was) = (merge::short(tip), merge::short(&lane.head));
                return left(format!(
                    "its branch is at {at}, and the PR merged from {was}"
                ));
            }
            if !at.is_empty() && Path::new(at) != wt {
                return left(format!("its branch is checked out in {at}"));
            }
            branch_here = Some(branch);
        }
    }
    let status = [
        "status",
        "--porcelain",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=none",
        "--no-renames",
    ];
    let status = read(&status)?;
    let entries = status.split('\0').filter(|e| !e.is_empty());
    let (smokes, changed): (Vec<_>, Vec<_>) = entries.partition(|e| is_smoke(e));
    if let Some(first) = changed.first() {
        let more = match changed.len() {
            1 => String::new(),
            n => format!(" and {} more", n - 1),
        };
        return left(format!("it has uncommitted changes: {}{more}", &first[3..]));
    }
    for (file, why) in [
        ("locked", "its worktree is locked (git worktree lock)"),
        ("modules", "it has submodules, which git does not remove"),
    ] {
        if git_dir.join(file).exists() {
            return left(why.into());
        }
    }

    let workspaces = workspaces_at(wt).map_err(CliError::Internal)?;
    if workspaces.iter().any(|w| w["focused"] != false) {
        return Ok(Cleaned::Waits("its workspace is focused"));
    }
    let agents = merge::agents(OsStr::new("herdr")).map_err(CliError::Internal)?;
    let ids: Vec<&str> = workspaces
        .iter()
        .filter_map(|w| w["workspace_id"].as_str())
        .collect();
    for agent in agents.as_array().into_iter().flatten() {
        if !agent["workspace_id"]
            .as_str()
            .is_some_and(|w| ids.contains(&w))
        {
            continue;
        }
        match agent["agent_status"].as_str().unwrap_or("unknown") {
            "idle" | "done" => {}
            "working" => return Ok(Cleaned::Waits("its agent is working")),
            status => return left(format!("the agent in its workspace is {status}")),
        }
    }

    for id in ids {
        herdr(&["workspace", "close", id]).map_err(CliError::Internal)?;
    }
    for smoke in smokes {
        std::fs::remove_file(wt.join(&smoke[3..])).map_err(LedgerError::from)?;
    }
    let until = Instant::now() + REMOVE_TIMEOUT;
    let path = wt.to_string_lossy();
    harness_git(common, &["worktree", "remove", &path], until)?;
    if let Some(branch) = branch_here {
        harness_git(common, &["branch", "-D", "--", branch], until)?;
    }
    Ok(Cleaned::Removed)
}

/// A `git status` entry for the smoke script the lane skill has a lane write.
fn is_smoke(entry: &str) -> bool {
    let n = entry.strip_prefix("?? smoke-");
    n.and_then(|n| n.strip_suffix(".sh"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The herdr workspaces open on the checkout `wt`, whichever the lane was
/// started in.
fn workspaces_at(wt: &Path) -> Result<Vec<Value>, String> {
    let out = herdr(&["workspace", "list"])?;
    let mut v: Value =
        serde_json::from_str(&out).map_err(|e| format!("herdr workspace list: {e}"))?;
    let Value::Array(mut all) = v["result"]["workspaces"].take() else {
        return Err("herdr workspace list: no workspaces in its answer".into());
    };
    all.retain(|w| {
        let at = w["worktree"]["checkout_path"].as_str().map(Path::new);
        at.is_some_and(|at| at.canonicalize().is_ok_and(|at| at == wt))
    });
    Ok(all)
}

fn herdr(args: &[&str]) -> Result<String, String> {
    child::cli("herdr", OsStr::new("herdr"), args, READ_TIMEOUT, "")
}
