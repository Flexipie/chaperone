//! The processes a lane left running in its worktree (a dev server, a
//! watcher), stopped when it hands off done or cancelled.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::child;

const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_CAP: usize = 4 << 20;

pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub pgid: u32,
    /// It has a controlling terminal: the owner's shell, or what they started from one.
    pub tty: bool,
    pub command: String,
    pub cwd: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
pub struct Stopped {
    pub pid: u32,
    pub cwd: String,
    pub command: String,
}

/// The processes of `me`'s user with no controlling terminal whose
/// directory is `worktree` or under it, never `me`'s ancestors or its
/// process group (its own children, and the rest of a pipeline it runs in).
/// A lane's tool calls run with no terminal; the owner's shells and what
/// they start from one have one. Nothing when `me` is not in the table.
pub fn left_in<'a>(table: &'a [Proc], me: u32, worktree: &Path) -> Vec<&'a Proc> {
    let row = |pid| table.iter().find(|p| p.pid == pid);
    let Some((uid, pgid)) = row(me).map(|p| (p.uid, p.pgid)) else {
        return Vec::new();
    };
    let mut spared = HashSet::from([me]);
    let mut at = me;
    while let Some(p) = row(at) {
        if !spared.insert(p.ppid) {
            break;
        }
        at = p.ppid;
    }
    table
        .iter()
        .filter(|p| !p.tty && p.uid == uid && p.pgid != pgid && !spared.contains(&p.pid))
        .filter(|p| p.cwd.as_deref().is_some_and(|c| c.starts_with(worktree)))
        .collect()
}

/// [`stop_left`] in a lane's `worktree` once it has ended; None when it has
/// none, a relative one or one that is gone.
pub fn stop_in(worktree: Option<&str>) -> Option<Result<Vec<Stopped>, String>> {
    let wt = Path::new(worktree?);
    (wt.is_absolute() && wt.is_dir()).then(|| stop_left(wt).map_err(|e| e.to_string()))
}

/// Stops what [`left_in`] picks for this process: SIGTERM, then SIGKILL to
/// any still running after [`child::GRACE`].
pub fn stop_left(worktree: &Path) -> std::io::Result<Vec<Stopped>> {
    let worktree = worktree.canonicalize()?;
    let mut table = processes()?;
    cwds(&mut table)?;
    let picked = left_in(&table, std::process::id(), &worktree);
    for p in &picked {
        child::signal("-TERM", p.pid.to_string())?;
    }
    let alive = |p: &&&Proc| child::signal("-0", p.pid.to_string()).is_ok_and(|s| s.success());
    let until = Instant::now() + child::GRACE;
    while picked.iter().any(|p| alive(&p)) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    for p in picked.iter().filter(alive) {
        child::signal("-KILL", p.pid.to_string())?;
    }
    Ok(picked
        .into_iter()
        .map(|p| Stopped {
            pid: p.pid,
            cwd: p
                .cwd
                .as_deref()
                .unwrap_or(Path::new(""))
                .to_string_lossy()
                .into(),
            command: p.command.clone(),
        })
        .collect())
}

fn list(cmd: &mut Command) -> std::io::Result<String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let failed = |why: String| std::io::Error::other(format!("{name}: {why}"));
    let done = child::run(cmd, Instant::now() + LIST_TIMEOUT, LIST_CAP).map_err(|e| match e {
        child::Failed::TimedOut => failed("timed out".into()),
        child::Failed::Spawn(e) | child::Failed::Wait(e) => failed(e.to_string()),
    })?;
    if done.cut {
        return Err(failed("output past its cap".into()));
    }
    if !done.status.success() && done.out.is_empty() {
        return Err(failed(String::from_utf8_lossy(&done.err).trim().into()));
    }
    Ok(String::from_utf8_lossy(&done.out).into_owned())
}

fn processes() -> std::io::Result<Vec<Proc>> {
    let out = list(Command::new("ps").args(["-A", "-o", "pid=,ppid=,uid=,pgid=,tty=,command="]))?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let mut num = || f.next()?.parse().ok();
            let (pid, ppid, uid, pgid) = (num()?, num()?, num()?, num()?);
            let tty = !f.next()?.starts_with('?');
            let command = f.collect::<Vec<_>>().join(" ");
            Some(Proc {
                pid,
                ppid,
                uid,
                pgid,
                tty,
                command,
                cwd: None,
            })
        })
        .collect())
}

/// Each process's directory, where it can be read.
#[cfg(target_os = "linux")]
fn cwds(table: &mut [Proc]) -> std::io::Result<()> {
    for p in table {
        p.cwd = std::fs::read_link(format!("/proc/{}/cwd", p.pid)).ok();
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn cwds(table: &mut [Proc]) -> std::io::Result<()> {
    let me = std::process::id();
    let Some(uid) = table.iter().find(|p| p.pid == me).map(|p| p.uid) else {
        return Ok(());
    };
    let uid = uid.to_string();
    let out = list(Command::new("lsof").args(["-a", "-w", "-d", "cwd", "-u", &uid, "-Fn"]))?;
    let mut pid = None;
    for line in out.lines() {
        match line.split_at_checked(1) {
            Some(("p", n)) => pid = n.parse().ok(),
            Some(("n", path)) => {
                if let Some(p) = table.iter_mut().find(|p| Some(p.pid) == pid) {
                    p.cwd = Some(path.into());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, pgid: u32, uid: u32, cwd: &str) -> Proc {
        let tty = pid == 26;
        let cwd = (!cwd.is_empty()).then(|| cwd.into());
        Proc {
            pid,
            ppid,
            uid,
            pgid,
            tty,
            command: format!("cmd{pid}"),
            cwd,
        }
    }

    #[test]
    fn picks_the_users_terminal_less_processes_in_the_worktree_outside_the_callers_line_and_group()
    {
        let table = [
            p(1, 0, 1, 0, "/"),
            p(10, 1, 10, 501, "/x/wt"),
            p(11, 10, 11, 501, "/x/wt/sub"),
            p(12, 11, 12, 501, "/x/wt"),
            p(13, 12, 12, 501, "/x/wt"),
            p(14, 11, 12, 501, "/x/wt"),
            p(20, 1, 20, 501, "/x/wt"),
            p(21, 20, 20, 501, "/x/wt/a/b"),
            p(22, 1, 22, 501, "/x/wt2"),
            p(23, 1, 23, 501, "/x"),
            p(24, 1, 24, 502, "/x/wt"),
            p(25, 1, 25, 501, ""),
            p(26, 1, 26, 501, "/x/wt"),
        ];
        let picked: Vec<u32> = left_in(&table, 12, Path::new("/x/wt"))
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(picked, [20, 21]);
        assert!(left_in(&table, 99, Path::new("/x/wt")).is_empty());
    }
}
