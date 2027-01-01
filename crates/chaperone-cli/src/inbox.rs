//! `chaperone ask`, `inbox` and `answer` (#485): a lane's question, the list
//! of what needs the owner, and the one answer, prompted into the lane.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;

use chaperone_core::card::{Card, NO_CARD, OLDER};
use chaperone_core::checks::{AskInput, AttentionInput, line_break};
use chaperone_core::decide::{Decide, not_known};
use chaperone_core::holds::Hold;
use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::merge::prompt_agent;
use chaperone_core::orchestrators::Choice;
use chaperone_core::overlap;
use chaperone_core::questions::{Builds, Question};
use chaperone_core::review::{self, HighRisk};
use chaperone_core::risk::orchestrates;
use chaperone_core::room;
use chaperone_core::standing::StandingMerge;
use chaperone_core::steps::one_spaced;
use chaperone_core::work::{LaneRow, WorkItem, is_terminal, now_line, pr_ref_ok};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::checks::refuse;
use crate::cleanup;
use crate::cli::{ActorArgs, AskArgs};
use crate::holds;
use crate::lanes::{MERGE_QUEUE, MERGING, SHARED_SECS, herdr_agents, merge_queue, pulls};
use crate::machines::{Asked, INBOX, Machines, quote};
use crate::merge::from_another;
use crate::old_hooks;
use crate::orchestrate;
use crate::output::{CliError, ErrorBody, Meta, Outcome};
use crate::plans::{CLAUDE_LEFT, claude_left};
use crate::queue::Others;
use crate::quiet::Watch;
use crate::said;
use crate::suites;
use crate::work::{items, one, resolve_repo, value};

/// The order rows are listed in.
const GROUPS: &[&str] = &[
    "question", "ready", "step", "blocked", "queue", "merged", "choice", "repo",
];
/// A step whose deadline is this near is marked.
const SOON_DAYS: i64 = 3;
const CHOICES: usize = 20;
/// A question its asker closed: it needs no answer, and the owner can still give one.
pub const CLOSED: &str = "closed";

pub fn ask(ledger: &Ledger, db: &Path, args: AskArgs) -> Result<Outcome, CliError> {
    let actor = args.actor.resolve();
    if args.repo.is_none() && !args.command.is_empty() && orchestrates(&actor, None) {
        return Err(refuse(
            "the answer to a question on a lane goes to the lane, not to its orchestrator: ask with \
             `chaperone ask --repo <repo> ... -- <command>`"
                .into(),
        ));
    }
    let repo = args.repo.map(resolve_repo).transpose()?;
    let work = match (args.work, &args.key) {
        (Some(work), _) => work,
        (None, Some(key)) => orchestrate::work_for(ledger, &actor, key)?,
        (None, None) => 0,
    };
    let (act, elsewhere) = match args.command.is_empty() {
        true => (None, None),
        false => {
            let options = (&args.option[..], &*args.reason);
            let (act, there) = said::asks_for(ledger, db, &args.command, options)?;
            (Some(act), there)
        }
    };
    let input = AttentionInput {
        work,
        repo,
        act,
        elsewhere,
        kind: "asked".into(),
        by: args.to,
        reason: Some(args.reason),
        note: Some(args.question),
        ask: Some(AskInput {
            recommendation: args.recommend,
            checked: args.checked,
            options: args.option,
            blocks: args.blocks,
            link: args.link,
            why: args.why,
            leads_to: args.leads_to,
            advise: args.advise,
        }),
        ..AttentionInput::default()
    };
    let asked = ledger.attention_record(&actor, &input)??;
    let to = ledger.questions(Some((work, &Actor::default())))?;
    let mut to = to.iter().filter(|q| q.id == asked.event_id);
    if to.any(|q| q.to == "orchestrator") {
        orchestrate::wake_for_lane(ledger, db, work);
    }
    one(asked)
}

#[allow(clippy::too_many_arguments)]
pub fn answer(
    ledger: &Ledger,
    machines: &Machines,
    (machine, id): (Option<String>, i64),
    text: &str,
    by: Option<&str>,
    (why, changes_nothing): (Option<&str>, bool),
    from: Option<&str>,
    actor: &ActorArgs,
) -> Result<Outcome, CliError> {
    let flags = [("--by", by), ("--why", why)];
    let given = [&id.to_string(), text];
    let command = match changes_nothing {
        true => &["answer", "--changes-nothing"][..],
        false => &["answer"],
    };
    match there(machines, machine, command, &given, &flags, from, actor)? {
        Some(answered) => Ok(answered),
        None => {
            let nothing = changes_nothing.then_some(Builds::Nothing);
            let builds = why.map(Builds::Other).or(nothing);
            let answered = answer_as(ledger, id, text, by, builds, from, &actor.or_owner()?)?;
            let mut open = ledger.questions(None)?.into_iter();
            if let Some(q) = open.find(|q| q.id == id && q.work_id.is_none()) {
                machines.wake(ledger, &q.repo.unwrap_or_default());
            }
            Ok(answered)
        }
    }
}

