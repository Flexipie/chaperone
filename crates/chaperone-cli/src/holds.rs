//! Full Claude logins stop sessions: see #588.

use std::ffi::OsStr;
use std::path::Path;

use chaperone_core::holds::Hold;
use chaperone_core::ledger::{Actor, Ledger, LedgerError};
use chaperone_core::merge::prompt_agent;
use chaperone_core::risk::orchestrates;
use chaperone_core::work::is_terminal;
use serde_json::{Value, json};

use crate::checks::refuse;
use crate::cli::ActorArgs;
use crate::lanes::herdr_agents;
use crate::merge::in_agent_session;
use crate::output::{CliError, ErrorBody, Outcome};
use crate::plans::session_full;
use crate::work::one;

const GO_ON: &str = "Chaperone (room): the stop for your Claude account is over. Do what you were \
    last asked, or carry on where you left off. A subagent may have been cut short, and what ran \
    in the background may have ended.";
/// The length of Claude's shortest usage window.
const LET_GO: &str = "+5 hours";

pub fn on(ledger: &Ledger) -> Result<Vec<Hold>, LedgerError> {
    let mut holds = ledger.session_holds(None)?;
    holds.retain(|h| h.on);
    Ok(holds)
}

/// The session's own prompt hook ends the hold, so a prompt that is lost is sent again.
pub fn go_on(ledger: &Ledger, db: &Path, actor: &Actor) -> Value {
    let done = || -> Result<Vec<Value>, CliError> {
        let holds = on(ledger)?;
        if holds.is_empty() {
            return Ok(Vec::new());
        }
        let (agents, _) = herdr_agents().map_err(CliError::Internal)?;
        let mut done = Vec::new();
        for h in holds {
            let (did, why) = match one_session(ledger, db, actor, &h, &agents) {
                Ok(did) => did,
                Err(e) => ("failed", ErrorBody::from_cli(&e).message),
            };
            done.push(json!({"agent": h.agent, "work_id": h.work, "did": did, "why": why}));
        }
        Ok(done)
    };
    done().map_or_else(
        |e| json!({"error": ErrorBody::from_cli(&e).message}),
        Value::from,
    )
}

fn one_session(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    h: &Hold,
    agents: &Value,
) -> Result<(&'static str, String), CliError> {
    if !keeps(ledger, h)? {
        let over = Hold {
            on: false,
            ..h.clone()
        };
        ledger.session_hold(actor, &over)??;
        return Ok(("dropped", "its lane or its lease is over".into()));
    }
    let mut agents = agents.as_array().into_iter().flatten();
    let Some(agent) = agents.find(|a| a["name"] == h.agent.as_str()) else {
        return Ok(("waiting", "herdr lists no agent of its name".into()));
    };
    let holder = Actor {
        agent: Some(h.agent.clone()),
        session: Some(h.session.clone()),
    };
    if ledger.orchestrator_brake(&holder)?.is_some() {
        return Ok(("waiting", "the owner paused it".into()));
    }
    if let Some(work) = h.work {
        let _ = ledger.work_heartbeat(&holder, work, None, false)?;
    }
    if let Some(full) = session_full(db, h.config_dir.clone(), h.model.as_deref()) {
        return Ok(("waiting", full.why));
    }
    match agent["agent_status"].as_str() {
        Some("blocked") => Ok(("waiting", "its agent shows a dialog".into())),
        _ => {
            prompt_agent(OsStr::new("herdr"), &h.agent, GO_ON).map_err(CliError::Internal)?;
            Ok(("prompted", "its account has room".into()))
        }
    }
}

fn keeps(ledger: &Ledger, h: &Hold) -> Result<bool, CliError> {
    let session = Some(h.session.as_str());
    let Some(work) = h.work else {
        let all = ledger.orchestrators()?;
        return Ok(all.iter().any(|o| o.session.as_deref() == session));
    };
    let Ok(item) = ledger.work_get(work, &ledger.now()?)? else {
        return Ok(false);
    };
    if is_terminal(&item.status) {
        return Ok(ledger.work_next_in_lane(work)?.is_some());
    }
    Ok(item.session.as_deref() == session)
}

pub fn let_go(ledger: &Ledger, work: i64, actor: &ActorArgs) -> Result<Outcome, CliError> {
    let actor = actor.or_owner()?;
    if in_agent_session() || orchestrates(&actor, None) || !ledger.is_owner(&actor, work)? {
        return Err(refuse(format!(
            "only the owner lets a lane go on past its account's limit: they run `chaperone work \
             go-on {work}` in a terminal of their own"
        )));
    }
    let mut holds = on(ledger)?.into_iter();
    let Some(h) = holds.find(|h| h.work == Some(work)) else {
        return Err(refuse(format!(
            "work item {work} is not stopped for its Claude account"
        )));
    };
    let now = ledger.now()?;
    let until = match h.resets_at.clone().filter(|at| *at > now) {
        Some(at) => at,
        None => ledger.now_plus(LET_GO)?,
    };
    let free = Hold {
        on: false,
        until: Some(until.clone()),
        ..h
    };
    ledger.session_hold(&actor, &free)??;
    let told = prompt_agent(OsStr::new("herdr"), &free.agent, GO_ON);
    one(json!({"work_id": work, "until": until, "told": told.is_ok(), "tell_error": told.err()}))
}
