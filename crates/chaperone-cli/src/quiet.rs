//! See #612.

use std::ffi::OsStr;
use std::path::Path;

use chaperone_core::checks::AttentionInput;
use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::merge::{done, prompt_agent};
use chaperone_core::procs::{Left, agent_left};
use chaperone_core::work::{
    EMPTY_MINS, LaneRow, Nudged, QUIET_KEY, QUIET_MINS, WAIT_MINS, step_name,
};
use serde_json::{Value, json};

use crate::holds;
use crate::inbox::{unbroken, waits};
use crate::lanes::herdr_agents;
use crate::orchestrate::was_prompted;
use crate::output::{CliError, ErrorBody};
use crate::slot;

pub enum Idle {
    Quiet(Quiet),
    /// What it waits for, by the command that runs.
    Waits(String),
}

pub struct Quiet {
    pub since: String,
    pub why: String,
    left: Left,
}

pub struct Watch<'a> {
    agents: Option<&'a [Value]>,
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

    pub fn idle(
        &self,
        ledger: &Ledger,
        lane: &LaneRow,
        after: i64,
    ) -> Result<Option<Idle>, CliError> {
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
            || p.idle_mins < after
            || p.running_check.is_some()
            || p.ci_wait.is_some()
            || !was_prompted(w)
            || self.waiting.contains(&w.id)
            || self.slots.as_ref().is_none_or(in_line)
            || waits(ledger, lane, false)?.is_some()
        {
            return Ok(None);
        }
        let left = self.left(lane);
        if let Left::Command {
            pid,
            secs,
            wait: Some(wait),
            ..
        } = &left
        {
            let ran = (secs / 60).cast_signed();
            if ran < WAIT_MINS || p.nudged.is_none() && ledger.nudged_for(w.id, *pid, *secs)? {
                let ran = long(ran);
                return Ok(Some(Idle::Waits(format!("its command, for {ran}: {wait}"))));
            }
        }
        let (since, mins, told) = match &p.nudged {
            Some(n) => (&n.since, n.mins, " and prompted once"),
            None => (&p.last_activity_at, p.idle_mins, ""),
        };
        let long = long(mins);
        Ok(Some(Idle::Quiet(Quiet {
            since: since.clone(),
            why: format!("quiet for {long}{told}: its agent is idle and it recorded no step"),
            left,
        })))
    }

    pub fn stays_quiet<'l>(
        &self,
        ledger: &Ledger,
        lane: &'l LaneRow,
    ) -> Result<Option<(String, &'l Nudged)>, CliError> {
        let nudged = lane.progress.nudged.as_ref();
        let Some(nudged) = nudged.filter(|n| n.late && self.agents.is_some()) else {
            return Ok(None);
        };
        Ok(match self.idle(ledger, lane, QUIET_MINS)? {
            Some(Idle::Quiet(q)) => Some((q.why, nudged)),
            _ => None,
        })
    }

    fn left(&self, lane: &LaneRow) -> Left {
        let w = &lane.item;
        let mut agents = self.agents.into_iter().flatten();
        let agent = agents.find(|a| a["name"].as_str() == w.agent.as_deref());
        let pane = agent.and_then(|a| a["pane_id"].as_str());
        pane.zip(w.worktree_path.as_deref())
            .and_then(|(pane, wt)| agent_left(OsStr::new("herdr"), pane, Path::new(wt)).ok())
            .unwrap_or(Left::Unknown)
    }
}

fn long(mins: i64) -> String {
    match mins {
        ..60 => format!("{mins}m"),
        _ => format!("{}h {:02}m", mins / 60, mins % 60),
    }
}

pub fn nudge(ledger: &Ledger, actor: &Actor) -> Value {
    let done = || -> Result<Vec<Value>, CliError> {
        let mut lanes = ledger.lanes(&ledger.now()?, false, None)?;
        lanes.retain(|l| l.progress.idle_mins >= EMPTY_MINS && l.progress.nudged.is_none());
        if lanes.is_empty() {
            return Ok(Vec::new());
        }
        let (agents, _) = herdr_agents().map_err(CliError::Internal)?;
        let watch = Watch::new(ledger, agents.as_array().map(Vec::as_slice))?;
        let mut told = Vec::new();
        for lane in &lanes {
            let Some(Idle::Quiet(mut quiet)) = watch.idle(ledger, lane, EMPTY_MINS)? else {
                continue;
            };
            if quiet.left != Left::Nothing && lane.progress.idle_mins < QUIET_MINS {
                continue;
            }
            if let Left::Command { pid, secs, .. } = quiet.left
                && ledger.nudged_for(lane.item.id, pid, secs)?
            {
                continue;
            }
            let (case, advice) = say(&quiet.left);
            quiet.why.push_str(&case);
            let (did, why) = match nudge_one(ledger, actor, lane, &quiet, &advice) {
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

fn say(left: &Left) -> (String, String) {
    match left {
        Left::Nothing => (
            ", nothing it started still runs".into(),
            "Nothing you started is still running, so nothing will wake you: read what it printed."
                .into(),
        ),
        Left::Command { text, secs, .. } => {
            let ran = long((secs / 60).cast_signed());
            (
                format!(", its command has run for {ran}: {text}"),
                format!(
                    "This command of yours has run for {ran}: `{text}`. Look at its output now: \
                     leave it if it makes progress, stop it if it hangs and go on without it."
                ),
            )
        }
        Left::Unknown => (
            String::new(),
            "If you wait for a background command, look at its output now: leave one that makes \
             progress, stop one that hangs and go on without it."
                .into(),
        ),
    }
}

/// Recorded before the prompt, so no lane is prompted twice.
fn nudge_one(
    ledger: &Ledger,
    actor: &Actor,
    lane: &LaneRow,
    quiet: &Quiet,
    advice: &str,
) -> Result<bool, String> {
    let (w, p) = (&lane.item, &lane.progress);
    let record = AttentionInput {
        work: w.id,
        kind: "nudged".into(),
        by: "orchestrator".into(),
        note: Some(quiet.why.clone()),
        pid: match quiet.left {
            Left::Command { pid, .. } => Some(pid),
            _ => None,
        },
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
         step was {}{next}. {advice} Then carry on with the lane.",
        p.idle_mins,
        step_name(&p.step, p.review_round),
    );
    let agent = w.agent.as_deref().unwrap_or_default();
    prompt_agent(OsStr::new("herdr"), agent, &prompt).map(|()| true)
}
