//! Full send (#791, #792): while it is on, a repo's orchestrator merges the lane at any risk tier,
//! answers its questions and grants its waivers. With it off, that orchestrator settles one thing of
//! the owner's: a fix no review is left to read (#832).

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::checks::{
    COMPLETE_REVIEWS, HIGH_RISK, RECHECK_WAIVER, Recorded, findings_where, pipeline_of, recorded,
};
use crate::ledger::projection::project;
use crate::ledger::{
    Actor, Checked, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal, exists, has_held,
};
use crate::orchestrators::{PAUSED, holds};
use crate::pipeline::Fact;
use crate::queue::{LANE_REPO, MERGED};
use crate::review::{self, HighRisk};
use crate::risk::{Tier, orchestrates, risk_in};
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

/// A fix committed after the last review that could read it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnreadFix {
    /// The kind of review that raised what it fixes.
    pub check: String,
    /// The newest commit the harness measured.
    pub head: String,
    /// The last commit such a review read.
    pub read: String,
    /// What `head` was measured against.
    #[serde(skip)]
    pub base: String,
    /// The file each finding names.
    #[serde(skip)]
    pub paths: Vec<Option<String>>,
}

/// What lets an orchestrator waive or grant what is the owner's.
#[derive(Clone, Debug, PartialEq)]
pub enum Under {
    FullSend(FullSend),
    UnreadFix(UnreadFix),
}

impl Under {
    /// The field of the waiver's event that says so.
    pub(crate) fn field(&self) -> (String, Value) {
        match self {
            Under::FullSend(on) => ("full_send".into(), json!(on)),
            Under::UnreadFix(fix) => (UNREAD_FIX.into(), json!(fix)),
        }
    }
}

pub(crate) const UNREAD_FIX: &str = "unread_fix";

