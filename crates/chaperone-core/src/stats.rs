//! `stats`: R11's lane and cohort numbers, folded from the log at read time
//! (ROADMAP item 7, R11 "First five"). Nothing is stored. A lane's spec is
//! read as it stood at its claim, not its later versions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::{OptionalExtension, ToSql, Transaction, TransactionBehavior};
use serde_json::{Map, Value, json};

use crate::checks::{ATTENTION_TYPES, RATINGS};
use crate::ledger::{Checked, Ledger, LedgerError, Refusal, canonical_at, check_schema};
use crate::pipeline::{self, Fact, sha_prefix_eq};
use crate::plan;
use crate::queue::LANE_REPO;
use crate::spec::slice::section_for;
use crate::unreliable::shown;
use crate::usage::{FRESH, SPLIT};
use crate::work::{IS_HANDOFF, SLOT_RUN};

mod report;

pub use report::TIMES;

/// Which lanes `stats` reads.
#[derive(Clone, Debug)]
pub enum Cohort {
    /// Lanes with a `pr.merged` whose `merged_at` is at or after this:
    /// `YYYY-MM-DD` (00:00 UTC) or RFC 3339 UTC with milliseconds.
    MergedSince(String),
    /// These work items; each must exist.
    Work(Vec<i64>),
}

/// R11: a cohort under 25 lanes is flagged, not scored.
pub const TOO_FEW_LANES: usize = 25;
/// A first diff past this many times the plan's estimate counts in
/// `lanes_over_estimate`.
pub const OVER_ESTIMATE: f64 = 1.5;
/// R11's `escape_days`: a merged lane's escapes are known once its last
/// merge is this many days old.
pub const ESCAPE_DAYS: f64 = 14.0;
/// R11's `lanes_peak_over_500k`.
pub const PEAK_OVER: i64 = 500_000;
pub const RECENT_LANES: usize = 20;
/// What a review number needs when the cohort has no recorded review.
const NO_REVIEW: &str = "check.finished review, local_review or pr_review";
/// What a token number needs when no lane in the cohort has usage.
const NO_USAGE: &str = "usage.reported";
/// A merged lane the owner has not rated (`work rate`).
const UNRATED: &str = "unrated";
const NO_COMMITS: &str =
    "git rev-list --count <first real handoff commit>..<pr.merged head_sha>, not in the ledger";
/// The cohort `--merged-since` reads, on the `events_merged` index
/// (migration 0006).
pub(crate) const MERGED_SINCE: &str = "SELECT lane_id FROM events WHERE kind = 'pr.merged'
                            AND json_extract(payload_json, '$.merged_at') >= ?1";

#[derive(Default)]
struct Review {
    /// `local_review`, `pr_review` (daisy's) or `review` (the harness's,
    /// complete ones only, as `findings.open_blocking` reads them).
    check: String,
    /// A harness review carried from an earlier one: its findings stay
    /// that one's.
    carried: bool,
    /// Daisy's job id: reviews are ordered by it, never by when recorded.
    job: Option<i64>,
    event: i64,
    at: String,
    score: Option<f64>,
    head: Option<String>,
    findings: Vec<Finding>,
    /// Its findings the verifier ruled `same` as an earlier one.
    same: i64,
    /// A harness review of a diff past the cap (`over_cap`).
    over_cap: bool,
}

struct Finding {
    key: String,
    title: String,
    verified: bool,
    lens: Option<String>,
    /// The verifier ruled it `unproven`.
    unproven: bool,
    /// `<event>/<key>` of the earlier finding the verifier ruled it repeats.
    same_as: Option<String>,
}

/// A review finding's outcome on a merged lane, in `finding_outcomes`' order.
const OUTCOMES: [&str; 5] = [
    "fixed",
    "wrong",
    "intentional",
    "did_not_matter",
    "unlabelled",
];

#[derive(Clone, Default)]
struct ExtraReviewer {
    runs: i64,
    skipped: i64,
    answered: i64,
    findings: i64,
    confirmed: i64,
    dropped: i64,
    tokens: BTreeMap<String, i64>,
}

impl ExtraReviewer {
    fn of(row: &Value) -> ExtraReviewer {
        let found = row["findings"].as_array().map_or(&[][..], |f| f);
        let count = |status: &str| found.iter().filter(|f| f["status"] == status).count() as i64;
        let usage = row["usage"].as_object().into_iter().flatten();
        let skipped = row.get("skipped").is_some();
        ExtraReviewer {
            runs: i64::from(!skipped),
            skipped: i64::from(skipped),
            answered: i64::from(row["ran"] == true),
            findings: found.len() as i64,
            confirmed: count("confirmed"),
            dropped: count("dropped"),
            tokens: usage
                .filter_map(|(k, n)| Some((k.clone(), n.as_i64()?)))
                .collect(),
        }
    }

    fn add(&mut self, other: &ExtraReviewer) {
        self.runs += other.runs;
        self.skipped += other.skipped;
        self.answered += other.answered;
        self.findings += other.findings;
        self.confirmed += other.confirmed;
        self.dropped += other.dropped;
        for (k, n) in &other.tokens {
            *self.tokens.entry(k.clone()).or_default() += n;
        }
    }

    fn json(&self) -> Value {
        json!({"runs": self.runs, "skipped": self.skipped, "answered": self.answered,
            "findings": self.findings, "confirmed": self.confirmed, "dropped": self.dropped,
            "tokens": self.tokens})
    }
}

fn extra_json(by: &BTreeMap<String, ExtraReviewer>) -> Value {
    by.iter()
        .map(|(name, e)| (name.clone(), e.json()))
        .collect()
}

/// How a `cases` event says a case was shown.
const SHOWN: [&str; 4] = ["test", "run", "hand", "missing"];

/// A finding's newest `finding.updated`: status, waiver kind and the
/// lane's label (#326).
type Settled = (String, Option<String>, Option<String>);

#[derive(Default)]
struct Lane {
    id: i64,
    title: String,
    kind: Option<String>,
    pipeline_id: Option<String>,
    /// Stamped with a schema 2 pipeline (v20 on): its ready point is the
    /// first harness YES verdict, else the first `pr.opened`.
    schema2: bool,
    ready_verdict_at: Option<String>,
    pr_opened_at: Option<String>,
    /// The first `pipeline vN` a handoff summary names, in log order.
    stamp: Option<String>,
    /// The first claim: its `at` and its julian day.
    claimed: Option<(String, f64)>,
    /// Every PR the lane held, lowercased, and the event that set the first.
    prs: BTreeSet<String>,
    first_pr_event: Option<i64>,
    /// PR (lowercased) to its merged head, `merged_at` and julian day.
    merged: BTreeMap<String, (String, String, f64)>,
    /// Per step, its tokens and sessions, each session once.
    steps: BTreeMap<String, Spent>,
    sessions: BTreeSet<(String, String)>,
    /// The account the newest claim or takeover named (a renewal that
    /// names one moves it), and per account, the tokens and sessions
    /// reported while it held, each session once.
    account: Option<String>,
    accounts: BTreeMap<String, Spent>,
    account_sessions: BTreeSet<(String, String)>,
    /// Per cli, the tokens and sessions it reported, each session once.
    clis: BTreeMap<String, Spent>,
    cli_sessions: BTreeSet<(String, String)>,
    /// Per step (a check, a lens, `checkout`), each run's `elapsed_ms`.
    timing: BTreeMap<String, Vec<i64>>,
    unreliable: BTreeMap<String, i64>,
    /// The sum and the largest of the parent's `input_total`.
    context: Option<i64>,
    peak: Option<i64>,
    attention: BTreeMap<String, i64>,
    waivers: BTreeMap<String, i64>,
    accepted_without_ref: Vec<String>,
    rounds: Option<i64>,
    plan_check: Value,
    /// Each plan check that ran, by event id, to its `findings`: a carried
    /// one reads its original's.
    plan_findings: BTreeMap<i64, Value>,
    quality_gate: Value,
    /// The newest harness `cases`, counted, with the lane's `sent_back`.
    cases: Value,
    /// The newest plan check's `estimate` of its added code lines.
    estimate: Option<i64>,
    /// The estimate held at the lane's first harness `diff`, and that
    /// diff's `code_lines`.
    size_estimate: Option<(i64, i64)>,
    measured: Option<i64>,
    /// The spec as it stood at the claim, not its later versions.
    planned: Option<i64>,
    /// A harness `diff` has been read.
    diffed: bool,
    /// The newest owner size waiver: its raised limit and commit.
    size_waiver: Value,
    /// Verdicts that ran, in log order: head and whether it said yes.
    verdicts: Vec<(String, bool)>,
    /// The newest `after_review` carry's `code_lines_after_review`.
    after_review_lines: Option<i64>,
    /// Rechecks of a merge of the base, which no cap counts.
    base_merge_rounds: i64,
    verified: BTreeSet<String>,
    /// Handoffs in log order: `at` and whether it is a real one (its
    /// `next_action` does not start with `reviewing`).
    handoffs: Vec<(String, bool)>,
    /// The PR the lane holds (lowercased), the julian day of the first
    /// ready point while it held each, and the days each merged PR waited.
    held: Option<String>,
    ready: BTreeMap<String, f64>,
    ready_wait: Option<f64>,
    /// The newest handoff's `open_questions`, and that count as of the
    /// newest `pr.merged`.
    questions: usize,
    questions_at_merge: Option<usize>,
    /// Each `escape.recorded`: its fix, whether it reverts, whether it
    /// reached production.
    escapes: Vec<(String, bool, bool)>,
    /// The owner's newest `rated` attention's rating.
    rating: Option<String>,
    reviews: Vec<Review>,
    extra: BTreeMap<String, ExtraReviewer>,
    settled: BTreeMap<(i64, String), Settled>,
}

