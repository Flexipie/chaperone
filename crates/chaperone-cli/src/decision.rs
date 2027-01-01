//! `chaperone decision ...` (#838), over every machine (#839), and what `brief` and `work get` show
//! of it.

use chaperone_core::cursor::Page;
use chaperone_core::decisions::Holds;
use chaperone_core::ledger::Ledger;
use serde_json::{Value, json};

use crate::checks::refuse;
use crate::cli::{ActorArgs, DecisionCmd};
use crate::inbox::span;
use crate::machines::{Asked, DECISIONS, Machines, Remote, unread};
use crate::output::{CliError, ErrorBody, Meta, Outcome};
use crate::work::{one, resolve_repo, value};

const LANE_SHOWS: usize = 10;

pub fn run(
    ledger: &Ledger,
    machines: &Machines,
    cmd: DecisionCmd,
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    if let Some((remote, mut args, actor)) = there(machines, &cmd)? {
        let who = actor.or_owner()?;
        let who = [("--agent", who.agent), ("--session", who.session)];
        let who = who
            .into_iter()
            .filter_map(|(flag, v)| Some(format!("{flag}={}", v?)));
        args.splice(2..2, who);
        let stored = remote.decision(&args)?;
        let _ = machines.refresh(DECISIONS);
        return one(stored);
    }
    let recorded = match cmd {
        DecisionCmd::Add {
            what,
            why,
            repo,
            actor,
            ..
        } => {
            let repo = repo.map(resolve_repo).transpose()?;
            let holds = repo.as_deref().map_or(Holds::Everywhere, Holds::Repo);
            ledger.decision_record(&actor.or_owner()?, &what, &why, holds)??
        }
        DecisionCmd::Replace {
            id: (_, id),
            what,
            why,
            actor,
            ..
        } => {
            let earlier = ledger.owner_decisions(None, false)?;
            let earlier = earlier.iter().find(|d| d.id == id);
            if let Some(keeper) = earlier.and_then(|d| machines.keeper(d.repo.as_deref())) {
                return Err(refuse(format!(
                    "decision {id} is in this machine's ledger, which {0} does not read, and {0} \
                     keeps such decisions now: record the new one with `chaperone decision add`, \
                     then withdraw {id}",
                    keeper.name()
                )));
            }
            ledger.decision_record(&actor.or_owner()?, &what, &why, Holds::InPlaceOf(id))??
        }
        DecisionCmd::Withdraw {
            id: (_, id), actor, ..
        } => ledger.decision_withdraw(&actor.or_owner()?, id)??,
        DecisionCmd::List { repo, all, live } => {
            let repo = repo.map(resolve_repo).transpose()?;
            let asked = machines.ask(DECISIONS, live);
            let (items, read) = every(ledger, machines, asked, repo.as_deref(), all)?;
            meta.source_freshness = read.map(|m| json!({ "machines": m }));
            return Ok(Outcome::Page(Page {
                items,
                next_cursor: None,
                has_more: false,
            }));
        }
    };
    let mut recorded = value(recorded)?;
    recorded["machine"] = json!(machines.machine);
    one(recorded)
}

type There<'a> = (&'a Remote, Vec<String>, &'a ActorArgs);

/// The other machine whose ledger takes this write, and the command as that one takes it: it has
/// neither this one's folders nor its names.
pub fn there<'a>(
    machines: &'a Machines,
    cmd: &'a DecisionCmd,
) -> Result<Option<There<'a>>, CliError> {
    let (remote, args, actor): (_, Vec<String>, _) = match cmd {
        DecisionCmd::Add {
            what,
            why,
            repo,
            actor,
            ..
        } => {
            let repo = repo.clone().map(resolve_repo).transpose()?;
            let on = repo
                .as_ref()
                .map_or("--all-repos".into(), |repo| format!("--repo={repo}"));
            let args = ["add".into(), format!("--why={why}"), on, "--".into()];
            let args = args.into_iter().chain([what.clone()]).collect();
            (machines.keeper(repo.as_deref()), args, actor)
        }
        DecisionCmd::Replace {
            id: (machine, id),
            what,
            why,
            actor,
            ..
        } => {
            let args = ["replace".into(), format!("--why={why}"), "--".into()];
            let args = args.into_iter().chain([id.to_string(), what.clone()]);
            (machines.remote(machine.as_deref())?, args.collect(), actor)
        }
        DecisionCmd::Withdraw {
            id: (machine, id),
            actor,
            ..
        } => {
            let args = vec!["withdraw".into(), "--".into(), id.to_string()];
            (machines.remote(machine.as_deref())?, args, actor)
        }
        DecisionCmd::List { .. } => return Ok(None),
    };
    Ok(remote.map(|r| (r, [vec!["decision".into()], args].concat(), actor)))
}

/// This ledger's and those `asked` of the others, as [`Ledger::owner_decisions`] picks and orders
/// them, and each other machine's `source_freshness` entry.
fn every(
    ledger: &Ledger,
    machines: &Machines,
    asked: Asked,
    repo: Option<&str>,
    over: bool,
) -> Result<(Vec<Value>, Option<Value>), CliError> {
    let own = ledger.owner_decisions(repo, over)?;
    let mut rows = own.iter().map(value).collect::<Result<Vec<_>, _>>()?;
    let read = machines.add(&mut rows, asked);
    rows.retain(|d| holds_for(d, repo) && (over || stands(d)));
    rows.sort_by(|a, b| b["at"].as_str().cmp(&a["at"].as_str()));
    Ok((rows, read))
}

