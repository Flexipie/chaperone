//! Which open sessions run on older hooks than the installed plugin's (#859): Claude Code reads
//! hooks.json when a session starts or is resumed. `/reload-plugins`, `/compact` and `/clear` kept the old
//! ones in a headless session (2.1.358).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chaperone_core::child;
use chaperone_core::ledger::Ledger;
use chaperone_core::orchestrators::Orchestrator;
use serde_json::{Value, json};

use crate::cleanup::{beside, real};
use crate::cli::ActorArgs;
use crate::orchestrate::agent_name;
use crate::output::CliError;
use crate::plugin::installed_hooks;

const PS_TIMEOUT: Duration = Duration::from_secs(2);

fn record(db: &Path, agent: &str) -> PathBuf {
    beside(db, &format!(".hooks-{agent}"))
}

/// A `claude -p` that a lane starts has the lane's names, and no terminal.
fn has_terminal() -> bool {
    let pid = std::env::var("CLAUDE_PID").unwrap_or_default();
    let args = ["-o", "tty=", "-p", &pid];
    let tty = child::cli("ps", OsStr::new("ps"), &args, PS_TIMEOUT, "");
    tty.is_ok_and(|tty| !matches!(tty.trim().chars().next(), None | Some('?')))
}

/// Keeps what this session's hooks.json passed.
pub fn keep(db: &Path) {
    let agent = match std::env::var("CHAPERONE_ORCHESTRATOR") {
        Ok(repo) => Some(agent_name(&repo)),
        Err(_) => ActorArgs::default().resolve().agent,
    };
    let Some(record) = agent.map(|a| record(db, &a)) else {
        return;
    };
    let sha = std::env::var("CHAPERONE_HOOKS").unwrap_or_default();
    let kept = std::fs::read_to_string(&record);
    if !kept.is_ok_and(|kept| kept == sha) && has_terminal() {
        let _ = std::fs::write(record, sha);
    }
}

/// `inbox` rows of herdr's open `agents`, for the orchestrators and the sessions that ever claimed a lane.
pub fn rows(ledger: &Ledger, db: &Path, agents: &[Value]) -> Result<Vec<Value>, CliError> {
    let Some(installed) = installed_hooks() else {
        return Ok(Vec::new());
    };
    let orchestrators = ledger.orchestrators()?;
    let mut rows = Vec::new();
    for agent in agents {
        // Codex and Cursor read no hooks of ours.
        if agent["agent"].as_str().is_some_and(|cli| cli != "claude") {
            continue;
        }
        let name = agent["name"].as_str();
        let looks_after = |o: &&Orchestrator| name == Some(&agent_name(&o.repo));
        let (name, work, repo) = if let Some(o) = orchestrators.iter().find(looks_after) {
            (agent_name(&o.repo), None, Some(o.repo.clone()))
        } else {
            let claim = ledger.work_claimed_by(name, agent["workspace_id"].as_str())?;
            let Some((work, by)) = claim else {
                continue;
            };
            let item = ledger.work_get(work, &ledger.now()?)??;
            // herdr gives a workspace id again, so alone it may be a past lane's.
            let inside = |k: &str| {
                let (at, wt) = (agent[k].as_str(), item.worktree_path.as_deref());
                at.zip(wt)
                    .is_some_and(|(at, wt)| real(at).starts_with(real(wt)))
            };
            let listed = || agents.iter().any(|a| a["name"] == by.as_str());
            let its_own = || (inside("cwd") || inside("foreground_cwd")) && !listed();
            if name != Some(&by) && !its_own() {
                continue;
            }
            let key = item.source_key.unwrap_or_else(|| format!("work {work}"));
            (by, Some(key), item.repo_slug)
        };
        if std::fs::read_to_string(record(db, &name)).is_ok_and(|sha| sha == installed) {
            continue;
        }
        let key = match work {
            Some(key) => format!("{key} ({name})"),
            None => format!("orchestrator {name}"),
        };
        let resume = match agent["agent_session"]["value"].as_str() {
            Some(id) => format!("claude --resume {id}"),
            None => "claude --resume".into(),
        };
        let why = format!(
            "its open session runs on older hooks than the installed ones, so a merge may pass its \
             guard. Once its turn is over, `/exit` it and run `{resume}` in the same pane, with the \
             flags it had"
        );
        rows.push(
            json!({"group": "queue", "state": "old hooks", "why": why, "repo": repo, "key": key}),
        );
    }
    Ok(rows)
}
