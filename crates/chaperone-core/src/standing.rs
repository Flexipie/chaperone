//! A repo's standing approval (#739), `[standing_merge]` of its base profile: its orchestrator merges
//! a high-risk PR that passed every check, but for what no revert undoes. It lifts no waiver, recheck,
//! size or question.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::card::Card;
use crate::checks::{HIGH_RISK, Recorded};
use crate::ledger::{Actor, Checked, Ledger, LedgerError, Payload};
use crate::merge::short;
use crate::pipeline::{Phase, Route, by_id};
use crate::queue::LANE_REPO;
use crate::review::HighRisk;
use crate::risk::Tier;
use crate::suites;
use crate::work::{OWNER_UI, When};

/// The check recorded right before such a merge: its `pr`, and the card's solution (`changes`) and
/// problem (`why`).
pub(crate) const RECORD: &str = "standing_merge";
/// The high-risk review's `one_way` when nothing it had not read was there to answer for.
pub const UNCHANGED: &str = "unchanged";
const LISTED_DAYS: u8 = 14;

/// What the high-risk review says of each: the key of its answer, and the words for the owner.
const DOORS: [(&str, &str); 6] = [
    ("deletes_data", "deletes data"),
    ("production_writes", "writes to production"),
    ("money", "moves money"),
    ("migrations", "migrates stored data"),
    ("credentials", "touches credentials"),
    ("seen_by_others", "changes what other people see"),
];

/// The approval, as the `risk` of a `diff` has it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Standing {
    /// The first changed path that is the owner's.
    pub one_way: Option<String>,
}

/// A merge under the approval, as the owner is told of it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StandingMerge {
    pub work_id: i64,
    pub key: Option<String>,
    pub repo: Option<String>,
    pub title: String,
    pub pr: String,
    pub merged_at: String,
    pub changes: String,
    pub reason: String,
    pub undo: String,
}

pub(crate) fn schema() -> Value {
    let answer = json!({"type": "string", "enum": ["no", "yes", "not_sure"]});
    let doors = DOORS.map(|(key, _)| (key.to_string(), answer.clone()));
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": DOORS.map(|(key, _)| key),
        "properties": Map::from_iter(doors),
    })
}

/// `schema`, an answer's, with `one_way` asked too.
pub(crate) fn asked(mut schema: Value) -> Value {
    schema["properties"]["one_way"] = self::schema();
    if let Some(required) = schema["required"].as_array_mut() {
        required.push(json!("one_way"));
    }
    schema
}

/// Takes `one_way` out of the answer: one without it keeps its findings, and is the owner's.
pub(crate) fn said(answer: &mut Value) -> Option<Value> {
    answer.as_object_mut()?.remove("one_way")
}

/// The record of a standing merge of `head`, unless the owner approved that commit since.
pub(crate) fn recorded(
    conn: &Connection,
    actor: &Actor,
    (work, pr): (i64, &str),
    head: &str,
) -> Result<Option<i64>, LedgerError> {
    if matches!(actor.agent.as_deref(), Some("owner" | OWNER_UI)) {
        return Ok(None);
    }
    let sql = "SELECT id FROM events e WHERE lane_id = ?1 AND kind = 'check.finished'
        AND payload_json->>'$.check' = ?2 AND payload_json->>'$.head_sha' = ?3
        AND lower(payload_json->>'$.pr') = lower(?4)
        AND NOT EXISTS (SELECT 1 FROM events a WHERE a.lane_id = ?1 AND a.id > e.id
          AND a.kind = 'merge.approved' AND a.payload_json->>'$.head_sha' = ?3)
      ORDER BY id DESC LIMIT 1";
    let row = conn.query_row(sql, params![work, RECORD, head, pr], |r| r.get(0));
    Ok(row.optional()?)
}

impl Ledger {
    /// Whether the repo's standing approval covers the merge of lane `work`'s `pr` at `head`, or the
    /// first condition that fails. None where the repo gives none, or `head` is not high risk.
    /// `merge` itself asks for CI and the open threads.
    pub fn standing(
        &self,
        work: i64,
        pr: &str,
        head: &str,
    ) -> Result<Option<Result<(), String>>, LedgerError> {
        let risk = self.risk(work, head)?;
        let on = risk.tier == Tier::High && risk.orchestrator != Tier::None;
        let Some(standing) = risk.standing.filter(|_| on && head.len() >= 7) else {
            return Ok(None);
        };
        let gap = match standing.one_way {
            Some(path) => Some(format!("it changes {path:?}, which no revert undoes")),
            None => self.standing_gap(work, pr, head)?,
        };
        Ok(Some(gap.map_or(Ok(()), Err)))
    }

