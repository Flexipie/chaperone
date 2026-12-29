//! `stats --daily`: which PRs each period counts, and what counts as the owner stepping in.

mod common;

use chaperone_core::ledger::Ledger;
use chaperone_core::stats::Cohort;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const HEAD: &str = "abc1234def";

struct Setup {
    _dir: tempfile::TempDir,
    db: Connection,
    ledger: Ledger,
    /// The UTC start of each local day from 2026-06-03 to 2026-06-11.
    starts: Vec<String>,
}

const TODAY: usize = 7;

impl Setup {
    fn new() -> Setup {
        let (dir, path, ledger) = common::ledger();
        let (_, starts) = ledger.report_ends(Some("2026-06-10")).unwrap().unwrap();
        let db = Connection::open(path).unwrap();
        Setup {
            _dir: dir,
            db,
            ledger,
            starts,
        }
    }

    /// `by` after the start of day `n` of `starts`.
    fn at(&self, n: usize, by: &str) -> String {
        let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, ?2)";
        self.db
            .query_row(sql, [&self.starts[n], by], |r| r.get(0))
            .unwrap()
    }

    fn event(&self, lane: i64, agent: &str, at: &str, kind: &str, p: Value) -> i64 {
        self.keyed(lane, agent, at, kind, p, None)
    }

    fn keyed(
        &self,
        lane: i64,
        agent: &str,
        at: &str,
        kind: &str,
        p: Value,
        key: Option<&str>,
    ) -> i64 {
        let sql = "INSERT INTO events (lane_id, actor_agent, actor_session, kind, payload_json, at,
            idempotency_key) VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6)";
        let row = params![lane, agent, kind, p.to_string(), at, key];
        self.db.execute(sql, row).unwrap();
        self.db.last_insert_rowid()
    }

    /// A lane of `repo` claimed as day 0 of `starts` begins, with a measured `tier` and `limit`.
    fn lane(&self, repo: &str, tier: &str, limit: &str) -> i64 {
        let at = &self.starts[0];
        self.db
            .execute(
                "INSERT INTO lanes (title, source, repo_slug, kind, pr_flow, pipeline_id, status,
                    head_event_id, created_at, updated_at)
                 VALUES ('t', 'github', ?1, 'code', 'pr', 'lean8', 'review', 0, ?2, ?2)",
                [repo, at],
            )
            .unwrap();
        let id = self.db.last_insert_rowid();
        self.event(id, "a", at, "lane.claimed", json!({}));
        let risk = json!({"tier": tier, "why": "w", "orchestrator": limit});
        let diff = json!({"check": "diff", "outcome": "ran", "head_sha": HEAD, "risk": risk,
            "producer": {"kind": "harness"}});
        self.event(id, "a", at, "check.finished", diff);
        id
    }

    fn merged(&self, lane: i64, pr: &str, by: &str, at: &str) {
        self.event(lane, "a", at, "pr.opened", json!({"pr": pr}));
        let p = json!({"pr": pr, "head_sha": HEAD, "merged_at": at});
        self.event(lane, by, at, "pr.merged", p);
    }

    /// The answer 15 hours into 2026-06-10.
    fn daily(&self) -> Value {
        let now = self.at(TODAY, "+15 hours");
        let prs = self.ledger.merged_prs(&now).unwrap();
        self.ledger.daily(&now, "here", prs).unwrap().unwrap()
    }
}

fn by_pr(out: &Value) -> Vec<(&str, Vec<&str>)> {
    let prs = out["prs"].as_array().unwrap().iter();
    let did = |p: &Value| p["stepped_in"].as_array().unwrap().len();
    prs.map(|p| {
        let words = (0..did(p)).map(|i| p["stepped_in"][i].as_str().unwrap());
        (p["pr"].as_str().unwrap(), words.collect())
    })
    .collect()
}

#[test]
fn a_merge_is_on_its_local_day_and_a_time_before_ends_at_the_same_hour() {
    let s = Setup::new();
    let lanes: Vec<i64> = (0..6).map(|_| s.lane("o/r", "low", "low")).collect();
    let merges = [
        (TODAY, "-0.001 seconds"),
        (TODAY, "+0 seconds"),
        (TODAY - 1, "+15 hours"),
        (0, "+14 hours"),
        (0, "+15 hours"),
        (0, "-8 days"),
    ];
    for (lane, (day, by)) in lanes.iter().zip(merges) {
        s.merged(*lane, &format!("o/r#{lane}"), "queue", &s.at(day, by));
    }
    let out = s.daily();
    let total = &out["total"];
    let days = total["days"].as_array().unwrap();
    assert_eq!(days.len(), 14);
    assert_eq!(days[13]["day"], "2026-06-10");
    assert_eq!(days[13]["merged"], json!({"value": 1, "lanes": [2]}));
    assert_eq!(days[12]["merged"], json!({"value": 2, "lanes": [1, 3]}));
    assert_eq!(days[6]["merged"]["lanes"], json!([4, 5]));
    assert_eq!(total["today"]["now"]["merged"]["lanes"], json!([2]));
    assert_eq!(total["today"]["before"]["merged"]["value"], 0);
    assert_eq!(total["week"]["now"]["merged"]["lanes"], json!([1, 2, 3]));
    assert_eq!(total["week"]["before"]["merged"]["lanes"], json!([4]));
    assert_eq!(out["prs"].as_array().unwrap().len(), 5);
}

