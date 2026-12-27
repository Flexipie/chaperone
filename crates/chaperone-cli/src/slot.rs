//! `slot run` and `slot list`, on the machine's slot directory
//! (`chaperone_core::slot`), and the slot `check run tests` takes.

use std::convert::Infallible;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use chaperone_core::ledger::{Ledger, Refusal};
use chaperone_core::slot::{self, Entry, Held, LONG_WAIT, Queue, Rule};
use chaperone_core::work::WorkItem;
use serde_json::{Value, json};

use crate::cli::ActorArgs;
use crate::hook;
use crate::output::{CliError, Outcome};

/// $CHAPERONE_SLOT_DIR, else chaperone/slots in the user data dir.
fn dir() -> Result<PathBuf, CliError> {
    match std::env::var_os("CHAPERONE_SLOT_DIR") {
        Some(dir) if !dir.is_empty() => Ok(dir.into()),
        _ => dirs::data_dir()
            .map(|d| d.join("chaperone").join("slots"))
            .ok_or_else(|| {
                CliError::Internal("no user data directory; set CHAPERONE_SLOT_DIR".into())
            }),
    }
}

/// The machine's slot limit.
pub fn limit() -> Result<std::num::NonZeroU32, CliError> {
    Ok(slot::limit(&dir()?)??)
}

/// The slot this process runs inside, from $CHAPERONE_SLOT.
pub fn inherited() -> Option<String> {
    std::env::var("CHAPERONE_SLOT")
        .ok()
        .filter(|n| !n.is_empty())
}

/// A slot for `entry`, once its turn comes; each change in whom it waits
/// for is one line on stderr, if stderr is still open.
pub fn take(entry: &Entry) -> Result<Held, CliError> {
    let tell = |queue: &Queue, long: bool| {
        let _ = writeln!(std::io::stderr(), "{}", queue.waiting_line(entry, long));
    };
    Ok(slot::take(&dir()?, entry, tell)??)
}

/// An agent's shell often lacks `~/.cargo/bin`.
fn search_path() -> OsString {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let cargo = dirs::home_dir().map(|h| h.join(".cargo/bin"));
    std::env::join_paths(std::env::split_paths(&path).chain(cargo)).unwrap_or(path)
}

fn on(path: &OsString, program: &str) -> bool {
    std::env::split_paths(path).any(|dir| {
        let file = dir.join(program).metadata();
        file.is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

const REPO: &str = "CHAPERONE_SLOT_REPO";

/// For a smoke, which runs without its session's variables.
pub fn repo_env(lane: &WorkItem) -> Option<(OsString, OsString)> {
    Some((REPO.into(), lane.repo_slug.as_ref()?.into()))
}

fn own_lane(db: &Path) -> Option<WorkItem> {
    let spawned = hook::spawned()?;
    let ledger = Ledger::open_read_only(db).ok()?;
    hook::lane_now(&ledger, &ActorArgs::default().resolve(), spawned)
}

fn record(db: &Path, lane: &WorkItem, wait_ms: u64, run_ms: u64) {
    if std::env::var_os("DAISY_CLI_READONLY").is_some_and(|v| v == "1") {
        return;
    }
    if let Ok(ledger) = Ledger::open(db) {
        let actor = ActorArgs::default().resolve();
        let _ = ledger.slot_ran(&actor, lane.id, wait_ms, run_ms);
    }
}

pub fn run(db: &Path, command: &[String], repo: Option<String>) -> Result<Infallible, CliError> {
    let path = search_path();
    if !command[0].contains('/') && !on(&path, &command[0]) {
        return Err(Refusal::InvalidInput(format!(
            "{}: no such program on the PATH or in ~/.cargo/bin; install it, or name it by its full path",
            command[0]
        ))
        .into());
    }
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..]).env("PATH", path);
    let held = match inherited() {
        Some(_) => None,
        None => {
            let lane = own_lane(db);
            let name = std::env::var("DAISY_AGENT").unwrap_or_else(|_| "-".into());
            let of_lane = || lane.as_ref()?.repo_slug.clone();
            let of_smoke = || std::env::var(REPO).ok();
            let queued = Instant::now();
            let held = take(&Entry {
                repo: repo.or_else(of_lane).or_else(of_smoke),
                rule: Some(Rule::Shares),
                ..Entry::new(name, command.join(" "))
            })?;
            cmd.env("CHAPERONE_SLOT", held.n.to_string());
            Some((held, lane, queued.elapsed()))
        }
    };
    let started = Instant::now();
    let status = cmd
        .status()
        .map_err(|e| CliError::from(Refusal::InvalidInput(format!("{}: {e}", command[0]))))?;
    let ran = started.elapsed();
    if let Some((held, lane, waited)) = held {
        drop(held);
        if let Some(lane) = lane {
            record(db, &lane, waited.as_millis() as u64, ran.as_millis() as u64);
        }
    }
    std::process::exit(
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
    )
}

/// Whether the machine has a free slot now.
pub fn free() -> Result<bool, CliError> {
    let queue = slot::list(&dir()?)?;
    Ok(queue.waiting.is_empty() && queue.held.len() < limit()?.get() as usize)
}

pub fn waiting() -> Result<Vec<String>, CliError> {
    let queue = slot::list(&dir()?)?;
    Ok(queue.waiting.into_iter().map(|e| e.lane).collect())
}

/// `slot list`: {limit, held, waiting}, each row its entry and `secs`.
pub fn list() -> Result<Outcome, CliError> {
    let limit = limit()?;
    let queue = slot::list(&dir()?)?;
    let now = slot::now_ms();
    let row = |e: &Entry| -> (Value, u64) {
        let secs = now.saturating_sub(e.since_ms) / 1000;
        let mut row = json!(e);
        row["secs"] = json!(secs);
        (row, secs)
    };
    let held: Vec<_> = queue
        .held
        .iter()
        .map(|(n, e)| {
            let (mut row, _) = row(e);
            row["slot"] = json!(n);
            row
        })
        .collect();
    let waiting: Vec<_> = queue
        .waiting
        .iter()
        .map(|e| {
            let (mut row, secs) = row(e);
            row["long_wait"] = json!(secs >= LONG_WAIT.as_secs());
            row
        })
        .collect();
    Ok(Outcome::One(
        json!({"limit": limit, "held": held, "waiting": waiting}),
    ))
}
