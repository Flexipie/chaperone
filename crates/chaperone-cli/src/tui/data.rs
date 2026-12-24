//! What the screen shows, read as the commands read it, and the writes it
//! asks for.

use std::ffi::OsStr;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chaperone_core::child;
use chaperone_core::ledger::{Evidence, Ledger};
use chaperone_core::work::LaneStory;
use serde_json::Value;

use crate::cli::ActorArgs;
use crate::machines::{INBOX, LANES, Machines, QUEUE};
use crate::output::{CliError, ErrorBody, Outcome};
use crate::{checks, inbox, lanes, work};

const REREAD_MACHINES: Duration = Duration::from_secs(30);
const LOOK_FOR_WRITES: Duration = Duration::from_millis(400);
const REREAD_FOR_LEASES: Duration = Duration::from_secs(30);
const LOOK_FOR_AGENTS: Duration = Duration::from_secs(3);
const LOOK_FOR_SWEEPS: Duration = Duration::from_secs(30);
const CLI_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Snapshot {
    /// `chaperone inbox --json`'s rows.
    pub inbox: Vec<Value>,
    /// `chaperone lanes`' rows, less the lanes done or not started.
    pub lanes: Vec<Value>,
    /// `chaperone queue list`'s rows.
    pub queue: Vec<Value>,
    /// `source_freshness.machines` of each of the three, null with no other
    /// machine.
    pub read: [Value; 3],
    pub page: Option<(i64, Result<Box<LaneStory>, String>)>,
}

pub enum Want {
    Page(Option<i64>),
    Agents(Option<Vec<Value>>),
}

pub fn follow(
    ledger: &Ledger,
    machines: &Machines,
    db: &Path,
    wanted: &Receiver<Want>,
    send: impl Fn(Result<Snapshot, String>) -> bool,
) {
    let (mut page, mut agents) = (None, None);
    let (mut seen, mut read) = (None, Instant::now());
    let mut others = None;
    loop {
        let before_read = ledger.data_version().ok();
        let kept = machines.version();
        let wrote = before_read.is_none() || seen != before_read || others != kept;
        if wrote || read.elapsed() > REREAD_FOR_LEASES {
            (seen, others, read) = (before_read, kept, Instant::now());
            let snapshot = snapshot(ledger, machines, db, page, agents.as_deref());
            if !send(snapshot.map_err(|e| ErrorBody::from_cli(&e).message)) {
                return;
            }
        }
        let mut next = wanted.recv_timeout(LOOK_FOR_WRITES);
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
        thread::sleep(LOOK_FOR_AGENTS);
    }
}

/// Records the merges GitHub made while the UI is open, in a process of its
/// own that outlives it. What fails is tried again when the next is due.
pub fn keep_swept(db: &Path) {
    let (Ok(chaperone), Ok(db)) = (std::env::current_exe(), db.canonicalize()) else {
        return;
    };
    loop {
        if work::sweep_due(&db).unwrap_or(false) {
            let _ = Command::new(&chaperone)
                .arg("--db")
                .arg(&db)
                .args(["work", "sweep-merged"])
                .args(["--agent", "ui", "--session", "sweep"])
                .current_dir(std::env::temp_dir())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .status();
        }
        thread::sleep(LOOK_FOR_SWEEPS);
    }
}

pub fn snapshot(
    ledger: &Ledger,
    machines: &Machines,
    db: &Path,
    page: Option<i64>,
    agents: Option<&[Value]>,
) -> Result<Snapshot, CliError> {
    let now = ledger.now()?;
    let add = |rows: &mut Vec<Value>, view| {
        let read = machines.add(rows, machines.last(view, None));
        read.unwrap_or_default()
    };
    let mut inbox = inbox::rows(ledger)?;
    let inbox_read = add(&mut inbox, INBOX);
    inbox::sort(&mut inbox);
    let mut queue = crate::queue::rows(ledger)?;
    let queue_read = add(&mut queue, QUEUE);
    let mut lanes = lanes::rows(
        ledger,
        &ledger.lanes(&now, false, None)?,
        agents,
        &Value::Null,
    )?;
    let lanes_read = add(&mut lanes, LANES);
    lanes::sort(&mut lanes);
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
    Ok(Snapshot {
        inbox,
        lanes,
        queue,
        read: [inbox_read, lanes_read, queue_read],
        page,
    })
}

/// This machine's host name without its domain, `-` when it cannot be read.
pub fn machine() -> String {
    let name = child::cli("hostname", OsStr::new("hostname"), &["-s"], CLI_TIMEOUT, "");
    name.map_or("-".into(), |n| n.trim().to_string())
}

/// Keeps the other machines' readings new while the screen is open.
pub fn follow_machines(machines: &Machines) {
    loop {
        thread::scope(|s| {
            for (view, args) in [INBOX, LANES, QUEUE] {
                let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
                s.spawn(move || machines.reread(view, &args));
            }
        });
        thread::sleep(REREAD_MACHINES);
    }
}

#[derive(Debug, PartialEq)]
pub enum Job {
    Answer {
        machine: Option<String>,
        id: i64,
        text: String,
    },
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
    pub fn run(self, db: &Path, owner: &ActorArgs, read_only: bool) -> Result<String, String> {
        let said = |e: CliError| ErrorBody::from_cli(&e).message;
        let open = |command| match read_only {
            true => Err(said(CliError::ReadOnly(command))),
            false => Ledger::open(db).map_err(|e| said(e.into())),
        };
        let one = |outcome| match outcome {
            Outcome::One(v) => v,
            _ => Value::Null,
        };
        match self {
            Job::Answer { machine, id, text } => {
                let ledger = open("answer")?;
                let machines = Machines::load(db).map_err(said)?;
                let out = inbox::answer(&ledger, &machines, (machine, id), &text, None, owner)
                    .map_err(said)?;
                Ok(match one(out)["tell_error"].as_str() {
                    None => "Answered, and the lane was told".into(),
                    Some(why) => format!("Answered, not yet read: {why}"),
                })
            }
            Job::Merge { work, head } => {
                let (ledger, actor) = (open("merge")?, owner.or_owner());
                let out = checks::merge(&ledger, db, work, Some(head), None, None, &actor);
                let out = one(out.map_err(said)?);
                let mut said = match out["merge_sha"].as_str() {
                    Some(sha) => format!("Merged {} as {}", str(&out, "pr"), short(sha)),
                    None => format!("{} is in GitHub's merge queue", str(&out, "pr")),
                };
                if let Some(why) = out["tell_error"].as_str() {
                    said += &format!(", but the lane was not told: {why}");
                }
                if let Some(why) = out["stop_error"].as_str() {
                    said += &format!(", but its processes may still run: {why}");
                }
                Ok(said)
            }
            Job::Jump { pane, workspace } => {
                let args = match &pane {
                    Some(pane) => ["agent", "focus", pane],
                    None => ["workspace", "focus", &workspace],
                };
                child::cli("herdr", OsStr::new("herdr"), &args, CLI_TIMEOUT, "")?;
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
/// days_from_civil (<https://howardhinnant.github.io/date_algorithms.html>).
fn epoch(at: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| at.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

pub fn count(n: i64) -> String {
    match n {
        n if n < 1000 => n.to_string(),
        n if n < 1_000_000 => format!("{}k", n / 1000),
        n => format!("{:.1}M", n as f64 / 1e6),
    }
}
