use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

use super::{ExtraReviewer, Lane, UNKNOWN};
use crate::checks::FITS;
use crate::ledger::{Checked, Ledger, LedgerError, Refusal, check_schema, running_check};
use crate::queue::LANE_REPO;
use crate::work::IS_HANDOFF;

const SILENT_MINS: f64 = 30.0;
const MANY_ROUNDS: i64 = 3;
/// Also the JSON keys of `times` and of each lane row; renaming one changes the output.
pub const TIMES: [&str; 7] = [
    "queue_min",
    "building_min",
    "verify_to_ready_min",
    "ready_to_merged_min",
    "longest_silence_min",
    "slot_wait_min",
    "slot_run_min",
];

struct Day {
    start: String,
    end: String,
    from: f64,
    until: f64,
    today: bool,
}

#[derive(Default)]
struct Activity {
    first_verify: Option<f64>,
    busy: Vec<(f64, f64)>,
    waits: HashMap<Wait, f64>,
    review_rounds: i64,
    send_back_rounds: i64,
    round_today: bool,
}

#[derive(PartialEq, Eq, Hash)]
enum Wait {
    Held,
    NotAtWork,
    Question(i64),
}

fn minutes(from: f64, to: f64) -> f64 {
    ((to - from) * 1440.0 * 100.0).round() / 100.0
}

fn payload(text: String) -> Result<Value, LedgerError> {
    Ok(serde_json::from_str(&text).map_err(std::io::Error::other)?)
}

fn day_of(conn: &Connection, start: &str, end: &str) -> Result<Option<Day>, LedgerError> {
    let sql = "SELECT julianday(?1), julianday(?2), julianday('now')
        FROM (SELECT '%Y-%m-%dT%H:%M:%fZ' AS f)
        WHERE strftime(f, ?1) IS ?1 AND strftime(f, ?2) IS ?2 AND ?1 < ?2";
    let read = |r: &rusqlite::Row| {
        let (until, now): (f64, f64) = (r.get(1)?, r.get(2)?);
        Ok(Day {
            start: start.into(),
            end: end.into(),
            from: r.get(0)?,
            until: until.min(now),
            today: now < until,
        })
    };
    Ok(conn.query_row(sql, [start, end], read).optional()?)
}

impl Ledger {
    /// UTC midnights bounding a local day (default today) and the seven days before it.
    pub fn report_ends(&self, day: Option<&str>) -> Checked<(String, Vec<String>)> {
        Ok(self.local_days(day, 7)?.map(|days| {
            let ends = days.iter().map(|d| d.1.clone()).collect();
            (days[7].0.clone(), ends)
        }))
    }

    /// `day` (default today), the `back` days before it and the one after, each local day with
    /// the UTC time it starts.
    pub(super) fn local_days(
        &self,
        day: Option<&str>,
        back: usize,
    ) -> Checked<Vec<(String, String)>> {
        let sql = "SELECT date(d, n.value || ' days'), strftime('%Y-%m-%dT%H:%M:%fZ', d, n.value || ' days', 'utc'),
                julianday(d, 'utc') <= julianday('now')
            FROM (SELECT coalesce(?1, date('now', 'localtime')) AS d),
                 json_each(?2) n
            WHERE date(d) IS d ORDER BY n.value";
        let mut stmt = self.conn().prepare(sql)?;
        let around: Vec<i64> = (-(back as i64)..=1).collect();
        let rows = stmt.query_map(params![day, json!(around).to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        let rows: Vec<(String, String, bool)> = rows.collect::<Result<_, _>>()?;
        let why = match rows.first() {
            Some((.., true)) => return Ok(Ok(rows.into_iter().map(|r| (r.0, r.1)).collect())),
            Some(_) => "has not begun",
            None => "is not a day as YYYY-MM-DD",
        };
        let day = day.unwrap_or_default();
        Ok(Err(Refusal::InvalidInput(format!("--day {day:?} {why}"))))
    }

    /// One object per day between two of `ends`, the oldest first.
    pub fn day_reports(&self, ends: &[String]) -> Checked<Vec<Value>> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Deferred)?;
        check_schema(&tx)?;
        let mut days = Vec::new();
        let refused = || {
            let why = format!("--ends {ends:?} are not two or more UTC times, the oldest first");
            Ok(Err(Refusal::InvalidInput(why)))
        };
        if ends.len() < 2 {
            return refused();
        }
        for pair in ends.windows(2) {
            let Some(day) = day_of(&tx, &pair[0], &pair[1])? else {
                return refused();
            };
            days.push(self.day_report(&tx, &day)?);
        }
        Ok(Ok(days))
    }

