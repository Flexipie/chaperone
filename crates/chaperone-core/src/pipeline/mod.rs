//! Pipeline documents: a versioned TOML state machine (R7). [`Pipeline::load`]
//! parses and validates one document and computes its semantic hash. A
//! document that does not validate is never loaded, so the engine only ever
//! evaluates gates it understood.

mod error;
mod eval;
mod facts;
mod hash;
mod load;

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

pub use error::PipelineError;
pub use eval::Denied;
pub use eval::sha_prefix_eq;
pub use facts::{FACTS, Fact, FactBundle};
pub(crate) use hash::canonical_string;

/// Transition ids the host calls by name. A document without them does not load.
pub const REQUIRED_TRANSITIONS: &[&str] = &["handoff"];

/// Event names `event_before` may compare, with the fact path that carries
/// each one's time. Any other name would make the gate vacuously pass, so it
/// is a load error. Widen it when the projection times more events.
pub const EVENTS: &[(&str, &str)] = &[
    ("pr.opened", "pr.opened_at"),
    ("quality_gate", "quality_gate.at"),
];

#[derive(Debug, Clone)]
pub struct Pipeline {
    pub id: String,
    /// 1, or 2 for a document whose checks the harness runs: on a lane it
    /// stamps, the write takes those checks from the harness only.
    pub schema: i64,
    /// SHA-256 of the canonical JSON of the limits, gates and transitions
    /// (schema 2: and the schema, runners and checks), lowercase hex.
    pub hash: String,
    pub limits: BTreeMap<String, i64>,
    pub gates: BTreeMap<String, Gate>,
    /// Rows may share an id; `(id, route, to)` is unique and picks the row.
    /// Their order is not behaviour (the hash sorts them).
    pub transitions: Vec<Transition>,
    /// Schema 2: the headless agents the harness starts, by name.
    pub runners: BTreeMap<String, Runner>,
    /// Schema 2: the checks the harness runs itself, by name.
    pub checks: BTreeMap<String, Check>,
}

/// How one kind of headless session is started. Its numbers are `[limits]`
/// entries (`tokens_limit` in tokens, `timeout_limit` in seconds),
/// resolved here.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Runner {
    pub cli: Cli,
    /// None is the CLI's own default.
    pub model: Option<String>,
    /// Claude's `--effort`; None is the CLI's own default. Hashed only when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The built-in tools the session may use, sorted, each once.
    pub tools: Vec<String>,
    /// The tokens a session may use, cache reads not counted; Codex reports
    /// them only once its turn ends, so a Codex runner has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    pub timeout_secs: i64,
    /// The runner that answers when this one's CLI cannot start or its
    /// session fails, never when it times out. Hashed only when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cli {
    Claude,
    Codex,
}

/// A check the harness runs with a runner and a prompt file this binary
/// carries. The prompt's digest is part of the semantic hash, so a changed
/// prompt is a new, measurable pipeline.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Check {
    pub runner: String,
    pub prompt: String,
    pub prompt_sha256: String,
    /// The prompt itself: the session is given it. Hashed by its digest.
    #[serde(skip)]
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Gate {
    pub id: String,
    pub pred: Pred,
}

/// A host predicate with its arguments resolved: limits are numbers here.
/// Fields are fact paths. An absent fact denies, and so does `not` over a
/// gate that read an absent fact. Two read absence on purpose: `present`
/// is false on it (so `not(present)` holds), and `event_before` holds when
/// the later event is absent.
#[derive(Debug, Clone, PartialEq)]
pub enum Pred {
    Present {
        field: String,
    },
    Eq {
        field: String,
        value: Operand,
    },
    Lte {
        field: String,
        value: i64,
    },
    Gt {
        field: String,
        value: i64,
    },
    /// `sha_same_commit`: the shorter of the two is a prefix of the longer.
    ShaPrefixEq {
        left: String,
        right: String,
        min_len: i64,
        max_len: i64,
    },
    OneOf {
        field: String,
        values: Vec<Literal>,
    },
    PlanCheckMatchesLane {
        reasons: Vec<String>,
    },
    QualityGateMatchesLane {
        reasons: Vec<String>,
    },
    /// The time fact paths of the two events (from [`EVENTS`]).
    EventBefore {
        earlier: String,
        later: String,
    },
    All(Vec<String>),
    Any(Vec<String>),
    Not(String),
}

