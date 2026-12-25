use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chaperone_core::child;
use chaperone_core::ledger::LedgerError;
use serde_json::{Value, json};

use crate::checks::refuse;
use crate::cleanup::beside;
use crate::cli::TimerCmd;
use crate::machines::replace;
use crate::output::{CliError, ErrorBody, Outcome};

const MAC: bool = cfg!(target_os = "macos");
const MARK: &str = "Written by `chaperone timer install`";
const UNIT: &str = "chaperone-queue.timer";
const LABEL: &str = "com.chaperone.queue";
const TIMEOUT: Duration = Duration::from_secs(20);
const FILES: &[(&str, &str)] = if MAC {
    &[(
        "com.chaperone.queue.plist",
        include_str!("../../../timers/com.chaperone.queue.plist"),
    )]
} else {
    &[
        (
            "chaperone-queue.service",
            include_str!("../../../timers/chaperone-queue.service"),
        ),
        (UNIT, include_str!("../../../timers/chaperone-queue.timer")),
    ]
};
const STOP: &str = if MAC {
    "launchctl bootout gui/$(id -u)/com.chaperone.queue"
} else {
    "systemctl --user disable --now chaperone-queue.timer"
};

pub fn run(cmd: TimerCmd, db: &Path) -> Result<Outcome, CliError> {
    let dir = match MAC {
        true => dirs::home_dir().map(|h| h.join("Library/LaunchAgents")),
        false => dirs::config_dir().map(|c| c.join("systemd/user")),
    };
    let dir = dir.ok_or_else(|| CliError::Internal("no home directory".into()))?;
    match cmd {
        TimerCmd::Install => install(&dir),
        TimerCmd::Check => check(&dir, db),
        TimerCmd::Remove => remove(&dir),
    }
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> CliError {
    move |e| CliError::Internal(format!("{}: {e}", path.display()))
}

fn read(path: &Path) -> Result<Option<String>, CliError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(path)(e)),
    }
}

/// One without the mark refuses them all.
fn ours(dir: &Path) -> Result<Vec<(PathBuf, String)>, CliError> {
    let mut found = Vec::new();
    for (name, _) in FILES {
        let path = dir.join(name);
        match read(&path)? {
            Some(text) if text.contains(MARK) => found.push((path, text)),
            Some(_) => {
                return Err(refuse(format!(
                    "{} was not written by `chaperone timer install`, so nothing was changed. To \
                     replace it: `{STOP}`, delete the file, then `chaperone timer install`",
                    path.display()
                )));
            }
            None => {}
        }
    }
    Ok(found)
}

fn call(name: &str, args: &[&str]) -> Result<String, String> {
    child::cli(name, OsStr::new(name), args, TIMEOUT, "")
}

fn systemctl(args: &[&str]) -> Result<String, String> {
    call("systemctl", &[&["--user"], args].concat())
}

/// launchd's domain for this user's session.
fn domain() -> Result<String, String> {
    Ok(format!("gui/{}", call("id", &["-u"])?.trim()))
}

fn bootout() -> Result<String, String> {
    call("launchctl", &["bootout", &format!("{}/{LABEL}", domain()?)])
}

/// Whoever installed it counts.
fn active() -> Result<bool, String> {
    if !MAC {
        let state = systemctl(&["show", UNIT, "--property=ActiveState", "--value"])?;
        return Ok(state.trim() == "active");
    }
    match call("launchctl", &["print", &format!("{}/{LABEL}", domain()?)]) {
        Ok(_) => Ok(true),
        Err(why) if why.contains("Could not find service") => Ok(false),
        Err(why) => Err(why),
    }
}