#[test]
fn whose_merge_it_was_depends_on_the_tier_and_the_repo() {
    let s = Setup::new();
    let merges = [
        ("medium", "medium", "queue", json!([])),
        ("high", "medium", "queue", json!(["merged"])),
        ("high", "medium", "orchestrator", json!([])),
        ("low", "medium", "owner", json!(["merged"])),
        ("high", "none", "owner", json!([])),
        ("high", "none", "queue", json!([])),
    ];
    for (n, (tier, limit, by, _)) in merges.iter().enumerate() {
        let lane = s.lane(if *limit == "none" { "o/mine" } else { "o/r" }, tier, limit);
        s.merged(lane, &format!("p#{n}"), by, &s.at(TODAY, "+1 hour"));
    }
    let sent = s.lane("o/r", "high", "medium");
    let p = json!({"pr": "p#6", "head_sha": HEAD, "merged_at": s.at(TODAY, "+1 hour"),
        "full_send": {"event": 1, "by": "owner", "at": s.starts[0]}});
    s.event(sent, "a", &s.starts[0], "pr.opened", json!({"pr": "p#6"}));
    s.event(sent, "queue", &s.at(TODAY, "+1 hour"), "pr.merged", p);

    let out = s.daily();
    for (n, (.., did)) in merges.iter().enumerate() {
        assert_eq!(out["prs"][n]["stepped_in"], *did, "{n}");
    }
    assert_eq!(out["prs"][6]["stepped_in"], json!([]), "full send");
    let without = |repo: &Value| repo["today"]["now"]["without_owner"]["lanes"].clone();
    assert_eq!(out["repos"][0]["repo"], "o/mine");
    assert_eq!(without(&out["repos"][0]), json!([5, 6]));
    assert_eq!(without(&out["repos"][1]), json!([1, 3, 7]));
    assert_eq!(without(&out["total"]), json!([1, 3, 5, 6, 7]));
}

#[test]
fn a_pr_says_by_what_the_owner_stepped_in_and_not_what_an_orchestrator_did() {
    let s = Setup::new();
    let answer = |by: &str| json!({"type": "answered", "by": by, "answers": 1, "note": "n"});
    let finding = |status: &str| json!({"finding_key": "k", "status": status});
    let waiver = |reason: Value| json!({"check": "rounds_waiver", "reason": reason});
    let said = json!({"finding_key": "k", "status": "waived", "said": {"words": "yes"}});
    let label = json!({"finding_key": "k", "status": "verified", "label": "wrong"});
    let recheck = json!({"finding_key": "k", "status": "refuted", "producer": {"kind": "harness"}});
    let back = |by: &str| json!({"type": "sent_back", "by": by, "round": 1});
    let attention = "attention.recorded";
    let acts = [
        ("orchestrator", attention, answer("orchestrator"), vec![]),
        ("owner", attention, answer("owner"), vec!["answered"]),
        ("a", attention, answer("owner"), vec!["answered"]),
        ("orchestrator", attention, back("orchestrator"), vec![]),
        ("owner-ui", attention, back("owner"), vec!["sent_back"]),
        ("owner", "merge.approved", json!({}), vec!["approved"]),
        (
            "owner",
            "check.finished",
            waiver(json!(null)),
            vec!["waived"],
        ),
        ("a", "check.finished", waiver(json!(null)), vec![]),
        (
            "owner",
            "check.finished",
            waiver(json!("overturned")),
            vec!["overruled"],
        ),
        ("a", "finding.updated", said, vec!["waived"]),
        ("orchestrator", "finding.updated", finding("waived"), vec![]),
        (
            "owner",
            "finding.updated",
            finding("verified"),
            vec!["overruled"],
        ),
        ("owner", "finding.updated", label, vec![]),
        ("owner", "finding.updated", recheck, vec![]),
        ("owner-ui", "lane.reopened", json!({}), vec!["reopened"]),
        ("queue", "lane.reopened", json!({}), vec![]),
        ("owner", "lane.taken_over", json!({}), vec!["taken_over"]),
        ("owner-ui", "lane.cancelled", json!({}), vec!["cancelled"]),
    ];
    let merged_at = s.at(TODAY, "+1 hour");
    for (n, (agent, kind, p, _)) in acts.iter().enumerate() {
        let lane = s.lane("o/r", "low", "low");
        s.event(lane, agent, &s.starts[1], kind, p.clone());
        s.event(lane, agent, &s.starts[2], kind, p.clone());
        s.merged(lane, &format!("p#{n}"), "orchestrator", &merged_at);
    }
    let lane = s.lane("o/r", "low", "low");
    let key = format!("attention:{lane}:asked:overruled:9");
    let ask = json!({"type": "asked", "by": "orchestrator"});
    let asked = s.keyed(lane, "owner", &s.starts[1], attention, ask, Some(&key));
    let told = json!({"type": "answered", "by": "owner", "answers": asked});
    s.event(lane, "owner", &s.starts[1], attention, told);
    s.merged(lane, "p#overruled", "orchestrator", &merged_at);

    let out = s.daily();
    let did = by_pr(&out);
    for (n, (agent, kind, p, want)) in acts.iter().enumerate() {
        assert_eq!(did[n].1, *want, "{agent} {kind} {p}");
    }
    assert_eq!(did[acts.len()], ("p#overruled", vec!["overruled"]));
}

