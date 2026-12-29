//! `chaperone decision ...` (#838), and what `brief` and `work get` show of it.

use chaperone_core::cursor::Page;
use chaperone_core::decisions::{Holds, OwnerDecision};
use chaperone_core::ledger::Ledger;
use serde_json::{Value, json};

use crate::cli::DecisionCmd;
use crate::output::{CliError, Outcome};
use crate::work::{one, resolve_repo, value};

const LANE_SHOWS: usize = 10;

pub fn run(ledger: &Ledger, cmd: DecisionCmd) -> Result<Outcome, CliError> {
    let recorded = match cmd {
        DecisionCmd::Add {
            what,
            why,
            repo,
            all_repos: _,
            actor,
        } => {
            let repo = repo.map(resolve_repo).transpose()?;
            let holds = repo.as_deref().map_or(Holds::Everywhere, Holds::Repo);
            ledger.decision_record(&actor.or_owner()?, &what, &why, holds)??
        }
        DecisionCmd::Replace {
            id,
            what,
            why,
            actor,
        } => ledger.decision_record(&actor.or_owner()?, &what, &why, Holds::InPlaceOf(id))??,
        DecisionCmd::Withdraw { id, actor } => {
            ledger.decision_withdraw(&actor.or_owner()?, id)??
        }
        DecisionCmd::List { repo, all } => {
            let repo = repo.map(resolve_repo).transpose()?;
            let items = ledger.owner_decisions(repo.as_deref(), all)?;
            return Ok(Outcome::Page(Page {
                items: items.iter().map(value).collect::<Result<_, _>>()?,
                next_cursor: None,
                has_more: false,
            }));
        }
    };
    one(value(recorded)?)
}

pub fn line(d: &OwnerDecision) -> String {
    let repo = d.repo.as_deref().unwrap_or("all repos");
    format!("{}  {}  {repo}  {}  (why: {})", d.id, d.at, d.what, d.why)
}

pub fn of_lane(ledger: &Ledger, work: i64) -> Result<Value, CliError> {
    let repo = ledger.lane_repo(work)?;
    let all = ledger.owner_decisions(Some(&repo), false)?;
    if all.is_empty() {
        return Ok(Value::Null);
    }
    let shown = all.iter().take(LANE_SHOWS);
    let newest: Vec<_> = shown
        .map(|d| json!({ "id": d.id, "at": d.at, "what": d.what, "why": d.why }))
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
    }))
}