pub fn same_commit(a: &str, b: &str) -> bool {
    sha_prefix_eq(a, b, 7..=40, true)
}

fn add(sum: &mut Option<i64>, n: Option<i64>) {
    if let Some(n) = n {
        *sum = Some(sum.unwrap_or(0) + n);
    }
}

pub fn measured_per_estimate(sizes: &[(i64, i64)]) -> Value {
    let planned = sizes.iter().filter(|(planned, _)| *planned > 0);
    median(planned.map(|&(p, m)| m as f64 / p as f64).collect())
}

pub fn median(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_by(f64::total_cmp);
    let mid = v.len() / 2;
    let m = if v.len().is_multiple_of(2) {
        (v[mid - 1] + v[mid]) / 2.0
    } else {
        v[mid]
    };
    json!((m * 100.0).round() / 100.0)
}

/// A step's null-skipping sums of [`SPLIT`] and its session count.
#[derive(Clone, Copy, Default)]
struct Spent {
    sums: [Option<i64>; 4],
    sessions: i64,
}

impl Spent {
    fn add(&mut self, other: &Spent) {
        for (sum, n) in self.sums.iter_mut().zip(other.sums) {
            add(sum, n);
        }
        self.sessions += other.sessions;
    }

    /// Adds `e`'s tokens under `key` of `by`, and its session once.
    fn file(
        by: &mut BTreeMap<String, Spent>,
        seen: &mut BTreeSet<(String, String)>,
        key: &str,
        e: &Ev,
    ) {
        let spent = by.entry(key.into()).or_default();
        for (sum, n) in spent.sums.iter_mut().zip(e.tokens) {
            add(sum, n);
        }
        if let Some(session) = &e.session
            && seen.insert((key.into(), session.clone()))
        {
            spent.sessions += 1;
        }
    }

    fn json(&self) -> Value {
        let mut fields: Map<String, Value> = SPLIT
            .iter()
            .zip(self.sums)
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        fields.insert("sessions".into(), self.sessions.into());
        fields.into()
    }
}

/// `{<step>: {runs, total_ms, median_ms}}` of `timing`, or null when
/// there is none.
fn timing_json(timing: &BTreeMap<String, Vec<i64>>) -> Value {
    if timing.is_empty() {
        return Value::Null;
    }
    let steps: Map<String, Value> = timing
        .iter()
        .map(|(step, ms)| {
            let total: i64 = ms.iter().sum();
            let median = median(ms.iter().map(|&m| m as f64).collect());
            let row = json!({"runs": ms.len(), "total_ms": total, "median_ms": median});
            (step.clone(), row)
        })
        .collect();
    steps.into()
}

/// What `by_account` and `by_cli` file tokens under when none was named.
const UNKNOWN: &str = "unknown";

/// `{total, steps, by_account, by_cli}`, or null when no step spent
/// anything.
fn spent_json(
    steps: &BTreeMap<String, Spent>,
    accounts: &BTreeMap<String, Spent>,
    clis: &BTreeMap<String, Spent>,
) -> Value {
    if steps.is_empty() {
        return Value::Null;
    }
    let mut total = Spent::default();
    for step in steps.values() {
        total.add(step);
    }
    let by = |m: &BTreeMap<String, Spent>| -> Map<String, Value> {
        m.iter().map(|(k, s)| (k.clone(), s.json())).collect()
    };
    json!({"total": total.json(), "steps": by(steps), "by_account": by(accounts),
        "by_cli": by(clis)})
}

fn by_pipeline(lanes: &[Lane]) -> Value {
    let mut by: BTreeMap<&str, Vec<&Lane>> = BTreeMap::new();
    for l in lanes {
        by.entry(l.pipeline_id.as_deref().unwrap_or("none"))
            .or_default()
            .push(l);
    }
    let row = |lanes: Vec<&Lane>| {
        let rounds = lanes.iter().filter_map(|l| l.verify_rounds());
        let mut spent = vec![Spent::default(); lanes.len()];
        for (sum, l) in spent.iter_mut().zip(&lanes) {
            l.steps.values().for_each(|step| sum.add(step));
        }
        let tokens = SPLIT.iter().enumerate().map(|(k, name)| {
            let of = spent.iter().filter_map(|s| s.sums[k]);
            (name.to_string(), median(of.map(|n| n as f64).collect()))
        });
        json!({"lanes": lanes.len(), "verify_rounds_median": median(rounds.map(|n| n as f64).collect()),
            "tokens_median": tokens.collect::<Map<_, _>>()})
    };
    by.into_iter()
        .map(|(id, lanes)| (id.to_string(), row(lanes)))
        .collect()
}

fn hours(days: f64) -> f64 {
    (days * 24.0 * 100.0).round() / 100.0
}

/// One lane's numbers, before they are printed.
struct Row {
    with_pr: bool,
    merged: bool,
    claim_to_merge_h: Option<f64>,
    ready_to_merge_h: Option<f64>,
    questions_at_merge: Option<usize>,
    context_tokens: Option<i64>,
    verdict_on_head: Option<bool>,
    head_reviewed: Option<bool>,
    flat_rounds: i64,
    reraised: i64,
    verified: i64,
    verified_after: i64,
}

impl Lane {
    fn over_cap(&self) -> bool {
        self.reviews.iter().any(|r| r.over_cap)
    }

    /// None is not zero rounds: older pipelines recorded no tidy.
    fn verify_rounds(&self) -> Option<usize> {
        Some(self.verified.len()).filter(|n| *n > 0)
    }

    fn planned_size(&self) -> Option<(i64, i64)> {
        self.planned.zip(self.measured)
    }

    /// The `cut:` findings the design and tests lens raised on reviews
    /// past the cap; a carried review has none of its own.
    fn cut_findings(&self) -> usize {
        let over = self.reviews.iter().filter(|r| r.over_cap);
        let found = over.flat_map(|r| &r.findings);
        let cut =
            |f: &&Finding| f.lens.as_deref() == Some("design_tests") && f.title.starts_with("cut:");
        found.filter(cut).count()
    }