fn install(dir: &Path) -> Result<Outcome, CliError> {
    let there = ours(dir)?;
    let runs = active().map_err(CliError::Internal)?;
    if runs && there.is_empty() {
        return Err(refuse(format!(
            "a timer of this name runs that `chaperone timer install` did not install, so nothing \
             was changed. To replace it: `{STOP}`, then `chaperone timer install`"
        )));
    }
    let same = there.iter().map(|(_, text)| text.as_str());
    let same = same.eq(FILES.iter().map(|(_, text)| *text));
    if MAC && runs && !same {
        bootout().map_err(CliError::Internal)?;
    }
    std::fs::create_dir_all(dir).map_err(io(dir))?;
    for (name, text) in FILES {
        let path = dir.join(name);
        std::fs::write(&path, text).map_err(io(&path))?;
    }
    let start = || {
        if !MAC {
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", UNIT])?;
            systemctl(&["restart", UNIT])?;
        } else if !(runs && same) {
            let file = dir.join(FILES[0].0);
            call(
                "launchctl",
                &["bootstrap", &domain()?, &file.to_string_lossy()],
            )?;
        }
        Ok(())
    };
    start().map_err(CliError::Internal)?;
    let note = "it stops when you log out, unless `loginctl enable-linger` was run";
    Ok(Outcome::One(json!({
        "files": FILES.iter().map(|(name, _)| dir.join(name)).collect::<Vec<_>>(),
        "note": (!MAC).then_some(note),
    })))
}

fn remove(dir: &Path) -> Result<Outcome, CliError> {
    let there = ours(dir)?;
    let stop = || {
        if MAC {
            if !there.is_empty() && active()? {
                bootout()?;
            }
        } else if there.iter().any(|(path, _)| path.ends_with(UNIT)) {
            systemctl(&["disable", "--now", UNIT])?;
        }
        Ok(())
    };
    stop().map_err(CliError::Internal)?;
    for (path, _) in &there {
        std::fs::remove_file(path).map_err(io(path))?;
    }
    if !MAC && !there.is_empty() {
        systemctl(&["daemon-reload"]).map_err(CliError::Internal)?;
    }
    let removed: Vec<_> = there.iter().map(|(path, _)| path).collect();
    Ok(Outcome::One(json!({ "removed": removed })))
}

fn check(dir: &Path, db: &Path) -> Result<Outcome, CliError> {
    let mut files = Vec::new();
    for (name, _) in FILES {
        let path = dir.join(name);
        if let Some(text) = read(&path)? {
            files.push(json!({ "path": path, "ours": text.contains(MARK) }));
        }
    }
    let active = active();
    Ok(Outcome::One(json!({
        "active": active.as_ref().ok(), "todo": todo(&active), "files": files,
        "last_run": last_run(db),
    })))
}

pub fn last_run(db: &Path) -> Value {
    let path = beside(db, ".run");
    let unread = |why: String| json!({ "error": why });
    match read(&path) {
        Ok(None) => Value::Null,
        Ok(Some(text)) => serde_json::from_str(&text)
            .unwrap_or_else(|e| unread(format!("{}: {e}", path.display()))),
        Err(e) => unread(ErrorBody::from_cli(&e).message),
    }
}

pub fn missing() -> Option<String> {
    todo(&active())
}

fn todo(active: &Result<bool, String>) -> Option<String> {
    match active {
        Ok(true) => None,
        Ok(false) => Some(
            "no timer runs on this machine, so what no lane reports is not noticed: `chaperone \
             timer install`"
                .into(),
        ),
        Err(why) => Some(format!(
            "whether a timer runs on this machine is not known ({why}): `chaperone timer check`"
        )),
    }
}

fn now() -> Result<String, LedgerError> {
    let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
    let clock = rusqlite::Connection::open_in_memory()?;
    Ok(clock.query_row(sql, [], |r| r.get(0))?)
}

/// It is written before too, so a killed run shows as one that never ended. A
/// record that cannot be written never stops the run.
pub fn recorded(
    db: &Path,
    run: impl FnOnce() -> Result<Outcome, CliError>,
) -> Result<Outcome, CliError> {
    let path = beside(db, ".run");
    let started = now()?;
    let write = |ended: Option<String>, did: &Value, error: Option<ErrorBody>| {
        let code = error.as_ref().map(|e| e.code);
        let error = error.map(|e| e.message);
        let record = json!({
            "started_at": started, "ended_at": ended, "did": did, "error": error, "code": code,
        });
        replace(&path, &record).map_err(io(&path))
    };
    let _ = write(None, &Value::Null, None);
    let mut done = run();
    let (did, error) = match &done {
        Ok(Outcome::One(did)) => (did, None),
        Ok(_) => (&Value::Null, None),
        Err(e) => (&Value::Null, Some(ErrorBody::from_cli(e))),
    };
    let kept = write(now().ok(), did, error);
    if let (Err(e), Ok(Outcome::One(did))) = (kept, &mut done) {
        did["record_error"] = json!(ErrorBody::from_cli(&e).message);
    }
    done
}
