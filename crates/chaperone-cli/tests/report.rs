mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use chaperone_core::ledger::Ledger;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

struct Setup {
    dir: tempfile::TempDir,
    db: Connection,
    tz: &'static str,
}

const DAY: &str = "2026-06-10";
const DAY_BEFORE: &str = "2026-06-09";

fn at(time: &str) -> String {
    match time.contains('T') {
        true => format!("{time}Z"),
        false => format!("{DAY}T{time}:00.000Z"),
    }
}

impl Setup {
    fn new() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        Ledger::open_and_migrate(&path).unwrap();
        let db = Connection::open(path).unwrap();
        Setup { dir, db, tz: "UTC" }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("ledger.db")
    }

    fn event(&self, lane: Option<i64>, session: &str, time: &str, kind: &str, p: Value) -> i64 {
        let key = (kind == "session.held").then(|| format!("session.held:{session}:{time}"));
        self.db
            .execute(
                "INSERT INTO events (lane_id, kind, actor_session, idempotency_key, payload_json, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![lane, kind, session, key, p.to_string(), at(time)],
            )
            .unwrap();
        let id = self.db.last_insert_rowid();
        if let Some(lane) = lane {
            let status = p["changed"]["status"]["to"].as_str();
            let sql =
                "UPDATE lanes SET updated_at = ?2, status = coalesce(?3, status) WHERE id = ?1";
            self.db
                .execute(sql, params![lane, at(time), status])
                .unwrap();
        }
        id
    }

    fn own(&self, lane: i64, time: &str, kind: &str, p: Value) -> i64 {
        self.event(Some(lane), &format!("s{lane}"), time, kind, p)
    }

    fn lane(&self, time: &str) -> i64 {
        self.db
            .execute(
                "INSERT INTO lanes (title, source, repo_slug, kind, pr_flow, pipeline_id, status,
                                    head_event_id, created_at, updated_at)
                 VALUES ('t', 'github', 'o/r', 'code', 'pr', 'lean6', 'queued', 0, ?1, ?1)",
                [at(time)],
            )
            .unwrap();
        let id = self.db.last_insert_rowid();
        let sql = "UPDATE lanes SET source_id = 'o/r#' || id WHERE id = ?1";
        self.db.execute(sql, [id]).unwrap();
        self.own(
            id,
            time,
            "lane.claimed",
            json!({"changed": {"status": {"to": "claimed"}}}),
        );
        id
    }

    fn check(&self, lane: i64, time: &str, check: &str, mins: i64) {
        let p = json!({"check": check, "outcome": "ran", "complete": true, "head_sha": "a".repeat(40),
            "findings": [], "producer": {"kind": "harness"}, "elapsed_ms": mins * 60_000});
        self.own(lane, time, "check.finished", p);
    }

    fn handoff(&self, lane: i64, time: &str, status: &str, ready: bool) {
        let pr = json!({"to": format!("o/r#{lane}")});
        let p = json!({"handoff": {"ready": ready}, "changed": {"status": {"to": status}, "pr_ref": pr}});
        self.own(lane, time, "lane.handed_off", p);
    }

    fn merged(&self, lane: i64, time: &str) {
        let p = json!({"pr": format!("o/r#{lane}"), "head_sha": "a", "merged_at": at(time)});
        self.event(Some(lane), "owner", time, "pr.merged", p);
        self.handoff(lane, time, "done", false);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chaperone"));
        cmd.arg("--db").arg(self.path()).arg("report").args(args);
        cmd.env("TZ", self.tz).env("DAISY_CLI_READONLY", "1");
        cmd
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self
            .command(args)
            .args(["--format", "json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take()
    }

    fn day(&self) -> Value {
        self.json(&["--day", DAY])
    }

    fn merged_after_silence(&self, day: &str, mins: i64) {
        let time = |min: i64| format!("{day}T{:02}:{:02}:00.000", 8 + min / 60, min % 60);
        let lane = self.lane(&time(0));
        self.handoff(lane, &time(mins), "review", true);
        self.merged(lane, &time(mins + 1));
    }

    fn page(&self) -> String {
        let out = self.command(&["--day", DAY]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn counts(&self, day: &str, text: &str) {
        let dir = self.dir.path().join("ledger.db.counts");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{day}.json")), text).unwrap();
    }
}

fn silent(report: &Value) -> Vec<(i64, f64, bool)> {
    let rows = report["silent_lanes"].as_array().unwrap().iter();
    let row = |r: &Value| {
        let mins = r["minutes"].as_f64().unwrap();
        (r["work_id"].as_i64().unwrap(), mins, r["still"] == true)
    };
    rows.map(row).collect()
}

fn without_compared(rows: &Value) -> Value {
    let mut rows = rows.clone();
    let of = match &mut rows {
        Value::Array(rows) => rows.iter_mut().collect::<Vec<_>>(),
        rows => rows.as_object_mut().unwrap().values_mut().collect(),
    };
    for row in of {
        assert!(row.as_object_mut().unwrap().remove("compared").is_some());
    }
    rows
}

#[test]
fn a_merged_lane_has_its_times_and_the_day_their_median_and_worst() {
    let s = Setup::new();
    s.event(None, "o", "07:50", "queue.added", json!({"key": "O/R#1"}));
    let one = s.lane("08:00");
    s.check(one, "08:20", "plan_check", 1);
    s.check(one, "08:45", "tidy", 5);
    s.check(one, "09:00", "review", 15);
    s.handoff(one, "09:10", "review", true);
    s.merged(one, "09:40");
    let two = s.lane("10:00");
    s.handoff(two, "10:20", "review", true);
    s.merged(two, "11:20");
    let never_ready = s.lane("12:00");
    s.own(never_ready, "12:01", "pr.opened", json!({"pr": "o/r#3"}));
    s.merged(never_ready, "12:10");
    let waits = s.lane("12:00");
    s.handoff(waits, "12:20", "review", true);

    let r = s.day();
    let times: Vec<Vec<Option<f64>>> = (r["lanes"].as_array().unwrap().iter())
        .map(|l| {
            let names = ["queue_min", "building_min", "verify_to_ready_min"];
            let names = names
                .iter()
                .chain(&["ready_to_merged_min", "longest_silence_min"]);
            names.map(|n| l[n].as_f64()).collect()
        })
        .collect();
    let expected = [
        [Some(10.0), Some(40.0), Some(30.0), Some(30.0), Some(20.0)],
        [None, None, None, Some(60.0), Some(20.0)],
        [None; 5],
    ];
    assert_eq!(times, expected);
    let time = |known, median, worst, id: i64| {
        json!({"known": known, "median": median, "worst": worst,
            "worst_lane": {"work_id": id, "key": format!("o/r#{id}"), "machine": "local"}})
    };
    assert_eq!(
        without_compared(&r["times"])["queue_min"],
        time(1, 10.0, 10.0, one)
    );
    assert_eq!(
        without_compared(&r["times"])["ready_to_merged_min"],
        time(2, 45.0, 60.0, two)
    );
    let page = s.page();
    assert!(
        page.contains("median 45m (not known, too few)         worst 1h 00m (not known, too few)      o/r#2  (2 of 3 known)"),
        "{page}"
    );

    let empty = s.json(&["--day", "2026-06-01"]);
    assert_eq!(empty["lanes"], json!([]));
    assert_eq!(empty["times"]["queue_min"]["median"], Value::Null);
}

#[test]
fn a_queue_item_removed_or_taken_by_another_lane_is_not_this_lanes() {
    let s = Setup::new();
    for (key, then) in [("o/r#1", "queue.removed"), ("o/r#2", "lane.claimed")] {
        s.event(None, "o", "07:00", "queue.added", json!({"key": key}));
        if then == "queue.removed" {
            s.event(None, "o", "07:10", then, json!({"key": key}));
        }
    }
    let removed = s.lane("08:00");
    s.merged(removed, "08:30");
    let first = s.lane("08:00");
    let second = s.lane("08:10");
    let sql = "UPDATE lanes SET source_id = 'o/r#2' WHERE id = ?1";
    s.db.execute(sql, [second]).unwrap();
    s.merged(first, "08:40");
    s.merged(second, "08:50");
    let lanes = s.day()["lanes"].take();
    let queue: Vec<_> = (0..3).map(|n| lanes[n]["queue_min"].as_f64()).collect();
    assert_eq!(queue, [None, Some(60.0), None]);
}

#[test]
fn a_day_runs_from_midnight_to_midnight_by_this_machines_clock() {
    let mut s = Setup::new();
    for merged in [
        "2026-06-09T15:59:59.999",
        "2026-06-09T16:00:00.000",
        "2026-06-10T15:59:59.999",
        "2026-06-10T16:00:00.000",
    ] {
        let lane = s.lane("2026-06-09T15:00:00.000");
        s.own(
            lane,
            "2026-06-09T15:01:00.000",
            "pr.opened",
            json!({"pr": format!("o/r#{lane}")}),
        );
        s.merged(lane, merged);
    }
    s.tz = "XYZ-8";
    let r = s.day();
    assert_eq!(r["start"], "2026-06-09T16:00:00.000Z");
    assert_eq!(r["end"], "2026-06-10T16:00:00.000Z");
    let ids: Vec<_> = r["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| &l["work_id"])
        .collect();
    assert_eq!(ids, [2, 3]);
}

#[test]
fn a_day_that_is_none_or_has_not_begun_is_refused() {
    let s = Setup::new();
    for day in ["2026-02-30", "yesterday", "now", "", "2999-01-01"] {
        let out = s.command(&["--day", day]).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{day}");
        let error: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(error["error"]["code"], "invalid_input", "{day}");
    }
    assert!(s.json(&[])["day"].is_string());
}

#[test]
fn a_silence_counts_from_30_minutes_up_to_the_days_end() {
    let s = Setup::new();
    let note = json!({"type": "prompted"});
    for (from, to) in [("08:00", "08:29"), ("08:00", "08:30")] {
        let lane = s.lane(from);
        s.own(lane, to, "attention.recorded", note.clone());
        s.handoff(lane, to, "done", false);
    }
    let over_midnight = s.lane("23:20");
    s.own(
        over_midnight,
        "2026-06-11T01:20:00.000",
        "attention.recorded",
        note.clone(),
    );
    let into_the_day = s.lane(&format!("{DAY_BEFORE}T23:50:00.000"));
    s.own(into_the_day, "00:20", "attention.recorded", note);
    s.handoff(into_the_day, "00:20", "blocked", false);
    assert_eq!(
        silent(&s.day()),
        [(3, 40.0, true), (2, 30.0, false), (4, 30.0, false)]
    );
    let before = s.json(&["--day", DAY_BEFORE]);
    assert_eq!(silent(&before), []);
}

#[test]
fn a_lane_that_waits_or_checks_is_not_silent() {
    let s = Setup::new();
    let held = s.lane("08:00");
    let hold = |on| json!({"on": on, "work": held, "session": "s1"});
    s.event(None, "s1", "08:10", "session.held", hold(true));
    s.event(None, "s1", "12:00", "session.held", hold(false));
    s.handoff(held, "12:20", "done", false);

    let asks = s.lane("08:00");
    let id = s.own(
        asks,
        "08:10",
        "attention.recorded",
        json!({"type": "asked"}),
    );
    let answer = json!({"type": "answered", "answers": id});
    s.event(Some(asks), "owner", "12:00", "attention.recorded", answer);
    s.handoff(asks, "12:20", "done", false);

    let verifies = s.lane("08:00");
    s.check(verifies, "09:20", "review", 60);
    let smoke = json!({"check": "smoke", "outcome": "ran", "run": {"exit": 0}});
    s.own(verifies, "10:20", "check.finished", smoke);
    s.handoff(verifies, "10:30", "done", false);

    for (status, ready) in [("blocked", false), ("review", true)] {
        let lane = s.lane("08:00");
        s.handoff(lane, "08:10", status, ready);
        s.handoff(lane, "12:00", "active", false);
        s.handoff(lane, "12:10", "done", false);
    }
    assert_eq!(silent(&s.day()), []);
}

#[test]
fn a_nudge_ends_no_silence_and_a_running_check_does() {
    let s = Setup::new();
    let lane = s.lane("20:00");
    let nudge = json!({"type": "nudged", "by": "orchestrator"});
    s.event(
        Some(lane),
        "orchestrator",
        "20:40",
        "attention.recorded",
        nudge,
    );
    assert_eq!(silent(&s.day()), [(lane, 240.0, true)]);
    assert!(
        s.page()
            .contains("4h 00m   o/r#1  since 06-10 20:00, not over by then")
    );

    assert_eq!(silent(&s.json(&[])).len(), 1);
    let lock = s.dir.path().join("ledger.db.lane-1.check");
    fs::write(&lock, "verify").unwrap();
    let lock = fs::File::open(lock).unwrap();
    lock.lock().unwrap();
    assert_eq!(silent(&s.json(&[])), []);
}

#[test]
fn a_reopened_lane_can_be_silent_again() {
    let s = Setup::new();
    let to = |status: &str| json!({"changed": {"status": {"to": status}}});
    let asked = s.lane("08:00");
    let ready = s.lane("08:00");
    s.own(
        asked,
        "08:10",
        "attention.recorded",
        json!({"type": "asked"}),
    );
    s.handoff(ready, "08:10", "review", true);
    for lane in [asked, ready] {
        s.own(lane, "08:20", "lane.cancelled", to("cancelled"));
        s.own(lane, "10:00", "lane.reopened", to("queued"));
        s.own(lane, "11:00", "lane.claimed", to("claimed"));
        s.own(lane, "11:45", "lane.cancelled", to("cancelled"));
    }
    assert_eq!(
        silent(&s.day()),
        [(asked, 45.0, false), (ready, 45.0, false)]
    );
}

#[test]
fn a_ready_handoff_after_the_merge_has_no_wait_for_it() {
    let s = Setup::new();
    let lane = s.lane("08:00");
    s.handoff(lane, "10:07", "review", true);
    let p = json!({"pr": "o/r#1", "head_sha": "a", "merged_at": at("10:05")});
    s.event(Some(lane), "owner", "10:10", "pr.merged", p);
    let r = s.day();
    assert_eq!(r["lanes"][0]["ready_to_merged_min"], Value::Null);
    assert_eq!(r["times"]["ready_to_merged_min"]["known"], 0);
}

#[test]
fn lists_what_failed_ended_and_took_rounds_that_day() {
    let s = Setup::new();
    let reviewed = s.lane("08:00");
    for time in ["08:10", "08:20", "08:30"] {
        s.check(reviewed, time, "review", 1);
    }
    let sent_back = s.lane("08:00");
    s.own(
        sent_back,
        "08:10",
        "attention.recorded",
        json!({"type": "sent_back", "round": 3}),
    );
    let two = s.lane("08:00");
    s.check(two, "08:10", "review", 1);
    s.check(two, "08:20", "review", 1);
    for lane in [reviewed, sent_back, two] {
        s.handoff(lane, "08:40", "done", false);
    }
    for n in 0..6 {
        let p = json!({"key": format!("o/r#{n}"), "repo": "o/r", "why": "spawn: no\nscreen"});
        s.event(None, "o", &format!("09:0{n}"), "queue.failed", p);
    }
    let p = json!({"repo": "o/r", "session": "x", "why": "past 150000"});
    s.event(None, "o", "09:10", "orchestrator.ended", p.clone());
    s.event(
        None,
        "o",
        "2026-06-11T09:10:00.000",
        "orchestrator.ended",
        p,
    );
    let found = json!([{"status": "confirmed"}, {"status": "dropped"}]);
    let extra = json!([
        {"reviewer": "agy", "ran": true, "findings": found, "elapsed_ms": 60_000},
        {"reviewer": "agy", "ran": false, "findings": [], "elapsed_ms": 180_000},
        {"reviewer": "old", "ran": true, "findings": []},
    ]);
    let p = json!({"check": "diff", "extra": extra});
    s.own(two, "09:20", "check.finished", p);

    let r = s.day();
    let rounds: Vec<_> = (r["many_rounds"].as_array().unwrap().iter())
        .map(|l| (&l["work_id"], &l["review_rounds"], &l["send_back_rounds"]))
        .collect();
    let rows = [json!([1, 3, 0]), json!([2, 0, 3])];
    assert_eq!(
        rounds
            .iter()
            .map(|r| json!([r.0, r.1, r.2]))
            .collect::<Vec<_>>(),
        rows
    );
    assert_eq!(r["failed_starts"].as_array().unwrap().len(), 6);
    let ended = json!([{"at": at("09:10"), "machine": "local", "repo": "o/r", "session": "x", "why": "past 150000"}]);
    assert_eq!(r["ended_orchestrators"], ended);
    let reviewers = json!([
        {"reviewer": "agy", "runs": 2, "answered": 1, "unanswered": 1, "findings": 2, "confirmed": 1,
         "median_min": 2.0, "worst_min": 3.0},
        {"reviewer": "old", "runs": 1, "answered": 1, "unanswered": 0, "findings": 0, "confirmed": 0,
         "median_min": null, "worst_min": null},
    ]);
    assert_eq!(without_compared(&r["extra_reviewers"]), reviewers);

    let page = s.page();
    assert!(
        page.contains("Failed starts: 6 (0, too few) ! WORSE\n  06-10 09:00  o/r#0: spawn: no\n"),
        "{page}"
    );
    assert!(page.contains("o/r#4: spawn: no\n  and 1 more\n"), "{page}");
    assert!(
        page.contains(
            "agy  unanswered 1 (0, too few) ! WORSE of 2 (0, too few) runs\n      \
             findings 2 (0, too few), confirmed 1 (0, too few), median 2m (not known, too few)"
        ),
        "{page}"
    );
}

#[test]
fn commands_are_summed_over_the_hours_of_the_day() {
    let mut s = Setup::new();
    s.tz = "XYZ-8";
    let failed = |hour, reason, count| json!({"hour": hour, "command": "work get", "code": "not_found", "reason": reason, "count": count});
    let slow = |hour, command, ms| json!({"hour": hour, "command": command, "count": 1, "longest_ms": ms, "total_ms": ms});
    let day = json!({"failed": [failed(15, "a", 100), failed(16, "a", 1)], "slow": [slow(23, "verify", 5000)]});
    s.counts(DAY_BEFORE, &day.to_string());
    let day = json!({"failed": [failed(0, "b", 4), failed(15, "a", 2), failed(16, "a", 100)],
        "slow": [slow(1, "verify", 2000), slow(2, "lanes", 9000)]});
    s.counts(DAY, &day.to_string());
    let r = s.day();
    let row = |reason, count| json!({"command": "work get", "reason": reason, "code": "not_found", "count": count});
    assert_eq!(
        without_compared(&r["refused"]),
        json!([row("b", 4), row("a", 3)])
    );
    let rows = json!([
        {"command": "lanes", "count": 1, "longest_ms": 9000, "total_ms": 9000},
        {"command": "verify", "count": 2, "longest_ms": 5000, "total_ms": 7000},
    ]);
    assert_eq!(without_compared(&r["slow_commands"]), rows);
    assert_eq!(r["commands_note"], Value::Null);
    assert!(s.page().contains(
        "Refused commands: 2 (not known, too few)\n  4 (not known, too few) x work get: b\n"
    ));

    let next = s.json(&["--day", "2026-06-12"]);
    assert_eq!(next["refused"], json!([]));
}

#[test]
fn commands_nothing_counted_or_that_cannot_be_read_are_not_known() {
    let s = Setup::new();
    assert_eq!(s.day()["refused"], Value::Null);
    assert!(
        s.page()
            .contains("Refused commands: not known\n\nSlowest commands: not known\n")
    );

    s.counts("2026-06-11", r#"{"failed": [], "slow": []}"#);
    assert_eq!(s.day()["slow_commands"], Value::Null);

    s.counts(DAY, r#"{"failed": ["#);
    let r = s.day();
    assert_eq!(r["refused"], Value::Null);
    let note = r["commands_note"].as_str().unwrap();
    assert!(note.contains("2026-06-10.json cannot be read"), "{note}");
}

#[test]
fn a_number_is_next_to_the_day_before_and_the_median_of_the_seven_days() {
    let s = Setup::new();
    s.merged_after_silence("2026-06-02", 500);
    for (day, mins) in [("03", 10), ("05", 30), ("07", 20), ("08", 90)] {
        s.merged_after_silence(&format!("2026-06-{day}"), mins);
    }
    let failed = json!({"key": "o/r#9", "repo": "o/r", "why": "no"});
    let before = format!("{DAY_BEFORE}T09:00:00.000");
    s.event(None, "o", &before, "queue.failed", failed.clone());
    s.merged_after_silence(DAY, 40);
    s.event(None, "o", "09:00", "queue.failed", failed);

    let r = s.day();
    let silence = &r["times"]["longest_silence_min"];
    assert_eq!(silence["median"], 40.0);
    let compared = json!({"day_before": null, "week_median": 25.0, "week_days": 4, "worse": true});
    assert_eq!(silence["compared"]["median"], compared);
    let compared = json!({"day_before": 1.0, "week_median": 0.0, "week_days": 4, "worse": false});
    assert_eq!(r["counts"]["compared"]["failed_starts"], compared);
    assert_eq!(r["counts"]["compared"]["lanes"]["week_median"], 1.0);
    let page = s.page();
    let line = "longest silence       median 40m (not known, 25m) ! WORSE";
    assert!(page.contains(line), "{page}");
    assert!(page.contains("Failed starts: 1 (1, 0)\n"), "{page}");
}

#[test]
fn a_number_is_worse_from_a_quarter_above_both() {
    for (before, today, worse) in [
        (40, 50, true),
        (40, 49, false),
        (60, 70, false),
        (8, 12, false),
    ] {
        let s = Setup::new();
        for day in ["04", "05", "06"] {
            s.merged_after_silence(&format!("2026-06-{day}"), 40.min(before));
        }
        s.merged_after_silence(DAY_BEFORE, before);
        s.merged_after_silence(DAY, today);
        let median = s.day()["times"]["longest_silence_min"]["compared"]["median"].take();
        assert_eq!(median["worse"], worse, "{before} then {today}: {median}");
    }
}

#[test]
fn an_earlier_day_whose_commands_were_not_all_counted_is_not_compared() {
    let s = Setup::new();
    let failed =
        json!({"hour": 9, "command": "work get", "code": "not_found", "reason": "a", "count": 50});
    let day = json!({"failed": [failed], "slow": []}).to_string();
    s.counts(DAY, &day);
    let compared = |r: &Value| r["refused"][0]["compared"]["count"].clone();
    let unknown = json!({"day_before": null, "week_median": null, "week_days": 0, "worse": false});
    assert_eq!(compared(&s.day()), unknown);

    s.counts("2026-06-08", r#"{"failed": [], "slow": []}"#);
    let r = s.day();
    assert_eq!(compared(&r)["day_before"], 0.0);
    assert_eq!(compared(&r)["worse"], true);
    let mut early = Setup::new();
    early.tz = "XYZ-8";
    early.counts(DAY, &day);
    early.counts("2026-06-11", &day);
    let next = early.json(&["--day", "2026-06-11"]);
    assert_eq!(compared(&next), unknown);
}

#[test]
fn ends_that_are_no_ascending_utc_times_are_refused() {
    let s = Setup::new();
    let (one, two) = (at("00:00"), at("12:00"));
    for ends in [
        one.clone(),
        format!("{two},{one}"),
        format!("{one},{one}"),
        format!("{one},now"),
        format!("{DAY},{two}"),
    ] {
        let out = s.command(&["--ends", &ends]).output().unwrap();
        let error: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(error["error"]["code"], "invalid_input", "{ends}");
    }
    let days = s.json(&["--ends", &format!("{one},{two}")])["days"].take();
    assert_eq!(days.as_array().unwrap().len(), 1);
}

#[test]
fn a_merged_lane_shows_its_wait_for_slots_apart_from_its_work_in_them() {
    let s = Setup::new();
    let one = s.lane("08:00");
    for (time, wait, run) in [("08:30", 12, 3), ("08:50", 1, 6)] {
        let ran = json!({"wait_ms": wait * 60_000, "run_ms": run * 60_000});
        s.own(one, time, "lane.updated", json!({"slot_run": ran}));
    }
    s.handoff(one, "09:10", "review", true);
    s.merged(one, "09:40");
    let none = s.lane("10:00");
    s.handoff(none, "10:20", "review", true);
    s.merged(none, "10:30");

    let r = s.day();
    let of = |lane: usize| {
        let lane = &r["lanes"][lane];
        (
            lane["slot_wait_min"].as_f64(),
            lane["slot_run_min"].as_f64(),
        )
    };
    assert_eq!((of(0), of(1)), ((Some(13.0), Some(9.0)), (None, None)));
    let page = s.page();
    let line = |name: &str| page.lines().find(|l| l.contains(name)).unwrap().to_string();
    assert!(line("`slot run` waited").contains("median 13m"), "{page}");
    assert!(line("`slot run` ran").contains("median 9m"), "{page}");
}

#[test]
fn the_disk_and_what_lanes_take_of_it_are_shown_as_they_are_now() {
    let s = Setup::new();
    let lane = s.lane("08:00");
    s.handoff(lane, "08:10", "cancelled", false);
    let wt = s.dir.path().join("wt");
    fs::create_dir(&wt).unwrap();
    fs::write(wt.join(".git"), "gitdir: elsewhere").unwrap();
    fs::create_dir_all(s.dir.path().join("targets/lane-1")).unwrap();
    let sql = "UPDATE lanes SET worktree_path = ?1";
    s.db.execute(sql, [wt.to_str().unwrap()]).unwrap();
    let bin = s.dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let du = "shift 2; for p; do case $p in */wt) kb=12582912;; *) kb=7340032;; esac; \
              printf '%s\\t%s\\n' $kb $p; done; exit 1";
    common::program(bin.join("du"), du);
    let read = |full: &str| {
        let df = format!(
            "printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n\
                          /dev/a 9 9 104857600 {full} /a b\\n/dev/c 9 9 9 12%% /\\n'"
        );
        common::program(bin.join("df"), if full.is_empty() { "exit 1" } else { &df });
        let path = format!("{}:{}", bin.display(), common::path());
        let args = ["--day", DAY];
        let run = |cmd: &mut Command| cmd.env("PATH", &path).output().unwrap().stdout;
        let r: Value =
            serde_json::from_slice(&run(s.command(&args).args(["--format", "json"]))).unwrap();
        let page = String::from_utf8(run(&mut s.command(&args))).unwrap();
        (r["data"]["space"][0].clone(), page)
    };
    let (space, page) = read("86%%");
    let expected = json!({"machine": "local", "full_pct": 86, "free_gb": 100.0, "nearly_full": true,
        "worktrees_gb": 12.0, "builds_gb": 7.0});
    assert_eq!(space, expected);
    let shown = "local: 86 % full, 100 GB free ! NEARLY FULL; lanes' worktrees 12 GB, \
                 check builds 7 GB\n";
    assert!(page.contains(shown), "{page}");
    assert!(!read("85%%").1.contains("NEARLY FULL"));
    let (space, page) = read("");
    assert_eq!(space["full_pct"], Value::Null);
    assert!(page.contains("local: not known how full;"), "{page}");
}

#[test]
fn the_merges_of_the_base_are_counted_per_merged_lane() {
    let s = Setup::new();
    let pushed = |lane, head: &str, reason: &str| {
        let p = json!({"head_sha": head, "reason": reason});
        s.own(lane, "08:10", "lane.updated", p);
    };
    let busy = s.lane("08:00");
    for head in ["a", "a", "b", "c"] {
        pushed(busy, head, "base merge");
    }
    pushed(busy, "d", "ci fix");
    s.handoff(busy, "08:20", "review", true);
    s.merged(busy, "08:30");
    s.merged_after_silence(DAY, 5);
    s.merged_after_silence(DAY_BEFORE, 5);
    let r = s.day();
    let of = |n: usize| r["lanes"][n]["base_merges"].clone();
    assert_eq!((of(0), of(1)), (json!(3), json!(0)));
    let page = s.page();
    let line =
        "merges of the base    a lane 1.5 (0, too few) ! WORSE         most 3 (0, too few) ! WORSE";
    assert!(page.contains(line), "{page}");
    let none = s.json(&["--day", "2026-06-01"])["base_merges"].clone();
    assert_eq!((&none["known"], &none["mean"]), (&json!(0), &Value::Null));
}