    fn day_report(&self, tx: &Connection, day: &Day) -> Result<Value, LedgerError> {
        let lanes = self.load(
            "SELECT id FROM lanes WHERE created_at < ?1 ->> 1
               AND (updated_at >= ?1 ->> 0 OR status NOT IN ('done', 'cancelled'))
             UNION SELECT lane_id FROM events WHERE kind = 'pr.merged'
               AND json_extract(payload_json, '$.merged_at') >= ?1 ->> 0
               AND json_extract(payload_json, '$.merged_at') < ?1 ->> 1",
            &json!([day.start, day.end]).to_string(),
        )?;
        let (mut merged, mut silent, mut many) = (Vec::new(), Vec::new(), Vec::new());
        for lane in &lanes {
            let Some((_, claimed)) = lane.claimed.as_ref().filter(|(at, _)| *at < day.end) else {
                continue;
            };
            let mut row = named(tx, lane)?;
            let did = activity(tx, lane, day)?;
            let silences = did.silences(*claimed, day.until);
            let mins = |(from, to): &(f64, f64)| minutes(*from, *to);

            let quiet = silences.iter().filter(|s| s.1 > day.from);
            let quiet = quiet.max_by(|a, b| mins(a).total_cmp(&mins(b)));
            if let Some(quiet) = quiet.filter(|s| mins(s) >= SILENT_MINS) {
                let mut row = row.clone();
                row["minutes"] = json!(mins(quiet));
                let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1)";
                row["since"] =
                    tx.query_row(sql, [quiet.0], |r| Ok(json!(r.get::<_, String>(0)?)))?;
                row["still"] = json!(quiet.1 >= day.until);
                silent.push((Reverse((mins(quiet) * 100.0) as i64), row));
            }
            let rounds = did.review_rounds.max(did.send_back_rounds);
            if did.round_today && rounds >= MANY_ROUNDS {
                let mut row = row.clone();
                row["review_rounds"] = json!(did.review_rounds);
                row["send_back_rounds"] = json!(did.send_back_rounds);
                many.push((Reverse(rounds), row));
            }
            let merged_at = lane.merged_at();
            if merged_at.is_some_and(|at| (&*day.start..&*day.end).contains(&at)) {
                let ready = lane.ready.values().copied().reduce(f64::min);
                let took = |from: Option<f64>, to: Option<f64>| {
                    Some(minutes(from?, to?)).filter(|took| *took >= 0.0)
                };
                let silence = ready.map(|ready| {
                    let before = silences.iter().filter(|s| s.0 < ready);
                    before.map(mins).fold(0.0, f64::max)
                });
                let in_slots = |step: &str| {
                    let ms: i64 = lane.timing.get(step)?.iter().sum();
                    Some(minutes(0.0, ms as f64 / 86_400_000.0))
                };
                let times = [
                    took(queued_at(tx, lane.id)?, Some(*claimed)),
                    took(Some(*claimed), did.first_verify),
                    took(did.first_verify, ready),
                    took(Some(0.0), lane.ready_wait),
                    silence,
                    in_slots("slot_wait"),
                    in_slots("slot_run"),
                ];
                for (name, time) in TIMES.iter().zip(times) {
                    row[name] = json!(time);
                }
                row["base_merges"] = json!(lane.base_merges.len());
                merged.push(row);
            }
        }
        let worst_first = |mut rows: Vec<(Reverse<i64>, Value)>| -> Value {
            rows.sort_by_key(|r| r.0);
            rows.into_iter().map(|r| r.1).collect()
        };
        let mut report = of_the_day(tx, day)?;
        report["start"] = json!(day.start);
        report["end"] = json!(day.end);
        report["lanes"] = json!(merged);
        report["silent_lanes"] = worst_first(silent);
        report["many_rounds"] = worst_first(many);
        Ok(report)
    }
}

