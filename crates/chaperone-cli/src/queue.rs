//! `chaperone queue ...`: runs a parsed command against the ledger's queue.

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::child::{self, Failed};
use chaperone_core::ledger::{Actor, Ledger, lock_queue};
use chaperone_core::queue::{QueueAdd, QueueItem, Spawned};
use chaperone_core::work::repo_slug_ok;
use serde_json::{Value, json};

use crate::checks::refuse;
use crate::cli::QueueCmd;
use crate::lanes::in_repo;
use crate::machines::{Machines, QUEUE, argv};
use crate::orchestrate;
use crate::output::{CliError, ErrorBody, Meta, Outcome};
use crate::work::{items, one, resolve_repo, sweep_due, sweep_merged, value};

const SPAWN_TIMEOUT: Duration = Duration::from_secs(600);
/// `spawn`'s exit code when it cannot start any lane now: no plan has enough left.
const NOTHING_CAN_START: i32 = 3;

pub fn run(
    ledger: &Ledger,
    db: &Path,
    machines: &Machines,
    machine: Option<String>,
    mut cmd: QueueCmd,
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    let on = machine.as_deref();
    let remote = machines.remote(on)?;
    let checkout = match &cmd {
        QueueCmd::Add {
            repo: Some(repo), ..
        } if !repo_slug_ok(repo) => std::fs::canonicalize(repo).ok(),
        _ => None,
    };
    if let QueueCmd::Add { repo, .. } | QueueCmd::Limit { repo, .. } = &mut cmd {
        if remote.is_some() {
            in_repo(repo.as_deref())?;
        }
        *repo = repo.take().map(resolve_repo).transpose()?;
    }
    if let QueueCmd::Add { key, repo, .. } = &cmd {
        let own = key.trim().split_once('#').map(|(repo, _)| repo);
        if let Some(repo) = repo.as_deref().or(own) {
            machines.may_run(repo, on)?;
        }
    }
    let mut dry = |dry_run: bool| {
        if dry_run {
            meta.dry_run = Some(true);
        }
        dry_run
    };
    if let (Some(remote), false) = (remote, matches!(cmd, QueueCmd::List { .. })) {
        if let QueueCmd::Run { .. } = cmd {
            return Err(refuse("each machine's own timer runs its queue".into()));
        }
        let args = argv();
        dry(args.iter().any(|a| a == "--dry-run"));
        let done = remote.write(&args)?;
        let _ = machines.refresh(QUEUE);
        return Ok(Outcome::One(done));
    }
    match cmd {
        QueueCmd::Add {
            key,
            repo,
            label,
            after,
            agent,
            orchestrator,
            dry_run,
            actor,
        } => {
            let add = QueueAdd {
                key,
                repo,
                label,
                agent,
                after,
            };
            let dry_run = dry(dry_run);
            let added = value(ledger.queue_add(&actor.resolve(), &add, dry_run)??)?;
            if let (Some(repo), false) = (added["payload"]["repo"].as_str(), dry_run) {
                let checkout = checkout.as_deref();
                let _ = orchestrate::open_for_queue(ledger, db, repo, checkout, orchestrator);
            }
            Ok(Outcome::One(added))
        }
        QueueCmd::List { live } => {
            let others = machines.ask(QUEUE, live);
            let mut rows = rows(ledger)?;
            let read = machines.add(&mut rows, others);
            rows.retain(|r| on.is_none_or(|on| r["machine"] == on));
            meta.source_freshness = read.map(|m| json!({ "machines": m }));
            items(rows)
        }
        QueueCmd::Next => {
            let queue = ledger.queue()?;
            let start: Vec<_> = queue.items.iter().filter(|i| i.waiting.is_none()).collect();
            one(json!({
                "start": start, "running": queue.running, "limits": queue.limits,
                "repos": queue.repos, "paused": queue.paused, "stopped": queue.stopped,
                "stops": queue.stops, "orchestrators_off": ledger.orchestrators_off()?,
            }))
        }
        QueueCmd::Run { actor } => {
            let actor = match actor.resolve() {
                // The timer's.
                Actor {
                    agent: None,
                    session: None,
                } => Actor {
                    agent: Some("queue".into()),
                    session: Some("run".into()),
                },
                actor => actor,
            };
            let swept = sweep_due(db).and_then(|due| match due {
                true => sweep_merged(ledger, &actor, "chaperone queue run"),
                false => Ok(Value::Null),
            });
            let merges = match swept {
                Ok(swept) => swept,
                Err(e) => json!({ "error": ErrorBody::from_cli(&e).message }),
            };
            let orchestrators = match orchestrate::tend(ledger, db, &actor, None) {
                Ok(rows) => json!(rows),
                Err(e) => json!({ "error": ErrorBody::from_cli(&e).message }),
            };
            start_all(ledger, db, &actor, merges, orchestrators)
        }
        QueueCmd::On {
            checkout,
            ready,
            dry_run,
            actor,
        } => {
            let path = std::fs::canonicalize(&checkout)
                .map_err(|e| refuse(format!("{}: {e}", checkout.display())))?;
            let path = path.to_string_lossy();
            let repo = resolve_repo(path.to_string())?;
            one(ledger.queue_on(&actor.resolve(), repo, &path, ready, dry(dry_run))??)
        }
        QueueCmd::Off {
            repo,
            dry_run,
            actor,
        } => {
            let repo = Some(resolve_repo(repo)?);
            one(ledger.queue_switch(&actor.resolve(), repo, false, dry(dry_run))??)
        }
        QueueCmd::Pause { dry_run, actor } => {
            one(ledger.queue_switch(&actor.resolve(), None, false, dry(dry_run))??)
        }
        QueueCmd::Resume { dry_run, actor } => {
            one(ledger.queue_switch(&actor.resolve(), None, true, dry(dry_run))??)
        }
        QueueCmd::Move {
            key,
            before,
            last: _,
            dry_run,
            actor,
        } => one(ledger.queue_move(&actor.resolve(), &key, before.as_deref(), dry(dry_run))??),
        QueueCmd::Remove {
            key,
            dry_run,
            actor,
        } => one(ledger.queue_remove(&actor.resolve(), &key, dry(dry_run))??),
        QueueCmd::Limit {
            lanes,
            repo,
            dry_run,
            actor,
        } => one(ledger.queue_limit(&actor.resolve(), repo, lanes, dry(dry_run))??),
    }
}

