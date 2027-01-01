//! The bots Chaperone ships, their runs and what became of the PRs (docs/bots.md).

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::Path;

use chaperone_core::bots::{self, BOTS, Bot, BotRun};
use chaperone_core::git;
use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::queue::Level;
use chaperone_core::work::{pr_ref_ok, repo_slug_ok};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::checks::refuse;
use crate::cli::{BotArgs, BotsCmd};
use crate::issues::profile;
use crate::lanes::{SHARED_SECS, in_repo, pulls};
use crate::machines::{self, Machines, unread};
use crate::merge::from_another;
use crate::numbers;
use crate::output::{CliError, ErrorBody, Meta, Outcome};
use crate::private;
use crate::update::fetched;
use crate::work::{items, resolve_repo};
use crate::worktree::REPO_PROFILE;

const MAX_RUNS: usize = 10;

/// What switches a bot on in a repo.
#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Setting {
    every_days: NonZeroU16,
    token_limit: NonZeroU32,
    /// The repo's profile has it on, whoever's values these are: then it is on on every machine.
    #[serde(skip)]
    in_profile: bool,
}

/// By the bot's id.
type Settings = BTreeMap<String, Setting>;

/// The bots on in `repo`: by the profile on its base branch, and by the owner's bots.toml, which wins.
fn settings(machines: &Machines, repo: &str, checkout: &str) -> Result<Settings, String> {
    let table = profile(repo, Some(checkout))?.remove("bots");
    let mut on = shipped(table, &format!("[bots] in {REPO_PROFILE} of {repo}"))?;
    on.values_mut().for_each(|set| set.in_profile = true);
    let file = machines.beside("bots.toml");
    let bad = |why: &str| format!("{}: {why}", file.display());
    let text = match std::fs::read_to_string(&file) {
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        read => read.map_err(|e| bad(&e.to_string()))?,
    };
    let repos: toml::Table = toml::from_str(&text).map_err(|e| bad(e.message()))?;
    for (name, table) in repos {
        if !repo_slug_ok(&name) {
            return Err(bad(&format!("{name:?} is no repo, owner/name")));
        }
        let own = shipped(Some(table), &bad(&format!("[{name:?}]")))?;
        if name.eq_ignore_ascii_case(repo) {
            for (id, mut set) in own {
                set.in_profile = on.get(&id).is_some_and(|set| set.in_profile);
                on.insert(id, set);
            }
        }
    }
    Ok(on)
}

fn shipped(table: Option<toml::Value>, at: &str) -> Result<Settings, String> {
    let on = table.map(toml::Value::try_into::<Settings>).transpose();
    let on = on.map_err(|e| format!("{at}: {}", e.message()))?;
    let on = on.unwrap_or_default();
    match on.keys().find(|id| BOTS.iter().all(|b| b.id != **id)) {
        Some(id) => Err(format!("{at}: this chaperone ships no bot {id:?}")),
        None => Ok(on),
    }
}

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
        BotsCmd::Numbers { days, scan_reverts } => {
            return numbers::run(ledger, machines, days, scan_reverts);
        }
        BotsCmd::Take => return numbers::take(machines),
        BotsCmd::Send => return numbers::send(ledger, machines),
        BotsCmd::Propose { title, file, .. } => {
            return private::propose(ledger, machines, &title, &file);
        }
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
            let mut repos = ledger.bot_repos()?.into_iter();
            let on = repos.find(|(r, _)| r.eq_ignore_ascii_case(&repo));
            let on = on.map(|(repo, path)| settings(machines, &repo, &path));
            let on = on.transpose().map_err(|why| {
                refuse(format!(
                    "no run was queued: its token limit could not be read: {why}"
                ))
            })?;
            let on = on.unwrap_or_default();
            let limit = on.get(bot.id).map(|s| s.token_limit.get().into());
            let queued = json!(ledger.queue_bot(&actor, bot, &repo, limit)??);
            done["token_limit"] = json!(limit);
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
    let (mut rows, fresh) = all(ledger, machines, live)?;
    rows.retain(|r| on.is_none_or(|on| r["machine"] == on));
    meta.source_freshness = Some(fresh);
    items(rows)
}

