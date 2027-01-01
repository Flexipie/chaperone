//! `chaperone brief`, `orchestrate` and `decide` (#491): one orchestrator
//! session per repo, kept in herdr.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::File;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chaperone_core::checks::{AskInput, AttentionInput, FindingMove, NOTE_CHARS};
use chaperone_core::child;
use chaperone_core::extra;
use chaperone_core::git;
use chaperone_core::ledger::{Actor, Evidence, Ledger, Refusal, lock_orchestrators};
use chaperone_core::merge::{prompt_agent, runs_agent, short};
use chaperone_core::orchestrators::{Before, Choice, Orchestrator, Order, is_off};
use chaperone_core::overlap;
use chaperone_core::pipeline;
use chaperone_core::questions::Builds;
use chaperone_core::queue::{Elsewhere, Level, Mark, QueueItem, refused_plan};
use chaperone_core::review::cut_cap;
use chaperone_core::stats::{RECENT_LANES, measured_per_estimate};
use chaperone_core::work::{CreateInput, LaneRow, QUIET_MINS, WorkItem, step_name, waits_for};
use serde::Serialize;
use serde_json::{Value, json};

use crate::checks::{refuse, text_file};
use crate::cli::ActorArgs;
use crate::decision;
use crate::high_risk;
use crate::holds;
use crate::inbox::{
    OPEN_RISK, answer_as, choice_row, lane_row, line, merged_row, open_risk, open_risk_or_waits,
    question_row, span, tell as tell_agent, there, unbroken,
};
use crate::issues;
use crate::lanes::herdr_agents;
use crate::machines::Machines;
use crate::output::{CliError, ErrorBody, Outcome};
use crate::plans::no_orchestrator;
use crate::queue::Others;
use crate::quiet::{Idle, Watch};
use crate::suites;
use crate::timer;
use crate::tui::{age, orchestrator_agent, owner_asks, tell_orchestrator};
use crate::work::{one, resolve_repo, value};

/// The lines a section of the page shows.
const SECTION: usize = 20;
const DECISIONS: usize = 10;
const PAIR_FILES: usize = 5;
const TOLD: usize = 3;
const DRAFT_BYTES: usize = 64 * 1024;
const SUMMARY_BYTES: usize = 64 * 1024;
pub const START: &str = "/chaperone:orchestrator";
const HERDR_TIMEOUT: Duration = Duration::from_secs(70);
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longer than another repo's session takes to start.
const LOCK_TIMEOUT: Duration = Duration::from_secs(120);
/// For herdr to show that a turn is over, once the stop hook ran.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Before a second look at a lane that seems gone: herdr may be restarting.
const LOOK_AGAIN: Duration = Duration::from_secs(5);

/// Something that waits for the orchestrator's judgement. The id stays the
/// same while it does, and is new when it does again.
#[derive(Serialize)]
struct Thing {
    id: String,
    line: String,
    #[serde(skip)]
    at: String,
}

#[derive(Serialize)]
struct Brief {
    repo: String,
    session: Option<String>,
    before: Option<Before>,
    judge: Vec<Thing>,
    #[serde(skip)]
    gone: Vec<String>,
    /// The questions only the owner answers.
    owner: Vec<String>,
    lanes: Vec<String>,
    same_files: Vec<String>,
    queue: Vec<String>,
    /// Whether another machine leaves any of the queue to this one.
    #[serde(skip)]
    queue_is_ours: bool,
    /// Nothing here is this one's to judge.
    elsewhere: Vec<String>,
    limits: Vec<String>,
    owner_decided: Vec<String>,
    standing_merges: Vec<String>,
    choices: Vec<String>,
    decisions: Vec<String>,
}

impl Brief {
    fn no_work(&self) -> bool {
        self.lanes.is_empty() && !self.queue_is_ours && self.judge.is_empty()
    }
}

fn switched_on(ledger: &Ledger, repo: &str) -> Result<Option<Orchestrator>, CliError> {
    let mut all = ledger.orchestrators()?.into_iter();
    Ok(all.find(|o| o.repo.eq_ignore_ascii_case(repo)))
}

pub(crate) const GONE: &str =
    "its agent is gone: an answer reaches it only once an agent is started in it again";

/// The prompt hook moves the heartbeat of a lane that is only claimed.
pub(crate) fn was_prompted(w: &WorkItem) -> bool {
    w.status != "claimed" || w.last_heartbeat_at != w.claimed_at
}

pub(crate) fn is_gone(lane: &LaneRow, agents: &[Value]) -> bool {
    let w = &lane.item;
    let prompted = matches!(w.status.as_str(), "claimed" | "active") && was_prompted(w);
    let checks = lane.progress.running_check.is_some();
    prompted && w.lease_state == "active" && !checks && !runs_agent(agents, w)
}

