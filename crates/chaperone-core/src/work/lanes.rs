//! `chaperone lanes`' ledger read: every lane with its merge, its
//! progress and its board entry, as of one snapshot.

use std::collections::HashMap;
use std::convert::Infallible;

use rusqlite::{Connection, OptionalExtension, ToSql, Transaction, TransactionBehavior};

use super::step::{Progress, progress};
use super::{BoardItem, IN_REPO, SELECT, WorkItem};
use crate::full_send::{self, FullSend};
use crate::ledger::{Ledger, LedgerError, check_schema};
use crate::pipeline::{Fact, sha_prefix_eq};

pub struct LaneRow {
    pub item: WorkItem,
    /// When it was first claimed; `item.claimed_at` is its newest lease's.
    pub started_at: Option<String>,
    /// When the lane's current PR merged, None before.
    pub merged_at: Option<String>,
    pub progress: Progress,
    /// None for a lane off the board (done).
    pub board: Option<BoardItem>,
    pub refused: Option<String>,
    pub full_send: Option<FullSend>,
}

/// The time of lane `id`'s first claim, and its julian day.
pub(crate) fn first_claim(conn: &Connection, id: i64) -> rusqlite::Result<Option<(String, f64)>> {
    conn.prepare_cached(
        "SELECT at, julianday(at) FROM events WHERE lane_id = ?1 AND kind = 'lane.claimed'
         ORDER BY id LIMIT 1",
    )?
    .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
    .optional()
}

impl Ledger {
    /// Every lane but cancelled ones; a done one only with `all` or when
    /// its merge, else its last update, is under three days before `now`.
    /// Only those in `repo` (owner/name, any case) when it is given.
    pub fn lanes(
        &self,
        now: &str,
        all: bool,
        repo: Option<&str>,
    ) -> Result<Vec<LaneRow>, LedgerError> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Deferred)?;
        check_schema(&tx)?;
        let mut stmt = tx.prepare(&format!(
            "SELECT * FROM (SELECT l.*,
               (SELECT json_extract(payload_json, '$.merged_at') FROM events
                 WHERE lane_id = l.id AND kind = 'pr.merged'
                   AND lower(json_extract(payload_json, '$.pr')) = lower(l.pr_ref)
                 ORDER BY id DESC LIMIT 1) AS merged_at
             FROM ({SELECT} WHERE status != 'cancelled'
               AND (?3 IS NULL OR repo_slug = ?3 COLLATE NOCASE)) AS l)
             WHERE ?2 OR status != 'done'
               OR coalesce(merged_at, updated_at) >= strftime('%Y-%m-%dT%H:%M:%fZ', ?1, '-3 days')"
        ))?;
        let mut rows = stmt.query(rusqlite::params![now, all, repo])?;
        let mut board = HashMap::new();
        let only = repo.as_ref().map(|r| (IN_REPO, r as &dyn ToSql));
        let Ok(()) = self.board_rows(now, only, |b| {
            board.insert(b.item.id, b);
            Ok::<_, Infallible>(())
        })?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let item = WorkItem::from_row(r)?;
            let merged_at: Option<String> = r.get(34)?;
            let board = board.remove(&item.id);
            let refused = self.refused(board.as_ref())?;
            let ready = refused.is_none() && board.as_ref().is_some_and(|b| b.ready);
            out.push(LaneRow {
                full_send: full_send::of_lane(&tx, item.id)?,
                progress: progress(&tx, &item, now, merged_at.is_some(), ready)?,
                started_at: first_claim(&tx, item.id)?.map(|c| c.0),
                item,
                merged_at,
                board,
                refused,
            });
        }
        Ok(out)
    }

    pub(super) fn refused(&self, board: Option<&BoardItem>) -> Result<Option<String>, LedgerError> {
        let Some(board) = board.filter(|b| b.ready) else {
            return Ok(None);
        };
        let handed = board.handoff.as_ref();
        let Some(head) = handed.and_then(|h| h.handoff.commit.as_deref()) else {
            return Ok(None);
        };
        let facts = self.project(board.item.id, Some(head))?;
        let (Fact::Str(decision), Fact::Str(sha)) =
            (facts.get("verdict.decision"), facts.get("verdict.sha"))
        else {
            return Ok(None);
        };
        if decision != "no" || !sha_prefix_eq(sha, head, 7..=40, true) {
            return Ok(None);
        }
        let why: Option<Option<String>> = self
            .conn()
            .query_row(
                "SELECT payload_json->>'$.why' FROM events
                  WHERE lane_id = ?1 AND kind = 'check.finished'
                    AND payload_json->>'$.check' = 'merge_verdict'
                    AND payload_json->>'$.outcome' = 'ran'
                    AND payload_json->>'$.decision' = 'no'
                    AND payload_json->>'$.head_sha' = ?2
                  ORDER BY id DESC LIMIT 1",
                rusqlite::params![board.item.id, sha],
                |r| r.get(0),
            )
            .optional()?;
        let why = why
            .flatten()
            .map_or(String::new(), |why| format!(": {why}"));
        Ok(Some(format!("not mergeable: verdict no{why}")))
    }
}