    fn standing_gap(&self, work: i64, pr: &str, head: &str) -> Result<Option<String>, LedgerError> {
        let sql = "SELECT pipeline_id, route FROM lanes WHERE id = ?1";
        let row = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?));
        let (id, route): (Option<String>, Option<String>) =
            self.conn().query_row(sql, [work], row)?;
        let route = serde_json::from_value::<Route>(json!(route)).ok();
        let (Some(doc), Some(route)) = (id.as_deref().and_then(by_id), route) else {
            return Ok(Some("its lane has no pipeline this chaperone knows".into()));
        };
        let facts = self.project(work, Some(head))?;
        let Ok(gates) = doc.gates("handoff", route, Phase::Ready, &facts) else {
            return Ok(Some("its lane has no gates to pass".into()));
        };
        // A lane the owner made ready by hand can have one open.
        if let Some((gate, _)) = gates.into_iter().find(|(_, passed)| !passed) {
            return Ok(Some(format!("its gate {gate} has not passed")));
        }
        if doc.holds("verdict_yes_on_head", &facts) != Some(true) {
            return Ok(Some("the verdict on this commit is not yes".into()));
        }
        if let Some(why) = self.suite_left(work, head)? {
            return Ok(Some(why));
        }
        let review = HighRisk::on(self, work, head)?;
        if !review.settled() {
            let at = short(head);
            return Ok(Some(format!("the high-risk review has not read {at}")));
        }
        for f in self.lane_findings(work)? {
            // The lane may not correct a line out of date there: the PR text names it.
            let left = f.check == HIGH_RISK
                && f.out_of_date.is_none()
                && !["fixed", "refuted"].contains(&&*f.status);
            if left || f.risk() && f.status == "waived" {
                let (status, title) = (&f.status, &f.title);
                return Ok(Some(format!("a review's finding is {status}: {title}")));
            }
        }
        if self.read_on_a_layer(work)? {
            let why = "a check of it read, or may have read, only its layer of a stack";
            return Ok(Some(why.into()));
        }
        if let Some(why) = self.one_way_door(work)? {
            return Ok(Some(why));
        }
        if self.overrule_holds(work, Some(pr), head)? {
            return Ok(Some("the owner overruled a choice on it".into()));
        }
        let mut questions = self.questions_and_settled(None)?.into_iter();
        // The owner's answer to a one-way question is still due when its lane closed it.
        let open = |q: &crate::questions::Question| {
            q.work_id == Some(work)
                && q.answer.as_ref().is_none_or(|a| a.unread)
                && (q.settled.is_none() || q.reason.as_deref() == Some("question.one_way"))
        };
        if let Some(q) = questions.find(open) {
            let what = match q.answer {
                Some(_) => "its lane has not read the answer to",
                None => "a question is open:",
            };
            return Ok(Some(format!("{what} {}", q.question)));
        }
        let steps = Card::of(self, work, Some(head))?.steps;
        let before = steps.into_iter().find(|s| s.when == When::Before);
        Ok(before.map(|s| format!("a step comes before the merge: {}", s.what)))
    }

    /// Whether a diff or a review of the lane was not measured against the default branch, or does
    /// not say: a PR retargeted since then merges the layers below too, which that one did not read.
    fn read_on_a_layer(&self, work: i64) -> Result<bool, LedgerError> {
        let sql = "SELECT EXISTS (SELECT 1 FROM events WHERE lane_id = ?1
             AND kind = 'check.finished' AND payload_json->>'$.producer.kind' = 'harness'
             AND payload_json->>'$.carried_from' IS NULL
             AND CASE payload_json->>'$.check'
                 WHEN 'diff' THEN coalesce(payload_json->>'$.base', 'refs/') LIKE 'refs/%'
                 WHEN 'review' THEN payload_json->'$.stack' IS NOT 'null'
                 WHEN ?2 THEN payload_json->'$.stack' IS NOT 'null' END)";
        Ok(self
            .conn()
            .query_row(sql, params![work, HIGH_RISK], |r| r.get(0))?)
    }

    /// Of every part the high-risk review read: a later one answers for what changed since alone.
    fn one_way_door(&self, work: i64) -> Result<Option<String>, LedgerError> {
        let mut stmt = self.conn().prepare(
            "SELECT payload_json->'$.one_way' FROM events WHERE lane_id = ?1
               AND kind = 'check.finished' AND payload_json->>'$.check' = ?2
               AND payload_json->>'$.complete' = 1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![work, HIGH_RISK], |r| r.get::<_, Option<String>>(0))?;
        for row in rows {
            let answer = row?.map(|a| serde_json::from_str::<Value>(&a));
            let answer = answer.transpose().map_err(std::io::Error::other)?;
            let answer = answer.unwrap_or_default();
            if answer == UNCHANGED {
                continue;
            }
            for (key, does) in DOORS {
                let says = match answer[key].as_str() {
                    Some("no") => continue,
                    Some("yes") => "says it",
                    Some("not_sure") => "is not sure whether it",
                    _ => "did not say whether it",
                };
                return Ok(Some(format!("the high-risk review {says} {does}")));
            }
        }
        Ok(None)
    }

    /// Why the suites of the tests and the smoke do not all count as passed on `head`. The newest run
    /// of a machine on `head` itself says it. With none there, a suite left out of any run of the
    /// lane counts as not run: which of them `head` stands on is never guessed.
    fn suite_left(&self, work: i64, head: &str) -> Result<Option<String>, LedgerError> {
        if let Some(why) = self.suites_refusal(work, head)? {
            return Ok(Some(why));
        }
        // Those that need a Mac and `suites_refusal` found passed.
        let on_mac = self.suites(work, head)?;
        let mut stmt = self.conn().prepare(&format!(
            "SELECT instr(payload_json->>'$.head_sha', ?3) = 1, payload_json FROM events
              WHERE lane_id = ?1 AND kind = 'check.finished' AND payload_json->>'$.check' = ?2
                AND payload_json->>'$.producer.kind' = 'harness'
                AND payload_json->'$.ci' IS NULL AND payload_json->'$.{}' IS NULL
              ORDER BY id DESC",
            suites::ONLY
        ))?;
        for check in ["tests", "smoke"] {
            let rows = stmt.query_map(params![work, check, head], |r| {
                Ok((r.get::<_, bool>(0)?, r.get::<_, String>(1)?))
            })?;
            let (mut runs, mut on_head) = (Vec::new(), false);
            for row in rows {
                let (on, p) = row?;
                let p: Value = serde_json::from_str(&p).map_err(std::io::Error::other)?;
                if on {
                    (runs, on_head) = (vec![p], true);
                    break;
                }
                runs.push(p);
            }
            for p in &runs {
                // A run elsewhere can have failed on code that was dropped since.
                if on_head && p["result"] == "fail" {
                    return Ok(Some(format!("the {check} failed on a machine")));
                }
                let passed =
                    |s: &Value| check == "tests" && on_mac.iter().any(|m| s["name"] == m.name);
                let mut left = p["not_run"].as_array().into_iter().flatten();
                if let Some(s) = left.find(|s| !passed(s)) {
                    let text = |key: &str| s[key].as_str().unwrap_or_default();
                    let (name, why) = (text("name"), text("why"));
                    return Ok(Some(format!("not run, {name} ({check}): {why}")));
                }
            }
        }
        Ok(None)
    }

    /// Right before GitHub merges, so that a merge another command records is listed too.
    pub(crate) fn standing_record(
        &self,
        actor: &Actor,
        (work, pr): (i64, &str),
        head: &str,
    ) -> Checked<Recorded> {
        let card = Card::of(self, work, Some(head))?;
        let rest = [
            ("pr".to_string(), json!(pr)),
            ("changes".into(), json!(card.solution)),
            ("why".into(), json!(card.problem)),
        ];
        let payload = Payload {
            check: Some(RECORD.into()),
            outcome: Some("ran".into()),
            head_sha: Some(head.into()),
            rest: rest.into_iter().collect(),
            ..Payload::default()
        };
        self.session_check(actor, work, payload, false)
    }

    /// The merges of the last 14 days under the approval, newest first.
    pub fn standing_merges(&self, repo: Option<&str>) -> Result<Vec<StandingMerge>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT lanes.id, source_id, {LANE_REPO} AS repo, title, m.payload_json->>'$.pr',
                    m.payload_json->>'$.merged_at', s.payload_json->>'$.changes',
                    s.payload_json->>'$.why', m.payload_json->>'$.merge_sha'
               FROM events m JOIN lanes ON lanes.id = m.lane_id
               JOIN events s ON s.id = m.payload_json->>'$.standing'
              WHERE m.kind = 'pr.merged' AND (?1 IS NULL OR repo = ?1 COLLATE NOCASE)
                AND m.payload_json->>'$.merged_at'
                  > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-{LISTED_DAYS} days')
              ORDER BY m.id DESC"
        ))?;
        let rows = stmt.query_map([repo], |r| {
            let sha: String = r.get(8)?;
            Ok(StandingMerge {
                work_id: r.get(0)?,
                key: r.get(1)?,
                repo: r.get(2)?,
                title: r.get(3)?,
                pr: r.get(4)?,
                merged_at: r.get(5)?,
                changes: r.get(6)?,
                reason: r.get(7)?,
                undo: format!("a new PR with `git revert {sha}`"),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