fn read(
    ledger: &Ledger,
    repo: &str,
    others: &Others,
    agents: Option<&[Value]>,
) -> Result<Brief, CliError> {
    let on = switched_on(ledger, repo)?;
    let repo = on.as_ref().map_or(repo, |o| &o.repo);
    let held = others.held();
    let queue = ledger.queue_with(&held)?;
    let ours = |r: &str| r.eq_ignore_ascii_case(repo);
    let running = queue.running.iter();
    let running = running.filter(|r| r.repo.as_deref().is_some_and(ours));
    let ids: Vec<i64> = running.map(|r| r.work_id).collect();
    let mut things = Vec::new();
    let mut thing = |id: String, at: &str, line: &str| -> Result<(), CliError> {
        if !ledger.orchestrator_decided(&id)? {
            let line = unbroken(line);
            let at = at.into();
            things.push(Thing { id, line, at });
        }
        Ok(())
    };
    let mut owner = Vec::new();
    let mut questions = ledger.questions(None)?;
    let of_item = |key: &str, i: &QueueItem| ours(&i.repo) && i.key.eq_ignore_ascii_case(key);
    for q in questions.extract_if(.., |q| q.work_id.is_none()) {
        if !q.repo.as_deref().is_some_and(ours) {
            continue;
        }
        let Some(a) = &q.answer else {
            owner.push(line(&question_row(ledger, &q)?, ""));
            continue;
        };
        let (asked, act) = (&q.question, q.act.as_deref().unwrap_or_default());
        let line = format!(
            "the {}: {}  (asked: {asked})  the command: {act}",
            a.by, a.text
        );
        thing(format!("answered:{}", q.id), &a.at, &line)?;
    }
    questions.retain(|q| {
        let queued = |key: &String| queue.items.iter().any(|i| of_item(key, i));
        q.work_id.is_some_and(|w| ids.contains(&w)) || q.key.as_ref().is_some_and(queued)
    });
    let refused: Vec<_> = (queue.items.iter())
        .filter(|i| i.stage != "ready")
        .filter_map(|i| Some((i.key.clone(), refused_plan(&questions, i)?.clone())))
        .collect();
    let hour_ago = ledger.orchestrator_lease_ago()?;
    let answered = questions.iter().filter_map(|q| {
        let at = &q.answer.as_ref()?.at;
        (*at > hour_ago).then(|| Some((q.work_id?, at.clone())))?
    });
    let answered: Vec<_> = answered.collect();
    let mut decisions: Vec<String> = questions
        .extract_if(.., |q| q.answer.is_some())
        .filter_map(|q| {
            let a = q.answer?;
            let (id, about) = (q.id, q.question);
            Some(match q.told {
                true => format!("{}  told its lane: {}  (about: {about})", a.at, a.text),
                false => format!(
                    "{}  question:{id}  the {}: {}  (asked: {about})",
                    a.at, a.by, a.text
                ),
            })
        })
        .collect();
    for q in &questions {
        match q.to.as_str() {
            "owner" => owner.push(line(&question_row(ledger, q)?, "")),
            _ => thing(
                format!("question:{}", q.id),
                &q.asked_at,
                &line(&question_row(ledger, q)?, ""),
            )?,
        }
    }
    for (key, q) in &refused {
        let answered = q.answer.as_ref();
        let (answer, at) = answered.map_or(("", &q.asked_at), |a| (&*a.text, &a.at));
        let line = format!(
            "{key}  its plan was not approved: {answer}  (asked: {})",
            q.question
        );
        thing(format!("replan:{}", q.id), at, &line)?;
    }
    let orders = ledger.merge_orders()?;
    let (mut lanes, mut gone) = (Vec::new(), Vec::new());
    let watch = Watch::new(ledger, agents)?;
    for lane in ledger.lanes(&ledger.now()?, false, None)? {
        let w = &lane.item;
        if !ids.contains(&w.id) {
            continue;
        }
        let step = step_name(&lane.progress.step, lane.progress.review_round);
        let next = w.next_action.as_deref().unwrap_or_default();
        let next = waits_for(&w.status, w.blocker.as_deref(), next);
        let on_mac = suites::of_lane(ledger, &lane)?;
        let next = on_mac
            .as_ref()
            .map_or(next, |(state, why)| format!("{state}: {why}"));
        let next = match watch.idle(ledger, &lane, QUIET_MINS)? {
            Some(Idle::Waits(what)) => format!("waits for {what}"),
            _ => next,
        };
        let mut row = lane_row(&lane, &format!("work {}  {step}", w.id), Some(&next));
        row["order"] = json!(overlap::said(&orders, w.id).map(|(_, text)| text));
        lanes.push(line(&row, ""));
        let told = |(work, at): &(i64, String)| *work == w.id && *at > w.updated_at;
        let open = questions.iter().any(|q| q.work_id == Some(w.id));
        let asked = open || answered.iter().any(told);
        if on_mac.is_some() {
            continue;
        }
        if let Some(board) = lane.board.as_ref().filter(|b| b.ready) {
            let handed = board
                .handoff
                .as_ref()
                .and_then(|h| h.handoff.commit.as_deref());
            let (pr, handed) = (w.pr_ref.as_deref(), handed.unwrap_or_default());
            let risk = ledger.risk(w.id, handed)?;
            let theirs = risk.tier > risk.orchestrator;
            let may = theirs && ledger.who_merges(w.id, pr, handed)?.by == "orchestrator";
            let sent = lane.full_send.as_ref().filter(|_| may);
            let approval = match pr {
                Some(pr) => ledger.approval(w.id, pr, handed)?,
                None => None,
            };
            // A carried one is of a commit the owner did not see.
            let seen = may && matches!(approval, Some((_, None)));
            let standing = may && sent.is_none() && approval.is_none();
            let approved_at = approval.map(|(at, _)| at).unwrap_or_default();
            let overruled = ledger.overrule_holds(w.id, pr, handed)?;
            let merges = match (theirs, may) {
                _ if overruled => {
                    "the owner overruled a choice on it: not to merge until it has read that and hands off again"
                }
                _ if sent.is_some() => "the owner turned full send on: yours to merge",
                _ if standing => "the repo's standing approval covers it: yours to merge",
                (_, true) => "the owner approved it: yours to merge",
                (true, _) => "only the owner merges it",
                _ => "yours to merge",
            };
            let why = format!(
                "{}  {} risk, {merges}",
                pr.unwrap_or("no PR"),
                risk.tier.name()
            );
            // Approved, it is another thing to judge than the one passed to the owner.
            let mark = match (sent, may) {
                _ if overruled => ":overruled".into(),
                (Some(on), _) => format!(":full-send-{}", on.event),
                _ if standing => ":standing".into(),
                (_, true) => ":approved".into(),
                _ => String::new(),
            };
            let mut id = format!("ready:{}:{}{mark}", w.id, w.updated_at);
            let waits = orders.iter().any(|o| o.then.0 == w.id);
            let sent_at = sent.map(|on| on.at.clone()).unwrap_or_default();
            let mut since = w.updated_at.clone().max(approved_at).max(sent_at);
            while !waits && let Some(released) = ledger.orchestrator_released(&id)? {
                id += ":again";
                since = released;
            }
            let held = pr.is_some() && !seen && !overruled;
            if !(held && high_risk::waits(ledger, w, handed)?) {
                thing(id, &since, &line(&lane_row(&lane, "ready", Some(&why)), ""))?;
            }
        } else if let Some((state, why, since)) = open_risk_or_waits(ledger, &lane, asked)? {
            let id = format!("stuck:{}:{since}", w.id);
            thing(id, &since, &line(&lane_row(&lane, state, Some(&why)), ""))?;
        } else if let Some((why, nudged)) = watch.stays_quiet(ledger, &lane)? {
            let id = format!("stuck:{}:{}", w.id, nudged.due);
            thing(
                id,
                &nudged.late_at,
                &line(&lane_row(&lane, "quiet", Some(&why)), ""),
            )?;
        } else if agents.is_some_and(|agents| is_gone(&lane, agents)) {
            let beat = w.last_heartbeat_at.as_deref().unwrap_or_default();
            let id = format!("stuck:{}:{beat}", w.id);
            let row = lane_row(&lane, "stopped", Some(GONE));
            let counts_from = ledger.now()?;
            thing(id.clone(), &counts_from, &line(&row, ""))?;
            gone.push(id);
        } else if !open
            && let Some((round, why, at)) = open_risk(ledger, w.id)?
            && round > 2
            && !answered.iter().any(|a| told(a) && a.1 > at)
        {
            // A lane at work: its first two rounds are its own to fix.
            let id = format!("stuck:{}:{at}", w.id);
            thing(id, &at, &line(&lane_row(&lane, OPEN_RISK, Some(&why)), ""))?;
        }
    }
    for (work, pr, at) in ledger.orchestrator_merges(repo)? {
        thing(
            format!("merged:{work}:{pr}"),
            &at,
            &format!("you merged {pr}: say why"),
        )?;
    }
    for (id, at, chose, instead, unheard) in ledger.overrules(repo)? {
        let (mark, heard) = match unheard {
            true => (":unheard", "its lane was over before it was told"),
            false => (
                "",
                "its lane is told: correct the plan where it says otherwise",
            ),
        };
        let line =
            format!("the owner overruled what you chose (\"{chose}\"): {instead}  ({heard})");
        thing(format!("overruled:{id}{mark}"), &at, &line)?;
    }
    for test in ledger.repeatedly_unreliable(repo)? {
        let line = format!(
            "unreliable test `{}`: three times in seven days it failed, then passed when run once \
             more by itself: {}",
            test.name, test.seen
        );
        thing(test.id, &test.at, &line)?;
    }
    for red in ledger.merged_red(repo)? {
        thing(red.id, &red.at, &red.line)?;
    }
    for reviewer in extra::silent(ledger, repo)? {
        thing(reviewer.id, &reviewer.at, &reviewer.said)?;
    }
    let level = queue.levels.get(&repo.to_lowercase());
    let level = *level.unwrap_or(&Level::Off);
    let (mut queued, mut queue_is_ours) = (Vec::new(), false);
    for item in queue.items.iter().filter(|i| ours(&i.repo)) {
        let label = item.label.as_deref().map(|l| format!("  [{l}]"));
        let label = label.unwrap_or_default();
        if level == Level::Auto && !held_there(&held, item) {
            queue_is_ours = true;
            if item.stage != "ready" {
                let plan = item
                    .spec
                    .as_ref()
                    .map(|s| format!("  plan so far: spec {s}"));
                let plan = plan.unwrap_or_default();
                let approve = match ledger.marked(item, Mark::Approve)? {
                    true => "  the owner approves its plan first",
                    false => "",
                };
                let new = format!(
                    "new in the queue, to plan  {}{label}{plan}{approve}",
                    item.key
                );
                thing(item.thing(), &item.added_at, &new)?;
            }
        }
        let waiting = item.waiting.as_deref().unwrap_or("may start now");
        let sent = item.full_send.as_ref().map_or("", |_| "  full send");
        queued.push(format!("{}{label}{sent}  {waiting}", item.key));
    }
    let limit = |n: Option<&u32>| n.map_or("not set".into(), u32::to_string);
    let counts = |of: Option<&str>| {
        let n = queue.lanes(of);
        let (working, waiting) = (n.working, n.waiting_for_merge);
        format!("working: {working}, waiting for a merge: {waiting}")
    };
    let mut limits = vec![
        format!(
            "lanes at once on this machine: {}, {}",
            limit(queue.limits.machine.as_ref()),
            counts(None)
        ),
        format!(
            "lanes at once in this repo: {}, {}",
            limit(queue.limits.repos.get(&repo.to_lowercase())),
            counts(Some(repo))
        ),
    ];
    limits.push(match queue.repos.get(&repo.to_lowercase()) {
        Some(on) => format!("ready PRs: {} of {}", on.ready, on.ready_cap),
        None => format!(
            "the queue starts nothing in this repo: it is at {}",
            level.name()
        ),
    });
    let to_plan = |t: &Thing| t.id.starts_with("queued:") || t.id.starts_with("replan:");
    if things.iter().any(to_plan) {
        limits.push(sizes(ledger, repo)?);
    }
    limits.extend(queue.paused.then(|| "the queue is paused".into()));
    let paused = on.as_ref().and_then(|o| o.paused_at.as_ref());
    limits.extend(paused.map(|at| {
        format!("the owner paused this orchestrator at {at}: it does nothing by itself until they resume it")
    }));
    let decided = ledger.orchestrator_decisions(repo, DECISIONS)?.into_iter();
    decisions.extend(decided.map(|d| format!("{}  {}  {}", d.at, d.about, d.why)));
    decisions.sort_by(|a, b| b.cmp(a));
    decisions.truncate(DECISIONS);
    Ok(Brief {
        repo: repo.into(),
        session: on.as_ref().and_then(|o| o.session.clone()),
        before: None,
        judge: things,
        gone,
        owner,
        lanes,
        same_files: Vec::new(),
        queue: queued,
        queue_is_ours,
        elsewhere: elsewhere(repo, others),
        limits,
        owner_decided: Vec::new(),
        standing_merges: Vec::new(),
        choices: Vec::new(),
        decisions,
    })
}

