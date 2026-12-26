//! Check events: `check record` (a fresh session's checks), `check run`
//! (the harness's, measured by the binary), `reviews record` (a daisy
//! review job's result, as `daisy-cli reviews get` read it), and `reviews
//! get` / `jobs get` answering for recorded jobs in daisy's shapes
//! (events.md, checks). Also the moves of a review's findings and the
//! read of those that still block.

use std::time::Instant;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::ledger::projection::{UNSETTLED, project};
use crate::ledger::{
    Actor, Applied, Checked, EventKind, Finding, Findings, Ledger, LedgerError, Mutation, Payload,
    Refusal, canonical_at, exists, has_held, redact_payload,
};
use crate::pipeline::{Fact, canonical_string};
use crate::questions::{ASKED, CLOSED, chat_answer, unanswerable};
use crate::review;

const ENTITY: &str = "work item";
const JOB: &str = "job";
/// Daisy's cut on a finding body (`REVIEW_VIEW_BODY_CHARS`).
pub(crate) const BODY_CHARS: usize = 600;

/// Each session check and the reasons it may be skipped for.
pub const CHECKS: &[(&str, &[&str])] = &[
    ("plan_check", &["measure", "investigation", "docs", "tests"]),
    ("quality_gate", &["no_code", "tests"]),
    ("merge_verdict", &[]),
    ("smoke", &["nothing_runs", "attempt_failed", SMALL_CHANGE]),
    ("kept_tests", &["none"]),
    ("review_round", &[]),
];

/// The smoke skip a pipeline with limit [`SMOKE_SKIP_LINES`] takes in place of a new smoke.
pub const SMALL_CHANGE: &str = "small_change";
/// The code lines since the lane's last passing smoke that a [`SMALL_CHANGE`] skip stays under.
pub const SMOKE_SKIP_LINES: &str = "smoke_skip_lines";

/// The check events that carry a daisy job. Matches the `events_job`
/// index (migration 0002) term for term, or lookups scan every event.
const JOB_EVENTS: &str = "kind IN ('check.requested', 'check.finished')
      AND json_extract(payload_json, '$.job') = ?1";

#[derive(Clone, Debug, Default)]
pub struct CheckInput {
    pub work: i64,
    pub check: String,
    pub head: String,
    pub outcome: String,
    pub reason: Option<String>,
    pub decision: Option<String>,
    pub findings: Option<u64>,
    /// A smoke claim's run of its command (`check record --run`): `argv`
    /// and `exit`, null when it was killed or timed out.
    pub run: Option<Value>,
    /// A [`SMALL_CHANGE`] smoke skip's `{from, code_lines, note}`.
    pub small_change: Option<Value>,
}

/// A field of a tree-keyed check and the value it must hold, or none.
pub(crate) type TreeFilter = Option<(&'static str, rusqlite::types::Value)>;

/// A review's `plan_answers`: the digest of the plan findings and answers
/// its lenses were shown, absent when there were none. A result is reused
/// only under the same one, so a changed answer reviews again.
fn plan_answers(input: &RunInput) -> Option<&str> {
    input.fields.get("plan_answers").and_then(Value::as_str)
}

/// The event whose session ran `r`: its `carried_from`, else itself.
pub(crate) fn session_of(r: &Recorded) -> i64 {
    let from = r.payload.rest.get("carried_from").and_then(Value::as_i64);
    from.unwrap_or(r.event_id)
}

/// A smoke's evidence files, as many as a handoff's smoke entries.
pub const EVIDENCE_FILES: usize = 12;

/// Whether `n` evidence files may go with check `check`: smoke only, at
/// most [`EVIDENCE_FILES`]. Checked before any file is read.
pub fn evidence_ok(check: &str, n: usize) -> Result<(), Refusal> {
    if n > 0 && check != "smoke" {
        return Err(Refusal::InvalidInput(
            "--evidence goes with smoke only".into(),
        ));
    }
    if n > EVIDENCE_FILES {
        return Err(Refusal::InvalidInput(format!(
            "--evidence takes at most {EVIDENCE_FILES} files"
        )));
    }
    Ok(())
}

/// One evidence file a session attached to its check, in the evidence
/// store: its path in the lane's worktree, the stored text's hash and
/// what the store did to it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Attached {
    pub path: String,
    pub sha256: String,
    /// The file's size as read.
    pub bytes: u64,
    pub truncated: bool,
    pub redactions: u64,
}

/// `check run`'s input: what the harness measured on the lane's commit
/// `head`, whose tree is `tree`, and the executable that measured it.
#[derive(Clone, Debug, Default)]
pub struct RunInput {
    pub work: i64,
    pub check: String,
    pub head: String,
    pub tree: String,
    /// The sha256 of the profile the check ran by, for a check that reads
    /// one: a changed profile is a different run.
    pub profile: Option<String>,
    /// The check's own fields, as the payload carries them.
    pub fields: Map<String, Value>,
    /// A review's findings.
    pub findings: Option<Findings>,
    pub evidence_ref: Option<String>,
    pub bin: String,
    pub version: String,
    /// When its `check run` started; none writes no `elapsed_ms`.
    pub started: Option<Instant>,
    /// How long its harness checkout took; none when it built none.
    pub checkout_ms: Option<u64>,
}

pub const ATTENTION_TYPES: &[&str] = &[
    "asked",
    "answered",
    "nudged",
    "sent_back",
    "revived",
    "stopped",
    "prompted",
];
pub const ATTENTION_BY: &[&str] = &["orchestrator", "owner"];
pub const QUESTION_REASONS: &[&str] = &[
    "question.done_ambiguous",
    "question.scope",
    "question.one_way",
    "question.recorded_decision",
    "question.size",
    "question.investigation",
    "question.verdict_no",
    "question.product",
    "question.seam_reject",
    "question.overlap",
];
/// An attention note's cap, in characters: one line, not a document.
pub const NOTE_CHARS: usize = 500;

/// `attention record`'s input. `kind` is `--type`.
#[derive(Clone, Debug, Default)]
pub struct AttentionInput {
    pub work: i64,
    pub kind: String,
    pub by: String,
    pub reason: Option<String>,
    pub round: Option<u64>,
    pub answers: Option<i64>,
    pub note: Option<String>,
    /// `ask`'s, on `asked` only.
    pub ask: Option<AskInput>,
    /// What a yes to the question lets the lane run (#632).
    pub act: Option<String>,
    /// The whole prompt, on `prompted` from `hook prompt` only: no command
    /// sets it, so a `prompted` with one is a prompt the hook saw.
    pub body: Option<String>,
    pub idempotency_key: Option<String>,
}

/// What `ask` adds to the question itself (`note`).
#[derive(Clone, Debug, Default)]
pub struct AskInput {
    pub recommendation: String,
    pub options: Vec<String>,
    pub blocks: String,
    pub link: Option<String>,
}

/// `work merged`'s input: what the forge says about the merge.
#[derive(Clone, Debug, Default)]
pub struct MergedInput {
    pub work: i64,
    pub pr: String,
    pub merge_sha: String,
    pub head: String,
    pub merged_at: String,
    pub patch_id: Option<String>,
}

/// `escape record`'s input: a later fix of the merged PR `pr` caused.
/// `revert` is the revert scan's, never a flag.
#[derive(Clone, Debug, Default)]
pub struct EscapeInput {
    pub pr: String,
    pub fix: String,
    pub note: String,
    pub reached_prod: bool,
    pub revert: bool,
}

/// What `check record` wrote, or the event a retry replayed.
#[derive(Clone, Debug, Serialize)]
pub struct Recorded {
    pub event_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_id: Option<i64>,
    pub kind: &'static str,
    pub replayed: bool,
    pub at: String,
    pub payload: Payload,
}

/// A move of one finding, addressed as the ledger addresses it: the
/// `check.finished` that raised it and its key there.
#[derive(Clone, Debug, Default)]
pub struct FindingMove {
    pub check_event_id: i64,
    pub finding_key: String,
    pub status: String,
    /// Required to dispute or waive.
    pub reason: Option<String>,
    /// The commit that fixes it; required for `fixed`.
    pub head_sha: Option<String>,
    /// A waiver's kind, one of [`WAIVER_KINDS`]; required to waive.
    pub waiver_kind: Option<String>,
    /// What backs a waiver: the commit and test, the file:line, the owner
    /// text or the follow-up issue. Required for `fixed` and `disproved`.
    pub waiver_ref: Option<String>,
}

/// Why a finding is waived. `fixed` and `disproved` name their proof;
/// the rest are countersigned: written by a session fresh to the lane.
pub const WAIVER_KINDS: &[&str] = &["fixed", "disproved", "scope", "deferred", "accepted"];

/// The outcome a lane gives a finding it leaves unsettled (#326), as
/// `stats` `finding_outcomes` names it.
pub const LANE_OUTCOMES: &[&str] = &["wrong", "intentional", "did_not_matter"];

/// The owner's rating of a merged lane (`work rate`).
pub const RATINGS: &[&str] = &["clean", "rework", "bad"];

/// [`Ledger::limit_waive`]'s waivers: the check and the field it sets.
pub const SIZE_WAIVER: (&str, &str) = ("size_waiver", "lines");
pub const ROUNDS_WAIVER: (&str, &str) = ("rounds_waiver", "rounds");
pub const ATTEMPTS_WAIVER: (&str, &str) = ("attempts_waiver", "");
pub const RECHECK_WAIVER: (&str, &str) = ("recheck_waiver", "");
pub const THREADS_WAIVER: (&str, &str) = ("threads_waiver", "threads");

/// The severities that do not block. Nothing checks the severity a review
/// writes, so the rest block, a misspelt or unknown one included: a read
/// that fails closed. `convention` may block under a stricter profile.
pub const NON_BLOCKING_SEVERITIES: &[&str] = &["nit", "improvement", "question", "convention"];

/// A finding that still blocks its lane ([`Ledger::blocking_findings`]).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BlockingFinding {
    pub check_event_id: i64,
    pub finding_key: String,
    pub severity: String,
    pub status: String,
    pub title: String,
}

/// One `check.finished` of a lane ([`Ledger::lane_checks`]): its payload's
/// short fields, null where the check has none.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LaneCheck {
    pub event_id: i64,
    pub at: String,
    pub check: Option<String>,
    pub outcome: Option<String>,
    pub head_sha: Option<String>,
    /// `session`, `harness` or `daisy_worker`.
    pub producer: Option<String>,
    pub agent: Option<String>,
    pub session: Option<String>,
    pub decision: Option<String>,
    /// A harness run's `pass` or `fail`.
    pub result: Option<String>,
    /// The exit code of a smoke claim's script.
    pub exit: Option<i64>,
    pub reason: Option<String>,
    /// A waiver's, or a small change smoke skip's.
    pub note: Option<String>,
    pub lines: Option<i64>,
    pub rounds: Option<i64>,
    pub carried_from: Option<i64>,
    /// How many it raised, never their text.
    pub findings: Option<i64>,
    pub evidence_ref: Option<String>,
}

