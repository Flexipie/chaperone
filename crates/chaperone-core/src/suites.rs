//! The suites of a lane's tests that need a Mac when its own machine is none (#727): what each
//! waits for or came to, from the results alone.

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ledger::{Ledger, LedgerError, Payload};
use crate::merge::short;
use crate::verdict;

/// On a `tests` result that ran its `suites` alone: the rest ran on the lane's machine.
pub const ONLY: &str = "only_suites";
/// Of a suite's past runs on a machine, how many its median is over.
const TIMED: usize = 9;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Suite {
    pub name: String,
    /// The commit it has to pass on.
    pub commit: String,
    /// The `needs` of its profile table.
    pub needs: Value,
    /// None while it waits.
    pub ran: Option<SuiteRun>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SuiteRun {
    pub event: i64,
    pub passed: bool,
    pub machine: String,
    pub at: String,
    pub evidence: Option<String>,
}

struct Run {
    id: i64,
    at: String,
    p: Payload,
}

impl Run {
    fn on(&self, sha: &str) -> bool {
        self.p.head_sha.as_deref() == Some(sha)
    }

    fn list(&self, key: &str) -> &[Value] {
        let list = self.p.rest.get(key).and_then(Value::as_array);
        list.map_or(&[], Vec::as_slice)
    }
}

/// Whether `p` is a pass of suites alone, which says nothing of the rest of the tests.
pub(crate) fn passed_alone(p: &Payload) -> bool {
    p.rest.get(ONLY) == Some(&json!(true)) && p.rest.get("result") == Some(&json!("pass"))
}

/// The key of the `nudged` that tells a lane of the failed suite run `event`.
pub fn told_key(event: i64) -> String {
    format!("suite:{event}")
}

impl Ledger {
    /// The suites that need a Mac on lane `work`'s commit `head`. A commit its tests are carried
    /// to keeps the result of the one they ran on; one that only merges the base needs its own.
    pub fn suites(&self, work: i64, head: &str) -> Result<Vec<Suite>, LedgerError> {
        let mut stmt = self.conn().prepare_cached(
            "SELECT id, at, payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
               AND payload_json->>'$.check' = 'tests' AND payload_json->>'$.producer.kind' = 'harness'
             ORDER BY id",
        )?;
        let mut runs = Vec::new();
        for row in stmt.query_map([work], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))
        })? {
            let (id, at, p) = row?;
            let p = serde_json::from_str(&p).map_err(std::io::Error::other)?;
            runs.push(Run { id, at, p });
        }
        let whole: Option<String> = self
            .conn()
            .query_row(
                "SELECT payload_json->>'$.head_sha' AS sha FROM events
                  WHERE lane_id = ?1 AND kind = 'check.finished' AND ?2 != ''
                    AND substr(sha, 1, length(?2)) = ?2 ORDER BY length(sha) DESC LIMIT 1",
                params![work, head],
                |r| r.get(0),
            )
            .optional()?;
        let Some(mut from) = whole else {
            return Ok(Vec::new());
        };
        // It, then those whose tests it carries, up to the first that merged the base.
        let (mut same, mut merged_base) = (vec![from.clone()], false);
        let (mut left, mut found) = (runs.len() + 1, None);
        while found.is_none() && left > 0 {
            left -= 1;
            let own = |r: &&Run| {
                r.on(&from) && !r.p.rest.contains_key(ONLY) && !r.p.rest.contains_key("ci")
            };
            found = runs.iter().rfind(own);
            if found.is_some() {
                break;
            }
            let Some((_, diff)) = verdict::newest(self, work, "diff", &from)? else {
                break;
            };
            let carried = diff.rest.get("tests_carried_from").and_then(Value::as_str);
            let merged = diff.rest.get("tests_left_to_ci");
            let merged = merged.and_then(|l| l["from"].as_str());
            let Some(earlier) = carried.or(merged) else {
                break;
            };
            merged_base |= carried.is_none();
            if !merged_base {
                same.push(earlier.into());
            }
            from = earlier.into();
        }
        let not_run = found.map_or(&[][..], |r| r.list("not_run"));
        let need_mac = not_run
            .iter()
            .filter(|s| s["needs"]["system"] == "macos")
            .filter_map(|s| Some((s["name"].as_str()?, &s["needs"])));
        let suite = |(name, needs): (&str, &Value)| {
            let has = |r: &&Run| {
                let on = same.iter().any(|sha| r.on(sha));
                on && r.list("suites").iter().any(|s| s == name)
            };
            let run = runs.iter().rfind(has);
            // GitHub may never have had an earlier one: it waits for the lane's own commit.
            let commit = run.and_then(|r| r.p.head_sha.as_ref()).unwrap_or(&same[0]);
            let ran = run.map(|run| {
                let machine = run.p.rest.get("machine");
                let machine = machine.and_then(|m| m["name"].as_str());
                SuiteRun {
                    event: run.id,
                    passed: run.p.rest.get("result") == Some(&json!("pass")),
                    machine: machine.unwrap_or("?").into(),
                    at: run.at.clone(),
                    evidence: run.p.evidence_ref.clone(),
                }
            });
            Suite {
                name: name.into(),
                commit: commit.clone(),
                needs: needs.clone(),
                ran,
            }
        };
        Ok(need_mac.map(suite).collect())
    }

    /// Whether lane `work` was told of the failed suite run `event`.
    pub fn suite_told(&self, work: i64, event: i64) -> Result<bool, LedgerError> {
        let sql = "SELECT EXISTS (SELECT 1 FROM events WHERE idempotency_key = ?1)";
        let key = format!("attention:{work}:nudged:{}", told_key(event));
        Ok(self.conn().query_row(sql, [key], |r| r.get(0))?)
    }

    /// Why the suites of lane `work` keep `head` from being merged, by anyone.
    pub(crate) fn suites_refusal(
        &self,
        work: i64,
        head: &str,
    ) -> Result<Option<String>, LedgerError> {
        let suites = self.suites(work, head)?;
        let failed = suites.iter().find_map(|s| {
            let run = s.ran.as_ref().filter(|r| !r.passed)?;
            let (name, at) = (&s.name, short(&s.commit));
            Some(format!(
                "{name} failed on {} at {at}: the lane fixes it and hands off again",
                run.machine
            ))
        });
        let waits: Vec<_> = suites.iter().filter(|s| s.ran.is_none()).collect();
        Ok(failed.or_else(|| {
            let first = waits.first()?;
            let names: Vec<_> = waits.iter().map(|s| &*s.name).collect();
            Some(format!(
                "it waits for a Mac: {} has not run on {} yet, and one that is awake runs it by \
                 itself. `chaperone lane {work}` says where it is",
                names.join(", "),
                short(&first.commit)
            ))
        }))
    }

    /// How long suite `name` of `repo` took on each machine: the median of its last runs, in ms.
    pub fn suite_times(&self, repo: &str, name: &str) -> Result<Vec<(String, i64)>, LedgerError> {
        let mut stmt = self.conn().prepare_cached(
            "SELECT e.payload_json->>'$.machine.name', e.payload_json->>'$.elapsed_ms'
               FROM events e JOIN lanes l ON l.id = e.lane_id
              WHERE e.kind = 'check.finished' AND l.repo_slug = ?1 COLLATE NOCASE
                AND e.payload_json->>'$.only_suites' = 1 AND e.payload_json->>'$.suites[0]' = ?2
                AND e.payload_json->>'$.elapsed_ms' IS NOT NULL ORDER BY e.id DESC",
        )?;
        let mut times: Vec<(String, Vec<i64>)> = Vec::new();
        for row in stmt.query_map([repo, name], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (machine, ms): (String, i64) = row?;
            match times.iter_mut().find(|(m, _)| *m == machine) {
                Some((_, of)) if of.len() < TIMED => of.push(ms),
                Some(_) => {}
                None => times.push((machine, vec![ms])),
            }
        }
        let median = |mut of: Vec<i64>| {
            of.sort_unstable();
            of[of.len() / 2]
        };
        Ok(times.into_iter().map(|(m, of)| (m, median(of))).collect())
    }
}
