//! `review pr`: the current pipeline's review on a pull request's head,
//! with no lane. Its sessions get what a lane's do but what only a lane
//! has (a plan, cases, a smoke); all it writes is their usage.

use std::ffi::OsStr;
use std::path::Path;
use std::time::Instant;

use chaperone_core::child;
use chaperone_core::git;
use chaperone_core::ledger::{Actor, Evidence, Finding, Ledger};
use chaperone_core::pipeline::{self, Cli, Runner};
use chaperone_core::review::{self, Agents, Review};
use chaperone_core::usage::SPLIT;
use chaperone_core::verdict::Said;
use chaperone_core::work::pr_ref_ok;
use chaperone_graph::code_globs;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::checks::{
    CHECKOUT_TIMEOUT, Checkout, DIFF_BYTES, FORGE_TIMEOUT, agents, assets, code, harness_git,
    merge_base, real_base, refuse, required_lenses,
};
use crate::cli::Reviewer;
use crate::eval::{facts, spent};
use crate::output::{CliError, Outcome};
use crate::work::resolve_repo;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    title: String,
    body: String,
    head_ref_oid: String,
    base_ref_name: String,
    base_ref: Option<Target>,
    merge_commit: Option<Merge>,
    closing_issues_references: Nodes<Issue>,
}

#[derive(Deserialize)]
struct Target {
    target: Oid,
}

#[derive(Deserialize)]
struct Oid {
    oid: String,
}

