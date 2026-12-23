//! The work queue: one ordered list of issues from every repo, and how many
//! lanes may run at once. An item leaves when a lane of its key is claimed.
//! Nothing here starts a lane.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::checks::{Recorded, one_line, recorded};
use crate::ledger::{
    Actor, Checked, Event, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal,
    check_schema, exists,
};
use crate::spec::slice::KEY_LANES;
use crate::work::{issue_key_ok, pr_ref_ok, repo_refusal, repo_slug_ok};

/// The CLIs a lane may run in (`queue add --agent`).
pub const AGENTS: &[&str] = &["claude", "codex", "cursor"];

#[derive(Clone, Debug, Default)]
pub struct QueueAdd {
    /// `owner/repo#N`, or a tracker key (`TEAM-123`).
    pub key: String,
    /// Where the lane runs; a GitHub key's own repo when not given.
    pub repo: Option<String>,
    pub label: Option<String>,
    /// One of [`AGENTS`].
    pub agent: Option<String>,
    /// The keys whose work items must be merged or done first.
    pub after: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct QueueItem {
    pub key: String,
    pub repo: String,
    pub label: Option<String>,
    pub agent: Option<String>,
    pub after: Vec<String>,
    pub added_at: String,
    /// Why it may not start now, None when it may.
    pub waiting: Option<String>,
}

/// A lane that counts against the limits: past `queued`, and not merged,
/// done or cancelled.
#[derive(Clone, Debug, Serialize)]
pub struct Running {
    pub work_id: i64,
    pub key: Option<String>,
    pub repo: Option<String>,
    pub status: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Limits {
    /// None: never set, so nothing may start.
    pub machine: Option<u32>,
    /// By `owner/name`, lowercased.
    pub repos: BTreeMap<String, u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Queue {
    /// In queue order.
    pub items: Vec<QueueItem>,
    pub running: Vec<Running>,
    pub limits: Limits,
}

const MERGED: &str = "EXISTS (SELECT 1 FROM events WHERE lane_id = lanes.id AND kind = 'pr.merged'
    AND lower(json_extract(payload_json, '$.pr')) = lower(lanes.pr_ref))";

impl Ledger {
    /// Puts an issue at the end of the queue.
    pub fn queue_add(&self, actor: &Actor, add: &QueueAdd, dry_run: bool) -> Checked<Recorded> {
        let after: Result<Vec<_>, _> = add.after.iter().map(|k| parse_key(k)).collect();
        let (key, after) = match parse_key(&add.key).and_then(|key| Ok((key, after?))) {
            Ok(v) => v,
            Err(r) => return Ok(Err(r)),
        };
        let own = key.split_once('#').map(|(repo, _)| repo.to_string());
        let Some(repo) = add.repo.clone().or(own) else {
            return invalid(format!("{key} names no repo; pass --repo <owner/name>"));
        };
        let fields = json!({ "key": key, "label": add.label, "agent": add.agent, "after": after });
        self.queue_write(actor, EventKind::QueueAdded, Some(repo), fields, dry_run)
    }

    /// Moves an item in front of `before`, or to the end.
    pub fn queue_move(
        &self,
        actor: &Actor,
        key: &str,
        before: Option<&str>,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let fields = json!({ "key": key.trim(), "before": before.map(str::trim) });
        self.queue_write(actor, EventKind::QueueMoved, None, fields, dry_run)
    }

    pub fn queue_remove(&self, actor: &Actor, key: &str, dry_run: bool) -> Checked<Recorded> {
        let fields = json!({ "key": key.trim() });
        self.queue_write(actor, EventKind::QueueRemoved, None, fields, dry_run)
    }

    /// How many lanes may run at once in `repo`, or on the whole machine.
    pub fn queue_limit(
        &self,
        actor: &Actor,
        repo: Option<String>,
        lanes: u32,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let fields = json!({ "lanes": lanes });
        self.queue_write(actor, EventKind::QueueLimited, repo, fields, dry_run)
    }

