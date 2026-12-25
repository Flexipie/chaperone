//! One orchestrator session per repo (#491): which session may act, what it
//! was told, and what it decided. All of it is in the ledger, so the next
//! session carries on from there.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::checks::{Recorded, one_line, recorded};
use crate::ledger::{
    Actor, Checked, Event, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal, exists,
};
use crate::questions::{ASKED, unanswerable};
use crate::queue::{LANE_REPO, levels, reorder};
use crate::risk::orchestrates;

/// From each prompt. What is still open when it runs out is told again, or
/// to a new session when this one is still busy.
const LEASE_SECS: u32 = 3600;
/// The context, in tokens, past which a session is replaced, until `orchestrate --max-context`.
pub const MAX_CONTEXT: u32 = 150_000;
/// Sessions started in one hour before the next has to wait.
const STARTS: u32 = 3;
/// The term of the partial index `events_orchestrator`, as it has it.
const INDEXED: &str = "kind IN ('orchestrator.started', 'orchestrator.decided')";

/// A repo at [`Level::Watch`](crate::queue::Level::Watch) or above.
#[derive(Clone, Debug, Serialize)]
pub struct Orchestrator {
    pub repo: String,
    pub path: String,
    pub max_context: u32,
    pub session: Option<String>,
    pub lease_expires_at: Option<String>,
    pub woken_at: Option<String>,
    pub told: Vec<String>,
    /// Sessions started in the last hour.
    pub starts: u32,
}

impl Orchestrator {
    pub fn starts_too_often(&self) -> bool {
        self.starts >= STARTS
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Decision {
    pub at: String,
    pub about: String,
    pub why: String,
}

impl Ledger {
    pub fn orchestrators(&self) -> Result<Vec<Orchestrator>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT repo, path, max_context, session, lease_expires_at, woken_at, told_json,
               (SELECT count(*) FROM events WHERE {INDEXED} AND kind = 'orchestrator.started'
                  AND json_extract(payload_json, '$.repo') = orchestrators.repo
                  AND at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hour'))
             FROM orchestrators ORDER BY repo"
        ))?;
        let rows = stmt.query_map([], |r| {
            let told: String = r.get(6)?;
            Ok((
                Orchestrator {
                    repo: r.get(0)?,
                    path: r.get(1)?,
                    max_context: r.get(2)?,
                    session: r.get(3)?,
                    lease_expires_at: r.get(4)?,
                    woken_at: r.get(5)?,
                    told: Vec::new(),
                    starts: r.get(7)?,
                },
                told,
            ))
        })?;
        rows.map(|row| {
            let (row, told) = row?;
            let told = serde_json::from_str(&told).map_err(std::io::Error::other)?;
            Ok(Orchestrator { told, ..row })
        })
        .collect()
    }

    /// The name and checkout `repo` was last switched on with, also when it is off now.
    pub fn last_checkout(&self, repo: &str) -> Result<Option<(String, String)>, LedgerError> {
        let sql = "SELECT json_extract(payload_json, '$.repo') AS name,
                          json_extract(payload_json, '$.path') AS path
             FROM events WHERE kind IN ('queue.switched', 'orchestrator.switched')
               AND path IS NOT NULL AND name = ?1 COLLATE NOCASE ORDER BY id DESC LIMIT 1";
        let found = (self.conn()).query_row(sql, [repo], |r| Ok((r.get(0)?, r.get(1)?)));
        Ok(found.optional()?)
    }

    /// A number `repo` was last switched on with, also when it is off now.
    pub fn last_set(&self, repo: &str, field: &str) -> Result<Option<u32>, LedgerError> {
        let sql = "SELECT json_extract(payload_json, '$.' || ?2) AS was
             FROM events WHERE kind IN ('queue.switched', 'orchestrator.switched')
               AND was IS NOT NULL AND json_extract(payload_json, '$.repo') = ?1 COLLATE NOCASE
             ORDER BY id DESC LIMIT 1";
        let found = (self.conn()).query_row(sql, [repo, field], |r| r.get(0));
        Ok(found.optional()?)
    }

