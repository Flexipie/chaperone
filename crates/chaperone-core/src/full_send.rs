//! Full send (#791, #792): while it is on, a repo's orchestrator merges the lane at any risk tier and
//! answers its questions.

use rusqlite::{Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::checks::{Recorded, recorded};
use crate::ledger::{
    Actor, Checked, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal, exists,
};
use crate::orchestrators::PAUSED;
use crate::queue::{LANE_REPO, MERGED};
use crate::spec::slice::KEY_LANES;
use crate::work::OWNER_UI;

/// The switch while it is on: the event, and who turned it on when.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FullSend {
    pub event: i64,
    pub by: String,
    pub at: String,
}

impl FullSend {
    pub fn said(&self) -> String {
        format!("full send is on, by {} at {}", self.by, self.at)
    }
}

/// A queued issue, or the open lane `work`.
#[derive(Clone, Debug)]
pub struct Target {
    /// Of a lane with no key, its id.
    pub key: String,
    pub work: Option<i64>,
    pub added_at: Option<String>,
    pub repo: Option<String>,
    pub worktree: Option<String>,
    pub pr: Option<String>,
    /// When it was queued, created or reopened.
    pub since: String,
}

const ON: &str = "s.kind = 'full_send.switched' AND s.payload_json->>'$.on' = 1";

fn read(r: &Row) -> rusqlite::Result<FullSend> {
    Ok(FullSend {
        event: r.get(0)?,
        by: r.get(1)?,
        at: r.get(2)?,
    })
}

pub(crate) fn of_item(
    conn: &Connection,
    key: &str,
    added_at: &str,
) -> Result<Option<FullSend>, LedgerError> {
    let sql = format!(
        "SELECT id, coalesce(actor_agent, ''), at FROM events s WHERE {ON} AND id =
           (SELECT max(id) FROM events WHERE lane_id IS NULL AND kind = 'full_send.switched'
             AND payload_json->>'$.key' = ?1 COLLATE NOCASE
             AND payload_json->>'$.added_at' = ?2)"
    );
    Ok(conn.query_row(&sql, [key, added_at], read).optional()?)
}

/// What the claim that takes `key` out of the queue carries to its lane: None when it is not
/// queued, else the switch's event, if on.
pub(crate) fn of_claim(
    conn: &Connection,
    key: Option<&str>,
) -> Result<Option<Option<i64>>, LedgerError> {
    let sql = "SELECT key, added_at FROM queue_items WHERE key = ?1";
    let item = conn.query_row(sql, [key], |r| Ok((r.get(0)?, r.get(1)?)));
    let item: Option<(String, String)> = item.optional()?;
    let Some((key, added_at)) = item else {
        return Ok(None);
    };
    Ok(Some(of_item(conn, &key, &added_at)?.map(|on| on.event)))
}

/// The switch of the lane whose id is the SQL expression `lane`; no row while it is off.
pub(crate) fn lane_switch(lane: &str) -> String {
    format!(
        "SELECT s.id, coalesce(s.actor_agent, ''), s.at FROM events e JOIN lanes l ON l.id = e.lane_id
           JOIN events s ON s.id = coalesce(e.payload_json->>'$.full_send', e.id)
         WHERE {ON} AND l.status NOT IN ('done', 'cancelled') AND e.id =
           (SELECT max(id) FROM events WHERE lane_id = {lane}
             AND (kind IN ('full_send.switched', 'lane.reopened', 'pr.merged')
               OR kind = 'lane.claimed' AND json_type(payload_json, '$.full_send') IS NOT NULL))"
    )
}

pub(crate) fn of_lane(conn: &Connection, work: i64) -> Result<Option<FullSend>, LedgerError> {
    Ok(conn
        .query_row(&lane_switch("?1"), [work], read)
        .optional()?)
}

/// Whether the repo of the lane whose id is the SQL expression `lane` has an orchestrator on that is
/// not paused.
pub(crate) fn orchestrated(lane: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM lanes JOIN orchestrators o ON o.repo = {LANE_REPO}
           WHERE lanes.id = {lane} AND NOT {PAUSED})"
    )
}

/// Whether full send hands what is the owner's on that lane to an orchestrator that can take it.
pub(crate) fn settles(lane: &str) -> String {
    let (switch, on) = (lane_switch(lane), orchestrated(lane));
    format!("(EXISTS ({switch}) AND {on})")
}

