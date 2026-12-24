//! Whether the agent of each lane `queue run` started took its first prompt
//! (#525). `spawn` returns once the lane is claimed and prompts the agent
//! later; the lane's prompt hook then beats its lease, which is the proof.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};

use chaperone_core::checks::NOTE_CHARS;
use chaperone_core::child;
use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::merge::{agents, prompt_agent};
use chaperone_core::queue::{TRIES, Unprompted};
use serde_json::{Value, json};

use crate::output::CliError;

/// How long an agent may do nothing; `CHAPERONE_START_WAIT` overrides it, for tests.
const QUIET_SECS: u64 = 120;
const HERDR_TIMEOUT: Duration = Duration::from_secs(30);

fn status<'a>(agents: &'a Value, lane: &Unprompted) -> Option<&'a str> {
    let agent = agents.as_array()?.iter().find(|a| a["name"] == lane.agent);
    agent.map(|a| a["agent_status"].as_str().unwrap_or("unknown"))
}

/// Prompts once more each agent that failed to start and now waits for a prompt.
pub fn retry(ledger: &Ledger) -> Result<(), CliError> {
    let lanes = ledger.queue_unprompted()?;
    let again: Vec<_> = lanes.iter().filter(|l| l.failed > 0).collect();
    if again.is_empty() {
        return Ok(());
    }
    let Ok(agents) = agents(OsStr::new("herdr")) else {
        return Ok(());
    };
    for lane in again.into_iter().filter(|l| l.failed < TRIES) {
        if matches!(status(&agents, lane), Some("idle" | "done")) {
            // Whether it took the prompt is what `watch` looks for.
            let _ = prompt_agent(OsStr::new("herdr"), &lane.agent, &lane.prompt());
        }
    }
    Ok(())
}

/// Waits until each start took its first prompt or is recorded as failed: at once when the agent
/// shows a prompt of its own, else after two minutes of nothing. One that works, or whose
/// worktree is still being set up, is left to the next run, and so is all when herdr cannot be read.
pub fn watch(ledger: &Ledger, actor: &Actor) -> Result<Vec<Value>, CliError> {
    let secs = std::env::var("CHAPERONE_START_WAIT").ok();
    let secs = secs.and_then(|s| s.parse().ok()).unwrap_or(QUIET_SECS);
    let (mut quiet, mut left, mut failed) = (HashMap::new(), HashSet::new(), Vec::new());
    loop {
        let mut lanes = ledger.queue_unprompted()?;
        lanes.retain(|l| l.failed < TRIES && !left.contains(&l.work_id));
        if lanes.is_empty() {
            return Ok(failed);
        }
        let Ok(agents) = agents(OsStr::new("herdr")) else {
            return Ok(failed);
        };
        for lane in &lanes {
            let status = status(&agents, lane);
            let what = match status {
                // Reported once: only a person can answer it.
                Some("blocked") if lane.failed > 0 => None,
                Some("blocked") => Some("its agent shows a prompt of its own".to_string()),
                Some("working") => None,
                _ if setting_up(lane) => None,
                _ => {
                    let since = *quiet.entry(lane.work_id).or_insert_with(Instant::now);
                    if since.elapsed() < Duration::from_secs(secs) {
                        continue;
                    }
                    Some(match status {
                        Some(_) => format!("its agent took no prompt and did nothing for {secs}s"),
                        None => format!("no agent {} ran for {secs}s", lane.agent),
                    })
                }
            };
            left.insert(lane.work_id);
            let Some(what) = what else { continue };
            let screen =
                screen(&lane.agent).map_or(String::new(), |s| format!("; on its screen: {s}"));
            match ledger.queue_unstarted(actor, lane, &format!("{what}{screen}"))? {
                Ok(row) => failed.push(json!(row)["payload"].take()),
                // It took the prompt meanwhile.
                Err(_) => continue,
            }
        }
        std::thread::sleep(Duration::from_secs(secs.clamp(1, 20)) / 10);
    }
}

fn herdr(args: &[&str]) -> Result<String, String> {
    child::cli("herdr", OsStr::new("herdr"), args, HERDR_TIMEOUT, "")
}

/// The words on an agent's screen, on one line.
fn screen(agent: &str) -> Option<String> {
    let text = herdr(&["agent", "read", agent, "--source", "visible"]).ok()?;
    let lines = text.lines().map(str::trim);
    let lines: Vec<_> = lines
        .filter(|l| l.contains(char::is_alphanumeric))
        .collect();
    let text: String = lines.join(" / ").chars().take(NOTE_CHARS).collect();
    Some(text).filter(|t| !t.is_empty())
}

/// Whether the lane's worktree has setup commands and no pane of its workspace shows that they
/// ended: the line the owner's `spawn` waits for before it prompts the agent.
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
    let panes = crate::orchestrate::rows("pane").unwrap_or_default();
    let mut own = panes
        .iter()
        .filter(|p| p["workspace_id"] == lane.session.as_str());
    !own.any(ended)
}
