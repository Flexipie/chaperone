use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use chaperone_core::child;
use chaperone_core::github;
use chaperone_core::ledger::Ledger;
use chaperone_core::merge;
use chaperone_core::tidy;
use chaperone_core::work::{
    CARD, GITHUB, LaneRow, Mark, MergePage, Point, QUIET_MINS, WAITS_FOR_CI, pr_ref_ok,
    repo_refusal, repo_slug_ok,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::captured;
use crate::holds;
use crate::inbox;
use crate::machines::{ALL_LANES, LANES, Machines, unread};
use crate::output::{CliError, Meta, Outcome, write_text};
use crate::quiet::{Idle, Watch};
use crate::suites;
use crate::tui::age;

/// How long each GitHub query may take; they run at once.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
pub const SHARED_SECS: u64 = 60;
const QUEUE_PAGES: usize = 5;
pub const MERGING: &str = "merging";

/// Lane states in the order rows are sorted.
const ORDER: &[&str] = &[
    "needs you",
    "quiet",
    "ready",
    MERGING,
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
  commits(last: 1) { nodes { commit { statusCheckRollup { contexts(first: 100) { totalCount nodes {
    __typename ... on CheckRun { name status conclusion steps(first: 1) { totalCount }
      checkSuite { workflowRun { databaseId } } }
    ... on StatusContext { context state } } } } } } }
  reviewThreads(first: 100) { totalCount nodes { isResolved
    comments(first: 1) { nodes { author { __typename login } body path diffHunk } } } }";

/// GitHub answers these at no more points than the PR alone.
pub const MERGE_QUEUE: &str = "state mergeQueueEntry { position state }
  timelineItems(last: 1, itemTypes: [ADDED_TO_MERGE_QUEUE_EVENT, REMOVED_FROM_MERGE_QUEUE_EVENT]) {
    nodes { ... on RemovedFromMergeQueueEvent { createdAt reason } } }";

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
            let github = github(&lanes);
            let agents = agents.join().unwrap_or(Err("herdr read failed".into()));
            (freshness(agents), github)
        })
    } else {
        (not_asked(), not_asked())
    };
    let agents = agents.as_array().map(Vec::as_slice);
    let mut rows = rows(ledger, &lanes, agents, &github)?;
    let asks = ledger.open_questions(None)?;
    for (row, lane) in rows.iter_mut().zip(&lanes) {
        inbox::tell_lane(ledger, lane, &asks, row)?;
        let of_lane = asks.iter().filter(|q| q.work_id == Some(lane.item.id));
        row["asks"] = json!(of_lane.collect::<Vec<_>>());
    }
    let read = machines.add(&mut rows, others);
    inbox::mark_older(&mut rows);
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
        let [new, cached, total] = of.map_or([None; 3], |u| u.tokens);
        row["tokens"] = json!(new);
        row["new_tokens"] = json!(new);
        row["cache_read_tokens"] = json!(cached);
        row["total_tokens"] = json!(total);
    }
    let (holds, watch) = (holds::on(ledger)?, Watch::new(ledger, agents)?);
    for (row, l) in rows.iter_mut().zip(lanes) {
        let w = &l.item;
        let on_mac = suites::of_ready(ledger, l)?;
        row["suites"] = json!(on_mac);
        let said = suites::said(ledger, w.id, w.repo_slug.as_deref(), &on_mac)?;
        let why = row["why"].as_str().unwrap_or_default();
        let to_merge = row["lane"] == "ready" || why.starts_with("review and merge");
        if let Some((state, why)) = said.filter(|_| l.refused.is_none() && to_merge) {
            row["lane"] = json!("in review");
            row["why"] = json!(format!("{state}: {why}"));
        }
        if let Some(at) = suites::captures_said(ledger, w)? {
            let why = row["why"].as_str().filter(|why| !why.is_empty());
            row["why"] = json!(why.map_or(at.clone(), |why| format!("{why}; {at}")));
        }
        let gone = agents.is_some() && row["agent"].is_null();
        let asks = w.next_action.as_deref().unwrap_or_default();
        let waits = matches!(w.status.as_str(), "claimed" | "active") && w.lease_state == "active";
        let held = holds.iter().find(|h| h.work == Some(w.id));
        if let Some(h) = held.filter(|_| waits && !gone && !asks.starts_with("needs you")) {
            row["lane"] = json!("working");
            row["why"] = json!(format!("stopped until its account has room: {}", h.why));
        }
        let idle = watch
            .idle(ledger, l, QUIET_MINS)?
            .filter(|_| row["lane"] != "done");
        (row["quiet_since"], row["waits_for"]) = (Value::Null, Value::Null);
        match idle {
            Some(Idle::Quiet(quiet)) => {
                row["lane"] = json!("quiet");
                row["why"] = json!(quiet.why);
                row["quiet_since"] = json!(quiet.since);
            }
            Some(Idle::Waits(what)) => {
                row["lane"] = json!("working");
                row["why"] = json!(format!("waits for {what}"));
                row["waits_for"] = json!(what);
            }
            None => {}
        }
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
    merge::agents(OsStr::new("herdr")).map(|agents| (agents, None))
}