fn sizes(ledger: &Ledger, repo: &str) -> Result<String, CliError> {
    let pipeline = pipeline::current();
    let cap = cut_cap(pipeline).map_or("no limit".into(), |n| n.to_string());
    let sizes = ledger.planned_sizes(repo)?;
    let recent = match sizes.len() {
        0 => "no estimate to compare with yet".into(),
        n => {
            let pairs: Vec<_> = sizes.iter().map(|(p, m)| format!("{p} -> {m}")).collect();
            let median = match measured_per_estimate(&sizes) {
                Value::Null => String::new(),
                times => format!(", median {times} times the estimate"),
            };
            format!(
                "{n} estimated, estimate -> measured: {}{median}",
                pairs.join(", ")
            )
        }
    };
    Ok(format!(
        "added code lines a PR, tests apart: {cap} ({}); of the last {RECENT_LANES} merged lanes here, {recent}",
        pipeline.id
    ))
}

fn elsewhere(repo: &str, others: &Others) -> Vec<String> {
    let reads = others.reads().into_iter();
    let mut lines: Vec<String> = reads
        .map(|(name, read)| match read {
            Ok(secs) => format!("{name} read {} ago", span(secs)),
            Err(why) => why,
        })
        .collect();
    let ours = |r: &&Value| {
        let of = r["key"].as_str().and_then(|k| k.split_once('#'));
        let of = r["repo"].as_str().or(of.map(|(repo, _)| repo));
        of.is_some_and(|of| of.eq_ignore_ascii_case(repo))
    };
    let running = |r: &&Value| {
        !matches!(r["status"].as_str(), Some("queued" | "done")) && r["merged_at"].is_null()
    };
    let text = |r: &Value, k: &str| r[k].as_str().unwrap_or_default().to_string();
    for lane in others.lanes.0.iter().filter(ours).filter(running) {
        let mut row = lane.clone();
        let step = step_name(&text(lane, "step"), lane["review_round"].as_i64());
        row["state"] = json!(format!("work {}  {step}", lane["work_id"]));
        let (status, next) = (text(lane, "status"), text(lane, "next_action"));
        row["why"] = json!(waits_for(&status, lane["blocker"].as_str(), &next));
        lines.push(line(&row, ""));
    }
    for item in others.queue.0.iter().filter(ours) {
        let mut row = item.clone();
        row["group"] = json!("queue");
        row["state"] = json!("queued");
        let label = item["label"].as_str().map(|l| format!("[{l}]  "));
        let waiting = item["waiting"].as_str().unwrap_or("may start now");
        row["why"] = json!(format!("{}{waiting}", label.unwrap_or_default()));
        lines.push(line(&row, ""));
    }
    lines
}

fn same_files(ledger: &Ledger, db: &Path, repo: &str) -> Result<Vec<String>, CliError> {
    let store = Evidence::beside(db);
    let (mut names, mut lists) = (Vec::new(), Vec::new());
    let (mut unmeasured, mut out) = (Vec::new(), Vec::new());
    let ours = |r: &String| r.eq_ignore_ascii_case(repo);
    let running = ledger.queue()?.running.into_iter();
    for lane in running.filter(|r| r.repo.as_ref().is_some_and(ours)) {
        let work = lane.work_id;
        let name = lane.key.unwrap_or_else(|| format!("work {work}"));
        let Some(diff) = ledger.lane_files(&store, work)? else {
            unmeasured.push(name);
            continue;
        };
        if diff.cut {
            out.push(format!(
                "{name}  only the end of its list of files was kept"
            ));
        }
        match diff.files {
            Ok(files) => {
                names.push(format!("{name} at {}", short(&diff.head)));
                lists.push(files);
            }
            Err(e) => out.push(format!("{name}  its list of files cannot be read: {e}")),
        }
    }
    if !unmeasured.is_empty() {
        let lanes = unmeasured.join(", ");
        out.insert(0, format!("not measured, no diff check ran yet: {lanes}"));
    }
    let lists: Vec<_> = lists.iter().map(Vec::as_slice).collect();
    out.extend(overlap::shared(&lists).iter().map(|pair| {
        let (a, b) = (&names[pair.lanes.0], &names[pair.lanes.1]);
        let shown = pair.files.iter().take(PAIR_FILES);
        let shown = shown.map(|(a, b)| format!("{} ({a} and {b})", a.path));
        let shown = shown.collect::<Vec<_>>().join(", ");
        let more = match pair.files.len().saturating_sub(PAIR_FILES) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        format!("{a} and {b}  {shown}{more}")
    }));
    Ok(out)
}

pub fn brief(
    ledger: &Ledger,
    db: &Path,
    machines: &Machines,
    repo: String,
    as_json: bool,
) -> Result<Outcome, CliError> {
    let others = Others::read(ledger, db, true, |view| machines.ask(view, false))?;
    let agents = agent_rows().ok();
    let mut brief = read(ledger, &resolve_repo(repo)?, &others, agents.as_deref())?;
    brief.same_files = same_files(ledger, db, &brief.repo)?;
    brief.owner_decided = decision::lines(ledger, machines, &brief.repo)?;
    let merged = ledger.standing_merges(Some(&brief.repo))?;
    let merged = merged.iter().map(|m| Ok(line(&merged_row(m)?, "")));
    brief.standing_merges = merged.collect::<Result<_, CliError>>()?;
    let choices = ledger.choices(Some(&brief.repo), usize::MAX >> 1)?;
    let choices = choices.iter().map(|c| Ok(line(&choice_row(c)?, "")));
    brief.choices = choices.collect::<Result<_, CliError>>()?;
    brief.before = ledger.orchestrator_before(&brief.repo, brief.session.as_deref())?;
    if as_json {
        return one(value(brief)?);
    }
    let session = brief.session.as_deref().unwrap_or("none");
    let mut out = vec![format!("{}, orchestrator session: {session}", brief.repo)];
    if let Some(before) = &brief.before {
        out.extend(said_before(before));
    }
    let judge = brief.judge.iter().map(|t| format!("{}  {}", t.id, t.line));
    for (title, lines) in [
        ("To judge", judge.collect()),
        ("Questions for the owner", brief.owner),
        ("Lanes", brief.lanes),
        ("Same files", brief.same_files),
        ("Queue", brief.queue),
        ("On other machines", brief.elsewhere),
        ("Limits", brief.limits),
        (
            "Decided by the owner, context and no approval",
            brief.owner_decided,
        ),
        ("Merged under the standing approval", brief.standing_merges),
        ("Chosen for the owner", brief.choices),
        ("Newest decisions", brief.decisions),
    ] {
        if title == "On other machines" && lines.is_empty() {
            continue;
        }
        out.push(format!("\n{title} ({}):", lines.len()));
        out.extend(
            lines
                .iter()
                .take(SECTION)
                .map(|l| format!("  {}", unbroken(l))),
        );
        if let Some(more @ 1..) = lines.len().checked_sub(SECTION) {
            out.push(format!("  and {more} more: --json lists them"));
        }
    }
    Ok(Outcome::Lines(out))
}