    /// The time one lease before now.
    pub fn orchestrator_lease_ago(&self) -> Result<String, LedgerError> {
        let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-' || ?1 || ' seconds')";
        Ok(self.conn().query_row(sql, [LEASE_SECS], |r| r.get(0))?)
    }

    pub(crate) fn orchestrator_switch(
        &self,
        actor: &Actor,
        repo: &str,
        on: Option<(&str, u32)>,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let fields = switched(on);
        let plan = |_: &Connection, _: &str| {
            repo_event(EventKind::OrchestratorSwitched, repo, fields).map(Ok)
        };
        let (applied, _) =
            self.apply_planned(actor, None, None, dry_run, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }

    /// Refused at off: this never raises a level.
    pub fn orchestrator_keep(
        &self,
        actor: &Actor,
        repo: &str,
        path: &str,
        max_context: u32,
    ) -> Checked<Recorded> {
        let plan = |conn: &Connection, _: &str| {
            if !levels(conn)?.contains_key(&repo.to_lowercase()) {
                return Ok(Err(is_off(repo)));
            }
            let fields = switched(Some((path, max_context)));
            repo_event(EventKind::OrchestratorSwitched, repo, fields).map(Ok)
        };
        let (applied, _) = self.apply_planned(actor, None, None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }

    /// Gives `repo`'s lease to a new session, named in the answer's payload.
    /// Refused unless `replaces` still holds it, so two starts make one.
    pub fn orchestrator_start(
        &self,
        actor: &Actor,
        repo: &str,
        replaces: Option<&str>,
        why: &str,
    ) -> Checked<Recorded> {
        let fields = json!({ "replaces": replaces, "why": why });
        self.orchestrator_write(actor, EventKind::OrchestratorStarted, repo, None, fields)
    }

    /// `session` was prompted, with `told` open: its lease starts again.
    pub fn orchestrator_woken(
        &self,
        actor: &Actor,
        repo: &str,
        session: &str,
        told: &[String],
    ) -> Checked<Recorded> {
        let fields = json!({ "session": session, "told": told });
        self.orchestrator_write(actor, EventKind::OrchestratorWoken, repo, None, fields)
    }

    /// `session` may act no more.
    pub fn orchestrator_end(
        &self,
        actor: &Actor,
        repo: &str,
        session: &str,
        why: &str,
    ) -> Checked<Recorded> {
        let fields = json!({ "session": session, "why": why });
        self.orchestrator_write(actor, EventKind::OrchestratorEnded, repo, None, fields)
    }

    /// The actor's one decision `about` a thing: a second replays the first.
    /// `order` goes first among the repo's queued items, within the places those hold.
    pub fn orchestrator_decide(
        &self,
        actor: &Actor,
        repo: &str,
        about: &str,
        why: &str,
        order: &[String],
    ) -> Checked<Recorded> {
        let fields =
            json!({ "session": actor.session, "about": about, "why": why, "order": order });
        let key = format!("decided:{about}");
        let kind = EventKind::OrchestratorDecided;
        self.orchestrator_write(actor, kind, repo, Some(&key), fields)
    }

    fn orchestrator_write(
        &self,
        actor: &Actor,
        kind: EventKind,
        repo: &str,
        key: Option<&str>,
        mut fields: Value,
    ) -> Checked<Recorded> {
        let plan = |_: &Connection, at: &str| {
            if kind == EventKind::OrchestratorStarted {
                fields["session"] = json!(format!("orchestrator:{at}"));
            }
            repo_event(kind, repo, fields).map(Ok)
        };
        let (applied, _) = self.apply_planned(actor, key, None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }

    /// Whether the actor is the orchestrator of lane `work`'s repo; a refusal
    /// when it acts as one there and another session holds the lease. False
    /// where no orchestrator is switched on.
    pub fn orchestrator_holds(&self, actor: &Actor, by: Option<&str>, work: i64) -> Checked<bool> {
        holds(self.conn(), actor, by, work)
    }

    /// `repo`'s lanes its orchestrator merged in the last three days and has
    /// not said why, as (work id, PR).
    pub fn orchestrator_merges(&self, repo: &str) -> Result<Vec<(i64, String)>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT lanes.id, json_extract(e.payload_json, '$.pr') FROM events e
             JOIN lanes ON lanes.id = e.lane_id
             WHERE e.kind = 'pr.merged' AND e.actor_session LIKE 'orchestrator:%'
               AND json_extract(e.payload_json, '$.merged_at')
                 > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-3 days')
               AND {LANE_REPO} = ?1 COLLATE NOCASE
               AND NOT EXISTS (SELECT 1 FROM events
                 WHERE idempotency_key = 'decided:merged:' || lanes.id || ':'
                   || json_extract(e.payload_json, '$.pr'))"
        ))?;
        let rows = stmt.query_map([repo], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether an orchestrator decided about the thing.
    pub fn orchestrator_decided(&self, about: &str) -> Result<bool, LedgerError> {
        let sql = "SELECT 1 FROM events WHERE idempotency_key = 'decided:' || ?1";
        exists(self.conn(), sql, [about])
    }

    /// `repo`'s newest `limit` decisions, newest first.
    pub fn orchestrator_decisions(
        &self,
        repo: &str,
        limit: usize,
    ) -> Result<Vec<Decision>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT at, json_extract(payload_json, '$.about'), json_extract(payload_json, '$.why')
             FROM events WHERE {INDEXED} AND kind = 'orchestrator.decided'
               AND json_extract(payload_json, '$.repo') = ?1 ORDER BY at DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![repo, limit as i64], |r| {
            Ok(Decision {
                at: r.get(0)?,
                about: r.get(1)?,
                why: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn switched(on: Option<(&str, u32)>) -> Value {
    match on {
        Some((path, max)) => json!({ "on": true, "path": path, "max_context": max }),
        None => json!({ "on": false }),
    }
}

fn repo_event(kind: EventKind, repo: &str, fields: Value) -> Result<Mutation, LedgerError> {
    let payload = Payload {
        repo: Some(repo.into()),
        rest: serde_json::from_value(fields).map_err(std::io::Error::other)?,
        ..Payload::default()
    };
    Ok(Mutation::Event {
        kind,
        lane_id: None,
        spec_id: None,
        payload,
    })
}

pub fn is_off(repo: &str) -> Refusal {
    Refusal::InvalidInput(format!(
        "{repo} is off: `chaperone queue level watch <its checkout>` lets it have an orchestrator"
    ))
}

/// [`Ledger::orchestrator_holds`], inside a write.
pub(crate) fn holds(
    conn: &Connection,
    actor: &Actor,
    by: Option<&str>,
    work: i64,
) -> Checked<bool> {
    if !orchestrates(actor, by) {
        return Ok(Ok(false));
    }
    let sql = format!(
        "SELECT o.repo, o.session FROM lanes JOIN orchestrators o ON o.repo = {LANE_REPO}
         WHERE lanes.id = ?1"
    );
    let row: Option<(String, Option<String>)> = conn
        .query_row(&sql, [work], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((repo, holder)) = row else {
        return Ok(Ok(false));
    };
    Ok(match holder == actor.session {
        true => Ok(true),
        false => Err(held(&repo, holder.as_deref())),
    })
}

fn held(repo: &str, holder: Option<&str>) -> Refusal {
    let holder = match holder {
        Some(session) => format!("session {session} is {repo}'s orchestrator now"),
        None => format!("{repo} has no orchestrator session now"),
    };
    Refusal::Conflict {
        entity: "orchestrator",
        message: format!("{holder}: `chaperone orchestrate --repo {repo}` starts or wakes it"),
    }
}

/// The write's checks on an `orchestrator.*` event.
pub(crate) fn guard(conn: &Connection, event: &Event) -> Checked<()> {
    let p = &event.payload;
    let text = |k: &str| p.rest.get(k).and_then(Value::as_str);
    let invalid = |m: String| Ok(Err(Refusal::InvalidInput(m)));
    let repo = match &p.repo {
        Some(repo) if event.lane_id.is_none() && event.spec_id.is_none() => repo,
        _ => {
            return invalid(format!("{} names a repo and no lane or spec", event.kind));
        }
    };
    if event.kind == EventKind::OrchestratorSwitched {
        return Ok(Ok(()));
    }
    let sql = "SELECT session FROM orchestrators WHERE repo = ?1";
    let row: Option<Option<String>> = conn.query_row(sql, [repo], |r| r.get(0)).optional()?;
    let Some(holder) = row else {
        return Ok(Err(is_off(repo)));
    };
    let claimed = match event.kind {
        EventKind::OrchestratorStarted => text("replaces"),
        _ => text("session"),
    };
    if holder.as_deref() != claimed {
        return Ok(Err(held(repo, holder.as_deref())));
    }
    if event.kind == EventKind::OrchestratorDecided {
        if !text("why").is_some_and(one_line) {
            return invalid("--why is one non-blank line of at most 500 characters".into());
        }
        if let Some(id) = text("about").and_then(|a| a.strip_prefix("question:")) {
            let sql = format!(
                "SELECT json_extract(q.payload_json, '$.note'),
                        json_extract(q.payload_json, '$.recommendation') IS NOT NULL
                 FROM events q WHERE q.id = ?1 AND {ASKED}"
            );
            let asked = conn.query_row(&sql, [id], |r| Ok((r.get(0)?, r.get(1)?)));
            let asked: Option<(Option<String>, bool)> = asked.optional()?;
            if let Some(why) = asked.and_then(|(q, rec)| unanswerable(q.as_deref(), rec)) {
                return invalid(format!(
                    "{why}. Ask the owner anew with `chaperone ask --to owner`, then `chaperone \
                     answer {id}` that you did"
                ));
            }
        }
        for key in order(p) {
            let sql = "SELECT 1 FROM queue_items WHERE key = ?1 AND repo = ?2 COLLATE NOCASE";
            if !exists(conn, sql, params![key, repo])? {
                return Ok(Err(Refusal::NotFoundRef {
                    entity: "queue item of this repo",
                    reference: key.into(),
                }));
            }
        }
    }
    Ok(Ok(()))
}

fn order(p: &Payload) -> Vec<&str> {
    let keys = p.rest.get("order").and_then(Value::as_array);
    keys.into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

pub(crate) fn fold(conn: &Connection, e: &Event) -> Result<(), LedgerError> {
    let p = &e.payload;
    let text = |k: &str| p.rest.get(k).and_then(Value::as_str);
    match e.kind {
        EventKind::OrchestratorSwitched if p.rest["on"] == true => conn.execute(
            "INSERT INTO orchestrators (repo, path, max_context) VALUES (?1, ?2, ?3)
             ON CONFLICT (repo) DO UPDATE SET path = excluded.path,
               max_context = excluded.max_context",
            params![p.repo, text("path"), p.rest["max_context"].as_i64()],
        )?,
        EventKind::OrchestratorSwitched => {
            conn.execute("DELETE FROM orchestrators WHERE repo = ?1", [&p.repo])?
        }
        EventKind::OrchestratorStarted | EventKind::OrchestratorWoken => conn.execute(
            "UPDATE orchestrators SET session = ?2, woken_at = ?3, told_json = ?4,
               lease_expires_at = strftime('%Y-%m-%dT%H:%M:%fZ', ?5, ?6 || ' seconds')
             WHERE repo = ?1",
            params![
                p.repo,
                text("session"),
                (e.kind == EventKind::OrchestratorWoken).then_some(&e.at),
                p.rest.get("told").unwrap_or(&json!([])).to_string(),
                e.at,
                LEASE_SECS
            ],
        )?,
        EventKind::OrchestratorEnded => conn.execute(
            "UPDATE orchestrators SET session = NULL, lease_expires_at = NULL, woken_at = NULL,
               told_json = '[]' WHERE repo = ?1",
            [&p.repo],
        )?,
        _ => {
            reorder(conn, p.repo.as_deref().unwrap_or_default(), &order(p))?;
            0
        }
    };
    Ok(())
}
