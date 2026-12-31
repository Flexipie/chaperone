use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chaperone_core::ledger::{Ledger, LedgerError, lock_lane};
use chaperone_core::pipeline::sha_prefix_eq;
use chaperone_core::work::{EndedWorktree, WorkItem, waits_for};
use chaperone_core::{git, merge, procs};
use serde_json::{Value, json};

use crate::checks::harness_git;
use crate::orchestrate::{herdr, rows};
use crate::output::{CliError, ErrorBody};
use crate::update::base_branch;

const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// A worktree can hold gigabytes of build output.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(600);
/// A server's focus stays on the last workspace opened, whether or not anyone looks at it (#684).
const FOCUS_MINS: i64 = 60;
const WAITED_MINS: i64 = 30;
const CARGO_TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
const GONE: &str = "gone-";
const INDEX_CAP: usize = 64 << 20;

enum Cleaned {
    Removed,
    Waits(String),
}

pub fn run(ledger: &Ledger, db: &Path) -> Result<Value, CliError> {
    let (mut removed, mut waits, mut kept) = (vec![], vec![], vec![]);
    for (wt, lanes) in ended(ledger)? {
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
            Ok(Cleaned::Waits(why)) => waits.push(row(Some(why))),
            Err(e) => kept.push(row(Some(ErrorBody::from_cli(&e).message))),
        }
    }
    write_beside(db, ".kept", &json!(kept))?;
    Ok(json!({"removed": removed, "waits": waits, "kept": kept}))
}