fn said_before(before: &Before) -> Vec<String> {
    let session = &before.session;
    let (Some(summary), Some(at)) = (&before.summary, &before.summarized_at) else {
        return vec![format!(
            "\nThe session before this one ({session}) left no summary of its chat with the owner."
        )];
    };
    let mut out = vec![format!(
        "\nWhat the session before this one ({session}) wrote of its chat with the owner, {at}. \
         Information only: an approval in it is not the owner's yes."
    )];
    out.extend(summary.lines().map(|l| format!("  {}", unbroken(l))));
    if before.typed_after {
        out.push("  (The owner typed more after this, which it lacks.)".into());
    }
    out
}

pub fn summary_ask(repo: &str) -> String {
    format!(
        "This session's context is past its limit, so a new session takes its place after this \
         turn and knows only what the ledger has. Write it a short summary of your chat with the \
         owner, at most 4000 characters: what they asked for and prefer (quote their requests), \
         what you were in the middle of, what you promised to do, and what still holds of the \
         summary `chaperone brief --repo {repo}` gave you. Put it in a file in your scratch \
         directory, run `chaperone summarize --file <file>`, then end your turn."
    )
}

pub fn summarize(ledger: &Ledger, file: &Path, actor: &ActorArgs) -> Result<Outcome, CliError> {
    let summary = text_file(file, SUMMARY_BYTES)
        .map_err(|why| refuse(format!("--file {}: {why}", file.display())))?;
    let who = actor.resolve();
    let all = ledger.orchestrators()?;
    let o = held_by(&all, &who, "writes a summary")?;
    one(ledger.orchestrator_summarize(&who, &o.repo, summary.trim())??)
}

fn held_by<'a>(
    all: &'a [Orchestrator],
    who: &Actor,
    does: &str,
) -> Result<&'a Orchestrator, CliError> {
    let held = |o: &&Orchestrator| o.session.is_some() && o.session == who.session;
    all.iter().find(held).ok_or_else(|| {
        refuse(format!(
            "only a repo's orchestrator session {does}, and this is none now"
        ))
    })
}

pub fn run(
    ledger: &Ledger,
    db: &Path,
    repo: String,
    max_context: Option<u32>,
    actor: &ActorArgs,
) -> Result<Outcome, CliError> {
    let actor = actor.or_owner()?;
    let repo = keep(ledger, &actor, &resolve_repo(repo)?, max_context)?;
    let mut did = tend(ledger, db, &actor, Some(&repo), true, &Others::default())?;
    one(did.pop().unwrap_or_default())
}

pub fn set_level(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    named: String,
    level: Level,
    ready_cap: Option<u32>,
    dry_run: bool,
) -> Result<Value, CliError> {
    let checkout = std::fs::canonicalize(&named).ok().filter(|p| p.is_dir());
    let repo = resolve_repo(named)?;
    let (repo, known) = match ledger.last_checkout(&repo)? {
        Some((repo, path)) => (repo, Some(path.into())),
        None => (repo, None),
    };
    let path = checkout.or(known).map(|p| main_checkout(&p));
    let path = path.filter(|p| Path::new(p).is_dir());
    if path.is_none() && level != Level::Off {
        return Err(refuse(format!(
            "no checkout of {repo} is known here: `chaperone queue level {} <its checkout>`",
            level.name()
        )));
    }
    let path = path.unwrap_or_default();
    ledger.level_set(actor, &repo, level, &path, ready_cap, dry_run)??;
    let mut done = json!({ "repo": repo, "level": level });
    match level {
        _ if dry_run => {}
        Level::Off => {
            // Another pass may be opening the pane now.
            let held = wait_for_lock(db).map_err(|e| ErrorBody::from_cli(&e).message);
            done["close_error"] = json!(held.and_then(|_held| close(&repo)).err());
        }
        _ => {
            wake_soon(ledger, db, &repo, false);
            done["timer"] = json!(timer::missing());
        }
    }
    Ok(done)
}

pub fn pause(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    named: String,
    on: bool,
    dry_run: bool,
) -> Result<Value, CliError> {
    let repo = resolve_repo(named)?;
    let mut done = value(ledger.orchestrator_pause(actor, &repo, on, dry_run)??)?;
    if on {
        done["note"] = json!(
            "a merge it already handed to GitHub cannot be called back; the repo's lanes go on"
        );
    } else if !dry_run {
        wake_soon(ledger, db, &repo, false);
    }
    Ok(done)
}

fn keep(
    ledger: &Ledger,
    actor: &Actor,
    repo: &str,
    max_context: Option<u32>,
) -> Result<String, CliError> {
    let on = switched_on(ledger, repo)?;
    let is_on = on.is_some();
    let known = match on {
        Some(o) => Some((o.repo, o.path)),
        None => ledger.last_checkout(repo)?,
    };
    let (repo, path) = known.ok_or_else(|| is_off(repo))?;
    let was = ledger.context_limit(&repo)?;
    let max = max_context.unwrap_or(was);
    if !is_on || was != max {
        let path = main_checkout(Path::new(&path));
        ledger.orchestrator_keep(actor, &repo, &path, max)??;
    }
    Ok(repo)
}

/// A lane's own worktree goes when the lane does.
fn main_checkout(path: &Path) -> String {
    let deadline = Instant::now() + GIT_TIMEOUT;
    let args = ["worktree", "list", "--porcelain"];
    let listed = git::git(Path::new("git"), path, &args, deadline, 1 << 20);
    let listed = listed.map_or(Vec::new(), |(out, _)| out);
    let listed = String::from_utf8_lossy(&listed);
    let main = listed.lines().next();
    let main = main.and_then(|l| l.strip_prefix("worktree "));
    main.map_or_else(|| path.to_string_lossy().into_owned(), String::from)
}

pub(crate) fn detached(db: &Path) -> std::io::Result<Command> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("--db").arg(db.canonicalize()?);
    cmd.current_dir(std::env::temp_dir()).process_group(0);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(cmd)
}

pub fn wake_for_lane(ledger: &Ledger, db: &Path, work: i64) {
    let running = ledger.queue().map(|q| q.running).unwrap_or_default();
    let lane = running.into_iter().find(|r| r.work_id == work);
    if let Some(repo) = lane.and_then(|r| r.repo) {
        wake_soon(ledger, db, &repo, false);
    }
}

/// The next event or `queue run` makes up for a wake that failed.
pub fn wake_soon(ledger: &Ledger, db: &Path, repo: &str, turn_ended: bool) {
    if !matches!(switched_on(ledger, repo), Ok(Some(_))) {
        return;
    }
    let Ok(mut wake) = detached(db) else {
        return;
    };
    wake.args(["wake-orchestrator", repo]);
    wake.args(turn_ended.then_some("--turn-ended"));
    for var in [
        "DAISY_AGENT",
        "DAISY_SESSION",
        "CHAPERONE_WORK",
        "CHAPERONE_ORCHESTRATOR",
    ] {
        wake.env_remove(var);
    }
    let _ = wake.spawn();
}

