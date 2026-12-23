//! `chaperone queue ...`: runs a parsed command against the ledger's queue.

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::child::{self, Failed};
use chaperone_core::ledger::{Actor, Ledger, lock_queue};
use chaperone_core::queue::{QueueAdd, QueueItem, Spawned};
use chaperone_core::work::UpdateInput;
use serde_json::{Value, json};

use crate::checks::refuse;
use crate::cli::QueueCmd;
use crate::output::{CliError, Meta, Outcome};
use crate::work::{items, one, resolve_repo};

const SPAWN_TIMEOUT: Duration = Duration::from_secs(600);
/// `spawn`'s exit code when it cannot start any lane now: no plan has enough left.
const NOTHING_CAN_START: i32 = 3;

pub fn run(
    ledger: &Ledger,
    db: &Path,
    cmd: QueueCmd,
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    let mut dry = |dry_run: bool| {
        if dry_run {
            meta.dry_run = Some(true);
        }
        dry_run
    };
    match cmd {
        QueueCmd::Add {
            key,
            repo,
            label,
            after,
            agent,
            dry_run,
            actor,
        } => {
            let add = QueueAdd {
                key,
                repo: repo.map(resolve_repo).transpose()?,
                label,
                agent,
                after,
            };
            one(ledger.queue_add(&actor.resolve(), &add, dry(dry_run))??)
        }
        QueueCmd::List => items(ledger.queue()?.items),
        QueueCmd::Next => {
            let queue = ledger.queue()?;
            let start: Vec<_> = queue.items.iter().filter(|i| i.waiting.is_none()).collect();
            one(json!({
                "start": start, "running": queue.running, "limits": queue.limits,
                "repos": queue.repos, "paused": queue.paused, "stopped": queue.stopped,
                "stops": queue.stops,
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
            start_all(ledger, db, &actor)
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
        } => {
            let repo = repo.map(resolve_repo).transpose()?;
            one(ledger.queue_limit(&actor.resolve(), repo, lanes, dry(dry_run))??)
        }
    }
}

/// Starts what may start, each item at most once, and reads the queue again
/// before each: a start takes long enough for it to change.
fn start_all(ledger: &Ledger, db: &Path, actor: &Actor) -> Result<Outcome, CliError> {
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
                if queue.stopped.is_none() {
                    ledger.queue_stop(actor, &why)??;
                }
                break Some(why);
            }
        };
        let died = matches!(spawned, Spawned::Failed(_));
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
        if let (true, Some(lane)) = (died, row["work_id"].as_i64()) {
            block(ledger, lane, row["why"].as_str().unwrap_or_default())?;
        }
        failed.push(row);
    };
    one(json!({ "started": started, "failed": failed, "stopped": stopped }))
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

/// `spawn` died after it claimed `lane`: the claim took the item out of the
/// queue, so the lane says it. As its holder, whose lease is live.
fn block(ledger: &Ledger, lane: i64, why: &str) -> Result<(), CliError> {
    let item = ledger.work_get(lane, &ledger.now()?)??;
    let holder = Actor {
        agent: item.agent,
        session: item.session,
    };
    let blocked = UpdateInput {
        status: Some("blocked".into()),
        blocker: Some(format!("its start failed: {why}")),
        ..UpdateInput::default()
    };
    ledger.work_update(&holder, lane, &blocked, None, None, false)??;
    Ok(())
}