    fn row(&self) -> Row {
        let with_pr = !self.prs.is_empty();
        let merged = with_pr && self.prs.iter().all(|pr| self.merged.contains_key(pr));
        let last_merge = self.merged.values().map(|m| m.2).reduce(f64::max);
        let claim_to_merge_h = match (merged, &self.claimed, last_merge) {
            (true, Some((_, claimed)), Some(merge)) => Some(hours(merge - claimed)),
            _ => None,
        };
        let ready_to_merge_h = self.ready_wait.filter(|_| merged).map(hours);
        let heads: Vec<&str> = self.merged.values().map(|m| m.0.as_str()).collect();
        // Every merged head has a YES as the latest verdict on it. A lane
        // with a PR still open (a stack layer) has a head nobody can check.
        let verdict_on_head = merged.then(|| {
            heads.iter().all(|head| {
                self.verdicts
                    .iter()
                    .rev()
                    .find(|(sha, _)| same_commit(sha, head))
                    .is_some_and(|(_, yes)| *yes)
            })
        });
        let head_reviewed = merged.then(|| {
            heads.iter().all(|head| {
                self.reviews
                    .iter()
                    .filter(|r| r.check != "pr_review")
                    .any(|r| r.head.as_deref().is_some_and(|h| same_commit(h, head)))
            })
        });
        let mut after_pr: Vec<&Review> = self
            .reviews
            .iter()
            .filter(|r| {
                r.check == "local_review" && self.first_pr_event.is_some_and(|pr| r.event > pr)
            })
            .collect();
        after_pr.sort_by_key(|r| (r.job, r.event));
        let scores: Vec<f64> = after_pr.iter().filter_map(|r| r.score).collect();
        let mut flat_rounds = scores.windows(2).filter(|w| w[1] <= w[0]).count() as i64;
        // A harness round on a new commit that finds again every verified
        // finding of the round before it.
        let verified_keys = |r: &Review| -> BTreeSet<String> {
            r.findings
                .iter()
                .filter(|f| f.verified)
                .map(|f| f.key.clone())
                .collect()
        };
        let rounds: Vec<&Review> = self
            .reviews
            .iter()
            .filter(|r| r.check == "review" && !r.carried)
            .collect();
        flat_rounds += rounds
            .windows(2)
            .filter(|w| {
                let new_commit = match (&w[0].head, &w[1].head) {
                    (Some(a), Some(b)) => !same_commit(a, b),
                    _ => false,
                };
                let before = verified_keys(w[0]);
                new_commit && !before.is_empty() && before.is_subset(&verified_keys(w[1]))
            })
            .count() as i64;
        // Verified titles raised again by another review (a daisy job, or a
        // harness review's event).
        let mut by_title: BTreeMap<String, BTreeSet<(bool, i64)>> = BTreeMap::new();
        for r in &self.reviews {
            for f in r.findings.iter().filter(|f| f.verified) {
                by_title
                    .entry(f.title.trim().to_lowercase())
                    .or_default()
                    .insert(r.job.map_or((false, r.event), |job| (true, job)));
            }
        }
        let same: i64 = self.reviews.iter().map(|r| r.same).sum();
        let reraised = by_title.values().map(|s| s.len() as i64 - 1).sum::<i64>() + same;
        // R11: a review is before the handoff when it was recorded before the
        // first real one (the earliest handoff when none is real). A schema 2
        // lane hands off at planning, so its point is the ready point.
        let handoff = self.ready_point().map(|p| p.1);
        // R11 counts a finding once, as its latest record (in job order)
        // says, with its phase from that record's review.
        let mut ordered: Vec<&Review> = self.reviews.iter().collect();
        ordered.sort_by_key(|r| (r.job, r.event));
        let mut latest: BTreeMap<&str, (&Review, bool)> = BTreeMap::new();
        for r in ordered {
            for f in &r.findings {
                latest.insert(&f.key, (r, f.verified));
            }
        }
        let verified = latest.values().filter(|f| f.1).count() as i64;
        let verified_after = latest
            .values()
            .filter(|(r, v)| *v && handoff.is_none_or(|h| r.at.as_str() > h))
            .count() as i64;
        Row {
            with_pr,
            merged,
            claim_to_merge_h,
            ready_to_merge_h,
            questions_at_merge: self.questions_at_merge.filter(|_| merged),
            context_tokens: self.context,
            verdict_on_head,
            head_reviewed,
            flat_rounds,
            reraised,
            verified,
            verified_after,
        }
    }

    /// Per lens, its harness review findings by outcome (an index into
    /// [`OUTCOMES`]), each once: a carried review has no `findings[]` of
    /// its own, a `same_as` repeat is left out (`reraised_findings`
    /// counts it), and a key a later round raises again counts as its
    /// newest copy (#326), the one `pr open` lists and the lane labels.
    /// One gone in a later round is `unlabelled`, never guessed `fixed` (#279).
    fn outcomes(&self) -> BTreeMap<String, [i64; 5]> {
        let mut out: BTreeMap<String, [i64; 5]> = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let harness = self.reviews.iter().rev().filter(|r| r.check == "review");
        for r in harness {
            for f in r.findings.iter().filter(|f| f.same_as.is_none()) {
                if !seen.insert(&f.key) {
                    continue;
                }
                let settled = self.settled.get(&(r.event, f.key.clone()));
                let outcome = match settled
                    .map(|(s, kind, label)| (s.as_str(), kind.as_deref(), label.as_deref()))
                {
                    Some((.., Some(label))) => {
                        OUTCOMES.iter().position(|o| *o == label).unwrap_or(4)
                    }
                    Some(("fixed", _, _) | ("waived", Some("fixed"), _)) => 0,
                    Some(("refuted", _, _) | ("waived", Some("disproved"), _)) => 1,
                    Some(("waived", Some("accepted" | "scope" | "deferred"), _)) => 2,
                    Some(("waived" | "answered", ..)) => 4,
                    _ if f.unproven => 3,
                    _ => 4,
                };
                let lens = f.lens.clone().unwrap_or_else(|| "none".into());
                out.entry(lens).or_default()[outcome] += 1;
            }
        }
        // The newest daisy PR review's, as `daisy` (#349): the lane labels each.
        let daisy = self.reviews.iter().filter(|r| r.check == "pr_review");
        if let Some(r) = daisy.max_by_key(|r| (r.job, r.event)) {
            for f in &r.findings {
                let settled = self.settled.get(&(r.event, f.key.clone()));
                let label = settled.and_then(|(.., label)| label.as_deref());
                let outcome = OUTCOMES.iter().position(|o| Some(*o) == label);
                out.entry("daisy".into()).or_default()[outcome.unwrap_or(4)] += 1;
            }
        }
        out
    }

    /// Where "after handoff" is measured from, and what set it.
    fn ready_point(&self) -> Option<(&'static str, &str)> {
        if self.schema2 {
            let verdict = self.ready_verdict_at.as_deref().map(|at| ("verdict", at));
            let pr = self.pr_opened_at.as_deref().map(|at| ("pr_opened", at));
            return verdict.or(pr);
        }
        let real = self.handoffs.iter().find(|h| h.1);
        real.or(self.handoffs.first())
            .map(|h| ("handoff", h.0.as_str()))
    }

    /// The checks this lane's reviews came from.
    fn review_sources(&self) -> BTreeSet<&str> {
        self.reviews.iter().map(|r| r.check.as_str()).collect()
    }

    fn json(&self, row: &Row, reviews_known: bool) -> Value {
        let known = |v: Value| if reviews_known { v } else { Value::Null };
        let mut lane = json!({
            "id": self.id,
            "title": self.title,
            "kind": self.kind,
            "pipeline_id": self.pipeline_id,
            "claimed_at": self.claimed.as_ref().map(|c| &c.0),
            "merged_at": self.merged.values().map(|m| &m.1).max(),
            "claim_to_merge_h": row.claim_to_merge_h,
            "ready_to_merge_h": row.ready_to_merge_h,
            "questions_open_at_merge": row.questions_at_merge,
            "escapes": self.escapes.iter().map(|(fix, revert, prod)| {
                json!({ "fix": fix, "revert": revert, "reached_prod": prod })
            }).collect::<Vec<_>>(),
            "with_pr": row.with_pr,
            "merged": row.merged,
            "rating": row.merged.then(|| self.rating.as_deref().unwrap_or(UNRATED)),
            "tokens": spent_json(&self.steps, &self.accounts, &self.clis),
            "timing": timing_json(&self.timing),
            "peak_context": self.peak,
            "attention": self.attention,
            "waivers": self.waivers,
            "accepted_without_ref": self.accepted_without_ref,
            "send_back_rounds": self.rounds,
            "plan_check": self.plan_check,
            "quality_gate": self.quality_gate,
            "cases": self.cases,
            "size_waiver": self.size_waiver,
            "over_cap": self.over_cap(),
            "cut_findings": self.cut_findings(),
            "size_estimate": self.size_estimate.map(|(estimate, measured)| {
                json!({ "estimate": estimate, "measured": measured })
            }),
            "planned_size": self.planned.map(|estimate| {
                json!({ "estimate": estimate, "measured": self.measured })
            }),
            "merge_verdict": self.verdicts.last().map(|(head, yes)| {
                json!({ "decision": if *yes { "yes" } else { "no" }, "head_sha": head })
            }),
            "verdict_on_head": row.verdict_on_head,
            "code_lines_after_review": self.after_review_lines,
            "base_merge_rounds": self.base_merge_rounds,
            "head_reviewed": known(json!(row.head_reviewed)),
            "flat_rounds": known(json!(row.flat_rounds)),
            "reraised_findings": known(json!(row.reraised)),
            "verified_findings": known(json!(row.verified)),
            "verified_findings_after_handoff": known(json!(row.verified_after)),
            "commits_after_handoff": null,
            "sources": {
                "reviews": self.review_sources(),
                "ready_point": self.ready_point().map(|p| p.0),
            },
        });
        lane["extra_reviewers"] = extra_json(&self.extra);
        lane["unreliable_tests"] = json!(self.unreliable);
        lane["verify_rounds"] = json!(self.verify_rounds());
        lane
    }

