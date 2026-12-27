//! git calls in a worktree, under a deadline: the profile reads and the
//! checks' diffs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::child;

/// Where a lane's base is looked for, before its claimed `base_sha`.
pub const BASES: [&str; 3] = ["origin/HEAD", "origin/main", "origin/master"];

/// The commit of each base compared with the forge, by its full ref.
static PINNED: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// Reads `base` at `commit` for the rest of this process, wherever its ref
/// moves in the clone meanwhile. A process checks one lane.
pub fn pin(base: &str, commit: String) {
    let mut pinned = PINNED.lock().unwrap_or_else(PoisonError::into_inner);
    pinned.insert(base_ref(base), commit);
}

/// Reads every base from its ref again, for a process that goes on after the base moved.
pub fn unpin() {
    PINNED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

/// The commit [`pin`] gave `base`.
pub fn pinned(base: &str) -> Option<String> {
    let pinned = PINNED.lock().unwrap_or_else(PoisonError::into_inner);
    pinned.get(&base_ref(base)).cloned()
}

/// `base`'s full name when it is one of [`BASES`], since a short name
/// resolves to a local branch of that name first; anything else (a claimed
/// `base_sha`) as it is.
pub fn base_ref(base: &str) -> String {
    if BASES.contains(&base) {
        format!("refs/remotes/{base}")
    } else {
        base.to_string()
    }
}

/// The revision git is given for `base`: the commit it is pinned at, else
/// its [`base_ref`].
pub fn base_rev(base: &str) -> String {
    pinned(base).unwrap_or_else(|| base_ref(base))
}

/// The pinned one of [`BASES`], else the first this clone has, and its
/// commit.
pub fn base_commit(
    bin: &Path,
    wt: &Path,
    deadline: Instant,
) -> Result<Option<(&'static str, String)>, Failure> {
    if let Some(found) = BASES.iter().find_map(|b| Some((*b, pinned(b)?))) {
        return Ok(Some(found));
    }
    let refs = BASES.map(|base| format!("{} ", base_ref(base)));
    let mut args = vec!["for-each-ref", "--format=%(refname) %(objectname)"];
    args.extend(refs.iter().map(|r| r.trim_end()));
    let (have, _) = git(bin, wt, &args, deadline, 4096)?;
    let have = String::from_utf8_lossy(&have);
    Ok(BASES.iter().zip(&refs).find_map(|(base, full)| {
        let commit = have.lines().find_map(|l| l.strip_prefix(full.as_str()))?;
        Some((*base, commit.to_string()))
    }))
}

/// The git binary itself, from its exec path: macOS's `/usr/bin/git` is
/// an xcrun shim that adds about 9 ms to every call. Else plain `git`.
pub fn git_bin(deadline: Instant) -> PathBuf {
    let found = git(
        Path::new("git"),
        Path::new("."),
        &["--exec-path"],
        deadline,
        4096,
    )
    .ok();
    found
        .map(|(out, _)| Path::new(String::from_utf8_lossy(&out).trim()).join("git"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "git".into())
}

pub enum Failure {
    TimedOut,
    /// A revision this clone does not have.
    BadRevision,
    Other(String),
}

/// A variable that points git at a repository other than `-C`'s, or
/// passes it config that beats the repository's own (a caller's
/// `GIT_CONFIG_COUNT` could turn a hook back on): none reaches a git call
/// here or a test command the harness runs.
pub fn repo_var(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    GIT_REPO_VARS.contains(&&*name)
        || matches!(&*name, "GIT_CONFIG_PARAMETERS" | "GIT_CONFIG_COUNT")
        || name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
}

/// The ones git sets for hooks and `rebase --exec`.
const GIT_REPO_VARS: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// One git call in `wt`, never taking the worktree's index lock (it
/// belongs to the lane) and never prompting.
pub fn git(
    bin: &Path,
    wt: &Path,
    args: &[&str],
    deadline: Instant,
    cap: usize,
) -> Result<(Vec<u8>, bool), Failure> {
    ran(command(bin, wt), args, deadline, cap)
}

/// [`git`] on the index file `index`, not the worktree's own.
pub fn git_on(
    index: &Path,
    wt: &Path,
    args: &[&str],
    deadline: Instant,
    cap: usize,
) -> Result<(Vec<u8>, bool), Failure> {
    let mut cmd = command(Path::new("git"), wt);
    cmd.env("GIT_INDEX_FILE", index);
    ran(cmd, args, deadline, cap)
}

fn ran(
    mut cmd: Command,
    args: &[&str],
    deadline: Instant,
    cap: usize,
) -> Result<(Vec<u8>, bool), Failure> {
    cmd.args(args);
    let done = child::run(&mut cmd, deadline, cap).map_err(|e| match e {
        child::Failed::TimedOut => Failure::TimedOut,
        child::Failed::Spawn(e) | child::Failed::Wait(e) => Failure::Other(format!("git: {e}")),
    })?;
    if !done.status.success() {
        let err = String::from_utf8_lossy(&done.err);
        // The last is `rev-parse --verify`'s.
        let missing = [
            "unknown revision",
            "bad revision",
            "Invalid revision range",
            "Needed a single revision",
        ];
        if missing.iter().any(|m| err.contains(m)) {
            return Err(Failure::BadRevision);
        }
        // The fatal line is last; warnings come before it.
        let line: String = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(300)
            .collect();
        return Err(Failure::Other(format!("git {}: {line}", args[0])));
    }
    Ok((done.out, done.cut))
}

/// `git -C wt`, with no variable that points it elsewhere.
fn command(bin: &Path, wt: &Path) -> Command {
    let mut cmd = Command::new(bin);
    for (v, _) in std::env::vars_os().filter(|(v, _)| repo_var(v)) {
        cmd.env_remove(v);
    }
    cmd.arg("-C")
        .arg(wt)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        // A replace ref would make a commit read as another's tree.
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        // So would the clone's `info/grafts`. A path that cannot exist:
        // git prints a deprecation hint for any graft file it can open.
        .env("GIT_GRAFT_FILE", "/dev/null/none")
        // Messages in English, so a missing revision is recognised.
        .env("LC_ALL", "C")
        // It beats `-U`: no caller's context width hides a moved line.
        .env_remove("GIT_DIFF_OPTS");
    cmd
}

/// What `head` changes against `base`, whatever either's place in history:
/// the sha256 of `git patch-id --verbatim` (whitespace counts; line
/// numbers do not) on the diff with binary content, and of the diff's file
/// header lines, as a git before 2.41 leaves modes out of a patch-id. Three
/// lines of context whatever the config, as patch-id ignores where a hunk
/// is. None for an empty diff or one past `cap` bytes.
pub fn patch_id(
    bin: &Path,
    wt: &Path,
    base: &str,
    head: &str,
    deadline: Instant,
    cap: usize,
) -> Result<Option<String>, Failure> {
    let args = [
        "diff",
        "--binary",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
    ];
    // Config's `diff.ignoreSubmodules` or `diff.submodule` would hide a
    // pointer change from patch-id.
    let subs = ["--ignore-submodules=none", "--submodule=short"];
    let rest = [&subs[..], &["-U3", "--no-renames", base, head, "--"]].concat();
    let args = [&args[..], &rest].concat();
    let (diff, cut) = git(bin, wt, &args, deadline, cap)?;
    if cut || diff.is_empty() {
        return Ok(None);
    }
    let mut cmd = command(bin, wt);
    cmd.args(["patch-id", "--verbatim"]);
    let id = match child::run_input(&mut cmd, Some(&diff), deadline, 4096) {
        Ok(done) if done.status.success() => done.out,
        Ok(_) => return Err(Failure::Other("git patch-id failed".into())),
        Err(child::Failed::TimedOut) => return Err(Failure::TimedOut),
        Err(child::Failed::Spawn(e) | child::Failed::Wait(e)) => {
            return Err(Failure::Other(format!("git patch-id: {e}")));
        }
    };
    let mut hash = Sha256::new();
    hash.update(&id);
    let headers = diff.split(|&b| b == b'\n').filter(|l| {
        let heads = [
            "diff --git ",
            "old mode ",
            "new mode ",
            "new file mode ",
            "deleted file mode ",
        ];
        heads.iter().any(|h| l.starts_with(h.as_bytes()))
    });
    for line in headers {
        hash.update(line);
        hash.update(b"\n");
    }
    Ok(Some(format!("{:x}", hash.finalize())))
}

/// A file a lane's worktree changes against its base.
#[derive(Clone, Debug, Serialize)]
pub struct ChangedFile {
    pub path: String,
    /// Lines against the merge base: the worktree's from [`changed_files`],
    /// a commit's from [`commit_files`]. None for a binary file and an
    /// untracked one.
    pub added: Option<u64>,
    pub removed: Option<u64>,
    pub untracked: bool,
}

/// Every file the worktree `wt` changes against the first base this clone
/// has ([`BASES`], then the claimed `base_sha`): committed and uncommitted
/// (no renames, so both sides of a move), then untracked. The base and
/// the files; output past `cap` fails, since a cut list hides changes.
/// Uncommitted edits do not move the reflog, so a caller that rereads on
/// it misses them until the next commit.
pub fn changed_files(
    bin: &Path,
    wt: &Path,
    base_sha: Option<&str>,
    deadline: Instant,
    cap: usize,
) -> Result<(String, Vec<ChangedFile>), String> {
    let bases = BASES.iter().copied().chain(base_sha);
    let (base, mut files) = numstat(bin, wt, bases, None, deadline, cap)?;
    let args = [
        "ls-files",
        "-z",
        "-o",
        "--exclude-standard",
        "--full-name",
        "--",
        ":/",
    ];
    let untracked = whole(bin, wt, &args, deadline, cap)?.unwrap_or_default();
    files.extend(split_z(&untracked).map(|path| ChangedFile {
        path: path.to_string(),
        added: None,
        removed: None,
        untracked: true,
    }));
    Ok((base, files))
}

/// [`changed_files`] for what the commit `rev` holds: no uncommitted edit
/// and no untracked file. `rev` is a sha from [`head`], so the counts are
/// that commit's even when the worktree's `HEAD` has moved since.
pub fn commit_files(
    bin: &Path,
    wt: &Path,
    base_sha: Option<&str>,
    rev: &str,
    deadline: Instant,
    cap: usize,
) -> Result<(String, Vec<ChangedFile>), String> {
    let pinned = BASES.into_iter().find(|b| pinned(b).is_some());
    let bases = match pinned {
        Some(base) => vec![base],
        None => BASES.into_iter().chain(base_sha).collect(),
    };
    numstat(bin, wt, bases, Some(rev), deadline, cap)
}

/// What the commit `rev` changes since `from`, an ancestor of it, as
/// [`commit_files`] counts it.
pub fn files_since(
    bin: &Path,
    wt: &Path,
    from: &str,
    rev: &str,
    deadline: Instant,
    cap: usize,
) -> Result<Vec<ChangedFile>, String> {
    Ok(numstat(bin, wt, [from], Some(rev), deadline, cap)?.1)
}

/// The commit `rev` names in `wt`, as a full sha; None when `wt` has no
/// such revision. `rev` is passed as it is: give a full ref name or `HEAD`.
pub fn commit(
    bin: &Path,
    wt: &Path,
    rev: &str,
    deadline: Instant,
) -> Result<Option<String>, String> {
    let rev = format!("{rev}^{{commit}}");
    match git(bin, wt, &["rev-parse", "--verify", &rev], deadline, 4096) {
        Ok((out, _)) => Ok(Some(String::from_utf8_lossy(&out).trim().to_string())),
        Err(Failure::BadRevision) => Ok(None),
        Err(Failure::TimedOut) => Err("git rev-parse: timed out, retry".into()),
        Err(Failure::Other(e)) => Err(e),
    }
}

/// The commit `wt`'s `HEAD` is at, as a full sha. A repository with no
/// commit yet fails.
pub fn head(bin: &Path, wt: &Path, deadline: Instant) -> Result<String, String> {
    commit(bin, wt, "HEAD", deadline)?.ok_or_else(|| "git rev-parse: no HEAD commit".into())
}

/// Writes neither the worktree nor its index.
pub fn conflicts(
    bin: &Path,
    wt: &Path,
    base: &str,
    head: &str,
    deadline: Instant,
) -> Result<Vec<String>, String> {
    let mut cmd = command(bin, wt);
    cmd.args(["merge-tree", "--write-tree", "--name-only", "-z"]);
    cmd.args(["--no-messages", base, head]);
    let done = child::run(&mut cmd, deadline, 1 << 20).map_err(|e| match e {
        child::Failed::TimedOut => "git merge-tree: timed out".to_string(),
        child::Failed::Spawn(e) | child::Failed::Wait(e) => format!("git merge-tree: {e}"),
    })?;
    match done.status.code() {
        Some(0) => Ok(Vec::new()),
        // The first field is the tree it wrote.
        Some(1) => Ok(split_z(&done.out).skip(1).collect()),
        _ => {
            let err = String::from_utf8_lossy(&done.err);
            Err(format!("git merge-tree: {}", err.trim()))
        }
    }
}

/// One call's whole output, None for a revision this clone lacks. Output
/// past `cap` fails.
fn whole(
    bin: &Path,
    wt: &Path,
    args: &[&str],
    deadline: Instant,
    cap: usize,
) -> Result<Option<Vec<u8>>, String> {
    match git(bin, wt, args, deadline, cap) {
        Ok((_, true)) => Err(format!("git {}: past {cap} bytes", args[0])),
        Ok((out, false)) => Ok(Some(out)),
        Err(Failure::BadRevision) => Ok(None),
        Err(Failure::TimedOut) => Err(format!("git {}: timed out", args[0])),
        Err(Failure::Other(e)) => Err(e),
    }
}

/// The numstat of the worktree, or of the commit `rev`, against the merge
/// base with the first of `bases` this clone has.
fn numstat<'a>(
    bin: &Path,
    wt: &Path,
    bases: impl IntoIterator<Item = &'a str>,
    rev: Option<&str>,
    deadline: Instant,
    cap: usize,
) -> Result<(String, Vec<ChangedFile>), String> {
    let mut found = None;
    for base in bases {
        let full = base_rev(base);
        // `--end-of-options`: a claimed base_sha is not checked as hex.
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--numstat",
            "-z",
            "--no-renames",
            "--merge-base",
            "--end-of-options",
            &full,
        ];
        args.extend(rev);
        args.push("--");
        // A base this clone lacks: try the next one.
        if let Some(out) = whole(bin, wt, &args, deadline, cap)? {
            found = Some((base.to_string(), out));
            break;
        }
    }
    let Some((base, out)) = found else {
        return Err(format!(
            "no base: none of {} or the claimed base_sha is in this clone",
            BASES.join(", ")
        ));
    };
    // `<added>\t<removed>\t<path>\0`, `-` for a binary file's counts.
    let files = split_z(&out)
        .filter_map(|row| {
            let mut cols = row.splitn(3, '\t');
            let (added, removed) = (cols.next()?.parse().ok(), cols.next()?.parse().ok());
            Some(ChangedFile {
                path: cols.next()?.to_string(),
                added,
                removed,
                untracked: false,
            })
        })
        .collect();
    Ok((base, files))
}

fn split_z(out: &[u8]) -> impl Iterator<Item = String> + '_ {
    out.split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
}
