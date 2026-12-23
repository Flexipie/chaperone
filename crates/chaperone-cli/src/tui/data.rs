//! What the screen shows, read as the commands read it, and the writes it
//! asks for.

use std::ffi::OsStr;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chaperone_core::child;
use chaperone_core::ledger::{Evidence, Ledger};
use chaperone_core::work::LaneStory;
use serde_json::Value;

use crate::cli::ActorArgs;
use crate::output::{CliError, ErrorBody, Outcome};
use crate::{checks, inbox, lanes};

/// How often the ledger is asked whether another process wrote to it.
const LOOK: Duration = Duration::from_millis(400);
/// How often it is read anyway: a lease runs out with no write.
const REREAD: Duration = Duration::from_secs(30);
const AGENTS: Duration = Duration::from_secs(3);
const HERDR_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Snapshot {
    /// `chaperone inbox --json`'s rows.
    pub inbox: Vec<Value>,
    /// `chaperone lanes`' rows, less the lanes done or not started.
    pub lanes: Vec<Value>,
    pub page: Option<(i64, Result<Box<LaneStory>, String>)>,
}

pub enum Want {
    /// The lane whose page is open.
    Page(Option<i64>),
    /// Herdr's agents, None while it does not answer.
    Agents(Option<Vec<Value>>),
}

/// Sends a snapshot at once, then on every change, until `send` says stop.
pub fn follow(
    ledger: &Ledger,
    db: &Path,
    wanted: &Receiver<Want>,
    send: impl Fn(Result<Snapshot, String>) -> bool,
) {
    let (mut page, mut agents) = (None, None);
    let (mut seen, mut read) = (None, Instant::now());
    loop {
        // Before the read: a write during it shows as a change after it.
        let version = ledger.data_version().ok();
        if version.is_none() || seen != version || read.elapsed() > REREAD {
            (seen, read) = (version, Instant::now());
            let snapshot = snapshot(ledger, db, page, agents.as_deref());
            if !send(snapshot.map_err(|e| ErrorBody::from_cli(&e).message)) {
                return;
            }
        }
        let mut next = wanted.recv_timeout(LOOK);
        while let Ok(want) = next {
            match want {
                Want::Page(id) => page = id,
                Want::Agents(found) => agents = found,
            }
            seen = None;
            next = wanted.try_recv().map_err(|_| RecvTimeoutError::Timeout);
        }
        if let Err(RecvTimeoutError::Disconnected) = next {
            return;
        }
    }
}

/// Sends Herdr's agents each time they change, until `send` says stop.
pub fn follow_agents(send: impl Fn(Option<Vec<Value>>) -> bool) {
    let mut last = None;
    loop {
        let agents = (lanes::herdr_agents().ok()).and_then(|(a, _)| a.as_array().cloned());
        if agents != last {
            last.clone_from(&agents);
            if !send(agents) {
                return;
            }
        }
        thread::sleep(AGENTS);
    }
}

pub fn snapshot(
    ledger: &Ledger,
    db: &Path,
    page: Option<i64>,
    agents: Option<&[Value]>,
) -> Result<Snapshot, CliError> {
    let now = ledger.now()?;
    let inbox = match inbox::inbox(ledger, true)? {
        Outcome::Page(page) => page.items,
        _ => Vec::new(),
    };
    let mut lanes = lanes::rows(
        ledger,
        &ledger.lanes(&now, false, None)?,
        agents,
        &Value::Null,
    )?;
    lanes.retain(|l| !matches!(l["lane"].as_str(), Some("done" | "queued")));
    lanes.sort_by_key(|l| str(l, "repo").to_lowercase());
    let page = page.map(|id| {
        let story = match ledger.lane_story(&id.to_string(), &now, &Evidence::beside(db)) {
            Ok(Ok(story)) => Ok(Box::new(story)),
            Ok(Err(refusal)) => Err(refusal.to_string()),
            Err(e) => Err(e.to_string()),
        };
        (id, story)
    });
    Ok(Snapshot { inbox, lanes, page })
}

/// Something the owner asked for, run off the screen's thread.
#[derive(Debug, PartialEq)]
pub enum Job {
    Answer {
        id: i64,
        text: String,
    },
    /// Merges the lane's PR at `head`, the commit the confirm showed.
    Merge {
        work: i64,
        head: String,
    },
    Jump {
        pane: Option<String>,
        workspace: String,
    },
}

impl Job {
    /// What it came to, as one line.
    pub fn run(self, db: &Path, read_only: bool) -> Result<String, String> {
        let said = |e: CliError| ErrorBody::from_cli(&e).message;
        let open = |command| match read_only {
            true => Err(said(CliError::ReadOnly(command))),
            false => Ledger::open(db).map_err(|e| said(e.into())),
        };
        let owner = ActorArgs::default();
        let one = |outcome| match outcome {
            Outcome::One(v) => v,
            _ => Value::Null,
        };
        match self {
            Job::Answer { id, text } => {
                let ledger = open("answer")?;
                let out = inbox::answer(&ledger, id, &text, None, &owner).map_err(said)?;
                Ok(match one(out)["tell_error"].as_str() {
                    None => "Answered, and the lane was told".into(),
                    Some(why) => format!("Answered, not yet read: {why}"),
                })
            }
            Job::Merge { work, head } => {
                let (ledger, actor) = (open("merge")?, owner.or_owner());
                let out = checks::merge(&ledger, db, work, Some(head), None, None, &actor);
                let out = one(out.map_err(said)?);
                Ok(match out["merge_sha"].as_str() {
                    Some(sha) => format!("Merged {} as {}", str(&out, "pr"), short(sha)),
                    None => format!("{} is in GitHub's merge queue", str(&out, "pr")),
                })
            }
            Job::Jump { pane, workspace } => {
                let args = match &pane {
                    Some(pane) => ["agent", "focus", pane],
                    None => ["workspace", "focus", &workspace],
                };
                child::cli("herdr", OsStr::new("herdr"), &args, HERDR_TIMEOUT, "")?;
                Ok("Herdr shows its terminal".into())
            }
        }
    }
}

pub fn str<'a>(row: &'a Value, field: &str) -> &'a str {
    row[field].as_str().unwrap_or_default()
}

pub fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// How long ago the ledger's timestamp `at` was: `now`, `12m`, `5h`, `3d`.
pub fn age(at: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |d| d.as_secs() as i64);
    let Some(at) = epoch(at) else {
        return "-".into();
    };
    match (now - at).max(0) {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 2 * 86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

/// The seconds since 1970 of `YYYY-MM-DDTHH:MM:SS...`, by Howard Hinnant's
/// days_from_civil (https://howardhinnant.github.io/date_algorithms.html).
fn epoch(at: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| at.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

/// `950`, `12k`, `1.4M`.
pub fn count(n: i64) -> String {
    match n {
        n if n < 1000 => n.to_string(),
        n if n < 1_000_000 => format!("{}k", n / 1000),
        n => format!("{:.1}M", n as f64 / 1e6),
    }
}
