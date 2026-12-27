//! The plan's cases at `verify` (#360): how each was shown on the lane's
//! commit, and the harness `cases` check; on lean6 and lean7 it first sends the
//! lane back once.
//! It never refuses ready.

use std::io;

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checks::{NOTE_CHARS, Recorded, RunInput};
use crate::ledger::{Actor, Checked, Evidence, Ledger, LedgerError, Payload};
use crate::pipeline::{Fact, Pipeline, canonical_string};
use crate::plan;
use crate::review::{CaseTest, cut};
use crate::verdict;
use crate::work::BRIEF_ITEMS;

/// The harness check `verify` writes after a yes verdict.
pub const CHECK: &str = "cases";
const SEND_BACKS: &str = "send_backs";

/// At 0 a size past the cap holds nothing either.
pub fn send_backs(pipeline: &Pipeline) -> i64 {
    pipeline.limits.get(SEND_BACKS).copied().unwrap_or(0)
}

/// The cases of lane `work`'s newest plan, each `{id, how, why?,
/// shown}`: `shown` is `how` for `test` and `hand`; for `run`, `run` when
/// a smoke on `head`, or on the commit a smoke carried or skipped on it
/// stands for (`smoke.from`), printed a line `case <id>` (`names`), else
/// `missing`. Read: the newest harness smoke's output, and each session
/// smoke claim on `head` whose `--run` exited 0, its output after the last
/// line naming its own argv, so the script's text stored before it never
/// shows a case. An evidence file the store cannot read is an error, never
/// "no line". A `test` case has the `test` the newest review that was asked
/// named for it, null for none; no such key where no review was asked.
pub fn shown(
    ledger: &Ledger,
    store: &Evidence,
    work: i64,
    head: &str,
) -> Result<Vec<Value>, LedgerError> {
    let cases: Option<Option<String>> = ledger
        .conn()
        .query_row(
            &format!(
                "SELECT json_extract(payload_json, '$.cases') FROM events
                 WHERE lane_id = ?1 AND {} ORDER BY id DESC LIMIT 1",
                plan::STORED
            ),
            [work],
            |r| r.get(0),
        )
        .optional()?;
    let Some(cases) = cases.flatten() else {
        return Ok(Vec::new());
    };
    let cases: Vec<Value> = serde_json::from_str(&cases).map_err(io::Error::other)?;
    let out = match cases.iter().any(|c| c["how"] == "run") {
        true => match ledger.project(work, Some(head))?.get("smoke.from") {
            Fact::Str(from) => outputs(ledger, store, work, from)?,
            _ => outputs(ledger, store, work, head)?,
        },
        false => String::new(),
    };
    let tests = named_tests(ledger, work)?;
    Ok(cases
        .into_iter()
        .map(|mut c| {
            let id = c["id"].as_str().unwrap_or_default();
            let shown = match c["how"].as_str().unwrap_or_default() {
                "run" if !names(&out, id) => "missing",
                how => how,
            };
            let asked = tests.as_ref().filter(|_| shown == "test");
            let test = asked.map(|tests| {
                let named = tests.iter().find(|t| t.id.trim().eq_ignore_ascii_case(id));
                let test = named.and_then(|t| t.test.as_deref());
                json!(test.filter(|t| !t.trim().is_empty()))
            });
            c["shown"] = json!(shown);
            if let Some(test) = test {
                c["test"] = test;
            }
            c
        })
        .collect())
}

fn named_tests(ledger: &Ledger, work: i64) -> Result<Option<Vec<CaseTest>>, LedgerError> {
    let sql = "SELECT payload_json->'$.case_tests' FROM events
                WHERE lane_id = ?1 AND kind = 'check.finished'
                  AND payload_json->>'$.check' = 'review'
                  AND payload_json->>'$.producer.kind' = 'harness'
                  AND payload_json->>'$.complete' = 1
                  AND payload_json->>'$.case_tests' IS NOT NULL
                ORDER BY id DESC LIMIT 1";
    let named = ledger.conn().query_row(sql, [work], |r| r.get(0));
    let named: Option<String> = named.optional()?;
    let named = named.map(|n| serde_json::from_str(&n).map_err(io::Error::other));
    Ok(named.transpose()?)
}

