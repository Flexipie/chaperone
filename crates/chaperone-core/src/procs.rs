use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::child;
use crate::ledger::{Ledger, redact_text};
use crate::queue::AGENTS;
use crate::review::cut;

const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_CAP: usize = 4 << 20;
const COMMAND_CHARS: usize = 80;

pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub pgid: u32,
    /// It has a controlling terminal: the owner's shell, or what they started from one.
    pub tty: bool,
    pub secs: Option<u64>,
    pub command: String,
    pub cwd: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
pub struct Stopped {
    pub pid: u32,
    pub cwd: String,
    pub command: String,
}

/// What an idle agent's own commands do.
#[derive(Debug, PartialEq)]
pub enum Left {
    Nothing,
    Command {
        pid: u32,
        text: String,
        secs: u64,
        /// The process under it that only waits, as its line has it.
        wait: Option<String>,
    },
    Unknown,
}

pub fn agent_left(herdr: &OsStr, pane: &str, worktree: &Path) -> Result<Left, String> {
    let args = ["pane", "process-info", "--pane", pane];
    let out = child::cli("herdr", herdr, &args, LIST_TIMEOUT, "")?;
    let v: Value = serde_json::from_str(&out).map_err(|e| format!("herdr pane: {e}"))?;
    let group = v["result"]["process_info"]["foreground_processes"].as_array();
    let claude = group
        .into_iter()
        .flatten()
        .filter(|p| p["name"] == "claude");
    let agents: Vec<u32> = claude
        .filter_map(|p| p["pid"].as_u64()?.try_into().ok())
        .collect();
    let read = || -> std::io::Result<Left> {
        let worktree = worktree.canonicalize()?;
        let mut table = processes()?;
        cwds(&mut table)?;
        Ok(left_by(&table, &agents, &worktree))
    };
    read().map_err(|e| e.to_string())
}

/// Claude Code runs a command in a shell of its own process group, with no terminal, that loads
/// a file under `shell-snapshots`. Its MCP servers stay in its own group.
fn left_by(table: &[Proc], agents: &[u32], worktree: &Path) -> Left {
    let Some(agent) = table.iter().find(|p| agents.contains(&p.pid)) else {
        return Left::Unknown;
    };
    let left = || table.iter().filter(|p| p.pgid != agent.pgid);
    let own = || left().filter(|p| agents.contains(&p.ppid));
    let short = |text: String| cut(&redact_text(&text).0, COMMAND_CHARS);
    let commands = own().filter_map(|p| {
        let (secs, text) = (p.secs?, shell_command(&p.command)?);
        let mut under = table
            .iter()
            .filter(|c| line(table, c).any(|up| up.pid == p.pid));
        let wait = under.find_map(|c| wait_command(&c.command));
        Some((p.pid, secs, text, wait))
    });
    if let Some((pid, secs, text, wait)) = commands.max_by_key(|c| (c.3.is_none(), c.1)) {
        return Left::Command {
            pid,
            text: short(text),
            secs,
            wait: wait.map(short),
        };
    }
    let under = |p: &Proc| p.cwd.as_deref().is_some_and(|c| c.starts_with(worktree));
    if own().next().is_some() || left().any(|p| !p.tty && under(p)) {
        return Left::Unknown;
    }
    Left::Nothing
}

