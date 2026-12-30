//! What the owner has to do after a merge (#864): open until they say it is done or not needed.

use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::checks::{Recorded, check_event, recorded};
use crate::ledger::{Actor, Checked, EventKind, Ledger, LedgerError, Payload, Refusal};
use crate::work::{OWNER_UI, Step, When};

pub const STEP_OUTCOMES: &[&str] = &["done", "not_needed"];

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StepAfter {
    pub work_id: i64,
    pub key: Option<String>,
    pub repo: Option<String>,
    pub title: String,
    pub pr: String,
    pub merged_at: String,
    pub step: String,
    /// `YYYY-MM-DD`.
    pub deadline: Option<String>,
}

impl StepAfter {
    fn is(&self, pr: &str, step: &str) -> bool {
        self.pr.eq_ignore_ascii_case(pr) && one_spaced(&self.step) == one_spaced(step)
    }
}

/// A list shows a step on one line, so a step is the same whatever its line breaks.
pub fn one_spaced(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn answer_key(pr: &str, step: &str) -> String {
    let digest = Sha256::digest(one_spaced(step));
    format!("step:{}:{digest:x}", pr.to_lowercase())
}

/// Of the card each merge had: the ready handoff on the merged commit, as [`crate::card::Card::of`]
/// has it. Without one, the newest card before the merge, which is one merge's, and a cancelled
/// attempt's is none's unless its own PR merges after all.
fn read(conn: &Connection) -> Result<Vec<StepAfter>, LedgerError> {
    let mut stmt = conn.prepare(
        "SELECT l.id, l.source_id, l.repo_slug, l.title, m.payload_json->>'$.pr',
           m.payload_json->>'$.merged_at',
           coalesce((SELECT coalesce(c.payload_json->'$.handoff.brief.steps', '[]') FROM events c
             WHERE c.lane_id = m.lane_id AND c.payload_json->'$.handoff.brief' IS NOT NULL
               AND c.payload_json->>'$.handoff.ready' = 1
               AND c.payload_json->>'$.handoff.status' IS NOT 'done'
               AND instr(m.payload_json->>'$.head_sha', c.payload_json->>'$.handoff.commit') = 1
             ORDER BY c.id DESC LIMIT 1),
           (SELECT coalesce(c.payload_json->'$.words.brief.steps',
                     c.payload_json->'$.handoff.brief.steps') FROM events c
             WHERE c.lane_id = m.lane_id AND c.id < m.id
               AND c.id > coalesce((SELECT max(p.id) FROM events p
                 WHERE p.lane_id = m.lane_id AND p.id < m.id AND (p.kind = 'pr.merged'
                   OR p.kind = 'lane.reopened'
                     AND p.payload_json->>'$.changed.status.from' = 'cancelled'
                     AND NOT EXISTS (SELECT 1 FROM events h
                       WHERE h.lane_id = m.lane_id AND h.id < p.id
                         AND lower(m.payload_json->>'$.pr') IN (
                           lower(h.payload_json->>'$.changed.pr_ref.to'),
                           iif(h.kind = 'pr.opened', lower(h.payload_json->>'$.pr'), NULL))))), 0)
               AND (c.payload_json->'$.words.brief' IS NOT NULL
                 OR c.payload_json->'$.handoff.brief' IS NOT NULL
                   AND c.payload_json->>'$.handoff.ready' = 1
                   AND c.payload_json->>'$.handoff.status' IS NOT 'done')
             ORDER BY c.id DESC LIMIT 1)) AS steps
         FROM events m JOIN lanes l ON l.id = m.lane_id
         WHERE m.kind = 'pr.merged' AND steps IS NOT NULL ORDER BY m.id",
    )?;
    let rows = stmt.query_map([], |r| {
        let step = StepAfter {
            work_id: r.get(0)?,
            key: r.get(1)?,
            repo: r.get(2)?,
            title: r.get(3)?,
            pr: r.get(4)?,
            merged_at: r.get(5)?,
            step: String::new(),
            deadline: None,
        };
        Ok((step, r.get::<_, String>(6)?))
    })?;
    let mut all = Vec::new();
    for row in rows {
        let (of, steps) = row?;
        let steps: Vec<Step> = serde_json::from_str(&steps).map_err(std::io::Error::other)?;
        let after = steps.into_iter().filter(|s| s.when == When::After);
        all.extend(after.map(|s| StepAfter {
            step: s.what,
            deadline: s.deadline,
            ..of.clone()
        }));
    }
    Ok(all)
}

impl Ledger {
    pub fn steps_after_merge(&self) -> Result<Vec<StepAfter>, LedgerError> {
        let sql = "SELECT EXISTS (SELECT 1 FROM events WHERE idempotency_key = ?1)";
        let mut answered = self.conn().prepare(sql)?;
        let mut open = Vec::new();
        for step in read(self.conn())? {
            let key = answer_key(&step.pr, &step.step);
            if !answered.query_row(params![key], |r| r.get(0))? {
                open.push(step);
            }
        }
        Ok(open)
    }

    pub fn step_merged_at(&self, pr: &str, step: &str) -> Result<Option<String>, LedgerError> {
        let found = read(self.conn())?.into_iter().find(|s| s.is(pr, step));
        Ok(found.map(|s| s.merged_at))
    }

    /// The owner's word on a step, `outcome` one of [`STEP_OUTCOMES`]. The first stands.
    pub fn step_answer(
        &self,
        actor: &Actor,
        pr: &str,
        step: &str,
        outcome: &str,
    ) -> Checked<Recorded> {
        if !matches!(actor.agent.as_deref(), Some("owner" | OWNER_UI)) {
            return Ok(Err(Refusal::InvalidInput(
                "only the owner says that a step is done or not needed".into(),
            )));
        }
        let plan = |conn: &Connection, _: &str| {
            let Some(found) = read(conn)?.into_iter().find(|s| s.is(pr, step)) else {
                return Ok(Err(Refusal::NotFoundRef {
                    entity: "step after a merge",
                    reference: format!("\"{}\" of {pr}", one_spaced(step)),
                }));
            };
            let mut payload = Payload::default();
            for (k, v) in [
                ("type", "step"),
                ("by", "owner"),
                ("pr", &found.pr),
                ("what", &found.step),
                ("answer", outcome),
            ] {
                payload.rest.insert(k.into(), json!(v));
            }
            let event = check_event(EventKind::AttentionRecorded, found.work_id, payload);
            Ok(Ok(event))
        };
        let key = answer_key(pr, step);
        let (applied, _) =
            self.apply_planned(actor, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None).and_then(|r| {
            let first = r.payload.rest["answer"].as_str().unwrap_or_default();
            if first == outcome {
                return Ok(r);
            }
            Err(Refusal::Conflict {
                entity: "step",
                message: format!("the owner already said at {} that it is {first}", r.at),
            })
        }))
    }
}