    fn fold(&mut self, e: &Ev) {
        let p = &e.payload;
        let text = |k: &str| p.get(k).and_then(Value::as_str);
        let pr = match e.kind.as_str() {
            "pr.opened" => text("pr"),
            _ => p.pointer("/changed/pr_ref/to").and_then(Value::as_str),
        };
        if e.kind == "pr.opened" && self.pr_opened_at.is_none() {
            self.pr_opened_at = Some(e.at.clone());
        }
        if let Some(pr) = pr {
            self.prs.insert(pr.to_lowercase());
            self.first_pr_event.get_or_insert(e.id);
            self.held = Some(pr.to_lowercase());
        }
        let ready = match e.kind.as_str() {
            "lane.ready_overridden" => p.get("ready"),
            _ if e.handoff => p.pointer("/handoff/ready"),
            _ => None,
        };
        if let Some(pr) = &self.held
            && ready == Some(&Value::Bool(true))
            && !self.merged.contains_key(pr)
        {
            self.ready.entry(pr.clone()).or_insert(e.day);
        }
        if e.handoff {
            let next = p.pointer("/handoff/next_action").and_then(Value::as_str);
            let real = !next.is_some_and(|n| n.trim_start().starts_with("reviewing"));
            self.handoffs.push((e.at.clone(), real));
            let questions = p
                .pointer("/handoff/open_questions")
                .and_then(Value::as_array);
            self.questions = questions.map_or(0, Vec::len);
            if self.stamp.is_none() {
                let summary = p.pointer("/handoff/summary").and_then(Value::as_str);
                self.stamp = summary.and_then(stamp);
            }
        }
        let named = text("account");
        if matches!(e.kind.as_str(), "lane.claimed" | "lane.taken_over")
            || (e.kind == "lane.renewed" && named.is_some())
        {
            self.account = named.map(Into::into);
        }
        match e.kind.as_str() {
            "lane.claimed" if self.claimed.is_none() => {
                self.claimed = Some((e.at.clone(), e.day));
            }
            "usage.reported" => {
                let step = e.step.as_deref().unwrap_or_default();
                Spent::file(&mut self.steps, &mut self.sessions, step, e);
                let account = (e.account.as_deref().or(self.account.as_deref())).unwrap_or(UNKNOWN);
                if e.cli.as_deref().is_none_or(|c| c == "claude") {
                    Spent::file(&mut self.accounts, &mut self.account_sessions, account, e);
                }
                let cli = e.cli.as_deref().unwrap_or(UNKNOWN);
                Spent::file(&mut self.clis, &mut self.cli_sessions, cli, e);
                if e.step.as_deref() == Some("parent") {
                    add(&mut self.context, e.input_total);
                    self.peak = self.peak.max(e.input_total);
                }
            }
            "lane.updated" => {
                let ran = &p[SLOT_RUN];
                for (step, ms) in [("slot_wait", "wait_ms"), ("slot_run", "run_ms")] {
                    if let Some(ms) = ran[ms].as_i64() {
                        self.timing.entry(step.into()).or_default().push(ms);
                    }
                }
            }
            "escape.recorded" => {
                let flag = |k: &str| p.get(k) == Some(&Value::Bool(true));
                let fix = text("fix").unwrap_or_default().to_string();
                self.escapes
                    .push((fix, flag("revert"), flag("reached_prod")));
            }
            "attention.recorded" if text("type") == Some("rated") => {
                self.rating = text("rating").map(Into::into);
            }
            "attention.recorded" => {
                if let Some(kind) =
                    text("type").filter(|t| !matches!(*t, "read" | "settled" | "resumed"))
                {
                    *self.attention.entry(kind.into()).or_default() += 1;
                }
                if let Some(round) = p.get("round").and_then(Value::as_i64) {
                    self.rounds = self.rounds.max(Some(round));
                }
            }
            "pr.merged" => {
                if let (Some(pr), Some(head), Some(at)) =
                    (text("pr"), text("head_sha"), text("merged_at"))
                {
                    if let Some(ready) = self.ready.get(&pr.to_lowercase()) {
                        *self.ready_wait.get_or_insert(0.0) += e.day - ready;
                    }
                    self.merged
                        .insert(pr.to_lowercase(), (head.into(), at.into(), e.day));
                    self.questions_at_merge = Some(self.questions);
                }
            }
            "check.finished" => {
                if text("reason") == Some("waived") {
                    *self.attention.entry("waived".into()).or_default() += 1;
                }
                if p.get("carried_from").is_none() {
                    let mut time = |step: Option<&str>, ms: Option<&Value>| {
                        if let (Some(step), Some(ms)) = (step, ms.and_then(Value::as_i64)) {
                            self.timing.entry(step.into()).or_default().push(ms);
                        }
                    };
                    time(text("check"), p.get("elapsed_ms"));
                    time(Some("checkout"), p.get("checkout_ms"));
                    let rows = p["lenses"].as_array().into_iter().flatten();
                    let single = ["verifier", crate::extra::CHECK].map(|k| p.get(k));
                    for row in rows.chain(single.into_iter().flatten()) {
                        time(row["lens"].as_str(), row.get("elapsed_ms"));
                    }
                }
                for row in p["extra"].as_array().into_iter().flatten() {
                    let name = row["reviewer"].as_str().unwrap_or(UNKNOWN);
                    let sum = self.extra.entry(name.into()).or_default();
                    sum.add(&ExtraReviewer::of(row));
                }
                self.check(e);
            }
            "finding.updated" => {
                if let (Some(event), Some(key), Some(status)) = (
                    p.get("check_event_id").and_then(Value::as_i64),
                    text("finding_key"),
                    text("status"),
                ) {
                    let kind = p.pointer("/waiver/kind").and_then(Value::as_str);
                    let label = text("label").map(Into::into);
                    let settled = (status.into(), kind.map(Into::into), label);
                    self.settled.insert((event, key.into()), settled);
                }
                if text("status") == Some("waived") {
                    *self.attention.entry("waived".into()).or_default() += 1;
                    let w = |k: &str| p.pointer(&format!("/waiver/{k}")).and_then(Value::as_str);
                    let kind = w("kind").unwrap_or("none");
                    *self.waivers.entry(kind.into()).or_default() += 1;
                    if kind == "accepted" && w("ref").is_none() {
                        let event = &p["check_event_id"];
                        let key = text("finding_key").unwrap_or_default();
                        self.accepted_without_ref.push(format!("{event}/{key}"));
                    }
                }
                // A ruling on a harness review's finding, by the verifier or the owner.
                let verified = match text("status") {
                    Some("verified") => true,
                    Some("refuted") => false,
                    _ => return,
                };
                let event = p.get("check_event_id").and_then(Value::as_i64);
                let key = text("finding_key");
                let review = self
                    .reviews
                    .iter_mut()
                    .find(|r| r.check == "review" && Some(r.event) == event);
                for f in review.into_iter().flat_map(|r| &mut r.findings) {
                    if Some(f.key.as_str()) == key {
                        f.verified = verified;
                    }
                }
            }
            _ => {}
        }
    }

