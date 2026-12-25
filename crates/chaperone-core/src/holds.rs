//! Sessions stopped because their Claude login is full (#588): each one's newest `session.held`.

use std::path::PathBuf;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::checks::{Recorded, recorded};
use crate::ledger::{Actor, Checked, EventKind, Ledger, LedgerError, Mutation};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Hold {
    /// False once the session went on.
    pub on: bool,
    pub session: String,
    /// Its name in herdr.
    pub agent: String,
    /// None for an orchestrator.
    pub work: Option<i64>,
    pub account: String,
    /// None is the default one.
    pub config_dir: Option<PathBuf>,
    pub model: Option<String>,
    pub why: String,
    pub resets_at: Option<String>,
    /// The owner lets it go on until then, whatever its login has left.
    pub until: Option<String>,
}

impl Ledger {
    pub fn session_hold(&self, actor: &Actor, hold: &Hold) -> Checked<Recorded> {
        let key = format!(
            "{}:{}:{}",
            EventKind::SessionHeld,
            hold.session,
            self.now()?
        );
        let event = Mutation::Event {
            kind: EventKind::SessionHeld,
            lane_id: None,
            spec_id: None,
            payload: serde_json::from_value(json!(hold)).map_err(std::io::Error::other)?,
        };
        let plan = |_: &_, _: &str| Ok(Ok(event));
        let (applied, _) =
            self.apply_planned(actor, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }

    pub fn now_plus(&self, by: &str) -> Result<String, LedgerError> {
        let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)";
        Ok(self.conn().query_row(sql, [by], |r| r.get(0))?)
    }

    /// The newest of each session, or of `session` alone.
    pub fn session_holds(&self, session: Option<&str>) -> Result<Vec<Hold>, LedgerError> {
        let kind = EventKind::SessionHeld;
        let (from, to) = match session {
            Some(session) => (format!("{kind}:{session}:"), format!("{kind}:{session};")),
            None => (format!("{kind}:"), format!("{kind};")),
        };
        let mut stmt = self.conn().prepare(
            "SELECT payload_json, max(id) FROM events
             WHERE idempotency_key >= ?1 AND idempotency_key < ?2
             GROUP BY json_extract(payload_json, '$.session') ORDER BY 2",
        )?;
        let rows = stmt.query_map(params![from, to], |r| r.get::<_, String>(0))?;
        rows.map(|row| Ok(serde_json::from_str(&row?).map_err(std::io::Error::other)?))
            .collect()
    }
}