/// A finding of a complete harness review, of the newest plan check or of
/// the newest daisy PR review that ran ([`Ledger::lane_findings`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LaneFinding {
    pub check_event_id: i64,
    /// `review`, `plan_check` or `pr_review`.
    pub check: String,
    pub finding_key: String,
    pub severity: String,
    pub title: String,
    pub body: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    /// The commit the review that raised it read.
    pub head_sha: Option<String>,
    pub status: String,
    /// The reason of its newest move, when that move gave one.
    pub reason: Option<String>,
    /// The kind of its waiver, when its newest move waived it with one.
    pub waiver: Option<String>,
    /// That waiver's ref, when it has one.
    pub waiver_ref: Option<String>,
    /// Counted by the `no_blocking_findings` gate.
    pub blocks: bool,
    /// The lane has disputed it.
    pub disputed: bool,
    /// The lane's outcome, when its newest move is a label (#326).
    pub outcome: Option<String>,
    /// The commit a `fixed` label names (#418).
    pub fixed_in: Option<String>,
    /// `<event>/<key>` of the earlier finding the verifier ruled it repeats.
    pub same_as: Option<String>,
    /// Its body was cut to 600 characters; false where the review that
    /// raised it did not say.
    pub body_truncated: bool,
    /// `comment`, `rule`, ... as a lean review gives it.
    pub kind: Option<String>,
    /// Set only when a reviewer of another tool is among those that found it.
    pub found_by: Option<Vec<String>>,
}

impl LaneFinding {
    /// Its fix is a comment or doc edit, not code (#521).
    pub fn wording(&self) -> bool {
        let light = ["nit", "convention"].contains(&self.severity.as_str());
        let of_docs = (light || self.check == "pr_review")
            && self.path.as_deref().is_some_and(crate::tidy::is_doc);
        let own = self.check != "plan_check" && self.same_as.is_none();
        own && (of_docs || self.kind.as_deref() == Some("comment"))
    }
}

/// The SQL condition on a `findings` row raised by a complete harness
/// review of lane `?1`, any commit's (the gate's `findings.open_blocking`).
pub(crate) const COMPLETE_REVIEWS: &str = "check_event_id IN (
    SELECT id FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
      AND json_extract(payload_json, '$.check') = 'review'
      AND json_extract(payload_json, '$.producer.kind') = 'harness'
      AND json_extract(payload_json, '$.complete') = 1)";

/// The SQL condition on a `findings` row raised by lane `?1`'s newest plan
/// check, whatever its outcome (an owner's waiver or a later run with no
/// answer raises none, so it releases older ones), or by the one it
/// carries: the findings the lane answers before its diff check, and the
/// ones the review lenses are shown.
pub(crate) const PLAN_FINDINGS: &str = "check_event_id = (
    SELECT coalesce(json_extract(payload_json, '$.carried_from'), id) FROM events
     WHERE lane_id = ?1 AND kind = 'check.finished'
      AND json_extract(payload_json, '$.check') = 'plan_check' ORDER BY id DESC LIMIT 1)";

/// The id of lane `?1`'s newest daisy PR review that ran, by job (daisy's
/// ids only go up), as a subquery; null with none. Its findings are those
/// the lane gives an outcome before it is ready (#349).
pub(crate) const NEWEST_PR_REVIEW: &str = "(SELECT id FROM events
     WHERE lane_id = ?1 AND kind = 'check.finished'
      AND json_extract(payload_json, '$.check') = 'pr_review'
      AND json_extract(payload_json, '$.outcome') = 'ran'
     ORDER BY json_extract(payload_json, '$.job') DESC, id DESC LIMIT 1)";

/// The SQL condition on a `findings` row raised by any of lane `?1`'s
/// plan checks.
const ANY_PLAN: &str = "check_event_id IN (
    SELECT id FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
      AND json_extract(payload_json, '$.check') = 'plan_check')";

pub(crate) fn invalid<T>(msg: String) -> Checked<T> {
    Ok(Err(Refusal::InvalidInput(msg)))
}

impl Ledger {
    /// One `check.finished` from a session check. The write refuses a
    /// session that has held the lane. Keyed as `session_check` says.
    pub fn check_record(&self, actor: &Actor, input: &CheckInput) -> Checked<Recorded> {
        self.check_record_with(actor, input, &[], false)
    }

    /// [`Ledger::check_record`] with the evidence files a smoke attaches:
    /// the recording session's claim of what it ran and saw. The caller
    /// runs it as a `dry_run` (rolled back) before it stores the files, so a
    /// refused record leaves none in the store, then for real.
    pub fn check_record_with(
        &self,
        actor: &Actor,
        input: &CheckInput,
        files: &[Attached],
        dry_run: bool,
    ) -> Checked<Recorded> {
        if let Err(r) = evidence_ok(&input.check, files.len()) {
            return Ok(Err(r));
        }
        let Some((_, reasons)) = CHECKS.iter().find(|(c, _)| *c == input.check) else {
            return invalid(format!("check {} is not a session check", input.check));
        };
        let head = &input.head;
        if !sha_ok(head) {
            return invalid(format!(
                "--head must be 7 to 40 lowercase hex digits, got {head}"
            ));
        }
        let skipped = input.outcome == "skipped";
        let verdict = input.check == "merge_verdict";
        if verdict && skipped {
            return invalid("merge_verdict is ran only".into());
        }
        match &input.reason {
            None if skipped => return invalid(format!("skipped needs --reason {reasons:?}")),
            Some(_) if !skipped => return invalid("--reason goes with skipped only".into()),
            Some(r) if !reasons.contains(&r.as_str()) => {
                return invalid(format!("{} skips for {reasons:?}, not {r}", input.check));
            }
            _ => {}
        }
        if verdict != input.decision.is_some()
            || !matches!(input.decision.as_deref(), None | Some("yes" | "no"))
        {
            return invalid("--decision yes|no goes with merge_verdict, and only there".into());
        }
        let counted = matches!(input.check.as_str(), "plan_check" | "quality_gate");
        if input.findings.is_some() != (counted && !skipped) {
            return invalid("--findings <n> is required for a plan_check or quality_gate that ran, and only there".into());
        }
        if input.run.is_some() && (input.check != "smoke" || skipped) {
            return invalid("--run goes with a smoke that ran, and only there".into());
        }
        let small = input.reason.as_deref() == Some(SMALL_CHANGE);
        let noted = input.small_change.as_ref();
        if noted.map(|s| s["note"].as_str().is_some_and(one_line)) != small.then_some(true) {
            return invalid(format!(
                "--note goes with a smoke skipped for {SMALL_CHANGE}, and is required there: one \
                 non-blank line of at most {NOTE_CHARS} characters"
            ));
        }
        let mut payload = Payload {
            check: Some(input.check.clone()),
            outcome: Some(input.outcome.clone()),
            head_sha: Some(head.clone()),
            findings: input.findings.map(Findings::Count),
            ..Payload::default()
        };
        for (k, v) in [("reason", &input.reason), ("decision", &input.decision)] {
            if let Some(v) = v {
                payload.rest.insert(k.into(), json!(v));
            }
        }
        if let Some(run) = &input.run {
            payload.rest.insert("run".into(), run.clone());
        }
        if let Some(small) = &input.small_change {
            payload.rest.insert(SMALL_CHANGE.into(), small.clone());
        }
        if !files.is_empty() {
            payload.rest.insert("evidence_files".into(), json!(files));
        }
        self.session_check(actor, input.work, payload, dry_run)
    }

