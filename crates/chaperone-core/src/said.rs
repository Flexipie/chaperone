//! Issue #577; docs/events.md.

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ledger::{EventKind, Ledger, LedgerError, Mutation};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Said {
    pub words: String,
    pub act: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<i64>,
    pub typed_at: String,
    pub agent: Option<String>,
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// Where the words were checked, when that was another machine (#682).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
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

    /// An empty value in `fields` is a field that is not there.
    pub fn last_at(
        &self,
        (kind, lane, fields): (EventKind, Option<i64>, serde_json::Value),
    ) -> Result<Option<String>, LedgerError> {
        let sql = "SELECT max(at) FROM events WHERE kind = ?1 AND (?2 IS NULL OR lane_id = ?2)
             AND NOT EXISTS (SELECT 1 FROM json_each(?3) f
               WHERE lower(coalesce(payload_json->>('$.' || f.key), '')) != lower(f.value))";
        let args = params![kind.to_string(), lane, fields.to_string()];
        Ok(self.conn().query_row(sql, args, |r| r.get(0))?)
    }
}
