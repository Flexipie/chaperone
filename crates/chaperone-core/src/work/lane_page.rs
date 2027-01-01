//! The lane page's ledger data, in one read transaction: the lane's newest
//! handoff and the gates its next gated step requires (the hook's lane
//! context and `merge` read them), and with them its whole story
//! (`chaperone lane`).

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::lanes::first_claim;
use super::merge_page::{MergePage, merge_page};
use super::step::{Progress, now_line, progress};
use super::{Handoff, IS_HANDOFF, WorkItem, get_row, handoff_at};
use crate::backend;
use crate::card::Card;
use crate::checks::{LaneCheck, LaneFinding};
use crate::ledger::{Checked, Evidence, Ledger, LedgerError, Refusal, check_schema};
use crate::pipeline::{Phase, Route, by_id};
use crate::questions::{ASKED, CLOSED, TOLD};
use crate::said::Said;
use crate::spec::slice::KEY_LANES;
use crate::stats::Cohort;

/// The `pr.merged` events of lane `?1`'s current PR: a lane that took
/// another PR after one merged can still merge it.
pub(crate) const CURRENT_PR_MERGED: &str = "FROM events
  WHERE lane_id = ?1 AND kind = 'pr.merged'
    AND lower(json_extract(payload_json, '$.pr'))
        = (SELECT lower(pr_ref) FROM lanes WHERE id = ?1)";

#[derive(Debug, Serialize, Deserialize)]
pub struct LanePage {
    /// The newest handoff, None before the first.
    pub handoff: Option<Handoff>,
    /// None when this binary has no document for the lane's stamp, or the
    /// document no row for its route: unstamped, never "0 of 0 passed".
    pub gates: Option<Gates>,
    /// The merge sha of the newest `pr.merged` of the lane's current PR, None
    /// before it merges.
    pub merged: Option<String>,
    /// When that merge happened.
    pub merged_at: Option<String>,
}

/// Everything the ledger holds on one lane that a person reads.
#[derive(Debug, Serialize, Deserialize)]
pub struct LaneStory {
    pub item: WorkItem,
    /// The other lanes on the same tracker key, newest first, cancelled ones last.
    pub other_lanes: Vec<i64>,
    #[serde(flatten)]
    pub progress: Progress,
    /// When it was first claimed. This and the next two are None in the page of an older chaperone.
    #[serde(default)]
    pub started_at: Option<String>,
    /// The newest time each happened.
    #[serde(default)]
    pub taken_over_at: Option<String>,
    #[serde(default)]
    pub reopened_at: Option<String>,
    /// The newest handoff's that states one, as `decisions` is.
    pub goal: Option<String>,
    /// This and the next two are None or empty in the page of an older chaperone.
    #[serde(default)]
    pub card: Option<Card>,
    /// What it does now, in one plain line.
    #[serde(default)]
    pub now: String,
    /// Its open questions, as `inbox` has them.
    #[serde(default)]
    pub asks: Vec<Value>,
    pub ready: bool,
    /// None for a lane off the board.
    pub ready_reason: Option<String>,
    pub plan: Option<Plan>,
    pub questions: Vec<Question>,
    pub decisions: Vec<String>,
    pub findings: Vec<LaneFinding>,
    pub checks: Vec<LaneCheck>,
    /// Empty when another machine's older binary wrote the page.
    #[serde(default)]
    pub costs: Vec<String>,
    /// `stats`' tokens of the lane, null when it has no usage event.
    pub tokens: Value,
    /// None in the answer of a chaperone from before it.
    #[serde(default)]
    pub merge_page: Option<MergePage>,
    #[serde(flatten)]
    pub page: LanePage,
}

/// The newest plan `check run plan` stored.
#[derive(Debug, Serialize, Deserialize)]
pub struct Plan {
    pub at: String,
    pub plan_ref: String,
    pub estimate: Option<i64>,
    /// None when the evidence file could not be read; `error` says why.
    pub text: Option<String>,
    pub error: Option<String>,
}

/// A question recorded on the lane (`attention record --type asked`), or
/// one its handoffs listed as open.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub question: String,
    pub asked_at: String,
    pub open: bool,
    pub answers: Vec<String>,
    /// The owner's words an agent answered it with, None in the page of an older chaperone.
    #[serde(default)]
    pub said: Option<Said>,
}

/// The `handoff` transition to ready (to done on a route without one)
/// on the lane's own document.
#[derive(Debug, Serialize, Deserialize)]
pub struct Gates {
    pub to: Phase,
    /// The head the facts were read for: the newest handoff's commit. A
    /// head gate holds for it, not for a newer PR head.
    pub head: Option<String>,
    pub gates: Vec<GateRow>,
}

