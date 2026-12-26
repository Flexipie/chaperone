//! What GitHub says of the issues queued items wait for and no machine has a lane of (#613). Only
//! `queue run` asks; the answers stay beside the ledger for every other reader.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chaperone_core::child;
use chaperone_core::ledger::Ledger;
use chaperone_core::queue::Elsewhere;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cleanup::beside;
use crate::inbox::span;
use crate::machines::replace;
use crate::output::CliError;

const FILE: &str = ".github";
const TIMEOUT: Duration = Duration::from_secs(20);
const AT_ONCE: usize = 8;
/// An open issue is not asked about again sooner.
const ASK_EVERY: u64 = 15 * 60;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Issue {
    /// When GitHub last answered, in seconds since the epoch.
    at: Option<u64>,
    completed: bool,
    is: String,
    /// The first failed read since that answer, and why the last one failed.
    failed: Option<(u64, String)>,
}

type Issues = BTreeMap<String, Issue>;

impl Issue {
    fn due(&self, now: u64) -> bool {
        let fresh = |at: u64| at <= now && now - at < ASK_EVERY;
        !self.completed && !self.at.is_some_and(fresh)
    }

    fn holds(&self, now: u64) -> Option<String> {
        if self.completed {
            return None;
        }
        let failed = self.failed.as_ref().map(|(since, why)| {
            let ago = span(now.saturating_sub(*since));
            format!("GitHub not read for {ago}: {why}")
        });
        let is = self.at.map(|_| self.is.clone());
        let said: Vec<String> = is.into_iter().chain(failed).collect();
        Some(said.join("; "))
    }
}

/// A file that is not there or cannot be read is no answer: its keys hold and are asked again.
fn stored(db: &Path) -> Issues {
    let text = std::fs::read(beside(db, FILE)).unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

pub fn kept(db: &Path) -> BTreeMap<String, Option<String>> {
    let now = now();
    let issues = stored(db).into_iter();
    issues.map(|(key, i)| (key, i.holds(now))).collect()
}

/// Asks about each key that is due and forgets those nobody waits for. Returns why the answers
/// were not kept.
pub fn ask(ledger: &Ledger, db: &Path, held: &Elsewhere) -> Result<Option<String>, CliError> {
    let items = ledger.queue()?.items;
    let keys = items.iter().flat_map(|i| i.firm_waits());
    let mut keys: Vec<String> = (keys.filter(|k| k.contains('#')))
        .map(|k| k.to_lowercase())
        .collect();
    keys.sort();
    keys.dedup();
    let (mut old, now) = (stored(db), now());
    if keys.is_empty() && old.is_empty() {
        return Ok(None);
    }
    let unseen = ledger.queue_unseen(keys, held)?.into_iter();
    let mut issues: Issues = unseen
        .map(|key| {
            let issue = old.remove(&key).unwrap_or_default();
            (key, issue)
        })
        .collect();
    let mut due: Vec<_> = issues.iter_mut().filter(|(_, i)| i.due(now)).collect();
    for some in due.chunks_mut(AT_ONCE) {
        thread::scope(|s| {
            for (key, issue) in some {
                s.spawn(move || match read(key) {
                    Ok((completed, is)) => {
                        **issue = Issue {
                            at: Some(now),
                            completed,
                            is,
                            failed: None,
                        }
                    }
                    Err(why) => {
                        let since = issue.failed.as_ref().map_or(now, |(since, _)| *since);
                        issue.failed = Some((since, why));
                    }
                });
            }
        });
    }
    let path = beside(db, FILE);
    let kept = replace(&path, &json!(issues));
    Ok(kept
        .err()
        .map(|e| format!("what GitHub said was not kept: {}: {e}", path.display())))
}

/// Whether the work is done, and what GitHub says it is.
fn read(key: &str) -> Result<(bool, String), String> {
    let path = format!("repos/{}", key.replacen('#', "/issues/", 1));
    let out = child::cli("gh", OsStr::new("gh"), &["api", &path], TIMEOUT, "");
    let out = out.map_err(|e| e.split_whitespace().collect::<Vec<_>>().join(" "))?;
    let v: Value = serde_json::from_str(&out).map_err(|e| format!("gh api {path}: {e}"))?;
    let merged = v["pull_request"]["merged_at"].is_string();
    let is = match (v["state"].as_str(), v["state_reason"].as_str()) {
        (Some("open"), _) => "open on GitHub".into(),
        (Some("closed"), _) if merged => "merged on GitHub".into(),
        (Some("closed"), _) if v["pull_request"].is_object() => {
            "a pull request closed on GitHub without a merge".into()
        }
        (Some("closed"), Some(reason)) => {
            format!("closed on GitHub as {}", reason.replace('_', " "))
        }
        (Some("closed"), None) => "closed on GitHub with no reason given".into(),
        _ => return Err(format!("gh api {path}: it names no state")),
    };
    let completed = v["state"] == "closed" && v["state_reason"] == "completed";
    Ok((merged || completed, is))
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs()
}
