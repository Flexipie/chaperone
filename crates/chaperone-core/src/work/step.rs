//! Where a lane is, by what the ledger recorded about it, never by its own
//! `next_action`.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{WorkItem, is_terminal};
use crate::ledger::{Ledger, LedgerError, running_check};
use crate::questions::Question;
use crate::steps::one_spaced;
use crate::why::short;

/// A lane is quiet once it recorded nothing for so long, and stays quiet so long after its nudge.
pub const QUIET_MINS: i64 = 30;

pub const EMPTY_MINS: i64 = 10;

/// How long a command that only waits may run, and how long it then brings no second nudge.
pub const WAIT_MINS: i64 = 120;

pub const QUIET_KEY: &str = "quiet:";

/// How long a pushed head waits for CI before its lane is woken.
pub const CI_MINS: i64 = 60;
pub const WAITS_FOR_CI: &str = "waiting for CI";

/// How the reason starts for which a lane that waits for CI is woken to merge its base.
pub const CONFLICTS: &str = "it conflicts with its base";

/// A head `verify --hand-off` pushed, which `queue run` hands off once its CI is green.
#[derive(Clone, Debug, PartialEq)]
pub struct CiWait {
    /// The event it counts from: the newest when its `verify` began.
    pub from: i64,
    pub head: String,
    pub mins: i64,
    /// Without the time another machine took for the lane's captures: what [`CI_MINS`] is held to.
    pub waited: i64,
    /// Why it cannot end green, and since when, while no agent could be told.
    pub untold: Option<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Nudged {
    pub since: String,
    pub mins: i64,
    pub due: String,
    pub late_at: String,
    pub late: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    /// `queued`, `claimed`, `building`, `checking`, `in review`, `waiting for CI`, `ready`,
    /// `merged`, `done` (with no merge) or `cancelled`.
    pub step: String,
    /// The complete reviews of the current PR's work, None before the first.
    pub review_round: Option<i64>,
    /// The newest event a session that has held the lane wrote, or its
    /// heartbeat; the lane's creation before any.
    pub last_activity_at: String,
    /// Whole hours from the last activity or update to `now`.
    pub quiet_h: i64,
    /// `verify`, or a `check run`'s kind, whose process holds the lane's
    /// check lock.
    pub running_check: Option<String>,
    #[serde(skip)]
    pub idle_mins: i64,
    #[serde(skip)]
    pub nudged: Option<Nudged>,
    #[serde(skip)]
    pub ci_wait: Option<CiWait>,
}

/// Display name of a lane's step; `review 3` while in review.
pub fn step_name(step: &str, review_round: Option<i64>) -> String {
    match (step, review_round) {
        ("in review", Some(n)) => format!("review {n}"),
        ("in review", None) => "review".into(),
        (step, _) => step.into(),
    }
}

/// Other `next_action`s can be older than the lane's step.
pub fn waits_for(status: &str, blocker: Option<&str>, next_action: &str) -> String {
    let blocked = status == "blocked";
    let text = blocker.filter(|_| blocked).unwrap_or(next_action);
    let lower = text.to_lowercase();
    let waits = ["needs you", "wait", "blocked", "parked"];
    if waits.iter().any(|w| lower.starts_with(w)) {
        text.into()
    } else if blocked {
        format!("blocked: {text}")
    } else {
        String::new()
    }
}

/// What the lane does now, in one plain line, from what the ledger recorded alone.
pub fn now_line(w: &WorkItem, p: &Progress, asks: &[Question]) -> String {
    let working = matches!(w.status.as_str(), "claimed" | "active");
    let next = w.next_action.as_deref().unwrap_or_default();
    let quiet = working && p.running_check.is_none() && p.step != WAITS_FOR_CI;
    let mut asks = asks.iter().filter(|q| q.work_id == Some(w.id)).peekable();
    let mut line = match (&p.running_check, &*p.step) {
        (_, "queued") => "waits in the queue for its turn".into(),
        (_, "merged") => "is merged".into(),
        (_, "done") => "is finished".into(),
        (_, "cancelled") => "is cancelled".into(),
        _ if w.status == "blocked" || quiet && next.starts_with("needs you") => short(one_spaced(
            &waits_for(&w.status, w.blocker.as_deref(), next),
        )),
        (Some(check), _) => format!("checks its change (`{check}` is running)"),
        (_, "claimed") => "reads its issue and plans the change".into(),
        (_, "building") => "builds the change".into(),
        (_, "checking") => "tests the change".into(),
        (_, WAITS_FOR_CI) => "waits for the checks on GitHub".into(),
        (_, "ready") => "is handed off and waits for its merge".into(),
        _ => match p.review_round {
            Some(n) => format!("goes through review, round {n}"),
            None => "goes through review".into(),
        },
    };
    if quiet && asks.peek().is_none() && p.idle_mins >= QUIET_MINS {
        line += &format!("; it recorded nothing for {} minutes", p.idle_mins);
    }
    for q in asks {
        line += &format!("; question {} waits for the {}", q.id, q.to);
    }
    line
}

/// Lane `w`'s progress at `now`: `merged` when its current PR merged.
pub(super) fn progress(
    conn: &Connection,
    w: &WorkItem,
    now: &str,
    merged: bool,
    ready: bool,
) -> Result<Progress, LedgerError> {
    let (planned, checked, reviews): (bool, bool, i64) = conn
        .prepare_cached(
            "SELECT coalesce(max(c IN ('plan', 'plan_check')), 0),
                    coalesce(max(c NOT IN ('plan', 'plan_check', 'fits') AND c NOT LIKE '%waiver'), 0),
                    count(*) FILTER (WHERE c = 'review' AND p->>'$.producer.kind' = 'harness'
                      AND p->>'complete' = 1 AND p->>'carried_from' IS NULL)
               FROM (SELECT payload_json->>'check' AS c, payload_json AS p FROM events
                      WHERE lane_id = ?1 AND kind = 'check.finished'
                        AND id > coalesce((SELECT max(id) FROM events
                          WHERE lane_id = ?1 AND kind = 'pr.merged'
                            AND lower(payload_json->>'pr') IS NOT lower(?2)), 0))",
        )?
        .query_row(params![w.id, w.pr_ref], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let ci_wait = ci_wait(conn, w, now)?;
    let step = match w.status.as_str() {
        "cancelled" => "cancelled",
        _ if merged => "merged",
        "done" => "done",
        "queued" => "queued",
        _ if ready => "ready",
        // An untold one waits for someone to come, not for CI.
        _ if (ci_wait.as_ref()).is_some_and(|c| c.waited < CI_MINS && c.untold.is_none()) => {
            WAITS_FOR_CI
        }
        s if reviews > 0 || s == "review" => "in review",
        _ if checked => "checking",
        _ if planned => "building",
        _ => "claimed",
    };
    let after = format!("+{QUIET_MINS} minutes");
    let (last_activity_at, quiet_h, idle_mins, idle_at): (_, _, _, String) = conn
        .prepare_cached(
            "SELECT at, CAST((julianday(?2) - julianday(max(at, ?3))) * 24 AS INTEGER),
                    (unixepoch(?2) - unixepoch(at)) / 60,
                    strftime('%Y-%m-%dT%H:%M:%fZ', at, ?6)
               FROM (SELECT max(coalesce(?4, ?5), coalesce((SELECT at FROM events
                 WHERE lane_id = ?1 AND actor_session IN (SELECT actor_session FROM events
                   WHERE lane_id = ?1 AND kind IN ('lane.claimed', 'lane.taken_over'))
                 ORDER BY id DESC LIMIT 1), ?5)) AS at)",
        )?
        .query_row(
            params![
                w.id,
                now,
                w.updated_at,
                w.last_heartbeat_at,
                w.created_at,
                after
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    Ok(Progress {
        step: step.into(),
        review_round: Some(reviews).filter(|n| *n > 0),
        last_activity_at,
        quiet_h,
        running_check: match is_terminal(&w.status) {
            true => None,
            false => running_check(conn, w.id)?,
        },
        idle_mins,
        nudged: nudged(conn, w.id, now, &idle_at)?,
        ci_wait,
    })
}

pub fn may_wait_for_ci(status: &str) -> bool {
    matches!(status, "claimed" | "active" | "review")
}

/// What the owner, the orchestrator or a handoff changes on a lane that waits for CI.
const ENDS_WAIT: &str = "(kind IN ('lane.handed_off', 'phase.entered', 'lane.cancelled',
      'lane.reopened', 'pr.merged')
    OR (kind = 'attention.recorded'
      AND payload_json->>'$.type' IN ('answered', 'told', 'prompted', 'sent_back')))";

pub(super) fn ends_ci_wait(conn: &Connection, work: i64, from: i64) -> Result<bool, LedgerError> {
    let sql = format!("SELECT 1 FROM events WHERE lane_id = ?1 AND id > ?2 AND {ENDS_WAIT}");
    Ok(conn.prepare_cached(&sql)?.exists([work, from])?)
}

pub(super) fn ci_wait(
    conn: &Connection,
    w: &WorkItem,
    now: &str,
) -> Result<Option<CiWait>, LedgerError> {
    if !may_wait_for_ci(&w.status) {
        return Ok(None);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT since, head, (unixepoch(?2) - unixepoch(c.at)) / 60, u.payload_json->>'$.reason', u.at
           FROM (SELECT id, at, payload_json->>'$.ci_wait' AS head,
                        coalesce(payload_json->>'$.from', id) AS since FROM events
                  WHERE lane_id = ?1 AND kind = 'lane.updated'
                    AND json_type(payload_json, '$.ci_wait') IS NOT NULL
                    AND (payload_json->>'$.ci_wait' IS NULL OR payload_json->>'$.reason' IS NULL)
                  ORDER BY id DESC LIMIT 1) AS c
           LEFT JOIN events u ON u.id = (SELECT max(id) FROM events
             WHERE lane_id = ?1 AND id > c.id AND kind = 'lane.updated'
               AND payload_json->>'$.ci_wait' IS NOT NULL)
          WHERE head IS NOT NULL",
    )?;
    let found = stmt.query_row(params![w.id, now], |r| {
        Ok(CiWait {
            from: r.get(0)?,
            head: r.get(1)?,
            mins: r.get(2)?,
            waited: r.get(2)?,
            untold: r.get::<_, Option<String>>(3)?.zip(r.get(4)?),
        })
    });
    let found = found.optional()?;
    Ok(match found {
        Some(wait) if ends_ci_wait(conn, w.id, wait.from)? => None,
        Some(mut wait) => {
            if let Some(since) = since_captures(conn, w.id, now)? {
                wait.waited = wait.waited.min(since);
            }
            Some(wait)
        }
        None => None,
    })
}

/// The minutes since the lane last stored captures, 0 while another machine is to make them.
fn since_captures(conn: &Connection, work: i64, now: &str) -> Result<Option<i64>, LedgerError> {
    let mut stmt = conn.prepare_cached(
        "SELECT CASE WHEN json_type(payload_json, '$.captures') IS NOT NULL
                     THEN (unixepoch(?2) - unixepoch(at)) / 60
                     WHEN payload_json->>'$.capture_ask.failed' IS NULL THEN 0 END
           FROM events WHERE lane_id = ?1 AND kind = 'lane.updated'
            AND (json_type(payload_json, '$.captures') IS NOT NULL
              OR json_type(payload_json, '$.capture_ask') IS NOT NULL)
            AND id > coalesce((SELECT max(id) FROM events
              WHERE lane_id = ?1 AND kind = 'lane.reopened'), 0)
          ORDER BY id DESC LIMIT 1",
    )?;
    let since = stmt.query_row(params![work, now], |r| r.get(0));
    Ok(since.optional()?.flatten())
}

impl Ledger {
    /// Whether a quiet lane's nudge of the last [`WAIT_MINS`] was for its command `pid`, which has
    /// run for that long: for a younger one, the nudge can be another's with the same number.
    pub fn nudged_for(&self, work: i64, pid: u32) -> Result<bool, LedgerError> {
        let after = self.now_plus(&format!("-{WAIT_MINS} minutes"))?;
        let key = format!("attention:{work}:nudged:{QUIET_KEY}");
        let mut stmt = self.conn().prepare_cached(
            "SELECT 1 FROM events WHERE idempotency_key >= ?1 AND idempotency_key < ?1 || ';'
               AND at > ?2 AND payload_json->>'$.pid' = ?3",
        )?;
        Ok(stmt.exists(params![key, after, pid])?)
    }
}

/// The hooks report usage after any turn, so that alone ends no silence.
fn nudged(
    conn: &Connection,
    work: i64,
    now: &str,
    idle_at: &str,
) -> Result<Option<Nudged>, LedgerError> {
    let key = format!("attention:{work}:nudged:{QUIET_KEY}");
    let mut stmt = conn.prepare_cached(
        "SELECT since, (unixepoch(?3) - unixepoch(since)) / 60, due, max(due, ?5), max(due, ?5) <= ?3
           FROM (SELECT id, substr(idempotency_key, length(?2) + 1) AS since,
                        strftime('%Y-%m-%dT%H:%M:%fZ', at, ?4) AS due
                   FROM events WHERE idempotency_key >= ?2 AND idempotency_key < ?2 || ';'
                  ORDER BY id DESC LIMIT 1) AS n
          WHERE NOT EXISTS (SELECT 1 FROM events
            WHERE lane_id = ?1 AND id > n.id AND kind != 'usage.reported'
              AND actor_session IN (SELECT actor_session FROM events
                WHERE lane_id = ?1 AND kind IN ('lane.claimed', 'lane.taken_over')))",
    )?;
    let after = format!("+{QUIET_MINS} minutes");
    let found = stmt.query_row(params![work, key, now, after, idle_at], |r| {
        Ok(Nudged {
            since: r.get(0)?,
            mins: r.get(1)?,
            due: r.get(2)?,
            late_at: r.get(3)?,
            late: r.get(4)?,
        })
    });
    Ok(found.optional()?)
}