/// What each lane [`asks`], one GraphQL query per repo, all at once. What a repo answered is kept when
/// another's read fails.
fn github(lanes: &[LaneRow]) -> (Value, Value) {
    let pr = format!("{PR_FIELDS} {MERGE_QUEUE}");
    let asks = lanes.iter().flat_map(asks).map(|(alias, what, r)| {
        let fields = if what == "issue" { "state" } else { &pr };
        (alias, what, r, fields)
    });
    let (data, errors, age) = by_repo(asks, SHARED_SECS);
    let errors: Vec<_> = errors.iter().map(|(r, e)| format!("{r}: {e}")).collect();
    let error = (!errors.is_empty()).then(|| errors.join("; "));
    let (data, mut fresh) = freshness(Ok((data.into(), error)));
    if age > 0 {
        fresh["age_secs"] = json!(age);
    }
    (data, fresh)
}

pub fn pulls(
    prs: &[String],
    fields: &str,
    max_age: u64,
) -> BTreeMap<String, Result<Value, String>> {
    let asks = prs.iter().enumerate();
    let asks = asks.map(|(i, r)| (format!("p{i}"), "pullRequest", r.as_str(), fields));
    let (mut data, errors, _) = by_repo(asks, max_age);
    let mut read = |(i, pr): (usize, &String)| {
        let found = data.get_mut(&format!("p{i}"));
        let found = found.map_or(Value::Null, |repo| repo["pullRequest"].take());
        let repo = pr.rsplit_once('#').map_or("", |(repo, _)| repo);
        let why = errors.get(&repo.to_lowercase()).map(String::as_str);
        let why = why.unwrap_or("not in GitHub's answer");
        let found = Some(found).filter(|v| !v.is_null());
        (
            pr.clone(),
            found.ok_or_else(|| format!("gh gave no {pr}: {why}")),
        )
    };
    prs.iter().enumerate().map(&mut read).collect()
}

fn by_repo<'a>(
    asks: impl Iterator<Item = (String, &'a str, &'a str, &'a str)>,
    max_age: u64,
) -> (Map<String, Value>, BTreeMap<String, String>, u64) {
    let mut queries: BTreeMap<String, String> = BTreeMap::new();
    for (alias, what, r, fields) in asks {
        let Some((repo, n)) = r.rsplit_once('#') else {
            continue;
        };
        let (owner, name) = repo.split_once('/').unwrap_or_default();
        *queries.entry(repo.to_lowercase()).or_default() += &format!(
            "{alias}: repository(owner: {}, name: {}) {{ {what}(number: {n}) {{ {fields} }} }}\n",
            json!(owner),
            json!(name),
        );
    }
    let (mut data, mut errors, mut oldest) = (Map::new(), BTreeMap::new(), 0);
    thread::scope(|s| {
        let reads: Vec<_> = queries
            .iter()
            .map(|(repo, query)| (repo, s.spawn(move || shared(query, max_age))))
            .collect();
        for (repo, read) in reads {
            let error = match read.join().unwrap_or(Err("the read failed".into())) {
                Ok(((Value::Object(found), error), age)) => {
                    data.extend(found);
                    oldest = oldest.max(age);
                    error
                }
                Ok(((_, error), _)) => error,
                Err(error) => Some(error),
            };
            errors.extend(error.map(|e| (repo.clone(), e)));
        }
    });
    (data, errors, oldest)
}