fn shell_command(line: &str) -> Option<String> {
    let (_, line) = line.split_once("shell-snapshots")?;
    let (_, line) = line.split_once("&& eval '")?;
    let (text, _) = line.rsplit_once("' ")?;
    Some(text.replace(r#"'"'"'"#, "'"))
}

/// `wait-for`, `gh pr checks --watch` or `gh run watch`, itself or as a script its shell runs.
fn wait_command(line: &str) -> Option<String> {
    let name = |w: &str| w.rsplit('/').next().unwrap_or(w).to_string();
    let (first, rest) = line.split_once(' ')?;
    let line = match &*name(first) {
        "sh" | "bash" => rest,
        _ => line,
    };
    let (program, args) = line.split_once(' ')?;
    let program = name(program);
    let words: Vec<&str> = args.split(' ').collect();
    let waits = match (&*program, &words[..]) {
        ("wait-for", _) | ("gh", ["run", "watch", ..]) => true,
        ("gh", ["pr", "checks", rest @ ..]) => rest.contains(&"--watch"),
        _ => false,
    };
    waits.then(|| format!("{program} {args}"))
}

/// `ps`'s `[[days-]hours:]minutes:seconds`.
fn etime(text: &str) -> Option<u64> {
    let (days, time) = text.split_once('-').unwrap_or(("0", text));
    let (rest, secs) = time.rsplit_once(':')?;
    let (hours, mins) = rest.rsplit_once(':').unwrap_or(("0", rest));
    let n = |part: &str| part.parse::<u64>().ok();
    Some(((n(days)? * 24 + n(hours)?) * 60 + n(mins)?) * 60 + n(secs)?)
}

/// The processes a lane left in `worktree`, seen from `me`, the call that
/// ends it: of `me`'s user, with the directory `worktree` or under it,
/// whose line up to the lane's agent (`me`'s nearest ancestor with a
/// terminal, or `me`) or, once the agent is gone, up to an orphan whose
/// directory is in the worktree, has no terminal. The owner's shells, and
/// what they or an editor start, are spared: their line holds a terminal
/// or ends at the editor. Never `me`'s ancestors or its process group (its
/// own children, and the rest of a pipeline it runs in). Nothing when `me`
/// is not in the table.
pub fn left_in<'a>(table: &'a [Proc], me: u32, worktree: &Path) -> Vec<&'a Proc> {
    let row = |pid: u32| -> Option<&'a Proc> { table.iter().find(|p| p.pid == pid) };
    let Some(caller) = row(me) else {
        return Vec::new();
    };
    let (mut spared, mut at, mut agent) = (HashSet::from([me]), caller, None);
    loop {
        if agent.is_none() && at.tty {
            agent = Some(at.pid);
        }
        match row(at.ppid) {
            Some(up) if spared.insert(up.pid) => at = up,
            _ => break,
        }
    }
    let under = |p: &Proc| p.cwd.as_deref().is_some_and(|c| c.starts_with(worktree));
    let lanes = |mut p: &'a Proc| {
        for _ in 0..table.len() {
            if p.tty {
                return false;
            }
            if Some(p.ppid) == agent {
                return true;
            }
            match row(p.ppid) {
                Some(up) if up.pid > 1 => p = up,
                _ => return under(p),
            }
        }
        false
    };
    table
        .iter()
        .filter(|p| p.uid == caller.uid && p.pgid != caller.pgid && !spared.contains(&p.pid))
        .filter(|p| under(p) && lanes(p))
        .collect()
}

/// [`stop_left`] in lane `id`'s `worktree` once it has ended; None when it
/// has none, a relative one or one that is gone. Nothing is stopped while
/// another open lane works in the same folder.
pub fn stop_in(
    ledger: &Ledger,
    id: i64,
    worktree: Option<&str>,
) -> Option<Result<Vec<Stopped>, String>> {
    let wt = worktree.filter(|wt| Path::new(wt).is_absolute() && Path::new(wt).is_dir())?;
    Some(match ledger.work_shares_worktree(id, wt) {
        Ok(false) => stop_left(Path::new(wt)).map_err(|e| e.to_string()),
        Ok(true) => Err(format!("another open lane works in {wt}; nothing stopped")),
        Err(e) => Err(e.to_string()),
    })
}

/// Stops what [`left_in`] picks for this process: SIGTERM, then SIGKILL to
/// any still running after 2 s.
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

/// A process at work in `worktree`, or in a pane whose shell is one of `shells`, whatever its
/// folder. `worktree` must be a real path, since process cwds are compared by prefix as given.
pub fn busy_in(worktree: &Path, shells: &[u32]) -> std::io::Result<Option<String>> {
    let mut table = processes()?;
    cwds(&mut table)?;
    let mut inside = table.iter().filter(|p| {
        p.cwd.as_deref().is_some_and(|c| c.starts_with(worktree))
            || line(&table, p).any(|up| shells.contains(&up.pid))
    });
    let busy = inside.find(|p| !is_idle(&table, p));
    Ok(busy.map(|p| p.command.clone()))
}

fn line<'a>(table: &'a [Proc], p: &'a Proc) -> impl Iterator<Item = &'a Proc> {
    let up = |p: &&Proc| table.iter().find(|up| up.pid == p.ppid);
    std::iter::successors(Some(p), up).take(table.len())
}

