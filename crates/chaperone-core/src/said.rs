//! Issue #577; docs/events.md.

use rusqlite::params;
use serde::Serialize;
use serde_json::json;

use crate::ledger::{EventKind, Ledger, LedgerError, Mutation};

#[derive(Clone, Debug, Serialize)]
pub struct Said {
    pub words: String,
    pub act: String,
    pub message: String,
    pub typed_at: String,
    pub agent: Option<String>,
    pub session: Option<String>,
    pub chat: String,
}

impl Ledger {
    /// Every later write of this handle is approved by `said`, which the caller has checked.
    pub fn approve_with(&self, said: Said) {
        self.said.replace(Some(said));
    }

    pub(crate) fn put_said(&self, mutation: &mut Mutation) {
        if let (Some(said), Mutation::Event { payload, .. }) = (&*self.said.borrow(), mutation) {
            payload.rest.insert("said".into(), json!(said));
        }
    }

    /// When the owner's words last approved `act`, at any limit.
    pub fn last_said(&self, act: &str) -> Result<Option<String>, LedgerError> {
        let sql = "SELECT max(at) FROM events WHERE payload_json->>'$.said.act' = ?1
             OR payload_json->>'$.said.act' LIKE ?1 || ' at %'";
        Ok(self.conn().query_row(sql, [act], |r| r.get(0))?)
    }

    pub fn event_at(&self, id: i64) -> Result<Option<String>, LedgerError> {
        let sql = "SELECT max(at) FROM events WHERE id = ?1";
        Ok(self.conn().query_row(sql, [id], |r| r.get(0))?)
    }

    /// When an event of that kind, on that lane if one is given, last had `value` in `field`.
    /// An empty `value` is a field that is not there.
    pub fn last_at(
        &self,
        (kind, lane, field, value): (EventKind, Option<i64>, &str, &str),
    ) -> Result<Option<String>, LedgerError> {
        let sql = "SELECT max(at) FROM events WHERE kind = ?1 AND (?2 IS NULL OR lane_id = ?2)
             AND lower(coalesce(payload_json->>('$.' || ?3), '')) = lower(?4)";
        let row = |r: &rusqlite::Row| r.get(0);
        Ok(self
            .conn()
            .query_row(sql, params![kind.to_string(), lane, field, value], row)?)
    }
}
