//! The merge verdict: the review session's own decision ([`from_review`]),
//! recorded on the commit as a `merge_verdict` with the harness producer
//! beside the harness's results it was read with ([`harness`]), so the facts
//! and gates that read verdicts read it. No session runs for it.

use std::io;

use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checks::{BODY_CHARS, NOTE_CHARS, Recorded, RunInput, SMALL_CHANGE};
use crate::ledger::{Actor, Checked, Evidence, Ledger, LedgerError, Payload, projection};
use crate::pipeline::{Fact, Pipeline, canonical_string};
use crate::review::{self, cut, cuts};
use crate::suites::passed_alone;

/// The event's check, with the harness producer.
pub const EVENT_CHECK: &str = "merge_verdict";
/// Of `proven` and `not_proven`, the items kept.
const ITEMS: usize = 20;
/// Of each file a smoke claim attached, the end shown.
const CLAIM_BYTES: usize = 4 * 1024;

/// The harness's own results on one commit, as the verdict is shown them.
pub struct Harness {
    /// The key fields of the newest harness `diff`, `tests` and complete
    /// `review` on the commit, and the lane's findings that still block.
    /// Nothing in it names the commit it judges (`smoke.from` names an
    /// earlier one), so the same results on an amended commit read the
    /// same. The caller adds the plan's
    /// `cases` ([`crate::cases::shown`]).
    pub shown: Value,
    /// The sha256 of `shown`'s canonical JSON, less the smoke claims and
    /// `cases`: kept on the event as information.
    pub sha256: String,
    /// The ids of the events it was read from.
    pub read: Value,
}

/// What the harness holds on lane `work`'s commit `head`, or what it still
/// lacks there: a verdict needs a clean commit, with a `diff` and a `complete` review (a carried one
/// counts) keyed `review_key`, the key [`review::Plan::require`] gives the
/// lenses the base profile requires now, and when the base profile declares a smoke (`smoke_declared`)
/// a newest harness smoke that passed; when it does not, no harness smoke
/// is read. So a NO cannot be caused by running the verdict early.
/// Blocking findings do not stop it: they are shown. The smoke is shown as [`smoke`] reads it; the lane's claim is
/// left out of the digest.
pub fn harness(
    ledger: &Ledger,
    store: &Evidence,
    work: i64,
    head: &str,
    review_key: &str,
    smoke_declared: bool,
) -> Result<Result<Harness, &'static str>, LedgerError> {
    let Some(diff) = newest(ledger, work, "diff", head)? else {
        return Ok(Err("diff"));
    };
    let passed = |p: &Payload| p.rest.get("result") == Some(&json!("pass"));
    let review = newest(ledger, work, "review", head)?.filter(|(_, p)| {
        p.rest.get("complete") == Some(&json!(true))
            && p.rest.get("profile").and_then(Value::as_str) == Some(review_key)
    });
    let Some(review) = review else {
        return Ok(Err(
            "complete review by the lenses the base profile requires now",
        ));
    };
    if smoke_declared {
        match newest(ledger, work, "smoke", head)? {
            None => return Ok(Err("smoke (the base profile declares [smoke])")),
            Some((_, p)) if !passed(&p) => {
                return Ok(Err("smoke that passes (the newest failed)"));
            }
            Some(_) => {}
        }
    }
    let pick = |p: &Payload, keys: &[&str]| -> Value {
        let got = keys
            .iter()
            .map(|k| (k.to_string(), p.rest.get(*k).cloned()));
        Value::Object(got.map(|(k, v)| (k, v.unwrap_or(Value::Null))).collect())
    };
    // Once each.
    let mut blocking: Vec<_> = ledger
        .blocking_findings(work)?
        .into_iter()
        .map(|f| (f.finding_key, f.severity, f.status, f.title))
        .collect();
    blocking.sort();
    blocking.dedup();
    let blocking = blocking.into_iter().map(|(key, severity, status, title)| {
        json!({"key": key, "severity": severity, "status": status, "title": title})
    });
    let mut shown = json!({
        "diff": pick(&diff.1, &["files", "added", "removed", "code_lines", "removed_code", "test_lines", "changes_code", "uncounted_files", "asset_files"]),
        // From the lens rows: a review carried to an amend has no
        // findings of its own.
        "review": {"complete": true, "findings": found(&review.1)},
        "blocking_findings": blocking.collect::<Vec<_>>(),
        "smoke": smoke(ledger, store, work, head)?,
    });
    if !smoke_declared {
        shown["smoke"]["harness"] = Value::Null;
    }
    shown["smoke"]["declared"] = json!(smoke_declared);
    let mut hashed = shown.clone();
    hashed["smoke"]["lane_claim"] = Value::Null;
    if let Some(from) = hashed["smoke"].get_mut("from") {
        from["lane_claim"] = Value::Null;
    }
    Ok(Ok(Harness {
        sha256: format!("{:x}", Sha256::digest(canonical_string(&hashed))),
        read: json!({"diff": diff.0, "review": review.0}),
        shown,
    }))
}