fn shared(query: &str, max_age: u64) -> Result<((Value, Option<String>), u64), String> {
    if max_age == 0 {
        return Ok((graphql(query)?, 0));
    }
    if let Some((data, age)) = github::shared(query, max_age) {
        return Ok(((data, None), age));
    }
    let read = graphql(query)?;
    if read.1.is_none() {
        github::share(query, &read.0, max_age);
    }
    Ok((read, 0))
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
/// `owner/repo#N`, other characters as `-`. One herdr refuses (it takes
/// `[a-z][a-z0-9_-]{0,31}`) is cut, with a hash of the whole in its place.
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
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    if name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(safe)
    {
        return name;
    }
    let (start, hash) = (&name[..name.len().min(18)], Sha256::digest(&name));
    let hash: String = hash[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("lane-{}-{hash}", start.replace('.', "-"))
}

/// `agents` is None when herdr was not asked or did not answer.
fn row(l: &LaneRow, agents: Option<&[Value]>, github: &Value) -> Value {
    let (w, board) = (&l.item, l.board.as_ref());
    let key = w.source_id.clone().unwrap_or_default();
    let name = lane_name(&key);
    let in_workspace =
        |a: &&Value| w.session.is_some() && a["workspace_id"].as_str() == w.session.as_deref();
    // One claimed before the rule changed has the name of its claim.
    let names = [w.agent.as_deref(), Some(&name)];
    let by_name = |a: &&Value| a["name"].is_string() && names.contains(&a["name"].as_str());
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
    let pending = |c: &&Value| check_state(c) == "pending";
    let states: Vec<_> = checks.iter().map(check_state).collect();
    let ci = ["fail", "pending", "pass"].into_iter();
    let ci = ci.into_iter().find(|s| states.contains(s));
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
    let asks_owner = next.starts_with("needs you") || agent == Some("blocked");
    let checking = (l.progress.running_check.as_ref()).filter(|_| !asks_owner);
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
    } else if let Some(check) = checking {
        ("working", format!("its {check} is running"))
    } else if l.progress.step == WAITS_FOR_CI && !asks_owner {
        ("working", WAITS_FOR_CI.into())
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
    } else if let Some(why) = &l.refused {
        ("needs you", why.clone())
    } else if let Some(found) = merge_queue(l, pr).filter(|(lane, _)| *lane == MERGING || !working)
    {
        found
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
        "started_at": l.started_at, "merged_at": pr["mergedAt"].as_str().or(l.merged_at.as_deref()),
        "draft": pr["isDraft"], "mergeable": pr["mergeable"], "ci": ci, "head_sha": pr["headRefOid"],
        "open_threads": open_threads, "people_threads": people, "pending_reviews": pending_reviews,
        "has_handoff": has_handoff, "handoff": board.and_then(|b| b.handoff.as_ref()),
        "ready_reason": board.map(|b| &b.ready_reason), "quiet_h": q, "source": w.source,
        "tracker_state": issue.as_str().map(str::to_lowercase), "next_action": w.next_action, "full_send": l.full_send,
        "step": l.progress.step, "review_round": l.progress.review_round,
        "last_activity_at": l.progress.last_activity_at, "missing": missing,
        "running_check": l.progress.running_check,
        "blocker": w.blocker.as_ref().filter(|_| w.status == "blocked"), "updated_at": w.updated_at,
    })
}

