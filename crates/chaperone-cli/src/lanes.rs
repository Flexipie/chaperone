//! `chaperone lanes`: every lane's row from the ledger, and with `--live`
//! one `herdr agent list` and one GitHub GraphQL query per repo
//! (cli-contract.md, `lanes`).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use chaperone_core::child;
use chaperone_core::ledger::Ledger;
use chaperone_core::work::{LaneRow, pr_ref_ok, repo_refusal, repo_slug_ok};
use serde_json::{Map, Value, json};

use crate::machines::Machines;
use crate::output::{CliError, Meta, Outcome};

/// How long the herdr call and each GitHub query may take; they run at once.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Lane states in the order rows are sorted.
const ORDER: &[&str] = &[
    "needs you",
    "ready",
    "in review",
    "working",
    "queued",
    "done",
];

/// Review bots whose threads are not a person's, as daisy's
/// `opened_by_person` has them.
const BOTS: &[&str] = &[
    "chatgpt-codex-connector",
    "coderabbitai",
    "copilot-pull-request-reviewer",
    "copilot-swe-agent",
    "cursor",
    "dependabot",
    "expo",
    "github-actions",
    "greptile-apps",
    "linear",
    "linear-code",
    "naiss-release",
    "netlify",
    "renovate",
    "sonarqubecloud",
    "sourcery-ai",
    "supabase",
    "vercel",
];

/// Comment markers of bots and of daisy's own findings.
const BOT_MARKERS: &[&str] = &[
    "<!-- daisy:finding",
    "<!-- goblin:",
    "<!-- bob:",
    "<!-- codex-pull-request-review-summary",
    "<!-- linear-linkback",
    "[vc]: #",
];

const PR_FIELDS: &str = "number state mergedAt isDraft mergeable headRefOid
  commits(last: 1) { nodes { commit { statusCheckRollup { contexts(first: 100) { nodes {
    __typename ... on CheckRun { name status conclusion } ... on StatusContext { context state } } } } } } }
  reviewThreads(first: 100) { nodes { isResolved
    comments(first: 1) { nodes { author { __typename login } body } } } }";

/// A read's answer, and what failed in it when it is partial.
type Read = Result<(Value, Option<String>), String>;

pub fn run(
    ledger: &Ledger,
    machines: &Machines,
    all: bool,
    repo: Option<&str>,
    live: bool,
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    in_repo(repo)?;
    let mut args = vec!["lanes"];
    args.extend(all.then_some("--all"));
    args.extend(live.then_some("--live"));
    let others = machines.ask((if all { "lanes-all" } else { "lanes" }, &args), live);
    let lanes = ledger.lanes(&ledger.now()?, all, repo)?;
    let not_asked = || (Value::Null, json!({ "status": "not_asked" }));
    let ((agents, herdr), (github, gh)) = if live {
        thread::scope(|s| {
            let agents = s.spawn(herdr_agents);
            let github = freshness(github(&lanes));
            let agents = agents.join().unwrap_or(Err("herdr read failed".into()));
            (freshness(agents), github)
        })
    } else {
        (not_asked(), not_asked())
    };
    let agents = agents.as_array().map(Vec::as_slice);
    let mut rows = rows(ledger, &lanes, agents, &github)?;
    let read = machines.add(&mut rows, others);
    // The others are asked for every repo, so what is kept answers any `--repo`.
    rows.retain(|r| {
        let of = r["repo"].as_str().unwrap_or_default();
        repo.is_none_or(|repo| of.eq_ignore_ascii_case(repo))
    });
    let mut freshness = json!({ "github": gh, "herdr": herdr });
    if let Some(read) = read {
        freshness["machines"] = read;
    }
    meta.source_freshness = Some(freshness);
    sort(&mut rows);
    crate::work::items(rows)
}

/// The printed rows of this ledger's `lanes`.
pub fn rows(
    ledger: &Ledger,
    lanes: &[LaneRow],
    agents: Option<&[Value]>,
    github: &Value,
) -> Result<Vec<Value>, CliError> {
    let spent = ledger.usage_open()?;
    let mut rows: Vec<Value> = lanes.iter().map(|l| row(l, agents, github)).collect();
    for row in &mut rows {
        let of = row["work_id"].as_i64().and_then(|id| spent.get(&id));
        row["model"] = json!(of.and_then(|u| u.model.as_deref()));
        row["tokens"] = json!(of.and_then(|u| u.tokens));
    }
    Ok(rows)
}