pub(super) fn named(conn: &Connection, lane: &Lane) -> Result<Value, LedgerError> {
    let sql = format!("SELECT source_id, {LANE_REPO} FROM lanes WHERE id = ?1");
    Ok(conn.query_row(&sql, [lane.id], |r| {
        let (key, repo): (Option<String>, Option<String>) = (r.get(0)?, r.get(1)?);
        Ok(json!({"work_id": lane.id, "key": key, "repo": repo, "title": lane.title}))
    })?)
}

fn queued_at(conn: &Connection, lane: i64) -> Result<Option<f64>, LedgerError> {
    let sql = "SELECT max(e.id), CASE e.kind WHEN 'queue.added' THEN julianday(e.at) END
         FROM lanes l, events e LEFT JOIN lanes o ON o.id = e.lane_id
        WHERE l.id = ?1 AND e.kind IN ('queue.added', 'queue.removed', 'lane.claimed')
          AND coalesce(o.source_id, json_extract(e.payload_json, '$.key')) = l.source_id
              COLLATE NOCASE
          AND e.id < (SELECT min(id) FROM events WHERE lane_id = ?1 AND kind = 'lane.claimed')";
    Ok(conn.query_row(sql, [lane], |r| r.get(1))?)
}

fn activity(conn: &Connection, lane: &Lane, day: &Day) -> Result<Activity, LedgerError> {
    let mut did = Activity::default();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id, kind, julianday(at), at >= ?3, actor_session, {IS_HANDOFF},
                CASE kind WHEN 'usage.reported' THEN 'null' ELSE payload_json END
           FROM events
          WHERE at < ?2 AND (lane_id = ?1
             OR idempotency_key >= 'session.held:' AND idempotency_key < 'session.held;'
                AND json_extract(payload_json, '$.work') = ?1)
          ORDER BY id"
    ))?;
    let mut rows = stmt.query(params![lane.id, day.end, day.start])?;
    let (mut status, mut ready) = (String::from("queued"), false);
    let (mut sessions, mut last_own) = (HashSet::new(), None);
    while let Some(r) = rows.next()? {
        let (id, kind, at): (i64, String, f64) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let session: Option<String> = r.get(4)?;
        let p = payload(r.get(6)?)?;
        let mut from = at;
        let mut round = false;
        match (kind.as_str(), p["type"].as_str()) {
            ("lane.claimed" | "lane.taken_over", _) => {
                sessions.insert(session.clone());
            }
            ("session.held", _) => did.waits(Wait::Held, p["on"] == true, at),
            ("attention.recorded", Some("asked")) => did.waits(Wait::Question(id), true, at),
            ("attention.recorded", Some("answered" | "closed")) => {
                let asked = p["answers"].as_i64().unwrap_or_default();
                did.waits(Wait::Question(asked), false, at);
            }
            ("attention.recorded", Some("sent_back")) => {
                let n = p["round"].as_i64().unwrap_or_default();
                did.send_back_rounds = did.send_back_rounds.max(n);
                round = true;
            }
            ("check.finished", _) => {
                from -= p["elapsed_ms"].as_f64().unwrap_or_default() / 86_400_000.0;
                let check = p["check"].as_str().unwrap_or_default();
                let of_verify = !matches!(
                    check,
                    "plan" | "plan_check" | "explain" | "rounds_waiver" | FITS
                );
                if of_verify && p["producer"]["kind"] == "harness" {
                    did.first_verify.get_or_insert(from);
                }
                if !p["run"].is_null() {
                    from = last_own.unwrap_or(from);
                }
                let mut reviews = lane.reviews.iter().filter(|v| v.check == "review");
                round = reviews.any(|v| v.event == id && !v.carried);
                did.review_rounds += i64::from(round);
            }
            ("lane.reopened", _) => {
                ready = false;
                let asked = |wait: &Wait, _: &mut f64| matches!(wait, Wait::Question(_));
                let closed = did.waits.extract_if(asked);
                did.busy.extend(closed.map(|(_, since)| (since, at)));
            }
            ("lane.ready_overridden", _) => ready = p["ready"] == true,
            ("pr.merged", _) => ready = true,
            _ => {}
        }
        did.round_today |= round && r.get::<_, bool>(3)?;
        if r.get(5)? {
            ready = p["handoff"]["ready"] == true;
        }
        if let Some(to) = p["changed"]["status"]["to"].as_str() {
            status = to.into();
        }
        let at_work = !ready && matches!(status.as_str(), "claimed" | "active" | "review");
        did.waits(Wait::NotAtWork, !at_work, at);
        // Another session's write, a nudge say, does not end the lane's silence (#620).
        if sessions.contains(&session) {
            did.busy.push((from, at));
            last_own = Some(at);
        }
    }
    let checking = day.today && running_check(conn, lane.id)?.is_some();
    let open = did.waits.values().copied();
    let open: Vec<f64> = open.chain(last_own.filter(|_| checking)).collect();
    did.busy
        .extend(open.iter().map(|since| (*since, day.until)));
    did.busy.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(did)
}