pub fn merge_queue(l: &LaneRow, pr: &Value) -> Option<(&'static str, String)> {
    if pr["state"] != "OPEN" {
        return None;
    }
    let entry = &pr["mergeQueueEntry"];
    if entry.is_object() {
        let (at, state) = (&entry["position"], entry_state(entry));
        return Some((
            MERGING,
            format!("position {at} in the merge queue, {state}"),
        ));
    }
    let removed = &pr["timelineItems"]["nodes"][0];
    let at = removed["createdAt"].as_str()?;
    let handoff = l.board.as_ref().and_then(|b| b.handoff.as_ref());
    if handoff.is_some_and(|h| h.created_at.as_str() > at) {
        return None;
    }
    let reason = removed["reason"].as_str().unwrap_or("no reason given");
    let reason = one_line(&reason.replace('_', " "));
    Some((
        "needs you",
        format!("thrown out of the merge queue: {reason}"),
    ))
}

fn entry_state(entry: &Value) -> &str {
    match entry["state"].as_str().unwrap_or("unknown") {
        "QUEUED" => "waiting",
        "AWAITING_CHECKS" => "checks running",
        "MERGEABLE" | "LOCKED" => "about to merge",
        "UNMERGEABLE" => "failing",
        other => other,
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn merge_queues(
    ledger: &Ledger,
    machines: &Machines,
    all: bool,
    repo: Option<&str>,
    text: bool,
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    in_repo(repo)?;
    let others = machines.ask(if all { ALL_LANES } else { LANES }, false);
    let own = ledger.lanes(&ledger.now()?, all, None)?;
    let own = own.iter().map(|l| &l.item);
    let mut lanes: Vec<Value> = own
        .map(
            |w| json!({ "key": w.source_id, "work_id": w.id, "repo": w.repo_slug, "pr": w.pr_ref }),
        )
        .collect();
    let there = machines.add(&mut lanes, others);
    let of_lanes = lanes.iter().filter_map(|l| l["repo"].as_str());
    let repos: BTreeMap<String, &str> = match repo {
        Some(repo) => BTreeMap::from([(repo.to_lowercase(), repo)]),
        None => (of_lanes.filter(|r| repo_slug_ok(r)))
            .map(|r| (r.to_lowercase(), r))
            .collect(),
    };
    let reads: Vec<_> = thread::scope(|s| {
        let reads: Vec<_> = (repos.values())
            .map(|repo| (*repo, s.spawn(|| read_queue(repo))))
            .collect();
        let read =
            |r: thread::ScopedJoinHandle<_>| r.join().unwrap_or(Err("the read failed".into()));
        reads.into_iter().map(|(repo, r)| (repo, read(r))).collect()
    });
    let (mut rows, mut fresh, mut lines) = (Vec::new(), json!({}), Vec::new());
    for (repo, read) in reads {
        let (queue, age_secs) = match read {
            Ok((Value::Null, _)) => continue,
            Ok(read) => read,
            Err(error) => {
                lines.push(format!("not read  {repo}  {}", one_line(&error)));
                fresh[repo] = json!({ "status": "error", "error": error });
                continue;
            }
        };
        let cut = part(&queue);
        let entries = queue["nodes"].as_array().into_iter().flatten();
        let entries: Vec<_> = entries.map(|e| entry_row(repo, e, &lanes)).collect();
        lines.push(format!(
            "{repo}  {} in the merge queue",
            queue["totalCount"]
        ));
        lines.extend(entries.iter().map(entry_line));
        lines.extend(cut.clone());
        fresh[repo] = json!({ "status": "fresh", "age_secs": age_secs, "cut": cut });
        rows.extend(entries);
    }
    if lines.is_empty() {
        lines.push("no merge queue in these repos".into());
    }
    for (name, read) in there.iter().flat_map(Value::as_object).flatten() {
        lines.extend(unread(read).map(|why| format!("not read  the lanes of {name}  {why}")));
    }
    if text {
        return Ok(write_text(&(lines.join("\n") + "\n")));
    }
    let mut freshness = json!({ "merge_queues": fresh });
    if let Some(there) = there {
        freshness["machines"] = there;
    }
    meta.source_freshness = Some(freshness);
    crate::work::items(rows)
}

/// GitHub's merge queue is that of the default branch.
fn read_queue(repo: &str) -> Result<(Value, u64), String> {
    let key = format!("merge queue of {}", repo.to_lowercase());
    if let Some(kept) = github::shared(&key, SHARED_SECS) {
        return Ok(kept);
    }
    let (mut after, mut all, mut queue) = (Value::Null, Vec::new(), Value::Null);
    for _ in 0..QUEUE_PAGES {
        let entries = format!(
            "mergeQueue {{ entries(first: 100, after: {after}) {{ totalCount pageInfo {{ hasNextPage endCursor }}
    nodes {{ position state enqueuedAt pullRequest {{ number title viewerDidAuthor author {{ login }} }} }} }} }}"
        );
        let mut read = read_in(repo, &entries)?;
        match read.get_mut("mergeQueue").map(Value::take) {
            None => return Err("not in GitHub's answer".into()),
            Some(Value::Null) => break,
            Some(mut found) => queue = found["entries"].take(),
        }
        let nodes = queue["nodes"].as_array_mut();
        all.append(nodes.ok_or("no entries in GitHub's answer")?);
        queue["nodes"] = json!(all);
        after = queue["pageInfo"]["endCursor"].clone();
        if queue["pageInfo"]["hasNextPage"] != true {
            break;
        }
    }
    github::share(&key, &queue, SHARED_SECS);
    Ok((queue, 0))
}