pub fn there(
    machines: &Machines,
    machine: Option<String>,
    command: &[&str],
    given: &[&str],
    flags: &[(&str, Option<&str>)],
    from: Option<&str>,
    actor: &ActorArgs,
) -> Result<Option<Outcome>, CliError> {
    let Some(remote) = machines.remote(machine.as_deref())? else {
        return Ok(None);
    };
    let actor = actor.or_owner()?;
    let who = [
        ("--agent", actor.agent.as_deref()),
        ("--session", actor.session.as_deref()),
    ];
    let mut args: Vec<String> = command.iter().map(|c| c.to_string()).collect();
    for (flag, value) in who.iter().chain(flags) {
        args.extend(value.map(|v| format!("{flag}={v}")));
    }
    args.push("--".into());
    args.extend(given.iter().map(|g| g.to_string()));
    let mut done = remote.answer(&args, from)?;
    // That machine calls no other for this one.
    if let Ok(onward) = serde_json::from_value(done["onward"].take()) {
        let ledger = Ledger::open(machines.db())?;
        let passed = said::pass_on(&ledger, Some(remote.name()), &onward);
        done["not_passed_on"] = json!(passed.err().map(|e| not_passed_on(&e)));
    }
    let _ = machines.refresh(INBOX);
    Ok(Some(Outcome::One(done)))
}

pub fn step(
    ledger: &Ledger,
    machines: &Machines,
    outcome: &str,
    (machine, pr): (Option<String>, String),
    step: &str,
    actor: &ActorArgs,
) -> Result<Outcome, CliError> {
    let given = [outcome, &pr, step];
    match there(machines, machine, &["step"], &given, &[], None, actor)? {
        Some(answered) => Ok(answered),
        None => one(ledger.step_answer(&actor.or_owner()?, &pr, step, outcome)??),
    }
}

fn not_passed_on(e: &CliError) -> String {
    let why = ErrorBody::from_cli(e).message;
    format!("the machine it is about does not know this answer: {why}")
}

pub fn answer_as(
    ledger: &Ledger,
    id: i64,
    text: &str,
    by: Option<&str>,
    builds: Option<Builds<'_>>,
    from: Option<&str>,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    let answered = ledger.question_answer(actor, by, id, text, builds, from)??;
    // Before the lane is told, which may run the command at once.
    let onward = said::onward(ledger, id)?;
    let carried = onward
        .as_ref()
        .map(|onward| said::pass_on(ledger, None, onward));
    let mut asked = ledger.questions(None)?.into_iter();
    if let Some(act) = asked.find(|q| q.id == id).and_then(|q| q.act) {
        let _ = said::tell(ledger, &act, Some(id));
    }
    let told = match answered.work_id {
        Some(work) => tell(ledger, id, work),
        None => {
            let repo = answered.payload.repo.as_deref();
            let mut on = ledger.orchestrators()?.into_iter();
            Err(
                match on.any(|o| Some(&*o.repo) == repo && o.paused_at.is_some()) {
                    true => "its repo's orchestrator is paused: it is told once you resume it",
                    false => "its repo's orchestrator is woken for it",
                }
                .into(),
            )
        }
    };
    let mut out = value(answered)?;
    out["told"] = json!(told.is_ok());
    out["tell_error"] = json!(told.err());
    if let Some(Err(e)) = carried {
        out["not_passed_on"] = json!(not_passed_on(&e));
        // The machine that asked for this has the links.
        out["onward"] = json!(onward.filter(|_| from_another()));
    }
    one(out)
}