impl Pred {
    /// The fact paths this predicate itself reads, in the order a denial
    /// lists them. A combinator reads none: its members do.
    pub(crate) fn fact_paths(&self) -> Vec<String> {
        let lane = |check: &str| {
            let (outcome, reason) = (format!("{check}.outcome"), format!("{check}.reason"));
            vec![outcome, "lane.changes_code".into(), reason]
        };
        match self {
            Pred::Present { field }
            | Pred::Lte { field, .. }
            | Pred::Gt { field, .. }
            | Pred::OneOf { field, .. }
            | Pred::Eq {
                field,
                value: Operand::Literal(_),
            } => vec![field.clone()],
            Pred::Eq {
                field,
                value: Operand::Fact(other),
            } => vec![field.clone(), other.clone()],
            Pred::ShaPrefixEq { left, right, .. } => vec![left.clone(), right.clone()],
            Pred::EventBefore { earlier, later } => vec![earlier.clone(), later.clone()],
            Pred::PlanCheckMatchesLane { .. } => lane("plan_check"),
            Pred::QualityGateMatchesLane { .. } => lane("quality_gate"),
            Pred::All(_) | Pred::Any(_) | Pred::Not(_) => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Literal(Literal),
    /// Another fact path (`value_from`).
    Fact(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Bool(bool),
    Int(i64),
    Str(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    pub id: String,
    pub routes: Vec<Route>,
    /// `None` applies from any phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Phase>,
    pub to: Phase,
    /// Evaluated in order; the first failing gate is the denial.
    #[serde(default)]
    pub requires: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    CodePr,
    Direct,
    NoPr,
    Investigation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Claimed,
    Planning,
    Building,
    PrePr,
    PrOpen,
    Addressing,
    LocalReview,
    FinalHead,
    Verdict,
    Ready,
    NeedsYou,
    Done,
}

impl Pipeline {
    pub fn load(src: &str) -> Result<Self, PipelineError> {
        load::load(src, &[])
    }

    /// [`Pipeline::load`] for a schema 2 document whose checks name prompt
    /// files: `prompts` is each file's name and text.
    pub fn load_with_prompts(src: &str, prompts: &[(&str, &str)]) -> Result<Self, PipelineError> {
        load::load(src, prompts)
    }
}

/// The prompt files a schema 2 check names, as this binary carries them.
const PROMPT_FILES: &[(&str, &str)] = &[
    (
        "explain.md",
        include_str!("../../../../pipelines/prompts/explain.md"),
    ),
    (
        "plan.v21.md",
        include_str!("../../../../pipelines/prompts/plan.v21.md"),
    ),
    (
        "recheck_lean.md",
        include_str!("../../../../pipelines/prompts/recheck_lean.md"),
    ),
    (
        "recheck_lean.lean2.md",
        include_str!("../../../../pipelines/prompts/recheck_lean.lean2.md"),
    ),
    (
        "recheck_lean.lean4.md",
        include_str!("../../../../pipelines/prompts/recheck_lean.lean4.md"),
    ),
    (
        "review_codex.v21.md",
        include_str!("../../../../pipelines/prompts/review_codex.v21.md"),
    ),
    (
        "review_convex.md",
        include_str!("../../../../pipelines/prompts/review_convex.md"),
    ),
    (
        "review_correctness.md",
        include_str!("../../../../pipelines/prompts/review_correctness.md"),
    ),
    (
        "review_design_tests.v21.md",
        include_str!("../../../../pipelines/prompts/review_design_tests.v21.md"),
    ),
    (
        "review_intent.md",
        include_str!("../../../../pipelines/prompts/review_intent.md"),
    ),
    (
        "review_lean.md",
        include_str!("../../../../pipelines/prompts/review_lean.md"),
    ),
    (
        "review_lean.lean2.md",
        include_str!("../../../../pipelines/prompts/review_lean.lean2.md"),
    ),
    (
        "review_lean.lean4.md",
        include_str!("../../../../pipelines/prompts/review_lean.lean4.md"),
    ),
    (
        "review_lean.lean6.md",
        include_str!("../../../../pipelines/prompts/review_lean.lean6.md"),
    ),
    (
        "review_verifier.v21.md",
        include_str!("../../../../pipelines/prompts/review_verifier.v21.md"),
    ),
    (
        "tidy_comments.md",
        include_str!("../../../../pipelines/prompts/tidy_comments.md"),
    ),
    (
        "tidy_docs.md",
        include_str!("../../../../pipelines/prompts/tidy_docs.md"),
    ),
    (
        "verdict.v21.md",
        include_str!("../../../../pipelines/prompts/verdict.v21.md"),
    ),
];

/// The documents this binary can load, oldest first; a lane stamped with
/// any other id is `pipeline_unknown`.
static KNOWN: LazyLock<Vec<Pipeline>> = LazyLock::new(|| {
    [
        include_str!("../../../../pipelines/v21.toml"),
        include_str!("../../../../pipelines/lean1.toml"),
        include_str!("../../../../pipelines/lean2.toml"),
        include_str!("../../../../pipelines/lean3.toml"),
        include_str!("../../../../pipelines/lean4.toml"),
        include_str!("../../../../pipelines/lean5.toml"),
        include_str!("../../../../pipelines/lean6.toml"),
    ]
    .iter()
    .map(|src| {
        Pipeline::load_with_prompts(src, PROMPT_FILES)
            .expect("embedded pipelines load (*_loads_with_pinned_hash)")
    })
    .collect()
});

/// Where [`current`] is in [`KNOWN`].
const DEFAULT: usize = 6;

/// The pipeline a new claim stamps.
pub fn current() -> &'static Pipeline {
    &KNOWN[DEFAULT]
}

/// The embedded documents a first claim may stamp (`work claim --pipeline`):
/// every one, [`current`] among them.
pub fn claimable() -> &'static [Pipeline] {
    &KNOWN
}

/// This binary's document with pipeline id `id`, whatever hash the lane
/// was stamped with: an id names one document, and its hash moves with its
/// prompts, so the stamped hash is the record of what the lane ran.
pub fn by_id(id: &str) -> Option<&'static Pipeline> {
    KNOWN.iter().find(|p| p.id == id)
}

impl Route {
    /// The route a lane takes, chosen once at its first claim (events.md,
    /// lane facts in M1): an investigation, else no PR on a `none` flow,
    /// else direct on a direct flow, else a PR.
    pub fn for_lane(kind: &str, pr_flow: &str) -> Route {
        match (kind, pr_flow) {
            ("investigation", _) => Route::Investigation,
            (_, "none") => Route::NoPr,
            (_, "direct") => Route::Direct,
            _ => Route::CodePr,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Route::CodePr => "code_pr",
            Route::Direct => "direct",
            Route::NoPr => "no_pr",
            Route::Investigation => "investigation",
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const V21: &str = include_str!("../../../../pipelines/v21.toml");
    const V21_HASH: &str = "03d39842f4d2e5c243144cdebcb3cbb87a290f9a77f83bb36e966eae1fb4da8a";
    const LEAN1: &str = include_str!("../../../../pipelines/lean1.toml");
    const LEAN1_HASH: &str = "19c0c1c1ff31d524153d53fa809cccacef297b962b650131c9d25c88738b40c8";
    const LEAN2: &str = include_str!("../../../../pipelines/lean2.toml");
    const LEAN2_HASH: &str = "a071b1d80ba7723c945b1a37ca91298e107ba5caabc068f380a99a29d251a01f";
    const LEAN3: &str = include_str!("../../../../pipelines/lean3.toml");
    const LEAN3_HASH: &str = "db0902cb4f651960550671c6d4fb829bb8e4efae536071b74b454033e3b3b414";
    const LEAN4: &str = include_str!("../../../../pipelines/lean4.toml");
    const LEAN4_HASH: &str = "514de25edc20e6527d5855524a45028fd2242af9826fc15794d581197db789c5";
    const LEAN5: &str = include_str!("../../../../pipelines/lean5.toml");
    const LEAN5_HASH: &str = "50fe2efab1aca4c44f97ea457c8ec65a1b00483f9d1f4ea3519eecaf226ff1d5";
    const LEAN6: &str = include_str!("../../../../pipelines/lean6.toml");
    const LEAN6_HASH: &str = "a441df2839f07c2b912027ad096cc5d1481dd3cc83e4de3dcb0013606ffcf141";

    const MINI: &str = r#"
schema = 1
id = "t"

[limits]
n = 1

[[gate]]
id = "a"
fn = "eq"
args = { field = "x", value = 1 }

[[transition]]
id = "handoff"
routes = ["code_pr"]
to = "done"
requires = ["a"]
"#;

    fn hash(src: &str) -> String {
        Pipeline::load_with_prompts(src, PROMPT_FILES).unwrap().hash
    }

    fn load_err(from: &str, to: &str) -> PipelineError {
        let src = MINI.replacen(from, to, 1);
        assert_ne!(src, MINI, "edit did not apply: {from}");
        Pipeline::load(&src).unwrap_err()
    }

    /// v21 names every check the harness asks for by name, and the limits
    /// that cap its runs.
    #[test]
    fn v21_loads_with_pinned_hash() {
        let p = Pipeline::load_with_prompts(V21, PROMPT_FILES).unwrap();
        assert_eq!((p.id.as_str(), p.hash.as_str()), ("v21", V21_HASH));
        let review = crate::review::plan(&p).unwrap();
        assert_eq!(review.attempts, 2);
        crate::verdict::plan(&p).unwrap();
        crate::plan::plan(&p).unwrap();
        for limit in ["verdict_attempts", "plan_attempts"] {
            assert!(p.limits[limit] >= 1, "{limit}");
        }
        assert_eq!(p.limits["code_lines"], 400);
        assert_eq!(p.limits["codex_min_code_lines"], 200);
        for (name, check) in &p.checks {
            let file = PROMPT_FILES.iter().find(|(f, _)| *f == check.prompt);
            assert_eq!(check.text, file.unwrap().1, "{name}");
        }
        // Only the gated handoff runs, so there is no other row.
        assert!(p.transitions.iter().all(|t| t.id == "handoff"));
        // Every prompt file is a check's.
        let named: std::collections::BTreeSet<_> = KNOWN
            .iter()
            .flat_map(|p| p.checks.values())
            .map(|c| c.prompt.as_str())
            .collect();
        assert_eq!(named.len(), PROMPT_FILES.len());
    }

    #[test]
    fn by_id_finds_each_embedded_id() {
        assert_eq!(by_id("v21").unwrap().hash, V21_HASH);
        assert!(by_id("v20").is_none());
        assert_eq!(current().id, "lean6");
        let ids: Vec<_> = claimable().iter().map(|p| &p.id).collect();
        assert_eq!(
            ids,
            ["v21", "lean1", "lean2", "lean3", "lean4", "lean5", "lean6"]
        );
    }

    /// lean1 reviews with its one session and no verifier, rechecks a fix
    /// once, and has no verdict session: its review decides. No PR
    /// reviewer gates it, and only some plan findings need an answer.
    #[test]
    fn lean1_loads_with_pinned_hash() {
        let p = Pipeline::load_with_prompts(LEAN1, PROMPT_FILES).unwrap();
        assert_eq!((p.id.as_str(), p.hash.as_str()), ("lean1", LEAN1_HASH));
        let review = crate::review::plan(&p).unwrap();
        let lenses: Vec<_> = review.lenses.iter().map(|l| l.lens).collect();
        assert_eq!((lenses, review.verifier.is_none()), (vec!["lean"], true));
        assert_eq!((review.attempts, review.rounds), (2, Some(1)));
        let recheck = review
            .recheck
            .map(|(p, n)| (p.lens, p.check.prompt.as_str(), n));
        assert_eq!(recheck, Some(("recheck", "recheck_lean.md", 1)));
        assert!(crate::verdict::plan(&p).is_err());
        crate::plan::plan(&p).unwrap();
        assert!(!p.gates.contains_key("pr_review_labelled"));
        assert_eq!(p.limits.get(crate::plan::ANSWER_ALL), Some(&0));
    }

    /// lean2 is lean1 with no plan check session, two rechecks, a ready row
    /// that takes a spent review's no, and the outside reviewer's gate.
    #[test]
    fn lean2_loads_with_pinned_hash() {
        let p = Pipeline::load_with_prompts(LEAN2, PROMPT_FILES).unwrap();
        assert_eq!((p.id.as_str(), p.hash.as_str()), ("lean2", LEAN2_HASH));
        let review = crate::review::plan(&p).unwrap();
        assert_eq!(review.recheck.map(|(_, n)| n), Some(2));
        assert!(crate::plan::plan(&p).is_err());
        assert!(p.gates.contains_key("review_spent"));
        assert!(!p.gates.contains_key("plan_ok"));
        assert!(p.gates.contains_key("pr_review_labelled"));
    }

    /// lean3 is lean2 with the tests gate in its ready row, and a smoke carried or skipped.
    #[test]
    fn lean3_loads_with_pinned_hash() {
        let p = Pipeline::load_with_prompts(LEAN3, PROMPT_FILES).unwrap();
        assert_eq!((p.id.as_str(), p.hash.as_str()), ("lean3", LEAN3_HASH));
        assert!(p.gates.contains_key("tests_or_no_code"));
        assert_eq!(p.runners["lean"].effort, None);
    }

    /// lean4 is lean3 with its reviewer at xhigh effort and twice the time,
    /// its own prompts, and rechecks that raise findings.
    #[test]
    fn lean4_loads_with_pinned_hash() {
        let p = Pipeline::load_with_prompts(LEAN4, PROMPT_FILES).unwrap();
        assert_eq!((p.id.as_str(), p.hash.as_str()), ("lean4", LEAN4_HASH));
        let lean = &p.runners["lean"];
        assert_eq!(
            (lean.effort.as_deref(), lean.timeout_secs),
            (Some("xhigh"), 1800)
        );
        let review = crate::review::plan(&p).unwrap();
        let prompts = (
            review.lenses[0].check.prompt.as_str(),
            review.recheck.as_ref().unwrap().0.check.prompt.as_str(),
        );
        assert_eq!(prompts, ("review_lean.lean4.md", "recheck_lean.lean4.md"));
        assert!(review.recheck_findings);
        let lean3 = Pipeline::load_with_prompts(LEAN3, PROMPT_FILES).unwrap();
        assert!(!crate::review::plan(&lean3).unwrap().recheck_findings);
    }

    /// lean5 is lean4 with its reviewer on Opus 5.6 at high effort, and
    /// nothing else that the hash covers.
    #[test]
    fn lean5_loads_with_pinned_hash() {
        let p = Pipeline::load_with_prompts(LEAN5, PROMPT_FILES).unwrap();
        assert_eq!((p.id.as_str(), p.hash.as_str()), ("lean5", LEAN5_HASH));
        let edited = LEAN4
            .replace("\"lean4\"", "\"lean5\"")
            .replace("\"claude-opus-5-5\"", "\"claude-opus-5-6\"")
            .replace("\"xhigh\"", "\"high\"");
        assert_eq!(hash(&edited), LEAN5_HASH);
    }

    #[test]
    fn lean6_loads_with_pinned_hash() {
        let p = Pipeline::load_with_prompts(LEAN6, PROMPT_FILES).unwrap();
        assert_eq!((p.id.as_str(), p.hash.as_str()), ("lean6", LEAN6_HASH));
        assert!(crate::tidy::plan(&p).unwrap().is_some());
        assert!(crate::explain::plan().unwrap().runner.tools.is_empty());
        let lean5 = by_id("lean5").unwrap();
        assert!(crate::tidy::plan(lean5).unwrap().is_none());
        let requires = |p: &Pipeline| {
            let rows = p.transitions.iter().map(|t| t.requires.clone());
            rows.collect::<Vec<_>>()
        };
        let mut ours = requires(&p);
        let new = ["tidy_done", "wording_settled"];
        assert!(new.iter().all(|g| ours[0].contains(&g.to_string())));
        ours[0].retain(|g| !new.contains(&g.as_str()));
        assert_eq!(ours, requires(lean5));
    }

    #[test]
    fn route_for_lane() {
        for (kind, flow, route) in [
            ("code", "pr", Route::CodePr),
            ("docs", "pr", Route::CodePr),
            ("measure", "pr", Route::CodePr),
            ("code", "direct", Route::Direct),
            ("docs", "direct", Route::Direct),
            ("code", "none", Route::NoPr),
            ("measure", "none", Route::NoPr),
            ("investigation", "pr", Route::Investigation),
            ("investigation", "direct", Route::Investigation),
            ("investigation", "none", Route::Investigation),
        ] {
            assert_eq!(Route::for_lane(kind, flow), route, "{kind} {flow}");
            assert_eq!(json!(route), json!(route.as_str()));
        }
    }

    #[test]
    fn hash_ignores_comments_key_order_defaults_published_and_cohort() {
        let base = hash(V21);
        // Move the first gate to the end of the gates.
        let first = V21.find("[[gate]]").unwrap();
        let second = first + 1 + V21[first + 1..].find("[[gate]]").unwrap();
        let end = "# --- the gated handoff";
        let moved = format!(
            "{}{}",
            &V21[..first],
            V21[second..].replacen(end, &format!("{}{end}", &V21[first..second]), 1)
        );
        assert_ne!(moved, V21);
        assert_eq!(hash(&moved), base);

        let edited = V21
            .replace("# --- gates", "# --- gates, reworded")
            .replace("schema = 2\n", "schema = 2\n# a new comment\n")
            .replace("2026-11-22T12:00:00Z", "2026-12-01T00:00:00Z")
            .replace("target_lanes = 25", "target_lanes = 40")
            .replace(
                r#"args = { left = "verdict.sha", right = "commit.sha","#,
                r#"args = { right = "commit.sha", left = "verdict.sha","#,
            )
            .replacen(
                "id = \"stamp_ok\"\nfn = \"eq\"",
                "fn = \"eq\"\nid = \"stamp_ok\"",
                1,
            )
            .replace("cli = \"codex\"\n", "cli = \"codex\"\ntools = []\n")
            .replace(
                r#"routes = ["code_pr", "direct", "no_pr", "investigation"]"#,
                r#"routes = ["investigation", "no_pr", "direct", "code_pr"]"#,
            );
        assert_eq!(edited.matches("tools = []").count(), 1);
        assert_eq!(hash(&edited), base);
    }

    #[test]
    fn hash_changes_on_argument_limit_or_requires_order_edit() {
        let base = hash(V21);
        let arg = V21.replace(
            r#"args = { field = "verdict.decision", value = "yes" }"#,
            r#"args = { field = "verdict.decision", value = "Yes" }"#,
        );
        let limit = V21.replace("\ncode_lines = 400", "\ncode_lines = 750");
        let order = V21.replace(
            r#"requires = ["stamp_ok", "plan_or_no_code", "done_verdict"]"#,
            r#"requires = ["plan_or_no_code", "stamp_ok", "done_verdict"]"#,
        );
        for edited in [arg, limit, order] {
            assert_ne!(edited, V21);
            assert_ne!(hash(&edited), base);
        }
    }

    #[test]
    fn unknown_fn_is_a_load_error() {
        let e = load_err(r#"fn = "eq""#, r#"fn = "regex""#);
        assert!(matches!(e, PipelineError::UnknownFn { .. }), "{e}");
    }

    #[test]
    fn unknown_gate_in_requires_or_combinator_is_a_load_error() {
        let e = load_err(r#"requires = ["a"]"#, r#"requires = ["b"]"#);
        assert!(matches!(e, PipelineError::UnknownGate { .. }), "{e}");
        let e = load_err(
            r#"fn = "eq"
args = { field = "x", value = 1 }"#,
            r#"fn = "any"
args = { of = ["b"] }"#,
        );
        assert!(matches!(e, PipelineError::UnknownGate { .. }), "{e}");
    }

    #[test]
    fn cyclic_combinators_are_a_load_error() {
        let e = load_err(
            r#"fn = "eq"
args = { field = "x", value = 1 }"#,
            r#"fn = "all"
args = { of = ["b"] }

[[gate]]
id = "b"
fn = "not"
args = { of = "a" }"#,
        );
        assert!(matches!(e, PipelineError::Cycle(_)), "{e}");
        let e = load_err(
            r#"fn = "eq"
args = { field = "x", value = 1 }"#,
            r#"fn = "any"
args = { of = ["a"] }"#,
        );
        assert!(matches!(e, PipelineError::Cycle(_)), "{e}");
    }

    #[test]
    fn unknown_or_missing_transition_or_phase_is_a_load_error() {
        let e = load_err(r#"id = "handoff""#, r#"id = "hand_off""#);
        assert!(
            matches!(e, PipelineError::MissingTransition("handoff")),
            "{e}"
        );
        let e = load_err(r#"to = "done""#, r#"to = "redy""#);
        assert!(matches!(e, PipelineError::Toml(_)), "{e}");
        let e = load_err(r#"routes = ["code_pr"]"#, r#"routes = ["code-pr"]"#);
        assert!(matches!(e, PipelineError::Toml(_)), "{e}");
    }

    #[test]
    fn duplicate_ids_are_a_load_error() {
        let dup_gate = MINI.replace(
            "[[transition]]",
            "[[gate]]\nid = \"a\"\nfn = \"present\"\nargs = { field = \"x\" }\n\n[[transition]]",
        );
        let e = Pipeline::load(&dup_gate).unwrap_err();
        assert!(matches!(e, PipelineError::DuplicateGate(_)), "{e}");

        let row =
            "[[transition]]\nid = \"handoff\"\nroutes = [\"direct\", \"code_pr\"]\nto = \"done\"\n";
        let e = Pipeline::load(&format!("{MINI}\n{row}")).unwrap_err();
        assert!(
            matches!(e, PipelineError::DuplicateTransition { .. }),
            "{e}"
        );
        // Same id on another route, or to another phase, is a separate row.
        Pipeline::load(&format!(
            "{MINI}\n{}",
            row.replace("\"direct\", \"code_pr\"", "\"direct\"")
        ))
        .unwrap();
        Pipeline::load(&format!("{MINI}\n{}", row.replace("done", "ready"))).unwrap();
    }

    #[test]
    fn bad_arguments_are_a_load_error() {
        let cases = [
            (r#"value = 1 }"#, r#"value = 1, limit = "n" }"#),
            (r#"value = 1 }"#, r#"value = 1.5 }"#),
            (r#"value = 1 }"#, r#"value = 1, extra = 2 }"#),
            (r#"field = "x", "#, ""),
        ];
        for (from, to) in cases {
            let e = load_err(from, to);
            assert!(matches!(e, PipelineError::BadArgs { .. }), "{to}: {e}");
        }
        let sha = |min: i64, max: i64| {
            MINI.replace("n = 1", &format!("n = 1\nlo = {min}\nhi = {max}"))
                .replace(
                    r#"fn = "eq"
args = { field = "x", value = 1 }"#,
                    r#"fn = "sha_same_commit"
args = { left = "a", right = "b", min_limit = "lo", max_limit = "hi" }"#,
                )
        };
        Pipeline::load(&sha(7, 40)).unwrap();
        for (min, max) in [(0, 40), (50, 40)] {
            let e = Pipeline::load(&sha(min, max)).unwrap_err();
            assert!(
                matches!(e, PipelineError::BadArgs { .. }),
                "{min}..{max}: {e}"
            );
        }
        let e = load_err(r#"value = 1 }"#, r#"limit = "m" }"#);
        assert!(matches!(e, PipelineError::UnknownLimit { .. }), "{e}");
        let e = load_err(
            r#"fn = "eq"
args = { field = "x", value = 1 }"#,
            r#"fn = "event_before"
args = { earlier = "quality_gate", later = "pr.opend" }"#,
        );
        assert!(matches!(e, PipelineError::UnknownEvent { .. }), "{e}");
    }

    #[test]
    fn unknown_fields_and_schema_are_a_load_error() {
        let e = load_err(r#"fn = "eq""#, "since = \"v17\"\nfn = \"eq\"");
        assert!(matches!(e, PipelineError::Toml(_)), "{e}");
        let e = load_err(r#"id = "t""#, "id = \"t\"\nextends = \"v16\"");
        assert!(matches!(e, PipelineError::Toml(_)), "{e}");
        let e = load_err("schema = 1", "schema = 3");
        assert!(matches!(e, PipelineError::Schema(3)), "{e}");
    }

    const MINI2: &str = r#"
schema = 2
id = "t2"

[limits]
tokens = 200
timeout = 900

[runners.lens]
cli = "claude"
model = "opus"
tools = ["Read", "Grep"]
tokens_limit = "tokens"
timeout_limit = "timeout"

[runners.second]
cli = "codex"
timeout_limit = "timeout"

[checks.review]
runner = "lens"
prompt = "review.md"

[[gate]]
id = "a"
fn = "eq"
args = { field = "verdict.decision", value = "yes" }

[[transition]]
id = "handoff"
routes = ["code_pr"]
to = "done"
requires = ["a"]
"#;
    const PROMPTS: &[(&str, &str)] = &[("review.md", "Review the diff.")];

    fn load2(from: &str, to: &str) -> Result<Pipeline, PipelineError> {
        let src = MINI2.replacen(from, to, 1);
        assert_ne!(src, MINI2, "edit did not apply: {from}");
        Pipeline::load_with_prompts(&src, PROMPTS)
    }

    #[test]
    fn schema_2_resolves_runners_and_checks() {
        let p = Pipeline::load_with_prompts(MINI2, PROMPTS).unwrap();
        let lens = Runner {
            cli: Cli::Claude,
            model: Some("opus".into()),
            tools: vec!["Grep".into(), "Read".into()],
            max_tokens: Some(200),
            timeout_secs: 900,
            fallback: None,
            effort: None,
        };
        assert_eq!(p.runners["lens"], lens);
        assert_eq!(
            (p.runners["second"].cli, &p.runners["second"].model),
            (Cli::Codex, &None)
        );
        let review = &p.checks["review"];
        assert_eq!(
            (review.runner.as_str(), review.prompt.as_str()),
            ("lens", "review.md")
        );
        assert_eq!(review.text, "Review the diff.");
        // sha256 of "Review the diff."
        let digest = "cd952634e4090147e67501128bd1b92e8a54b749568ada27af25a86a31b70059";
        assert_eq!(review.prompt_sha256, digest);
        assert!(Pipeline::load(MINI).unwrap().runners.is_empty());
    }

    /// The prompt's text, a runner's model and the schema are behaviour;
    /// a comment is not.
    #[test]
    fn schema_2_hash_covers_prompts_runners_and_the_schema() {
        let base = Pipeline::load_with_prompts(MINI2, PROMPTS).unwrap().hash;
        let edited = Pipeline::load_with_prompts(MINI2, &[("review.md", "Review it.")]);
        assert_ne!(edited.unwrap().hash, base);
        assert_ne!(load2("opus", "haiku").unwrap().hash, base);
        assert_ne!(load2("tokens = 200", "tokens = 300").unwrap().hash, base);
        let xhigh = load2(r#"model = "opus""#, "model = \"opus\"\neffort = \"xhigh\"");
        assert_ne!(xhigh.unwrap().hash, base);
        assert_eq!(
            load2("id = \"t2\"", "id = \"t2\" # note").unwrap().hash,
            base
        );
        // The order tools are written in is not behaviour.
        let swapped = load2(r#"["Read", "Grep"]"#, r#"["Grep", "Read", "Grep"]"#).unwrap();
        assert_eq!(swapped.hash, base);
        // Pinned: the hashed keys are the structs' field names, so a rename
        // would restamp every schema 2 lane.
        assert_eq!(
            base,
            "f6cbeff245faeaf26053b828ea9fb0192e7009ab749225cc122f09e216be171f"
        );
    }

    /// Each fn's fact paths are checked, whichever argument names them.
    #[test]
    fn schema_2_checks_every_fn_s_facts() {
        let gate = |func: &str, args: &str| {
            let old = r#"fn = "eq"
args = { field = "verdict.decision", value = "yes" }"#;
            load2(old, &format!("fn = \"{func}\"\nargs = {{ {args} }}"))
        };
        let limits = r#"min_limit = "tokens", max_limit = "timeout""#;
        for (func, good, bad) in [
            (
                "present",
                r#"field = "verdict.sha""#.to_string(),
                r#"field = "x.y""#.to_string(),
            ),
            (
                "lte",
                r#"field = "review.local_rounds", value = 3"#.into(),
                r#"field = "x.y", value = 3"#.into(),
            ),
            (
                "gt",
                r#"field = "review.local_rounds", value = 0"#.into(),
                r#"field = "x.y", value = 0"#.into(),
            ),
            (
                "one_of",
                r#"field = "verdict.decision", values = ["yes"]"#.into(),
                r#"field = "x.y", values = ["yes"]"#.into(),
            ),
            (
                "eq",
                r#"field = "verdict.sha", value_from = "commit.sha""#.into(),
                r#"field = "verdict.sha", value_from = "x.y""#.into(),
            ),
            (
                "sha_same_commit",
                format!(r#"left = "verdict.sha", right = "commit.sha", {limits}"#),
                format!(r#"left = "verdict.sha", right = "x.y", {limits}"#),
            ),
            (
                "sha_same_commit",
                format!(r#"left = "verdict.sha", right = "commit.sha", {limits}"#),
                format!(r#"left = "x.y", right = "commit.sha", {limits}"#),
            ),
            (
                "plan_check_matches_lane",
                r#"reasons = ["no-code"]"#.into(),
                String::new(),
            ),
            (
                "event_before",
                r#"earlier = "quality_gate", later = "pr.opened""#.into(),
                String::new(),
            ),
        ] {
            gate(func, &good).unwrap_or_else(|e| panic!("{func}: {e}"));
            if !bad.is_empty() {
                let e = gate(func, &bad).unwrap_err().to_string();
                assert_eq!(
                    e, "gate a reads x.y, a fact the projection never sets",
                    "{func}"
                );
            }
        }
        // The paths the fixed-path fns read are the projection's too.
        for (_, path) in EVENTS {
            assert!(FACTS.contains(path), "{path}");
        }
    }

    #[test]
    fn schema_2_refuses_what_could_not_run() {
        let err = |from: &str, to: &str| load2(from, to).unwrap_err().to_string();
        assert_eq!(
            err("verdict.decision", "diff.code_lines"),
            "gate a reads diff.code_lines, a fact the projection never sets"
        );
        assert_eq!(
            err(
                r#"args = { field = "verdict.decision", value = "yes" }"#,
                r#"args = { field = "verdict.sha", value_from = "head.sha" }"#
            ),
            "gate a reads head.sha, a fact the projection never sets"
        );
        assert_eq!(
            err(r#"runner = "lens""#, r#"runner = "lense""#),
            "check review names unknown runner lense"
        );
        assert_eq!(
            err("review.md", "verdict.md"),
            "check review names prompt verdict.md, which this binary does not carry"
        );
        assert_eq!(
            err(r#"tokens_limit = "tokens""#, r#"tokens_limit = "cash""#),
            "runner lens: unknown limit cash"
        );
        assert_eq!(
            err("timeout = 900", "timeout = 0"),
            "runner lens: limit timeout is 0, not at least 1"
        );
        assert_eq!(
            err(r#"model = "opus""#, "model = \"opus\"\neffort = \"huge\""),
            r#"runner lens: effort huge is not one of ["low", "medium", "high", "xhigh", "max"]"#
        );
        assert_eq!(
            err(r#"cli = "codex""#, "cli = \"codex\"\neffort = \"high\""),
            "runner second: effort is a claude runner's"
        );
        assert!(matches!(
            load2(r#"cli = "claude""#, r#"cli = "cursor""#),
            Err(PipelineError::Toml(_))
        ));
        // Schema 1 hashes neither table, so it may not carry them.
        let e = load2("schema = 2", "schema = 1").unwrap_err();
        assert!(matches!(e, PipelineError::NeedsSchema2("runners")), "{e}");
        let checks_only = format!(
            "schema = 1\nid = \"t\"\n{}",
            &MINI2[MINI2.find("[checks").unwrap()..]
        );
        let e = Pipeline::load_with_prompts(&checks_only, PROMPTS).unwrap_err();
        assert!(matches!(e, PipelineError::NeedsSchema2("checks")), "{e}");
    }
}