fn entry_row(repo: &str, entry: &Value, lanes: &[Value]) -> Value {
    let pr = &entry["pullRequest"];
    let name = format!("{repo}#{}", pr["number"]);
    let is_its = |l: &&Value| (l["pr"].as_str()).is_some_and(|pr| pr.eq_ignore_ascii_case(&name));
    let lane = lanes.iter().find(is_its);
    json!({
        "repo": repo, "position": entry["position"], "pr": name, "number": pr["number"],
        "title": pr["title"], "author": pr["author"]["login"],
        "own": pr["viewerDidAuthor"] == true || lane.is_some(),
        "state": entry_state(entry), "enqueued_at": entry["enqueuedAt"],
        "key": lane.map(|l| &l["key"]), "work_id": lane.map(|l| &l["work_id"]),
        "machine": lane.map(|l| &l["machine"]),
    })
}

fn entry_line(row: &Value) -> String {
    let show = |k: &str| one_line(row[k].as_str().unwrap_or("unknown"));
    let own = if row["own"] == true { "*" } else { " " };
    let lane = row["key"].as_str().map(|key| format!("  (lane {key})"));
    format!(
        "{own} {}  #{}  {}  {}  {}  {}{}",
        row["position"],
        row["number"],
        show("title"),
        show("author"),
        show("state"),
        age(&show("enqueued_at")),
        lane.unwrap_or_default()
    )
}

/// A workflow's job that GitHub cancelled before any machine took it (#725).
pub fn no_machine(c: &Value) -> bool {
    c["conclusion"] == "CANCELLED"
        && c["steps"]["totalCount"] == 0
        && c["checkSuite"]["workflowRun"].is_object()
}

pub fn check_state(c: &Value) -> &'static str {
    if no_machine(c) {
        return "pending";
    }
    let said = c["conclusion"].as_str().or(c["state"].as_str());
    match said.unwrap_or_default() {
        "SUCCESS" | "NEUTRAL" | "SKIPPED" => "pass",
        "PENDING" | "EXPECTED" => "pending",
        _ if c["status"].as_str().is_some_and(|s| s != "COMPLETED") => "pending",
        _ => "fail",
    }
}