    /// The waiver of lane `work`'s plan check, on the commit `head` the lane
    /// is on: one `plan_check` `skipped` with `reason` `waived` and the
    /// `note`. The owner's any time; the lane's own (#340) only when the
    /// check cannot run now: the head's harness diff changes code, or the
    /// head's newest plan had `attempts` sessions with no answer, and never
    /// after the owner overturned one. The same waiver again replays.
    pub fn plan_waive(
        &self,
        actor: &Actor,
        work: i64,
        head: &str,
        note: &str,
        attempts: i64,
    ) -> Checked<Recorded> {
        if !one_line(note) {
            return invalid(format!(
                "--reason is one non-blank line of at most {NOTE_CHARS} characters"
            ));
        }
        if let Some(why) = self.lane_refusal(actor, work, "plan_check")? {
            return invalid(why);
        }
        let session = actor.session.as_deref().unwrap_or_default();
        if has_held(self.conn(), work, session)? {
            // The plan run's limit is per tree and plan: count the head's newest plan's sessions.
            let failed: i64 = self.conn().query_row(
                "WITH runs AS (SELECT id, payload_json FROM events WHERE lane_id = ?1
                   AND kind = 'check.finished'
                   AND json_extract(payload_json, '$.check') = 'plan_check'
                   AND json_extract(payload_json, '$.head_sha') = ?2)
                 SELECT count(*) FROM runs
                 WHERE json_extract(payload_json, '$.reason') = 'no_answer'
                   AND json_extract(payload_json, '$.plan_ref') IS (SELECT
                     json_extract(payload_json, '$.plan_ref') FROM runs ORDER BY id DESC LIMIT 1)",
                params![work, head],
                |r| r.get(0),
            )?;
            let code = self
                .project(work, Some(head))?
                .get("commit.changes_code")
                .clone();
            match code {
                Fact::Absent if failed < attempts => {
                    return invalid(format!(
                        "no harness diff on {head}: run `check run diff --work {work}` first"
                    ));
                }
                Fact::Bool(false) if failed < attempts => {
                    return invalid(format!(
                        "commit {head} changes no code and the plan check has had {failed} of \
                         {attempts} sessions with no answer: it can run, so run it"
                    ));
                }
                _ => {}
            }
        }
        let mut payload = Payload {
            check: Some("plan_check".into()),
            outcome: Some("skipped".into()),
            head_sha: Some(head.into()),
            ..Payload::default()
        };
        payload.rest.extend([
            ("reason".into(), json!("waived")),
            ("note".into(), json!(note)),
        ]);
        self.session_check(actor, work, payload, false)
    }

    /// The owner's raise of one of lane `work`'s limits, on the commit it is
    /// on: `size_waiver` (`check waive size`) sets `lines`, its `code_lines`;
    /// `rounds_waiver` (`check waive rounds`) sets `rounds`, its
    /// `review_rounds`; `attempts_waiver` (`check waive review`) sets none:
    /// the head's reviews count against `review_attempts` from it;
    /// `recheck_waiver` (`check waive recheck`) is one more recheck. The
    /// write refuses it from a session that has held the lane.
    /// A lane's own `size_waiver` (#340) has no `to`: its reason only.
    pub fn limit_waive(
        &self,
        actor: &Actor,
        work: i64,
        head: &str,
        (check, field): (&str, &str),
        to: Option<i64>,
        note: &str,
    ) -> Checked<Recorded> {
        if !one_line(note) {
            return invalid(format!(
                "the reason is one non-blank line of at most {NOTE_CHARS} characters"
            ));
        }
        if let Some(why) = self.lane_refusal(actor, work, check)? {
            return invalid(why);
        }
        let mut payload = Payload {
            check: Some(check.into()),
            outcome: Some("ran".into()),
            head_sha: Some(head.into()),
            ..Payload::default()
        };
        payload.rest.insert("note".into(), json!(note));
        if let Some(to) = to {
            payload.rest.insert(field.into(), json!(to));
        }
        self.session_check(actor, work, payload, false)
    }

    /// The owner's overturn (#340) of lane `work`'s `check` waiver,
    /// `plan_check` or `size_waiver`: one `skipped` with `reason`
    /// `overturned` and the `note`. The plan gate fails again, and v20's size
    /// gate applies again; the write refuses it from a session that has held
    /// the lane, which may not waive that check again. Refused unless the
    /// lane's newest `check` is a waiver: there is nothing else to overturn.
    pub fn check_overturn(
        &self,
        actor: &Actor,
        work: i64,
        head: &str,
        check: &str,
        note: &str,
    ) -> Checked<Recorded> {
        if !one_line(note) {
            return invalid(format!(
                "--reason is one non-blank line of at most {NOTE_CHARS} characters"
            ));
        }
        let newest = self.lane_waivers(work)?.into_iter().map(|(p, _)| p);
        let waiver = newest
            .filter(|p| p.check.as_deref() == Some(check))
            .any(|p| {
                let reason = p.rest.get("reason").and_then(Value::as_str);
                match check {
                    "size_waiver" => reason.is_none(),
                    _ => reason == Some("waived"),
                }
            });
        if !waiver {
            return invalid(format!(
                "lane {work}'s newest {check} is no waiver to overturn"
            ));
        }
        let mut payload = Payload {
            check: Some(check.into()),
            outcome: Some("skipped".into()),
            head_sha: Some(head.into()),
            ..Payload::default()
        };
        payload.rest.extend([
            ("reason".into(), json!("overturned")),
            ("note".into(), json!(note)),
        ]);
        self.session_check(actor, work, payload, false)
    }

    /// Why the lane's own session may not waive `check` on lane `work`: the
    /// owner overturned one.
    fn lane_refusal(
        &self,
        actor: &Actor,
        work: i64,
        check: &str,
    ) -> Result<Option<String>, LedgerError> {
        let session = actor.session.as_deref().unwrap_or_default();
        let overturned = exists(
            self.conn(),
            "SELECT 1 FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
               AND json_extract(payload_json, '$.check') = ?2
               AND json_extract(payload_json, '$.reason') = 'overturned'",
            params![work, check],
        )?;
        Ok(
            (overturned && has_held(self.conn(), work, session)?).then(|| {
                let what = if check == "size_waiver" {
                    "size"
                } else {
                    "plan check"
                };
                format!("the owner overturned lane {work}'s {what} waiver: it is the owner's now")
            }),
        )
    }

    /// Lane `work`'s newest `plan_check` and newest `size_waiver`, each as
    /// its payload and whether a session that has held the lane wrote it:
    /// what `pr open` lists as resolved without the owner.
    pub fn lane_waivers(&self, work: i64) -> Result<Vec<(Payload, bool)>, LedgerError> {
        let mut stmt = self.conn().prepare(
            "SELECT e.payload_json, EXISTS (SELECT 1 FROM events c WHERE c.lane_id = ?1
                      AND c.kind IN ('lane.claimed', 'lane.taken_over')
                      AND c.actor_session = e.actor_session)
               FROM events e WHERE e.id IN (SELECT max(id) FROM events
                 WHERE lane_id = ?1 AND kind = 'check.finished'
                   AND json_extract(payload_json, '$.check') IN ('plan_check', 'size_waiver')
                 GROUP BY json_extract(payload_json, '$.check')) ORDER BY e.id",
        )?;
        let rows = stmt.query_map([work], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (json, by_lane) = row?;
            out.push((
                serde_json::from_str(&json).map_err(std::io::Error::other)?,
                by_lane,
            ));
        }
        Ok(out)
    }

    /// Every check recorded on lane `work`, waivers included, oldest first.
    /// An unknown lane has none.
    pub fn lane_checks(&self, work: i64) -> Result<Vec<LaneCheck>, LedgerError> {
        let mut stmt = self.conn().prepare(
            "SELECT id, at, payload_json->>'check', payload_json->>'outcome',
                    payload_json->>'head_sha', payload_json->>'$.producer.kind',
                    actor_agent, actor_session, payload_json->>'decision', payload_json->>'result',
                    payload_json->>'$.run.exit', payload_json->>'reason',
                    coalesce(payload_json->>'note', payload_json->>'$.small_change.note'),
                    payload_json->>'lines', payload_json->>'rounds',
                    payload_json->>'carried_from',
                    CASE json_type(payload_json, '$.findings')
                      WHEN 'array' THEN json_array_length(payload_json, '$.findings')
                      ELSE payload_json->>'findings' END,
                    payload_json->>'evidence_ref'
               FROM events WHERE lane_id = ?1 AND kind = 'check.finished' ORDER BY id",
        )?;
        let rows = stmt.query_map([work], |r| {
            Ok(LaneCheck {
                event_id: r.get(0)?,
                at: r.get(1)?,
                check: r.get(2)?,
                outcome: r.get(3)?,
                head_sha: r.get(4)?,
                producer: r.get(5)?,
                agent: r.get(6)?,
                session: r.get(7)?,
                decision: r.get(8)?,
                result: r.get(9)?,
                exit: r.get(10)?,
                reason: r.get(11)?,
                note: r.get(12)?,
                lines: r.get(13)?,
                rounds: r.get(14)?,
                carried_from: r.get(15)?,
                findings: r.get(16)?,
                evidence_ref: r.get(17)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// `payload` as a session's `check.finished` on lane `work`: its
    /// producer, then a key over the payload and the lane's newest different
    /// result for the check, so a retry replays but a result that flips
    /// back (no, yes, no) is appended.
    fn session_check(
        &self,
        actor: &Actor,
        work: i64,
        mut payload: Payload,
        dry_run: bool,
    ) -> Checked<Recorded> {
        payload.rest.insert(
            "producer".into(),
            json!({"kind": "session", "agent": actor.agent, "session": actor.session}),
        );
        // Hashed as the write will store it, so a waiver's note that had a
        // secret redacted still replays.
        let mut stored = payload.clone();
        match redact_payload(&mut stored)? {
            Ok(0) => {}
            Ok(n) => stored.redactions = Some(n),
            Err(r) => return Ok(Err(r)),
        }
        // Read before the write lock: a result that commits in between can
        // only make a retry append a duplicate.
        let latest = newest_other(
            self.conn(),
            "SELECT id, payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
               AND json_extract(payload_json, '$.check') = ?2 ORDER BY id DESC",
            params![work, payload.check],
            &stored,
        )?;
        let canonical =
            canonical_string(&json!({"work": work, "payload": stored, "after": latest}));
        let key = format!("check:{:x}", Sha256::digest(canonical));
        self.finish_check(actor, &key, work, payload, dry_run)
    }

    /// One `check.finished` the harness produced (`check run`), `ran`, with
    /// producer `{kind: harness, bin, version}`, under [`Ledger::run_key`].
    pub fn check_run(&self, actor: &Actor, input: &RunInput) -> Checked<Recorded> {
        let key = self.run_key(input)?;
        self.finish_run(actor, input, true, &key)
    }

    /// [`Ledger::check_run`] under `key`, `skipped` when it did not `ran`
    /// (a session that gave no answer: its fields say why).
    pub(crate) fn finish_run(
        &self,
        actor: &Actor,
        input: &RunInput,
        ran: bool,
        key: &str,
    ) -> Checked<Recorded> {
        let mut payload = Payload {
            check: Some(input.check.clone()),
            outcome: Some(if ran { "ran" } else { "skipped" }.into()),
            head_sha: Some(input.head.clone()),
            evidence_ref: input.evidence_ref.clone(),
            findings: input.findings.clone(),
            rest: input.fields.clone(),
            ..Payload::default()
        };
        payload.rest.insert("tree".into(), json!(input.tree));
        if let Some(profile) = &input.profile {
            payload.rest.insert("profile".into(), json!(profile));
        }
        payload.rest.insert(
            "producer".into(),
            json!({"kind": "harness", "bin": input.bin, "version": input.version}),
        );
        if let Some(started) = input.started {
            let ms = started.elapsed().as_millis() as u64;
            payload.rest.insert("elapsed_ms".into(), json!(ms));
        }
        if let Some(ms) = input.checkout_ms {
            payload.rest.insert("checkout_ms".into(), json!(ms));
        }
        self.finish_check(actor, key, input.work, payload, false)
    }

    /// Called after all the check writes, as a later fact ends a stop.
    pub fn stop_used_up(&self, actor: &Actor, recorded: &Recorded) -> Checked<()> {
        let fields = Value::Object(recorded.payload.rest.clone());
        let why = review::used_up(&fields).filter(|_| !recorded.replayed);
        match (why, recorded.work_id) {
            (Some(why), Some(work)) => self.stop_full(actor, work, why),
            _ => Ok(Ok(())),
        }
    }

    pub fn stop_full(&self, actor: &Actor, work: i64, why: &str) -> Checked<()> {
        let stop = AttentionInput {
            work,
            kind: "stopped".into(),
            by: "orchestrator".into(),
            note: Some(why.into()),
            ..AttentionInput::default()
        };
        Ok(self.attention_record(actor, &stop)?.map(|_| ()))
    }

    /// `run:<lane>:<check>:<head>:<profile or ->:<attempt>`. The attempt is
    /// the id of the lane's newest result for this check that is not a pass
    /// on this commit, profile and `plan_answers` (0 for none): a pass replays, a failure
    /// or a review that is not complete runs again, and a run back on an earlier commit after another
    /// appends, as `check record`'s flip back does. Read before the write
    /// lock; the lane's run lock keeps two runs from reading it at once.
    pub fn run_key(&self, input: &RunInput) -> Result<String, LedgerError> {
        let attempt: i64 = self.conn().query_row(
            "SELECT coalesce(max(id), 0) FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
               AND json_extract(payload_json, '$.check') = ?2
               AND NOT (json_extract(payload_json, '$.head_sha') IS ?3
                 AND json_extract(payload_json, '$.profile') IS ?4
                 AND json_extract(payload_json, '$.result') IS NOT 'fail'
                 AND json_extract(payload_json, '$.complete') IS NOT 0
                 AND json_extract(payload_json, '$.plan_answers') IS ?5)",
            params![
                input.work,
                input.check,
                input.head,
                input.profile,
                plan_answers(input)
            ],
            |r| r.get(0),
        )?;
        let (work, check, head) = (input.work, &input.check, &input.head);
        let profile = input.profile.as_deref().unwrap_or("-");
        Ok(format!("run:{work}:{check}:{head}:{profile}:{attempt}"))
    }

    /// The lane's newest harness `input.check` that ran on `input.tree`, or
    /// on a diff with `input`'s `patch_id` (a review's and a verdict's), by
    /// `input.profile`, with `filter`'s field equal to its value when there
    /// is one (`complete`, or the digest of a plan), replayed: a check that
    /// holds for a tree whatever the commit (`check run review`, `verdict`,
    /// `plan`). With `here`, only one on that commit whose session
    /// (`carried_from`, else itself) is that event.
    pub(crate) fn tree_run(
        &self,
        input: &RunInput,
        filter: &TreeFilter,
        here: Option<(&str, i64)>,
    ) -> Result<Option<Recorded>, LedgerError> {
        let (field, value) = match filter {
            Some((field, value)) => (Some(format!("$.{field}")), Some(value)),
            None => (None, None),
        };
        let row: Option<(i64, String, String)> = self
            .conn()
            .query_row(
                "SELECT id, at, payload_json FROM events
                 WHERE lane_id = ?1 AND kind = 'check.finished'
                   AND json_extract(payload_json, '$.check') = ?2
                   AND json_extract(payload_json, '$.outcome') = 'ran'
                   AND json_extract(payload_json, '$.producer.kind') = 'harness'
                   AND (json_extract(payload_json, '$.tree') = ?3
                     OR json_extract(payload_json, '$.patch_id') = ?10)
                   AND json_extract(payload_json, '$.profile') IS ?4
                   AND (?5 IS NULL OR json_extract(payload_json, ?5) = ?6)
                   AND (?7 IS NULL OR json_extract(payload_json, '$.head_sha') = ?7
                     AND coalesce(json_extract(payload_json, '$.carried_from'), id) = ?8)
                   AND json_extract(payload_json, '$.plan_answers') IS ?9
                 ORDER BY id DESC LIMIT 1",
                params![
                    input.work,
                    input.check,
                    input.tree,
                    input.profile,
                    field,
                    value,
                    here.map(|h| h.0),
                    here.map(|h| h.1),
                    plan_answers(input),
                    input.fields.get("patch_id").and_then(Value::as_str)
                ],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        row.map(|(event_id, at, payload)| {
            Ok(Recorded {
                event_id,
                work_id: Some(input.work),
                kind: EventKind::CheckFinished.as_str(),
                replayed: true,
                at,
                payload: serde_json::from_str(&payload).map_err(std::io::Error::other)?,
            })
        })
        .transpose()
    }

    pub fn reviewed_patch(&self, work: i64) -> Result<Option<(String, String)>, LedgerError> {
        let sql = "SELECT payload_json->>'$.head_sha', payload_json->>'$.patch_id'
              FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
               AND payload_json->>'$.check' = 'review'
               AND payload_json->>'$.producer.kind' = 'harness'
               AND payload_json->>'$.complete' = 1
              ORDER BY id DESC LIMIT 1";
        let row: Option<(String, Option<String>)> = self
            .conn()
            .query_row(sql, [work], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(row.and_then(|(head, id)| Some((head, id?))))
    }

    /// What stands for `input.tree`: the newest [`Ledger::tree_run`], and
    /// the event on `input.head` that already says it (from the same
    /// session) when there is one, which replays: so a lane that flips
    /// between two commits of one tree appends nothing after the first
    /// carry.
    pub(crate) fn tree_stand(
        &self,
        input: &RunInput,
        filter: &TreeFilter,
    ) -> Result<Option<(Recorded, Option<Recorded>)>, LedgerError> {
        let Some(newest) = self.tree_run(input, filter, None)? else {
            return Ok(None);
        };
        let here = Some((input.head.as_str(), session_of(&newest)));
        let here = self.tree_run(input, filter, here)?;
        Ok(Some((newest, here)))
    }

    /// `stored`, a [`Ledger::tree_run`] result on another commit, as this
    /// commit's (`input.head`): its fields with `input.fields` over them
    /// and without its findings, which stay the original's (a reader
    /// follows `carried_from` for them), or its `carried_by`, which the
    /// caller sets for this carry, plus `carried_from`, the event whose
    /// session ran. No session starts.
    pub(crate) fn carry(
        &self,
        actor: &Actor,
        input: &mut RunInput,
        stored: Recorded,
    ) -> Checked<Recorded> {
        let from = session_of(&stored);
        let mut fields = stored.payload.rest;
        for k in [
            "tree",
            "profile",
            "producer",
            "redactions",
            "carried_by",
            "checkout_ms",
            "extra",
            crate::extra::CHECK,
        ] {
            fields.remove(k);
        }
        fields.insert("carried_from".into(), json!(from));
        fields.extend(std::mem::take(&mut input.fields));
        input.fields = fields;
        let key = self.tree_key(input, "carried")?;
        self.finish_run(actor, input, true, &key)
    }

    /// How many of the lane's harness `input.check` on `input.tree` by
    /// `input.profile` (with `filter`, as [`Ledger::tree_run`]) gave no
    /// answer.
    pub(crate) fn no_answers(
        &self,
        input: &RunInput,
        filter: &TreeFilter,
    ) -> Result<i64, LedgerError> {
        let (field, value) = match filter {
            Some((field, value)) => (Some(format!("$.{field}")), Some(value)),
            None => (None, None),
        };
        Ok(self.conn().query_row(
            "SELECT count(*) FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
               AND json_extract(payload_json, '$.check') = ?2
               AND json_extract(payload_json, '$.outcome') = 'skipped'
               AND json_extract(payload_json, '$.reason') = 'no_answer'
               AND json_extract(payload_json, '$.producer.kind') = 'harness'
               AND json_extract(payload_json, '$.tree') = ?3
               AND json_extract(payload_json, '$.profile') IS ?4
               AND (?5 IS NULL OR json_extract(payload_json, ?5) = ?6)",
            params![
                input.work,
                input.check,
                input.tree,
                input.profile,
                field,
                value
            ],
            |r| r.get(0),
        )?)
    }

    /// `run:<lane>:<check>:<tree>:<profile>:<digest>:<attempt>` for a
    /// [`Ledger::tree_run`] check, the attempt the id of the lane's newest
    /// result for the check (0 for none): a retry after a crash keys the
    /// same, and a run after a session that gave no answer runs again.
    pub(crate) fn tree_key(&self, input: &RunInput, digest: &str) -> Result<String, LedgerError> {
        let attempt: i64 = self.conn().query_row(
            "SELECT coalesce(max(id), 0) FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
               AND json_extract(payload_json, '$.check') = ?2",
            params![input.work, input.check],
            |r| r.get(0),
        )?;
        let (work, check, tree) = (input.work, &input.check, &input.tree);
        let profile = input.profile.as_deref().unwrap_or("-");
        Ok(format!(
            "run:{work}:{check}:{tree}:{profile}:{digest}:{attempt}"
        ))
    }

    /// The result stored under a [`Ledger::run_key`], replayed, so a check
    /// that costs minutes is looked up before it runs.
    pub fn run_replay(&self, key: &str) -> Result<Option<Recorded>, LedgerError> {
        let row: Option<(i64, i64, String, String)> = self
            .conn()
            .query_row(
                "SELECT id, lane_id, at, payload_json FROM events
                 WHERE idempotency_key = ?1 AND kind = 'check.finished'",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        row.map(|(event_id, work, at, payload)| {
            Ok(Recorded {
                event_id,
                work_id: Some(work),
                kind: EventKind::CheckFinished.as_str(),
                replayed: true,
                at,
                payload: serde_json::from_str(&payload).map_err(std::io::Error::other)?,
            })
        })
        .transpose()
    }

    /// Appends `payload` as a `check.finished` on lane `work`, or replays
    /// the event stored under `key`.
    fn finish_check(
        &self,
        actor: &Actor,
        key: &str,
        work: i64,
        payload: Payload,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let (applied, _) = self.apply_planned(
            actor,
            Some(key),
            None,
            dry_run,
            |conn, _| {
                if !lane_exists(conn, work)? {
                    return Ok(Err(Refusal::NotFound {
                        entity: ENTITY,
                        id: work,
                    }));
                }
                Ok(Ok(check_event(EventKind::CheckFinished, work, payload)))
            },
            |_, _, _| Ok(()),
        )?;
        Ok(recorded(applied, Some(work)))
    }

    /// One `pr.merged`: PR `input.pr`, which the lane has held, merged as
    /// `merge_sha` from head `head` at `merged_at` (the forge's time). Keyed
    /// `merged:<lane>:<pr>`, so a retry replays. Refused for one already
    /// merged on another lane and, checked last, for a PR the lane never held
    /// (`never_held`).
    pub fn work_merged(&self, actor: &Actor, input: &MergedInput) -> Checked<Recorded> {
        let pr = input.pr.trim();
        if !crate::work::pr_ref_ok(pr) {
            return invalid(format!("--pr must be owner/repo#N, got {pr}"));
        }
        for (flag, sha) in [("--merge-sha", &input.merge_sha), ("--head", &input.head)] {
            if !sha_ok(sha) {
                return invalid(format!(
                    "{flag} must be 7 to 40 lowercase hex digits, got {sha}"
                ));
            }
        }
        if let Some(p) = &input.patch_id
            && !sha_ok(p)
        {
            return invalid(format!(
                "--patch-id must be 7 to 40 lowercase hex digits, got {p}"
            ));
        }
        let work = input.work;
        let mut payload = Payload {
            head_sha: Some(input.head.clone()),
            ..Payload::default()
        };
        for (k, v) in [
            ("pr", Some(pr)),
            ("merge_sha", Some(input.merge_sha.as_str())),
            ("merged_at", Some(input.merged_at.as_str())),
            ("patch_id", input.patch_id.as_deref()),
        ] {
            payload.rest.insert(k.into(), json!(v));
        }
        let key = format!("merged:{work}:{}", pr.to_lowercase());
        let (applied, _) = self.apply_planned(
            actor,
            Some(&key),
            None,
            false,
            |conn, _| {
                if !lane_exists(conn, work)? {
                    return Ok(Err(Refusal::NotFound {
                        entity: ENTITY,
                        id: work,
                    }));
                }
                if !canonical_at(conn, &input.merged_at)? {
                    return invalid(format!(
                        "--merged-at must be RFC 3339 UTC with milliseconds, got {}",
                        input.merged_at
                    ));
                }
                let elsewhere = exists(
                    conn,
                    "SELECT 1 FROM events WHERE kind = 'pr.merged' AND lane_id != ?1
                       AND lower(json_extract(payload_json, '$.pr')) = ?2",
                    params![work, pr.to_lowercase()],
                )?;
                if elsewhere {
                    return invalid(format!("PR {pr} is already merged on another work item"));
                }
                // Stored as the lane held it, so a reader matching merges to
                // the lane's PRs by plain equality finds it.
                let held: Option<String> = conn
                    .query_row(
                        "SELECT iif(kind = 'pr.opened', json_extract(payload_json, '$.pr'),
                                json_extract(payload_json, '$.changed.pr_ref.to'))
                         FROM events WHERE lane_id = ?1 AND (
                           kind = 'pr.opened' AND lower(json_extract(payload_json, '$.pr')) = ?2
                           OR lower(json_extract(payload_json, '$.changed.pr_ref.to')) = ?2)
                         LIMIT 1",
                        params![work, pr.to_lowercase()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(held) = held else {
                    return invalid(never_held(work, pr));
                };
                let mut payload = payload;
                payload.rest.insert("pr".into(), json!(held));
                Ok(Ok(check_event(EventKind::PrMerged, work, payload)))
            },
            |_, _, _| Ok(()),
        )?;
        Ok(recorded(applied, Some(work)))
    }

    /// One `escape.recorded` on the lane that merged `input.pr`: `fix` (a
    /// PR or a commit) fixed what it broke. Keyed `escape:<pr>:<fix>`, or
    /// `revert:<pr>:<fix>` for a revert, so a repeat replays. Refused for a PR no lane merged.
    pub fn escape_record(&self, actor: &Actor, input: &EscapeInput) -> Checked<Recorded> {
        let (pr, fix) = (input.pr.trim(), input.fix.trim().to_lowercase());
        if !crate::work::pr_ref_ok(pr) {
            return invalid(format!("--pr must be owner/repo#N, got {pr}"));
        }
        if !crate::work::pr_ref_ok(&fix) && !sha_ok(&fix) {
            return invalid(format!("--fix must be owner/repo#N or a commit, got {fix}"));
        }
        if !one_line(&input.note) {
            return invalid(format!(
                "--note is one non-blank line of at most {NOTE_CHARS} characters"
            ));
        }
        let kind = if input.revert { "revert" } else { "escape" };
        let key = format!("{kind}:{}:{fix}", pr.to_lowercase());
        let mut found = None;
        let (applied, _) = self.apply_planned(
            actor,
            Some(&key),
            None,
            false,
            |conn, _| {
                // `work_merged` refuses a PR merged on two lanes, so one at most.
                let merged: Option<(i64, String)> = conn
                    .query_row(
                        "SELECT lane_id, json_extract(payload_json, '$.pr') FROM events
                         WHERE kind = 'pr.merged'
                           AND lower(json_extract(payload_json, '$.pr')) = ?1 LIMIT 1",
                        [pr.to_lowercase()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((lane, held)) = merged else {
                    return invalid(format!("{pr} is no lane's merged PR"));
                };
                found = Some(lane);
                let mut payload = Payload::default();
                let fields = [
                    ("pr", json!(held)),
                    ("fix", json!(fix)),
                    ("note", json!(input.note)),
                    ("reached_prod", json!(input.reached_prod)),
                    ("revert", json!(input.revert)),
                ];
                for (k, v) in fields {
                    payload.rest.insert(k.into(), v);
                }
                Ok(Ok(check_event(EventKind::EscapeRecorded, lane, payload)))
            },
            |_, _, _| Ok(()),
        )?;
        Ok(recorded(applied, found))
    }

    /// The owner's rating of merged lane `work`, one of [`RATINGS`], as an
    /// `attention.recorded` of type `rated`; the newest stands. The write
    /// refuses a session or agent that has held the lane.
    pub fn lane_rate(
        &self,
        actor: &Actor,
        work: i64,
        rating: &str,
        note: Option<&str>,
    ) -> Checked<Recorded> {
        if note.is_some_and(|n| !one_line(n)) {
            return invalid(format!(
                "--note is one non-blank line of at most {NOTE_CHARS} characters"
            ));
        }
        let mut payload = Payload::default();
        let fields = [("type", "rated"), ("by", "owner"), ("rating", rating)];
        for (k, v) in fields.into_iter().chain(note.map(|n| ("note", n))) {
            payload.rest.insert(k.into(), json!(v));
        }
        let (applied, _) = self.apply_planned(
            actor,
            None,
            None,
            false,
            |_, _| Ok(Ok(check_event(EventKind::AttentionRecorded, work, payload))),
            |_, _, _| Ok(()),
        )?;
        Ok(recorded(applied, Some(work)))
    }

    /// The event lane `work` last moved on and the `nudged` attentions recorded
    /// after it, less a quiet lane's: the hook's auto-resume streak (#415).
    pub fn nudge_streak(&self, work: i64) -> Result<(Option<i64>, i64), LedgerError> {
        let after = crate::engine::newest_move(self.conn(), work)?;
        let quiet = format!("attention:{work}:nudged:{}*", crate::work::QUIET_KEY);
        let nudges = self.conn().query_row(
            "SELECT count(*) FROM events WHERE lane_id = ?1 AND id > ?2
               AND kind = 'attention.recorded'
               AND json_extract(payload_json, '$.type') = 'nudged'
               AND coalesce(idempotency_key, '') NOT GLOB ?3",
            params![work, after.unwrap_or(0), quiet],
            |r| r.get(0),
        )?;
        Ok((after, nudges))
    }

    fn newest_but_stops(&self, work: i64) -> Result<Option<i64>, LedgerError> {
        Ok(self.conn().query_row(
            "SELECT max(id) FROM events WHERE lane_id = ?1
               AND json_extract(payload_json, '$.type') IS NOT 'stopped'",
            [work],
            |r| r.get(0),
        )?)
    }

    /// One `attention.recorded`: an intervention on lane `input.work` by the
    /// orchestrator or the owner. Without `--idempotency-key` the key covers
    /// the payload and the lane's newest fact event, so a retry replays; a
    /// repeat with nothing new on the lane needs its own key to append. For a
    /// `stopped` any other event is new: the prompt that resumed the lane too.
    pub fn attention_record(&self, actor: &Actor, input: &AttentionInput) -> Checked<Recorded> {
        let kind = input.kind.as_str();
        if !ATTENTION_TYPES.contains(&kind) || !ATTENTION_BY.contains(&input.by.as_str()) {
            return invalid(format!(
                "--type is one of {ATTENTION_TYPES:?} and --by one of {ATTENTION_BY:?}"
            ));
        }
        match &input.reason {
            None if kind == "asked" => {
                return invalid(format!("asked needs --reason, one of {QUESTION_REASONS:?}"));
            }
            Some(r) if kind != "asked" || !QUESTION_REASONS.contains(&r.as_str()) => {
                return invalid(format!(
                    "--reason goes with asked only, one of {QUESTION_REASONS:?}"
                ));
            }
            _ => {}
        }
        if (kind == "sent_back") != input.round.is_some() || input.round == Some(0) {
            return invalid("--round <k>, 1 or more, goes with sent_back, and only there".into());
        }
        let answered = kind == "answered";
        if answered != input.answers.is_some() || answered && input.note.is_none() {
            return invalid("answered needs --answers <asked event id> and --note <the answer>; --answers goes with answered only".into());
        }
        if let Some(note) = &input.note
            && !one_line(note)
        {
            return invalid(format!(
                "--note is one non-blank line of at most {NOTE_CHARS} characters"
            ));
        }
        let ask = input.ask.as_ref();
        if let Some(a) = ask
            && ![&a.recommendation, &a.blocks]
                .into_iter()
                .chain(&a.options)
                .chain(&a.link)
                .all(|l| one_line(l))
        {
            return invalid(format!(
                "--recommend, --option, --blocks and --link are each one non-blank line of at \
                 most {NOTE_CHARS} characters"
            ));
        }
        let owners = input.by == "owner" || input.reason.as_deref() == Some("question.one_way");
        if kind == "asked"
            && owners
            && let Some(why) = unanswerable(input.note.as_deref(), ask.is_some())
        {
            return invalid(why);
        }
        let work = input.work;
        let mut payload = Payload {
            body: input.body.clone(),
            ..Payload::default()
        };
        let fields = [
            ("type", Some(json!(kind))),
            ("by", Some(json!(input.by))),
            ("reason", input.reason.as_ref().map(|r| json!(r))),
            ("round", input.round.map(|r| json!(r))),
            ("answers", input.answers.map(|a| json!(a))),
            ("note", input.note.as_ref().map(|n| json!(n))),
            ("recommendation", ask.map(|a| json!(a.recommendation))),
            ("options", ask.map(|a| json!(a.options))),
            ("blocks", ask.map(|a| json!(a.blocks))),
            ("link", ask.and_then(|a| a.link.as_ref()).map(|l| json!(l))),
            ("act", input.act.as_ref().map(|a| json!(a))),
        ];
        for (k, v) in fields {
            if let Some(v) = v {
                payload.rest.insert(k.into(), v);
            }
        }
        // Read before the write lock: a fact that commits in between can
        // only make a retry append a duplicate.
        // As `work create`: a blank key is no key, and a key has a cap.
        let caller_key = crate::work::trimmed(&input.idempotency_key);
        if caller_key.as_ref().is_some_and(|k| k.len() > 200) {
            return invalid("idempotency_key is longer than 200 characters".into());
        }
        let key = match &caller_key {
            // Scoped to the lane and type, so the same key on another lane, or
            // a question and its answer keyed alike, each append.
            Some(k) => format!("attention:{work}:{kind}:{k}"),
            None => {
                let after = match kind {
                    "stopped" => self.newest_but_stops(work)?,
                    _ => crate::engine::newest_fact_event(self.conn(), work)?,
                };
                let after = match input.reason.as_deref() {
                    _ if input.act.is_some() => after.max(self.newest_answer(work, true)?),
                    Some("question.one_way") => after.max(self.newest_answer(work, false)?),
                    _ => after,
                };
                let canonical =
                    canonical_string(&json!({"work": work, "payload": payload, "after": after}));
                format!("attention:{:x}", Sha256::digest(canonical))
            }
        };
        let (applied, _) = self.apply_planned(
            actor,
            Some(&key),
            None,
            false,
            |conn, _| {
                if !lane_exists(conn, work)? {
                    return Ok(Err(Refusal::NotFound {
                        entity: ENTITY,
                        id: work,
                    }));
                }
                if let Some(asked) = input.answers
                    && !exists(
                        conn,
                        &format!(
                            "SELECT 1 FROM events q WHERE q.id = ?1 AND q.lane_id = ?2
                               AND {ASKED} AND NOT {CLOSED}"
                        ),
                        params![asked, work],
                    )?
                {
                    return invalid(format!(
                        "--answers {asked} is not a question asked on work item {work}, or it closed"
                    ));
                }
                if let Some(asked) = input.answers
                    && exists(
                        conn,
                        "SELECT 1 FROM events WHERE id = ?1
                           AND json_extract(payload_json, '$.recommendation') IS NOT NULL",
                        [asked],
                    )?
                {
                    if !has_held(conn, work, actor.session.as_deref().unwrap_or_default())? {
                        return invalid(format!(
                            "question {asked} was asked with `chaperone ask`: answer it with \
                             `chaperone answer {asked} \"<text>\"`, which reaches the lane"
                        ));
                    }
                    if input.by != "owner" {
                        return invalid(
                            "a lane records only an answer its owner typed in its chat: --by owner"
                                .into(),
                        );
                    }
                    if let Err(refused) = redact_payload(&mut payload)? {
                        return Ok(Err(refused));
                    }
                    let words = payload.rest["note"].as_str().unwrap_or_default();
                    match chat_answer(conn, work, asked, words)? {
                        Ok(prompt) => payload.rest.insert("prompt".into(), json!(prompt)),
                        Err(refused) => return Ok(Err(refused)),
                    };
                }
                Ok(Ok(check_event(EventKind::AttentionRecorded, work, payload)))
            },
            |_, _, _| Ok(()),
        )?;
        Ok(recorded(applied, Some(work)))
    }

    /// Records daisy job `job` on lane `work` from `view`, the `data` of
    /// `daisy-cli reviews get <job>`: `check.requested` while the job is
    /// not done, else one `check.finished` (`ran` for reviewed or posted,
    /// `skipped` for failed or cancelled). Returns `reviews get`'s answer.
    pub fn review_record(
        &self,
        actor: &Actor,
        work: i64,
        job: i64,
        view: &Value,
    ) -> Checked<Value> {
        let s = |k: &str| view.get(k).and_then(Value::as_str);
        if view.get("job_id").and_then(Value::as_i64) != Some(job) {
            return invalid(format!(
                "daisy answered for job {}, not {job}",
                view["job_id"]
            ));
        }
        let (Some(done), Some(status)) = (view.get("done").and_then(Value::as_bool), s("status"))
        else {
            return invalid(format!("daisy's view of job {job} has no done or status"));
        };
        let check = if s("source") == Some("local") {
            "local_review"
        } else {
            "pr_review"
        };
        let outcome = match (done, status) {
            (false, _) => None,
            (true, "reviewed" | "posted") => Some("ran"),
            (true, "failed" | "cancelled") => Some("skipped"),
            (true, other) => return invalid(format!("job {job} is done with status {other}")),
        };
        let mut p = Payload {
            check: Some(check.into()),
            head_sha: s("head_sha").map(String::from),
            outcome: outcome.map(String::from),
            ..Payload::default()
        };
        p.rest.insert("job".into(), json!(job));
        // Scalars only: daisy's free text (summary, impact, error) is not
        // stored.
        let review: Map<String, Value> = ["status", "phase", "source", "pr_ref", "branch", "repo"]
            .iter()
            .map(|k| (k.to_string(), view.get(*k).cloned().unwrap_or(Value::Null)))
            .collect();
        p.rest.insert("review".into(), review.into());
        if outcome.is_some() {
            p.rest.insert(
                "producer".into(),
                json!({"kind": "daisy_worker", "job": job}),
            );
        }
        match outcome {
            Some("ran") => {
                p.rest.insert("score".into(), view["score"].clone());
                p.rest.insert("verdict".into(), view["verdict"].clone());
                if check == "pr_review" {
                    p.rest.insert("pr".into(), view["pr_ref"].clone());
                }
                let mut list = Vec::new();
                for (i, f) in view["findings"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let text = |k: &str| f.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
                    let (Some(id), Some(severity), Some(title)) =
                        (text("id"), text("severity"), text("title"))
                    else {
                        return invalid(format!(
                            "job {job} finding {i} has no id, severity or title"
                        ));
                    };
                    let mut rest = Map::new();
                    for k in ["line", "lenses", "verified"] {
                        rest.insert(k.into(), f.get(k).cloned().unwrap_or(Value::Null));
                    }
                    let body = text("body").unwrap_or("");
                    let cut = f.get("body_truncated").and_then(Value::as_bool) == Some(true)
                        || crate::review::cuts(body, BODY_CHARS);
                    rest.insert("body_truncated".into(), json!(cut));
                    list.push(Finding {
                        finding_key: id.into(),
                        severity: severity.into(),
                        title: title.into(),
                        body: crate::review::cut(body, BODY_CHARS),
                        path: text("path").map(String::from),
                        rest,
                    });
                }
                p.findings = Some(Findings::List(list));
            }
            Some(_) => {
                p.rest.insert("reason".into(), json!(status));
            }
            None => {}
        }
        let (kind, stage) = match outcome {
            Some(_) => (EventKind::CheckFinished, "finished"),
            None => (EventKind::CheckRequested, "requested"),
        };
        let key = format!("review:{work}:{job}:{stage}");
        let (applied, answer) = self.apply_planned(
            actor,
            Some(&key),
            None,
            false,
            |conn, _| {
                let lane: Option<[Option<String>; 3]> = conn
                    .query_row(
                        "SELECT repo_slug, branch, pr_ref FROM lanes WHERE id = ?1",
                        [work],
                        |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?]),
                    )
                    .optional()?;
                let Some([repo, branch, pr_ref]) = lane else {
                    return Ok(Err(Refusal::NotFound {
                        entity: ENTITY,
                        id: work,
                    }));
                };
                // A local job carries the branch, a PR job the pr_ref (its
                // branch is null). Owner/repo ignores case on GitHub; branches
                // do not.
                let second = if check == "local_review" {
                    ("branch", branch)
                } else {
                    ("pr_ref", pr_ref)
                };
                for (field, ours) in [("repo", repo), second] {
                    let Some(ours) = ours else { continue };
                    let theirs = s(field).unwrap_or("");
                    let same = if field == "branch" {
                        theirs == ours
                    } else {
                        theirs.eq_ignore_ascii_case(&ours)
                    };
                    if !same {
                        return invalid(format!(
                            "job {job} has {field} {}, work item {work} has {ours}",
                            view[field]
                        ));
                    }
                }
                let other: Option<i64> = conn
                    .query_row(
                        &format!("SELECT lane_id FROM events WHERE {JOB_EVENTS} AND lane_id != ?2"),
                        params![job, work],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(other) = other {
                    return invalid(format!("job {job} is recorded on work item {other}"));
                }
                if outcome == Some("ran") && check == "local_review" {
                    // The engine's count (`review_round` checks too), so the
                    // stamp is the round the gates see.
                    let rounds = match project(conn, work, None)?.get("review.local_rounds") {
                        Fact::Int(n) => *n,
                        _ => 0,
                    };
                    p.rest.insert("round".into(), json!(rounds + 1));
                }
                Ok(Ok(check_event(kind, work, p)))
            },
            |conn, _, _| review_view(conn, job),
        )?;
        Ok(match applied {
            Applied::Refused(r) => Err(r),
            _ => answer.flatten().ok_or(Refusal::NotFound {
                entity: JOB,
                id: job,
            }),
        })
    }

    /// Why lane `work` has no daisy PR review of `head` (#349): one jobless
    /// `check.finished` `pr_review` `skipped` with `reason`. A second on
    /// the same head replays the first.
    pub fn review_none(
        &self,
        actor: &Actor,
        work: i64,
        head: &str,
        reason: &str,
    ) -> Checked<Recorded> {
        if !one_line(reason) {
            return invalid(format!(
                "--none is one non-blank line of at most {NOTE_CHARS} characters"
            ));
        }
        let mut p = Payload {
            check: Some("pr_review".into()),
            head_sha: Some(head.into()),
            outcome: Some("skipped".into()),
            ..Payload::default()
        };
        p.rest.insert("reason".into(), json!(reason));
        let key = format!("review:{work}:none:{head}");
        let (applied, _) = self.apply_planned(
            actor,
            Some(&key),
            None,
            false,
            |_, _| Ok(Ok(check_event(EventKind::CheckFinished, work, p))),
            |_, _, _| Ok(()),
        )?;
        Ok(recorded(applied, Some(work)))
    }

    /// Lane `work`'s newest daisy PR review that ran, as `{job, head_sha,
    /// score}`, and the reason of a `skipped` one recorded after it.
    pub fn pr_review(&self, work: i64) -> Result<(Option<Value>, Option<String>), LedgerError> {
        let ran: Option<Value> = self
            .conn()
            .query_row(
                &format!(
                    "SELECT json_object('job', payload_json->'$.job',
                       'head_sha', payload_json->>'$.head_sha', 'score', payload_json->'$.score')
                     FROM events WHERE id = {NEWEST_PR_REVIEW}"
                ),
                [work],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| serde_json::from_str(&s).ok());
        let skipped = self
            .conn()
            .query_row(
                &format!(
                    "SELECT payload_json->>'$.reason' FROM events
                      WHERE lane_id = ?1 AND kind = 'check.finished'
                        AND payload_json->>'$.check' = 'pr_review'
                        AND payload_json->>'$.outcome' = 'skipped'
                        AND id > coalesce({NEWEST_PR_REVIEW}, 0)
                      ORDER BY id DESC LIMIT 1"
                ),
                [work],
                |r| r.get(0),
            )
            .optional()?;
        Ok((ran, skipped))
    }

    /// Daisy's `ReviewView` for a recorded job. Free text is null.
    pub fn review_get(&self, job: i64) -> Checked<Value> {
        Ok(review_view(self.conn(), job)?.ok_or(Refusal::NotFound {
            entity: JOB,
            id: job,
        }))
    }

    /// Daisy's `Job` for a recorded review job. What daisy alone knows
    /// (cost, tokens, its job dir) is null.
    pub fn job_get(&self, job: i64) -> Checked<Value> {
        let Some(view) = review_view(self.conn(), job)? else {
            return Ok(Err(Refusal::NotFound {
                entity: JOB,
                id: job,
            }));
        };
        let (work, started, finished): (i64, String, Option<String>) = self.conn().query_row(
            &format!(
                "SELECT lane_id, min(at), max(iif(kind = 'check.finished', at, NULL))
                 FROM events WHERE {JOB_EVENTS}"
            ),
            [job],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let issue_key = match (&view["pr_ref"], &view["branch"]) {
            (Value::String(pr), _) => json!(pr),
            (_, Value::String(branch)) => json!(format!("local:{branch}")),
            _ => Value::Null,
        };
        let mut out = Map::new();
        let only_daisy = "base_sha blocking_questions_json cache_read_tokens cache_write_tokens \
            cost_usd gates_pass job_dir linear_failures_json mode model_phases not_before \
            not_ready_because open_blockers phase_started_at plan_kind progress_json queue_pos \
            ready repo_id request_json round scope_pass stranded tokens_in tokens_out turns";
        for k in only_daisy.split_whitespace() {
            out.insert(k.into(), Value::Null);
        }
        for (k, from) in [
            ("branch", "branch"),
            ("error", "error"),
            ("head_sha", "head_sha"),
            ("phase", "phase"),
            ("pr_ref", "pr_ref"),
            ("repo_slug", "repo"),
            ("review_score", "score"),
            ("review_verdict", "verdict"),
            ("source", "source"),
            ("status", "status"),
            ("worktree_path", "worktree_path"),
        ] {
            out.insert(k.into(), view[from].clone());
        }
        out.extend([
            ("id".into(), json!(job)),
            ("issue_key".into(), issue_key),
            ("kind".into(), json!("review")),
            ("started_at".into(), json!(started)),
            ("finished_at".into(), json!(finished)),
            ("work_id".into(), json!(work)),
        ]);
        Ok(Ok(out.into()))
    }

    /// One `finding.updated` on the finding's own lane. The write checks
    /// the move and who may make it (events.md, finding statuses). No key:
    /// a retry is the same move again, which the write refuses.
    pub fn finding_update(
        &self,
        actor: &Actor,
        input: &FindingMove,
        dry_run: bool,
    ) -> Checked<Recorded> {
        self.finding_move(actor, input, None, dry_run)
    }

    /// The lane's outcome on a finding it leaves unsettled (#326): a
    /// `finding.updated` that keeps its status and carries it as `label`.
    pub fn finding_label(
        &self,
        actor: &Actor,
        input: &FindingMove,
        outcome: &str,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let status: Option<String> = self
            .conn()
            .query_row(
                "SELECT status FROM findings WHERE check_event_id = ?1 AND finding_key = ?2",
                params![input.check_event_id, input.finding_key],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(lane) = self.finding_lane(input.check_event_id, &input.finding_key)?
            && tidies(self.conn(), lane)?
        {
            let ours = |f: &&LaneFinding| {
                f.check_event_id == input.check_event_id && f.finding_key == input.finding_key
            };
            let found = self.lane_findings(lane)?;
            let wording = found.iter().find(ours).is_some_and(LaneFinding::wording);
            let put_off = input.reason.as_deref().is_some_and(crate::tidy::defers);
            if wording && outcome != "fixed" && (put_off || outcome == "did_not_matter") {
                return invalid(
                    "a comment or doc finding is fixed, or kept (`wrong` or `intentional`) with a \
                     reason that says why it is wrong, not that it waits"
                        .into(),
                );
            }
        }
        let input = FindingMove {
            status: status.unwrap_or_default(),
            ..input.clone()
        };
        self.finding_move(actor, &input, Some(("label", &json!(outcome))), dry_run)
    }

    /// The lane that finding `key` of check `event` was raised on.
    pub fn finding_lane(&self, event: i64, key: &str) -> Result<Option<i64>, LedgerError> {
        let sql = "SELECT lane_id FROM findings WHERE check_event_id = ?1 AND finding_key = ?2";
        let lane = self
            .conn()
            .query_row(sql, params![event, key], |r| r.get(0));
        Ok(lane.optional()?)
    }

    /// [`Ledger::finding_update`], or with `extra` the lane's `label`
    /// ([`Ledger::finding_label`]) or the harness's ruling as `producer`
    /// (`check run review`'s verifier), which only that code path sets.
    pub(crate) fn finding_move(
        &self,
        actor: &Actor,
        input: &FindingMove,
        extra: Option<(&str, &Value)>,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let mut payload = Payload {
            check_event_id: Some(input.check_event_id),
            finding_key: Some(input.finding_key.clone()),
            status: Some(input.status.clone()),
            head_sha: input.head_sha.clone(),
            ..Payload::default()
        };
        if let Some(reason) = &input.reason {
            payload.rest.insert("reason".into(), json!(reason));
        }
        if input.waiver_kind.is_some() || input.waiver_ref.is_some() {
            let waiver = json!({"kind": input.waiver_kind, "ref": input.waiver_ref});
            payload.rest.insert("waiver".into(), waiver);
        }
        if let Some((field, value)) = extra {
            payload.rest.insert(field.into(), value.clone());
        }
        let mut lane = None;
        let (applied, _) = self.apply_planned(
            actor,
            None,
            None,
            dry_run,
            |conn, _| {
                lane = conn
                    .query_row(
                        "SELECT lane_id FROM findings WHERE check_event_id = ?1 AND finding_key = ?2",
                        params![input.check_event_id, input.finding_key],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(lane
                    .map(|id| check_event(EventKind::FindingUpdated, id, payload))
                    .ok_or_else(|| Refusal::NotFoundRef {
                        entity: "finding",
                        reference: format!("{}/{}", input.check_event_id, input.finding_key),
                    }))
            },
            |_, _, _| Ok(()),
        )?;
        Ok(recorded(applied, lane))
    }

    /// Lane `id`'s findings that still block, oldest first, from every
    /// round: unsettled (open, verified or disputed) and of a severity not
    /// in [`NON_BLOCKING_SEVERITIES`], compared exactly. A plan check's
    /// never block: the lane answers them and the review reads the answers.
    pub fn blocking_findings(&self, id: i64) -> Result<Vec<BlockingFinding>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT check_event_id, finding_key, severity, status, title FROM findings
              WHERE lane_id = ?1 AND {} AND NOT {ANY_PLAN} ORDER BY id",
            blocking()
        ))?;
        let rows = stmt.query_map([id], |r| {
            Ok(BlockingFinding {
                check_event_id: r.get(0)?,
                finding_key: r.get(1)?,
                severity: r.get(2)?,
                status: r.get(3)?,
                title: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Lane `id`'s findings of every complete harness review, of its
    /// newest plan check and of its newest daisy PR review, oldest first, each with the reason of
    /// its newest move and whether it still blocks by the gate's rule (a
    /// plan check's never does).
    pub fn lane_findings(&self, id: i64) -> Result<Vec<LaneFinding>, LedgerError> {
        findings_where(
            self.conn(),
            id,
            &format!(
                "{COMPLETE_REVIEWS} OR {PLAN_FINDINGS} OR check_event_id = {NEWEST_PR_REVIEW}"
            ),
        )
    }

    /// Lane `id`'s findings of its newest plan check, oldest first: those
    /// still `open` have no answer from the lane.
    pub fn plan_findings(&self, id: i64) -> Result<Vec<LaneFinding>, LedgerError> {
        findings_where(self.conn(), id, PLAN_FINDINGS)
    }
}

/// Lane `id`'s findings `raised` names (an SQL condition on `?1`), oldest
/// first.
pub(crate) fn findings_where(
    conn: &Connection,
    id: i64,
    raised: &str,
) -> Result<Vec<LaneFinding>, LedgerError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT check_event_id, finding_key, severity, title, body, path,
                    (SELECT json_extract(j.value, '$.line')
                       FROM events e, json_each(e.payload_json, '$.findings') j
                      WHERE e.id = f.check_event_id
                        AND json_extract(j.value, '$.finding_key') = f.finding_key),
                    head_sha, status, {COMPLETE_REVIEWS} AND {},
                    (SELECT json_extract(payload_json, '$.check') FROM events
                      WHERE id = f.check_event_id),
                    (SELECT json_extract(payload_json, '$.reason') FROM events
                      WHERE id = f.event_id AND kind = 'finding.updated'),
                    (SELECT json_extract(payload_json, '$.waiver.kind') FROM events
                      WHERE id = f.event_id AND kind = 'finding.updated'),
                    (SELECT json_extract(payload_json, '$.waiver.ref') FROM events
                      WHERE id = f.event_id AND kind = 'finding.updated'),
                    EXISTS (SELECT 1 FROM events WHERE lane_id = ?1 AND kind = 'finding.updated'
                      AND json_extract(payload_json, '$.check_event_id') = f.check_event_id
                      AND json_extract(payload_json, '$.finding_key') = f.finding_key
                      AND json_extract(payload_json, '$.status') = 'disputed'),
                    (SELECT json_extract(payload_json, '$.label') FROM events
                      WHERE id = f.event_id AND kind = 'finding.updated'),
                    (SELECT json_extract(payload_json, '$.head_sha') FROM events
                      WHERE id = f.event_id AND kind = 'finding.updated'
                        AND json_extract(payload_json, '$.label') = 'fixed'),
                    (SELECT json_extract(j.value, '$.same_as')
                       FROM events e, json_each(e.payload_json, '$.findings') j
                      WHERE e.id = f.check_event_id
                        AND json_extract(j.value, '$.finding_key') = f.finding_key),
                    coalesce((SELECT json_extract(j.value, '$.body_truncated')
                       FROM events e, json_each(e.payload_json, '$.findings') j
                      WHERE e.id = f.check_event_id
                        AND json_extract(j.value, '$.finding_key') = f.finding_key), 0) = 1,
                    (SELECT json_extract(j.value, '$.kind')
                       FROM events e, json_each(e.payload_json, '$.findings') j
                      WHERE e.id = f.check_event_id
                        AND json_extract(j.value, '$.finding_key') = f.finding_key),
                    (SELECT json_extract(j.value, '$.found_by')
                       FROM events e, json_each(e.payload_json, '$.findings') j
                      WHERE e.id = f.check_event_id
                        AND json_extract(j.value, '$.finding_key') = f.finding_key)
               FROM findings f WHERE lane_id = ?1 AND ({raised}) ORDER BY id",
        blocking()
    ))?;
    let rows = stmt.query_map([id], |r| {
        Ok(LaneFinding {
            check_event_id: r.get(0)?,
            finding_key: r.get(1)?,
            severity: r.get(2)?,
            title: r.get(3)?,
            body: r.get(4)?,
            path: r.get(5)?,
            line: r.get(6)?,
            head_sha: r.get(7)?,
            status: r.get(8)?,
            blocks: r.get(9)?,
            check: r.get(10)?,
            reason: r.get(11)?,
            waiver: r.get(12)?,
            waiver_ref: r.get(13)?,
            disputed: r.get(14)?,
            outcome: r.get(15)?,
            fixed_in: r.get(16)?,
            same_as: r.get(17)?,
            body_truncated: r.get(18)?,
            kind: r.get(19)?,
            found_by: r
                .get::<_, Option<String>>(20)?
                .and_then(|names| serde_json::from_str(&names).ok()),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub(crate) fn tidies(conn: &Connection, id: i64) -> Result<bool, LedgerError> {
    let sql = "SELECT pipeline_id FROM lanes WHERE id = ?1";
    let id: Option<String> = conn.query_row(sql, [id], |r| r.get(0))?;
    let doc = id.and_then(|id| crate::pipeline::by_id(&id));
    Ok(doc.is_some_and(|d| d.limits.contains_key(crate::tidy::PASSES)))
}

/// The SQL condition on a `findings` row that still blocks: unsettled and
/// of a severity not in [`NON_BLOCKING_SEVERITIES`].
pub(crate) fn blocking() -> String {
    let quiet: Vec<_> = NON_BLOCKING_SEVERITIES
        .iter()
        .map(|s| format!("'{s}'"))
        .collect();
    format!("{UNSETTLED} AND severity NOT IN ({})", quiet.join(", "))
}

/// The newest of `sql`'s events (`id, payload_json`, newest first) whose
/// stored payload is not `payload`. A retry finds the same one, so its key
/// replays (unless another session recorded the same since); a flip back
/// (no, yes, no) finds the event it flips from, so it appends.
pub(crate) fn newest_other(
    conn: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
    payload: &Payload,
) -> Result<Option<i64>, LedgerError> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(args)?;
    while let Some(r) = rows.next()? {
        let stored: Payload =
            serde_json::from_str(&r.get::<_, String>(1)?).map_err(std::io::Error::other)?;
        if &stored != payload {
            return Ok(Some(r.get(0)?));
        }
    }
    Ok(None)
}

/// What a one-event record command answers: the event it wrote or the one
/// a retry replayed, else the refusal.
pub(crate) fn recorded(applied: Applied, work_id: Option<i64>) -> Result<Recorded, Refusal> {
    let replayed = matches!(applied, Applied::Replayed(_));
    match applied {
        Applied::Committed(e) | Applied::Replayed(e) => Ok(Recorded {
            event_id: e.id,
            work_id,
            kind: e.kind.as_str(),
            replayed,
            at: e.at,
            payload: e.payload,
        }),
        Applied::Refused(r) => Err(r),
        Applied::Heartbeat { .. } => unreachable!("a record command writes an event"),
    }
}

/// A commit: 7 to 40 lowercase hex digits.
/// A note a person reads in a list: one non-blank line of at most
/// `NOTE_CHARS` characters (`attention record --note`, a finding's reason).
pub(crate) fn one_line(note: &str) -> bool {
    !note.trim().is_empty() && !note.chars().any(line_break) && note.chars().count() <= NOTE_CHARS
}

/// A character a one-line note refuses (`attention record --note`).
pub fn line_break(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// `work merged`'s refusal of a PR the lane never held, its last check: on
/// v21 the CLI takes that PR as the lane's on exactly this one.
pub fn never_held(work: i64, pr: &str) -> String {
    format!("work item {work} has never held PR {pr}")
}

pub fn sha_ok(sha: &str) -> bool {
    (7..=40).contains(&sha.len())
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub(crate) fn lane_exists(conn: &Connection, id: i64) -> Result<bool, LedgerError> {
    exists(conn, "SELECT 1 FROM lanes WHERE id = ?1", [id])
}

pub(crate) fn check_event(kind: EventKind, lane: i64, payload: Payload) -> Mutation {
    Mutation::Event {
        kind,
        lane_id: Some(lane),
        spec_id: None,
        payload,
    }
}

/// `reviews get` from the job's finish, or its request while it has none.
/// Findings come from the payload, each one's outcome from its row.
fn review_view(conn: &Connection, job: i64) -> Result<Option<Value>, LedgerError> {
    let row: Option<(i64, String, String)> = conn
        .query_row(
            &format!(
                "SELECT id, kind, payload_json FROM events WHERE {JOB_EVENTS}
                 ORDER BY kind = 'check.finished' DESC, id DESC LIMIT 1"
            ),
            [job],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((event_id, kind, raw)) = row else {
        return Ok(None);
    };
    let p: Payload = serde_json::from_str(&raw).map_err(std::io::Error::other)?;
    let review = p.rest.get("review").cloned().unwrap_or(Value::Null);
    let mut findings = Vec::new();
    for f in p.finding_list() {
        let status: String = conn.query_row(
            "SELECT status FROM findings WHERE check_event_id = ?1 AND finding_key = ?2",
            params![event_id, f.finding_key],
            |r| r.get(0),
        )?;
        let mut v = json!({
            "id": f.finding_key, "severity": f.severity, "title": f.title, "path": f.path,
            "body": f.body, "outcome": (status != "open").then_some(status),
        });
        v.as_object_mut()
            .unwrap_or(&mut Map::new())
            .extend(f.rest.clone());
        findings.push(v);
    }
    let get = |k: &str| p.rest.get(k).cloned().unwrap_or(Value::Null);
    let done = kind == "check.finished";
    Ok(Some(json!({
        "job_id": job,
        "source": review["source"],
        "status": review["status"],
        "phase": review["phase"],
        "done": done,
        "repo": review["repo"],
        "pr_ref": review["pr_ref"],
        "branch": review["branch"],
        "head_sha": p.head_sha,
        "queue_ahead": done.then_some(0),
        "not_before": null,
        "score": get("score"),
        "verdict": get("verdict"),
        "verdict_reason": null,
        "summary": null,
        "impact": null,
        "intent_note": null,
        "findings": findings,
        "report_path": null,
        "worktree_path": null,
        "error": null,
        "error_summary": null,
        "deferred": null,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plan check's waiver is written as a skipped `plan_check` with
    /// reason `waived` and the note redacted, which the plan check's facts
    /// read; the same again replays, and a note that is not one line is
    /// refused. The lane's own only when the check cannot run (#340): its
    /// head's harness diff changes code, or its plan sessions are used up;
    /// after the owner's overturn, never.
    #[test]
    fn a_plan_waiver_is_the_owners_or_the_lanes_when_it_cannot_run() {
        use crate::pipeline::Fact;
        use crate::work::{ClaimInput, CreateInput};
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open_and_migrate(&dir.path().join("ledger.db")).unwrap();
        let actor = |s: &str| Actor {
            agent: Some("a".into()),
            session: Some(s.into()),
        };
        let input = CreateInput {
            title: "t".into(),
            source: Some("manual".into()),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        ledger
            .work_create(&actor("lane"), &input, None, false)
            .unwrap()
            .unwrap();
        let claim = ClaimInput::default();
        ledger
            .work_claim(&actor("lane"), 1, &claim, None, false)
            .unwrap()
            .unwrap();
        let waive = |s: &str, head: &str, attempts: i64| {
            ledger
                .plan_waive(&actor(s), 1, head, "coded first", attempts)
                .unwrap()
        };
        let said = |r: Result<Recorded, Refusal>| match r {
            Err(Refusal::InvalidInput(why)) => why,
            other => format!("{other:?}"),
        };
        let diff = |head: &str, code: bool| {
            let p = json!({"check": "diff", "outcome": "ran", "head_sha": head,
                "changes_code": code, "producer": {"kind": "harness"}});
            let m = crate::ledger::Mutation::Event {
                kind: EventKind::CheckFinished,
                lane_id: Some(1),
                spec_id: None,
                payload: serde_json::from_value(p).unwrap(),
            };
            ledger
                .apply(&actor("lane"), None, "2026-11-28T00:00:00.000Z", m)
                .unwrap();
        };
        assert!(said(waive("lane", "abc1234", 2)).starts_with("no harness diff on abc1234"));
        diff("abc1234", false);
        assert!(said(waive("lane", "abc1234", 2)).contains("it can run, so run it"));
        let no_answer = |head: &str, plan: &str| {
            let p = json!({"check": "plan_check", "outcome": "skipped", "head_sha": head,
                "reason": "no_answer", "plan_ref": plan, "producer": {"kind": "harness"}});
            let m = crate::ledger::Mutation::Event {
                kind: EventKind::CheckFinished,
                lane_id: Some(1),
                spec_id: None,
                payload: serde_json::from_value(p).unwrap(),
            };
            ledger
                .apply(&actor("lane"), None, "2026-11-28T00:00:00.000Z", m)
                .unwrap();
        };
        // The limit is the head's: another commit's sessions do not count.
        no_answer("abc1234", "p1");
        no_answer("fed4321", "p2");
        assert!(said(waive("lane", "abc1234", 2)).contains("had 1 of 2 sessions"));
        // So is it per plan: another plan's session does not count.
        no_answer("abc1234", "p2");
        assert!(said(waive("lane", "abc1234", 2)).contains("had 1 of 2 sessions"));
        no_answer("abc1234", "p2");
        waive("lane", "abc1234", 2).unwrap();
        diff("def5678", true);
        let lanes = waive("lane", "def5678", 2).unwrap();
        assert_eq!(lanes.payload.rest["producer"]["session"], "lane");
        let overturn =
            |s: &str| ledger.check_overturn(&actor(s), 1, "def5678", "plan_check", "plan it");
        let size = ledger.check_overturn(&actor("owner"), 1, "def5678", "size_waiver", "x");
        assert!(said(size.unwrap()).contains("newest size_waiver is no waiver to overturn"));
        assert!(said(overturn("lane").unwrap()).starts_with("session lane has held lane 1"));
        overturn("owner").unwrap().unwrap();
        let twice = said(overturn("owner").unwrap());
        assert!(twice.contains("newest plan_check is no waiver to overturn"));
        let facts = ledger.project(1, None).unwrap();
        assert_eq!(
            facts.get("plan_check.reason"),
            &Fact::Str("overturned".into())
        );
        assert!(said(waive("lane", "def5678", 2)).starts_with("the owner overturned lane 1"));
        let waive =
            |s: &str, note: &str| ledger.plan_waive(&actor(s), 1, "abc1234", note, 2).unwrap();
        let refused = |s: &str, note: &str| said(waive(s, note));
        let token = format!("ghp_{}", "a".repeat(20));
        let note = format!("a hotfix, {token}");
        let first = waive("owner", &note).unwrap();
        let p = &first.payload;
        let got = (p.check.as_deref(), p.outcome.as_deref(), &p.rest["reason"]);
        assert_eq!(got, (Some("plan_check"), Some("skipped"), &json!("waived")));
        assert_eq!(p.rest["note"], "a hotfix, [redacted:github_token]");
        assert_eq!(p.rest["producer"]["session"], "owner");
        let again = waive("owner", &note).unwrap();
        assert_eq!((again.replayed, again.event_id), (true, first.event_id));
        assert!(refused("owner", "a\nb").starts_with("--reason is one non-blank line"));
        let facts = ledger.project(1, None).unwrap();
        assert_eq!(facts.get("plan_check.reason"), &Fact::Str("waived".into()));
    }
}
