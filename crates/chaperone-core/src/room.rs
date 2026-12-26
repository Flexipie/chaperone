//! What `claude /usage` prints, parsed into a login's limits. Nothing runs on a full login:
//! Claude Code would go on there on paid credits (#587).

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
const CREDITS: &str = "paid usage credits in use";

#[derive(Clone, Debug)]
pub struct Login {
    /// The config directory, or the program that signs in.
    pub id: String,
    pub name: Option<String>,
    pub home: PathBuf,
    pub left: f64,
    /// False: the last reading, however old, without the lock.
    pub read: bool,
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

#[derive(Clone, Debug)]
pub struct Full {
    /// [`Login::id`]: the name can change between two readings.
    pub id: String,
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
            ..=5.0 => 10,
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
        let mut why = Vec::new();
        if self.windows().iter().any(|w| w.name == CREDITS) {
            why.push(CREDITS.to_string());
        }
        if last.name != CREDITS {
            why.push(format!(
                "{} at {}% used",
                last.name,
                100.0 - last.left_percent
            ));
        }
        if let Some(at) = &last.resets_at {
            why.push(format!("resets at {at}"));
        }
        if let Some(error) = &self.error {
            why.push(format!("and cannot be read now: {error}"));
        }
        Some(Full {
            id: self.login.clone(),
            login: self.name.clone().unwrap_or_else(|| self.login.clone()),
            why: why.join(", "),
            resets_at: last.resets_at.clone(),
        })
    }

    /// Without a new read, a good reading says nothing past its reset.
    fn last_full(&self, left: f64, model: Option<&str>) -> Option<Full> {
        let (_, now) = now();
        let reset = |f: &Full| f.resets_at.as_ref().is_some_and(|at| *at <= now);
        let full = self.full(left, model);
        full.filter(|f| self.error.is_some() || !reset(f))
    }
}

impl Agent {
    /// Only one process reads at a time; the others use its reading.
    pub fn no_room(&self, left: f64, model: Option<&str>) -> Option<Full> {
        let login = self.login.as_ref()?;
        let dir = login.home.join(DIR);
        let path = kept_at(&login.home, &login.id);
        let left = left.max(login.left);
        if !login.read {
            return Kept::load(&path).last_full(left, model);
        }
        let lock = std::fs::create_dir_all(&dir)
            .and_then(|()| File::create(path.with_extension("lock")))
            .and_then(|lock| lock.lock().map(|()| lock));
        let mut kept = Kept::load(&path);
        let (at, text) = now();
        if kept.is_due(at) {
            kept.login = login.id.clone();
            kept.name = login.name.clone().or(kept.name);
            let read = usage(self.command(&std::env::temp_dir()), &text);
            kept.add(now().0, read);
            if let Err(e) = lock.and_then(|_held| save(&path, &kept)) {
                eprintln!("chaperone: {} not written: {e}", path.display());
            }
        }
        kept.full(left, model)
    }
}

fn kept_at(home: &Path, login: &str) -> PathBuf {
    let id = format!("{:x}", Sha256::digest(login));
    home.join(DIR).join(format!("{}.json", &id[..16]))
}

/// The last good reading kept of the login with this [`Login::id`], and when
/// it was read in Unix seconds.
pub fn last(home: &Path, login: &str) -> Option<(i64, Vec<Window>)> {
    let last = Kept::load(&kept_at(home, login)).readings.pop()?;
    Some((last.at, last.windows))
}

fn save(path: &Path, kept: &Kept) -> io::Result<()> {
    let tmp = path.with_extension(std::process::id().to_string());
    std::fs::write(&tmp, serde_json::to_vec(kept)?)?;
    std::fs::rename(tmp, path)
}

pub fn full(home: &Path, left: f64) -> Vec<Full> {
    let files = std::fs::read_dir(home.join(DIR)).into_iter().flatten();
    let paths = files.flatten().map(|f| f.path());
    let mut all: Vec<Full> = paths
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter_map(|p| Kept::load(&p).last_full(left, None))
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

/// Runs `claude /usage`, which costs no model call.
pub fn usage(mut claude: Command, now: &str) -> Result<Vec<Window>, String> {
    claude
        .args(["-p", "--no-session-persistence", "--setting-sources", ""])
        .args(["--strict-mcp-config", "/usage"])
        .env("TZ", "UTC");
    let text = child::output("claude /usage", &mut claude, READ_TIMEOUT, "")?;
    let mut windows = Vec::new();
    // What Claude Code 2.1.358 prints instead of "using your subscription to power".
    if text.contains("using your overages to power") {
        windows.push(Window {
            name: CREDITS.into(),
            left_percent: 0.0,
            resets_at: None,
            one_model: false,
        });
    }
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

/// `Dec 29, 9:50pm`-style text from `claude /usage` as RFC 3339: the first such
/// time not over a day before `now`, as the tool omits the year.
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
