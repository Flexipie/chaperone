//! What the owner decided, for one repo or for all (#838): context for every agent there, never an
//! approval.

use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::checks::{Recorded, one_line, recorded};
use crate::ledger::{Actor, Checked, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal};
use crate::queue::LANE_REPO;
use crate::work::OWNER_UI;

/// Short enough that no page has to cut one.
pub const DECISION_CHARS: usize = 200;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OwnerDecision {
    pub id: i64,
    /// None: it holds for every repo.
    pub repo: Option<String>,
    pub what: String,
    pub why: String,
    pub at: String,
    /// The agent whose chat it was said in, and that chat; None when the owner ran the command.
    pub agent: Option<String>,
    pub chat: Option<String>,
    pub replaced_by: Option<i64>,
    pub withdrawn_at: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub enum Holds<'a> {
    Repo(&'a str),
    Everywhere,
    /// Where the decision it replaces did.
    InPlaceOf(i64),
}

fn read(
    conn: &Connection,
    id: Option<i64>,
    repo: Option<&str>,
    over: bool,
) -> Result<Vec<OwnerDecision>, LedgerError> {
    let mut stmt = conn.prepare(
        "SELECT d.id, d.payload_json->>'$.repo' AS repo, d.payload_json->>'$.what',
           d.payload_json->>'$.why', d.at, d.payload_json->>'$.said.agent',
           coalesce(d.payload_json->>'$.said.chat', d.payload_json->>'$.said.session'), r.id, w.at
         FROM events d
           LEFT JOIN events r ON r.lane_id IS NULL AND r.kind = 'decision.recorded'
             AND r.payload_json->>'$.replaces' = d.id
           LEFT JOIN events w ON w.lane_id IS NULL AND w.kind = 'decision.withdrawn'
             AND w.payload_json->>'$.decision' = d.id
         WHERE d.lane_id IS NULL AND d.kind = 'decision.recorded' AND (?1 IS NULL OR d.id = ?1)
           AND (?2 IS NULL OR repo IS NULL OR repo = ?2 COLLATE NOCASE)
           AND (?3 OR r.id IS NULL AND w.id IS NULL)
         ORDER BY d.id DESC",
    )?;
    let rows = stmt.query_map(params![id, repo, over], |r| {
        Ok(OwnerDecision {
            id: r.get(0)?,
            repo: r.get(1)?,
            what: r.get(2)?,
            why: r.get(3)?,
            at: r.get(4)?,
            agent: r.get(5)?,
            chat: r.get(6)?,
            replaced_by: r.get(7)?,
            withdrawn_at: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn standing(conn: &Connection, id: i64) -> Checked<OwnerDecision> {
    let Some(found) = read(conn, Some(id), None, true)?.pop() else {
        return Ok(Err(Refusal::NotFound {
            entity: "decision",
            id,
        }));
    };
    let over = match (found.replaced_by, &found.withdrawn_at) {
        (Some(by), _) => format!("decision {id} was replaced by {by}"),
        (_, Some(at)) => format!("decision {id} was withdrawn at {at}"),
        _ => return Ok(Ok(found)),
    };
    Ok(Err(Refusal::InvalidInput(over)))
}

fn refusal(actor: &Actor) -> Option<Refusal> {
    let owner = matches!(actor.agent.as_deref(), Some("owner" | OWNER_UI));
    (!owner).then(|| {
        Refusal::InvalidInput("only the owner records, replaces or withdraws a decision".into())
    })
}

impl Ledger {
    pub fn decision_record(
        &self,
        actor: &Actor,
        what: &str,
        why: &str,
        holds: Holds<'_>,
    ) -> Checked<Recorded> {
        for (name, text) in [("the decision", what), ("--why", why)] {
            if !one_line(text) || text.chars().count() > DECISION_CHARS {
                return Ok(Err(Refusal::InvalidInput(format!(
                    "{name} is one non-blank line of at most {DECISION_CHARS} characters"
                ))));
            }
        }
        self.decision_write(actor, EventKind::DecisionRecorded, |conn| {
            let mut fields = json!({ "what": what, "why": why });
            let repo = match holds {
                Holds::Repo(repo) => Some(repo.to_string()),
                Holds::Everywhere => None,
                Holds::InPlaceOf(id) => {
                    fields["replaces"] = json!(id);
                    match standing(conn, id)? {
                        Ok(earlier) => earlier.repo,
                        Err(refused) => return Ok(Err(refused)),
                    }
                }
            };
            Ok(Ok((repo, fields)))
        })
    }

    pub fn decision_withdraw(&self, actor: &Actor, id: i64) -> Checked<Recorded> {
        self.decision_write(actor, EventKind::DecisionWithdrawn, |conn| {
            Ok(standing(conn, id)?.map(|earlier| (earlier.repo, json!({ "decision": id }))))
        })
    }

    fn decision_write(
        &self,
        actor: &Actor,
        kind: EventKind,
        fields: impl FnOnce(&Connection) -> Checked<(Option<String>, Value)>,
    ) -> Checked<Recorded> {
        if let Some(refused) = refusal(actor) {
            return Ok(Err(refused));
        }
        let plan = |conn: &Connection, _: &str| {
            let (repo, fields) = match fields(conn)? {
                Ok(fields) => fields,
                Err(refused) => return Ok(Err(refused)),
            };
            let rest: Map<String, Value> =
                serde_json::from_value(fields).map_err(std::io::Error::other)?;
            Ok(Ok(Mutation::Event {
                kind,
                lane_id: None,
                spec_id: None,
                payload: Payload {
                    repo,
                    rest,
                    ..Payload::default()
                },
            }))
        };
        let (applied, _) = self.apply_planned(actor, None, None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }

    /// Newest first: those that hold for `repo`, those for all repos among them, or with None those
    /// of every repo. `over`: also the replaced and the withdrawn.
    pub fn owner_decisions(
        &self,
        repo: Option<&str>,
        over: bool,
    ) -> Result<Vec<OwnerDecision>, LedgerError> {
        read(self.conn(), None, repo, over)
    }

    /// Those that hold for the repo of lane `work`; for a lane with none, those for all repos.
    pub fn lane_decisions(&self, work: i64) -> Result<Vec<OwnerDecision>, LedgerError> {
        let sql = format!("SELECT coalesce({LANE_REPO}, '') FROM lanes WHERE id = ?1");
        let repo: String = self.conn().query_row(&sql, [work], |r| r.get(0))?;
        self.owner_decisions(Some(&repo), false)
    }
}
