//! `chaperone lanes`' ledger read: every lane with its merge, its
//! progress and its board entry, as of one snapshot.

use std::collections::HashMap;
use std::convert::Infallible;

use rusqlite::{ToSql, Transaction, TransactionBehavior};

use super::step::{Progress, progress};
use super::{BoardItem, IN_REPO, SELECT, WorkItem};
use crate::ledger::{Ledger, LedgerError, check_schema};

pub struct LaneRow {
    pub item: WorkItem,
    /// When the lane's current PR merged, None before.
    pub merged_at: Option<String>,
    pub progress: Progress,
    /// None for a lane off the board (done).
    pub board: Option<BoardItem>,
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
            let ready = board.as_ref().is_some_and(|b| b.ready);
            out.push(LaneRow {
                progress: progress(&tx, &item, now, merged_at.is_some(), ready)?,
                item,
                merged_at,
                board,
            });
        }
        Ok(out)
    }
}
