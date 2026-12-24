//! `chaperone ask`, `inbox` and `answer` (#485): a lane's question, the list
//! of what needs the owner, and the one answer, prompted into the lane.

use std::ffi::OsStr;

use chaperone_core::checks::{AskInput, AttentionInput, line_break};
use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::merge::prompt_agent;
use chaperone_core::questions::Question;
use chaperone_core::work::LaneRow;
use serde_json::{Value, json};

use crate::cli::{ActorArgs, AskArgs};
use crate::lanes::herdr_agents;
use crate::output::{CliError, Outcome};
use crate::work::{items, one, value};

pub fn ask(ledger: &Ledger, args: AskArgs) -> Result<Outcome, CliError> {
    let input = AttentionInput {
        work: args.work,
        kind: "asked".into(),
        by: args.to,
        reason: Some(args.reason),
        note: Some(args.question),
        ask: Some(AskInput {
            recommendation: args.recommend,
            options: args.option,
            blocks: args.blocks,
            link: args.link,
        }),
        ..AttentionInput::default()
    };
    one(ledger.attention_record(&args.actor.resolve(), &input)??)
}

pub fn answer(
    ledger: &Ledger,
    id: i64,
    text: &str,
    by: Option<&str>,
    actor: &ActorArgs,
) -> Result<Outcome, CliError> {
    let actor = or_owner(actor);
    let answered = ledger.question_answer(&actor, by, id, text)??;
    let told = tell(ledger, id, answered.work_id.unwrap_or_default());
    let mut out = value(answered)?;
    out["told"] = json!(told.is_ok());
    out["tell_error"] = json!(told.err());
    one(out)
}

/// The owner in a plain shell: lanes and orchestrators name themselves.
pub(crate) fn or_owner(actor: &ActorArgs) -> Actor {
    match actor.resolve() {
        Actor {
            agent: None,
            session: None,
        } => Actor {
            agent: Some("owner".into()),
            session: Some("cli".into()),
        },
        actor => actor,
    }
}

/// Prompts the lane with the answer now on question `id`, when its agent
/// waits for a prompt. A working one gets it from its stop hook; text typed
/// into a blocked one would answer its dialog.
fn tell(ledger: &Ledger, id: i64, work: i64) -> Result<(), String> {
    let read = |e: chaperone_core::ledger::LedgerError| e.to_string();
    let questions = ledger
        .questions(Some((work, &Actor::default())))
        .map_err(read)?;
    let asked = questions.iter().find(|q| q.id == id);
    let (question, answer) = asked
        .and_then(|q| Some((q, q.answer.as_ref()?)))
        .ok_or("the lane ended")?;
    if !answer.unread {
        return Err("the lane has read it".into());
    }
    let item = ledger
        .work_get(work, &ledger.now().map_err(read)?)
        .map_err(read)?
        .map_err(|r| r.to_string())?;
    let name = item.agent.ok_or("no agent recorded for the lane")?;
    let (agents, _) = herdr_agents()?;
    let agents = agents.as_array().map_or(&[][..], Vec::as_slice);
    let agent = agents.iter().find(|a| a["name"] == name.as_str());
    match agent.map(|a| a["agent_status"].as_str().unwrap_or("unknown")) {
        Some("idle" | "done") => prompt_agent(OsStr::new("herdr"), &name, &question.told(answer)),
        Some(status) => Err(format!("agent {name} is {status}: its next hook tells it")),
        None => Err(format!("no agent {name} runs: its next session tells it")),
    }
}