/// The smoke output on lane `work`'s commit `head` that can show a case.
fn outputs(
    ledger: &Ledger,
    store: &Evidence,
    work: i64,
    head: &str,
) -> Result<String, LedgerError> {
    let mut text = String::new();
    if let Some((_, p)) = verdict::newest(ledger, work, "smoke", head)?
        && let Some(at) = &p.evidence_ref
    {
        text += &store.get(at)?;
    }
    let mut claims = ledger.conn().prepare(
        "SELECT payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
           AND json_extract(payload_json, '$.check') = 'smoke'
           AND json_extract(payload_json, '$.producer.kind') = 'session'
           AND json_extract(payload_json, '$.run.exit') = 0
           AND substr(?2, 1, length(json_extract(payload_json, '$.head_sha')))
             = json_extract(payload_json, '$.head_sha')",
    )?;
    for p in claims.query_map(params![work, head], |r| r.get::<_, String>(0))? {
        let p: Payload = serde_json::from_str(&p?).map_err(io::Error::other)?;
        let argv = p.rest.get("run").map(|r| r["argv"].clone());
        let argv: Vec<String> = argv
            .and_then(|a| serde_json::from_value(a).ok())
            .unwrap_or_default();
        let file = p
            .rest
            .get("evidence_files")
            .and_then(|f| f[0]["sha256"].as_str());
        let Some(file) = file else { continue };
        let ran = store.get(file)?;
        let mark = format!("\n$ {argv:?}\n");
        if let Some(at) = ran.rfind(&mark) {
            text += &ran[at + mark.len()..];
        }
    }
    Ok(text)
}

/// Whether `out` has a line that, trimmed and lowercased, is exactly
/// `case <id>`: anything after it (`case <id>: FAILED`) shows nothing.
fn names(out: &str, id: &str) -> bool {
    let named = format!("case {id}");
    out.lines().any(|l| l.trim().to_lowercase() == named)
}

/// The newest harness `cases` on lane `work`'s commit `head`, which may
/// be a prefix of it, as a ready handoff's `commit` may.
pub fn on_head(ledger: &Ledger, work: i64, head: &str) -> Result<Option<Payload>, LedgerError> {
    let p: Option<String> = ledger
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
               AND json_extract(payload_json, '$.check') = ?2
               AND json_extract(payload_json, '$.producer.kind') = 'harness'
               AND substr(json_extract(payload_json, '$.head_sha'), 1, length(?3)) = ?3
             ORDER BY id DESC LIMIT 1",
            params![work, CHECK, head],
            |r| r.get(0),
        )
        .optional()?;
    Ok(
        p.map(|p| serde_json::from_str(&p).map_err(io::Error::other))
            .transpose()?,
    )
}

/// Keyed by the run key and a digest of its fields, so the same reads replay and a new smoke
/// appends.
/// `would_meet` never sends the lane back: it is copied from the review, and no new smoke reopens
/// it (#363).
pub fn record(
    ledger: &Ledger,
    actor: &Actor,
    mut input: RunInput,
    send_backs: i64,
    cases: Vec<Value>,
    would_meet: &[String],
) -> Checked<Option<Recorded>> {
    if cases.is_empty() && would_meet.is_empty() {
        return Ok(Ok(None));
    }
    let mut to_owner = Vec::new();
    let mut missing = false;
    for c in &cases {
        let id = c["id"].as_str().unwrap_or_default();
        match (c["shown"].as_str(), c["why"].as_str()) {
            (Some("hand"), Some(why)) => to_owner.push(format!("{id} (hand: {why})")),
            (Some("missing"), _) => {
                missing = true;
                to_owner.push(format!("{id} (run): no case line in the smoke"));
            }
            (Some("test"), _) if c.get("test") == Some(&Value::Null) => {
                to_owner.push(format!("{id} (test): no test shows it"));
            }
            _ => {}
        }
    }
    to_owner.extend(would_meet.iter().cloned());
    let earlier: i64 = ledger.conn().query_row(
        "SELECT count(*) FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
           AND json_extract(payload_json, '$.check') = ?2
           AND json_extract(payload_json, '$.sent_back') = 1",
        params![input.work, CHECK],
        |r| r.get(0),
    )?;
    let sent_back = missing && earlier < send_backs;
    let to_owner: Vec<_> = to_owner
        .iter()
        .take(BRIEF_ITEMS)
        .map(|i| cut(i, NOTE_CHARS))
        .collect();
    input.fields.extend([
        ("cases".into(), json!(cases)),
        ("would_meet".into(), json!(would_meet)),
        ("to_owner".into(), json!(to_owner)),
        ("sent_back".into(), json!(sent_back)),
        (
            "result".into(),
            json!(if sent_back { "fail" } else { "pass" }),
        ),
    ]);
    let digest = Sha256::digest(canonical_string(&json!(input.fields)));
    let key = format!("{}:{digest:x}", ledger.run_key(&input)?);
    Ok(ledger.finish_run(actor, &input, true, &key)?.map(Some))
}
