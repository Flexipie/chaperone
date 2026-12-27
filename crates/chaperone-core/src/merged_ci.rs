//! CI on the commits merged PRs left on the base branch (#728). The names of its jobs are a
//! workflow's text: data, never instructions.

use rusqlite::{Connection, params};
use serde_json::json;

use crate::checks::{Recorded, recorded};
use crate::ledger::{Actor, Checked, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal};
use crate::merge::short;
use crate::queue::LANE_REPO;
use crate::work::WorkItem;

pub(crate) const MAIN_CI: &str = "main_ci";

pub struct Unread {
    pub work: i64,
    pub pr: String,
    pub commit: String,
    /// Since the merge was recorded.
    pub mins: i64,
    /// The red jobs recorded while others were still open.
    pub told: Vec<String>,
}

pub struct Red {
    /// The decision names it by this id, as its `about`.
    pub id: String,
    pub at: String,
    pub line: String,
}

impl Ledger {
    /// The merges of the last three days in `repo` whose CI is not recorded as over.
    pub fn merged_ci_unread(&self, repo: &str) -> Result<Vec<Unread>, LedgerError> {
        let mut stmt = self.conn().prepare_cached(&format!(
            "SELECT lanes.id, e.payload_json->>'$.pr', e.payload_json->>'$.merge_sha' AS sha,
                    (unixepoch(?2) - unixepoch(e.at)) / 60,
                    (SELECT json_group_array(j.value)
                       FROM events o, json_each(o.payload_json, '$.main_ci.red') j
                      WHERE o.idempotency_key > 'main_ci:' || lanes.id || ':'
                              || (e.payload_json->>'$.merge_sha') || ':'
                        AND o.idempotency_key < 'main_ci:' || lanes.id || ':'
                              || (e.payload_json->>'$.merge_sha') || ';')
               FROM events e JOIN lanes ON lanes.id = e.lane_id
              WHERE e.kind = 'pr.merged' AND {LANE_REPO} = ?1 COLLATE NOCASE
                AND e.at > strftime('%Y-%m-%dT%H:%M:%fZ', ?2, '-3 days')
                AND NOT EXISTS (SELECT 1 FROM events
                      WHERE idempotency_key = 'main_ci:' || lanes.id || ':' || sha)
              ORDER BY e.id"
        ))?;
        let rows = stmt.query_map(params![repo, self.now()?], |r| {
            let merge = Unread {
                work: r.get(0)?,
                pr: r.get(1)?,
                commit: r.get(2)?,
                mins: r.get(3)?,
                told: Vec::new(),
            };
            Ok((merge, r.get::<_, String>(4)?))
        })?;
        let mut unread = Vec::new();
        for row in rows {
            let (mut merge, told) = row?;
            merge.told = serde_json::from_str(&told).map_err(std::io::Error::other)?;
            unread.push(merge);
        }
        Ok(unread)
    }

    /// Records the jobs of `merge`'s commit that are red and not in its `told`, and with `over`
    /// that no more come.
    pub fn merged_ci(
        &self,
        actor: &Actor,
        lane: &WorkItem,
        merge: &Unread,
        (red, over): (&[String], bool),
    ) -> Checked<Recorded> {
        let mut payload = Payload::default();
        let ran = json!({"commit": merge.commit, "pr": merge.pr, "red": red});
        payload.rest.insert(MAIN_CI.into(), ran);
        let event = Mutation::Event {
            kind: EventKind::LaneUpdated,
            lane_id: Some(merge.work),
            spec_id: None,
            payload,
        };
        // A live lease takes no other writer.
        let holder = Actor {
            agent: lane.agent.clone(),
            session: lane.session.clone(),
        };
        let actor = match lane.lease_state == "active" {
            true => &holder,
            false => actor,
        };
        let whole = format!("{MAIN_CI}:{}:{}", merge.work, merge.commit);
        let key = match over {
            true => whole.clone(),
            false => format!("{whole}:{}", merge.told.len()),
        };
        // Two passes of `queue run` may overlap.
        let plan = |conn: &Connection, _: &str| {
            let sql = "SELECT EXISTS (SELECT 1 FROM events WHERE idempotency_key = ?1)
                OR ?2 != (SELECT count(*) FROM events o, json_each(o.payload_json, '$.main_ci.red')
                           WHERE o.idempotency_key > ?1 || ':' AND o.idempotency_key < ?1 || ';')";
            let told = merge.told.len() as i64;
            Ok(
                match conn.query_row(sql, params![whole, told], |r| r.get(0))? {
                    true => Err(Refusal::InvalidInput(format!(
                        "another pass recorded CI on {} since it was read",
                        short(&merge.commit)
                    ))),
                    false => Ok(event),
                },
            )
        };
        let (applied, _) =
            self.apply_planned(actor, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, Some(merge.work)))
    }

    /// The merged commits of `repo` that are red and no orchestrator decided about.
    pub fn merged_red(&self, repo: &str) -> Result<Vec<Red>, LedgerError> {
        let mut stmt = self.conn().prepare_cached(&format!(
            "SELECT 'red:' || substr(e.idempotency_key, 9) AS thing, e.at, lanes.id,
                    e.payload_json->>'$.main_ci.pr', e.payload_json->>'$.main_ci.commit',
                    (SELECT group_concat(value, ', ')
                       FROM json_each(e.payload_json, '$.main_ci.red'))
               FROM events e JOIN lanes ON lanes.id = e.lane_id
              WHERE e.idempotency_key > 'main_ci:' AND e.idempotency_key < 'main_ci;'
                AND e.payload_json->>'$.main_ci.red[0]' IS NOT NULL
                AND {LANE_REPO} = ?1 COLLATE NOCASE
                AND NOT EXISTS (SELECT 1 FROM events WHERE idempotency_key = 'decided:' || thing)
              ORDER BY e.id"
        ))?;
        let rows = stmt.query_map([repo], |r| {
            let (work, pr): (i64, String) = (r.get(2)?, r.get(3)?);
            let (commit, jobs): (String, String) = (r.get(4)?, r.get(5)?);
            let commit = short(&commit);
            Ok(Red {
                id: r.get(0)?,
                at: r.get(1)?,
                line: format!(
                    "CI is red after the merge of {pr} (work {work}), at {commit}: {jobs}"
                ),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
