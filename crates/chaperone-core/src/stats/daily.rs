//! `stats --daily` (#749): what Home shows, per repo and in total.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Transaction, TransactionBehavior};
use serde_json::{Value, json};

use super::{Ev, Lane, MERGED_SINCE, Spent, UNKNOWN, median, report::named};
use crate::ledger::{Checked, Ledger, LedgerError, check_schema};
use crate::risk::Tier;
use crate::usage::new_cached_total;
use crate::work::OWNER_UI;

const DAYS: usize = 14;
const WEEK: usize = 7;

/// How a merge was recorded, and what the owner did on the lane since the one before it.
#[derive(Default)]
pub(super) struct Recorded {
    pub by: Option<String>,
    pub full_send: bool,
    pub owner_did: BTreeSet<&'static str>,
}

struct Merged {
    work: i64,
    at: String,
    repo: String,
    hours: Option<f64>,
    tokens: Option<f64>,
    without_owner: bool,
}

fn is_owner(agent: Option<&str>) -> bool {
    matches!(agent, Some("owner" | OWNER_UI))
}

impl Ev {
    /// Which of the acts #834 counts as stepping in this is. `overrule`: the newest question that
    /// tells the lane of an overruled choice.
    pub(super) fn owner_did(&self, overrule: Option<i64>) -> Option<&'static str> {
        let p = &self.payload;
        let text = |k: &str| p[k].as_str();
        if self.kind == "attention.recorded" {
            return match text("type").filter(|_| p["by"] == "owner")? {
                "answered" if overrule.is_some() && p["answers"].as_i64() == overrule => {
                    Some("overruled")
                }
                "answered" => Some("answered"),
                "sent_back" => Some("sent_back"),
                _ => None,
            };
        }
        if !is_owner(self.agent.as_deref()) && p.get("said").is_none() {
            return None;
        }
        match self.kind.as_str() {
            "merge.approved" => Some("approved"),
            "lane.taken_over" => Some("taken_over"),
            "lane.reopened" => Some("reopened"),
            "lane.cancelled" => Some("cancelled"),
            "lane.ready_overridden" => Some("overruled"),
            "check.finished" if text("reason") == Some("overturned") => Some("overruled"),
            "check.finished"
                if text("reason") == Some("waived")
                    || text("check").is_some_and(|c| c.ends_with("_waiver")) =>
            {
                Some("waived")
            }
            // A recheck's ruling is the harness's, whoever ran it.
            "finding.updated" if p.get("label").is_none() && p["producer"]["kind"] != "harness" => {
                match text("status")? {
                    "waived" => Some("waived"),
                    "answered" => Some("answered"),
                    "disputed" | "refuted" | "verified" => Some("overruled"),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

impl Ledger {
    /// The last 14 local days at `now`, today and the last 7 days each beside the time before
    /// until the same hour, and the PRs merged in them.
    pub fn daily(&self, now: &str) -> Checked<Value> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Deferred)?;
        check_schema(&tx)?;
        let sql = "SELECT date(?1, 'localtime'),
            strftime('%Y-%m-%dT%H:%M:%fZ', ?1, 'localtime', '-1 day', 'utc'),
            strftime('%Y-%m-%dT%H:%M:%fZ', ?1, 'localtime', '-7 days', 'utc')";
        let read = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        let (today, day_ago, week_ago): (String, String, String) =
            tx.query_row(sql, [now], read)?;
        let days = match self.local_days(Some(&today), DAYS - 1)? {
            Ok(days) => days,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let start = |back: usize| days[DAYS - 1 - back].1.as_str();
        let (first, end) = (start(DAYS - 1), days[DAYS].1.as_str());

        let (mut merged, mut prs) = (Vec::new(), Vec::new());
        for lane in &self.load(MERGED_SINCE, &first)? {
            let mut spent = Spent::default();
            lane.steps.values().for_each(|step| spent.add(step));
            let [tokens, ..] = new_cached_total(&spent.json());
            let tokens = tokens.map(|n| n as f64 / lane.merged.len() as f64);
            let at = lane.merged_at().filter(|at| (first..end).contains(at));
            let Some(at) = at else {
                continue;
            };
            let hours = lane.row().claim_to_merge_h;
            for pr in lane.merged.keys() {
                let mut row = named(&tx, lane)?;
                let stepped_in = self.stepped_in(lane, pr)?;
                merged.push(Merged {
                    work: lane.id,
                    at: at.into(),
                    repo: row["repo"].as_str().unwrap_or(UNKNOWN).into(),
                    hours,
                    tokens,
                    without_owner: stepped_in.is_empty(),
                });
                row["pr"] = json!(pr);
                row["merged_at"] = json!(at);
                row["start_to_merge_h"] = json!(hours);
                row["new_tokens"] = json!(tokens.map(|n| n.round() as i64));
                row["stepped_in"] = json!(stepped_in);
                prs.push(row);
            }
        }
        prs.sort_by(|a, b| a["merged_at"].as_str().cmp(&b["merged_at"].as_str()));

        let numbers = |of: &[&Merged]| {
            let each = days.windows(2).map(|day| {
                let mut row = period(of, &day[0].1, &day[1].1);
                row["day"] = json!(day[0].0);
                row
            });
            json!({
                "days": each.collect::<Vec<_>>(),
                "today": {"now": period(of, start(0), now),
                    "before": period(of, start(1), &day_ago)},
                "week": {"now": period(of, start(WEEK - 1), now),
                    "before": period(of, first, &week_ago)},
            })
        };
        let mut repos: BTreeMap<String, Vec<&Merged>> = BTreeMap::new();
        for m in &merged {
            repos.entry(m.repo.to_lowercase()).or_default().push(m);
        }
        let repos = repos.values().map(|of| {
            let mut row = numbers(of);
            row["repo"] = json!(of[0].repo);
            row
        });
        let repos: Vec<Value> = repos.collect();
        let total = numbers(&merged.iter().collect::<Vec<_>>());
        Ok(Ok(
            json!({"now": now, "total": total, "repos": repos, "prs": prs}),
        ))
    }

    fn stepped_in(&self, lane: &Lane, pr: &str) -> Result<BTreeSet<&'static str>, LedgerError> {
        let Some(merge) = lane.recorded.get(pr) else {
            return Ok(BTreeSet::new());
        };
        let mut did = merge.owner_did.clone();
        // GitHub's "Update branch" makes a merged head nobody measured: the newest diff's, then.
        let risk = self.risk(lane.id, "")?;
        let by = merge.by.as_deref();
        // GitHub's own merge names nobody: above the tier it needed the owner's yes.
        let their_yes = risk.tier > risk.orchestrator
            && by != Some("orchestrator")
            && !merge.full_send
            && !did.contains("approved");
        if risk.orchestrator != Tier::None && (is_owner(by) || their_yes) {
            did.insert("merged");
        }
        Ok(did)
    }
}

fn period(of: &[&Merged], start: &str, end: &str) -> Value {
    let of = of.iter().filter(|m| (start..end).contains(&&*m.at));
    let of: Vec<&Merged> = of.copied().collect();
    let number = |value: Value, of: &[&Merged]| {
        let lanes: BTreeSet<i64> = of.iter().map(|m| m.work).collect();
        json!({"value": value, "lanes": lanes})
    };
    let known = |f: &dyn Fn(&Merged) -> bool| -> Vec<&Merged> {
        of.iter().copied().filter(|m| f(m)).collect()
    };
    let without = known(&|m| m.without_owner);
    let timed = known(&|m| m.hours.is_some());
    // Once a lane, as `stats` takes its median.
    let hours: BTreeMap<i64, f64> = (timed.iter())
        .filter_map(|m| Some((m.work, m.hours?)))
        .collect();
    let counted = known(&|m| m.tokens.is_some());
    let tokens: f64 = counted.iter().filter_map(|m| m.tokens).sum();
    let mean = (!counted.is_empty()).then(|| (tokens / counted.len() as f64).round() as i64);
    json!({
        "start": start,
        "end": end,
        "merged": number(json!(of.len()), &of),
        "without_owner": number(json!(without.len()), &without),
        "start_to_merge_h": number(median(hours.into_values().collect()), &timed),
        "new_tokens_per_pr": number(json!(mean), &counted),
    })
}
