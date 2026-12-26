use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chaperone_core::ledger::{Ledger, LedgerError};
use chaperone_core::pipeline::sha_prefix_eq;
use chaperone_core::work::MergedWorktree;
use chaperone_core::{git, merge};
use serde_json::{Value, json};

use crate::checks::harness_git;
use crate::orchestrate::{herdr, rows};
use crate::output::{CliError, ErrorBody};

const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// A worktree can hold gigabytes of build output.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(600);

enum Cleaned {
    Removed,
    Waits(&'static str),
}

pub fn run(ledger: &Ledger, db: &Path) -> Result<Value, CliError> {
    let (mut removed, mut waits, mut kept) = (vec![], vec![], vec![]);
    let mut worktrees: BTreeMap<PathBuf, Vec<MergedWorktree>> = BTreeMap::new();
    for lane in ledger.work_merged_worktrees()? {
        if is_here(&lane.worktree) {
            worktrees
                .entry(real(&lane.worktree))
                .or_default()
                .push(lane);
        }
    }
    for (wt, lanes) in worktrees {
        let last = &lanes[lanes.len() - 1];
        let row = |why: Option<String>| {
            let mut row = json!({"work_id": last.work_id, "worktree": last.worktree});
            if let Some(why) = why {
                row["why"] = json!(why);
            }
            row
        };
        match clean(ledger, &wt, &lanes) {
            Ok(Cleaned::Removed) => removed.push(row(None)),
            Ok(Cleaned::Waits(why)) => waits.push(row(Some(why.into()))),
            Err(e) => kept.push(row(Some(ErrorBody::from_cli(&e).message))),
        }
    }
    write_beside(db, ".kept", &json!(kept))?;
    Ok(json!({"removed": removed, "waits": waits, "kept": kept}))
}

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

pub(crate) fn write_beside(db: &Path, suffix: &str, v: &Value) -> Result<(), CliError> {
    let pending = beside(db, &format!("{suffix}.{}", std::process::id()));
    std::fs::write(&pending, v.to_string()).map_err(LedgerError::from)?;
    std::fs::rename(pending, beside(db, suffix)).map_err(LedgerError::from)?;
    Ok(())
}

pub(crate) fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(db);
    name.push(suffix);
    name.into()
}

fn clean(ledger: &Ledger, wt: &Path, lanes: &[MergedWorktree]) -> Result<Cleaned, CliError> {
    let left = |why: String| Err(CliError::Internal(why));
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
    for lane in lanes {
        if ledger.work_next_in_lane(lane.work_id)?.is_some() {
            return Ok(Cleaned::Waits("the lane's next item takes the worktree"));
        }
    }

    let merged = |sha: &str| (lanes.iter()).any(|l| sha_prefix_eq(&l.head, sha, 7..=40, false));
    let head = git::head(Path::new("git"), wt, until).map_err(CliError::Internal)?;
    if !merged(&head) {
        let was = merge::short(&lanes[lanes.len() - 1].head);
        let at = merge::short(&head);
        return left(format!("it is at {at}, and the PR merged from {was}"));
    }
    let mut branches = BTreeSet::new();
    for branch in lanes.iter().filter_map(|l| l.branch.as_deref()) {
        let full = format!("refs/heads/{branch}");
        let format = "--format=%(objectname) %(worktreepath)";
        let tip = read(&["for-each-ref", format, &full])?;
        if let Some((tip, at)) = tip.trim_end_matches('\n').split_once(' ') {
            if !merged(tip) {
                let at = merge::short(tip);
                return left(format!(
                    "its branch {branch} is at {at}, which no PR merged from"
                ));
            }
            if !at.is_empty() && Path::new(at) != wt {
                return left(format!("its branch {branch} is checked out in {at}"));
            }
            branches.insert(branch);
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

    let is_at = |v: &Value| v.as_str().is_some_and(|at| real(at) == wt);
    let mut workspaces = rows("workspace").map_err(CliError::Internal)?;
    workspaces.retain(|w| is_at(&w["worktree"]["checkout_path"]));
    if workspaces.iter().any(|w| w["focused"] != false) {
        return Ok(Cleaned::Waits("its workspace is focused"));
    }
    let agents = merge::agents(OsStr::new("herdr")).map_err(CliError::Internal)?;
    let ids: Vec<&str> = workspaces
        .iter()
        .filter_map(|w| w["workspace_id"].as_str())
        .collect();
    for pane in rows("pane").map_err(CliError::Internal)? {
        let inside = |v: &Value| v.as_str().is_some_and(|at| real(at).starts_with(wt));
        let of = pane["workspace_id"].as_str().unwrap_or("unknown");
        if (inside(&pane["cwd"]) || inside(&pane["foreground_cwd"])) && !ids.contains(&of) {
            return left(format!("a terminal of another workspace, {of}, is in it"));
        }
    }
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
    // Never --force: git then refuses what changed since the checks above (#523).
    harness_git(common, &["worktree", "remove", &path], until)?;
    for branch in branches {
        harness_git(common, &["branch", "-D", "--", branch], until)?;
    }
    Ok(Cleaned::Removed)
}

/// The lane skill has a lane write `smoke-<work id>.sh`.
fn is_smoke(entry: &str) -> bool {
    let n = entry.strip_prefix("?? smoke-");
    n.and_then(|n| n.strip_suffix(".sh"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn real(path: &str) -> PathBuf {
    Path::new(path)
        .canonicalize()
        .unwrap_or_else(|_| path.into())
}