    fn check(&mut self, e: &Ev) {
        let p = &e.payload;
        let text = |k: &str| p.get(k).and_then(Value::as_str);
        let ran = text("outcome") == Some("ran");
        match text("check") {
            Some(check @ ("plan_check" | "quality_gate")) => {
                let mut v = json!({ "outcome": text("outcome"), "head_sha": text("head_sha") });
                if ran {
                    let from = p.get("carried_from").and_then(Value::as_i64);
                    let carried = from.and_then(|id| self.plan_findings.get(&id));
                    v["findings"] = carried.cloned().unwrap_or(json!(p.get("findings")));
                    if check == "plan_check" {
                        self.plan_findings.insert(e.id, v["findings"].clone());
                    }
                } else {
                    v["reason"] = json!(text("reason"));
                }
                if check == "plan_check" {
                    if let Some(estimate) = p.get("estimate") {
                        self.estimate = estimate.as_i64();
                    }
                    self.plan_check = v;
                } else {
                    self.quality_gate = v;
                }
            }
            Some("diff")
                if ran
                    && p.pointer("/producer/kind").and_then(Value::as_str) == Some("harness") =>
            {
                self.measured = p.get("code_lines").and_then(Value::as_i64);
                if !self.diffed {
                    self.size_estimate = self.estimate.zip(self.measured);
                }
                self.diffed = true;
            }
            Some("tests")
                if p.pointer("/producer/kind").and_then(Value::as_str) == Some("harness") =>
            {
                let names = p["unreliable"].as_array().into_iter().flatten();
                for name in names.filter_map(Value::as_str) {
                    *self.unreliable.entry(shown(name)).or_default() += 1;
                }
            }
            Some(crate::cases::CHECK)
                if ran
                    && p.pointer("/producer/kind").and_then(Value::as_str) == Some("harness") =>
            {
                let list = |k: &str| p.get(k).and_then(Value::as_array).map_or(&[][..], |a| a);
                let mut counts = json!({
                    "would_meet": list("would_meet").len(),
                    "to_owner": list("to_owner").len(),
                    "sent_back": self.cases["sent_back"].as_i64().unwrap_or(0)
                        + i64::from(p.get("sent_back") == Some(&Value::Bool(true))),
                });
                for how in SHOWN {
                    let shown = list("cases").iter().filter(|c| c["shown"] == how);
                    counts[how] = shown.count().into();
                }
                self.cases = counts;
            }
            Some(crate::tidy::CHECK) => {
                self.verified.extend(text("head_sha").map(String::from));
            }
            // A lane's size reason raises nothing; an overturn drops the raise (#340).
            Some("size_waiver") if p.get("lines").is_some() => {
                self.size_waiver = json!({ "lines": p.get("lines"), "head_sha": text("head_sha") });
            }
            Some("size_waiver") if text("reason") == Some("overturned") => {
                self.size_waiver = Value::Null;
            }
            Some("merge_verdict") if ran => {
                let harness =
                    p.pointer("/producer/kind").and_then(Value::as_str) == Some("harness");
                if harness && text("decision") == Some("yes") && self.ready_verdict_at.is_none() {
                    self.ready_verdict_at = Some(e.at.clone());
                }
                if let Some(head) = text("head_sha") {
                    self.verdicts
                        .push((head.into(), text("decision") == Some("yes")));
                }
            }
            Some(check @ ("local_review" | "pr_review" | "review")) if ran => {
                if text("carried_by") == Some("after_review") {
                    let lines = p.get(crate::review::AFTER_REVIEW_LINES);
                    self.after_review_lines = lines.and_then(Value::as_i64);
                }
                let carried = p.get("carried_from").and_then(Value::as_i64);
                // A harness review counts when it is the harness's and
                // complete; a carried one when the review it names counted.
                if check == "review"
                    && (p.pointer("/producer/kind").and_then(Value::as_str) != Some("harness")
                        || match carried {
                            Some(from) => !self.reviews.iter().any(|r| r.event == from),
                            None => p.get("complete") != Some(&Value::Bool(true)),
                        })
                {
                    return;
                }
                if carried.is_none() && p.get("base_merge") == Some(&Value::Bool(true)) {
                    self.base_merge_rounds += 1;
                }
                let findings = p.get("findings").and_then(Value::as_array);
                let same = findings.into_iter().flatten();
                let same = same.filter(|f| f.get("same_as").is_some()).count() as i64;
                let field = |f: &Value, k: &str| f.get(k).and_then(Value::as_str).map(String::from);
                let findings = findings
                    .into_iter()
                    .flatten()
                    .filter_map(|f| {
                        Some(Finding {
                            key: field(f, "finding_key")?,
                            title: field(f, "title")?,
                            verified: f.get("verified").and_then(Value::as_bool) == Some(true),
                            lens: field(f, "lens"),
                            unproven: f.get("unproven").is_some(),
                            same_as: field(f, "same_as"),
                        })
                    })
                    .collect();
                self.reviews.push(Review {
                    check: check.into(),
                    carried: carried.is_some(),
                    job: p.get("job").and_then(Value::as_i64),
                    event: e.id,
                    at: e.at.clone(),
                    score: p.get("score").and_then(Value::as_f64),
                    head: text("head_sha").map(String::from),
                    findings,
                    same,
                    over_cap: p.get("over_cap").is_some(),
                });
            }
            _ => {}
        }
    }
}

/// One event row as `stats` reads it.
struct Ev {
    id: i64,
    kind: String,
    at: String,
    /// The julian day of `at`, or of `merged_at` on a `pr.merged`.
    day: f64,
    /// Parsed for every kind but `usage.reported`, which reads the rest:
    /// its step (the source, or a harness session's lens), session (a
    /// subagent's id, else the session's), [`SPLIT`] and `input_total`.
    payload: Value,
    handoff: bool,
    step: Option<String>,
    session: Option<String>,
    tokens: [Option<i64>; 4],
    input_total: Option<i64>,
    /// The CLI that spent it; only Claude's (or an unnamed one's) is
    /// spent on a Claude account.
    cli: Option<String>,
    /// The account a harness session ran on, when it was not the lane's.
    account: Option<String>,
}

impl Ledger {
    /// R11's per-lane numbers and the cohort summary over `cohort`, from
    /// one read of the cohort's events. A number whose event nothing
    /// records yet is null, and `missing` names what it needs.
    /// `scanned`: this call scanned the cohort's repos for reverts, so a
    /// revert count of zero means none.
    pub fn stats(&self, cohort: &Cohort, scanned: bool) -> Checked<Value> {
        let conn = self.conn();
        let (filter, arg) = match cohort {
            Cohort::MergedSince(since) => {
                let at = if since.len() == 10 {
                    format!("{since}T00:00:00.000Z")
                } else {
                    since.clone()
                };
                if !canonical_at(conn, &at)? {
                    return Ok(Err(Refusal::InvalidInput(format!(
                        "--merged-since {since:?} is not YYYY-MM-DD or RFC 3339 UTC with \
                         milliseconds (2026-11-07T00:00:00.000Z)"
                    ))));
                }
                (MERGED_SINCE, at)
            }
            Cohort::Work(ids) => ("SELECT value FROM json_each(?1)", json!(ids).to_string()),
        };
        let lanes = self.load(filter, &arg)?;
        if let Cohort::Work(ids) = cohort
            && let Some(&id) = ids.iter().find(|id| !lanes.iter().any(|l| l.id == **id))
        {
            return Ok(Err(Refusal::NotFound {
                entity: "work item",
                id,
            }));
        }
        let mut out = summarize(&lanes, today(conn)?, scanned);
        let reviewers = out["cohort"]["extra_reviewers"].as_object_mut();
        for (name, sum) in reviewers.into_iter().flatten() {
            if let Some(rest) = crate::extra::resting(self, name)? {
                sum["resting"] = json!(format!("skipped, {}", rest.why));
            }
        }
        Ok(Ok(out))
    }

    /// Every lane `filter` (a statement over `?1`) selects, folded from its
    /// events in one read, in lane order.
    fn load(&self, filter: &str, arg: &dyn ToSql) -> Result<Vec<Lane>, LedgerError> {
        let conn = self.conn();
        let tok = |k: &str| format!("json_extract(payload_json, '$.{k}')");
        let sql = format!(
            "SELECT l.id, l.title, l.kind, l.pipeline_id, e.id, e.kind, e.at, e.day,
                    e.payload, e.handoff, e.step, e.session, e.t0, e.t1, e.t2, e.t3, e.input_total, e.cli, e.account
             FROM lanes l JOIN (
                 SELECT lane_id, id, kind, at,
                        julianday(CASE kind WHEN 'pr.merged'
                                  THEN json_extract(payload_json, '$.merged_at') ELSE at END) AS day,
                        CASE kind WHEN 'usage.reported' THEN NULL ELSE payload_json END AS payload,
                        {IS_HANDOFF} AS handoff,
                        CASE {source} WHEN 'harness' THEN coalesce({lens}, 'harness')
                             ELSE {source} END AS step,
                        coalesce({agent}, {session}) AS session,
                        {FRESH} AS t0, {t1} AS t1, {t2} AS t2, {t3} AS t3,
                        {input_total} AS input_total,
                        {cli} AS cli,
                        {account} AS account
                 FROM events
             ) e ON e.lane_id = l.id
             WHERE l.id IN ({filter})
             ORDER BY l.id, e.id",
            source = tok("source"),
            lens = tok("lens"),
            agent = tok("agent_id"),
            session = tok("session_id"),
            t1 = tok(SPLIT[1]),
            t2 = tok(SPLIT[2]),
            t3 = tok(SPLIT[3]),
            input_total = tok("input_total"),
            cli = tok("cli"),
            account = tok("account"),
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query([arg])?;
        let mut lanes: Vec<Lane> = Vec::new();
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            if lanes.last().is_none_or(|l| l.id != id) {
                let pipeline_id: Option<String> = r.get(3)?;
                let id_str = pipeline_id.as_deref().unwrap_or_default();
                let schema2 = pipeline::schema_2(id_str);
                lanes.push(Lane {
                    id,
                    title: r.get(1)?,
                    kind: r.get(2)?,
                    pipeline_id,
                    schema2,
                    ..Lane::default()
                });
            }
            let kind: String = r.get(5)?;
            let usage = kind == "usage.reported";
            let payload: Option<String> = r.get(8)?;
            let ev = Ev {
                id: r.get(4)?,
                kind,
                at: r.get(6)?,
                day: r.get(7)?,
                payload: payload
                    .map(|p| serde_json::from_str(&p).map_err(std::io::Error::other))
                    .transpose()?
                    .unwrap_or(Value::Null),
                handoff: r.get(9)?,
                step: if usage { r.get(10)? } else { None },
                session: if usage { r.get(11)? } else { None },
                tokens: if usage {
                    [r.get(12)?, r.get(13)?, r.get(14)?, r.get(15)?]
                } else {
                    [None; 4]
                },
                input_total: if usage { r.get(16)? } else { None },
                cli: if usage { r.get(17)? } else { None },
                account: if usage { r.get(18)? } else { None },
            };
            if let Some(lane) = lanes.last_mut() {
                lane.fold(&ev);
            }
        }
        let mut at_claim = conn.prepare(
            "SELECT v.body, l.source_id FROM lanes l JOIN spec_versions v ON v.spec_id = l.spec_id
             WHERE l.id = ?1 AND l.source_id IS NOT NULL AND v.event_id <
               (SELECT max(id) FROM events WHERE lane_id = l.id AND kind = 'lane.claimed')
             ORDER BY v.version DESC LIMIT 1",
        )?;
        for lane in &mut lanes {
            let row = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?));
            let planned = at_claim.query_row([lane.id], row).optional()?;
            let section = planned.and_then(|(body, key)| section_for(&body, &key));
            lane.planned = section.and_then(|(section, _)| plan::estimate(&section.body));
        }
        Ok(lanes)
    }

    /// The planned and measured code lines of each of `repo`'s last
    /// [`RECENT_LANES`] merged lanes that has both.
    pub fn planned_sizes(&self, repo: &str) -> Result<Vec<(i64, i64)>, LedgerError> {
        let recent = format!(
            "SELECT e.lane_id FROM events e JOIN lanes ON lanes.id = e.lane_id
             WHERE e.kind = 'pr.merged' AND {LANE_REPO} = ?1 COLLATE NOCASE
             GROUP BY e.lane_id ORDER BY max(e.id) DESC LIMIT {RECENT_LANES}"
        );
        let lanes = self.load(&recent, &repo)?;
        Ok(lanes.iter().filter_map(Lane::planned_size).collect())
    }
}

