//! `stats --daily` (#749): what Home shows, per repo and in total.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Transaction, TransactionBehavior};
use serde_json::{Value, json};

use super::{Ev, MERGED_SINCE, UNKNOWN, median, report::named};
use crate::ledger::{Checked, Ledger, LedgerError, check_schema};
use crate::risk::Tier;
use crate::work::OWNER_UI;

const DAYS: usize = 14;
const WEEK: usize = 7;

/// How a merge was recorded, and what the owner did on the lane since the one before it.
#[derive(Default)]
pub(super) struct Recorded {
    pub by: Option<String>,
    /// Full send or a standing approval let it merge without the owner's yes.
    pub no_yes: bool,
    pub owner_did: BTreeSet<&'static str>,
    /// The lane's round of work it ended.
    pub round: usize,
    /// The commit whose diff gives its tier: its head, or when nobody measured that (GitHub's
    /// "Update branch"), the newest one measured by then.
    pub measured: String,
}

struct Merged {
    /// The machine, empty for this one, and the work id there.
    lane: (String, i64),
    at: String,
    repo: String,
    hours: Option<f64>,
    tokens: Option<f64>,
    without_owner: bool,
}

impl Merged {
    fn read(pr: &Value, here: &str) -> Merged {
        let text = |k: &str| pr[k].as_str();
        let there = text("machine").filter(|m| *m != here).unwrap_or_default();
        Merged {
            lane: (there.into(), pr["work_id"].as_i64().unwrap_or_default()),
            at: text("merged_at").unwrap_or_default().into(),
            repo: text("repo").unwrap_or(UNKNOWN).into(),
            hours: pr["start_to_merge_h"].as_f64(),
            tokens: pr["new_tokens"].as_f64(),
            without_owner: pr["stepped_in"].as_array().is_some_and(Vec::is_empty),
        }
    }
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
    /// Each PR merged in the last 15 days at `now`: a day more than [`Ledger::daily`] shows, as
    /// another machine's local days begin at another hour.
    pub fn merged_prs(&self, now: &str) -> Result<Vec<Value>, LedgerError> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Deferred)?;
        check_schema(&tx)?;
        let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, ?2)";
        let first: String =
            tx.query_row(sql, [now, &format!("-{} days", DAYS + 1)], |r| r.get(0))?;
        let mut prs = Vec::new();
        for lane in &self.load(MERGED_SINCE, &first)? {
            let Some(at) = lane.merged_at() else {
                continue;
            };
            let hours = lane.row().claim_to_merge_h;
            for (pr, merge) in &lane.recorded {
                let same_round = lane.recorded.values().filter(|r| r.round == merge.round);
                let spent = lane.new_tokens.get(&merge.round);
                let tokens = spent.map(|n| *n as f64 / same_round.count() as f64);
                let mut row = named(&tx, lane)?;
                row["pr"] = json!(pr);
                row["merged_at"] = json!(at);
                row["start_to_merge_h"] = json!(hours);
                row["new_tokens"] = json!(tokens.map(|n| n.round() as i64));
                row["stepped_in"] = json!(self.stepped_in(lane.id, merge)?);
                prs.push(row);
            }
        }
        Ok(prs)
    }

    /// The last 14 local days at `now`, today and the last 7 days each beside the time before
    /// until the same hour, and those of `prs` merged in them: the [`Ledger::merged_prs`] of any
    /// machine, each row with its `machine`. `here` is this one's name.
    pub fn daily(&self, now: &str, here: &str, mut prs: Vec<Value>) -> Checked<Value> {
        let sql = "SELECT date(?1, 'localtime'),
            strftime('%Y-%m-%dT%H:%M:%fZ', ?1, 'localtime', '-1 day', 'utc'),
            strftime('%Y-%m-%dT%H:%M:%fZ', ?1, 'localtime', '-7 days', 'utc')";
        let read = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        let (today, day_ago, week_ago): (String, String, String) =
            self.conn().query_row(sql, [now], read)?;
        let days = match self.local_days(Some(&today), DAYS - 1)? {
            Ok(days) => days,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let start = |back: usize| days[DAYS - 1 - back].1.as_str();
        let (first, end) = (start(DAYS - 1), days[DAYS].1.as_str());

        prs.retain(|p| (p["merged_at"].as_str()).is_some_and(|at| (first..end).contains(&at)));
        prs.sort_by(|a, b| a["merged_at"].as_str().cmp(&b["merged_at"].as_str()));
        let merged: Vec<Merged> = prs.iter().map(|p| Merged::read(p, here)).collect();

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

    fn stepped_in(
        &self,
        work: i64,
        merge: &Recorded,
    ) -> Result<BTreeSet<&'static str>, LedgerError> {
        let mut did = merge.owner_did.clone();
        let risk = self.risk(work, &merge.measured)?;
        let by = merge.by.as_deref();
        // GitHub's own merge names nobody: above the tier it needed the owner's yes.
        let their_yes = risk.tier > risk.orchestrator
            && by != Some("orchestrator")
            && !merge.no_yes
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
        let lanes: BTreeSet<_> = of.iter().map(|m| &m.lane).collect();
        let id = |(there, work): &(String, i64)| match there.as_str() {
            "" => json!(work),
            there => json!(format!("{there}:{work}")),
        };
        let lanes: Vec<Value> = lanes.into_iter().map(id).collect();
        json!({"value": value, "lanes": lanes})
    };
    let known = |f: &dyn Fn(&Merged) -> bool| -> Vec<&Merged> {
        of.iter().copied().filter(|m| f(m)).collect()
    };
    let without = known(&|m| m.without_owner);
    let timed = known(&|m| m.hours.is_some());
    // Once a lane, as `stats` takes its median.
    let hours: BTreeMap<_, f64> = (timed.iter())
        .filter_map(|m| Some((&m.lane, m.hours?)))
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
