//! Which open sessions run on older hooks than the installed plugin's (#859): Claude Code reads
//! hooks.json when a session starts or is resumed, and at no other time.

use std::path::{Path, PathBuf};

use chaperone_core::ledger::{Actor, Ledger};
use serde_json::{Value, json};

use crate::cleanup::{beside, write_beside};
use crate::cli::ActorArgs;
use crate::orchestrate::agent_name;
use crate::output::CliError;
use crate::plugin::installed_hooks;

fn suffix(agent: &str) -> String {
    format!(".hooks-{agent}")
}

fn kept(path: PathBuf) -> Value {
    let text = std::fs::read(path).unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

/// Keeps what this session's hooks.json passed. On every call: a `claude -p` that a lane starts
/// has the lane's names, and the lane's next call puts its own back.
pub fn keep(db: &Path) {
    let agent = match std::env::var("CHAPERONE_ORCHESTRATOR") {
        Ok(repo) => Some(agent_name(&repo)),
        Err(_) => ActorArgs::default().resolve().agent,
    };
    let Some(suffix) = agent.map(|a| suffix(&a)) else {
        return;
    };
    let sha = json!(std::env::var("CHAPERONE_HOOKS").unwrap_or_default());
    if kept(beside(db, &suffix)) != sha {
        let _ = write_beside(db, &suffix, &sha);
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
        let sha = kept(beside(db, &suffix(name)));
        if sha
            .as_str()
            .is_some_and(|s| !s.is_empty() && installed.contains(s))
        {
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
