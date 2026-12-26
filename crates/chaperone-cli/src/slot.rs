//! `slot run` and `slot list`, on the machine's slot directory
//! (`chaperone_core::slot`), and the slot `check run tests` takes.

use std::convert::Infallible;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use chaperone_core::ledger::Refusal;
use chaperone_core::slot::{self, Entry, Held, LONG_WAIT, Queue};
use serde_json::{Value, json};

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

/// The PATH with `~/.cargo/bin` at its end, which an agent's shell often lacks.
fn search_path() -> OsString {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let cargo = dirs::home_dir().map(|h| h.join(".cargo/bin"));
    std::env::join_paths(std::env::split_paths(&path).chain(cargo)).unwrap_or(path)
}

fn starts(program: &str, path: &OsString) -> bool {
    let runs = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    match program.contains('/') {
        true => runs(Path::new(program)),
        false => std::env::split_paths(path).any(|dir| runs(&dir.join(program))),
    }
}

/// `slot run`: the command in a slot, one at a time on `repo`, then this
/// process exits with its code; inside a slot already, the command at once.
/// A program that is not there is refused before it waits for a slot.
pub fn run(command: &[String], repo: Option<String>) -> Result<Infallible, CliError> {
    let path = search_path();
    if !starts(&command[0], &path) {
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
            let lane = std::env::var("DAISY_AGENT").unwrap_or_else(|_| "-".into());
            let held = take(&Entry {
                repo,
                ..Entry::new(lane, command.join(" "))
            })?;
            cmd.env("CHAPERONE_SLOT", held.n.to_string());
            Some(held)
        }
    };
    let status = cmd
        .status()
        .map_err(|e| CliError::from(Refusal::InvalidInput(format!("{}: {e}", command[0]))))?;
    drop(held);
    std::process::exit(
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
    )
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
