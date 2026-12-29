//! The bots Chaperone ships, their runs and what became of the PRs (docs/bots.md).

use std::collections::BTreeMap;

use chaperone_core::bots::{self, BOTS, Bot, BotRun};
use chaperone_core::ledger::Ledger;
use chaperone_core::queue::Level;
use chaperone_core::work::pr_ref_ok;
use serde_json::{Value, json};

use crate::cli::{BotArgs, BotsCmd};
use crate::lanes::{SHARED_SECS, in_repo, pulls};
use crate::machines::{self, Machines};
use crate::merge::from_another;
use crate::output::{CliError, Meta, Outcome};
use crate::work::{items, resolve_repo};

const MAX_RUNS: usize = 10;

/// `there` is `cmd` as another machine is given it.
pub fn run(
    ledger: &Ledger,
    machines: &Machines,
    on: Option<&str>,
    cmd: BotsCmd,
    there: &[String],
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    let (act, BotArgs { id, actor }, repo) = match cmd {
        BotsCmd::List { live } => return list(ledger, machines, on, live, meta),
        BotsCmd::Run { repo, bot } => ("run", bot, Some(repo)),
        BotsCmd::Pause(bot) => ("pause", bot, None),
        BotsCmd::Resume(bot) => ("resume", bot, None),
    };
    let remote = machines.remote(on)?;
    if remote.is_some() {
        in_repo(repo.as_deref())?;
    }
    let repo = repo.map(resolve_repo).transpose()?;
    if let Some(repo) = &repo {
        machines.may_run(repo, on)?;
    }
    if let Some(remote) = remote {
        let mut done = remote.bot(there)?;
        done["machine"] = json!(on);
        let _ = machines.refresh(machines::BOTS);
        return Ok(Outcome::One(done));
    }
    let (actor, bot) = (actor.or_owner()?, bots::named(&id)?);
    let mut done = json!({ "id": bot.id, "act": act, "machine": machines.machine });
    match repo {
        Some(repo) => {
            let queued = json!(ledger.queue_bot(&actor, bot, &repo)??);
            let level = ledger.levels()?.remove(&repo.to_lowercase());
            done["key"] = queued["payload"]["key"].clone();
            done["will_not_start"] = json!(level.unwrap_or(Level::Off).holds(&repo, None));
        }
        None => drop(ledger.bot_asked(&actor, bot, act)??),
    }
    Ok(Outcome::One(done))
}

fn list(
    ledger: &Ledger,
    machines: &Machines,
    on: Option<&str>,
    live: bool,
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    machines.remote(on)?;
    let others = machines.ask(machines::BOTS, live);
    let mut rows = own(ledger)?;
    let there = machines.add(&mut rows, others);
    rows.retain(|r| on.is_none_or(|on| r["machine"] == on));
    let mut fresh = json!({ "machines": there.unwrap_or_else(|| json!({})) });
    if !from_another() {
        became(&mut rows, &mut fresh);
    }
    meta.source_freshness = Some(fresh);
    items(rows)
}

/// A row for each bot in each repo where it can start or ran, or one with no repo.
fn own(ledger: &Ledger) -> Result<Vec<Value>, CliError> {
    let runs = ledger.bot_runs()?;
    let auto = ledger.bot_repos()?;
    let mut rows = Vec::new();
    for bot in BOTS {
        let of = |r: &&BotRun| bots::of_key(&r.key).is_some_and(|id| id == bot.id);
        let named = |repo: &String| (repo.to_lowercase(), (repo.clone(), Vec::new()));
        let mut repos: BTreeMap<String, (String, Vec<&BotRun>)> = auto.iter().map(named).collect();
        for run in runs.iter().filter(of) {
            let repo = repos.entry(run.repo.to_lowercase());
            let of = repo.or_insert_with(|| (run.repo.clone(), Vec::new()));
            of.1.push(run);
        }
        let paused = ledger.bot_held(bot)?.is_some();
        if repos.is_empty() {
            rows.push(row(bot, None, paused, &[]));
        }
        rows.extend((repos.values()).map(|(repo, runs)| row(bot, Some(repo), paused, runs)));
    }
    Ok(rows)
}

fn row(bot: &Bot, repo: Option<&str>, paused: bool, runs: &[&BotRun]) -> Value {
    let works = |r: &&&BotRun| !r.merged && matches!(&*r.status, "claimed" | "active");
    let running = runs.iter().find(works);
    let running = running.map(|r| json!({ "since": r.at, "on": r.pr.as_ref().unwrap_or(&r.key) }));
    let runs = runs.iter().take(MAX_RUNS).map(|r| {
        let result = match (&r.error, &*r.status) {
            (Some(why), _) => why,
            _ if r.merged => "its PR is merged",
            (_, "queued") => "waits in the queue",
            (_, "review") => "its PR is ready",
            (_, "blocked") => "blocked",
            (_, "cancelled") => "cancelled",
            (_, "done") if r.pr.is_none() => "ended without a PR",
            (_, "done") => "ended",
            _ => "being built",
        };
        json!({ "at": r.at, "key": r.key, "ok": r.error.is_none() && r.status != "cancelled",
            "result": result, "said": r.said, "opened": r.pr,
            "became": r.merged.then_some("merged") })
    });
    json!({ "id": bot.id, "title": bot.title, "repo": repo, "running": running, "paused": paused,
        "runs": runs.collect::<Vec<_>>() })
}

/// What GitHub says of each PR no ledger has as merged.
fn became(rows: &mut [Value], fresh: &mut Value) {
    let runs = rows.iter_mut().filter_map(|b| b["runs"].as_array_mut());
    let open =
        |r: &&mut Value| r["opened"].as_str().is_some_and(pr_ref_ok) && r["became"].is_null();
    let mut runs: Vec<&mut Value> = runs.flatten().filter(open).collect();
    let prs = runs.iter().filter_map(|r| r["opened"].as_str());
    let prs: Vec<String> = prs.map(String::from).collect();
    if prs.is_empty() {
        return;
    }
    let read = pulls(&prs, "state", SHARED_SECS);
    for run in &mut runs {
        let pr = run["opened"].as_str().and_then(|pr| read.get(pr));
        let state = pr.and_then(|pr| pr.as_ref().ok()?["state"].as_str());
        run["became"] = json!(state.map(|state| match state {
            "MERGED" => "merged",
            "OPEN" => "open",
            _ => "closed without a change",
        }));
    }
    let mut unread = read.values().filter_map(|r| r.as_ref().err());
    fresh["github"] = match unread.next() {
        None => json!({ "status": "fresh" }),
        Some(why) => {
            let why = format!("{} not read, the first: {why}", unread.count() + 1);
            json!({ "status": "error", "error": why })
        }
    };
}
