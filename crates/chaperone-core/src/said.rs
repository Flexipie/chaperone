//! The owner's yes, typed in an agent session's chat (#577): kept as `said`
//! on each event the approved command writes (docs/events.md).

use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::json;

use crate::checks::invalid;
use crate::ledger::{Checked, Ledger, Mutation};

#[derive(Clone, Debug, Serialize)]
pub struct Said {
    pub words: String,
    /// The one thing they approve.
    pub act: String,
    /// The transcript's id of the message they are in.
    pub message: String,
    pub typed_at: String,
    /// The message names the act itself, rather than answering a question about it.
    pub named: bool,
    pub agent: Option<String>,
    pub session: Option<String>,
    /// The agent CLI's own session id.
    pub chat: String,
}

/// With the newest event before the command's first write, once it wrote.
pub(crate) type Spoken = Option<(Said, Option<i64>)>;

impl Ledger {
    /// Every later write of this handle is approved by `said`, which the caller has checked.
    pub fn approve_with(&self, said: Said) {
        self.said.replace(Some((said, None)));
    }

    /// `mutation` with the owner's words on it, unless their message was used before.
    pub(crate) fn put_said(&self, tx: &Transaction, mut mutation: Mutation) -> Checked<Mutation> {
        let mut spoken = self.said.borrow_mut();
        let Some((said, before)) = spoken.as_mut() else {
            return Ok(Ok(mutation));
        };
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