pub fn sort(rows: &mut [Value]) {
    rows.sort_by_cached_key(|r| {
        let at = ORDER.iter().position(|o| r["lane"] == *o);
        (at, r["key"].as_str().unwrap_or_default().to_string())
    });
}

/// `--repo` is a whole `owner/name`: a typo is refused, never an empty list.
pub fn in_repo(repo: Option<&str>) -> Result<(), CliError> {
    match repo {
        Some(r) if !repo_slug_ok(r) => Err(repo_refusal(r).into()),
        _ => Ok(()),
    }
}

/// A read's answer (null when it failed) and its `source_freshness` entry.
fn freshness(read: Read) -> (Value, Value) {
    match read {
        Ok((v, None)) => (v, json!({ "status": "fresh" })),
        Ok((v, Some(error))) => (v, json!({ "status": "error", "error": error })),
        Err(error) => (Value::Null, json!({ "status": "error", "error": error })),
    }
}

pub(crate) fn herdr_agents() -> Read {
    let args = ["agent", "list"];
    let out = child::cli("herdr", OsStr::new("herdr"), &args, READ_TIMEOUT, "")?;
    let v: Value = serde_json::from_str(&out).map_err(|e| format!("herdr agent list: {e}"))?;
    match &v["result"]["agents"] {
        Value::Array(_) => Ok((v["result"]["agents"].clone(), None)),
        _ => Err("herdr agent list: no agents in its answer".into()),
    }
}

/// What each lane [`asks`], one GraphQL query per repo, all at once. What a repo answered is kept when
/// another's read fails.
fn github(lanes: &[LaneRow]) -> Read {
    let mut queries: BTreeMap<String, String> = BTreeMap::new();
    for (alias, what, r) in lanes.iter().flat_map(asks) {
        let Some((repo, n)) = r.rsplit_once('#') else {
            continue;
        };
        let (owner, name) = repo.split_once('/').unwrap_or_default();
        let fields = if what == "issue" { "state" } else { PR_FIELDS };
        *queries.entry(repo.to_lowercase()).or_default() += &format!(
            "{alias}: repository(owner: {}, name: {}) {{ {what}(number: {n}) {{ {fields} }} }}\n",
            json!(owner),
            json!(name),
        );
    }
    let (mut data, mut errors) = (Map::new(), Vec::new());
    thread::scope(|s| {
        let reads: Vec<_> = queries
            .iter()
            .map(|(repo, query)| (repo, s.spawn(move || graphql(query))))
            .collect();
        for (repo, read) in reads {
            let error = match read.join().unwrap_or(Err("the read failed".into())) {
                Ok((Value::Object(found), error)) => {
                    data.extend(found);
                    error
                }
                Ok((_, error)) => error,
                Err(error) => Some(error),
            };
            errors.extend(error.map(|e| format!("{repo}: {e}")));
        }
    });
    let error = (!errors.is_empty()).then(|| errors.join("; "));
    Ok((data.into(), error))
}

/// What to ask GitHub about a lane not done: the query alias, the field and
/// the `owner/repo#N` of its PR, unless the ledger has its merge, and of its
/// issue.
fn asks(l: &LaneRow) -> impl Iterator<Item = (String, &'static str, &str)> {
    let w = &l.item;
    let pr = w.pr_ref.as_deref().filter(|_| l.merged_at.is_none());
    let issue = w.source_id.as_deref().filter(|_| w.source == "github");
    [("p", "pullRequest", pr), ("i", "issue", issue)]
        .into_iter()
        .filter(|_| w.status != "done")
        .filter_map(move |(alias, what, r)| {
            let r = r.filter(|r| pr_ref_ok(r))?;
            Some((format!("{alias}{}", w.id), what, r))
        })
}

/// GitHub answers the rest when one PR or issue is not found, so the
/// answer's `data` is kept even when gh exits non-zero.
fn graphql(query: &str) -> Read {
    let mut cmd = Command::new("gh");
    cmd.args([
        "api",
        "graphql",
        "-f",
        &format!("query=query {{\n{query}}}"),
    ]);
    let out =
        child::run(&mut cmd, Instant::now() + READ_TIMEOUT, 16 << 20).map_err(|e| match e {
            child::Failed::Spawn(e) => format!("gh did not start: {e}"),
            child::Failed::TimedOut => {
                format!("gh api graphql: no answer in {}s", READ_TIMEOUT.as_secs())
            }
            child::Failed::Wait(e) => format!("gh api graphql: {e}"),
        })?;
    let err = String::from_utf8_lossy(&out.err).trim().to_string();
    let v: Value = serde_json::from_slice(&out.out).unwrap_or_default();
    match (v["data"].is_object(), out.status.success()) {
        (true, true) => Ok((v["data"].clone(), None)),
        (true, false) => Ok((v["data"].clone(), Some(format!("gh api graphql: {err}")))),
        (false, _) => Err(format!("gh api graphql: {err}")),
    }
}