/// Prompts the lane with the answer now on question `id`, when its agent
/// waits for a prompt. A working one gets it from its stop hook; text typed
/// into a blocked one would answer its dialog.
pub(crate) fn tell(ledger: &Ledger, id: i64, work: i64) -> Result<(), String> {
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
    let name = item
        .agent
        .ok_or("its lane has not started, and reads it when it does")?;
    let (agents, _) = herdr_agents()?;
    let agents = agents.as_array().map_or(&[][..], Vec::as_slice);
    let agent = agents.iter().find(|a| a["name"] == name.as_str());
    match agent.map(|a| a["agent_status"].as_str().unwrap_or("unknown")) {
        Some("idle" | "done") => prompt_agent(OsStr::new("herdr"), &name, &question.told(answer)),
        Some(status) => Err(format!("agent {name} is {status}: its next hook tells it")),
        None => Err(format!("no agent {name} runs: its next session tells it")),
    }
}

pub fn inbox(
    ledger: &Ledger,
    db: &Path,
    machines: &Machines,
    as_json: bool,
    live: bool,
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    let others = machines.ask(INBOX, live);
    if live {
        // A machine that is not read is named by its rows.
        said::fetch(ledger, db)?;
    }
    let queues = Others::read(ledger, db, false, |view| machines.last(view, None))?;
    let lanes = ledger.lanes(&ledger.now()?, false, None)?;
    let nudged = lanes.iter().any(|l| l.progress.nudged.is_some());
    let agents = herdr_agents().ok();
    let agents = agents.as_ref().and_then(|(a, _)| a.as_array());
    let agents = agents.map(Vec::as_slice);
    let watched = !ledger.orchestrators()?.is_empty() || nudged;
    let mut rows = rows(ledger, db, &queues, agents.filter(|_| watched))?;
    rows.extend(old_hooks::rows(ledger, db, agents.unwrap_or_default())?);
    merge_queues(ledger, &mut rows, &lanes, &pr_states(&lanes))?;
    let unread = gather(&mut rows, machines, others);
    if as_json {
        meta.source_freshness = unread.map(|m| json!({ "machines": m }));
        return items(rows);
    }
    let (rest, needs): (Vec<_>, Vec<_>) = (rows.iter()).partition(|r| {
        ["repo", "choice", "merged"]
            .iter()
            .any(|g| r["group"] == *g)
            || r["state"] == CLOSED
    });
    let text = |r: &&Value| lines_of(r, &machines.machine);
    let mut lines: Vec<String> = needs.iter().flat_map(text).collect();
    let mut all_read = true;
    let mut notes = Vec::new();
    for (name, m) in unread.iter().flat_map(Value::as_object).flatten() {
        if m["status"] == "fresh" {
            continue;
        }
        let error = m["error"].as_str();
        all_read &= error.is_none() && m["age_secs"].is_u64();
        let state = error.map_or("last read", |_| "not read");
        let rows = match m["age_secs"].as_u64() {
            Some(secs) => format!("its rows are from {} ago", span(secs)),
            None => "it was never read".into(),
        };
        let why = error.unwrap_or("being read again, --live waits for it");
        notes.push(format!("{state}  {name}  {rows}  {why}"));
    }
    if lines.is_empty() && all_read {
        lines.push("nothing needs you".into());
    }
    lines.extend(notes);
    lines.extend(rest.iter().flat_map(text));
    Ok(Outcome::Lines(lines.iter().map(|l| unbroken(l)).collect()))
}

