//! `chaperone queue ...`: runs a parsed command against the ledger's queue.

use chaperone_core::ledger::Ledger;
use chaperone_core::queue::QueueAdd;
use serde_json::json;

use crate::cli::QueueCmd;
use crate::output::{CliError, Meta, Outcome};
use crate::work::{items, one, resolve_repo};

pub fn run(ledger: &Ledger, cmd: QueueCmd, meta: &mut Meta) -> Result<Outcome, CliError> {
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
            one(json!({ "start": start, "running": queue.running, "limits": queue.limits }))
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
