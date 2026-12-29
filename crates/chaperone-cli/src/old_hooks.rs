//! Which open sessions run on older hooks than the installed plugin's (#859): Claude Code reads
//! hooks.json when a session starts or is resumed, and at no other time.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use chaperone_core::child;
use chaperone_core::ledger::{Actor, Ledger};
use serde_json::{Value, json};

use crate::cleanup::beside;
use crate::cli::ActorArgs;
use crate::orchestrate::agent_name;
use crate::output::CliError;
use crate::plugin::installed_hooks;

/// One file per process: a `claude -p` that a lane starts has the lane's names, and may outlive
/// its turn.
fn records(db: &Path, agent: &str) -> PathBuf {
    beside(db, &format!(".hooks-{agent}"))
}

fn runs(pid: &OsStr) -> bool {
    child::signal("-0", pid.to_string_lossy().into()).is_ok_and(|s| s.success())
}

/// Keeps what this session's hooks.json passed.
pub fn keep(db: &Path) {
    let agent = match std::env::var("CHAPERONE_ORCHESTRATOR") {
        Ok(repo) => Some(agent_name(&repo)),
        Err(_) => ActorArgs::default().resolve().agent,
    };
    let (Some(agent), Some(pid)) = (agent, std::env::var_os("CLAUDE_PID")) else {
        return;
    };
    let sha = std::env::var("CHAPERONE_HOOKS").unwrap_or_default();
    let dir = records(db, &agent);
    if std::fs::read_to_string(dir.join(&pid)).is_ok_and(|kept| kept == sha) {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    for file in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if !runs(&file.file_name()) {
            let _ = std::fs::remove_file(file.path());
        }
    }
    let _ = std::fs::write(dir.join(pid), sha);
}

/// Whether each running session of `agent` that called a hook has the `installed` ones, and one did.
fn is_new(db: &Path, agent: &str, installed: &str) -> bool {
    let files = std::fs::read_dir(records(db, agent)).into_iter().flatten();
    let mut running = files.flatten().filter(|f| runs(&f.file_name())).peekable();
    running.peek().is_some()
        && running.all(|f| std::fs::read_to_string(f.path()).is_ok_and(|sha| sha == installed))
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
        if other || is_new(db, name, &installed) {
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
