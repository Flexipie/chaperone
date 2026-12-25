//! What a Claude login has used of its limits, as `claude /usage` prints it,
//! and the one rule that says whether a session may start on it.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::child;
use crate::runner::Agent;

/// What is left, in percent, below which no lane starts on a login.
pub const LANE_LEFT: f64 = 5.0;
const UNSURE_LEFT: f64 = 10.0;
const KEEP_SECS: i64 = 14 * 86400;
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const DIR: &str = "claude-usage";

/// The login an [`Agent`] runs on, and the machine's limit.
#[derive(Clone, Debug)]
pub struct Login {
    /// The config directory, or the program that signs in.
    pub id: String,
    pub name: Option<String>,
    /// Beside the ledger.
    pub home: PathBuf,
    /// The percent of a window left at which it counts as full.
    pub left: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Window {
    pub name: String,
    pub left_percent: f64,
    pub resets_at: Option<String>,
    pub one_model: bool,
}

impl Window {
    fn applies(&self, model: Option<&str>) -> bool {
        let named = self.name.split_once('(').map_or("", |(_, m)| m);
        let named = named.split([' ', ')']).next().unwrap_or_default();
        !self.one_model || model.is_none_or(|m| m.contains(&named.to_lowercase()))
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct Reading {
    since: i64,
    at: i64,
    windows: Vec<Window>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct Kept {
    login: String,
    name: Option<String>,
    tried_at: i64,
    error: Option<String>,
    readings: Vec<Reading>,
}

/// A login without room.
#[derive(Clone, Debug)]
pub struct Full {
    pub login: String,
    pub why: String,
    pub resets_at: Option<String>,
}

impl Kept {
    fn load(path: &Path) -> Kept {
        let read = std::fs::read(path).ok();
        read.and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn windows(&self) -> &[Window] {
        self.readings.last().map_or(&[], |r| &r.windows)
    }

    fn is_due(&self, now: i64) -> bool {
        let left = self.windows().iter().map(|w| w.left_percent);
        let every = match left.fold(100.0, f64::min) {
            _ if self.error.is_some() => 30,
            ..=10.0 => 30,
            ..=20.0 => 60,
            _ => 300,
        };
        !(0..every).contains(&(now - self.tried_at))
    }

    fn add(&mut self, now: i64, read: Result<Vec<Window>, String>) {
        self.tried_at = now;
        self.error = read.as_ref().err().cloned();
        if let Ok(windows) = read {
            match self.readings.last_mut() {
                Some(last) if last.windows == windows => last.at = now,
                _ => self.readings.push(Reading {
                    since: now,
                    at: now,
                    windows,
                }),
            }
        }
        let last = self.readings.len().saturating_sub(1);
        let mut i = 0;
        self.readings.retain(|r| {
            i += 1;
            i > last || r.at > now - KEEP_SECS
        });
    }

    fn full(&self, left: f64, model: Option<&str>) -> Option<Full> {
        let unsure = |w: &Window| self.error.is_some() && w.left_percent < UNSURE_LEFT;
        let spent = self.windows().iter().filter(|w| w.applies(model));
        let spent = spent.filter(|w| w.left_percent <= left || unsure(w));
        let last = spent.max_by(|a, b| a.resets_at.cmp(&b.resets_at))?;
        let mut why = format!("{} at {}% used", last.name, 100.0 - last.left_percent);
        if let Some(at) = &last.resets_at {
            why += &format!(", resets at {at}");
        }
        if let Some(error) = &self.error {
            why += &format!(", and cannot be read now: {error}");
        }
        Some(Full {
            login: self.name.clone().unwrap_or_else(|| self.login.clone()),
            why,
            resets_at: last.resets_at.clone(),
        })
    }
}

impl Agent {
    /// Why no session of `model` may start on this login now: a window that
    /// applies has at most `left` percent left, or at most the machine's
    /// limit. An unknown `model` (None) counts every window. Reads the usage
    /// when the last reading is old; at once, one process reads for all.
    pub fn no_room(&self, left: f64, model: Option<&str>) -> Option<Full> {
        let login = self.login.as_ref()?;
        let dir = login.home.join(DIR);
        let id = format!("{:x}", Sha256::digest(&login.id));
        let path = dir.join(format!("{}.json", &id[..16]));
        let lock = std::fs::create_dir_all(&dir)
            .and_then(|()| File::create(path.with_extension("lock")))
            .and_then(|lock| lock.lock().map(|()| lock));
        let mut kept = Kept::load(&path);
        let (now, text) = now();
        if kept.is_due(now) {
            kept.login = login.id.clone();
            kept.name = login.name.clone().or(kept.name);
            let read = usage(self.command(&std::env::temp_dir()), &text);
            kept.add(now, read);
            if let Err(e) = lock.and_then(|_held| save(&path, &kept)) {
                eprintln!("chaperone: {} not written: {e}", path.display());
            }
        }
        kept.full(left.max(login.left), model)
    }
}

fn save(path: &Path, kept: &Kept) -> io::Result<()> {
    let tmp = path.with_extension(std::process::id().to_string());
    std::fs::write(&tmp, serde_json::to_vec(kept)?)?;
    std::fs::rename(tmp, path)
}

/// Each login full at its last reading, whose window has not reset since.
/// Reads no usage.
pub fn full(home: &Path, left: f64) -> Vec<Full> {
    let files = std::fs::read_dir(home.join(DIR)).into_iter().flatten();
    let paths = files.flatten().map(|f| f.path());
    let (_, now) = now();
    let mut all: Vec<Full> = paths
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter_map(|p| {
            let kept = Kept::load(&p);
            let full = kept.full(left, None)?;
            let reset = full.resets_at.as_ref().is_some_and(|at| *at <= now);
            (kept.error.is_some() || !reset).then_some(full)
        })
        .collect();
    all.sort_by(|a, b| a.login.cmp(&b.login));
    all
}

fn now() -> (i64, String) {
    let sql = "SELECT unixepoch(), strftime('%Y-%m-%dT%H:%M:%SZ', 'now')";
    let read = Connection::open_in_memory()
        .and_then(|c| c.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?))));
    read.unwrap_or_default()
}

/// What `claude`, a command with no arguments yet, says of its login's
/// limits at `now` (RFC 3339 UTC). It costs no model call.
pub fn usage(mut claude: Command, now: &str) -> Result<Vec<Window>, String> {
    claude
        .args(["-p", "--no-session-persistence", "--setting-sources", ""])
        .args(["--strict-mcp-config", "/usage"])
        .env("TZ", "UTC");
    let text = child::output("claude /usage", &mut claude, READ_TIMEOUT, "")?;
    let mut windows = Vec::new();
    for line in text.lines().filter_map(|l| l.strip_prefix("Current ")) {
        let Some((name, rest)) = line.split_once(": ") else {
            continue;
        };
        let used = rest.split_once("% used").and_then(|(n, _)| n.parse().ok());
        let Some(used) = used else { continue };
        let used: f64 = used;
        let resets = rest.split_once("resets ").map_or("", |(_, r)| r);
        let resets = resets.split(" (").next().unwrap_or_default();
        let (name, one_model) = match name {
            "session" => ("5 h", false),
            "week (all models)" => ("week", false),
            other => (other, true),
        };
        windows.push(Window {
            name: name.into(),
            left_percent: ((100.0 - used) * 10.0).round() / 10.0,
            resets_at: reset(now, resets, "+0 days"),
            one_model,
        });
    }
    match windows.is_empty() {
        true => Err("claude /usage named no limit; is this account signed in?".into()),
        false => Ok(windows),
    }
}

/// `Dec 29, 9:50pm`, `Dec 30 at 4pm` or `Jan 11` as RFC 3339: the first
/// such time not over a day before `now`, since the tools leave out the year.
/// `zone` is the SQLite modifier that takes the text's zone to UTC.
pub fn reset(now: &str, text: &str, zone: &str) -> Option<String> {
    let text = text.replace(',', "").replace(" at ", " ");
    let mut words = text.split_whitespace();
    let month = "JanFebMarAprMayJunJulAugSepOctNovDec".find(words.next()?)? / 3 + 1;
    let day: u32 = words.next()?.parse().ok()?;
    let (hour, minute) = match words.next() {
        None => (0, 0),
        Some(time) => {
            let (clock, pm) = match time.strip_suffix("pm") {
                Some(clock) => (clock, 12),
                None => (time.strip_suffix("am")?, 0),
            };
            let (h, m) = clock.split_once(':').unwrap_or((clock, "0"));
            (h.parse::<u32>().ok()? % 12 + pm, m.parse::<u32>().ok()?)
        }
    };
    let rest = format!("-{month:02}-{day:02} {hour:02}:{minute:02}");
    let sql = "SELECT at FROM (
           SELECT strftime('%Y-%m-%dT%H:%M:%SZ', (strftime('%Y', ?1) + n) || ?2, ?3) AS at
           FROM (SELECT -1 AS n UNION ALL SELECT 0 UNION ALL SELECT 1))
         WHERE at > strftime('%Y-%m-%dT%H:%M:%SZ', ?1, '-1 day') ORDER BY at LIMIT 1";
    let sqlite = Connection::open_in_memory().ok()?;
    sqlite
        .query_row(sql, params![now, rest, zone], |r| r.get(0))
        .ok()
}