/// Every machine's rows, and what was not read.
fn all(ledger: &Ledger, machines: &Machines, live: bool) -> Result<(Vec<Value>, Value), CliError> {
    let others = machines.ask(machines::BOTS, live);
    let mut rows = own(ledger, machines)?;
    let there = machines.add(&mut rows, others);
    let mut fresh = json!({ "machines": there.unwrap_or_else(|| json!({})) });
    if !from_another() {
        became(&mut rows, &mut fresh);
        let on = |r: &Value| r["next_run_at"].is_string();
        let why = |r| on(r).then(|| waits(r, &rows, machines, &fresh["machines"]));
        let why: Vec<_> = rows.iter().map(why).collect();
        for (row, why) in rows.iter_mut().zip(why) {
            row["waits"] = json!(why.flatten());
        }
    }
    Ok((rows, fresh))
}

/// Queues each bot that is due here. A base branch that is not fetched could still have one on that
/// its repo switched off.
pub fn start(ledger: &Ledger, machines: &Machines, actor: &Actor) -> Result<Value, CliError> {
    // What ran before may have pinned the base of one repo, and a pin holds for every repo.
    git::unpin();
    let (mut queued, mut not_read) = (Vec::new(), BTreeMap::new());
    for (repo, path) in ledger.bot_repos()? {
        if let Err(e) = fetched(Path::new(&path)) {
            not_read.insert(repo, ErrorBody::from_cli(&e).message);
        }
    }
    let due = |r: &Value| {
        let at = r["next_run_at"].as_str();
        r["paused"] == false
            && at.is_some_and(|at| ledger.now().is_ok_and(|now| at <= &*now))
            && !not_read.contains_key(text(r, "repo"))
    };
    let rows = own(ledger, machines)?;
    if rows.iter().any(due) {
        let (rows, _) = all(ledger, machines, true)?;
        let here = |r: &&Value| r["machine"] == *machines.machine && r["waits"].is_null();
        for row in rows.iter().filter(here).filter(|r| due(r)) {
            let (bot, limit) = (bots::named(text(row, "id"))?, row["token_limit"].as_i64());
            let run = json!(ledger.queue_bot(actor, bot, text(row, "repo"), limit)??);
            queued.push(run["payload"]["key"].clone());
        }
    }
    let unread = rows.iter().filter(|r| r["unread"].is_string());
    for row in unread {
        let why = || text(row, "unread").into();
        not_read.entry(text(row, "repo").into()).or_insert_with(why);
    }
    Ok(json!({ "queued": queued, "unread": not_read }))
}

fn text<'a>(row: &'a Value, field: &str) -> &'a str {
    row[field].as_str().unwrap_or_default()
}

/// Why the bot of `row` does not start though it is on. Only the machine that connects out knows of
/// another (ADR 0492), so it is the one that leaves the bot to the other.
fn waits(row: &Value, rows: &[Value], machines: &Machines, read: &Value) -> Option<String> {
    let repo = text(row, "repo");
    let same = |r: &&Value| r["id"] == row["id"] && text(r, "repo").eq_ignore_ascii_case(repo);
    if row["machine"] == *machines.machine {
        if let Err(e) = machines.may_run(repo, None) {
            return Some(ErrorBody::from_cli(&e).message);
        }
        let mut others = rows.iter().filter(same);
        // The other may not have fetched yet what this one read of the repo's profile.
        let on = |r: &&Value| {
            r["next_run_at"].is_string()
                || r["unread"].is_string()
                || row["in_profile"] == true && r["auto"] == true
        };
        if let Some(other) = others.find(|r| r["machine"] != row["machine"] && on(r)) {
            let name = text(other, "machine");
            return Some(match other["unread"].as_str() {
                Some(why) => format!("whether {name} runs it is not known: {why}"),
                None => format!("{name} runs it"),
            });
        }
        for (name, read) in read.as_object().into_iter().flatten() {
            if machines.may_run(repo, Some(name)).is_ok()
                && let Some(why) = unread(read)
            {
                return Some(format!("whether {name} runs it is not known: {why}"));
            }
        }
    }
    let runs = rows.iter().filter(same);
    let mut runs = runs.filter_map(|r| r["runs"].as_array()).flatten();
    runs.find_map(not_over)
}