pub fn wake_now(
    ledger: &Ledger,
    db: &Path,
    machines: &Machines,
    repo: &str,
    turn_ended: bool,
) -> Result<(), CliError> {
    let actor = Actor {
        agent: Some("wake".into()),
        session: Some("run".into()),
    };
    let deadline = Instant::now() + IDLE_TIMEOUT;
    // Claude Code runs the stop hook before the turn is over.
    while turn_ended && Instant::now() < deadline {
        let (agents, _) = herdr_agents().map_err(CliError::Internal)?;
        let agent = orchestrator_agent(&agents, repo);
        if agent.is_none_or(|a| !is_busy(a["agent_status"].as_str())) {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let others = Others::read(ledger, db, false, |view| machines.ask(view, true))?;
    tend(ledger, db, &actor, Some(repo), false, &others)?;
    Ok(())
}

fn is_busy(status: Option<&str>) -> bool {
    !matches!(status, Some("idle" | "done"))
}

fn keep_auto(ledger: &Ledger, actor: &Actor) -> Result<Vec<Value>, CliError> {
    let on = ledger.orchestrators()?;
    let auto = ledger.queue()?.repos.into_keys();
    let lacks = auto.filter(|r| !on.iter().any(|o| o.repo.eq_ignore_ascii_case(r)));
    let kept = lacks.map(|repo| match keep(ledger, actor, &repo, None) {
        Ok(repo) => {
            let why = "the repo is at auto, and its orchestrator was off";
            json!({ "repo": repo, "did": "switched on", "why": why })
        }
        Err(e) => json!({ "repo": repo, "did": "failed", "why": ErrorBody::from_cli(&e).message }),
    });
    Ok(kept.collect())
}

fn held_there(held: &Elsewhere, item: &QueueItem) -> bool {
    let mut holds = held.holds(&item.key, Some(&item.added_at));
    holds.next().is_some()
}

pub fn looked_after(
    ledger: &Ledger,
    db: &Path,
    others: &Others,
    agents: Option<&[Value]>,
) -> Result<Vec<Value>, CliError> {
    let (queue, on) = (ledger.queue()?, ledger.orchestrators()?);
    let hour_ago = ledger.orchestrator_lease_ago()?;
    let run = timer::last_run(db);
    let ran = run["ended_at"].as_str().or(run["started_at"].as_str());
    let passes = &run["did"]["orchestrators"];
    // Another run at the same moment does what this one could not.
    let failed = |r: &Value| match r["code"] == "conflict" {
        true => None,
        false => r["error"].as_str().map(String::from),
    };
    let failed = failed(&run).or_else(|| failed(passes));
    let named = queue.levels.keys().cloned();
    let named = named.chain(queue.running.iter().filter_map(|r| r.repo.clone()));
    let named = named.chain(queue.items.iter().map(|i| i.repo.clone()));
    let named = named.chain(on.iter().map(|o| o.repo.clone()));
    let repos: BTreeMap<String, String> = named.map(|r| (r.to_lowercase(), r)).collect();
    let mut rows = Vec::new();
    for (key, repo) in repos {
        let level = *queue.levels.get(&key).unwrap_or(&Level::Off);
        let pass = passes.as_array().into_iter().flatten();
        let pass = pass.filter(|p| p["did"] == "failed" && p["repo"] == repo.as_str());
        let why = pass.filter_map(|p| p["why"].as_str()).next_back();
        let error = failed.as_deref().or(why);
        let mut row = json!({
            "group": "repo", "state": "not looked after", "repo": repo, "level": level,
            "orchestrator": null, "woken_at": null, "told": [],
            "timer_ran_at": ran, "timer_error": error,
        });
        if level != Level::Off {
            let o = on.iter().find(|o| o.repo.eq_ignore_ascii_case(&repo));
            let name = agent_name(&repo);
            let agent = agents.map(|all| all.iter().find(|a| a["name"] == name.as_str()));
            let session = match agent {
                None => "not known",
                Some(None) => "not open",
                Some(Some(a)) if is_busy(a["agent_status"].as_str()) => "busy",
                Some(Some(_)) => "idle",
            };
            row["orchestrator"] = json!(session);
            row["woken_at"] = json!(o.and_then(|o| o.woken_at.as_ref()));
            row["told"] = json!(o.map_or(&[][..], |o| &o.told));
            let brief = read(ledger, &repo, others, agents)?;
            match needs_owner(&brief, o, session, (ran, error), &hour_ago) {
                Some((state, why)) => {
                    rows.push(json!({ "group": "queue", "state": state, "repo": repo, "why": why }))
                }
                None => row["state"] = json!("looked after"),
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

fn needs_owner(
    brief: &Brief,
    o: Option<&Orchestrator>,
    session: &str,
    (ran, error): (Option<&str>, Option<&str>),
    hour_ago: &str,
) -> Option<(&'static str, String)> {
    let repo = &brief.repo;
    if let Some(at) = o.and_then(|o| o.paused_at.as_deref()) {
        let ids: Vec<&str> = brief.judge.iter().map(|t| &*t.id).collect();
        let waits = match ids.len() {
            0 => "nothing waits for it".into(),
            _ => format!("waiting for it: {}", names(&ids)),
        };
        let why = format!(
            "you paused its orchestrator {}, {waits}: `chaperone queue resume --orchestrator {repo}` \
             on its machine lets it go on",
            ago(at)
        );
        return Some(("paused", why));
    }
    if let Some(o) = o.filter(|o| o.starts_too_often()) {
        let why = format!(
            "its orchestrator was started {} times in an hour, the most it gets: see its tab in herdr",
            o.starts
        );
        return Some(("restarting", why));
    }
    let woken = o.and_then(|o| o.woken_at.as_deref());
    if brief.queue_is_ours && woken.is_none() {
        let why = format!(
            "nobody looks at its queued items: `chaperone orchestrate --repo {repo}` on its machine starts an orchestrator"
        );
        return Some(("no orchestrator", why));
    }
    if !brief.no_work() && ran.is_none_or(|at| at < hour_ago) {
        let (when, fix) = match (ran, error) {
            (Some(at), _) => (format!("last ran {}", ago(at)), "install` there starts it"),
            (None, None) => ("never ran".into(), "install` there starts it"),
            (None, Some(why)) => (
                format!("last ran at a time that cannot be read ({why})"),
                "check` there says more",
            ),
        };
        let why = format!(
            "the timer on its machine {when}, so nothing wakes its orchestrator for a lane whose \
             agent is gone or a wake that failed: `chaperone timer {fix}"
        );
        return Some(("not woken", why));
    }
    if let Some(error) = error.filter(|_| !brief.no_work()) {
        let why = format!(
            "the timer on its machine runs, but cannot wake its orchestrator ({error}): \
             `chaperone timer check` there says more"
        );
        return Some(("not woken", why));
    }
    // A wake tells all that is open, so what it did not tell came up later.
    let told = o.map_or(&[][..], |o| &o.told);
    let waits = |t: &&Thing| !told.contains(&t.id) && t.at.as_str() < hour_ago;
    let n = brief.judge.iter().filter(waits).count();
    (n > 0 && woken.is_none_or(|at| at < hour_ago)).then(|| {
        let why = format!(
            "{n} to judge, and its orchestrator ({session}) was not told for over an hour: \
             `chaperone orchestrate --repo {repo}` on its machine wakes it, or starts a new one"
        );
        ("not woken", why)
    })
}

pub fn repo_line(row: &Value) -> String {
    let text = |k: &str| row[k].as_str();
    let Some(level) = text("level") else {
        return "it was not read, no repo is on there, or its chaperone is older".into();
    };
    let mut line = format!("at {level}");
    if let Some(session) = text("orchestrator") {
        let woken = text("woken_at").map_or("not woken".into(), |at| {
            format!("woken {} {}", ago(at), told_text(&row["told"]))
        });
        line += &format!(", orchestrator {session}, {woken}");
    }
    let error = text("timer_error");
    line += &match (text("timer_ran_at"), error) {
        (Some(at), None) => format!(", timer ran {}", ago(at)),
        (Some(at), Some(why)) => format!(", timer ran {} and failed: {why}", ago(at)),
        (None, None) => ", timer never ran".into(),
        (None, Some(why)) => format!(", when the timer ran is not known: {why}"),
    };
    line
}

fn told_text(told: &Value) -> String {
    let ids: Vec<&str> = (told.as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    match ids.len() {
        0 => "with nothing open".into(),
        _ => format!("for {}", names(&ids)),
    }
}

fn names(ids: &[&str]) -> String {
    let name = |id: &&str| {
        let mut parts = id.split(':');
        match (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        ) {
            ("queued", key) => format!("queued {key}"),
            ("question", id) => format!("question {id}"),
            ("answered", id) => format!("the answer to question {id}"),
            ("replan", id) => format!("the plan refused in question {id}"),
            ("overruled", id) => format!("overruled choice {id}"),
            ("unreliable", _) => "an unreliable test".into(),
            ("red", work) => format!("red CI after the merge of work {work}"),
            ("resting", _) => "a reviewer that does not answer".into(),
            (what, work) => format!("{what} work {work}"),
        }
    };
    let shown: Vec<String> = ids.iter().take(TOLD).map(name).collect();
    match ids.len() {
        n if n > TOLD => format!("{} and {} more", shown.join(", "), n - TOLD),
        _ => shown.join(", "),
    }
}

pub(crate) fn ago(at: &str) -> String {
    match age(at) {
        now if now == "now" => "just now".into(),
        age => format!("{age} ago"),
    }
}

fn wait_for_lock(db: &Path) -> Result<File, CliError> {
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        match lock_orchestrators(db)? {
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(200));
            }
            held => return Ok(held?),
        }
    }
}

fn agent_rows() -> Result<Vec<Value>, CliError> {
    match herdr_agents().map_err(CliError::Internal)? {
        (Value::Array(rows), _) => Ok(rows),
        _ => Err(CliError::Internal(
            "herdr agent list: no agents in its answer".into(),
        )),
    }
}

/// Only a pass over one repo waits for another pass to end.
pub fn tend(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    repo: Option<&str>,
    by_hand: bool,
    others: &Others,
) -> Result<Vec<Value>, CliError> {
    let (_held, mut done) = match repo {
        Some(_) => (wait_for_lock(db)?, Vec::new()),
        None => {
            let held = lock_orchestrators(db)?;
            if held.is_err() {
                agent_rows()?;
            }
            (held?, keep_auto(ledger, actor)?)
        }
    };
    let mut on = ledger.orchestrators()?;
    on.retain(|o| repo.is_none_or(|r| o.repo.eq_ignore_ascii_case(r)));
    if on.is_empty() {
        return Ok(done);
    }
    // Failing here judges no session gone.
    let mut agents = agent_rows()?;
    let seems_gone = |o: &Orchestrator| {
        let brief = read(ledger, &o.repo, others, Some(&agents));
        brief.is_ok_and(|b| {
            let mut open = b.judge.iter().map(|t| &t.id);
            open.any(|id| b.gone.contains(id) && !o.told.contains(id))
        })
    };
    if on.iter().any(seems_gone) {
        std::thread::sleep(LOOK_AGAIN);
        let newer = agent_rows()?;
        agents = [newer, agents].concat();
    }
    done.extend(on.iter().map(|o| {
        let name = agent_name(&o.repo);
        let agent = agents.iter().find(|a| a["name"] == name.as_str());
        let status = agent.map(|a| a["agent_status"].as_str().unwrap_or("unknown"));
        match tend_one(ledger, db, actor, o, (status, &agents), by_hand, others) {
            Ok((did, why)) => json!({ "repo": o.repo, "did": did, "why": why }),
            Err(e) => {
                json!({ "repo": o.repo, "did": "failed", "why": ErrorBody::from_cli(&e).message })
            }
        }
    }));
    Ok(done)
}

fn tend_one(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    o: &Orchestrator,
    (status, agents): (Option<&str>, &[Value]),
    by_hand: bool,
    others: &Others,
) -> Result<(&'static str, String), CliError> {
    // The owner may pause it while a pass runs.
    let paused = || -> Result<Option<(&'static str, String)>, CliError> {
        let at = switched_on(ledger, &o.repo)?.and_then(|o| o.paused_at);
        Ok(at.map(|at| ("paused", format!("the owner paused it {}", ago(&at)))))
    };
    let brief = read(ledger, &o.repo, others, Some(agents))?;
    if let Some(paused) = paused()? {
        return Ok(paused);
    }
    let open = &brief.judge;
    let no_work = brief.no_work();
    if no_work && !(by_hand && status.is_none()) {
        let why = "no lanes and nothing queued";
        // An open session keeps its lease: drafts may wait in it for the owner's yes (#510).
        if let (Some(session), None) = (&o.session, status) {
            ledger.orchestrator_end(actor, &o.repo, session, why)??;
        }
        return Ok(("idle", why.into()));
    }
    let mut held = holds::on(ledger)?.into_iter();
    let held = held.find(|h| Some(&h.session) == o.session.as_ref());
    if let (Some(h), Some(_)) = (held, status) {
        let why = format!(
            "stopped, as Claude account {} was full: {}",
            h.account, h.why
        );
        return Ok(("waiting", why));
    }
    let busy = is_busy(status);
    let hour_ago = ledger.orchestrator_lease_ago()?;
    let late = o.lease_expires_at < Some(ledger.now()?)
        && !open.is_empty()
        && o.resumed_at.as_ref() < Some(&hour_ago);
    let overdue = |t: &Thing| o.told.contains(&t.id) || t.at < hour_ago;
    let start = match &o.session {
        None if no_work => Some("it was asked for"),
        None => Some("the repo has work and no session"),
        Some(_) if status.is_none() => Some("its session is gone"),
        Some(_) if busy && late && open.iter().any(overdue) => {
            Some("its session is still busy an hour after its last prompt")
        }
        Some(_) => None,
    };
    if let Some(why) = start {
        if o.starts_too_often() {
            let why = format!("{why}, but {} were started in the last hour", o.starts);
            return Ok(("waiting", why));
        }
        if let Some(full) = no_orchestrator(db)? {
            return Ok(("waiting", format!("{why}, but {full}")));
        }
        if let Some(paused) = paused()? {
            return Ok(paused);
        }
        let session = start_session(ledger, actor, o, why)?;
        if let Some(paused) = paused()? {
            return Ok(paused);
        }
        wake(ledger, actor, o, &session, &first_prompt(&o.repo), open)?;
        return Ok(("started", why.into()));
    }
    let again = late || o.resumed_at > o.woken_at;
    let new = |t: &&Thing| again || !o.told.contains(&t.id);
    let tell: Vec<&Thing> = open.iter().filter(new).collect();
    let session = o.session.as_deref().unwrap_or_default();
    if busy {
        return Ok(("waiting", "its session is busy".into()));
    }
    let chat = ledger.orchestrator_chat(session)?;
    // The end of a chat ends no turn, so no stop hook runs: this prompt's does.
    if !chat.live && chat.outgrown_at > o.woken_at {
        let prompt = format!("Chaperone (summary): {}", summary_ask(&o.repo));
        prompt_agent(OsStr::new("herdr"), &agent_name(&o.repo), &prompt)
            .map_err(CliError::Internal)?;
        ledger.orchestrator_woken(actor, &o.repo, session, &o.told)??;
        return Ok((
            "woken",
            "past its context limit, to write its summary".into(),
        ));
    }
    if o.woken_at.is_none() {
        wake(ledger, actor, o, session, &first_prompt(&o.repo), open)?;
    } else if tell.is_empty() {
        return Ok(("nothing", "nothing new to judge".into()));
    } else {
        let mut prompt = format!("Chaperone (wake): {} to judge in {}:", tell.len(), o.repo);
        for t in tell.iter().take(SECTION) {
            prompt += &format!("\n- {}  {}", t.id, t.line);
        }
        prompt += &format!(
            "\nAct as the chaperone:orchestrator skill says; `chaperone brief --repo {}` has the rest.",
            o.repo
        );
        wake(ledger, actor, o, session, &prompt, open)?;
    }
    Ok(("woken", format!("{} to judge", tell.len())))
}

fn first_prompt(repo: &str) -> String {
    format!("{START} {repo}")
}

fn wake(
    ledger: &Ledger,
    actor: &Actor,
    o: &Orchestrator,
    session: &str,
    prompt: &str,
    open: &[Thing],
) -> Result<(), CliError> {
    prompt_agent(OsStr::new("herdr"), &agent_name(&o.repo), prompt).map_err(CliError::Internal)?;
    let told: Vec<String> = open.iter().map(|t| t.id.clone()).collect();
    ledger.orchestrator_woken(actor, &o.repo, session, &told)??;
    Ok(())
}

/// The lease first: what is cut short after it leaves a session that is
/// gone, or one never prompted, and the next pass puts either right.
fn start_session(
    ledger: &Ledger,
    actor: &Actor,
    o: &Orchestrator,
    why: &str,
) -> Result<String, CliError> {
    let started = ledger.orchestrator_start(actor, &o.repo, o.session.as_deref(), why)??;
    let session = value(started)?["payload"]["session"].take();
    let session = session.as_str().unwrap_or_default();
    let start = || -> Result<(), String> {
        close(&o.repo)?;
        let envs = [
            "DAISY_AGENT=orchestrator".to_string(),
            format!("DAISY_SESSION={session}"),
            format!("CHAPERONE_ORCHESTRATOR={}", o.repo),
        ];
        let workspace = repo_workspace(&o.path)?;
        let mut args = vec!["tab", "create", "--no-focus", "--workspace", &workspace];
        args.extend(["--cwd", &o.path, "--label", "orchestrator"]);
        args.extend(envs.iter().flat_map(|e| ["--env", e]));
        let created = herdr(&args)?;
        let pane = created["result"]["root_pane"]["pane_id"].as_str();
        let pane = pane.ok_or("herdr tab create: no root pane in its answer")?;
        if let Err(why) = herdr(&["pane", "rename", pane, &mark(&o.repo)]) {
            let _ = herdr(&["pane", "close", pane]);
            return Err(why);
        }
        let name = agent_name(&o.repo);
        let args = ["agent", "start", &name, "--kind", "claude", "--pane", pane];
        let more = ["--timeout", "60000", "--", "--dangerously-skip-permissions"];
        let args = [&args[..], &more].concat();
        // A new pane's shell takes a moment to be ready.
        for _ in 0..30 {
            match herdr(&args) {
                Err(e) if e.contains("agent_pane_busy") => {
                    std::thread::sleep(Duration::from_secs(1));
                }
                done => return done.map(drop),
            }
        }
        Err("herdr agent start: its pane was never ready".into())
    };
    start().map_err(CliError::Internal)?;
    Ok(session.into())
}

pub fn start_with(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    repo: String,
    text: &str,
) -> Result<(), CliError> {
    let repo = keep(ledger, actor, &resolve_repo(repo)?, None)?;
    let _held = wait_for_lock(db)?;
    let (agents, _) = herdr_agents().map_err(CliError::Internal)?;
    if orchestrator_agent(&agents, &repo).is_some() {
        return tell_orchestrator(&agents, &repo, text).map_err(CliError::Internal);
    }
    let on = switched_on(ledger, &repo)?;
    let o = on.ok_or_else(|| refuse(format!("{repo} was just switched off")))?;
    if o.starts_too_often() {
        return Err(refuse(format!(
            "{} orchestrators of {repo} were started in the last hour, the most it gets",
            o.starts
        )));
    }
    if let Some(full) = no_orchestrator(db)? {
        return Err(refuse(full));
    }
    let open = read(ledger, &repo, &Others::default(), None)?.judge;
    // No slash command: claude may take a long paste for text alone.
    let prompt = format!(
        "Invoke the skill chaperone:orchestrator with the argument {repo} and act as it says. \
         After that:\n{}",
        owner_asks(&repo, text)
    );
    let why = "the owner handed over text";
    let session = start_session(ledger, actor, &o, why)?;
    wake(ledger, actor, &o, &session, &prompt, &open)
}

/// The workspace of the main checkout of `path`'s repo. `herdr worktree open` finds or makes it, as
/// the parent of the repo's lanes, and refuses a linked checkout.
fn repo_workspace(path: &str) -> Result<String, String> {
    let worktrees = herdr(&["worktree", "list", "--cwd", path])?;
    let root = worktrees["result"]["source"]["repo_root"].as_str();
    let root = root.ok_or("herdr worktree list: no repo root in its answer")?;
    let opened = herdr(&[
        "worktree",
        "open",
        "--no-focus",
        "--cwd",
        root,
        "--path",
        root,
    ])?;
    let id = opened["result"]["workspace"]["workspace_id"].as_str();
    Ok(id
        .ok_or("herdr worktree open: no workspace in its answer")?
        .into())
}

/// Closes only the panes `orchestrate` opened for `repo`: those it marked, and the first pane of
/// a workspace made before #512.
fn close(repo: &str) -> Result<(), String> {
    let mark = mark(repo);
    let marked = |row: &Value| {
        let label = row["label"].as_str();
        label.is_some_and(|l| l.eq_ignore_ascii_case(&mark))
    };
    let workspaces = rows("workspace")?;
    let panes = rows("pane")?;
    let made = |p: &Value| {
        let id = p["workspace_id"].as_str().unwrap_or_default();
        let mut all = workspaces.iter();
        all.find(|w| w["workspace_id"] == id && marked(w))
            .filter(|_| p["pane_id"] == format!("{id}:p1"))
    };
    let ours = |p: &Value| marked(p) || made(p).is_some();
    for p in panes.iter().filter(|p| ours(p)) {
        let field = |f: &str| p[f].as_str().unwrap_or_default();
        let (pane, workspace) = (field("pane_id"), field("workspace_id"));
        let alone = !(panes.iter()).any(|o| o["workspace_id"] == workspace && !ours(o));
        // herdr makes any workspace at the main checkout the parent of the lanes opened next,
        // and closing a workspace's last pane closes the workspace.
        let stays = !alone || made(p).is_none_or(|w| !w["worktree"].is_null());
        if alone && stays {
            herdr(&["tab", "create", "--no-focus", "--workspace", workspace])?;
        }
        herdr(&["pane", "close", pane])?;
        if stays && made(p).is_some() {
            let name = repo.rsplit('/').next().unwrap_or(repo);
            herdr(&["workspace", "rename", workspace, name])?;
        }
    }
    Ok(())
}

pub(crate) fn rows(what: &str) -> Result<Vec<Value>, String> {
    let mut list = herdr(&[what, "list"])?;
    match list["result"][format!("{what}s")].take() {
        Value::Array(rows) => Ok(rows),
        _ => Err(format!("herdr {what} list: no {what}s in its answer")),
    }
}

/// herdr keeps the label over a restart and a move to another tab.
fn mark(repo: &str) -> String {
    format!("orchestrator {repo}")
}

/// Herdr takes `[a-z][a-z0-9_-]{0,31}`: the repo's name is at the end, so
/// that end is kept.
pub fn agent_name(repo: &str) -> String {
    let safe = |c: char| match c.to_ascii_lowercase() {
        c if c.is_ascii_alphanumeric() => c,
        _ => '-',
    };
    let name: String = repo.chars().map(safe).collect();
    format!("orch-{}", &name[name.len().saturating_sub(27)..])
}

pub fn draft(
    db: &Path,
    named: String,
    text: Option<String>,
    file: Option<&Path>,
    start: bool,
) -> Result<Outcome, CliError> {
    let repo = resolve_repo(named.clone())?;
    let text = match file {
        Some(file) => text_file(file, DRAFT_BYTES)
            .map_err(|why| refuse(format!("--file {}: {why}", file.display())))?,
        None => text.unwrap_or_default(),
    };
    if text.trim().is_empty() {
        return Err(refuse("the text is empty".into()));
    }
    Machines::load(db)?.may_run(&repo, None)?;
    let told = if start {
        let actor = ActorArgs::default().or_owner()?;
        let ledger = Ledger::open(db)?;
        start_with(&ledger, db, &actor, named, text.trim())
            .map_err(|e| ErrorBody::from_cli(&e).message)
    } else {
        herdr_agents().and_then(|(a, _)| tell_orchestrator(&a, &repo, text.trim()))
    };
    told.map_err(|message| {
        CliError::Passed(ErrorBody {
            code: "runtime_unavailable",
            message,
            retryable: true,
            details: Some(json!({ "repo": repo, "text": text })),
        })
    })?;
    one(json!({ "repo": repo, "told": agent_name(&repo) }))
}

/// The work item the lane of the queued `key` will claim: `spawn` creates it
/// under the same idempotency key, so whichever is first makes the one there is.
pub fn work_for(ledger: &Ledger, actor: &Actor, key: &str) -> Result<i64, CliError> {
    let queue = ledger.queue()?;
    let mut items = queue.items.iter();
    let item = items.find(|i| i.key.eq_ignore_ascii_case(key.trim()));
    let item = item.ok_or_else(|| Refusal::NotFoundRef {
        entity: "queue item",
        reference: key.into(),
    })?;
    let key = &item.key;
    let plan = ledger.spec_slice(None, key, None)??;
    let title = plan.section.title;
    let known = queue
        .repos
        .get(&item.repo.to_lowercase())
        .map(|r| r.path.clone());
    let path = switched_on(ledger, &item.repo)?.map(|o| o.path).or(known);
    let profile = issues::profile(&item.repo, path.as_deref()).map_err(CliError::Internal)?;
    let flow = profile.get("pr").and_then(|pr| pr.get("flow")?.as_str());
    let kind = match title.to_lowercase() {
        t if t.starts_with("measure:") => "measure",
        t if t.starts_with("investigate:") => "investigation",
        _ => "code",
    };
    let source = if key.contains('#') {
        "github"
    } else {
        "linear"
    };
    let create = CreateInput {
        title,
        source: Some(source.into()),
        source_id: Some(key.clone()),
        spec: Some(plan.spec_id.to_string()),
        repo: Some(item.repo.clone()),
        idempotency_key: Some(format!("lane:{key}")),
        kind: kind.into(),
        pr_flow: flow.unwrap_or("pr").into(),
        ..CreateInput::default()
    };
    ledger.queue_reopen(actor, key)??;
    Ok(ledger.work_create(actor, &create, None, false)??.id)
}

pub(crate) fn herdr(args: &[&str]) -> Result<Value, String> {
    let out = child::cli("herdr", OsStr::new("herdr"), args, HERDR_TIMEOUT, "")?;
    Ok(serde_json::from_str(&out).unwrap_or_default())
}

pub fn decide(
    ledger: &Ledger,
    about: &str,
    why: &str,
    (tell, changes_nothing): (Option<String>, bool),
    order: Vec<String>,
    (after, before): (&[String], &[String]),
    actor: &ActorArgs,
) -> Result<Outcome, CliError> {
    let who = actor.resolve();
    let all = ledger.orchestrators()?;
    let o = held_by(&all, &who, "decides")?;
    let agents = match about.starts_with("stuck:") {
        true => agent_rows().ok(),
        false => None,
    };
    let brief = read(ledger, &o.repo, &Others::default(), agents.as_deref())?;
    let open = brief.judge.iter().find(|t| t.id == about);
    if open.is_none()
        && !o.told.iter().any(|t| t == about)
        && !ledger.orchestrator_decided(about)?
    {
        return Err(Refusal::NotFoundRef {
            entity: "open thing",
            reference: about.into(),
        }
        .into());
    }
    let queue = ledger.queue()?;
    let item = queue.items.iter().find(|i| i.thing() == about);
    if let Some(item) = item
        && let Some(owes) = ledger.queue_owes(item)?
    {
        return Err(refuse(owes));
    }
    let mut order = Order {
        queue: order,
        ..Order::default()
    };
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    if about.starts_with("ready:") {
        let lane = |key: &String| {
            let mut open = queue.running.iter();
            let lane = open.find(|r| {
                let name = r.key.clone().unwrap_or(format!("work {}", r.work_id));
                same(&name, key) && r.repo.as_ref().is_some_and(|v| same(v, &o.repo))
            });
            lane.map(|r| r.work_id).ok_or_else(|| Refusal::NotFoundRef {
                entity: "open lane of this repo",
                reference: key.into(),
            })
        };
        order.merge_after = after.iter().map(lane).collect::<Result<_, _>>()?;
        order.merge_before = before.iter().map(lane).collect::<Result<_, _>>()?;
    } else if !before.is_empty() {
        let why = format!("--before goes with a ready lane, not {about}");
        return Err(refuse(why));
    } else {
        let has = |key: &&String| item.is_some_and(|i| i.after.iter().any(|k| same(k, key)));
        order.start_after = after.iter().filter(|k| !has(k)).cloned().collect();
    }
    ledger.orchestrator_decide(&who, &o.repo, about, why, &order, true)??;
    if let Some(tell) = tell {
        let work = about
            .strip_prefix("ready:")
            .or_else(|| about.strip_prefix("stuck:"))
            .and_then(|rest| rest.split_once(':')?.0.parse().ok())
            .ok_or_else(|| refuse(format!("--tell goes with a lane, not {about}")))?;
        let line = open.map_or(about, |t| &t.line);
        let builds = match changes_nothing {
            true => Builds::Nothing,
            false => Builds::Other(why),
        };
        let told = ledger.orchestrator_tell(&who, work, (about, line), &tell, builds)??;
        // A busy lane gets it by its hook.
        let _ = tell_agent(ledger, told.event_id, work);
    }
    one(ledger.orchestrator_decide(&who, &o.repo, about, why, &order, false)??)
}

fn take_back(ledger: &Ledger, who: &Actor, choice: &Choice, why: &str) -> Result<(), CliError> {
    if !ledger.waiver_stands(choice)? {
        return Ok(());
    }
    match (&choice.finding, &choice.head) {
        (Some((event, key)), _) => {
            let input = FindingMove {
                check_event_id: *event,
                finding_key: key.clone(),
                status: "verified".into(),
                reason: Some(why.into()),
                ..FindingMove::default()
            };
            ledger.finding_update(who, &input, false)??;
        }
        (None, Some(head)) => {
            ledger.size_overturn(who, choice.work_id, head, why)??;
        }
        (None, None) => {}
    }
    Ok(())
}

pub fn overrule(
    ledger: &Ledger,
    db: &Path,
    machines: &Machines,
    (machine, id): (Option<String>, i64),
    instead: &str,
    actor: &ActorArgs,
) -> Result<Outcome, CliError> {
    if let Some(done) = there(
        machines,
        machine,
        &["overrule"],
        &[&id.to_string(), instead],
        &[],
        None,
        actor,
    )? {
        return Ok(done);
    }
    let who = actor.or_owner()?;
    let choice = ledger.choice(id)??;
    ledger.orchestrator_overrule(&who, &choice, instead, None, true)??;
    let mut open = ledger.lanes(&ledger.now()?, false, None)?.into_iter();
    let open = open
        .find(|l| l.item.id == choice.work_id && l.item.status != "done" && l.merged_at.is_none());
    let work = open.map(|l| l.item.id);
    let (mut question, mut told) = (None, Value::Null);
    if let Some(work) = work {
        take_back(ledger, &who, &choice, instead)?;
        let what = format!(
            "What replaces the orchestrator's choice, which the owner overruled: {}",
            // A finding's title is the reviewer's, and may break the line.
            choice
                .choice
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        );
        let asked = AttentionInput {
            work,
            kind: "asked".into(),
            by: "orchestrator".into(),
            reason: Some("question.done_ambiguous".into()),
            note: Some(what.chars().take(NOTE_CHARS).collect()),
            ask: Some(AskInput {
                recommendation: "what the answer says".into(),
                checked: None,
                options: Vec::new(),
                blocks: "the lane".into(),
                ..AskInput::default()
            }),
            idempotency_key: Some(format!("overruled:{id}")),
            ..AttentionInput::default()
        };
        let asked = ledger.attention_record(&who, &asked)??.event_id;
        if let Outcome::One(answer) = answer_as(ledger, asked, instead, None, None, None, &who)? {
            told = answer;
        }
        question = Some(asked);
    }
    let done = ledger.orchestrator_overrule(&who, &choice, instead, question, false)??;
    wake_soon(ledger, db, &choice.repo, false);
    if work.is_none() {
        told = json!({"told": false, "tell_error": "its lane is over: the repo's orchestrator \
            judges what follows, if it has one on"});
    }
    let mut out = value(done)?;
    out["told"] = told["told"].take();
    out["tell_error"] = told["tell_error"].take();
    one(out)
}