/// This ledger's rows.
pub fn rows(
    ledger: &Ledger,
    db: &Path,
    others: &Others,
    agents: Option<&[Value]>,
) -> Result<Vec<Value>, CliError> {
    let mut questions = ledger.questions(None)?;
    questions.retain(|q| !q.told && q.answer.as_ref().is_none_or(|a| a.unread));
    let orders = ledger.merge_orders()?;
    let full = room::full(
        db.parent().unwrap_or(Path::new("")),
        claude_left(db).unwrap_or(CLAUDE_LEFT),
    );
    let (now, mut held) = (ledger.now()?, 0);
    let (watch, mut on) = (Watch::new(ledger, agents)?, ledger.orchestrators()?);
    on.retain(|o| o.paused_at.is_none());
    let queue = ledger.queue_with(&others.held())?;
    let is_on = |work: i64| {
        let lane = queue.running.iter().find(|r| r.work_id == work);
        let repo = lane.and_then(|r| r.repo.as_deref());
        repo.is_some_and(|repo| on.iter().any(|o| o.repo.eq_ignore_ascii_case(repo)))
    };
    let mut rows = Vec::new();
    let lanes = ledger.lanes(&ledger.now()?, false, None)?;
    for lane in &lanes {
        if lane.merged_at.is_some() {
            continue;
        }
        let asked = questions.iter().any(|q| q.work_id == Some(lane.item.id));
        if let Some(why) = &lane.refused {
            rows.push(lane_row(lane, "needs you", Some(why)));
        } else if let Some((state, why)) = suites::of_lane(ledger, lane)? {
            let mut row = lane_row(lane, state, Some(&why));
            if state == suites::WAITS {
                row["group"] = json!("ready");
            }
            rows.push(row);
        } else if lane.board.as_ref().is_some_and(|b| b.ready) {
            let mut row = lane_row(lane, "ready", lane.item.pr_ref.as_deref());
            row["order"] = json!(overlap::said(&orders, lane.item.id).map(|(_, text)| text));
            row["decide"] = value(Decide::merge(ledger, &lane.item)?)?;
            rows.push(row);
        } else if let Some((state, why, _)) = open_risk_or_waits(ledger, lane, asked)? {
            let again = why.split_once(review::RUN_AGAIN);
            let waits = again.is_some_and(|(_, at)| *at > *now);
            if !full.is_empty() && waits && why.starts_with(review::USED_UP) {
                held += 1;
                continue;
            }
            rows.push(lane_row(lane, state, Some(&why)));
        } else if let Some((why, _)) = watch.stays_quiet(ledger, lane)? {
            if !is_on(lane.item.id) {
                rows.push(lane_row(lane, "quiet", Some(&why)));
            }
        } else if agents.is_some_and(|agents| orchestrate::is_gone(lane, agents)) {
            rows.push(lane_row(lane, "stopped", Some(orchestrate::GONE)));
        }
    }
    for left in cleanup::kept(db)? {
        let id = left["work_id"].as_i64().unwrap_or_default();
        let Ok(w) = ledger.work_get(id, &ledger.now()?)? else {
            continue;
        };
        if is_terminal(&w.status) {
            let why = format!(
                "{} ({})",
                left["why"].as_str().unwrap_or_default(),
                left["worktree"].as_str().unwrap_or_default()
            );
            rows.push(item_row(&w, "not cleaned up", &why));
        }
    }
    for mut q in questions {
        let queued = match q.work_id {
            Some(work) => ledger
                .work_get(work, &now)?
                .is_ok_and(|w| w.status == "queued"),
            None => false,
        };
        if q.answer.is_none() || !queued {
            ledger.shown_to(&mut q)?;
            rows.push(question_row(ledger, &q)?);
        }
    }
    for q in ledger.settled_questions()? {
        rows.push(question_row(ledger, &q)?);
    }
    let asks = ledger.open_questions(None)?;
    for row in &mut rows {
        if let Some(lane) = lanes.iter().find(|l| row["work_id"] == l.item.id) {
            tell_lane(ledger, lane, &asks, row)?;
        }
    }
    let queued = queue
        .items
        .iter()
        .filter(|i| i.waiting.is_none() && i.on_claude());
    let queued = queued.count();
    let mut stopped = holds::on(ledger)?;
    let key = |h: &Hold| -> Result<String, CliError> {
        let Some(work) = h.work else {
            return Ok(h.agent.clone());
        };
        let item = ledger.work_get(work, &now)?;
        let key = item.ok().and_then(|i| i.source_key);
        let key = key.unwrap_or_else(|| format!("work {work}"));
        Ok(format!(
            "{key} (`chaperone work go-on {work}` lets it go on now)"
        ))
    };
    for f in full {
        let of = stopped.extract_if(.., |h| h.login == f.id);
        let of = of.map(|h| key(&h)).collect::<Result<Vec<_>, _>>()?;
        let mut why = format!(
            "{}; {queued} queued item(s) and the check of {held} lane(s) wait for it",
            f.why
        );
        if !of.is_empty() {
            let (n, of) = (of.len(), of.join(", "));
            why += &format!("; {n} stopped session(s) go on by themselves after that: {of}");
        }
        rows.push(
            json!({"group": "queue", "state": "account full", "why": why, "repo": null,
            "key": format!("Claude account {}", f.login)}),
        );
    }
    for h in stopped {
        let why = format!(
            "it stopped as Claude account {} was full ({}); the next `queue run` goes on with it \
             if there is room",
            h.account, h.why
        );
        rows.push(
            json!({"group": "queue", "state": "stopped", "why": why, "repo": null,
            "key": key(&h)?}),
        );
    }
    for stop in queue.stops {
        let mut row = value(&stop)?;
        row["group"] = json!("queue");
        row["state"] = json!("not starting");
        rows.push(row);
    }
    for step in ledger.steps_after_merge()? {
        let mut row = value(&step)?;
        let by = step.deadline.map(|day| format!("by {day}, "));
        row["group"] = json!("step");
        row["why"] = json!(format!(
            "{}after the merge of {}: {} (chaperone never runs it)",
            by.unwrap_or_default(),
            step.pr,
            one_spaced(&step.step)
        ));
        rows.push(row);
    }
    for merged in ledger.standing_merges(None)? {
        rows.push(merged_row(&merged)?);
    }
    for choice in ledger.choices(None, CHOICES)? {
        rows.push(choice_row(&choice)?);
    }
    rows.extend(orchestrate::looked_after(ledger, db, others, agents)?);
    Ok(rows)
}