#[test]
fn tokens_are_new_ones_and_a_pr_with_none_reported_is_in_no_token_number() {
    let s = Setup::new();
    let spent = [Some(100), Some(301), None];
    for tokens in spent {
        let lane = s.lane("o/r", "low", "low");
        if let Some(n) = tokens {
            let p = json!({"source": "parent", "session_id": "s", "uncached_input": n,
                "cache_write": 20, "cache_read": 9000, "output": 3, "input_total": 9000 + n + 20});
            s.event(lane, "a", &s.starts[0], "usage.reported", p);
        }
        s.merged(lane, &format!("p#{lane}"), "queue", &s.at(TODAY, "+1 hour"));
    }
    let out = s.daily();
    let now = &out["total"]["today"]["now"];
    assert_eq!(
        now["new_tokens_per_pr"],
        json!({"value": 224, "lanes": [1, 2]})
    );
    assert_eq!(out["prs"][2]["new_tokens"], Value::Null);
    assert_eq!(now["merged"]["value"], 3);
    let yesterday = &out["total"]["today"]["before"];
    assert_eq!(
        yesterday["new_tokens_per_pr"],
        json!({"value": null, "lanes": []})
    );
}

#[test]
fn a_lane_with_two_prs_counts_once_both_are_merged_the_same_everywhere() {
    let s = Setup::new();
    let lane = s.lane("o/r", "low", "low");
    let opened = |pr: &str| json!({"pr": pr});
    let spent = |n: i64, at: &str| {
        let p = json!({"source": "parent", "session_id": "s", "uncached_input": n});
        s.event(lane, "a", at, "usage.reported", p);
    };
    spent(100, &s.starts[0]);
    s.merged(lane, "p#1", "queue", &s.at(TODAY - 1, "+1 hour"));
    s.event(
        lane,
        "owner",
        &s.at(TODAY - 1, "+2 hours"),
        "lane.reopened",
        json!({}),
    );
    spent(900, &s.at(TODAY - 1, "+2 hours"));
    assert_eq!(s.daily()["prs"][0]["new_tokens"], 100);
    s.event(
        lane,
        "a",
        &s.at(TODAY - 1, "+3 hours"),
        "pr.opened",
        opened("p#2"),
    );

    let counted = || {
        let daily = s.daily();
        let days = s.ledger.day_reports(&s.starts).unwrap().unwrap();
        let cohort = Cohort::MergedSince(s.starts[0].clone());
        let stats = s.ledger.stats(&cohort, false).unwrap().unwrap()["cohort"].take();
        let of = |day: usize| {
            let numbers = &daily["total"]["days"][day + 6];
            let reported = days[day]["lanes"].as_array().unwrap().len();
            (numbers["merged"]["value"].as_u64().unwrap(), reported)
        };
        let hours = daily["total"]["week"]["now"]["start_to_merge_h"]["value"].clone();
        assert_eq!(hours, stats["claim_to_merge_h_median"]);
        (of(TODAY - 1), of(TODAY), stats["merged"].as_u64().unwrap())
    };
    assert_eq!(counted(), ((0, 0), (0, 0), 0));
    s.merged(lane, "p#2", "queue", &s.at(TODAY, "+1 hour"));
    assert_eq!(counted(), ((0, 0), (2, 1), 1));
    let out = s.daily();
    assert_eq!(by_pr(&out), [("p#1", vec![]), ("p#2", vec!["reopened"])]);
    assert_eq!(
        [&out["prs"][0]["new_tokens"], &out["prs"][1]["new_tokens"]],
        [100, 900]
    );
}

