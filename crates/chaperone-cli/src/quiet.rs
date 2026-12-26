//! Lanes whose agent is idle and that record nothing: see #612.

use std::ffi::OsStr;

use chaperone_core::checks::AttentionInput;
use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::merge::{done, prompt_agent};
use chaperone_core::work::{LaneRow, QUIET_KEY, QUIET_MINS, step_name};
use serde_json::{Value, json};

use crate::holds;
use crate::inbox::{unbroken, waits};
use crate::lanes::herdr_agents;
use crate::orchestrate::was_prompted;
use crate::output::{CliError, ErrorBody};
use crate::slot;

pub struct Quiet {
    pub since: String,
    pub why: String,
}

/// What tells a quiet lane from one that waits for something.
pub struct Watch<'a> {
    /// None when herdr was not read: only a lane `queue run` found quiet is then.
    agents: Option<&'a [Value]>,
    /// None when the slots could not be read: no lane is then called quiet.
    slots: Option<Vec<String>>,
    waiting: Vec<i64>,
}

impl<'a> Watch<'a> {
    pub fn new(ledger: &Ledger, agents: Option<&'a [Value]>) -> Result<Watch<'a>, CliError> {
        let asked = ledger.questions(None)?.into_iter();
        let asked = asked.filter(|q| q.answer.is_none()).map(|q| q.work_id);
        let held = holds::on(ledger)?.into_iter().filter_map(|h| h.work);
        Ok(Watch {
            agents,
            slots: slot::waiting().ok(),
            waiting: asked.chain(held).collect(),
        })
    }

    pub fn quiet(&self, ledger: &Ledger, lane: &LaneRow) -> Result<Option<Quiet>, CliError> {
        let (w, p) = (&lane.item, &lane.progress);
        let open = matches!(w.status.as_str(), "claimed" | "active" | "review")
            && lane.merged_at.is_none()
            && lane.refused.is_none()
            && lane.board.as_ref().is_none_or(|b| !b.ready);
        let name = w.agent.as_deref().unwrap_or_default();
        let in_line = |slots: &Vec<String>| slots.iter().any(|s| s == name);
        let idle = match self.agents {
            None => p.nudged.is_some(),
            Some(agents) => (agents.iter().find(|a| a["name"] == name))
                .is_some_and(|a| matches!(a["agent_status"].as_str(), Some("idle" | "done"))),
        };
        if !open
            || !idle
            || p.idle_mins < QUIET_MINS
            || p.running_check.is_some()
            || !was_prompted(w)
            || self.waiting.contains(&w.id)
            || self.slots.as_ref().is_none_or(in_line)
            || waits(ledger, lane, false)?.is_some()
        {
            return Ok(None);
        }
        let (since, mins, told) = match &p.nudged {
            Some(n) => (&n.since, n.mins, " and prompted once"),
            None => (&p.last_activity_at, p.idle_mins, ""),
        };
        let long = match mins {
            ..60 => format!("{mins}m"),
            _ => format!("{}h {:02}m", mins / 60, mins % 60),
        };
        Ok(Some(Quiet {
            since: since.clone(),
            why: format!("quiet for {long}{told}: its agent is idle and it recorded no step"),
        }))
    }

    /// Why a lane that its nudge did not get going needs someone, and since when.
    pub fn stays_quiet(
        &self,
        ledger: &Ledger,
        lane: &LaneRow,
    ) -> Result<Option<(String, String)>, CliError> {
        let Some(nudged) = lane.progress.nudged.as_ref().filter(|n| n.late) else {
            return Ok(None);
        };
        let quiet = self.quiet(ledger, lane)?;
        Ok(quiet.map(|q| (q.why, nudged.due.clone())))
    }
}

/// Prompts each lane that went quiet, once per silence.
pub fn nudge(ledger: &Ledger, actor: &Actor) -> Value {
    let done = || -> Result<Vec<Value>, CliError> {
        let mut lanes = ledger.lanes(&ledger.now()?, false, None)?;
        lanes.retain(|l| l.progress.idle_mins >= QUIET_MINS && l.progress.nudged.is_none());
        if lanes.is_empty() {
            return Ok(Vec::new());
        }
        let (agents, _) = herdr_agents().map_err(CliError::Internal)?;
        let watch = Watch::new(ledger, agents.as_array().map(Vec::as_slice))?;
        let mut told = Vec::new();
        for lane in &lanes {
            let Some(quiet) = watch.quiet(ledger, lane)? else {
                continue;
            };
            let (did, why) = match nudge_one(ledger, actor, lane, &quiet) {
                Ok(true) => ("prompted", quiet.why),
                Ok(false) => continue,
                Err(e) => ("failed", e),
            };
            let w = &lane.item;
            told.push(json!({"agent": w.agent, "work_id": w.id, "did": did, "why": why}));
        }
        Ok(told)
    };
    done().map_or_else(
        |e| json!({"error": ErrorBody::from_cli(&e).message}),
        Value::from,
    )
}

/// False when another run has nudged it. Recorded first, so that no lane is prompted twice.
fn nudge_one(
    ledger: &Ledger,
    actor: &Actor,
    lane: &LaneRow,
    quiet: &Quiet,
) -> Result<bool, String> {
    let (w, p) = (&lane.item, &lane.progress);
    let record = AttentionInput {
        work: w.id,
        kind: "nudged".into(),
        by: "orchestrator".into(),
        note: Some(quiet.why.clone()),
        idempotency_key: Some(format!("{QUIET_KEY}{}", quiet.since)),
        ..AttentionInput::default()
    };
    if done(ledger.attention_record(actor, &record))?.replayed {
        return Ok(false);
    }
    let next = w.next_action.as_deref().map(unbroken);
    let next = next.map_or(String::new(), |n| format!(", its next action \"{n}\""));
    let prompt = format!(
        "Chaperone (quiet): this lane recorded nothing for {} minutes and you are idle. Its last \
         step was {}{next}. If you wait for a background command, look at its output now: leave \
         one that makes progress, stop one that hangs and go on without it. Then carry on with \
         the lane.",
        p.idle_mins,
        step_name(&p.step, p.review_round),
    );
    let agent = w.agent.as_deref().unwrap_or_default();
    prompt_agent(OsStr::new("herdr"), agent, &prompt).map(|()| true)
}