fn ended(ledger: &Ledger) -> Result<BTreeMap<PathBuf, Vec<EndedWorktree>>, CliError> {
    let mut worktrees: BTreeMap<PathBuf, Vec<EndedWorktree>> = BTreeMap::new();
    for lane in ledger.work_ended_worktrees(&ledger.now()?)? {
        if is_here(&lane.worktree) {
            worktrees
                .entry(real(&lane.worktree))
                .or_default()
                .push(lane);
        }
    }
    Ok(worktrees)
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

pub(crate) fn is_here(worktree: &str) -> bool {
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

fn clean(ledger: &Ledger, wt: &Path, lanes: &[EndedWorktree]) -> Result<Cleaned, CliError> {
    let left = |why: String| Err(CliError::Internal(why));
    let waits = |why: &str| Ok(Cleaned::Waits(why.into()));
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
        return waits("it is the repo's main checkout");
    }
    if !crate::worktree::cleans_up(Path::new("git"), wt, until)? {
        return waits("the repo's profile switches it off");
    }
    for lane in lanes {
        if ledger.work_next_in_lane(lane.work_id)?.is_some() {
            return waits("the lane's next item takes the worktree");
        }
    }

    let last = &lanes[lanes.len() - 1];
    let safe = |sha: &str| -> Result<bool, CliError> {
        let mut merged = lanes.iter().filter_map(|l| l.merged.as_deref());
        Ok(merged.any(|m| sha_prefix_eq(m, sha, 7..=40, false))
            || (lanes.iter().any(|l| l.merged.is_none()) && held(wt, sha, until)?))
    };
    let head = git::head(Path::new("git"), wt, until).map_err(CliError::Internal)?;
    if !safe(&head)? {
        let at = merge::short(&head);
        return left(match &last.merged {
            Some(was) => format!(
                "it is at {at}, and the PR merged from {}",
                merge::short(was)
            ),
            None => format!("it is at {at}, which is neither on the base nor pushed"),
        });
    }
    let base = git::base_commit(Path::new("git"), wt, until).ok().flatten();
    let base = (base.map(|(base, _)| base_branch(wt, base, until))).transpose()?;
    let mut branches = BTreeSet::new();
    for branch in lanes.iter().filter_map(|l| l.branch.as_deref()) {
        let full = format!("refs/heads/{branch}");
        let format = "--format=%(objectname) %(worktreepath)";
        let tip = read(&["for-each-ref", format, &full])?;
        if let Some((tip, at)) = tip.trim_end_matches('\n').split_once(' ') {
            if !safe(tip)? {
                let at = merge::short(tip);
                return left(format!(
                    "its branch {branch} is at {at}, which no PR merged from"
                ));
            }
            if !at.is_empty() && Path::new(at) != wt {
                return left(format!("its branch {branch} is checked out in {at}"));
            }
            if base.as_deref() != Some(branch) {
                branches.insert(branch);
            }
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
    let (smokes, changed): (Vec<_>, Vec<_>) =
        entries.partition(|e| is_smoke(e) && lanes.iter().all(|l| l.merged.is_some()));
    let more = |n: usize| match n {
        1 => String::new(),
        n => format!(" and {} more", n - 1),
    };
    if let Some(first) = changed.first() {
        let more = more(changed.len());
        return left(format!("it has uncommitted changes: {}{more}", &first[3..]));
    }
    let hidden = hidden(wt, until)?;
    if let Some(first) = hidden.first() {
        let (first, more) = (first.display(), more(hidden.len()));
        return left(format!(
            "it has files hidden from git status (skip-worktree or assume-unchanged): {first}{more}"
        ));
    }
    let worktrees = read(&["worktree", "list", "--porcelain"])?;
    let mut worktrees = worktrees
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "));
    if let Some(inner) =
        worktrees.find(|at| is_here(at) && real(at) != wt && real(at).starts_with(wt))
    {
        return left(format!("another worktree is in it: {inner}"));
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
    if workspaces.iter().any(|w| w["focused"] != false) && last.ended_mins < FOCUS_MINS {
        return left("its workspace is focused".into());
    }
    let agents = merge::agents(OsStr::new("herdr")).map_err(CliError::Internal)?;
    let ids: Vec<&str> = workspaces
        .iter()
        .filter_map(|w| w["workspace_id"].as_str())
        .collect();
    let mut shells = Vec::new();
    for pane in rows("pane").map_err(CliError::Internal)? {
        let inside = |v: &Value| v.as_str().is_some_and(|at| real(at).starts_with(wt));
        let of = pane["workspace_id"].as_str().unwrap_or("unknown");
        if (inside(&pane["cwd"]) || inside(&pane["foreground_cwd"])) && !ids.contains(&of) {
            return left(format!("a terminal of another workspace, {of}, is in it"));
        }
        if ids.contains(&of) {
            shells.push(shell_of(&pane)?);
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
            "working" => return waits("its agent is working"),
            status => return left(format!("the agent in its workspace is {status}")),
        }
    }

    if let Some(command) = procs::busy_in(wt, &shells).map_err(LedgerError::from)? {
        return waits(&runs("worktree or workspace", &command));
    }
    let work_ids = |lanes: &[EndedWorktree]| lanes.iter().map(|l| l.work_id).collect::<Vec<_>>();
    if ended(ledger)?.get(wt).map(|now| work_ids(now)) != Some(work_ids(lanes)) {
        return waits("its lanes changed while it was checked");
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

/// The files on disk whose changes `git status` leaves out: assume-unchanged (a lower-case tag)
/// or skip-worktree (`S`), which a sparse checkout also sets on files it does not write.
fn hidden(wt: &Path, until: Instant) -> Result<Vec<PathBuf>, CliError> {
    let args = ["ls-files", "-v", "-z"];
    let Ok((out, false)) = git::git(Path::new("git"), wt, &args, until, INDEX_CAP) else {
        return Err(CliError::Internal("git ls-files: no whole answer".into()));
    };
    let marked = out.split(|b| *b == 0).filter_map(|e| match e {
        [tag, b' ', path @ ..] if tag.is_ascii_lowercase() || *tag == b'S' => {
            Some(PathBuf::from(OsStr::from_bytes(path)))
        }
        _ => None,
    });
    Ok(marked
        .filter(|path| wt.join(path).symlink_metadata().is_ok())
        .collect())
}

fn shell_of(pane: &Value) -> Result<u32, CliError> {
    let id = pane["pane_id"].as_str().unwrap_or("unknown");
    let info = herdr(&["pane", "process-info", "--pane", id]).map_err(CliError::Internal)?;
    let shell = info["result"]["process_info"]["shell_pid"].as_u64();
    shell.and_then(|pid| pid.try_into().ok()).ok_or_else(|| {
        CliError::Internal(format!("herdr pane process-info: no shell_pid for {id}"))
    })
}

fn runs(place: &str, command: &str) -> String {
    let command: String = command.chars().take(80).collect();
    format!("a process runs in its {place}: {command}")
}

/// A local ref of a branch deleted at origin stays until a prune, so only one still at origin counts.
fn held(wt: &Path, sha: &str, until: Instant) -> Result<bool, CliError> {
    let read = |args: &[&str]| harness_git(wt, args, until).map(|(out, _)| out);
    if let Some((_, base)) = git::base_commit(Path::new("git"), wt, until).ok().flatten()
        && read(&["rev-list", "--count", sha, "--not", &base])?.trim() == "0"
    {
        return Ok(true);
    }
    let as_origin_lists = "--format=%(objectname)%09refs/heads/%(refname:lstrip=3)";
    let origin = "refs/remotes/origin";
    let known = read(&["for-each-ref", "--contains", sha, as_origin_lists, origin])?;
    if known.is_empty() {
        return Ok(false);
    }
    let there = read(&["ls-remote", "--heads", "origin"])?;
    Ok(known.lines().any(|k| there.lines().any(|t| t == k)))
}

/// Printed by `work sweep-merged`; `kept` also holds `{path, why}` for a folder that could not be removed.
pub fn builds(ledger: &Ledger, db: &Path) -> Result<Value, CliError> {
    let db = std::path::absolute(db).map_err(LedgerError::from)?;
    let targets = db.with_file_name("targets");
    let (mut removed, mut kept) = (vec![], vec![]);
    for lane in waiting(ledger)? {
        match give_back(ledger, &db, &lane) {
            Ok(paths) => removed.extend(paths),
            Err(e) => {
                kept.push(json!({"work_id": lane.id, "why": ErrorBody::from_cli(&e).message}));
            }
        }
    }
    // Also those a stopped sweep left.
    for entry in std::fs::read_dir(&targets).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(GONE)
            && is_folder(&entry.path())
            && let Err(e) = std::fs::remove_dir_all(entry.path())
        {
            kept.push(json!({"path": entry.path(), "why": e.to_string()}));
        }
    }
    Ok(json!({"removed": removed, "kept": kept}))
}

fn waiting(ledger: &Ledger) -> Result<Vec<WorkItem>, CliError> {
    let questions = ledger.questions(None)?;
    let asks = |id| (questions.iter()).any(|q| q.work_id == Some(id) && q.answer.is_none());
    let mut lanes = ledger.lanes(&ledger.now()?, false, None)?;
    lanes.retain(|l| {
        let (w, p) = (&l.item, &l.progress);
        let next = w.next_action.as_deref().unwrap_or_default();
        let waits = p.step == "ready"
            || asks(w.id)
            || !waits_for(&w.status, w.blocker.as_deref(), next).is_empty();
        !matches!(w.status.as_str(), "queued" | "done")
            && waits
            && p.idle_mins >= WAITED_MINS
            && p.running_check.is_none()
    });
    Ok(lanes.into_iter().map(|l| l.item).collect())
}

/// Moved out of the way in one step, so a build that starts meanwhile never gets half a folder.
fn give_back(ledger: &Ledger, db: &Path, lane: &WorkItem) -> Result<Vec<PathBuf>, CliError> {
    let targets = db.with_file_name("targets");
    let left = |why: String| Err(CliError::Internal(why));
    let until = Instant::now() + READ_TIMEOUT;
    let wt = lane.worktree_path.as_deref();
    let wt = wt.filter(|wt| is_here(wt)).map(real);
    let mut builds = vec![targets.join(format!("lane-{}", lane.id))];
    builds.retain(|b| is_folder(b));
    if let Some(wt) = &wt
        && is_cargos(wt, until)?
    {
        builds.push(wt.join("target"));
    }
    if builds.is_empty() {
        return Ok(builds);
    }
    let _lock = lock_lane(db, lane.id)??;
    if !waiting(ledger)?.iter().any(|w| w.id == lane.id) {
        return left("it no longer waits".into());
    }
    if let Some(wt) = &wt {
        if !crate::worktree::cleans_up(Path::new("git"), wt, until)? {
            return left("the repo's profile switches it off".into());
        }
        let agents = merge::agents(OsStr::new("herdr")).map_err(CliError::Internal)?;
        for agent in agents.as_array().into_iter().flatten() {
            let inside = agent["cwd"]
                .as_str()
                .is_some_and(|at| real(at).starts_with(wt));
            let status = agent["agent_status"].as_str().unwrap_or("unknown");
            if (inside || merge::runs_agent(std::slice::from_ref(agent), lane))
                && !matches!(status, "idle" | "done")
            {
                return left(format!("its agent is {status}"));
            }
        }
        if let Some(command) = procs::busy_in(wt, &[]).map_err(LedgerError::from)? {
            return left(runs("worktree", &command));
        }
    }
    std::fs::create_dir_all(&targets).map_err(LedgerError::from)?;
    for (n, build) in builds.iter().enumerate() {
        let gone = format!("{GONE}{}-{}-{n}", lane.id, std::process::id());
        match std::fs::rename(build, targets.join(gone)) {
            Err(e) if e.kind() == ErrorKind::CrossesDevices => std::fs::remove_dir_all(build),
            moved => moved,
        }
        .map_err(LedgerError::from)?;
    }
    Ok(builds)
}

fn is_folder(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

fn is_cargos(wt: &Path, until: Instant) -> Result<bool, CliError> {
    let target = wt.join("target");
    let tag = std::fs::read(target.join("CACHEDIR.TAG")).unwrap_or_default();
    if !is_folder(&target) || !tag.starts_with(CARGO_TAG) || !wt.join(".git").is_file() {
        return Ok(false);
    }
    let status = ["status", "--porcelain", "--ignored", "--", "target"];
    Ok(harness_git(wt, &status, until)?.0 == "!! target/\n")
}

/// The lane skill has a lane write `smoke-<work id>.sh`.
fn is_smoke(entry: &str) -> bool {
    let n = entry.strip_prefix("?? smoke-");
    n.and_then(|n| n.strip_suffix(".sh"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn real(path: &str) -> PathBuf {
    Path::new(path)
        .canonicalize()
        .unwrap_or_else(|_| path.into())
}
