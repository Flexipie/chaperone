//! Issue #577; docs/events.md.

use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::json;

use crate::checks::invalid;
use crate::ledger::{Checked, Ledger, Mutation, exists};

#[derive(Clone, Debug, Serialize)]
pub struct Said {
    pub words: String,
    pub act: String,
    pub message: String,
    pub typed_at: String,
    pub named: bool,
    pub agent: Option<String>,
    pub session: Option<String>,
    pub chat: String,
}

pub(crate) type Spoken = Option<(Said, Option<i64>)>;

impl Ledger {
    /// Every later write of this handle is approved by `said`, which the caller has checked.
    pub fn approve_with(&self, said: Said) {
        self.said.replace(Some((said, None)));
    }

    /// Each owner message approves one command, once.
    pub(crate) fn put_said(
        &self,
        tx: &Transaction,
        key: Option<&str>,
        mut mutation: Mutation,
    ) -> Checked<Mutation> {
        let mut spoken = self.said.borrow_mut();
        let Some((said, before)) = spoken.as_mut() else {
            return Ok(Ok(mutation));
        };
        let replays = "SELECT 1 FROM events WHERE idempotency_key = ?1";
        if exists(tx, replays, [key])? {
            return Ok(Ok(mutation));
        }
        let before = match before {
            Some(id) => *id,
            None => {
                let sql = "SELECT coalesce(max(id), 0) FROM events";
                *before.insert(tx.query_row(sql, [], |r| r.get(0))?)
            }
        };
        let used: Option<String> = tx
            .query_row(
                "SELECT payload_json->>'$.said.act' FROM events
                  WHERE id <= ?1 AND payload_json->>'$.said.message' = ?2
                    AND (NOT ?3 OR payload_json->>'$.said.act' = ?4) LIMIT 1",
                params![before, said.message, said.named, said.act],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(act) = used {
            return invalid(format!(
                "the owner's message of {} was used already, for: {act}. Ask again for: {}",
                said.typed_at, said.act
            ));
        }
        if let Mutation::Event { payload, .. } = &mut mutation {
            payload.rest.insert("said".into(), json!(said));
        }
        Ok(Ok(mutation))
    }
}