pub fn fill(page: &mut MergePage) {
    let head = page.head.as_deref().unwrap_or_default();
    let read = before_merge(page.pr.as_deref(), head);
    for (name, rows) in GITHUB.iter().zip(read) {
        let section = page.sections.iter_mut().find(|s| s.name == *name);
        if let Some(section) = section {
            section.rows = rows;
        }
    }
    let repo = page.pr.as_deref().and_then(|pr| pr.rsplit_once('#'));
    let Some(card) = &mut page.card else {
        return;
    };
    if let (Some(shown), Some((repo, _))) = (&mut card.captures, repo)
        && captured::ask(shown, repo).is_ok()
        && let Some(section) = page.sections.iter_mut().find(|s| s.name == CARD)
    {
        section.rows = card.rows();
    }
}

/// What people's unresolved threads say and when each was opened, then what the bots' say.
#[allow(clippy::type_complexity)]
pub fn open_threads(pr: &str) -> Result<(Vec<(String, Option<String>)>, Vec<String>), String> {
    let (mut after, mut all) = (Value::Null, Vec::new());
    loop {
        let mut repo = read_repo(Some(pr), |n| {
            format!(
                "pullRequest(number: {n}) {{ state
  reviewThreads(first: 100, after: {after}) {{ totalCount pageInfo {{ endCursor }} nodes {{ isResolved
    comments(first: 1) {{ nodes {{ author {{ __typename login }} body path diffHunk publishedAt }} }} }} }} }}"
            )
        })?;
        let mut pr = repo["pullRequest"].take();
        let mut threads = pr["reviewThreads"].take();
        let (Some(state), Some(nodes)) = (pr["state"].as_str(), threads["nodes"].as_array_mut())
        else {
            return Err("not in GitHub's answer".into());
        };
        if state != "OPEN" {
            return Ok((Vec::new(), Vec::new()));
        }
        let last = nodes.is_empty();
        all.append(nodes);
        after = threads["pageInfo"]["endCursor"].take();
        threads["nodes"] = json!(all);
        match part(&threads) {
            None => break,
            Some(unread) if last || after.is_null() => return Err(unread),
            Some(_) => {}
        }
    }
    let people = all.iter().filter_map(person_thread).collect();
    Ok((people, all.iter().filter_map(bot_thread).collect()))
}

/// That GitHub's answer holds only the first of a list's nodes.
pub fn part(of: &Value) -> Option<String> {
    let read = of["nodes"].as_array().map_or(0, Vec::len);
    let all = of["totalCount"].as_u64().unwrap_or(0);
    (read < all as usize).then(|| format!("only the first {read} of {all} were read"))
}

fn person_thread(thread: &Value) -> Option<(String, Option<String>)> {
    let c = &thread["comments"]["nodes"][0];
    let said = c["body"].as_str().unwrap_or("unknown");
    let who = c["author"]["login"].as_str().unwrap_or("unknown");
    let ours = thread["isResolved"] == false && by_person(c);
    let opened = c["publishedAt"].as_str().map(String::from);
    ours.then(|| {
        let line = said.lines().next().unwrap_or_default();
        (format!("{who}: {line}"), opened)
    })
}

fn bot_thread(thread: &Value) -> Option<String> {
    let c = &thread["comments"]["nodes"][0];
    let text = |key: &str| c[key].as_str().unwrap_or_default();
    let ours = thread["isResolved"] == false
        && !by_person(c)
        && tidy::on_wording(text("path"), text("diffHunk"));
    let said = text("body").lines().next().unwrap_or_default();
    let who = c["author"]["login"].as_str().unwrap_or("a bot");
    ours.then(|| format!("{who} on {}: {said}", text("path")))
}

