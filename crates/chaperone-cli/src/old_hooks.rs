//! Which open sessions run on older hooks than the installed plugin's (#859): Claude Code reads
//! hooks.json when a session starts or is resumed. `/reload-plugins`, `/compact` and `/clear` kept the old
//! ones in a headless session (2.1.358).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chaperone_core::child;
use chaperone_core::ledger::{Actor, Ledger};
use serde_json::{Value, json};

use crate::cleanup::beside;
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
        let Some(name) = agent["name"].as_str() else {
            continue;
        };
        // Codex and Cursor read no hooks of ours.
        let other = agent["agent"].as_str().is_some_and(|cli| cli != "claude");
        let kept = std::fs::read_to_string(record(db, name));
        if other || kept.is_ok_and(|sha| sha == installed) {
            continue;
        }
        let looks_after = orchestrators.iter().find(|o| agent_name(&o.repo) == name);
        let (key, repo) = if let Some(o) = looks_after {
            (format!("orchestrator {name}"), Some(o.repo.clone()))
        } else {
            let actor = Actor {
                agent: Some(name.into()),
                session: agent["workspace_id"].as_str().map(String::from),
            };
            let Some(work) = ledger.work_claimed_ever(&actor)? else {
                continue;
            };
            let item = ledger.work_get(work, &ledger.now()?)??;
            let key = item.source_key.unwrap_or_else(|| format!("work {work}"));
            (format!("{key} ({name})"), item.repo_slug)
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
