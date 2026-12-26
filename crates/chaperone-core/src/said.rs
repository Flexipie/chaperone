//! Issue #577; docs/events.md.

use serde::Serialize;
use serde_json::json;

use crate::ledger::{Ledger, LedgerError, Mutation};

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
}