/// The newest harness `check` on lane `work`'s commit `head`, or the failed one that
/// `projection::stands` after it.
pub fn newest(
    ledger: &Ledger,
    work: i64,
    check: &str,
    head: &str,
) -> Result<Option<(i64, Payload)>, LedgerError> {
    let mut stmt = ledger.conn().prepare(
        "SELECT id, payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
           AND json_extract(payload_json, '$.check') = ?2
           AND json_extract(payload_json, '$.head_sha') = ?3
           AND json_extract(payload_json, '$.producer.kind') = 'harness'
         ORDER BY id",
    )?;
    let mut kept: Option<(i64, Payload)> = None;
    for row in stmt.query_map(params![work, check, head], |r| {
        Ok((r.get(0)?, r.get::<_, String>(1)?))
    })? {
        let (id, p) = row?;
        let p = serde_json::from_str(&p).map_err(io::Error::other)?;
        let stands = |(_, old): &(i64, Payload)| projection::stands(old, &p);
        if !passed_alone(&p) && !kept.as_ref().is_some_and(stands) {
            kept = Some((id, p));
        }
    }
    Ok(kept)
}

/// The newest commit of lane `work` whose harness `tests` ([`newest`]) passed.
pub fn passing_tests(ledger: &Ledger, work: i64) -> Result<Option<String>, LedgerError> {
    let mut stmt = ledger.conn().prepare(
        "SELECT json_extract(payload_json, '$.head_sha') FROM events
          WHERE lane_id = ?1 AND kind = 'check.finished'
            AND json_extract(payload_json, '$.check') = 'tests'
            AND json_extract(payload_json, '$.producer.kind') = 'harness'
          GROUP BY 1 ORDER BY max(id) DESC",
    )?;
    for head in stmt.query_map([work], |r| r.get::<_, String>(0))? {
        let head = head?;
        let ran = newest(ledger, work, "tests", &head)?;
        if ran.is_some_and(|(_, p)| p.rest.get("result") == Some(&json!("pass"))) {
            return Ok(Some(head));
        }
    }
    Ok(None)
}

/// The newest commit of lane `work` whose smoke passed (`projection::smokes`); with
/// `harness` (the base profile declares `[smoke]`), whose harness smoke passed.
pub fn passing_smoke(
    ledger: &Ledger,
    work: i64,
    harness: bool,
) -> Result<Option<String>, LedgerError> {
    let smokes = projection::smokes(ledger.conn(), work, harness)?;
    Ok(smokes.into_iter().find(|(_, ok)| *ok).map(|(sha, _)| sha))
}