/// The julian day now, as `day` is read.
fn today(conn: &rusqlite::Connection) -> Result<f64, LedgerError> {
    Ok(conn.query_row("SELECT julianday('now')", [], |r| r.get(0))?)
}

fn summarize(lanes: &[Lane], today: f64, scanned: bool) -> Value {
    let rows: Vec<Row> = lanes.iter().map(Lane::row).collect();
    // Each merged lane and its age in days since its last merge.
    let aged: Vec<(&Lane, f64)> = lanes
        .iter()
        .zip(&rows)
        .filter(|(_, r)| r.merged)
        .filter_map(|(l, _)| Some((l, today - l.merged.values().map(|m| m.2).reduce(f64::max)?)))
        .collect();
    let ages: Vec<f64> = aged.iter().map(|a| a.1).collect();
    // Escapes and reverts over the lanes old enough to know them, so a
    // young lane never pushes a rate down.
    let old: Vec<&Lane> = aged
        .iter()
        .filter(|a| a.1 >= ESCAPE_DAYS)
        .map(|a| a.0)
        .collect();
    let prs: usize = old.iter().map(|l| l.merged.len()).sum();
    let escapes = |revert: bool| {
        if old.is_empty() || revert && !scanned {
            return Value::Null;
        }
        let of = |l: &Lane| l.escapes.iter().filter(|e| e.1 == revert).count();
        let count: usize = old.iter().map(|l| of(l)).sum();
        let prod: usize = old
            .iter()
            .map(|l| l.escapes.iter().filter(|e| e.1 == revert && e.2).count())
            .sum();
        let lanes: Vec<i64> = old.iter().filter(|l| of(l) > 0).map(|l| l.id).collect();
        let per = (count as f64 / prs as f64 * 100.0).round() / 100.0;
        json!({ "count": count, "per_merged_pr": per, "reached_prod": prod, "lanes": lanes })
    };
    let reviews_known = lanes.iter().any(|l| !l.reviews.is_empty());
    let usage_known = rows.iter().any(|r| r.context_tokens.is_some());
    let known = |v: Value| if reviews_known { v } else { Value::Null };
    let count =
        |f: &dyn Fn(&Lane, &Row) -> bool| lanes.iter().zip(&rows).filter(|(l, r)| f(l, r)).count();
    let sum = |f: &dyn Fn(&Row) -> i64| rows.iter().map(f).sum::<i64>();
    let outcome = |v: &Value| v.get("outcome").and_then(Value::as_str).map(String::from);
    let skipped = |pick: &dyn Fn(&Lane) -> &Value| {
        let mut by: BTreeMap<String, i64> = BTreeMap::new();
        for l in lanes {
            let v = pick(l);
            if outcome(v).as_deref() == Some("skipped") {
                let reason = v["reason"].as_str().unwrap_or_default();
                *by.entry(reason.into()).or_default() += 1;
            }
        }
        by
    };
    let mut steps: BTreeMap<String, Spent> = BTreeMap::new();
    let mut accounts: BTreeMap<String, Spent> = BTreeMap::new();
    let mut clis: BTreeMap<String, Spent> = BTreeMap::new();
    let mut timing: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut attention: BTreeMap<&str, i64> = BTreeMap::new();
    let mut waivers: BTreeMap<&str, i64> = BTreeMap::new();
    let mut accepted_without_ref = Vec::new();
    let mut extra: BTreeMap<String, ExtraReviewer> = BTreeMap::new();
    let mut unreliable: BTreeMap<&str, i64> = BTreeMap::new();
    for l in lanes {
        for (name, n) in &l.unreliable {
            *unreliable.entry(name).or_default() += n;
        }
        for (name, e) in &l.extra {
            extra.entry(name.clone()).or_default().add(e);
        }
        for (kind, n) in &l.waivers {
            *waivers.entry(kind).or_default() += n;
        }
        for f in &l.accepted_without_ref {
            accepted_without_ref.push(json!({"work_id": l.id, "finding": f}));
        }
        for (step, spent) in &l.steps {
            steps.entry(step.clone()).or_default().add(spent);
        }
        for (account, spent) in &l.accounts {
            accounts.entry(account.clone()).or_default().add(spent);
        }
        for (cli, spent) in &l.clis {
            clis.entry(cli.clone()).or_default().add(spent);
        }
        for (step, ms) in &l.timing {
            timing.entry(step.clone()).or_default().extend(ms);
        }
        for (kind, n) in &l.attention {
            *attention.entry(kind).or_default() += n;
        }
    }
    for kind in ATTENTION_TYPES {
        attention.entry(kind).or_default();
    }
    let mut ratings: BTreeMap<&str, i64> =
        RATINGS.iter().chain([&UNRATED]).map(|r| (*r, 0)).collect();
    let mut outcomes: BTreeMap<String, [i64; 5]> = BTreeMap::new();
    for (l, _) in lanes.iter().zip(&rows).filter(|(_, r)| r.merged) {
        *ratings
            .entry(l.rating.as_deref().unwrap_or(UNRATED))
            .or_default() += 1;
        for (lens, counts) in l.outcomes() {
            let sum = outcomes.entry(lens).or_default();
            for (s, n) in sum.iter_mut().zip(counts) {
                *s += n;
            }
        }
    }
    let outcomes: Map<String, Value> = outcomes
        .into_iter()
        .map(|(lens, counts)| {
            let by: Map<String, Value> = OUTCOMES
                .iter()
                .zip(counts)
                .map(|(o, n)| (o.to_string(), n.into()))
                .collect();
            (lens, by.into())
        })
        .collect();
    let mut review_sources: BTreeMap<&str, i64> = BTreeMap::new();
    let mut ready_points: BTreeMap<&str, i64> = BTreeMap::new();
    for l in lanes {
        for check in l.review_sources() {
            *review_sources.entry(check).or_default() += 1;
        }
        if let Some((point, _)) = l.ready_point() {
            *ready_points.entry(point).or_default() += 1;
        }
    }
    let per_pr: Vec<f64> = lanes
        .iter()
        .zip(&rows)
        .filter(|(_, r)| r.merged)
        .filter_map(|(l, r)| r.context_tokens.map(|c| c as f64 / l.prs.len() as f64))
        .collect();
    let mut missing = Map::new();
    missing.insert("lanes_with_commits_after_handoff".into(), NO_COMMITS.into());
    if !usage_known {
        for field in [
            "peak_context_median",
            "context_tokens_per_merged_pr_median",
            "lanes_peak_over_500k",
        ] {
            missing.insert(field.into(), NO_USAGE.into());
        }
    }
    if old.is_empty() {
        let why = match ages.iter().copied().reduce(f64::max) {
            Some(oldest) => format!(
                "a merged lane {ESCAPE_DAYS} days old; the oldest merge is {:.2} days old",
                oldest
            ),
            None => "pr.merged".into(),
        };
        missing.insert("escapes".into(), why.clone().into());
        missing.insert("reverts".into(), why.into());
    } else if !scanned {
        missing.insert("reverts".into(), "--scan-reverts in the same call".into());
    }
    if !reviews_known {
        for field in [
            "lanes_head_reviewed",
            "flat_rounds",
            "reraised_findings",
            "verified_findings",
            "verified_findings_after_handoff",
        ] {
            missing.insert(field.into(), NO_REVIEW.into());
        }
    }
    let mut cohort = json!({
        "lanes": lanes.len(),
        "with_pr": count(&|_, r| r.with_pr),
        "merged": count(&|_, r| r.merged),
        "too_few_lanes": lanes.len() < TOO_FEW_LANES,
        "days_since_merge": ages.iter().copied().reduce(f64::min).map(|d| (d * 100.0).round() / 100.0),
        "lanes_too_young": ages.iter().filter(|d| **d < ESCAPE_DAYS).count(),
        "claim_to_merge_h_median": median(rows.iter().filter_map(|r| r.claim_to_merge_h).collect()),
        "ready_to_merge_h_median": median(rows.iter().filter_map(|r| r.ready_to_merge_h).collect()),
        "questions_open_at_merge": rows.iter().filter_map(|r| r.questions_at_merge).sum::<usize>(),
        "lanes_with_questions_open_at_merge": count(&|_, r| r.questions_at_merge.is_some_and(|n| n > 0)),
        "tokens": spent_json(&steps, &accounts, &clis),
        "timing": timing_json(&timing),
        "attention": attention,
        "waivers": waivers,
        "accepted_without_ref": accepted_without_ref,
        "lanes_with_usage": count(&|_, r| r.context_tokens.is_some()),
        "peak_context_median": median(lanes.iter().filter_map(|l| l.peak.map(|p| p as f64)).collect()),
        "context_tokens_per_merged_pr_median": median(per_pr),
        "lanes_peak_over_500k": usage_known
            .then(|| count(&|l, _| l.peak.is_some_and(|p| p > PEAK_OVER))),
        "lanes_reviewed": count(&|l, _| !l.reviews.is_empty()),
        "flat_rounds": known(json!(sum(&|r| r.flat_rounds))),
        "reraised_findings": known(json!(sum(&|r| r.reraised))),
        "lanes_head_reviewed": known(json!(count(&|_, r| r.with_pr && r.head_reviewed == Some(true)))),
        "lanes_with_commits_after_handoff": null,
        "verified_findings": known(json!(sum(&|r| r.verified))),
        "verified_findings_after_handoff": known(json!(sum(&|r| r.verified_after))),
        "finding_outcomes": outcomes,
        "lanes_plan_checked": count(&|l, _| outcome(&l.plan_check).as_deref() == Some("ran")),
        "plan_check_skipped": skipped(&|l| &l.plan_check),
        "lanes_quality_gated": count(&|l, r| r.with_pr && outcome(&l.quality_gate).as_deref() == Some("ran")),
        "quality_gate_skipped": skipped(&|l| &l.quality_gate),
        "lanes_size_waived": count(&|l, _| !l.size_waiver.is_null()),
        "lanes_over_cap": count(&|l, _| l.over_cap()),
        "lanes_with_cut_finding": count(&|l, _| l.cut_findings() > 0),
        "lanes_estimated": count(&|l, _| l.size_estimate.is_some()),
        "lanes_over_estimate": count(&|l, _| {
            l.size_estimate.is_some_and(|(e, m)| m as f64 > e as f64 * OVER_ESTIMATE)
        }),
        "lanes_verdict_on_head": count(&|_, r| r.with_pr && r.verdict_on_head == Some(true)),
        "missing": missing,
        "sources": { "reviews": review_sources, "ready_point": ready_points },
    });
    let planned: Vec<_> = lanes.iter().filter_map(Lane::planned_size).collect();
    cohort["planned_sizes"] = json!({
        "lanes": planned.len(),
        "over_cap": count(&|l, _| l.planned_size().is_some() && l.over_cap()),
        "measured_per_estimate_median": measured_per_estimate(&planned),
    });
    cohort["extra_reviewers"] = extra_json(&extra);
    cohort["unreliable_tests"] = json!(unreliable);
    cohort["escapes"] = escapes(false);
    cohort["reverts"] = escapes(true);
    cohort["ratings"] = json!(ratings);
    cohort["base_merge_rounds"] = json!(lanes.iter().map(|l| l.base_merge_rounds).sum::<i64>());
    cohort["pipelines"] = by_pipeline(lanes);
    cohort["lanes_with_base_merge_round"] = json!(count(&|l, _| l.base_merge_rounds > 0));
    let cases = |k: &str| {
        lanes
            .iter()
            .filter_map(|l| l.cases[k].as_i64())
            .sum::<i64>()
    };
    cohort["lanes_with_cases"] = json!(count(&|l, _| !l.cases.is_null()));
    cohort["cases"] = json!(
        SHOWN
            .map(|how| (how, cases(how)))
            .into_iter()
            .collect::<BTreeMap<_, _>>()
    );
    cohort["cases_to_owner"] = json!(cases("to_owner"));
    cohort["lanes_cases_sent_back"] = json!(count(&|l, _| l.cases["sent_back"].as_i64() > Some(0)));
    let lanes: Vec<Value> = lanes
        .iter()
        .zip(&rows)
        .map(|(l, r)| l.json(r, reviews_known))
        .collect();
    json!({ "cohort": cohort, "lanes": lanes })
}

