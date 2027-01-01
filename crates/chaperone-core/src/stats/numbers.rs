//! What the bot that looks at Chaperone's own changes compares (#895, docs/bots.md).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::{Cohort, MERGED_SINCE};
use crate::ledger::{Checked, Ledger, LedgerError};
use crate::questions::{ANSWER, ASKED, SETTLED};
use crate::queue::LANE_REPO;

/// Of a lane's `stats`, all that goes to another machine: the names of the rest can be text, a test's say.
const OF_STATS: [&str; 7] = [
    "claimed_at",
    "merged_at",
    "claim_to_merge_h",
    "ready_to_merge_h",
    "pipeline_id",
    "attention",
    "escapes",
];

impl Ledger {
    /// The lanes merged in the last `days`, those claimed since and not merged, the silent ones and
    /// every question asked since, but those their asker closed and nobody answered.
    pub fn numbers(&self, days: u16) -> Checked<Value> {
        let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)";
        let since = [format!("-{days} days")];
        let since: String = self.conn().query_row(sql, since, |r| r.get(0))?;
        let mut stats = match self.stats(&Cohort::MergedSince(since.clone()), false)? {
            Ok(stats) => stats,
            Err(refused) => return Ok(Err(refused)),
        };
        let mut report = match self.day_reports(&[since.clone(), self.now()?])? {
            Ok(mut days) => days.remove(0),
            Err(refused) => return Ok(Err(refused)),
        };
        let mut judged = self.judged_by(&since)?;
        let of = stats["lanes"].as_array_mut().into_iter().flatten();
        let mut of: BTreeMap<Option<i64>, &mut Value> = of.map(|l| (l["id"].as_i64(), l)).collect();
        for lane in report["lanes"].as_array_mut().into_iter().flatten() {
            let id = lane["work_id"].as_i64();
            if let Some(more) = of.get_mut(&id) {
                for name in OF_STATS {
                    lane[name] = more[name].take();
                }
                lane["tokens"] = more["tokens"]["total"].take();
            }
            let took = ["building_min", "verify_to_ready_min"].map(|n| lane[n].as_f64());
            let took = took[0]
                .zip(took[1])
                .map(|(a, b)| ((a + b) * 100.0).round() / 100.0);
            lane["claimed_to_ready_min"] = json!(took);
            let by = id.and_then(|id| judged.remove(&id)).unwrap_or_default();
            let reviews = by.iter().filter_map(|b| b["reviews"].as_i64());
            lane["review_rounds"] = json!(reviews.sum::<i64>());
            lane["judged_by"] = json!(by);
        }
        let not_merged = self.rows(
            &format!(
                "SELECT json_object('work_id', id, 'key', source_id, 'repo', {LANE_REPO},
                   'title', title, 'status', status, 'claimed_at', claimed_at)
                 FROM lanes l WHERE claimed_at >= ?1 AND NOT EXISTS (SELECT 1 FROM events
                   WHERE lane_id = l.id AND kind = 'pr.merged') ORDER BY id"
            ),
            &since,
        )?;
        let questions = self.rows(
            &format!(
                "SELECT json_object('work_id', l.id, 'key', l.source_id,
                   'repo', coalesce({LANE_REPO}, q.payload_json ->> 'repo'), 'asked_at', q.at, 'asked_by', q.actor_agent, 'to', q.payload_json ->> 'by',
                   'reason', q.payload_json ->> 'reason', 'question', q.payload_json ->> 'note',
                   'answered_at', a.at, 'answered_by', a.payload_json ->> 'by')
                 FROM events q LEFT JOIN lanes l ON l.id = q.lane_id LEFT JOIN events a ON a.id = {ANSWER}
                 WHERE {ASKED} AND q.at >= ?1 AND (a.id IS NOT NULL OR {SETTLED} IS NULL) ORDER BY q.id"
            ),
            &since,
        )?;
        Ok(Ok(
            json!({"since": since, "lanes": report["lanes"].take(), "not_merged": not_merged,
            "silent_lanes": report["silent_lanes"].take(), "questions": questions}),
        ))
    }

    fn rows(&self, sql: &str, since: &str) -> Result<Vec<Value>, LedgerError> {
        let mut stmt = self.conn().prepare(sql)?;
        let rows = stmt.query_map([since], |r| r.get::<_, String>(0))?;
        rows.map(|row| Ok(serde_json::from_str(&row?).map_err(std::io::Error::other)?))
            .collect()
    }

    /// Per lane merged since, each Chaperone build that ever checked it, from when, with the profile's hash and the
    /// whole reviews it ran.
    fn judged_by(&self, since: &str) -> Result<BTreeMap<i64, Vec<Value>>, LedgerError> {
        // What follows the hash can name a branch.
        let sql = format!(
            "SELECT json_object('work', lane_id, 'from', min(at),
               'version', payload_json ->> '$.producer.version',
               'profile', max(iif(payload_json ->> 'check' = 'diff', 
                 substr(payload_json ->> 'profile', 1, instr(payload_json ->> 'profile' || '+', '+') - 1), NULL)),
               'reviews', sum(payload_json ->> 'check' = 'review' AND payload_json ->> 'complete'
                 AND payload_json ->> 'carried_from' IS NULL))
             FROM events WHERE kind = 'check.finished' AND lane_id IN ({MERGED_SINCE})
               AND payload_json ->> '$.producer.kind' = 'harness'
             GROUP BY lane_id, payload_json ->> '$.producer.version' ORDER BY min(id)"
        );
        let rows = self.rows(&sql, since)?;
        let mut by: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
        for mut row in rows {
            let work = row["work"].as_i64().unwrap_or_default();
            row.as_object_mut().map(|r| r.remove("work"));
            by.entry(work).or_default().push(row);
        }
        Ok(by)
    }

    /// Every repo of a lane or the queue, with the issue keys and the issues' authors known of it. Under
    /// the empty name, those of the lanes with no repo recorded.
    pub fn repo_names(&self) -> Result<BTreeMap<String, [BTreeSet<String>; 2]>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT {LANE_REPO}, source_id, (SELECT payload_json ->> '$.source_text.author' FROM events
                 WHERE lane_id = lanes.id AND kind = 'lane.claimed'
                   AND payload_json ->> '$.source_text.author' IS NOT NULL LIMIT 1) FROM lanes
             UNION SELECT repo, key, NULL FROM queue_items UNION SELECT repo, NULL, NULL FROM queue_repos"
        ))?;
        let mut rows = stmt.query([])?;
        let mut names: BTreeMap<String, [BTreeSet<String>; 2]> = BTreeMap::new();
        while let Some(r) = rows.next()? {
            let repo = r.get::<_, Option<String>>(0)?.unwrap_or_default();
            let of = names.entry(repo.to_lowercase()).or_default();
            for (n, set) in of.iter_mut().enumerate() {
                set.extend(r.get::<_, Option<String>>(n + 1)?);
            }
        }
        Ok(names)
    }
}