pub type PrStates = BTreeMap<String, Result<Value, String>>;

fn in_review(lanes: &[LaneRow]) -> impl Iterator<Item = (&LaneRow, &String)> {
    let open =
        |l: &&LaneRow| l.item.status == "review" && l.merged_at.is_none() && l.refused.is_none();
    let lanes = lanes.iter().filter(open);
    lanes.filter_map(|l| Some((l, l.item.pr_ref.as_ref().filter(|pr| pr_ref_ok(pr))?)))
}

pub fn pr_states(lanes: &[LaneRow]) -> PrStates {
    let prs: Vec<String> = in_review(lanes).map(|(_, pr)| pr.clone()).collect();
    pulls(&prs, MERGE_QUEUE, SHARED_SECS)
}

pub fn merge_queues(
    ledger: &Ledger,
    rows: &mut Vec<Value>,
    lanes: &[LaneRow],
    read: &PrStates,
) -> Result<(), CliError> {
    let mut unread = BTreeMap::new();
    for (lane, pr) in in_review(lanes) {
        let found = match read.get(pr) {
            None => None,
            Some(Ok(found)) => merge_queue(lane, found).map(|(state, why)| {
                let unread = found["unread"].as_str().map(|u| format!(" ({u})"));
                (state, why + &unread.unwrap_or_default())
            }),
            Some(Err(why)) => {
                let repo = pr.split('#').next().unwrap_or_default();
                unread.entry(repo.to_lowercase()).or_insert((repo, why));
                None
            }
        };
        let Some((state, why)) = found else {
            continue;
        };
        let at = rows.iter().position(|r| {
            r["work_id"] == lane.item.id && (r["group"] == "ready" || r["group"] == "blocked")
        });
        let mut row = lane_row(lane, state, Some(&why));
        if state == MERGING {
            row["group"] = json!("ready");
        }
        tell_lane(
            ledger,
            lane,
            &ledger.open_questions(Some(lane.item.id))?,
            &mut row,
        )?;
        match at {
            Some(at)
                if state == MERGING
                    && !matches!(rows[at]["state"].as_str(), Some("ready" | "needs you")) =>
            {
                let stuck = rows[at]["why"].as_str().unwrap_or_default();
                rows[at]["why"] = json!(format!("{stuck}; {why}"));
            }
            Some(at) => rows[at] = row,
            None => rows.push(row),
        }
    }
    for (repo, why) in unread.into_values() {
        let why = format!("whether a PR is in the merge queue is not known: {why}");
        rows.push(json!({"group": "queue", "state": "not read", "why": why, "repo": repo}));
    }
    Ok(())
}

pub fn gather(rows: &mut Vec<Value>, machines: &Machines, others: Asked) -> Option<Value> {
    let read = machines.add(rows, others);
    let older = |r: &&mut Value| r["group"] == "ready" && r.get("card").is_none();
    for row in rows.iter_mut().filter(older) {
        row["no_card"] = json!(NO_CARD);
    }
    mark_older(rows);
    for name in machines.others() {
        if !(rows.iter()).any(|r| r["group"] == "repo" && r["machine"] == name) {
            rows.push(json!({"group": "repo", "state": "not known", "machine": name}));
        }
    }
    for row in rows.iter_mut().filter(|r| r["group"] == "repo") {
        row["why"] = json!(orchestrate::repo_line(row));
    }
    for row in rows.iter_mut().filter(|r| r["group"] == "step") {
        row["state"] = json!(due(row["deadline"].as_str()));
        let show = |k: &str| row[k].as_str().unwrap_or_default();
        let at = machine_of(row, &machines.machine);
        let step = one_spaced(show("step"));
        let ends_flags = if step.starts_with('-') { "-- " } else { "" };
        let step = ends_flags.to_string() + &quote(&step);
        let close = format!("chaperone step done {at}{} {step}", show("pr"));
        row["close_with"] = json!(close);
    }
    sort(rows);
    read
}