impl Activity {
    fn waits(&mut self, wait: Wait, on: bool, at: f64) {
        if on {
            self.waits.entry(wait).or_insert(at);
        } else if let Some(since) = self.waits.remove(&wait) {
            self.busy.push((since, at));
        }
    }

    fn silences(&self, from: f64, until: f64) -> Vec<(f64, f64)> {
        let mut reach = from;
        let mut out = Vec::new();
        for &(start, end) in self.busy.iter().chain([&(until, until)]) {
            if start > reach {
                out.push((reach, start));
            }
            reach = reach.max(end);
        }
        out
    }
}

fn of_the_day(conn: &Connection, day: &Day) -> Result<Value, LedgerError> {
    let mut stmt = conn.prepare(
        "SELECT kind, at, payload_json FROM events WHERE at >= ?1 AND at < ?2
           AND kind IN ('queue.failed', 'orchestrator.ended', 'check.finished') ORDER BY id",
    )?;
    let mut rows = stmt.query([&day.start, &day.end])?;
    let (mut failed, mut ended) = (Vec::new(), Vec::new());
    let mut extra: BTreeMap<String, (ExtraReviewer, Vec<f64>)> = BTreeMap::new();
    while let Some(r) = rows.next()? {
        let (kind, at): (String, String) = (r.get(0)?, r.get(1)?);
        let mut p = payload(r.get(2)?)?;
        for row in p["extra"].as_array().into_iter().flatten() {
            let name = row["reviewer"].as_str().unwrap_or(UNKNOWN);
            let (sum, took) = extra.entry(name.into()).or_default();
            sum.add(&ExtraReviewer::of(row));
            took.extend(
                row["elapsed_ms"]
                    .as_f64()
                    .map(|ms| minutes(0.0, ms / 86_400_000.0)),
            );
        }
        p["at"] = json!(at);
        match kind.as_str() {
            "queue.failed" => failed.push(p),
            "orchestrator.ended" => ended.push(p),
            _ => {}
        }
    }
    let extra = extra.into_iter().map(|(name, (sum, took))| {
        json!({"reviewer": name, "runs": sum.runs, "answered": sum.answered,
            "findings": sum.findings, "confirmed": sum.confirmed, "took_min": took})
    });
    let extra: Vec<Value> = extra.collect();
    Ok(json!({"failed_starts": failed, "ended_orchestrators": ended, "extra_reviewers": extra}))
}