/// The commits of lane `work` whose newest smoke ran to its end and failed, newest first.
pub fn failed_smokes(ledger: &Ledger, work: i64) -> Result<Vec<String>, LedgerError> {
    let mut stmt = ledger.conn().prepare(
        "SELECT payload_json->>'head_sha', max(id),
                coalesce(payload_json->>'$.run.exit' != 0, payload_json->>'result' = 'fail'
                  AND payload_json->>'timed_out' = 0, 0) AS failed
           FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
            AND payload_json->>'check' = 'smoke' AND payload_json->>'outcome' = 'ran'
          GROUP BY 1 HAVING failed ORDER BY 2 DESC",
    )?;
    let rows = stmt.query_map([work], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Lane `work`'s smoke skips for a small change, oldest first: each commit and its
/// `small_change`.
pub fn smoke_skips(ledger: &Ledger, work: i64) -> Result<Vec<(String, Value)>, LedgerError> {
    let mut stmt = ledger.conn().prepare(
        "SELECT payload_json->>'$.head_sha', payload_json->>'$.small_change' FROM events
          WHERE lane_id = ?1 AND kind = 'check.finished' AND payload_json->>'$.check' = 'smoke'
            AND payload_json->>'$.reason' = 'small_change' ORDER BY id",
    )?;
    let rows = stmt.query_map([work], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (sha, small) = row?;
        out.push((sha, serde_json::from_str(&small).map_err(io::Error::other)?));
    }
    Ok(out)
}

/// The findings a review's lenses raised, by their rows.
fn found(review: &Payload) -> u64 {
    let rows = review.rest.get("lenses").and_then(Value::as_array);
    rows.into_iter()
        .flatten()
        .filter_map(|r| r["findings"].as_u64())
        .sum()
}

/// What a `tests` or `smoke` run did, and the suites it could not run, without
/// `ms`, which differs on every run of the same commands.
fn ran(p: &Payload) -> Value {
    let commands = p.rest.get("commands").and_then(Value::as_array);
    let commands = commands.into_iter().flatten();
    let commands = commands.map(|c| json!({"argv": c["argv"], "exit": c["exit"]}));
    let field = |k: &str| p.rest.get(k).cloned().unwrap_or(Value::Null);
    let mut ran = json!({"result": field("result"), "timed_out": field("timed_out"), "commands": commands.collect::<Vec<_>>()});
    if let Some(not_run) = p.rest.get("not_run") {
        ran["not_run"] = not_run.clone();
    }
    ran
}

/// The newest smoke on lane `work`'s commit `head`, as the
/// review is shown it: `harness`, what `check run smoke` ran, and
/// `lane_claim`, what a session recorded with `check record --check smoke`
/// (on `head` or a short form of it) and the end of each evidence file it
/// attached, read from `store`; null for none. Where `head` carries an earlier
/// commit's smoke or skipped from it (`smoke.from`), `from` is that commit's,
/// with `commit`.
pub fn smoke(
    ledger: &Ledger,
    store: &Evidence,
    work: i64,
    head: &str,
) -> Result<Value, LedgerError> {
    let mut shown = smoke_on(ledger, store, work, head)?;
    if let Fact::Str(from) = ledger.project(work, Some(head))?.get("smoke.from") {
        let mut earlier = smoke_on(ledger, store, work, from)?;
        earlier["commit"] = json!(from);
        shown["from"] = earlier;
    }
    Ok(shown)
}

/// The newest smoke on lane `work`'s commit `head` alone, as [`smoke`] shows it.
fn smoke_on(
    ledger: &Ledger,
    store: &Evidence,
    work: i64,
    head: &str,
) -> Result<Value, LedgerError> {
    let harness = newest(ledger, work, "smoke", head)?.map(|(_, p)| ran(&p));
    let claim: Option<String> = ledger
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
               AND json_extract(payload_json, '$.check') = 'smoke'
               AND json_extract(payload_json, '$.producer.kind') = 'session'
               AND substr(?2, 1, length(json_extract(payload_json, '$.head_sha')))
                 = json_extract(payload_json, '$.head_sha')
             ORDER BY id DESC LIMIT 1",
            params![work, head],
            |r| r.get(0),
        )
        .optional()?;
    let claim = match claim {
        Some(p) => {
            let p: Payload = serde_json::from_str(&p).map_err(io::Error::other)?;
            let files = p.rest.get("evidence_files").and_then(Value::as_array);
            let mut shown = Vec::new();
            for f in files.into_iter().flatten() {
                let text = store.get(f["sha256"].as_str().unwrap_or_default())?;
                let mut from = text.len().saturating_sub(CLAIM_BYTES);
                while !text.is_char_boundary(from) {
                    from += 1;
                }
                shown.push(json!({"path": f["path"], "end": &text[from..]}));
            }
            let field = |k: &str| p.rest.get(k).cloned();
            let (reason, run, small) = (field("reason"), field("run"), field(SMALL_CHANGE));
            json!({"outcome": p.outcome, "reason": reason, "run": run, "small_change": small, "evidence_files": shown})
        }
        None => Value::Null,
    };
    Ok(json!({"harness": harness, "lane_claim": claim}))
}

/// The verdict's answer.
pub fn schema() -> Value {
    let list = json!({"type": "array", "items": {"type": "string"}});
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["decision", "why", "proven", "not_proven"],
        "properties": {
            "decision": {"type": "string", "enum": ["yes", "no"]},
            "why": {"type": "string"},
            "proven": list,
            "not_proven": list,
            "would_meet": list,
        },
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Said {
    pub decision: String,
    pub why: String,
    pub proven: Vec<String>,
    pub not_proven: Vec<String>,
    #[serde(default)]
    pub would_meet: Vec<String>,
}

/// The session's answer, or why it is none: anything but `yes` or `no`
/// with a why. Never read as either.
pub fn said(output: Value) -> Result<Said, String> {
    let said: Said =
        serde_json::from_value(output).map_err(|e| format!("not a verdict answer: {e}"))?;
    if !matches!(said.decision.as_str(), "yes" | "no") {
        return Err(format!("unknown decision {:?}", said.decision));
    }
    if said.why.trim().is_empty() {
        return Err("not a verdict answer: no why".into());
    }
    Ok(said)
}

/// What a `merge_verdict` keeps of the [`Harness`] it was given.
fn read(harness: &Harness) -> [(String, Value); 3] {
    [
        ("facts".into(), harness.read.clone()),
        ("facts_sha256".into(), json!(harness.sha256)),
        (
            "smoke_declared".into(),
            harness.shown["smoke"]["declared"].clone(),
        ),
    ]
}

/// A decision's fields as a `merge_verdict` (and a lean review's `verdict`)
/// keeps them: `why` cut to 600 characters (`why_truncated` says whether it
/// was), each of at most 20 `proven`, `not_proven` and `would_meet` items to
/// 500.
pub(crate) fn said_fields(said: &Said) -> [(String, Value); 6] {
    let items = |l: &[String]| -> Value {
        json!(
            l.iter()
                .take(ITEMS)
                .map(|i| cut(i, NOTE_CHARS))
                .collect::<Vec<_>>()
        )
    };
    [
        ("decision".into(), json!(said.decision)),
        ("why".into(), json!(cut(&said.why, BODY_CHARS))),
        ("why_truncated".into(), json!(cuts(&said.why, BODY_CHARS))),
        ("proven".into(), items(&said.proven)),
        ("not_proven".into(), items(&said.not_proven)),
        ("would_meet".into(), items(&said.would_meet)),
    ]
}

/// `check run verdict`: no session, one harness `merge_verdict` on
/// `input.head` with the decision of the complete review on that head that
/// `harness` read (`from_review`, a carried one's copied with it). On a
/// review carried `after_review` (commits no one reviewed): the same
/// decision with `after_review`, and the reviewed commit and its decision in
/// `why`. A no is recorded yes once every blocking finding of the fresh review it
/// came from is `settled` and the lane has none left, its why naming each. Keyed by the run key, the
/// review and the harness digest, which lists the blocking findings, so the
/// same reads replay and a settled finding does not.
pub fn from_review(
    ledger: &Ledger,
    actor: &Actor,
    mut input: RunInput,
    pipeline: &Pipeline,
    harness: &Harness,
) -> Checked<Recorded> {
    input.check = EVENT_CHECK.into();
    input.profile = Some(pipeline.hash.clone());
    let review = harness.read["review"].as_i64().unwrap_or_default();
    let mut key = format!("{}:{review}:{}", ledger.run_key(&input)?, harness.sha256);
    let lists_cuts = crate::cases::send_backs(pipeline) == 0;
    let moved: Option<i64> = ledger.conn().query_row(
        "SELECT max(event_id) FROM findings
          WHERE lane_id = ?1 AND title LIKE 'cut:%' AND event_id != check_event_id",
        [input.work],
        |r| r.get(0),
    )?;
    if let Some(moved) = moved.filter(|_| lists_cuts) {
        key += &format!(":cuts{moved}");
    }
    if let Some(stored) = ledger.run_replay(&key)? {
        return Ok(Ok(stored));
    }
    let payload: String = ledger.conn().query_row(
        "SELECT payload_json FROM events WHERE id = ?1",
        [review],
        |r| r.get(0),
    )?;
    let p: Payload = serde_json::from_str(&payload).map_err(io::Error::other)?;
    let mut said = p.rest.get("verdict").cloned().unwrap_or_default();
    let carried = p.rest.get("carried_by") == Some(&json!("after_review"));
    let alone = p.rest.get(review::VERDICT_FROM).and_then(Value::as_i64);
    let after = carried || alone.is_some();
    input.fields.extend(read(harness));
    input.fields.extend([
        ("from_review".into(), json!(review)),
        ("after_review".into(), json!(after)),
    ]);
    if after {
        let from = alone.or(p.rest.get("carried_from").and_then(Value::as_i64));
        let at: String = ledger.conn().query_row(
            "SELECT json_extract(payload_json, '$.head_sha') FROM events WHERE id = ?1",
            [from],
            |r| r.get(0),
        )?;
        let decided = said["decision"].as_str().unwrap_or_default().to_string();
        let since = match carried {
            true => "commits after it are not rechecked",
            false if p.rest.get("lenses") == Some(&json!([])) => {
                "only the second review read the commits after it"
            }
            false => "only the required reviews read the commits after it",
        };
        let prefix = format!("Reviewed at {at}, which said {decided}; {since}.");
        prefix_why(&mut said, &prefix);
    }
    let fresh = ["rechecked_from", "carried_from"]
        .iter()
        .find_map(|k| p.rest.get(*k).and_then(Value::as_i64))
        .unwrap_or(review);
    if said["decision"] == "no"
        && !p.rest.contains_key(review::NO_STANDS)
        && harness.shown["blocking_findings"] == json!([])
        && let Some(settled) = settled(ledger, input.work, fresh, lists_cuts)?
    {
        said["decision"] = json!("yes");
        let prefix = format!(
            "The review said no; every blocking finding it raised is settled since: {}.",
            settled.join(", ")
        );
        prefix_why(&mut said, &prefix);
    }
    let lenses = p.rest.get("lenses").and_then(Value::as_array);
    let lenses = lenses.into_iter().flatten();
    let lenses = lenses.filter_map(|l| l["lens"].as_str().filter(|l| *l != review::LEAN));
    let lenses: Vec<_> = lenses.map(|l| format!("{l}-")).collect();
    let open = harness.shown["blocking_findings"].as_array();
    let open = open.into_iter().flatten().filter(|f| {
        let key = f["key"].as_str().unwrap_or_default();
        lenses.iter().any(|l| key.starts_with(l))
    });
    let open: Vec<_> = open.filter_map(|f| f["title"].as_str()).collect();
    if said["decision"] == "yes" && !open.is_empty() {
        said["decision"] = json!("no");
        let prefix = format!("A required review still blocks: {}.", open.join(", "));
        prefix_why(&mut said, &prefix);
    }
    if let Value::Object(said) = said {
        input.fields.extend(said);
    }
    ledger.finish_run(actor, &input, true, &key)
}

/// `said`'s `why` after the harness's `prefix`, cut again;
/// `why_truncated` once that cut drops any of it.
fn prefix_why(said: &mut Value, prefix: &str) {
    let why = format!("{prefix} {}", said["why"].as_str().unwrap_or_default());
    if cuts(&why, BODY_CHARS) {
        said["why_truncated"] = json!(true);
    }
    said["why"] = json!(cut(&why, BODY_CHARS));
}

/// Each blocking finding of review `id` on lane `work` as `"<title>"
/// <status>` (a waiver with its kind), when there is one and each is
/// waived (not `accepted`), refuted or fixed; else none. With `lists_cuts`, `cut:`
/// findings the harness stored as `improvement` count too.
fn settled(
    ledger: &Ledger,
    work: i64,
    id: i64,
    lists_cuts: bool,
) -> Result<Option<Vec<String>>, LedgerError> {
    let sql = format!(
        "SELECT title, status, (SELECT json_extract(payload_json, '$.waiver.kind') FROM events
                                 WHERE id = f.event_id AND kind = 'finding.updated')
           FROM findings f WHERE lane_id = ?1 AND check_event_id = ?2
            AND (severity NOT IN ({}) OR (?3 AND title LIKE 'cut:%' AND EXISTS (
              SELECT 1 FROM events e, json_each(e.payload_json, '$.findings') j
               WHERE e.id = f.check_event_id AND j.value->>'$.finding_key' = f.finding_key
                 AND j.value->>'$.raised_as' IS NOT NULL))) ORDER BY id",
        review::quiet()
    );
    let mut stmt = ledger.conn().prepare(&sql)?;
    let rows = stmt.query_map(params![work, id, lists_cuts], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let (mut settled, mut blocked, mut open_cut) = (Vec::new(), false, false);
    for row in rows {
        let row = row?;
        let cut = lists_cuts && row.0.starts_with("cut:");
        blocked |= !cut;
        let item = match row {
            (t, s, Some(kind)) if s == "waived" && kind != "accepted" => {
                format!("{t:?} waived ({kind})")
            }
            (t, s, _) if s == "refuted" || s == "fixed" => format!("{t:?} {s}"),
            _ if cut => {
                open_cut = true;
                continue;
            }
            _ => return Ok(None),
        };
        settled.push(item);
    }
    Ok((!settled.is_empty() && (blocked || !open_cut)).then_some(settled))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::CheckInput;
    use crate::ledger::{Findings, Refusal};
    use crate::work::{ClaimInput, CreateInput};

    const TREE: &str = "def5678";

    /// A verdict's `why` past 600 characters is cut and says so, and so is
    /// one the harness cuts again after its own prefix.
    #[test]
    fn a_long_why_is_flagged() {
        let why = |n: usize| Said {
            decision: "no".into(),
            why: "w".repeat(n),
            proven: vec![],
            not_proven: vec![],
            would_meet: vec![],
        };
        for (n, cut) in [(600, false), (601, true)] {
            let said = serde_json::Map::from_iter(said_fields(&why(n)));
            assert_eq!(said["why"].as_str().unwrap().len(), 600.min(n), "{n}");
            assert_eq!(said["why_truncated"], json!(cut), "{n}");
        }
        let mut said = Value::Object(serde_json::Map::from_iter(said_fields(&why(590))));
        prefix_why(&mut said, "Reviewed at abc.");
        assert_eq!(said["why"].as_str().unwrap().len(), 600);
        assert_eq!(said["why_truncated"], json!(true));
    }

    /// A ledger with lane 1 claimed by [`me`].
    fn lane() -> (tempfile::TempDir, Ledger) {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open_and_migrate(&dir.path().join("ledger.db")).unwrap();
        let input = CreateInput {
            title: "t".into(),
            source: Some("manual".into()),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        let item = ledger.work_create(&me(), &input, None, false);
        item.unwrap().unwrap();
        let claim = ledger.work_claim(&me(), 1, &ClaimInput::default(), None, false);
        claim.unwrap().unwrap();
        (dir, ledger)
    }

    /// The lane's own session.
    fn me() -> Actor {
        Actor {
            agent: Some("a".into()),
            session: Some("s".into()),
        }
    }

    fn run(check: &str, head: &str, fields: Value) -> RunInput {
        RunInput {
            work: 1,
            check: check.into(),
            head: head.into(),
            tree: TREE.into(),
            profile: Some("p".into()),
            fields: fields.as_object().cloned().unwrap_or_default(),
            ..RunInput::default()
        }
    }

    /// The harness's `check` on `head`, as `check run` writes it.
    fn measured(ledger: &Ledger, check: &str, head: &str, fields: Value) {
        let mut input = run(check, head, fields);
        if check == "review" {
            let f = serde_json::from_value(json!({"finding_key": "k", "severity": "blocker",
                "title": "T", "body": "b"}));
            input.findings = Some(Findings::List(vec![f.unwrap()]));
        }
        ledger.check_run(&me(), &input).unwrap().unwrap();
    }

    /// Diff and a complete review on `head`.
    fn all(ledger: &Ledger, head: &str) {
        measured(ledger, "diff", head, json!({"files": 1, "code_lines": 4}));
        let review = json!({"complete": true, "lenses": [{"lens": "lean", "findings": 1}]});
        measured(ledger, "review", head, review);
    }

    /// The lane's own session may write the harness's `merge_verdict` (it
    /// starts `check run verdict`), never a session one.
    #[test]
    fn the_harness_verdict_is_the_binarys_whoever_started_it() {
        let (_dir, ledger) = lane();
        let said = CheckInput {
            work: 1,
            check: EVENT_CHECK.into(),
            head: "abc1234".into(),
            outcome: "ran".into(),
            decision: Some("yes".into()),
            ..CheckInput::default()
        };
        let Err(Refusal::InvalidInput(why)) = ledger.check_record(&me(), &said).unwrap() else {
            unreachable!("a session verdict from the lane's session is refused");
        };
        assert!(why.starts_with("session s has held lane 1"), "{why}");
        let input = run(EVENT_CHECK, "abc1234", json!({"decision": "yes"}));
        let written = ledger
            .finish_run(&me(), &input, true, "k")
            .unwrap()
            .unwrap();
        assert_eq!(written.payload.rest["producer"]["kind"], "harness");
    }

    /// A verdict needs the commit's diff and a complete review; the
    /// facts never name the commit, so an amend's same results (its review
    /// raising the same finding again) read the same.
    #[test]
    fn the_facts_need_diff_and_a_complete_review() {
        let (dir, ledger) = lane();
        let store = Evidence::beside(&dir.path().join("ledger.db"));
        let lacks = |head: &str| harness(&ledger, &store, 1, head, "p", false).unwrap().err();
        assert_eq!(lacks("abc1234"), Some("diff"));
        measured(
            &ledger,
            "diff",
            "abc1234",
            json!({"files": 1, "code_lines": 4}),
        );
        assert_eq!(
            lacks("abc1234"),
            Some("complete review by the lenses the base profile requires now")
        );
        measured(&ledger, "review", "abc1234", json!({"complete": false}));
        assert_eq!(
            lacks("abc1234"),
            Some("complete review by the lenses the base profile requires now")
        );
        all(&ledger, "abc1234");
        let first = harness(&ledger, &store, 1, "abc1234", "p", false)
            .unwrap()
            .unwrap();
        let want = json!({
            "diff": {"files": 1, "added": null, "removed": null, "code_lines": 4,
                     "removed_code": null, "test_lines": null, "changes_code": null, "uncounted_files": null, "asset_files": null},
            "review": {"complete": true, "findings": 1},
            "blocking_findings": [{"key": "k", "severity": "blocker", "status": "open", "title": "T"}],
            "smoke": {"harness": null, "lane_claim": null, "declared": false},
        });
        assert_eq!(first.shown, want);
        assert_eq!(first.read, json!({"diff": 3, "review": 5}));
        all(&ledger, "fed4321");
        let amend = harness(&ledger, &store, 1, "fed4321", "p", false)
            .unwrap()
            .unwrap();
        assert_eq!(
            (&amend.sha256, amend.read["diff"].clone()),
            (&first.sha256, json!(6))
        );
    }

    /// A session's smoke claim is shown with the end of each file it
    /// attached, labelled a claim, and leaves the digest as it was; when
    /// the profile declares a smoke the harness's own result is needed and
    /// is a fact, else it is not read.
    #[test]
    fn a_smoke_claim_is_shown_not_hashed() {
        let (dir, ledger) = lane();
        let store = Evidence::beside(&dir.path().join("ledger.db"));
        all(&ledger, "abc1234");
        let before = harness(&ledger, &store, 1, "abc1234", "p", false)
            .unwrap()
            .unwrap();
        let log = format!("{}SAW", "x".repeat(5000));
        let stored = store.put(&log).unwrap();
        let file = crate::checks::Attached {
            path: "out.log".into(),
            sha256: stored.hash,
            bytes: log.len() as u64,
            truncated: false,
            redactions: 0,
        };
        let claim = CheckInput {
            work: 1,
            check: "smoke".into(),
            head: "abc1234".into(),
            outcome: "ran".into(),
            run: Some(json!({"argv": ["bash", "s.sh"], "exit": 0})),
            ..CheckInput::default()
        };
        let fresh = Actor {
            agent: Some("a".into()),
            session: Some("fresh".into()),
        };
        ledger
            .check_record_with(&fresh, &claim, &[file], false)
            .unwrap()
            .unwrap();
        let claimed = harness(&ledger, &store, 1, "abc1234", "p", false)
            .unwrap()
            .unwrap();
        let shown = &claimed.shown["smoke"]["lane_claim"];
        let end = shown["evidence_files"][0]["end"].as_str().unwrap();
        assert_eq!((&shown["outcome"], end.len()), (&json!("ran"), CLAIM_BYTES));
        assert!(end.ends_with("SAW"));
        assert_eq!(claimed.sha256, before.sha256);
        // A profile that declares a smoke needs a passing harness one; one
        // that does not leaves it out of the facts.
        let declared = |on: bool| harness(&ledger, &store, 1, "abc1234", "p", on).unwrap();
        let missing = "smoke (the base profile declares [smoke])";
        assert_eq!(declared(true).err(), Some(missing));
        measured(&ledger, "smoke", "abc1234", json!({"result": "fail"}));
        let failed = "smoke that passes (the newest failed)";
        assert_eq!(declared(true).err(), Some(failed));
        measured(&ledger, "smoke", "abc1234", json!({"result": "pass"}));
        let ran = declared(true).unwrap();
        assert_eq!(ran.shown["smoke"]["harness"]["result"], "pass");
        assert_ne!(ran.sha256, before.sha256);
        assert_eq!(declared(false).unwrap().sha256, before.sha256);
    }
}