pub fn inbox(ledger: &Ledger, as_json: bool) -> Result<Outcome, CliError> {
    let mut questions = ledger.questions(None)?;
    questions.retain(|q| q.answer.as_ref().is_none_or(|a| a.unread));
    questions.sort_by_key(|q| (q.answer.is_some(), q.to != "owner"));
    let (mut ready, mut stuck) = (Vec::new(), Vec::new());
    for lane in ledger.lanes(&ledger.now()?, false, None)? {
        if lane.merged_at.is_some() {
            continue;
        }
        let asked = questions.iter().any(|q| q.work_id == lane.item.id);
        if lane.board.as_ref().is_some_and(|b| b.ready) {
            ready.push(lane_row(&lane, "ready", lane.item.pr_ref.as_deref()));
        } else if let Some((state, why, _)) = waits(ledger, &lane, asked)? {
            stuck.push(lane_row(&lane, state, Some(&why)));
        }
    }
    let mut rows = Vec::new();
    for q in questions {
        let state = match q.answer {
            Some(_) => "answered, not yet read",
            None => "open",
        };
        let line = question_line(&q);
        let mut row = value(q)?;
        row["group"] = json!("question");
        row["state"] = json!(state);
        rows.push((row, line));
    }
    rows.extend(ready);
    rows.extend(stuck);
    for stop in ledger.queue()?.stops {
        let of = stop.key.as_ref().or(stop.repo.as_ref());
        let of = of.map_or("the queue", String::as_str);
        let line = format!("not starting  {of}  {}", stop.why);
        let mut row = value(&stop)?;
        row["group"] = json!("queue");
        row["state"] = json!("not starting");
        rows.push((row, line));
    }
    for o in ledger.orchestrators()? {
        if o.starts_too_often() {
            let why = format!(
                "its orchestrator was started {} times in an hour, the most it gets: see its herdr workspace",
                o.starts
            );
            let line = format!("restarting  {}  {why}", o.repo);
            let row = json!({"group": "queue", "state": "restarting", "repo": o.repo, "why": why});
            rows.push((row, line));
        }
    }
    if as_json {
        return items(rows.into_iter().map(|(row, _)| row).collect());
    }
    if rows.is_empty() {
        return Ok(Outcome::Lines(vec!["nothing needs you".into()]));
    }
    let line = |(_, l): (Value, String)| unbroken(&l);
    Ok(Outcome::Lines(rows.into_iter().map(line).collect()))
}

pub(crate) fn unbroken(line: &str) -> String {
    let chars = line.chars();
    chars.map(|c| if line_break(c) { ' ' } else { c }).collect()
}

/// Why an open lane that is not ready waits for someone. With a question
/// listed (`asked`), its blocker and `needs you` text only repeat it. Last,
/// what set it waiting: another value when it does so again.
pub(crate) fn waits(
    ledger: &Ledger,
    lane: &LaneRow,
    asked: bool,
) -> Result<Option<(&'static str, String, String)>, CliError> {
    let w = &lane.item;
    let needs = w.next_action.as_deref().unwrap_or_default();
    let needs = needs.strip_prefix("needs you");
    if w.status == "blocked" && !asked {
        let why = w.blocker.as_deref().or(needs).unwrap_or_default();
        return Ok(Some(("blocked", why.into(), w.updated_at.clone())));
    }
    if let Some(needs) = needs.filter(|_| !asked) {
        let why = needs.trim_start_matches(':').trim_start();
        return Ok(Some(("needs you", why.into(), w.updated_at.clone())));
    }
    if let Some((event, error)) = ledger.stopped(w.id)? {
        let why = format!("its turn ended on {error}");
        return Ok(Some(("stopped", why, event.to_string())));
    }
    let held = matches!(w.status.as_str(), "claimed" | "active");
    Ok((held && w.lease_state == "expired").then(|| {
        let why = format!("lease expired, no update for {}h", lane.progress.quiet_h);
        (
            "stopped",
            why,
            w.lease_expires_at.clone().unwrap_or_default(),
        )
    }))
}

pub(crate) fn lane_row(lane: &LaneRow, state: &str, why: Option<&str>) -> (Value, String) {
    let (w, why) = (&lane.item, why.unwrap_or_default());
    let name = name(w.source_id.as_deref(), w.id);
    let group = if state == "ready" { state } else { "blocked" };
    let row = json!({
        "group": group, "state": state, "why": why, "work_id": w.id, "key": w.source_id,
        "repo": w.repo_slug, "title": w.title, "pr": w.pr_ref,
    });
    (row, format!("{state}  {name}  {why}  ({})", w.title))
}

pub(crate) fn question_line(q: &Question) -> String {
    let name = name(q.key.as_deref(), q.work_id);
    if let Some(a) = &q.answer {
        let (id, text, asked) = (q.id, &a.text, &q.question);
        return format!("answered, not yet read  {id}  {name}  {text}  (asked: {asked})");
    }
    let mut line = format!("question {}  {name}  {}", q.id, q.question);
    if q.to != "owner" {
        line += &format!("  for the {}", q.to);
    }
    let options = (!q.options.is_empty()).then(|| q.options.join(" | "));
    for (label, text) in [
        ("recommended: ", &q.recommendation),
        ("options: ", &options),
        ("blocks: ", &q.blocks),
        ("", &q.link),
    ] {
        if let Some(text) = text {
            line += &format!("  {label}{text}");
        }
    }
    line
}

fn name(key: Option<&str>, work: i64) -> String {
    key.map_or_else(|| format!("work {work}"), String::from)
}