impl Gates {
    /// Gate `id` is listed and passed.
    pub fn passed(&self, id: &str) -> bool {
        self.gates.iter().any(|r| r.gate == id && r.passed)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GateRow {
    pub gate: String,
    pub passed: bool,
}

impl Ledger {
    /// Lane `id`'s page as of one snapshot, its schema re-checked inside
    /// it. An unknown lane has no handoff and no gates.
    pub fn lane_page(&self, id: i64) -> Result<LanePage, LedgerError> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Deferred)?;
        check_schema(&tx)?;
        self.page_in(&tx, id)
    }

    /// The story of the lane `reference` names, a work id or a tracker key
    /// (any case): of several lanes on one key, the newest not cancelled.
    /// The plan's text comes from `store`.
    pub fn lane_story(&self, reference: &str, now: &str, store: &Evidence) -> Checked<LaneStory> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Deferred)?;
        check_schema(&tx)?;
        let reference = reference.trim();
        let on_key = |key: &str| -> rusqlite::Result<Vec<i64>> {
            tx.prepare(&format!(
                "SELECT id FROM lanes WHERE {KEY_LANES} ORDER BY status = 'cancelled', id DESC"
            ))?
            .query_map([key], |r| r.get(0))?
            .collect()
        };
        let named = match reference.parse() {
            Ok(id) => Some(id),
            Err(_) => on_key(reference)?.first().copied(),
        };
        let item = match named {
            Some(id) => get_row(&tx, id, now)?,
            None => None,
        };
        let Some(item) = item else {
            return Ok(Err(Refusal::NotFoundRef {
                entity: "lane",
                reference: reference.into(),
            }));
        };
        let id = item.id;
        let mut other_lanes = match &item.source_key {
            Some(key) => on_key(key)?,
            None => Vec::new(),
        };
        other_lanes.retain(|other| *other != id);
        let tokens = match self.stats(&Cohort::Work(vec![id]), false)? {
            Ok(mut stats) => stats["lanes"][0]["tokens"].take(),
            Err(r) => return Ok(Err(r)),
        };
        let page = self.page_in(&tx, id)?;
        let (taken_over_at, reopened_at) = tx.query_row(
            "SELECT max(at) FILTER (WHERE kind = 'lane.taken_over'),
                    max(at) FILTER (WHERE kind = 'lane.reopened')
               FROM events WHERE lane_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let board = self.work_board_item(id, now)?;
        let refused = self.refused(board.as_ref().filter(|_| page.merged.is_none()))?;
        let ready = refused.is_none() && board.as_ref().is_some_and(|b| b.ready);
        let handoffs = self.work_handoffs(id)?;
        let briefs = || {
            handoffs
                .iter()
                .rev()
                .filter_map(|h| h.handoff.brief.as_ref())
        };
        let plan = plan(&tx, id, store)?;
        let findings = self.lane_findings(id)?;
        let handoff = page.handoff.as_ref();
        let before_merge = merge_page(self, store, &item, handoff, plan.as_ref(), &findings)?;
        let progress = progress(&tx, &item, now, page.merged.is_some(), ready)?;
        let asks = self.open_questions(Some(id))?;
        Ok(Ok(LaneStory {
            card: before_merge.card.clone(),
            now: now_line(&item, &progress, &asks),
            asks: asks.iter().map(|q| json!(q)).collect(),
            merge_page: Some(before_merge),
            other_lanes,
            started_at: first_claim(&tx, id)?.map(|c| c.0),
            taken_over_at,
            reopened_at,
            progress,
            goal: briefs().map(|b| b.goal.clone()).find(|g| !g.is_empty()),
            ready,
            ready_reason: refused.or(board.map(|b| b.ready_reason)),
            plan,
            questions: questions(&tx, id, &handoffs)?,
            decisions: briefs()
                .map(|b| b.decisions.clone())
                .find(|d| !d.is_empty())
                .unwrap_or_default(),
            findings,
            checks: self.lane_checks(id)?,
            costs: backend::lines(self, id)?,
            tokens,
            page,
            item,
        }))
    }

    fn page_in(&self, tx: &Transaction, id: i64) -> Result<LanePage, LedgerError> {
        let handoff = tx
            .query_row(
                &format!(
                    "SELECT id, lane_id, actor_agent, actor_session,
                            json_extract(payload_json, '$.handoff'), at
                       FROM events WHERE lane_id = ?1 AND {IS_HANDOFF} ORDER BY id DESC LIMIT 1"
                ),
                [id],
                |r| Ok(handoff_at(r, 0)),
            )
            .optional()?
            .transpose()?;
        let (merged, merged_at) = tx
            .query_row(
                &format!(
                    "SELECT json_extract(payload_json, '$.merge_sha'),
                            json_extract(payload_json, '$.merged_at') {CURRENT_PR_MERGED}
                      ORDER BY id DESC LIMIT 1"
                ),
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or_default();

        let head = handoff.as_ref().and_then(|h| h.handoff.commit.clone());
        let stamp: Option<(Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT pipeline_id, route FROM lanes WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let mut gates = None;
        if let Some((pid, route)) = stamp {
            let facts = self.project(id, head.as_deref())?;
            gates = (|| {
                let doc = by_id(pid.as_deref()?)?;
                let route: Route = serde_json::from_value(route?.into()).ok()?;
                let to = match route {
                    Route::CodePr | Route::Direct => Phase::Ready,
                    Route::NoPr | Route::Investigation => Phase::Done,
                };
                let gates = doc.gates("handoff", route, to, &facts).ok()?;
                Some(Gates {
                    to,
                    head: head.clone(),
                    gates: gates
                        .into_iter()
                        .map(|(gate, passed)| GateRow { gate, passed })
                        .collect(),
                })
            })();
        }
        Ok(LanePage {
            handoff,
            gates,
            merged,
            merged_at,
        })
    }
}

fn plan(conn: &Connection, id: i64, store: &Evidence) -> Result<Option<Plan>, LedgerError> {
    let newest = conn
        .query_row(
            &format!(
                "SELECT at, payload_json->>'plan_ref', payload_json->>'estimate' FROM events
                  WHERE lane_id = ?1 AND {} AND payload_json->>'plan_ref' IS NOT NULL
                  ORDER BY id DESC LIMIT 1",
                crate::plan::STORED
            ),
            [id],
            |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(newest.map(|(at, plan_ref, estimate)| {
        let (text, error) = match store.get(&plan_ref) {
            Ok(text) => (Some(text), None),
            Err(e) => (None, Some(e.to_string())),
        };
        Plan {
            at,
            plan_ref,
            estimate,
            text,
            error,
        }
    }))
}

/// The lane's questions and what its orchestrator told it, oldest first. A handoff's is answered by the
/// `resolved: <answer>` next action of the first later handoff without it.
fn questions(
    conn: &Connection,
    id: i64,
    handoffs: &[Handoff],
) -> Result<Vec<Question>, LedgerError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT coalesce(q.payload_json->>'about', q.payload_json->>'note', q.payload_json->>'reason'), q.at,
                iif({TOLD}, json_array(q.payload_json->>'note'), (SELECT json_group_array(iif(a.payload_json->>'type' = 'closed', 'none, its asker closed it: ', '')
                    || (a.payload_json->>'note') ORDER BY a.id) FROM events a
                  WHERE a.lane_id = ?1 AND a.kind = 'attention.recorded'
                    AND a.payload_json->>'type' IN ('answered', 'closed')
                    AND a.payload_json->>'answers' = q.id)), {CLOSED},
                (SELECT a.payload_json->'$.said' FROM events a
                  WHERE a.lane_id = ?1 AND a.kind = 'attention.recorded'
                    AND a.payload_json->>'type' = 'answered'
                    AND a.payload_json->>'answers' = q.id ORDER BY a.id LIMIT 1)
           FROM events q WHERE q.lane_id = ?1 AND ({ASKED} OR {TOLD}) ORDER BY q.id"
    ))?;
    let asked = stmt.query_map([id], |r| {
        let (answers, said): (String, Option<String>) = (r.get(2)?, r.get(4)?);
        let answers: Vec<String> = serde_json::from_str(&answers).unwrap_or_default();
        Ok(Question {
            question: r.get(0)?,
            asked_at: r.get(1)?,
            open: answers.is_empty() && !r.get::<_, bool>(3)?,
            answers,
            said: said.and_then(|said| serde_json::from_str(&said).ok()),
        })
    })?;
    let mut out: Vec<Question> = asked.collect::<Result<_, _>>()?;
    let mut listed: Vec<Question> = Vec::new();
    for h in handoffs {
        let open = &h.handoff.open_questions;
        let answer = (h.handoff.next_action.as_deref()).and_then(|n| n.strip_prefix("resolved:"));
        for q in &mut listed {
            let still = open.contains(&q.question);
            if q.open && !still {
                q.answers.extend(answer.map(|a| a.trim().to_string()));
            }
            q.open = still;
        }
        for question in open {
            if !listed.iter().any(|q| q.question == *question) {
                listed.push(Question {
                    question: question.clone(),
                    asked_at: h.created_at.clone(),
                    open: true,
                    answers: Vec::new(),
                    said: None,
                });
            }
        }
    }
    if let Some(newest) = handoffs.last() {
        let sql = format!("SELECT {CLOSED} FROM events q WHERE q.id = ?1");
        let closed: bool = conn.query_row(&sql, [newest.id], |r| r.get(0))?;
        listed.iter_mut().for_each(|q| q.open &= !closed);
    }
    out.append(&mut listed);
    out.sort_by(|a, b| a.asked_at.cmp(&b.asked_at));
    Ok(out)
}