#[test]
fn a_merged_head_nobody_measured_has_the_tier_of_the_lanes_newest_diff() {
    let s = Setup::new();
    let lane = s.lane("o/mine", "high", "none");
    let at = s.at(TODAY, "+1 hour");
    let p = json!({"pr": "p#1", "head_sha": "fff9999", "merged_at": at});
    s.event(lane, "a", &at, "pr.opened", json!({"pr": "p#1"}));
    s.event(lane, "queue", &at, "pr.merged", p);
    assert_eq!(s.daily()["prs"][0]["stepped_in"], json!([]));
}

#[test]
fn a_pr_closed_and_replaced_does_not_keep_the_merged_one_out() {
    let s = Setup::new();
    let lane = s.lane("o/r", "low", "low");
    s.event(lane, "a", &s.starts[0], "pr.opened", json!({"pr": "p#1"}));
    s.merged(lane, "p#2", "queue", &s.at(TODAY, "+1 hour"));
    let days = s.ledger.day_reports(&s.starts).unwrap().unwrap();
    let cohort = Cohort::Work(vec![lane]);
    let stats = s.ledger.stats(&cohort, false).unwrap().unwrap();
    assert_eq!(by_pr(&s.daily()), [("p#2", vec![])]);
    assert_eq!(days[TODAY]["lanes"].as_array().unwrap().len(), 1);
    assert_eq!(stats["cohort"]["merged"], 1);
}

#[test]
fn each_pr_of_a_lane_has_the_tier_of_its_own_head() {
    let s = Setup::new();
    let lane = s.lane("o/r", "high", "medium");
    s.merged(lane, "p#1", "queue", &s.at(TODAY, "+1 hour"));
    let diff = json!({"check": "diff", "outcome": "ran", "head_sha": "fff9999",
        "risk": {"tier": "low", "why": "w", "orchestrator": "medium"}, "producer": {"kind": "harness"}});
    s.event(lane, "a", &s.at(TODAY, "+2 hours"), "check.finished", diff);
    let at = s.at(TODAY, "+3 hours");
    s.event(lane, "a", &at, "pr.opened", json!({"pr": "p#2"}));
    let p = json!({"pr": "p#2", "head_sha": "fff9999", "merged_at": at});
    s.event(lane, "queue", &at, "pr.merged", p);
    assert_eq!(
        by_pr(&s.daily()),
        [("p#1", vec!["merged"]), ("p#2", vec![])]
    );
}

#[test]
fn the_median_over_machines_is_of_the_lanes_behind_it() {
    let s = Setup::new();
    let pr = |machine: &str, hours: f64, repo: Value| {
        json!({"machine": machine, "work_id": 1, "repo": repo, "pr": "p", "new_tokens": 10,
            "merged_at": s.at(TODAY, "+1 hour"), "start_to_merge_h": hours, "stepped_in": []})
    };
    let mut prs = vec![
        pr("here", 1.0, json!("o/r")),
        pr("server", 2.0, json!("O/R")),
        pr("server", 9.0, json!("o/other")),
    ];
    prs[2]["work_id"] = json!(2);
    let mut old = pr("server", 100.0, json!("o/old"));
    old["merged_at"] = json!(s.at(0, "-8 days"));
    let mut no_time = pr("server", 100.0, json!("o/none"));
    no_time["merged_at"] = Value::Null;
    prs.extend([old, no_time]);
    let now = s.at(TODAY, "+15 hours");
    let out = s.ledger.daily(&now, "here", prs).unwrap().unwrap();
    let all = json!([1, "server:1", "server:2"]);
    assert_eq!(
        out["total"]["today"]["now"]["start_to_merge_h"],
        json!({"value": 2.0, "lanes": all})
    );
    let repos = out["repos"].as_array().unwrap();
    let names: Vec<&Value> = repos.iter().map(|r| &r["repo"]).collect();
    assert_eq!(names, ["o/other", "o/r"]);
    let shared = &repos[1]["week"]["now"]["merged"];
    assert_eq!(*shared, json!({"value": 2, "lanes": [1, "server:1"]}));
    assert_eq!(out["prs"].as_array().unwrap().len(), 3);
}

#[test]
fn the_rows_for_another_machine_reach_a_day_further_back() {
    let s = Setup::new();
    let now = s.at(TODAY, "+15 hours");
    for by in ["-161 hours", "-200 hours"] {
        let lane = s.lane("o/r", "low", "low");
        s.merged(lane, &format!("p#{lane}"), "queue", &s.at(0, by));
    }
    let rows = s.ledger.merged_prs(&now).unwrap();
    let lanes: Vec<&Value> = rows.iter().map(|r| &r["work_id"]).collect();
    assert_eq!(lanes, [1]);
    assert_eq!(s.daily()["prs"], json!([]));
}