fn not_over(run: &Value) -> Option<String> {
    match (run["opened"].as_str(), run["became"].as_str()) {
        (Some(_), Some("merged" | "closed without a change")) => None,
        (Some(pr), Some(_)) => Some(format!("its PR {pr} is still open")),
        (Some(pr), None) => Some(format!("whether its PR {pr} is still open is not known")),
        // It was cancelled, or did not start.
        (None, _) if run["ok"] == false => None,
        // An older chaperone gives no status.
        (None, _) if matches!(run["status"].as_str(), None | Some("done")) => None,
        (None, _) => {
            let (key, result) = (text(run, "key"), text(run, "result"));
            Some(format!("its run {key} is not over: {result}"))
        }
    }
}

/// A row for each bot in each repo where it can start or ran, or one with no repo.
fn own(ledger: &Ledger, machines: &Machines) -> Result<Vec<Value>, CliError> {
    let runs = ledger.bot_runs()?;
    let auto = ledger.bot_repos()?;
    let on = auto.iter();
    let on = on.map(|(repo, path)| (repo.to_lowercase(), settings(machines, repo, path)));
    let on: BTreeMap<String, Result<Settings, String>> = on.collect();
    let mut rows = Vec::new();
    for bot in BOTS {
        let of = |r: &&BotRun| bots::of_key(&r.key).is_some_and(|id| id == bot.id);
        let named =
            |(repo, _): &(String, String)| (repo.to_lowercase(), (repo.clone(), Vec::new()));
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
        for (name, (repo, runs)) in &repos {
            let mut row = row(bot, Some(repo), paused, runs);
            row["auto"] = json!(on.contains_key(name));
            match on.get(name) {
                Some(Ok(on)) => {
                    if let Some(set) = on.get(bot.id) {
                        let days = set.every_days.get();
                        row["in_profile"] = json!(set.in_profile);
                        row["every_days"] = json!(days);
                        row["token_limit"] = json!(set.token_limit);
                        row["next_run_at"] = json!(ledger.bot_next(bot, repo, days)?);
                    }
                }
                Some(Err(why)) => row["unread"] = json!(why),
                None => {}
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

fn row(bot: &Bot, repo: Option<&str>, paused: bool, runs: &[&BotRun]) -> Value {
    let works = |r: &&&BotRun| {
        let started = r.error.is_none() && r.late.is_none();
        !r.merged && started && matches!(&*r.status, "claimed" | "active")
    };
    let running = runs.iter().find(works);
    let running = running.map(|r| json!({ "since": r.at, "on": r.pr.as_ref().unwrap_or(&r.key) }));
    let runs = runs.iter().take(MAX_RUNS).map(|r| {
        let past = r.tokens.zip(r.token_limit).is_some_and(|(t, l)| t > l);
        let result = match (&r.error, &*r.status) {
            (Some(why), _) => why,
            _ if r.merged => "its PR is merged",
            (_, "queued") => "waits in the queue",
            (_, "review") => "its PR is ready",
            (_, "blocked") => "blocked",
            (_, "cancelled") if past => "stopped past its token limit",
            (_, "cancelled") => r.why_cancelled.as_deref().unwrap_or("cancelled"),
            (_, "done") if r.pr.is_none() => "ended without a PR",
            (_, "done") => "ended",
            _ => r.late.as_deref().unwrap_or("being built"),
        };
        json!({ "at": r.at, "key": r.key, "ok": r.error.is_none() && r.status != "cancelled",
            "result": result, "said": r.said, "opened": r.pr,
            "became": r.merged.then_some("merged"), "status": r.status,
            "tokens": r.tokens, "token_limit": r.token_limit })
    });
    json!({ "id": bot.id, "title": bot.title, "reads_every_repo": bot.reads_every_repo, "repo": repo, "running": running, "paused": paused,
        "auto": false, "in_profile": false, "every_days": null, "token_limit": null, "next_run_at": null, "waits": null, "unread": null,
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