/// The pipeline changelog under the dotfiles root, as `lane-stats` reads it.
const CHANGELOG: &str = "claude/pipeline-changelog.md";

/// One `## vN <time>` entry of the pipeline changelog.
#[derive(Clone, Debug, PartialEq)]
pub struct Version {
    /// `v<N>`.
    pub id: String,
    /// When it started, RFC 3339 UTC with milliseconds.
    pub at: String,
    /// The lines under its heading, trimmed.
    pub entry: String,
    /// Headed `(ledger only)`: only a lane's `pipeline_id` assigns it.
    pub ledger_only: bool,
}

/// `<root>/claude/pipeline-changelog.md`, parsed by [`parse_changelog`].
pub fn changelog(root: &Path) -> Result<Vec<Version>, Refusal> {
    let path = root.join(CHANGELOG);
    let text = std::fs::read_to_string(&path).map_err(|e| {
        Refusal::InvalidInput(format!("pipeline changelog {}: {e}", path.display()))
    })?;
    parse_changelog(&text).map_err(Refusal::InvalidInput)
}

/// The changelog's versions in file order. A heading that starts `## v`
/// and a digit must be `## v<N> <YYYY-MM-DDTHH:MMZ>`, optionally followed
/// by ` (ledger only)`, N and the time both rising, so a typo fails rather
/// than moving lanes between versions.
/// Another `## ` heading ends the entry above it.
pub fn parse_changelog(text: &str) -> Result<Vec<Version>, String> {
    let mut out: Vec<Version> = Vec::new();
    let mut body: Option<Vec<&str>> = None;
    let close = |out: &mut Vec<Version>, body: &mut Option<Vec<&str>>| {
        if let (Some(v), Some(lines)) = (out.last_mut(), body.take()) {
            v.entry = lines.join("\n").trim().to_string();
        }
    };
    let mut last_n = 0;
    for (i, line) in text.lines().enumerate() {
        if !line.starts_with("## ") {
            if let Some(lines) = body.as_mut() {
                lines.push(line);
            }
            continue;
        }
        close(&mut out, &mut body);
        let Some(rest) = line
            .strip_prefix("## v")
            .filter(|r| r.starts_with(|c: char| c.is_ascii_digit()))
        else {
            continue;
        };
        let bad = |why: &str| format!("{CHANGELOG}:{}: {line:?} {why}", i + 1);
        let malformed = || bad("is not `## v<N> <YYYY-MM-DDTHH:MMZ>[ (ledger only)]`");
        let (n, at) = rest.trim_end().split_once(' ').ok_or_else(malformed)?;
        let (at, ledger_only) = match at.strip_suffix(" (ledger only)") {
            Some(at) => (at, true),
            None => (at, false),
        };
        let n: u64 = n.parse().map_err(|_| malformed())?;
        let shape = at.len() == 17
            && at.bytes().zip("dddd-dd-ddTdd:ddZ".bytes()).all(|(c, p)| {
                if p == b'd' {
                    c.is_ascii_digit()
                } else {
                    c == p
                }
            });
        if !shape {
            return Err(malformed());
        }
        let at = format!("{}:00.000Z", &at[..16]);
        if n <= last_n || out.last().is_some_and(|v| at <= v.at) {
            return Err(bad("does not come after the version above it"));
        }
        last_n = n;
        out.push(Version {
            id: format!("v{n}"),
            at,
            entry: String::new(),
            ledger_only,
        });
        body = Some(Vec::new());
    }
    close(&mut out, &mut body);
    Ok(out)
}

