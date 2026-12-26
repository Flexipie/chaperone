//! The engine (R7 "Engine contract"). A gated command names a transition
//! and writes `phase.entered`; the write decides it, on the lane's stamped
//! pipeline and the facts projected from its events, inside the command's
//! one transaction. When a gate does not hold, the event appended is a
//! `gate.denied` instead, which moves nothing.

use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

use crate::ledger::projection::project;
use crate::ledger::{Checked, Event, EventKind, LedgerError, Mutation, Payload, Refusal};
use crate::pipeline::{self, Denied, Phase, Route};

/// A gated command's event: `phase.entered` for `transition` to `to` on
/// `head`, carrying the command's `payload` (its `changed`, and a
/// handoff's `handoff`) and `status`, the status it asked for.
pub(crate) fn enter(
    lane_id: i64,
    transition: &str,
    to: Phase,
    head: Option<String>,
    status: &str,
    payload: Payload,
) -> Mutation {
    Mutation::Event {
        kind: EventKind::PhaseEntered,
        lane_id: Some(lane_id),
        spec_id: None,
        payload: Payload {
            transition: Some(transition.into()),
            to: json!(to).as_str().map(String::from),
            status: Some(status.into()),
            head_sha: head,
            ..payload
        },
    }
}

/// The `gate.denied` that replaces `entered`, a guarded `phase.entered`
/// on lane `lane_id`, when its transition does not hold; None when it does.
/// A done that passes on the pipeline's `pr_merged` without its
/// `verdict_yes_on_head` gets `merged_without_verdict: true` on `entered`.
/// A lane with no stamp is denied as `stamp_ok`, never passed on the newest
/// pipeline; a stamped id this binary has no document for is refused
/// (`pipeline_unknown`).
pub(crate) fn deny(conn: &Connection, lane_id: i64, entered: &mut Event) -> Checked<Option<Event>> {
    let p = &entered.payload;
    // The guard has refused any transition but the host's.
    let transition = p.transition.clone().unwrap_or_default();
    let to = p.to.clone().unwrap_or_default();
    let Ok(to) = serde_json::from_value::<Phase>(Value::String(to.clone())) else {
        return Ok(Err(Refusal::InvalidInput(format!(
            "phase.entered needs a phase to, got '{to}'"
        ))));
    };
    let decided = match decide(conn, lane_id, &transition, to, p.head_sha.as_deref())? {
        Ok(decided) => decided,
        Err(r) => return Ok(Err(r)),
    };
    let Err(Denied { gate, fact_paths }) = decided else {
        if to == Phase::Done {
            mark_merge_without_verdict(conn, lane_id, entered)?;
        }
        return Ok(Ok(None));
    };
    // A retry of the same target and commit with no new event on the lane
    // replays this denial instead of appending another (events.md, write
    // rules). The target and commit are gate inputs, so another one appends.
    let latest = newest_fact_event(conn, lane_id)?;
    Ok(Ok(Some(Event {
        kind: EventKind::GateDenied,
        idempotency_key: Some(format!(
            "deny:{lane_id}:{transition}:{}:{gate}:{}:{}",
            p.to.as_deref().unwrap_or_default(),
            p.head_sha.as_deref().unwrap_or("-"),
            latest.unwrap_or(0)
        )),
        payload: Payload {
            transition: Some(transition),
            gate: Some(gate),
            fact_paths: Some(fact_paths),
            head_sha: p.head_sha.clone(),
            ..Payload::default()
        },
        ..entered.clone()
    })))
}

/// Sets `merged_without_verdict` on a passed done whose pipeline's
/// `pr_merged` holds and its `verdict_yes_on_head` does not.
fn mark_merge_without_verdict(
    conn: &Connection,
    lane_id: i64,
    entered: &mut Event,
) -> Result<(), LedgerError> {
    let id: Option<String> = conn.query_row(
        "SELECT pipeline_id FROM lanes WHERE id = ?1",
        [lane_id],
        |r| r.get(0),
    )?;
    let Some(doc) = id.as_deref().and_then(pipeline::by_id) else {
        return Ok(());
    };
    let facts = project(conn, lane_id, entered.payload.head_sha.as_deref())?;
    if doc.holds("pr_merged", &facts) == Some(true)
        && doc.holds("verdict_yes_on_head", &facts) != Some(true)
    {
        let rest = &mut entered.payload.rest;
        rest.insert("merged_without_verdict".into(), json!(true));
    }
    Ok(())
}

/// Whether `transition` to `to` holds for lane `lane_id` on `head`, on its
/// stamped pipeline and the facts its events project now. It only reads, so
/// the board asks it too. A lane with no stamp is denied as `stamp_ok`; a
/// stamped id this binary has no document for is refused (`pipeline_unknown`).
pub(crate) fn decide(
    conn: &Connection,
    lane_id: i64,
    transition: &str,
    to: Phase,
    head: Option<&str>,
) -> Checked<Result<(), Denied>> {
    let (id, hash, route): (Option<String>, Option<String>, Option<String>) = conn.query_row(
        "SELECT pipeline_id, pipeline_hash, route FROM lanes WHERE id = ?1",
        [lane_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let (Some(id), Some(hash), Some(route)) = (id, hash, route) else {
        return Ok(Ok(Err(Denied::unstamped())));
    };
    let Some(doc) = pipeline::by_id(&id) else {
        return Ok(Err(Refusal::PipelineUnknown {
            pipeline_id: id,
            pipeline_hash: hash,
        }));
    };
    let route: Route =
        serde_json::from_value(Value::String(route)).map_err(std::io::Error::other)?;
    let facts = project(conn, lane_id, head)?;
    Ok(Ok(doc.evaluate(transition, route, to, &facts)))
}

/// The lane's newest event a gate could read: not a denial, and not usage,
/// a merge, an attention record or a `slot run`, which are no gate's fact. Anchors the
/// denial key and the derived attention key, so a retry with nothing new on
/// the lane replays.
pub(crate) fn newest_fact_event(conn: &Connection, lane_id: i64) -> rusqlite::Result<Option<i64>> {
    newest_fact(conn, lane_id, "")
}

/// [`newest_fact_event`], less the `lane.updated` that sets an `api: `
/// blocker and the one that lifts it: a failing lane has not moved.
pub(crate) fn newest_move(conn: &Connection, lane_id: i64) -> rusqlite::Result<Option<i64>> {
    let api = "AND NOT (kind = 'lane.updated' AND (
         coalesce(json_extract(payload_json, '$.changed.blocker.to'), '') LIKE 'api: %'
         OR (coalesce(json_extract(payload_json, '$.changed.blocker.from'), '') LIKE 'api: %'
             AND json_extract(payload_json, '$.changed.blocker.to') IS NULL)))";
    newest_fact(conn, lane_id, api)
}

fn newest_fact(conn: &Connection, lane_id: i64, and: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        &format!(
            "SELECT id FROM events WHERE lane_id = ?1 AND kind NOT IN
               ('gate.denied', 'usage.reported', 'pr.merged', 'attention.recorded')
               AND payload_json->>'$.slot_run' IS NULL {and}
             ORDER BY id DESC LIMIT 1"
        ),
        [lane_id],
        |r| r.get(0),
    )
    .optional()
}
