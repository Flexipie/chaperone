//! Who settles a lane's review (#882): waives a finding or its size, grants a round or a recheck. The
//! session that runs the repo's orchestrator, in every repo and at any risk; who merges is another
//! question ([`crate::risk`]).

use rusqlite::{Connection, params};

use crate::checks::SECOND_REVIEW_WAIVER;
use crate::full_send::orchestrated;
use crate::ledger::{Actor, Ledger, LedgerError, exists, has_held};
use crate::orchestrators::holds;

/// What an orchestrator waives or grants on a lane.
#[derive(Clone, Copy, Debug)]
pub enum Waived<'a> {
    /// The check that raised the finding, and its key.
    Finding(i64, &'a str),
    /// The check a limit's waiver is recorded as.
    Limit(&'a str),
}

/// Whether the owner overruled or overturned a waiver of `what` on lane `work`: it is theirs since.
fn taken_back(conn: &Connection, work: i64, what: Waived<'_>) -> Result<bool, LedgerError> {
    let (event, name) = match what {
        Waived::Finding(event, key) => (Some(event), key),
        Waived::Limit(check) => (None, check),
    };
    let sql = "SELECT 1 FROM events a WHERE lane_id = ?1
           AND (kind = 'finding.updated' AND payload_json->>'$.check_event_id' = ?2
               AND payload_json->>'$.finding_key' = ?3 AND payload_json->>'$.status' = 'waived'
             OR kind = 'check.finished' AND ?2 IS NULL AND payload_json->>'$.check' = ?3)
           AND (kind = 'check.finished' AND payload_json->>'$.reason' = 'overturned'
             OR EXISTS (SELECT 1 FROM events o WHERE o.idempotency_key >= 'overruled:' || a.id || ':'
               AND o.idempotency_key < 'overruled:' || a.id || ';')
             OR EXISTS (SELECT 1 FROM events b WHERE b.lane_id = ?1 AND b.id > a.id
               AND b.kind = 'finding.updated' AND b.payload_json->>'$.check_event_id' = ?2
               AND b.payload_json->>'$.finding_key' = ?3
               AND b.payload_json->>'$.status' = 'verified'
               AND coalesce(b.actor_agent, '') != 'orchestrator'))";
    exists(conn, sql, params![work, event, name])
}

/// Whether the owner alone settles finding `key` of check `event`: no revert undoes what it names.
pub(crate) fn one_way(conn: &Connection, event: i64, key: &str) -> Result<bool, LedgerError> {
    let sql = "SELECT 1 FROM findings WHERE check_event_id = ?1 AND finding_key = ?2
         AND title LIKE 'owner:%'";
    exists(conn, sql, params![event, key])
}

/// Why `actor`, an orchestrator, may not settle `what` on lane `work`.
pub(crate) fn refusal(
    conn: &Connection,
    actor: &Actor,
    work: i64,
    what: Waived<'_>,
) -> Result<Option<String>, LedgerError> {
    let runs = match holds(conn, actor, None, work)? {
        Ok(holds) => holds && actor.session.is_some(),
        Err(refused) => return Ok(Some(refused.to_string())),
    };
    let on = format!("SELECT 1 WHERE {}", orchestrated("?1"));
    if !runs || !exists(conn, &on, [work])? {
        return Ok(Some(format!(
            "only the session that runs the orchestrator of lane {work}'s repo settles its review"
        )));
    }
    if has_held(conn, work, actor.session.as_deref().unwrap_or_default())? {
        return Ok(Some(format!(
            "this session has held lane {work}: a finding goes on from a session that never has"
        )));
    }
    if taken_back(conn, work, what)? {
        return Ok(Some(format!(
            "the owner took back a waiver of this on lane {work}: it is the owner's now"
        )));
    }
    Ok(match what {
        Waived::Finding(event, key) if one_way(conn, event, key)? => Some(format!(
            "finding {event}/{key} is an `owner:` one: ask the owner the choice it holds, their \
             answer settles it"
        )),
        Waived::Limit(check) if check == SECOND_REVIEW_WAIVER.0 => {
            Some("whether a change goes on with no second review is the owner's".into())
        }
        _ => None,
    })
}

impl Ledger {
    /// Why `actor`, an orchestrator, may not settle `what` on lane `work`.
    pub fn settle_refusal(
        &self,
        actor: &Actor,
        work: i64,
        what: Waived<'_>,
    ) -> Result<Option<String>, LedgerError> {
        refusal(self.conn(), actor, work, what)
    }

    /// Whether the owner took back a waiver of `what` on lane `work`.
    pub fn taken_back(&self, work: i64, what: Waived<'_>) -> Result<bool, LedgerError> {
        taken_back(self.conn(), work, what)
    }
}