fn read_pr(pr: Option<&str>) -> Result<Value, String> {
    let mut repo = read_repo(pr, |n| {
        format!("pullRequest(number: {n}) {{ {PR_FIELDS} }}")
    })?;
    match repo["pullRequest"].take() {
        Value::Null => Err("not in GitHub's answer".into()),
        pr => Ok(pr),
    }
}

fn read_repo(pr: Option<&str>, fields: impl Fn(&str) -> String) -> Result<Value, String> {
    let Some((repo, n)) = pr.filter(|r| pr_ref_ok(r)).and_then(|r| r.split_once('#')) else {
        return Err("the lane has no PR".into());
    };
    read_in(repo, &fields(n))
}

fn read_in(repo: &str, fields: &str) -> Result<Value, String> {
    let (owner, name) = repo.split_once('/').unwrap_or_default();
    let (owner, name) = (json!(owner), json!(name));
    let query = format!("p: repository(owner: {owner}, name: {name}) {{ {fields} }}\n");
    match graphql(&query) {
        Ok((mut data, None)) => Ok(data["p"].take()),
        Ok((_, Some(why))) | Err(why) => Err(format!("could not be read: {why}")),
    }
}

/// `ours` are the paths `pr` changes, where a commit not pushed yet may change more than GitHub has.
pub fn overlap(pr: Option<&str>, ours: Option<Vec<String>>) -> Vec<Point> {
    let files = "files(first: 100) { totalCount nodes { path } }";
    let read = read_repo(pr, |n| {
        format!(
            "pullRequest(number: {n}) {{ number {files} }}
  pullRequests(first: 100, states: OPEN, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{
    totalCount nodes {{ number title {files} }} }}"
        )
    });
    let read = match read {
        Ok(read) => read,
        Err(why) => return vec![Point::new(Mark::Unchecked, why)],
    };
    let (own, open) = (&read["pullRequest"], &read["pullRequests"]);
    let (Some(_), Some(others)) = (own["files"]["nodes"].as_array(), open["nodes"].as_array())
    else {
        return vec![Point::new(Mark::Unchecked, "not in GitHub's answer")];
    };
    let paths = |pr: &Value| -> Vec<String> {
        let nodes = pr["files"]["nodes"].as_array().into_iter().flatten();
        nodes
            .filter_map(|f| f["path"].as_str().map(String::from))
            .collect()
    };
    let cut = part(&own["files"]).filter(|_| ours.is_none());
    let ours = ours.unwrap_or_else(|| paths(own));
    let mut said = Vec::new();
    for other in others.iter().filter(|o| o["number"] != own["number"]) {
        let (n, title) = (
            &other["number"],
            other["title"].as_str().unwrap_or_default(),
        );
        let mut same = paths(other);
        same.retain(|p| ours.contains(p));
        let more = match same.len().saturating_sub(3) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        if !same.is_empty() {
            same.truncate(3);
            said.push(format!(
                "#{n} {title}: also changes {}{more}",
                same.join(", ")
            ));
        } else if !other["files"]["nodes"].is_array() {
            said.push(format!("#{n} {title}: its files were not read"));
        } else if let Some(part) = part(&other["files"]) {
            said.push(format!("#{n} {title}: of its files, {part}"));
        }
    }
    said.extend(cut.map(|p| format!("of this PR's files, {p}")));
    said.extend(part(open).map(|p| format!("of the open PRs, {p}")));
    if said.is_empty() {
        return vec![Point::new(Mark::Ok, "none changes the same files")];
    }
    let said = said.into_iter();
    said.map(|s| Point::new(Mark::Unchecked, s)).collect()
}

pub fn before_merge(pr: Option<&str>, head: &str) -> [Vec<Point>; 3] {
    thread::scope(|s| {
        let overlap = s.spawn(|| overlap(pr, None));
        let (ci, people) = on_pr(pr, head);
        let failed = |_| vec![Point::new(Mark::Unchecked, "could not be read")];
        [ci, people, overlap.join().unwrap_or_else(failed)]
    })
}

