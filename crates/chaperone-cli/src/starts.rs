//! `spawn` returns once the lane is claimed and prompts the agent later; the lane's prompt hook
//! then beats its lease, which is the proof that the agent started (#525).

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};

use chaperone_core::checks::NOTE_CHARS;
use chaperone_core::child;
use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::merge::{agents, prompt_agent};
use chaperone_core::queue::{DIALOG, TRIES, Unprompted};
use serde_json::{Value, json};

use crate::output::CliError;

/// `CHAPERONE_START_WAIT` overrides it, for tests.
const QUIET_SECS: u64 = 120;
const HERDR_TIMEOUT: Duration = Duration::from_secs(30);

pub fn quiet_secs() -> u64 {
    let secs = std::env::var("CHAPERONE_START_WAIT").ok();
    secs.and_then(|s| s.parse().ok()).unwrap_or(QUIET_SECS)
}

fn status<'a>(agents: &'a Value, lane: &Unprompted) -> Option<&'a str> {
    let agent = agents.as_array()?.iter().find(|a| a["name"] == lane.agent);
    agent.map(|a| a["agent_status"].as_str().unwrap_or("unknown"))
}

fn prompt(lane: &Unprompted) -> Result<(), String> {
    prompt_agent(OsStr::new("herdr"), &lane.agent, &lane.prompt())
}

/// The lanes `watch` looks at once more, and whether herdr refused the prompt of each.
pub fn retry(ledger: &Ledger) -> Result<HashMap<i64, bool>, CliError> {
    let mut tried = HashMap::new();
    let lanes = ledger.queue_unprompted()?;
    let again: Vec<_> = lanes.iter().filter(|l| l.failed > 0 || l.asks).collect();
    if again.is_empty() {
        return Ok(tried);
    }
    let Ok(agents) = agents(OsStr::new("herdr")) else {
        return Ok(tried);
    };
    for lane in again.into_iter().filter(|l| l.failed < TRIES) {
        let refused = match status(&agents, lane) {
            Some("working") => continue,
            Some("blocked") if lane.asks => continue,
            Some("idle" | "done") if setting_up(lane) => continue,
            Some("idle" | "done") => prompt(lane).is_err(),
            _ => false,
        };
        tried.insert(lane.work_id, refused);
    }
    Ok(tried)
}

pub fn watch(
    ledger: &Ledger,
    actor: &Actor,
    mut tried: HashMap<i64, bool>,
) -> Result<Vec<Value>, CliError> {
    let secs = quiet_secs();
    let (mut quiet, mut left, mut failed) = (HashMap::new(), HashSet::new(), Vec::new());
    loop {
        let mut lanes = ledger.queue_unprompted()?;
        lanes.retain(|l| {
            let due =
                l.failed == 0 && !l.asks || l.failed < TRIES && tried.contains_key(&l.work_id);
            due && !left.contains(&l.work_id)
        });
        if lanes.is_empty() {
            return Ok(failed);
        }
        let Ok(agents) = agents(OsStr::new("herdr")) else {
            return Ok(failed);
        };
        for lane in &lanes {
            let status = status(&agents, lane);
            let what = match status {
                Some("blocked") => Some(DIALOG.to_string()),
                Some("working") => None,
                _ if setting_up(lane) => None,
                _ => {
                    let since = *quiet.entry(lane.work_id).or_insert_with(Instant::now);
                    if since.elapsed() < Duration::from_secs(secs) {
                        continue;
                    }
                    // Asked again only now, so that a short outage of herdr is no failed try.
                    let again = status.is_some() && tried.get(&lane.work_id) == Some(&true);
                    let refused = again.then(|| prompt(lane));
                    if let Some(Ok(())) = refused {
                        tried.insert(lane.work_id, false);
                        quiet.remove(&lane.work_id);
                        continue;
                    }
                    Some(match (refused, status) {
                        (Some(Err(why)), _) => format!("herdr refused its prompt twice: {why}"),
                        (_, Some(_)) => {
                            format!("its agent took no prompt and did nothing for {secs}s")
                        }
                        (_, None) => format!("no agent {} ran for {secs}s", lane.agent),
                    })
                }
            };
            left.insert(lane.work_id);
            let Some(what) = what else { continue };
            let screen =
                screen(&lane.agent).map_or(String::new(), |s| format!("; on its screen: {s}"));
            match ledger.queue_unstarted(actor, lane, &format!("{what}{screen}"))? {
                Ok(row) => failed.push(json!(row)["payload"].take()),
                Err(_) => continue,
            }
        }
        std::thread::sleep(Duration::from_secs(secs.clamp(1, 20)) / 10);
    }
}

fn herdr(args: &[&str]) -> Result<String, String> {
    child::cli("herdr", OsStr::new("herdr"), args, HERDR_TIMEOUT, "")
}

fn screen(agent: &str) -> Option<String> {
    let text = herdr(&["agent", "read", agent, "--source", "visible"]).ok()?;
    let lines = text.lines().map(str::trim);
    let lines: Vec<_> = lines
        .filter(|l| l.contains(char::is_alphanumeric))
        .collect();
    let text: String = lines.join(" / ").chars().take(NOTE_CHARS).collect();
    Some(text).filter(|t| !t.is_empty())
}

/// `worktree-setup:` is the line the owner's `spawn` waits for before it prompts the agent.
fn setting_up(lane: &Unprompted) -> bool {
    let wt = Path::new(&lane.worktree);
    let files = [".herdr/setup-worktree.json", ".superset/config.json"].map(|f| wt.join(f));
    let Some(text) = files.iter().find_map(|f| std::fs::read(f).ok()) else {
        return false;
    };
    let config: Value = serde_json::from_slice(&text).unwrap_or_default();
    let commands = config.as_array().or(config["setup"].as_array());
    if commands.is_none_or(Vec::is_empty) {
        return false;
    }
    let ended = |pane: &Value| {
        let id = pane["pane_id"].as_str().unwrap_or_default();
        let text = herdr(&["pane", "read", id, "--source", "recent", "--lines", "200"]);
        let text = text.unwrap_or_default();
        text.contains("worktree-setup: done") || text.contains("worktree-setup: failed")
    };
    let Ok(panes) = crate::orchestrate::rows("pane") else {
        return true;
    };
    let mut own = panes
        .iter()
        .filter(|p| p["workspace_id"] == lane.session.as_str())
        .peekable();
    own.peek().is_some() && !own.any(ended)
}