#[derive(Deserialize)]
struct Merge {
    parents: Nodes<Oid>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct Issue {
    number: u64,
    title: String,
    body: String,
    repository: Repo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repo {
    name_with_owner: String,
}

impl Pull {
    fn read(slug: &str, n: &str) -> Result<Pull, CliError> {
        let (owner, name) = slug.split_once('/').unwrap_or_default();
        let query = format!(
            "query=query {{ repository(owner: {}, name: {}) {{ pullRequest(number: {n}) {{ \
             title body headRefOid baseRefName baseRef {{ target {{ oid }} }} \
             mergeCommit {{ parents(first: 1) {{ nodes {{ oid }} }} }} \
             closingIssuesReferences(first: 10) {{ nodes {{ \
             number title body repository {{ nameWithOwner }} }} }} }} }} }}",
            json!(owner),
            json!(name)
        );
        let args = ["api", "graphql", "-f", &query];
        let out = child::cli("gh", OsStr::new("gh"), &args, FORGE_TIMEOUT, "");
        let mut out: Value = serde_json::from_str(&out.map_err(CliError::Internal)?)
            .map_err(|e| CliError::Internal(format!("gh api graphql: {e}")))?;
        serde_json::from_value(out["data"]["repository"]["pullRequest"].take())
            .map_err(|e| CliError::Internal(format!("gh gave no pull request {slug}#{n}: {e}")))
    }

    /// The commit the change is measured against: on a merged one what its
    /// merge landed on, since the branch now holds the change itself.
    fn base(&self) -> Result<&str, CliError> {
        let merged = self.merge_commit.as_ref();
        merged
            .and_then(|m| m.parents.nodes.first())
            .or(self.base_ref.as_ref().map(|b| &b.target))
            .map(|c| c.oid.as_str())
            .ok_or_else(|| refuse(format!("its base branch {} is gone", self.base_ref_name)))
    }
}

pub fn run(
    ledger: &Ledger,
    db: &Path,
    pr: &str,
    reviewer: Option<Reviewer>,
    as_json: bool,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    let Some((slug, n)) = pr.split_once('#').filter(|_| pr_ref_ok(pr)) else {
        return Err(refuse(format!("the PR must be owner/repo#N, got {pr}")));
    };
    actor.check()?;
    let wt = std::env::current_dir().map_err(|e| CliError::Internal(e.to_string()))?;
    let here = resolve_repo(wt.display().to_string()).ok();
    if !here.is_some_and(|h| h.eq_ignore_ascii_case(slug)) {
        return Err(refuse(format!(
            "{} is no clone of {slug} (by its origin remote): run this in one",
            wt.display()
        )));
    }
    let args = ["rev-parse", "--show-toplevel"];
    let (root, _) = harness_git(&wt, &args, Instant::now() + FORGE_TIMEOUT)?;
    let wt = Path::new(root.trim_end_matches('\n'));
    let pull = Pull::read(slug, n)?;
    let (head, tip) = (pull.head_ref_oid.as_str(), pull.base()?);
    // The profile and `REVIEW.md` are read from the default branch.
    real_base(Some(slug), wt, None)?;
    let deadline = Instant::now() + CHECKOUT_TIMEOUT;
    let fetch = ["fetch", "-q", "--no-tags", "origin", head, tip];
    harness_git(wt, &fetch, deadline)?;
    let base = merge_base(wt, tip, head)?;
    let files = git::files_since(Path::new("git"), wt, &base, head, deadline, DIFF_BYTES)
        .map_err(refuse)?;
    if files.is_empty() {
        return Err(refuse(format!("{pr} changes nothing its base lacks")));
    }

    let pipeline = pipeline::current();
    let required = required_lenses(wt, &files)?;
    let required = review::required(pipeline, &required).map_err(refuse)?;
    let codex;
    let mut plan = review::plan(pipeline).map_err(refuse)?;
    let home = std::path::absolute(db).map_err(|e| CliError::Internal(e.to_string()))?;
    let checkouts = home.parent().unwrap_or(Path::new("/")).join("checkouts");
    let dir = checkouts.join(format!("pr-{}", std::process::id()));
    let checkout = Checkout::fresh(wt, dir, head, deadline)?;
    let text = format!("{}\n\n{}", pull.title, pull.body);
    let issues = pull.closing_issues_references.nodes.iter().map(|i| {
        let key = format!("{}#{}", i.repository.name_with_owner, i.number);
        (key, format!("{}\n\n{}", i.title, i.body))
    });
    let goal = review::pr_goal(pr, &text, &issues.collect::<Vec<_>>());
    let mut facts = facts((wt, &checkout.dir), base, head, files, goal)?;
    facts.cases = review::NO_LANE.into();
    if let Some(p) = code_globs(Path::new("git"), wt, deadline)? {
        facts.assets = assets(wt, &facts.files, &p.assets, &facts.base, head)?;
        let (_, (added, _), _) = code(&facts.files, &p.code, &p.not_code, &p.tests);
        let cap = review::cut_cap(pipeline).filter(|cap| added as i64 > *cap);
        facts.over_cap = cap.map(|cap| (added as i64, cap));
    }
    let (test_bar, notes) = (facts.test_bar.as_deref(), facts.notes.as_deref());
    plan.require(pipeline, &required, test_bar, notes);
    if let Some(Reviewer::Codex) = reviewer {
        codex = Runner {
            cli: Cli::Codex,
            model: None,
            effort: None,
            tools: Vec::new(),
            max_tokens: None,
            timeout_secs: plan.lenses[0].runner.timeout_secs,
            fallback: None,
        };
        for p in &mut plan.lenses {
            (p.runner, p.fallback) = (&codex, None);
        }
    }

    let started = agents(Some(ledger), plan.sessions(facts.code_lines))?;
    let review = review::run(
        &plan.lenses,
        plan.disputes.is_some(),
        !plan.recheck_findings,
        &Agents::of(&started),
        &checkout.dir,
        &facts,
        &Evidence::beside(db),
    )
    .map_err(|e| CliError::Internal(e.to_string()))?;
    for l in &review.lenses {
        review::pr_usage(ledger, actor, pr, l)??;
    }
    for l in &review.lenses {
        if let Err(why) = &l.outcome {
            return Err(CliError::Internal(format!(
                "the {} session did not run, so {pr} has no review: {why} (its answer: \
                 `chaperone evidence show {}`)",
                l.lens, l.answer_ref
            )));
        }
    }
    let Some(said) = &review.said else {
        return Err(CliError::Internal(format!(
            "pipeline {}'s review gives no decision",
            pipeline.id
        )));
    };
    let out = shown(pr, &pull.title, (&facts.base, head), &review, said);
    Ok(match as_json {
        true => Outcome::One(out),
        false => Outcome::Lines(text_of(&out, &review, said)),
    })
}

fn shown(pr: &str, title: &str, (base, head): (&str, &str), review: &Review, said: &Said) -> Value {
    let pipeline = pipeline::current();
    let sessions = review.lenses.iter().map(|l| {
        json!({"lens": l.lens, "cli": l.cli, "model": l.model, "version": l.version,
            "prompt_ref": l.prompt_ref, "answer_ref": l.answer_ref, "elapsed_ms": l.elapsed_ms,
            "tokens": spent([l])})
    });
    json!({
        "pr": pr,
        "title": title,
        "base": base,
        "head": head,
        "pipeline": {"id": pipeline.id, "hash": pipeline.hash},
        "decision": said.decision,
        "why": said.why,
        "proven": said.proven,
        "not_proven": said.not_proven,
        "would_meet": said.would_meet,
        "findings": review.found().collect::<Vec<_>>(),
        "diff_cut": review.diff_cut,
        "sessions": sessions.collect::<Vec<_>>(),
        "tokens": spent(&review.lenses),
    })
}

fn text_of(out: &Value, review: &Review, said: &Said) -> Vec<String> {
    let str = |k: &str| out[k].as_str().unwrap_or_default();
    let by = review.lenses.iter().map(|l| {
        let cli = json!(l.cli);
        let model = l.model.as_deref().or(cli.as_str()).unwrap_or_default();
        format!("{} on {model}", l.lens)
    });
    let mut lines = vec![
        format!("{} {}", str("pr"), str("title")),
        format!("head: {}", str("head")),
        format!(
            "reviewed by: {} ({})",
            by.collect::<Vec<_>>().join(", "),
            pipeline::current().id
        ),
        format!("decision: {}", said.decision),
        format!("why: {}", said.why),
    ];
    let found: Vec<&Finding> = review.found().collect();
    lines.push(format!("\nfindings: {}", found.len()));
    for (i, f) in found.iter().enumerate() {
        let at = match f.rest["line"].as_u64() {
            Some(line) => format!("{}:{line}", f.path.as_deref().unwrap_or_default()),
            None => f.path.clone().unwrap_or_default(),
        };
        lines.push(format!("\n{}. {}: {} ({at})", i + 1, f.severity, f.title));
        lines.push(f.body.clone());
    }
    for (name, items) in [
        ("proven", &said.proven),
        ("not proven", &said.not_proven),
        ("a user would meet", &said.would_meet),
    ] {
        if !items.is_empty() {
            lines.push(format!("\n{name}:"));
            lines.extend(items.iter().map(|i| format!("- {i}")));
        }
    }
    let count = |k: &&str| match out["tokens"][*k].as_i64() {
        Some(n) => format!("{n} {}", k.replace('_', " ")),
        None => format!("unknown {}", k.replace('_', " ")),
    };
    let tokens: Vec<_> = SPLIT.iter().map(count).collect();
    lines.push(format!("\ntokens: {}", tokens.join(", ")));
    // A PR's words reach the terminal: none may move its cursor.
    let plain = |c: &char| !c.is_control() || *c == '\n' || *c == '\t';
    let plain = |l: String| l.chars().filter(plain).collect();
    lines.into_iter().map(plain).collect()
}