/// What an orchestrator waives or grants on a lane.
#[derive(Clone, Copy, Debug)]
pub enum Waived<'a> {
    /// The check that raised the finding, and its key.
    Finding(i64, &'a str),
    /// The check a limit's waiver is recorded as.
    Limit(&'a str),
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

/// Whether the owner overruled or overturned a waiver of `what` on lane `work`: it is theirs since.
fn taken_back(conn: &Connection, work: i64, what: Waived<'_>) -> Result<bool, LedgerError> {
    let (event, name) = match what {
        Waived::Finding(event, key) => (Some(event), key),
        Waived::Limit(check) => (None, check),
    };
    let sql = "SELECT 1 FROM events a WHERE lane_id = ?1
           AND (kind = 'finding.updated' AND payload_json->>'$.check_event_id' = ?2
               AND payload_json->>'$.finding_key' = ?3 AND payload_json->>'$.status' = 'waived'
             OR kind = 'check.finished' AND ?2 IS NULL AND payload_json->>'$.check' = ?3)
           AND (kind = 'check.finished' AND payload_json->>'$.reason' = 'overturned'
             OR EXISTS (SELECT 1 FROM events o WHERE o.idempotency_key >= 'overruled:' || a.id || ':'
               AND o.idempotency_key < 'overruled:' || a.id || ';')
             OR EXISTS (SELECT 1 FROM events b WHERE b.lane_id = ?1 AND b.id > a.id
               AND b.kind = 'finding.updated' AND b.payload_json->>'$.check_event_id' = ?2
               AND b.payload_json->>'$.finding_key' = ?3
               AND b.payload_json->>'$.status' = 'verified'
               AND coalesce(b.actor_agent, '') != 'orchestrator'))";
    exists(conn, sql, params![work, event, name])
}

/// Whether `actor` may settle `what` on lane `work` for the owner: only the session that holds the
/// repo's orchestrator lease and never held the lane, and not what the owner took back.
fn may_settle(
    conn: &Connection,
    actor: &Actor,
    work: i64,
    what: Waived<'_>,
) -> Result<bool, LedgerError> {
    let Some(session) = actor.session.as_deref() else {
        return Ok(false);
    };
    let holder = matches!(holds(conn, actor, None, work)?, Ok(true));
    Ok(holder && !has_held(conn, work, session)? && !taken_back(conn, work, what)?)
}

/// The switch, when it lets `actor` waive `what` on lane `work`.
fn lets(
    conn: &Connection,
    actor: &Actor,
    work: i64,
    what: Waived<'_>,
) -> Result<Option<FullSend>, LedgerError> {
    match may_settle(conn, actor, work, what)? {
        true => of_lane(conn, work),
        false => Ok(None),
    }
}

/// The commit that may hold the fix of `what`, when no review of its kind read it or is left to, and
/// the repo's orchestrator settles it. Of a recheck, `what` is every finding it would rule on. None
/// too for what stays the owner's, and while the harness's tests or smoke failed there.
fn unread(
    conn: &Connection,
    work: i64,
    what: Waived<'_>,
) -> Result<Option<UnreadFix>, LedgerError> {
    let mut found = findings_where(conn, work, COMPLETE_REVIEWS)?;
    found.retain(|f| f.blocks);
    match what {
        Waived::Finding(event, key) => {
            found.retain(|f| f.check_event_id == event && f.finding_key == key)
        }
        Waived::Limit(check) if check == RECHECK_WAIVER.0 => {}
        Waived::Limit(_) => return Ok(None),
    }
    for f in &found {
        let finding = Waived::Finding(f.check_event_id, &f.finding_key);
        if f.owners() || f.status == "disputed" || taken_back(conn, work, finding)? {
            return Ok(None);
        }
    }
    if found.iter().any(|f| f.check != HIGH_RISK) {
        found.retain(|f| f.check != HIGH_RISK);
    }
    let Some(check) = found.first().map(|f| f.check.clone()) else {
        return Ok(None);
    };
    // One of only the lenses a repo requires read the commit for what it raised itself.
    let raised = found.iter().map(|f| f.check_event_id).max();
    let newest = |check: &str| {
        let sql =
            "SELECT payload_json->>'$.head_sha', coalesce(payload_json->>'$.base', '') FROM events
            WHERE lane_id = ?1 AND kind = 'check.finished' AND payload_json->>'$.check' = ?2
              AND payload_json->>'$.producer.kind' = 'harness'
              AND (?2 = 'diff' OR payload_json->>'$.complete' = 1)
              AND payload_json->>'$.carried_by' IS NOT 'after_review'
              AND (payload_json->>'$.verdict_from' IS NULL OR id = ?3)
            ORDER BY id DESC LIMIT 1";
        conn.query_row(sql, params![work, check, raised], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .optional()
    };
    let (Some((head, base)), Some((read, _))) = (newest("diff")?, newest(&check)?) else {
        return Ok(None);
    };
    let facts = project(conn, work, Some(&head))?;
    let failed = |fact| facts.get(fact) == &Fact::Bool(false);
    if head == read || failed("tests.passed") || failed("smoke.passed") {
        return Ok(None);
    }
    let theirs = risk_in(conn, work, &head)?.orchestrator == Tier::None;
    let sql = format!("SELECT 1 WHERE {}", orchestrated("?1"));
    let plan = pipeline_of(conn, work)?.and_then(|p| review::plan(p).ok());
    let Some(plan) = plan.filter(|_| !theirs) else {
        return Ok(None);
    };
    let left = match check == HIGH_RISK {
        true => HighRisk::on_conn(conn, work, &head)?.rechecks_next(&plan),
        false => !review::spent(conn, work, &plan, Some(&head))?,
    };
    if left || !exists(conn, &sql, [work])? {
        return Ok(None);
    }
    Ok(Some(UnreadFix {
        check,
        head,
        read,
        base,
        paths: found.into_iter().map(|f| f.path).collect(),
    }))
}

/// Whether what lets `actor` waive `what` still does, by what the write itself reads.
fn holds_still(
    conn: &Connection,
    actor: &Actor,
    work: i64,
    what: Waived<'_>,
    under: Option<&Under>,
) -> Result<bool, LedgerError> {
    if let Some(Under::UnreadFix(fix)) = under {
        return Ok(
            may_settle(conn, actor, work, what)? && unread(conn, work, what)?.as_ref() == Some(fix)
        );
    }
    let on = lets(conn, actor, work, what)?.map(Under::FullSend);
    Ok(on.as_ref() == under)
}

/// Whether finding `what` needs no countersign from `actor`; `fix` is the waiver's [`UNREAD_FIX`].
pub(crate) fn countersigned(
    conn: &Connection,
    actor: &Actor,
    work: i64,
    what: Waived<'_>,
    fix: Option<&Value>,
) -> Result<bool, LedgerError> {
    let Some(fix) = fix else {
        return Ok(lets(conn, actor, work, what)?.is_some());
    };
    let now = unread(conn, work, what)?.map(|now| json!(now));
    Ok(may_settle(conn, actor, work, what)? && now.as_ref() == Some(fix))
}

/// Refuses `actor`'s waiver, inside the write, when what lets them is not as it was read: `under`.
pub(crate) fn unchanged(
    conn: &Connection,
    actor: &Actor,
    work: i64,
    what: Waived<'_>,
    under: Option<&Under>,
) -> Checked<()> {
    if holds_still(conn, actor, work, what, under)? {
        return Ok(Ok(()));
    }
    Ok(Err(Refusal::InvalidInput(format!(
        "full send on lane {work}, what its reviews read, or who decides, changed meanwhile: nothing was waived, run it again"
    ))))
}

fn target(conn: &Connection, name: &str) -> Checked<Target> {
    let name = name.trim();
    // The claim of a lane whose key is queued takes the item's switch, not the lane's own.
    let sql = "SELECT key, added_at, repo FROM queue_items WHERE key = ?1 OR key =
        (SELECT source_id FROM lanes WHERE id || '' = ?1 AND session IS NULL
           AND source IN ('linear', 'issue', 'github') AND status NOT IN ('done', 'cancelled'))";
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

    /// The switch that lets `actor` waive `what`, the owner's, on lane `work`.
    pub fn full_send_lets(
        &self,
        actor: &Actor,
        work: i64,
        what: Waived<'_>,
    ) -> Result<Option<Under>, LedgerError> {
        Ok(lets(self.conn(), actor, work, what)?.map(Under::FullSend))
    }

    /// The commit past the last review of `what` on lane `work`, when no review is left to read it
    /// and the repo's orchestrator settles it. The caller checks in git that it has a fix.
    pub fn unread_fix(
        &self,
        work: i64,
        what: Waived<'_>,
    ) -> Result<Option<UnreadFix>, LedgerError> {
        unread(self.conn(), work, what)
    }

    pub fn orchestrator_on(&self, work: i64) -> Result<bool, LedgerError> {
        let sql = format!("SELECT 1 WHERE {}", orchestrated("?1"));
        exists(self.conn(), &sql, [work])
    }

    /// [`Ledger::unread_fix`], when it lets `actor` settle `what`.
    pub fn unread_fix_lets(
        &self,
        actor: &Actor,
        work: i64,
        what: Waived<'_>,
    ) -> Result<Option<UnreadFix>, LedgerError> {
        match may_settle(self.conn(), actor, work, what)? {
            true => self.unread_fix(work, what),
            false => Ok(None),
        }
    }

    /// Whether the owner took back a waiver of `what` on lane `work`.
    pub fn taken_back(&self, work: i64, what: Waived<'_>) -> Result<bool, LedgerError> {
        taken_back(self.conn(), work, what)
    }

    /// Why an orchestrator may not waive `what` on lane `work`, full send or not: the owner took one back.
    pub fn taken_back_refusal(
        &self,
        actor: &Actor,
        by: Option<&str>,
        work: i64,
        what: Waived<'_>,
    ) -> Result<Option<String>, LedgerError> {
        let theirs = orchestrates(actor, by) && self.taken_back(work, what)?;
        Ok(theirs.then(|| {
            format!("the owner took back a waiver of this on lane {work}: it is the owner's now")
        }))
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