    fn queue_write(
        &self,
        actor: &Actor,
        kind: EventKind,
        repo: Option<String>,
        fields: Value,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let payload = Payload {
            repo,
            rest: serde_json::from_value(fields).map_err(std::io::Error::other)?,
            ..Payload::default()
        };
        let event = Mutation::Event {
            kind,
            lane_id: None,
            spec_id: None,
            payload,
        };
        let plan = |_: &Connection, _: &str| Ok(Ok(event));
        let (applied, _) =
            self.apply_planned(actor, None, None, dry_run, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }

    /// The queue as of one snapshot. An item that waits does not hold back
    /// those behind it; one that may start counts against the limits for them.
    pub fn queue(&self) -> Result<Queue, LedgerError> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Deferred)?;
        check_schema(&tx)?;
        let mut limits = Limits::default();
        let mut stmt = tx.prepare("SELECT repo, lanes FROM queue_limits ORDER BY repo")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))? {
            match row? {
                (repo, lanes) if repo.is_empty() => limits.machine = Some(lanes),
                (repo, lanes) => drop(limits.repos.insert(repo.to_lowercase(), lanes)),
            }
        }
        let running = tx
            .prepare(&format!(
                "SELECT id, source_id, coalesce(repo_slug, CASE source WHEN 'github'
                   THEN substr(source_id, 1, instr(source_id, '#') - 1) END), status FROM lanes
                 WHERE status NOT IN ('queued', 'done', 'cancelled') AND NOT {MERGED} ORDER BY id"
            ))?
            .query_map([], |r| {
                Ok(Running {
                    work_id: r.get(0)?,
                    key: r.get(1)?,
                    repo: r.get(2)?,
                    status: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut items = tx
            .prepare(
                "SELECT key, repo, label, agent, after_json, added_at FROM queue_items ORDER BY pos",
            )?
            .query_map([], |r| {
                let after: String = r.get(4)?;
                Ok(QueueItem {
                    key: r.get(0)?,
                    repo: r.get(1)?,
                    label: r.get(2)?,
                    agent: r.get(3)?,
                    after: serde_json::from_str(&after).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            4,
                            rusqlite::types::Type::Text,
                            e.into(),
                        )
                    })?,
                    added_at: r.get(5)?,
                    waiting: None,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut total = running.len();
        let mut in_repo: HashMap<String, usize> = HashMap::new();
        for repo in running.iter().filter_map(|r| r.repo.as_ref()) {
            *in_repo.entry(repo.to_lowercase()).or_default() += 1;
        }
        for item in &mut items {
            let here = in_repo.entry(item.repo.to_lowercase()).or_default();
            let mut why = None;
            for key in &item.after {
                why = why.or(uncleared(&tx, key)?.map(|w| format!("after {key}: {w}")));
            }
            let repo_limit = limits.repos.get(&item.repo.to_lowercase());
            item.waiting = why
                .or_else(|| match repo_limit {
                    Some(&n) if *here >= n as usize => {
                        Some(format!("{} is at its limit of {n}", item.repo))
                    }
                    _ => None,
                })
                .or_else(|| match limits.machine {
                    None => Some("no machine limit is set: `chaperone queue limit <n>`".into()),
                    Some(n) if total >= n as usize => {
                        Some(format!("the machine is at its limit of {n}"))
                    }
                    Some(_) => None,
                });
            if item.waiting.is_none() {
                *here += 1;
                total += 1;
            }
        }
        Ok(Queue {
            items,
            running,
            limits,
        })
    }
}

/// Why blocker `key` still holds: it clears once it has a work item and
/// each one that was not cancelled is merged or done.
fn uncleared(conn: &Connection, key: &str) -> Result<Option<String>, LedgerError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id, status, status = 'done' OR {MERGED} FROM lanes
         WHERE {KEY_LANES} ORDER BY id"
    ))?;
    let lanes: Vec<(i64, String, bool)> = stmt
        .query_map([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut live = lanes.iter().filter(|(_, status, _)| status != "cancelled");
    if let Some((id, status, _)) = live.clone().find(|(_, _, cleared)| !cleared) {
        return Ok(Some(format!("work item {id} is {status}")));
    }
    if live.next().is_some() {
        return Ok(None);
    }
    Ok(Some(if queued(conn, key)? {
        "still in the queue".into()
    } else if let Some((id, ..)) = lanes.last() {
        format!("work item {id} was cancelled")
    } else {
        "not in the queue and never started".into()
    }))
}

fn queued(conn: &Connection, key: &str) -> Result<bool, LedgerError> {
    exists(conn, "SELECT 1 FROM queue_items WHERE key = ?1", [key])
}

fn invalid<T>(message: String) -> Checked<T> {
    Ok(Err(Refusal::InvalidInput(message)))
}

/// A tracker key is stored uppercase, as `work create` stores a Linear one.
fn parse_key(raw: &str) -> Result<String, Refusal> {
    let (raw, upper) = (raw.trim(), raw.trim().to_uppercase());
    if pr_ref_ok(raw) {
        return Ok(raw.into());
    }
    if issue_key_ok(&upper) {
        return Ok(upper);
    }
    Err(Refusal::InvalidInput(format!(
        "a queue key is owner/repo#N or TEAM-123, got '{raw}'"
    )))
}

/// The write's checks on a `queue.*` event.
pub(crate) fn guard(conn: &Connection, event: &Event) -> Checked<()> {
    let p = &event.payload;
    let text = |k: &str| p.rest.get(k).and_then(Value::as_str);
    if event.lane_id.is_some() || event.spec_id.is_some() || !p.changed.is_empty() {
        return invalid(format!("{} names no lane or spec", event.kind));
    }
    if let Some(repo) = p.repo.as_deref().filter(|r| !repo_slug_ok(r)) {
        return Ok(Err(repo_refusal(repo)));
    }
    if event.kind == EventKind::QueueLimited {
        if p.rest.get("lanes").and_then(Value::as_u64).is_none() {
            return invalid("queue.limited needs lanes".into());
        }
        return Ok(Ok(()));
    }
    let Some(key) = text("key") else {
        return invalid(format!("{} needs a key", event.kind));
    };
    if event.kind != EventKind::QueueAdded {
        for key in [Some(key), text("before")].into_iter().flatten() {
            if !queued(conn, key)? {
                return Ok(Err(Refusal::NotFoundRef {
                    entity: "queue item",
                    reference: key.into(),
                }));
            }
        }
        return Ok(Ok(()));
    }
    let after = p.rest.get("after").filter(|a| a.is_array());
    let (Some(after), Some(_)) = (after, &p.repo) else {
        return invalid("queue.added needs a repo and the keys it is after".into());
    };
    if text("label").is_some_and(|l| !one_line(l)) {
        return invalid("--label is one non-blank line".into());
    }
    let conflict = |message| {
        Ok(Err(Refusal::Conflict {
            entity: "queue item",
            message,
        }))
    };
    if queued(conn, key)? {
        return conflict(format!("{key} is in the queue already"));
    }
    let open: Option<(i64, String)> = conn
        .query_row(
            &format!(
                "SELECT id, status FROM lanes WHERE {KEY_LANES}
                   AND status NOT IN ('queued', 'done', 'cancelled')"
            ),
            [key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, status)) = open {
        return conflict(format!("{key} is started: work item {id} is {status}"));
    }
    let circular = exists(
        conn,
        "WITH RECURSIVE up(key) AS (
           SELECT value FROM json_each(?2)
           UNION
           SELECT a.value FROM up JOIN queue_items q ON q.key = up.key, json_each(q.after_json) a)
         SELECT 1 FROM up WHERE key = ?1 COLLATE NOCASE",
        params![key, after.to_string()],
    )?;
    if circular {
        return invalid(format!("{key} would wait for itself through --after"));
    }
    Ok(Ok(()))
}

pub(crate) fn fold(conn: &Connection, e: &Event) -> Result<(), LedgerError> {
    let p = &e.payload;
    let text = |k: &str| p.rest.get(k).and_then(Value::as_str);
    let key = text("key");
    match e.kind {
        EventKind::QueueAdded => {
            conn.execute(
                "INSERT INTO queue_items
                 SELECT ?1, coalesce(max(pos), 0) + 1, ?2, ?3, ?4, ?5, ?6 FROM queue_items",
                params![
                    key,
                    p.repo,
                    text("label"),
                    text("agent"),
                    p.rest["after"].to_string(),
                    e.at
                ],
            )?;
        }
        EventKind::QueueMoved => {
            let end = "(SELECT max(pos) + 1 FROM queue_items)";
            let to: i64 = conn.query_row(
                &format!("SELECT coalesce((SELECT pos FROM queue_items WHERE key = ?1), {end})"),
                [text("before")],
                |r| r.get(0),
            )?;
            conn.execute("UPDATE queue_items SET pos = pos + 1 WHERE pos >= ?1", [to])?;
            conn.execute(
                "UPDATE queue_items SET pos = ?2 WHERE key = ?1",
                params![key, to],
            )?;
        }
        EventKind::QueueRemoved => {
            conn.execute("DELETE FROM queue_items WHERE key = ?1", [key])?;
        }
        _ => {
            conn.execute(
                "INSERT INTO queue_limits VALUES (coalesce(?1, ''), ?2, ?3)
                 ON CONFLICT (repo) DO UPDATE SET lanes = excluded.lanes,
                   updated_at = excluded.updated_at",
                params![p.repo, p.rest["lanes"].as_i64(), e.at],
            )?;
        }
    }
    Ok(())
}

/// The repo a queued key's lane runs in.
pub(crate) fn repo_of(conn: &Connection, key: Option<&str>) -> Result<Option<String>, LedgerError> {
    let sql = "SELECT repo FROM queue_items WHERE key = ?1";
    Ok(conn.query_row(sql, [key], |r| r.get(0)).optional()?)
}

/// A lane was claimed: its issue leaves the queue.
pub(crate) fn claimed(conn: &Connection, lane: Option<i64>) -> Result<(), LedgerError> {
    conn.execute(
        "DELETE FROM queue_items WHERE key = (SELECT source_id FROM lanes
           WHERE id = ?1 AND source IN ('linear', 'issue', 'github'))",
        [lane],
    )?;
    Ok(())
}