/// This ledger's items, as `queue list` prints them.
pub fn rows(ledger: &Ledger) -> Result<Vec<Value>, CliError> {
    ledger.queue()?.items.into_iter().map(value).collect()
}

/// Starts what may start, each item at most once, and reads the queue again
/// before each: a start takes long enough for it to change.
fn start_all(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    merges: Value,
    orchestrators: Value,
) -> Result<Outcome, CliError> {
    let _held = lock_queue(db)??;
    let (mut started, mut failed) = (Vec::new(), Vec::new());
    let mut tried = HashSet::new();
    let stopped = loop {
        let queue = ledger.queue()?;
        let next = |i: &&QueueItem| i.waiting.is_none() && !tried.contains(&i.key);
        let Some(item) = queue.items.iter().find(next) else {
            break None;
        };
        tried.insert(item.key.clone());
        let repo = &queue.repos[&item.repo.to_lowercase()];
        let room = format!(
            "next in the queue, with {} of {} lanes running",
            queue.running.len(),
            queue.limits.machine.unwrap_or_default()
        );
        let spawned = match spawn(item, &repo.path, &room) {
            Ok(spawned) => spawned,
            Err(why) => {
                if !queue.stopped.is_some_and(|told| same_reason(&told, &why)) {
                    ledger.queue_stop(actor, &why)??;
                }
                break Some(why);
            }
        };
        let row = match ledger.queue_start(actor, item, spawned)? {
            Ok(row) => row,
            Err(refused) => {
                failed.push(json!({ "key": item.key, "why": refused.to_string() }));
                continue;
            }
        };
        let row = json!(row);
        let (kind, row) = (row["kind"].clone(), row["payload"].clone());
        if kind == "queue.started" {
            started.push(row);
            continue;
        }
        failed.push(row);
    };
    one(json!({
        "started": started, "failed": failed, "stopped": stopped, "merges": merges,
        "orchestrators": orchestrators,
    }))
}

/// Runs `spawn` for `item`. An error is why no item can start now.
fn spawn(item: &QueueItem, checkout: &str, room: &str) -> Result<Spawned, String> {
    let mut cmd = Command::new("spawn");
    cmd.args(["--repo", checkout, "--no-focus"]);
    for (flag, value) in [("--agent", &item.agent), ("--spec", &item.spec)] {
        if let Some(value) = value {
            cmd.args([flag, value]);
        }
    }
    cmd.arg(&item.key).current_dir(std::env::temp_dir());
    let done = match child::run(&mut cmd, Instant::now() + SPAWN_TIMEOUT, 1 << 20) {
        Ok(done) => done,
        Err(Failed::Spawn(e)) => return Err(format!("spawn did not start: {e}")),
        Err(Failed::TimedOut) => {
            let secs = SPAWN_TIMEOUT.as_secs();
            return Ok(Spawned::Failed(format!("spawn: no answer in {secs}s")));
        }
        Err(Failed::Wait(e)) => return Ok(Spawned::Failed(format!("spawn: {e}"))),
    };
    if !done.status.success() {
        let why = match last_line(&done.err) {
            line if line.is_empty() => format!("spawn: {}", done.status),
            line => line,
        };
        return if done.status.code() == Some(NOTHING_CAN_START) {
            Err(why)
        } else {
            Ok(Spawned::Failed(why))
        };
    }
    let said: Value = serde_json::from_str(&last_line(&done.out)).unwrap_or_default();
    Ok(match said["status"].as_str() {
        Some("started") => {
            let plan = said["why"].as_str().map(|w| format!("; plan: {w}"));
            Spawned::Started(format!("{room}{}", plan.unwrap_or_default()))
        }
        status => Spawned::Nothing(format!(
            "spawn started no lane: it said {}",
            status.unwrap_or("nothing")
        )),
    })
}

fn last_line(out: &[u8]) -> String {
    let text = String::from_utf8_lossy(out);
    let line = text.lines().rev().find(|l| !l.trim().is_empty());
    line.unwrap_or_default().trim().to_string()
}

/// Whether two reasons differ only in their numbers: what a plan has left
/// changes with each reading.
fn same_reason(a: &str, b: &str) -> bool {
    let words = |s: &str| s.replace(|c: char| c.is_ascii_digit(), "");
    words(a) == words(b)
}