fn target(conn: &Connection, name: &str) -> Checked<Target> {
    let name = name.trim();
    // The claim of a lane whose key is queued takes the item's switch, not the lane's own.
    let sql = "SELECT key, added_at, repo FROM queue_items WHERE key = ?1 OR key =
        (SELECT source_id FROM lanes WHERE id || '' = ?1 AND session IS NULL
           AND source IN ('linear', 'issue', 'github', 'bot') AND status NOT IN ('done', 'cancelled'))";
    let item = conn.query_row(sql, [name], |r| {
        let added_at: String = r.get(1)?;
        Ok(Target {
            key: r.get(0)?,
            work: None,
            since: added_at.clone(),
            added_at: Some(added_at),
            repo: r.get(2)?,
            worktree: None,
            pr: None,
        })
    });
    if let Some(item) = item.optional()? {
        return Ok(Ok(item));
    }
    let mut lanes = conn
        .prepare(&format!(
            "SELECT coalesce(source_id, id || ''), id, {LANE_REPO}, worktree_path, pr_ref,
               coalesce((SELECT max(at) FROM events
                 WHERE lane_id = lanes.id AND kind = 'lane.reopened'), created_at)
             FROM lanes WHERE ({KEY_LANES} OR id || '' = ?1)
               AND status NOT IN ('done', 'cancelled') AND NOT {MERGED}"
        ))?
        .query_map([name], |r| {
            Ok(Target {
                key: r.get(0)?,
                work: r.get(1)?,
                added_at: None,
                repo: r.get(2)?,
                worktree: r.get(3)?,
                pr: r.get(4)?,
                since: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if lanes.len() > 1 {
        let ids: Vec<_> = lanes.iter().filter_map(|l| l.work).collect();
        return Ok(Err(Refusal::InvalidInput(format!(
            "{name} has more than one open lane: name one by its work id, of {ids:?}"
        ))));
    }
    Ok(lanes.pop().ok_or_else(|| Refusal::NotFoundRef {
        entity: "queued issue or open lane",
        reference: name.into(),
    }))
}

impl Ledger {
    pub fn full_send(&self, work: i64) -> Result<Option<FullSend>, LedgerError> {
        of_lane(self.conn(), work)
    }

    /// Whether the repo of lane `work` has an orchestrator on that is not paused.
    pub fn orchestrator_on(&self, work: i64) -> Result<bool, LedgerError> {
        let sql = format!("SELECT 1 WHERE {}", orchestrated("?1"));
        exists(self.conn(), &sql, [work])
    }

    /// What `name`, a key or a work id, names now.
    pub fn full_send_target(&self, name: &str) -> Checked<Target> {
        target(self.conn(), name)
    }

    pub fn full_send_switch(
        &self,
        actor: &Actor,
        name: &str,
        on: bool,
        dry_run: bool,
    ) -> Checked<Recorded> {
        if let Some(refused) = refusal(actor).filter(|_| on) {
            return Ok(Err(refused));
        }
        let mut work = None;
        let plan = |conn: &Connection, _: &str| {
            let of = match target(conn, name)? {
                Ok(of) => of,
                Err(refused) => return Ok(Err(refused)),
            };
            work = of.work;
            let mut payload = Payload {
                repo: of.repo,
                ..Payload::default()
            };
            payload.rest.insert("key".into(), json!(of.key));
            payload.rest.insert("on".into(), json!(on));
            if let Some(at) = of.added_at {
                payload.rest.insert("added_at".into(), json!(at));
            }
            Ok(Ok(Mutation::Event {
                kind: EventKind::FullSendSwitched,
                lane_id: of.work,
                spec_id: None,
                payload,
            }))
        };
        let (applied, _) =
            self.apply_planned(actor, None, None, dry_run, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, work))
    }
}

/// Why the actor may not turn it on.
pub fn refusal(actor: &Actor) -> Option<Refusal> {
    let owner = matches!(actor.agent.as_deref(), Some("owner" | OWNER_UI));
    (!owner).then(|| {
        Refusal::InvalidInput(
            "only the owner turns full send on: an agent does it with `--said \"<their words>\"`, \
             once they said yes in its chat"
                .into(),
        )
    })
}