/// Only a process with a terminal can be idle: an agent's tool starts without one.
fn is_idle(table: &[Proc], p: &Proc) -> bool {
    let is = |w: &str, names: &[&str]| {
        let name = w.rsplit('/').next().unwrap_or(w);
        names.contains(&name.trim_start_matches('-'))
    };
    // It can be a script: `python3 -I /usr/local/bin/claude`.
    let agent = |p: &Proc| {
        let mut words = p.command.split(' ').take(3).enumerate();
        words.any(|(n, w)| {
            (n == 0 || w.starts_with('/')) && (is(w, AGENTS) || is(w, &["cursor-agent"]))
        })
    };
    let first = p.command.split(' ').next().unwrap_or_default();
    let shell = is(first, &["sh", "bash", "zsh", "fish"]);
    p.tty && (shell || line(table, p).any(agent))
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
    let out = list(Command::new("ps").args([
        "-A",
        "-ww",
        "-o",
        "pid=,ppid=,uid=,pgid=,tty=,etime=,command=",
    ]))?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let mut num = || f.next()?.parse().ok();
            let (pid, ppid, uid, pgid) = (num()?, num()?, num()?, num()?);
            let tty = !f.next()?.starts_with('?');
            let secs = etime(f.next()?);
            let command = f.collect::<Vec<_>>().join(" ");
            Some(Proc {
                pid,
                ppid,
                uid,
                pgid,
                tty,
                secs,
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
        let tty = matches!(pid, 10 | 11 | 30 | 31);
        let cwd = (!cwd.is_empty()).then(|| cwd.into());
        Proc {
            pid,
            ppid,
            uid,
            pgid,
            tty,
            secs: Some(u64::from(pid)),
            command: format!("cmd{pid}"),
            cwd,
        }
    }

    #[test]
    fn picks_what_the_lane_left_and_spares_the_owner_and_the_callers_line() {
        let table = [
            p(1, 0, 1, 0, "/"),
            p(5, 1, 5, 501, "/home"),      // herdr server
            p(10, 5, 10, 501, "/x/wt"),    // the lane's pane shell, tty
            p(11, 10, 11, 501, "/x/wt"),   // the lane's agent, tty
            p(12, 11, 12, 501, "/x/wt"),   // a tool shell
            p(13, 12, 13, 501, "/x/wt"),   // the caller
            p(14, 13, 13, 501, "/x/wt"),   // its child
            p(15, 12, 13, 501, "/x/wt"),   // its pipeline sibling
            p(20, 11, 20, 501, "/x/wt"),   // the agent's background task
            p(21, 20, 20, 501, "/x/wt/a"), // its dev server
            p(22, 1, 22, 501, "/x/wt"),    // orphan in the worktree
            p(23, 22, 22, 501, "/x/wt/b"), // its child
            p(30, 5, 30, 501, "/x/wt"),    // the owner's shell, tty
            p(31, 30, 31, 501, "/x/wt"),   // its editor, tty
            p(32, 31, 32, 501, "/x/wt"),   // the editor's language server
            p(40, 1, 40, 501, "/"),        // a GUI editor
            p(41, 40, 41, 501, "/x/wt"),   // its language server
            p(50, 11, 50, 501, "/x/wt2"),
            p(51, 11, 51, 502, "/x/wt"),
            p(52, 11, 52, 501, ""),
        ];
        let picked = |me| -> Vec<u32> {
            left_in(&table, me, Path::new("/x/wt"))
                .iter()
                .map(|p| p.pid)
                .collect()
        };
        assert_eq!(picked(13), [20, 21, 22, 23]);
        assert!(picked(99).is_empty());
    }

    fn shell(pid: u32, command: &str) -> Proc {
        Proc {
            command: format!(
                "/bin/bash -c source /h/.claude/shell-snapshots/s.sh 2>/dev/null || true && \
                 {{ 'eval' 'x' || :; }} && eval '{command}' < /dev/null && pwd -P >| /tmp/c"
            ),
            ..p(pid, 11, pid, 501, "/elsewhere")
        }
    }

    fn work(pid: u32, text: &str) -> Left {
        Left::Command {
            pid,
            text: text.into(),
            secs: pid.into(),
            wait: None,
        }
    }

    fn left(more: Vec<Proc>) -> Left {
        let mut table = vec![
            p(10, 5, 10, 501, "/x/wt"),
            p(11, 10, 10, 501, "/x/wt"),
            p(12, 11, 10, 501, "/x/wt"),
            p(31, 5, 31, 501, "/x/wt"),
            p(60, 1, 60, 501, "/x/wt2"),
        ];
        table.extend(more);
        left_by(&table, &[10, 11], Path::new("/x/wt"))
    }

    #[test]
    fn an_agent_with_only_its_servers_left_nothing() {
        assert_eq!(left(vec![]), Left::Nothing);
    }

    #[test]
    fn the_longest_command_is_named() {
        let quoted = r#"echo '"'"'a'"'"' && make"#;
        let found = left(vec![shell(40, "sleep 9"), shell(41, quoted)]);
        assert_eq!(found, work(41, "echo 'a' && make"));
    }

    #[test]
    fn a_command_with_a_heredoc_has_no_input_redirect() {
        let mut heredoc = shell(40, "cat <<X it X");
        heredoc.command = heredoc.command.replace(" < /dev/null", "");
        assert_eq!(left(vec![heredoc]), work(40, "cat <<X it X"));
    }

    fn runs(pid: u32, ppid: u32, command: &str) -> Proc {
        Proc {
            command: command.into(),
            ..p(pid, ppid, 40, 501, "/elsewhere")
        }
    }

    fn waits(more: Vec<Proc>) -> Option<String> {
        match left(more) {
            Left::Command { wait, .. } => wait,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_wait_is_told_by_the_process_that_runs() {
        let watch = "gh pr checks 762 --watch --fail-fast --interval 60";
        let behind = format!("timeout 90m {watch}");
        let found = waits(vec![
            shell(
                40,
                "sleep 45; timeout 90m gh pr checks 762 --watch | tail -40",
            ),
            runs(41, 40, &behind),
            runs(42, 41, watch),
            runs(43, 40, "tail -40"),
        ]);
        assert_eq!(found.as_deref(), Some(watch));

        let script = "/bin/bash /home/u/.local/bin/wait-for --timeout 8h -- bash -c true";
        let found = waits(vec![shell(40, "x"), runs(41, 40, script)]);
        assert_eq!(
            found.as_deref(),
            Some("wait-for --timeout 8h -- bash -c true")
        );
        let run = "/usr/bin/gh run watch 51927714114 --interval 60";
        let found = waits(vec![shell(40, "x"), runs(41, 40, run)]);
        assert_eq!(
            found.as_deref(),
            Some("gh run watch 51927714114 --interval 60")
        );
    }

    #[test]
    fn what_only_names_a_wait_is_work() {
        let named = || shell(40, "cargo test; gh pr checks 762 --watch");
        for running in [
            "cargo test",
            "gh pr checks 762",
            "gh pr view 762",
            "grep wait-for x",
            "bash -c wait-for x",
        ] {
            let found = waits(vec![named(), runs(41, 40, running)]);
            assert_eq!(found, None, "{running}");
        }
        let of_another = runs(41, 60, "gh pr checks 762 --watch");
        assert_eq!(waits(vec![named(), of_another]), None);
    }

    #[test]
    fn work_beside_a_longer_wait_is_the_one_named() {
        let wait = runs(43, 42, "wait-for --timeout 8h -- true");
        let found = left(vec![shell(40, "make"), shell(42, "wait-for x"), wait]);
        assert_eq!(found, work(40, "make"));
    }

    #[test]
    fn a_commands_secret_is_redacted_before_it_is_cut() {
        let token = format!("ghp_{}", "a1B2".repeat(9));
        let Left::Command { text, .. } =
            left(vec![shell(40, &format!("{} {token}", "x".repeat(65)))])
        else {
            panic!("no command");
        };
        assert!(text.chars().count() <= COMMAND_CHARS, "{text}");
        assert!(
            text.contains(" [redacted") && !text.contains("ghp_"),
            "{text}"
        );
    }

    #[test]
    fn what_cannot_be_told_is_not_nothing() {
        let mut no_time = shell(40, "make");
        no_time.secs = None;
        for (what, more) in [
            ("a child that is no command", p(40, 11, 40, 501, "/")),
            ("a command with no time", no_time),
            ("left by a shell that ended", p(40, 1, 39, 501, "/x/wt/a")),
        ] {
            assert_eq!(left(vec![more]), Left::Unknown, "{what}");
        }
        let table = [p(12, 1, 12, 501, "/")];
        assert_eq!(left_by(&table, &[11], Path::new("/x/wt")), Left::Unknown);
        assert_eq!(left_by(&table, &[], Path::new("/x/wt")), Left::Unknown);
    }

    #[test]
    fn etime_reads_each_of_its_forms() {
        let read = ["00:07", "31:02", "02:00:01", "1-01:00:00", "-"].map(etime);
        assert_eq!(read, [Some(7), Some(1862), Some(7201), Some(90000), None]);
    }

    #[test]
    fn an_idle_session_is_not_at_work_and_a_tool_or_a_typed_build_is() {
        let run = |pid, ppid, tty, command: &str| Proc {
            tty,
            command: command.into(),
            ..p(pid, ppid, pid, 501, "/x/wt")
        };
        let table = [
            run(1, 0, false, "/sbin/init"),
            run(2, 1, true, "-bash"),
            run(3, 2, true, "python3 -I /usr/local/bin/claude --settings x"),
            run(4, 3, true, "node mcp-server.js"),
            run(5, 3, false, "/bin/bash -c cargo build"),
            run(6, 5, false, "cargo build"),
            run(7, 2, true, "cargo test claude"),
            run(8, 2, true, "/usr/bin/cursor-agent"),
        ];
        let idle = table.iter().filter(|p| is_idle(&table, p));
        assert_eq!(idle.map(|p| p.pid).collect::<Vec<_>>(), [2, 3, 4, 8]);
    }
}