/// In the time zone of who reads it, on the day they do: a row may be another machine's, and old.
fn due(deadline: Option<&str>) -> &'static str {
    let days = |day: &str| {
        let sql = "SELECT CAST(julianday(?1) - julianday(date('now', 'localtime')) AS INTEGER)";
        let clock = Connection::open_in_memory().ok()?;
        clock.query_row(sql, [day], |r| r.get::<_, i64>(0)).ok()
    };
    match deadline.and_then(days) {
        Some(..0) => "overdue",
        Some(0..=SOON_DAYS) => "due soon",
        _ => "to do",
    }
}

fn sort(rows: &mut [Value]) {
    rows.sort_by_key(|r| {
        let group = GROUPS.iter().position(|g| r["group"] == *g);
        let group = group.unwrap_or(GROUPS.len());
        let by_state = matches!(r["group"].as_str(), Some("repo" | "choice"))
            || r["group"] == "queue" && r["state"] != "not starting";
        let state = by_state.then(|| r["state"].to_string());
        (
            group,
            r["state"] == MERGING || r["state"] == suites::WAITS,
            !r["answer"].is_null(),
            r["state"] == CLOSED,
            r["to"] == "orchestrator",
            state,
            r["deadline"].is_null(),
            r["deadline"].as_str().map(String::from),
        )
    });
}

pub(crate) fn unbroken(line: &str) -> String {
    let chars = line.chars();
    chars.map(|c| if line_break(c) { ' ' } else { c }).collect()
}

/// Why an open lane that is not ready waits for someone. With a question
/// listed (`asked`), its blocker and `needs you` text only repeat it. Last,
/// the time it began to wait: another one when it does so again.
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
    let untold = ledger.ci_wait(w)?.and_then(|c| c.untold);
    if let Some((why, at)) = untold {
        return Ok(Some(("red CI", why, at)));
    }
    if let Some((at, error)) = ledger.stopped(w.id)? {
        let why = match error.starts_with(review::USED_UP) {
            true => error,
            false => format!("its turn ended on {error}"),
        };
        return Ok(Some(("stopped", why, at)));
    }
    let held = matches!(w.status.as_str(), "claimed" | "active");
    let held = held && lane.progress.running_check.is_none();
    Ok((held && w.lease_state == "expired").then(|| {
        let why = format!("lease expired, no update for {}h", lane.progress.quiet_h);
        (
            "stopped",
            why,
            w.lease_expires_at.clone().unwrap_or_default(),
        )
    }))
}

/// [`waits`], but first what the high-risk review left open on a lane still handed off. Not in
/// `waits`, which would keep the quiet prompt from its session.
pub(crate) fn open_risk_or_waits(
    ledger: &Ledger,
    lane: &LaneRow,
    asked: bool,
) -> Result<Option<(&'static str, String, String)>, CliError> {
    if lane.item.status == "review"
        && !asked
        && let Some((_, why, at)) = open_risk(ledger, lane.item.id)?
    {
        return Ok(Some((OPEN_RISK, why, at)));
    }
    waits(ledger, lane, asked)
}

pub(crate) const OPEN_RISK: &str = "open risk";

/// What the high-risk review left open on lane `work`: its round, the line, when it ended.
pub(crate) fn open_risk(
    ledger: &Ledger,
    work: i64,
) -> Result<Option<(i64, String, String)>, CliError> {
    let state = HighRisk::on(ledger, work, "")?;
    let (round, n) = (state.round, state.open.len());
    let (Some(first), Some(at)) = (state.open.first(), state.at) else {
        return Ok(None);
    };
    let why = format!(
        "not to merge: the high-risk review left {n} blocking finding(s) open, round {round}: {}",
        first.title
    );
    Ok(Some((round, why, at)))
}

pub(crate) fn lane_row(lane: &LaneRow, state: &str, why: Option<&str>) -> Value {
    let mut row = item_row(&lane.item, state, why.unwrap_or_default());
    row["full_send"] = json!(lane.full_send);
    row
}

fn item_row(w: &WorkItem, state: &str, why: &str) -> Value {
    let group = if state == "ready" { state } else { "blocked" };
    json!({
        "group": group, "state": state, "why": why, "work_id": w.id,
        "key": w.source_id, "repo": w.repo_slug, "title": w.title, "pr": w.pr_ref,
        "card": null, "now": null,
    })
}