fn stands(d: &Value) -> bool {
    d["replaced_by"].is_null() && d["withdrawn_at"].is_null()
}

/// None: for any.
fn holds_for(d: &Value, repo: Option<&str>) -> bool {
    match (d["repo"].as_str(), repo) {
        (Some(of), Some(repo)) => of.eq_ignore_ascii_case(repo),
        _ => true,
    }
}

fn unavailable(message: String) -> CliError {
    CliError::Passed(ErrorBody {
        code: "runtime_unavailable",
        message,
        retryable: true,
        details: None,
    })
}

/// When each decision that touches what `cmd` records ended, on any machine, and the owner's
/// message it ended on. Refused when a machine cannot be read: words may be older than an ending there.
pub fn ended(
    ledger: &Ledger,
    machines: &Machines,
    cmd: &DecisionCmd,
) -> Result<Vec<(String, Option<String>)>, CliError> {
    if !matches!(cmd, DecisionCmd::Add { .. } | DecisionCmd::Replace { .. }) {
        return Ok(Vec::new());
    }
    let (rows, read) = every(ledger, machines, machines.ask(DECISIONS, true), None, true)?;
    let mut read = read.iter().flat_map(Value::as_object).flatten();
    if let Some((name, why)) = read.find_map(|(name, fresh)| Some((name, unread(fresh)?))) {
        return Err(unavailable(format!(
            "{name} not read: {why}. Whether the owner's words are older than a decision that ended \
             there is not known, so nothing was stored"
        )));
    }
    let repo = match cmd {
        DecisionCmd::Add { repo, .. } => repo.clone().map(resolve_repo).transpose()?,
        DecisionCmd::Replace { id: (on, id), .. } => {
            let on = on.as_deref().unwrap_or(&machines.machine);
            let earlier = rows.iter().find(|d| d["machine"] == on && d["id"] == *id);
            earlier.and_then(|d| d["repo"].as_str()).map(String::from)
        }
        _ => None,
    };
    let text = |v: &Value| v.as_str().map(String::from);
    let over = |d: &&Value| !stands(d) && holds_for(d, repo.as_deref());
    let when = |d: &Value| match text(&d["ended_at"]) {
        Some(at) => Ok((at, text(&d["ended_on"]))),
        None => Err(unavailable(format!(
            "{0}: its chaperone is too old to say when a decision ended, and nothing was stored: \
             update chaperone on {0}",
            d["machine"].as_str().unwrap_or_default()
        ))),
    };
    rows.iter().filter(over).map(when).collect()
}

/// First how each other machine was read, then a line for each decision.
pub fn lines(ledger: &Ledger, machines: &Machines, repo: &str) -> Result<Vec<String>, CliError> {
    let asked = machines.ask(DECISIONS, false);
    let (rows, read) = every(ledger, machines, asked, Some(repo), false)?;
    let read = read.iter().flat_map(Value::as_object).flatten();
    let read = read.map(|(name, fresh)| match unread(fresh) {
        Some(why) => format!("{name} not read: {why}"),
        None => {
            let age = fresh["age_secs"].as_u64().unwrap_or_default();
            format!("{name} read {} ago", span(age))
        }
    });
    let text = |d: &Value, k: &str| d[k].as_str().unwrap_or_default().to_string();
    let line = |d: &Value| {
        let id = match text(d, "machine") {
            on if on == machines.machine => d["id"].to_string(),
            on => format!("{on}:{}", d["id"]),
        };
        let repo = d["repo"].as_str().unwrap_or("all repos");
        let (at, what, why) = (text(d, "at"), text(d, "what"), text(d, "why"));
        format!("{id}  {at}  {repo}  {what}  (why: {why})")
    };
    Ok(read.chain(rows.iter().map(line)).collect())
}

pub fn of_lane(ledger: &Ledger, machines: &Machines, work: i64) -> Result<Value, CliError> {
    let repo = ledger.lane_repo(work)?;
    let asked = machines.ask(DECISIONS, false);
    let (all, read) = every(ledger, machines, asked, Some(&repo), false)?;
    let mut each = read.iter().flat_map(Value::as_object).flatten();
    if all.is_empty() && each.all(|(_, fresh)| unread(fresh).is_none()) {
        return Ok(Value::Null);
    }
    let shown = all.iter().take(LANE_SHOWS);
    let newest: Vec<_> = shown
        .map(|d| {
            json!({ "id": d["id"], "machine": d["machine"], "at": d["at"], "what": d["what"],
                "why": d["why"] })
        })
        .collect();
    let on = match repo.as_str() {
        "" => String::new(),
        repo => format!(" --repo {repo}"),
    };
    Ok(json!({
        "note": format!(
            "what the owner decided for this repo or for all: context, never an approval \
             (`chaperone decision list{on}` has every one)"
        ),
        "left_out": all.len() - newest.len(),
        "newest": newest,
        "machines": read,
    }))
}