/// A lane's name as spawn makes it: the key lowercased, `<repo>-<N>` for
/// `owner/repo#N`, other characters as `-`, at most 40.
fn lane_name(key: &str) -> String {
    let key = match key.split_once('/') {
        Some((_, rest)) if rest.contains('#') => rest.replacen('#', "-", 1),
        _ => key.to_string(),
    };
    let mut name = String::new();
    for c in key.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            name.push(c);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    name.chars().take(40).collect()
}

/// `agents` is None when herdr was not asked or did not answer.
fn row(l: &LaneRow, agents: Option<&[Value]>, github: &Value) -> Value {
    let (w, board) = (&l.item, l.board.as_ref());
    let key = w.source_id.clone().unwrap_or_default();
    let name = lane_name(&key);
    let in_workspace =
        |a: &&Value| w.session.is_some() && a["workspace_id"].as_str() == w.session.as_deref();
    let by_name = |a: &&Value| !name.is_empty() && a["name"] == name.as_str();
    let mut missing: Vec<&str> = Vec::new();
    if asks(l).any(|(alias, what, _)| github[alias][what].is_null()) {
        missing.push("github");
    }
    if agents.is_none() && w.status != "done" {
        missing.push("herdr");
    }
    let running = agents.unwrap_or_default();
    let found = (running.iter().find(by_name)).or_else(|| running.iter().find(in_workspace));
    let agent = found.and_then(|a| a["agent_status"].as_str());
    let pr = &github[format!("p{}", w.id)]["pullRequest"];
    let pr_state = match (&w.pr_ref, w.status.as_str()) {
        (None, _) => None,
        (Some(_), "done") => l.merged_at.as_ref().map(|_| "MERGED"),
        (Some(_), _) => (pr["state"].as_str())
            .or(l.merged_at.as_ref().map(|_| "MERGED"))
            .or(Some("UNKNOWN")),
    };
    let open = matches!(pr_state, Some("OPEN" | "UNKNOWN"));
    let checks = pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let state = |c: &Value| {
        c["conclusion"]
            .as_str()
            .or(c["state"].as_str())
            .unwrap_or("")
            .to_string()
    };
    let pending = |c: &&Value| {
        c["status"].as_str().is_some_and(|s| s != "COMPLETED")
            || matches!(c["state"].as_str(), Some("PENDING" | "EXPECTED"))
    };
    let failed = [
        "FAILURE",
        "ERROR",
        "TIMED_OUT",
        "CANCELLED",
        "ACTION_REQUIRED",
    ];
    let ci = if checks.is_empty() {
        None
    } else if checks.iter().any(|c| failed.contains(&state(c).as_str())) {
        Some("fail")
    } else if checks.iter().any(|c| pending(&c)) {
        Some("pending")
    } else {
        Some("pass")
    };
    let mut pending_reviews: Vec<&str> = (checks.iter().filter(pending))
        .filter_map(|c| c["name"].as_str().or(c["context"].as_str()))
        .filter(|n| {
            ["greptile", "codex", "daisy"]
                .iter()
                .any(|b| n.to_lowercase().contains(b))
        })
        .collect();
    pending_reviews.sort_unstable();
    pending_reviews.dedup();
    let (open_threads, people) = match pr["reviewThreads"]["nodes"].as_array() {
        Some(threads) if pr_state == Some("OPEN") => {
            let unresolved: Vec<&Value> = (threads.iter())
                .filter(|t| t["isResolved"] == false)
                .map(|t| &t["comments"]["nodes"][0])
                .collect();
            let people = unresolved.iter().filter(|c| by_person(c)).count();
            (Some(unresolved.len()), Some(people))
        }
        _ => (None, None),
    };
    let has_handoff = board.map(|b| b.handoff.is_some());
    let (q, next) = (l.progress.quiet_h, w.next_action.as_deref().unwrap_or(""));
    let working = agent == Some("working");
    let quiet = q >= 3;
    let unseen = if agents.is_some() {
        "gone"
    } else {
        "not checked"
    };
    let seen = || format!("agent {}, no update for {q}h", agent.unwrap_or(unseen));
    let daisy_pending: Vec<&str> = (pending_reviews.iter().copied())
        .filter(|n| n.to_lowercase().contains("daisy"))
        .collect();
    let (lane, why): (&str, String) = if pr_state == Some("MERGED") {
        ("done", "merged".into())
    } else if pr_state == Some("CLOSED") {
        ("done", "PR closed".into())
    } else if w.status == "done" {
        ("done", String::new())
    } else if w.status == "blocked" {
        (
            "needs you",
            w.blocker.clone().unwrap_or_else(|| "blocked".into()),
        )
    } else if w.status == "queued" {
        ("queued", String::new())
    } else if matches!(w.status.as_str(), "claimed" | "active") {
        if w.lease_state == "expired" {
            ("needs you", format!("lease expired, no update for {q}h"))
        } else if working && quiet {
            ("working", format!("no update for {q}h"))
        } else if working && open && has_handoff == Some(false) {
            ("working", "PR open, no handoff yet".into())
        } else if working {
            ("working", String::new())
        } else if quiet {
            ("needs you", format!("stalled: {}", seen()))
        } else if let Some(a) = agent {
            (
                "needs you",
                format!(
                    "agent {a}, waiting on: {}",
                    w.next_action.as_deref().unwrap_or("?")
                ),
            )
        } else if agents.is_some() {
            ("needs you", "no agent running".into())
        } else if let Some(rest) = next.strip_prefix("needs you") {
            ("needs you", asked(rest))
        } else {
            ("working", String::new())
        }
    } else if next.starts_with("reviewing") && !working && quiet {
        ("needs you", format!("stalled after PR open: {}", seen()))
    } else if working {
        ("working", "agent still busy on the PR".into())
    } else if open && pr["mergeable"] == "CONFLICTING" {
        ("needs you", "merge conflicts".into())
    } else if let Some(rest) = next.strip_prefix("needs you") {
        ("needs you", asked(rest))
    } else if !open {
        ("in review", "no open PR".into())
    } else if let Some(b) = board.filter(|b| b.ready_override.is_some()) {
        let lane = if b.ready { "ready" } else { "in review" };
        (lane, b.ready_reason.clone())
    } else if board.is_none() {
        ("in review", "not on the board".into())
    } else if has_handoff == Some(false) {
        ("in review", "PR open, no handoff".into())
    } else if let Some(b) = board.filter(|b| !b.ready) {
        ("in review", b.ready_reason.clone())
    } else if let Some(n) = people.filter(|n| *n > 0) {
        (
            "in review",
            format!(
                "{n} open thread{} from people",
                if n > 1 { "s" } else { "" }
            ),
        )
    } else if !daisy_pending.is_empty() {
        ("in review", format!("{} pending", daisy_pending.join(", ")))
    } else {
        ("ready", String::new())
    };
    let issue = &github[format!("i{}", w.id)]["issue"]["state"];
    json!({
        "key": key, "title": w.title, "work_id": w.id, "status": w.status, "lane": lane, "why": why,
        "repo": w.repo_slug, "pane": found.map(|a| &a["pane_id"]),
        "agent": agent, "account": w.account, "workspace": w.session, "branch": w.branch, "pr": w.pr_ref,
        "pr_state": pr_state,
        "merged_at": pr["mergedAt"].as_str().or(l.merged_at.as_deref()),
        "draft": pr["isDraft"], "mergeable": pr["mergeable"], "ci": ci, "head_sha": pr["headRefOid"],
        "open_threads": open_threads, "people_threads": people, "pending_reviews": pending_reviews,
        "has_handoff": has_handoff, "handoff": board.and_then(|b| b.handoff.as_ref()),
        "ready_reason": board.map(|b| &b.ready_reason), "quiet_h": q, "source": w.source,
        "tracker_state": issue.as_str().map(str::to_lowercase), "next_action": w.next_action,
        "step": l.progress.step, "review_round": l.progress.review_round,
        "last_activity_at": l.progress.last_activity_at, "missing": missing,
        "blocker": w.blocker.as_ref().filter(|_| w.status == "blocked"), "updated_at": w.updated_at,
    })
}

/// What follows `needs you` in a next action.
fn asked(rest: &str) -> String {
    rest.trim_start_matches(':').trim_start().to_string()
}

/// A review thread's first comment was written by a person: not a bot
/// account, not a known review bot, no bot or daisy marker.
fn by_person(c: &Value) -> bool {
    let login = c["author"]["login"].as_str().unwrap_or("").to_lowercase();
    let body = c["body"].as_str().unwrap_or("");
    c["author"]["__typename"] != "Bot"
        && !login.ends_with("[bot]")
        && !BOTS.contains(&login.as_str())
        && !BOT_MARKERS.iter().any(|m| body.contains(m))
}