pub(crate) fn question_row(ledger: &Ledger, q: &Question) -> Result<Value, CliError> {
    let state = match (&q.answer, &q.settled) {
        (Some(_), _) => "answered, not yet read",
        (None, Some(_)) => CLOSED,
        (None, None) => "open",
    };
    let mut row = value(q)?;
    let item = match q.work_id {
        Some(work) => Some(ledger.work_get(work, &ledger.now()?)??),
        None => {
            row["key"] = json!(q.repo);
            None
        }
    };
    let decide = Decide::question(ledger, q, item.as_ref())?;
    row["cause"] = json!(decide.why);
    row["decide"] = value(decide)?;
    row["group"] = json!("question");
    row["state"] = json!(state);
    (row["card"], row["now"]) = (Value::Null, Value::Null);
    Ok(row)
}

pub(crate) fn choice_row(c: &Choice) -> Result<Value, CliError> {
    let mut row = value(c)?;
    row["group"] = json!("choice");
    row["state"] = json!(match c.instead {
        Some(_) => "overruled",
        None => "chosen",
    });
    Ok(row)
}

pub(crate) fn merged_row(m: &StandingMerge) -> Result<Value, CliError> {
    let mut row = value(m)?;
    row["group"] = json!("merged");
    row["state"] = json!("merged");
    row["why"] = json!(one_spaced(&format!(
        "{} under the standing approval: {}  (why: {})  (undo: {})",
        m.pr, m.changes, m.reason, m.undo
    )));
    Ok(row)
}

/// Puts on `row` what the owner reads of its lane: the card, and what it does now.
pub(crate) fn tell_lane(
    ledger: &Ledger,
    lane: &LaneRow,
    asks: &[Question],
    row: &mut Value,
) -> Result<(), CliError> {
    let handoff = lane.board.as_ref().and_then(|b| b.handoff.as_ref());
    let head = handoff.and_then(|h| h.handoff.commit.as_deref());
    row["card"] = value(Card::of(ledger, lane.item.id, head)?)?;
    row["now"] = json!(now_line(&lane.item, &lane.progress, asks));
    Ok(())
}

/// Every row of a lane has `now`, but for one a chaperone from before it wrote.
pub(crate) fn mark_older(rows: &mut [Value]) {
    let of_lane = |r: &Value| match r["group"].as_str() {
        Some(group) => ["question", "ready", "blocked"].contains(&group),
        None => true,
    };
    let older = |r: &&mut Value| r.get("now").is_none() && of_lane(r);
    for row in rows.iter_mut().filter(older) {
        row["older"] = json!(OLDER);
    }
}

pub(crate) fn by_hand(row: &Value) -> Vec<String> {
    match serde_json::from_value::<Card>(row["card"].clone()) {
        Ok(card) => card.by_hand(),
        Err(_) => decide(row).map(|d| d.by_hand).unwrap_or_default(),
    }
}

/// What the owner decides on in `row`: a question, or a PR to merge now. A row of an older
/// chaperone has no `decide`, so it says only what its fields do.
pub(crate) fn decide(row: &Value) -> Option<Decide> {
    let question = row["group"] == "question";
    if !question && (row["group"] != "ready" || row["state"] != "ready") {
        return None;
    }
    if let Ok(decide) = serde_json::from_value(row["decide"].clone()) {
        return Some(decide);
    }
    let show = |k: &str| row[k].as_str().filter(|text| !text.is_empty());
    let older = |k: &str| {
        let none = || not_known("an older chaperone wrote this item");
        show(k).map_or_else(none, String::from)
    };
    let merge = || format!("Merge {}, \"{}\"?", older("pr"), older("title"));
    let more = show("link").map_or(String::new(), |link| format!("; more at {link}"));
    Some(Decide {
        asks: if question { older("question") } else { merge() },
        place: older("key") + &more,
        why: older("cause"),
        checked: older("checked"),
        yes: older("act"),
        plan: false,
        advice: older("recommendation"),
        by_hand: Vec::new(),
    })
}

