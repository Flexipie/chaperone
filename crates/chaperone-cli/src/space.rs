//! What lanes' worktrees and builds take on this machine's disk, for `chaperone report`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::child;
use chaperone_core::ledger::Ledger;
use serde_json::{Value, json};

use crate::cleanup::is_here;

/// Under the 20 s another machine waits for the whole report.
const TIMEOUT: Duration = Duration::from_secs(10);
const FULL_PCT: u64 = 85;
const KB_PER_GB: f64 = 1024.0 * 1024.0;

/// Null for what could not be read.
pub fn read(ledger: &Ledger, db: &Path) -> Value {
    let (Ok(worktrees), Ok(db)) = (ledger.work_worktrees(), std::path::absolute(db)) else {
        return Value::Null;
    };
    let (home, targets) = (db.with_file_name(""), db.with_file_name("targets"));
    // The repo's main checkout is no lane's.
    let is_lanes = |wt: &String| is_here(wt) && Path::new(wt).join(".git").is_file();
    let folders = worktrees.into_iter().filter(is_lanes).map(PathBuf::from);
    let folders: Vec<PathBuf> = folders
        .chain(targets.is_dir().then(|| targets.clone()))
        .collect();
    let until = Instant::now() + TIMEOUT;
    // First, so that a slow du leaves it time.
    let disk = disk(folders.iter().chain([&home]), until);
    let sizes = sizes(&folders, until);
    let gb = |builds: bool| {
        let all = sizes.as_ref()?.iter();
        let of = all.filter(|s| (s.1 == targets) == builds);
        let kb: u64 = of.map(|s| s.0).sum();
        Some((kb as f64 / KB_PER_GB * 10.0).round() / 10.0)
    };
    json!({
        "full_pct": disk.map(|d| d.0),
        "nearly_full": disk.map(|d| d.0 > FULL_PCT),
        "free_gb": disk.map(|d| (d.1 as f64 / KB_PER_GB).round()),
        "worktrees_gb": gb(false),
        "builds_gb": gb(true),
    })
}

/// KB of each folder, None unless all were read. A running build that changes one makes du fail
/// with every size printed.
fn sizes(folders: &[PathBuf], until: Instant) -> Option<Vec<(u64, PathBuf)>> {
    if folders.is_empty() {
        return Some(Vec::new());
    }
    let out = run("du", "-sk", folders.iter(), until)?;
    let line = |l: &str| {
        let (kb, path) = l.split_once('\t')?;
        Some((kb.parse().ok()?, path.into()))
    };
    let sizes: Vec<_> = out.lines().filter_map(line).collect();
    (sizes.len() == folders.len()).then_some(sizes)
}

/// The fullest disk under `paths`: percent used and KB free.
fn disk<'a>(paths: impl Iterator<Item = &'a PathBuf>, until: Instant) -> Option<(u64, u64)> {
    let out = run("df", "-Pk", paths, until)?;
    let line = |l: &str| {
        let words: Vec<&str> = l.split_whitespace().collect();
        let mut pairs = words.windows(2);
        pairs.find_map(|w| Some((w[1].strip_suffix('%')?.parse().ok()?, w[0].parse().ok()?)))
    };
    out.lines().skip(1).filter_map(line).max_by_key(|d| d.0)
}

fn run<'a>(
    name: &str,
    flags: &str,
    paths: impl Iterator<Item = &'a PathBuf>,
    until: Instant,
) -> Option<String> {
    let mut cmd = Command::new(name);
    cmd.args([flags, "--"]).args(paths).env("LC_ALL", "C");
    let done = child::run(&mut cmd, until, 1 << 20).ok()?;
    Some(String::from_utf8_lossy(&done.out).into_owned())
}