fn on_pr(pr: Option<&str>, head: &str) -> (Vec<Point>, Vec<Point>) {
    let pr = match read_pr(pr) {
        Ok(pr) => pr,
        Err(why) => {
            let row = vec![Point::new(Mark::Unchecked, why)];
            return (row.clone(), row);
        }
    };
    let checks = &pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"];
    let threads = &pr["reviewThreads"];
    let nodes = |of: &Value| of["nodes"].as_array().cloned().unwrap_or_default();
    let text = |v: &Value| v.as_str().unwrap_or("unknown").to_string();
    let part = |of: &Value| part(of).map(|p| Point::new(Mark::Unchecked, p));
    let mut ci = Vec::new();
    let on = text(&pr["headRefOid"]);
    if head.is_empty() || !on.starts_with(head) {
        let on = merge::short(&on);
        let moved = format!("GitHub has the PR at {on}, not at the commit to merge");
        ci.push(Point::new(Mark::Bad, moved));
    }
    let mut passed = 0;
    for c in nodes(checks) {
        let name = text(if c["name"].is_null() {
            &c["context"]
        } else {
            &c["name"]
        });
        match check_state(&c) {
            "pass" => passed += 1,
            "fail" => ci.push(Point::new(Mark::Bad, format!("{name} did not pass"))),
            _ if no_machine(&c) => ci.push(Point::new(
                Mark::Unchecked,
                format!("{name} never got a machine: `queue run` reruns it"),
            )),
            _ => ci.push(Point::new(
                Mark::Unchecked,
                format!("{name} has not finished"),
            )),
        }
    }
    ci.extend(part(checks));
    ci.push(match passed {
        0 if ci.is_empty() => Point::new(Mark::Unchecked, "the PR has no checks"),
        n => Point::new(Mark::Note, format!("{n} passed")),
    });
    let threads_read = nodes(threads);
    let open = threads_read.iter().filter_map(person_thread).map(|t| t.0);
    let open = open.chain(threads_read.iter().filter_map(bot_thread));
    let mut people: Vec<_> = open.map(|t| Point::new(Mark::Bad, t)).collect();
    people.extend(part(threads));
    if people.is_empty() {
        people.push(Point::new(Mark::Ok, "none unresolved"));
    }
    (ci, people)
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

#[cfg(test)]
mod tests {
    use chaperone_core::bots::{BOTS, run_key};

    use super::*;

    #[test]
    fn herdr_takes_every_lanes_name_and_no_two_share_one() {
        let long = "a-repository-with-quite-a-long-name";
        let named = [
            ("CORE-123".into(), "core-123"),
            ("o/r#1".into(), "r-1"),
            // 32 characters, then 33.
            (
                "o/abcdefghijklmnopqrstuvwxyz-ab#12".into(),
                "abcdefghijklmnopqrstuvwxyz-ab-12",
            ),
            (
                "o/abcdefghijklmnopqrstuvwxyz-ab#123".into(),
                "lane-abcdefghijklmnopqr-55cc8e59",
            ),
            (format!("Own/{long}#41"), "lane-a-repository-with--9053393c"),
            (format!("Own/{long}#42"), "lane-a-repository-with--4c121f1a"),
            ("o/my.app#7".into(), "lane-my-app-7-cf0c4394"),
            ("o/my-app#7".into(), "my-app-7"),
            ("o/2048#7".into(), "lane-2048-7-9f72f980"),
        ];
        for (key, name) in named {
            assert_eq!(lane_name(&key), name, "{key}");
        }
        for bot in BOTS {
            let name = |at| lane_name(&run_key(&format!("owner/{long}"), bot, at));
            let one = name("2026-12-29T11:27:39.354Z");
            assert_eq!(one, "lane-checks-26122911273-5d42fba5");
            assert_ne!(one, name("2026-12-29T11:27:39.355Z"));
        }
    }
}
