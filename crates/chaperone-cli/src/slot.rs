//! `slot run` and `slot list`, on the machine's slot directory
//! (`chaperone_core::slot`), and the slot `check run tests` takes.

use std::convert::Infallible;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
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
/// for is one line on stderr.
pub fn take(entry: &Entry) -> Result<Held, CliError> {
    let tell = |queue: &Queue, long: bool| eprintln!("{}", waiting(entry, queue, long));
    Ok(slot::take(&dir()?, entry, tell)??)
}

fn waiting(entry: &Entry, queue: &Queue, long: bool) -> String {
    let who = |e: &Entry| format!("{} `{}`", e.lane, e.command);
    let held: Vec<_> = queue.held.iter().map(|(_, e)| who(e)).collect();
    let mut line = format!(
        "chaperone: {} waits for a heavy slot{}, held by {}",
        entry.lane,
        if long { " for 10 minutes or more" } else { "" },
        if held.is_empty() {
            "none".into()
        } else {
            held.join(", ")
        }
    );
    if !queue.waiting.is_empty() {
        let ahead: Vec<_> = queue.waiting.iter().map(who).collect();
        line += &format!("; behind {}", ahead.join(", "));
    }
    line
}

/// `slot run`: the command in a slot, then this process exits with its
/// code; inside a slot already, the command at once.
pub fn run(command: &[String]) -> Result<Infallible, CliError> {
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..]);
    let held = match inherited() {
        Some(_) => None,
        None => {
            let lane = std::env::var("DAISY_AGENT").unwrap_or_else(|_| "-".into());
            let held = take(&Entry::new(lane, command.join(" ")))?;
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
