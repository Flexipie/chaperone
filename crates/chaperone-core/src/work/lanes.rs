//! `chaperone lanes`' ledger read: every lane with its merge, its quiet
//! hours and its board entry, as of one snapshot.

use std::collections::HashMap;
use std::convert::Infallible;

use rusqlite::{Transaction, TransactionBehavior};

use super::{BoardItem, SELECT, WorkItem};
use crate::ledger::{Ledger, LedgerError, check_schema};

pub struct LaneRow {
    pub item: WorkItem,
    /// When the lane's current PR merged, None before.
    pub merged_at: Option<String>,
    /// Whole hours from the lane's last update or heartbeat to `now`.
    pub quiet_h: i64,
    /// None for a lane off the board (done).
    pub board: Option<BoardItem>,
}

impl Ledger {
    /// Every lane but cancelled ones; a done one only with `all` or when
    /// its merge, else its last update, is under three days before `now`.
    pub fn lanes(&self, now: &str, all: bool) -> Result<Vec<LaneRow>, LedgerError> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Deferred)?;
        check_schema(&tx)?;
        let mut stmt = tx.prepare(&format!(
            "SELECT * FROM (SELECT l.*,
               (SELECT json_extract(payload_json, '$.merged_at') FROM events
                 WHERE lane_id = l.id AND kind = 'pr.merged'
                   AND lower(json_extract(payload_json, '$.pr')) = lower(l.pr_ref)
                 ORDER BY id DESC LIMIT 1) AS merged_at,
               CAST((julianday(?1) - julianday(max(l.updated_at,
                 coalesce(l.last_heartbeat_at, l.updated_at)))) * 24 AS INTEGER)
             FROM ({SELECT} WHERE status != 'cancelled') AS l)
             WHERE ?2 OR status != 'done'
               OR coalesce(merged_at, updated_at) >= strftime('%Y-%m-%dT%H:%M:%fZ', ?1, '-3 days')"
        ))?;
        let mut rows = stmt.query(rusqlite::params![now, all])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            out.push(LaneRow {
                item: WorkItem::from_row(r)?,
                merged_at: r.get(32)?,
                quiet_h: r.get(33)?,
                board: None,
            });
        }
        let mut board = HashMap::new();
        let Ok(()) = self.board_rows(now, None, |b| {
            board.insert(b.item.id, b);
            Ok::<_, Infallible>(())
        })?;
        for row in &mut out {
            row.board = board.remove(&row.item.id);
        }
        Ok(out)
    }
}