/// The version active at `at` (RFC 3339 UTC, as [`Version::at`]):
/// `manual` before the first. A `(ledger only)` version is skipped.
pub fn version_at<'a>(versions: &'a [Version], at: &str) -> &'a str {
    let v = versions
        .iter()
        .rev()
        .find(|v| !v.ledger_only && v.at.as_str() <= at);
    v.map_or("manual", |v| &v.id)
}

/// The first `pipeline v<N>` in `text`, as words (`lane-stats`'
/// `\bpipeline (v\d+)\b`): `pipeline v17.1` names v17.
fn stamp(text: &str) -> Option<String> {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices("pipeline v").find_map(|(i, m)| {
        let before = text[..i].chars().next_back();
        let rest = &text[i + m.len()..];
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let after = rest[digits..].chars().next();
        (digits > 0 && !before.is_some_and(word) && !after.is_some_and(word))
            .then(|| format!("v{}", &rest[..digits]))
    })
}

impl Ledger {
    /// `stats`' cohort numbers per pipeline version, over every lane not
    /// cancelled (of `repo` when given). A lane's version is the
    /// `(ledger only)` version its `pipeline_id` names, else the first
    /// `pipeline vN` a handoff summary names unless that one is `(ledger
    /// only)`, else the version active at its first claim (`manual` before
    /// the first); a lane never claimed nor stamped ran no pipeline and is
    /// left out. Every changelog
    /// version is listed, newest first, then stamped versions the
    /// changelog lacks, then `manual`. One read snapshot, schema checked.
    pub fn pipeline_history(
        &self,
        versions: &[Version],
        repo: Option<&str>,
        scanned: bool,
    ) -> Checked<Value> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Deferred)?;
        check_schema(&tx)?;
        let today = today(&tx)?;
        for v in versions {
            if !canonical_at(self.conn(), &v.at)? {
                return Ok(Err(Refusal::InvalidInput(format!(
                    "pipeline changelog: {} starts at {}, not a real time",
                    v.id, v.at
                ))));
            }
        }
        let lanes = self.load(
            "SELECT id FROM lanes WHERE status != 'cancelled'
             AND (?1 IS NULL OR lower(repo_slug) = lower(?1))",
            &repo,
        )?;
        let ledger_only = |id: Option<&str>| {
            versions
                .iter()
                .find(|v| v.ledger_only && Some(v.id.as_str()) == id)
        };
        let mut groups: BTreeMap<String, Vec<Lane>> = BTreeMap::new();
        let mut pinned = BTreeSet::new();
        for mut lane in lanes {
            if ledger_only(lane.stamp.as_deref()).is_some() {
                lane.stamp = None;
            }
            let version = match (ledger_only(lane.pipeline_id.as_deref()), &lane.stamp) {
                (Some(v), _) => {
                    pinned.insert(lane.id);
                    v.id.clone()
                }
                (None, Some(s)) => s.clone(),
                (None, None) => match &lane.claimed {
                    Some((at, _)) => version_at(versions, at).to_string(),
                    None => continue,
                },
            };
            groups.entry(version).or_default().push(lane);
        }
        // The engine's review rounds (the gates' count), by lane.
        let mut rounds = BTreeMap::new();
        for l in groups.values().flatten() {
            if let Fact::Int(n) = self.project(l.id, None)?.get("review.local_rounds") {
                rounds.insert(l.id, *n);
            }
        }
        let row = |id: &str, v: Option<&Version>, lanes: Vec<Lane>| {
            let reviewed: Vec<f64> = lanes
                .iter()
                .filter_map(|l| rounds.get(&l.id).filter(|n| **n > 0))
                .map(|n| *n as f64)
                .collect();
            let by_id = lanes.iter().filter(|l| pinned.contains(&l.id)).count();
            let stamped = lanes
                .iter()
                .filter(|l| l.stamp.is_some() && !pinned.contains(&l.id))
                .count();
            let engine: BTreeSet<&str> = lanes
                .iter()
                .filter_map(|l| l.pipeline_id.as_deref())
                .collect();
            json!({
                "version": id,
                "started_at": v.map(|v| &v.at),
                "entry": v.map(|v| &v.entry),
                "engine_ids": engine,
                "lane_ids": lanes.iter().map(|l| l.id).collect::<Vec<_>>(),
                "version_from": {
                    "pipeline_id": by_id,
                    "stamp": stamped,
                    "claim": lanes.len() - stamped - by_id,
                },
                "lanes_review_rounds": reviewed.len(),
                "review_rounds_median": median(reviewed),
                "cohort": summarize(&lanes, today, scanned)["cohort"],
            })
        };
        let mut out: Vec<Value> = versions
            .iter()
            .rev()
            .map(|v| row(&v.id, Some(v), groups.remove(&v.id).unwrap_or_default()))
            .collect();
        let manual = groups.remove("manual");
        out.extend(groups.into_iter().map(|(id, g)| row(&id, None, g)));
        out.extend(manual.map(|g| row("manual", None, g)));
        Ok(Ok(json!({ "versions": out })))
    }
}

/// What a base-branch commit message says it reverts.
#[derive(Debug, PartialEq)]
pub enum Reverted {
    /// A commit, from `This reverts commit <sha>` (`git revert`, GitHub's
    /// revert button).
    Sha(String),
    /// A PR, lowercased `owner/repo#N`: from a line `Reverts <owner/repo>#N` (a
    /// GitHub revert PR's body) or a subject `Revert "... (#N)"` (a squashed
    /// revert PR), `#N` read in `repo`.
    Pr(String),
}

/// Every [`Reverted`] in `message`, a commit on `repo`'s base branch.
pub fn reverts(repo: &str, message: &str) -> Vec<Reverted> {
    let mut out = Vec::new();
    for (i, m) in message.match_indices("This reverts commit ") {
        let rest = &message[i + m.len()..];
        let sha = &rest[..rest.len()
            - rest
                .trim_start_matches(|c: char| c.is_ascii_hexdigit())
                .len()];
        if (7..=40).contains(&sha.len()) {
            out.push(Reverted::Sha(sha.to_lowercase()));
        }
    }
    let number = |s: &str| {
        let n = &s[..s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len()];
        (!n.is_empty()).then(|| n.to_string())
    };
    for line in message.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("Reverts ")
            && let Some((pr_repo, n)) = rest.split_once('#')
            && pr_repo.contains('/')
            && !pr_repo.contains(char::is_whitespace)
            && let Some(n) = number(n)
        {
            out.push(Reverted::Pr(format!("{pr_repo}#{n}").to_lowercase()));
        }
    }
    let subject = message.lines().next().unwrap_or_default();
    let quoted = subject
        .strip_prefix("Revert \"")
        .and_then(|q| q.rsplit_once('"'));
    if let Some((title, _)) = quoted
        && let Some((_, n)) = title.rsplit_once("(#")
        && let Some(n) = n
            .strip_suffix(')')
            .filter(|n| number(n).as_deref() == Some(n))
    {
        out.push(Reverted::Pr(format!("{repo}#{n}").to_lowercase()));
    }
    out.dedup();
    out
}

/// One `pr.merged`, as the revert scan matches it.
pub struct Merge {
    pub pr: String,
    pub merge_sha: String,
    pub merged_at: String,
    /// A revert of it is recorded already.
    pub reverted: bool,
}

impl Ledger {
    /// Every `pr.merged` of `lanes`, of every lane when `None`.
    pub fn merges(&self, lanes: Option<&[i64]>) -> Result<Vec<Merge>, LedgerError> {
        let mut stmt = self.conn().prepare(
            "SELECT json_extract(e.payload_json, '$.pr'), json_extract(e.payload_json, '$.merge_sha'),
                    json_extract(e.payload_json, '$.merged_at'),
                    EXISTS (SELECT 1 FROM events x WHERE x.kind = 'escape.recorded'
                              AND x.lane_id = e.lane_id
                              AND json_extract(x.payload_json, '$.revert') = 1
                              AND lower(json_extract(x.payload_json, '$.pr'))
                                  = lower(json_extract(e.payload_json, '$.pr')))
             FROM events e WHERE e.kind = 'pr.merged'
               AND (?1 IS NULL OR e.lane_id IN (SELECT value FROM json_each(?1)))",
        )?;
        let ids = lanes.map(|l| json!(l).to_string());
        let rows = stmt.query_map([ids], |r| {
            Ok(Merge {
                pr: r.get(0)?,
                merge_sha: r.get(1)?,
                merged_at: r.get(2)?,
                reverted: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