/// A row of `inbox`. Each part has a line of its own, so that a lane's text cannot pass for
/// another part.
fn lines_of(row: &Value, here: &str) -> Vec<String> {
    let Some(d) = decide(row).filter(|_| row["answer"].is_null() && row["state"] != CLOSED) else {
        let close = row["close_with"].as_str();
        let close = close.map(|c| format!("  once done, or not_needed: {c}"));
        return [line(row, here)].into_iter().chain(close).collect();
    };
    let show = |k: &str| row[k].as_str().filter(|text| !text.is_empty());
    let at = machine_of(row, here);
    let work = || format!("work {}", row["work_id"]);
    let name = show("key").map_or_else(work, String::from);
    let mut first = match row["id"].as_i64() {
        Some(id) => format!("question {at}{id}  {name}  {}", d.asks),
        None => format!("ready  {at}{name}  {}", d.asks),
    };
    if show("to") == Some("orchestrator") {
        first += "  for the orchestrator";
    }
    if let Some(order) = show("order") {
        first += &format!("  {order}");
    }
    if row["full_send"].is_object() {
        first += "  full send";
    }
    let options = row["options"].as_array().into_iter().flatten();
    let options: Vec<&str> = options.filter_map(Value::as_str).collect();
    let parts = [
        ("where", d.place),
        ("why", d.why),
        ("checked", d.checked),
        ("a yes", d.yes),
        ("advice", d.advice),
        ("options", options.join(" | ")),
        ("by hand", d.by_hand.join(" | ")),
        ("note", show("no_card").unwrap_or_default().into()),
        ("waits", show("nobody").unwrap_or_default().into()),
    ];
    let parts = parts.iter().filter(|(_, text)| !text.is_empty());
    let mut lines = vec![first + &aged(row)];
    lines.extend(parts.map(|(label, text)| format!("  {label}: {text}")));
    lines
}

/// A row for a person, an id of another machine's as `<machine>:<id>`.
pub(crate) fn line(row: &Value, here: &str) -> String {
    let at = machine_of(row, here);
    let name = match (row["key"].as_str(), row["repo"].as_str()) {
        (Some(key), _) => key.into(),
        (None, repo) if row["group"] == "queue" => repo.unwrap_or("the queue").into(),
        (None, repo) if row["group"] == "repo" => repo.unwrap_or("its repos").into(),
        _ => format!("work {}", row["work_id"]),
    };
    let show = |k: &str| row[k].as_str().unwrap_or_default();
    let (id, state, question) = (&row["id"], show("state"), show("question"));
    let cause = row["cause"].as_str();
    let cause = cause.map_or(String::new(), |c| format!("why the work exists, {c}  "));
    let line = if row["group"] == "queue" || row["group"] == "repo" {
        format!("{state}  {at}{name}  {}", show("why"))
    } else if row["group"] == "choice" {
        let mut line = format!(
            "{state} {at}{id}  {name}  {}  (why: {})",
            show("choice"),
            show("why")
        );
        if let Some(instead) = row["instead"].as_str() {
            line += &format!("  the owner: {instead}");
        }
        line
    } else if row["group"] != "question" {
        let order = match show("order") {
            "" => String::new(),
            order => format!("  {order}"),
        };
        let why = show("why");
        let sent = row["full_send"].as_object().map_or("", |_| "  full send");
        format!(
            "{state}  {at}{name}  {why}{order}{sent}  ({})",
            show("title")
        )
    } else if state == CLOSED {
        let why = show("settled");
        format!(
            "closed by its asker  {at}{id}  {name}  {question}  (settled: {why})  `chaperone answer \
             {at}{id} \"<answer>\"` still tells it otherwise"
        )
    } else if let Some(answer) = row["answer"]["text"].as_str() {
        format!("{state}  {at}{id}  {name}  {cause}{answer}  (asked: {question})")
    } else {
        let mut line = format!("question {at}{id}  {name}  {cause}{question}");
        if show("to") != "owner" {
            line += &format!("  for the {}", show("to"));
        }
        let options = row["options"].as_array().into_iter().flatten();
        let options: Vec<&str> = options.filter_map(Value::as_str).collect();
        for (label, text) in [
            ("recommended: ", show("recommendation")),
            ("checked: ", show("checked")),
            ("options: ", &options.join(" | ")),
            ("blocks: ", show("blocks")),
            ("a yes lets it run: ", show("act")),
            ("", show("link")),
        ] {
            if !text.is_empty() {
                line += &format!("  {label}{text}");
            }
        }
        line
    };
    line + &aged(row)
}

fn machine_of(row: &Value, here: &str) -> String {
    match row["machine"].as_str() {
        Some(machine) if machine != here => format!("{machine}:"),
        _ => String::new(),
    }
}

fn aged(row: &Value) -> String {
    let old = |secs| format!("  ({} old)", span(secs));
    row["age_secs"].as_u64().map_or(String::new(), old)
}

pub fn span(secs: u64) -> String {
    match secs {
        ..60 => "under 1m".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}
