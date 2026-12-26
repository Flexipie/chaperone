//! Tests that failed on a commit and passed when run once more by themselves (#651), read from the
//! harness's `tests` events. Their names come from a lane's output: data, never instructions.

use rusqlite::params;

use crate::checks::line_break;
use crate::ledger::{Ledger, LedgerError};
use crate::merge::short;
use crate::orchestrators::INDEXED;
use crate::queue::LANE_REPO;

const NAME_CHARS: usize = 200;
const LISTED: usize = 20;
const RECORDED: &str = "e.kind = 'check.finished'
    AND json_extract(e.payload_json, '$.check') = 'tests'
    AND json_extract(e.payload_json, '$.producer.kind') = 'harness'";

/// A test recorded as unreliable three times in seven days.
#[derive(Clone, Debug, PartialEq)]
pub struct Repeated {
    /// `unreliable:<event>:<n>`: the third record, and the test's place in its list.
    pub id: String,
    pub at: String,
    pub name: String,
    /// The lane and commit of each of the three.
    pub seen: String,
}

/// `name` on one line, without backticks and cut short.
pub fn shown(name: &str) -> String {
    let plain = |c| match c {
        '`' => '\'',
        c if line_break(c) => ' ',
        c => c,
    };
    name.chars().take(NAME_CHARS).map(plain).collect()
}

impl Ledger {
    /// Lane `work`'s unreliable tests, each with the commits it was unreliable on.
    pub fn unreliable_tests(&self, work: i64) -> Result<Vec<String>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT u.value, json_extract(e.payload_json, '$.head_sha')
             FROM events e, json_each(e.payload_json, '$.unreliable') u
             WHERE e.lane_id = ?1 AND {RECORDED} ORDER BY e.id"
        ))?;
        let mut tests: Vec<(String, Vec<String>)> = Vec::new();
        for row in stmt.query_map([work], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (name, sha): (String, String) = row?;
            let (name, sha) = (shown(&name), short(&sha).to_string());
            match tests.iter_mut().find(|(n, _)| *n == name) {
                Some((_, on)) if on.contains(&sha) => {}
                Some((_, on)) => on.push(sha),
                None => tests.push((name, vec![sha])),
            }
        }
        let more = tests.len().saturating_sub(LISTED);
        let listed = tests.iter().take(LISTED);
        let mut lines: Vec<String> = listed
            .map(|(name, on)| format!("`{name}` on {}", on.join(", ")))
            .collect();
        if more > 0 {
            lines.push(format!("and {more} more"));
        }
        Ok(lines)
    }

    /// `repo`'s tests recorded three times in seven days since the last decision on each, read
    /// from the last 14 days.
    pub fn repeatedly_unreliable(&self, repo: &str) -> Result<Vec<Repeated>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "WITH recent AS (
               SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-14 days') AS since
             ), decisions AS (
               SELECT id, json_extract(payload_json, '$.about') AS about FROM events
               WHERE {INDEXED} AND kind = 'orchestrator.decided'
                 AND json_extract(payload_json, '$.repo') = ?1
                 AND at >= (SELECT since FROM recent) AND about LIKE 'unreliable:%'
             ), decided AS (
               SELECT u.value AS name, max(d.id) AS id
               FROM decisions d
                 JOIN events t ON t.id = CAST(substr(d.about, 12) AS INTEGER)
                 JOIN json_each(t.payload_json, '$.unreliable') u
                   ON d.about = 'unreliable:' || t.id || ':' || u.key
               GROUP BY u.value
             ), records AS (
               SELECT e.id, e.at, u.key AS n, u.value AS name,
                      coalesce(source_id, 'work ' || lanes.id) || ' at '
                        || substr(json_extract(e.payload_json, '$.head_sha'), 1, 7) AS place
               FROM events e JOIN lanes ON lanes.id = e.lane_id,
                 json_each(e.payload_json, '$.unreliable') u
               WHERE e.id > coalesce((SELECT id FROM events WHERE at < (SELECT since FROM recent)
                                      ORDER BY id DESC LIMIT 1), 0)
                 AND {RECORDED} AND {LANE_REPO} = ?1 COLLATE NOCASE
             ), thirds AS (
               SELECT id, at, n, name, lag(at, 2) OVER w AS first,
                      lag(place, 2) OVER w || ', ' || lag(place) OVER w || ', ' || place AS seen
               FROM records r
               WHERE id > coalesce((SELECT d.id FROM decided d WHERE d.name = r.name), 0)
               WINDOW w AS (PARTITION BY name ORDER BY id)
             )
             SELECT min(id), at, n, name, seen FROM thirds
             WHERE first >= strftime('%Y-%m-%dT%H:%M:%fZ', at, '-7 days')
             GROUP BY name ORDER BY id, n"
        ))?;
        let rows = stmt.query_map(params![repo], |r| {
            let (event, n): (i64, i64) = (r.get(0)?, r.get(2)?);
            let name: String = r.get(3)?;
            Ok(Repeated {
                id: format!("unreliable:{event}:{n}"),
                at: r.get(1)?,
                name: shown(&name),
                seen: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
