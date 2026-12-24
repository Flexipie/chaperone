//! `chaperone issues` and the terminal UI's picker (#510): a repo's open
//! issues, from the tracker its profile names.

use std::cmp::Reverse;
use std::ffi::OsStr;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use chaperone_core::child;
use chaperone_core::cursor::Page;
use chaperone_core::ledger::Ledger;
use chaperone_core::work::{issue_key_ok, pr_ref_ok, repo_slug_ok};
use chaperone_graph::{REPO_PROFILE, profile_text};
use serde_json::{Value, json};

use crate::checks::daisy;
use crate::lanes;
use crate::machines::{LANES, Machines, QUEUE};
use crate::output::{CliError, ErrorBody, Meta, Outcome};
use crate::queue;
use crate::work::resolve_repo;

/// The issues asked of GitHub, newest first.
pub const ISSUES: usize = 300;
const GITHUB_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Pages of 500 read of the Linear mirror.
const PAGES: usize = 10;
/// Linear's open state types, in the order they are listed.
const OPEN: [&str; 4] = ["started", "unstarted", "triage", "backlog"];

/// `{source, prefix, items, cut, status, age_secs, error}`. `prefix` is what a
/// number typed alone follows (`o/r#`, `CORE-`), null while the tracker is not
/// known. With an `error` there are no items, which is not "no open issues".
pub fn read(ledger: &Ledger, repo: &str, checkout: Option<&str>) -> Value {
    let mut read = json!({ "source": null, "prefix": null, "items": [], "cut": false,
        "status": "error", "age_secs": null, "error": null });
    if let Err(why) = fill(&mut read, ledger, repo, checkout) {
        read["error"] = json!(format!("{why}. A key typed in full still works"));
    }
    read
}

fn fill(
    read: &mut Value,
    ledger: &Ledger,
    repo: &str,
    checkout: Option<&str>,
) -> Result<(), String> {
    let queue = ledger.queue().map_err(|e| e.to_string())?;
    let known = queue.repos.get(&repo.to_lowercase());
    let profile = profile(repo, checkout.or(known.map(|r| &*r.path)))?;
    let tracker = |field| profile.get("tracker")?.get(field)?.as_str();
    let mut items = match tracker("kind").unwrap_or("github") {
        "github" => {
            read["source"] = json!("github");
            read["prefix"] = json!(format!("{repo}#"));
            let items = github(repo)?;
            read["status"] = json!("fresh");
            read["cut"] = json!(items.len() == ISSUES);
            items
        }
        "linear" => {
            let team = tracker("team");
            read["source"] = json!("linear");
            read["prefix"] = json!(team.map(|t| format!("{t}-")));
            linear(read, team).map_err(|why| {
                format!("Linear's issues come from the daisy app's copy on this machine: {why}")
            })?
        }
        other => {
            return Err(format!(
                "the profile of {repo} names the tracker '{other}': only github and linear are listed"
            ));
        }
    };
    items.sort_by_cached_key(|i| {
        let state = OPEN.iter().position(|s| i["state_type"] == *s);
        let created = i["created_at"].as_str().map(String::from);
        (i["mine"] != true, state, Reverse(created))
    });
    read["items"] = Value::Array(items);
    Ok(())
}

/// The profile on the base branch: the checkout's, else GitHub's.
fn profile(repo: &str, checkout: Option<&str>) -> Result<toml::Table, String> {
    let text = match checkout {
        Some(dir) => {
            let deadline = Instant::now() + GIT_TIMEOUT;
            let text = profile_text(Path::new("git"), Path::new(dir), deadline);
            text.map_err(|e| ErrorBody::from_cli(&e.into()).message)?
        }
        None => {
            let path = format!("repos/{repo}/contents/{REPO_PROFILE}");
            match gh(&["api", "-H", "Accept: application/vnd.github.raw", &path]) {
                Err(why) if why.contains("HTTP 404") => None,
                read => Some(read?),
            }
        }
    };
    toml::from_str(&text.unwrap_or_default())
        .map_err(|e| format!("{REPO_PROFILE} of {repo}: {}", e.message()))
}

fn gh(args: &[&str]) -> Result<String, String> {
    child::cli("gh", OsStr::new("gh"), args, GITHUB_TIMEOUT, "")
}

fn github(repo: &str) -> Result<Vec<Value>, String> {
    let limit = ISSUES.to_string();
    let args = ["issue", "list", "-R", repo, "--limit", &limit, "--state"];
    let fields = "number,title,labels,assignees,createdAt,url";
    let (found, me) = thread::scope(|s| {
        let me = s.spawn(|| gh(&["api", "user", "--jq", ".login"]));
        let found = gh(&[&args[..], &["open", "--json", fields]].concat());
        (found, me.join())
    });
    let me = me.unwrap_or(Err("gh api user stopped".into()));
    let found: Vec<Value> =
        serde_json::from_str(&found?).map_err(|e| format!("gh issue list: {e}"))?;
    let me = me?;
    let names = |list: &Value, field: &str| -> Vec<Value> {
        let list = list.as_array().into_iter().flatten();
        list.map(|v| v[field].clone()).collect()
    };
    let row = |i: &Value| {
        json!({ "key": format!("{repo}#{}", i["number"]), "title": i["title"],
            "state": "open", "state_type": null,
            "mine": names(&i["assignees"], "login").iter().any(|l| l == me.trim()),
            "labels": names(&i["labels"], "name"),
            "created_at": i["createdAt"], "url": i["url"] })
    };
    Ok(found.iter().map(row).collect())
}

/// The mirror lists finished issues last, so the first one ends the read.
fn linear(read: &mut Value, team: Option<&str>) -> Result<Vec<Value>, String> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..PAGES {
        let mut args = vec!["linear", "list", "--limit", "500"];
        args.extend(team.iter().flat_map(|t| ["--team", t]));
        args.extend(cursor.iter().flat_map(|c| ["--cursor", c]));
        let page = daisy(&args).map_err(|e| ErrorBody::from_cli(&e).message)?;
        let fresh = &page["meta"]["source_freshness"]["linear"];
        if fresh["last_synced_at"].is_null() {
            let why = fresh["last_error"].as_str().unwrap_or("open the app once");
            return Err(format!("it has never read Linear ({why})"));
        }
        (read["status"], read["age_secs"]) = (fresh["status"].clone(), fresh["age_secs"].clone());
        let rows = page["data"]["items"].as_array();
        let rows = rows.ok_or("daisy-cli linear list: no items in its answer")?;
        let open = |i: &&Value| OPEN.iter().any(|s| i["state_type"] == *s);
        let before = items.len();
        items.extend(rows.iter().filter(open).map(|i| {
            json!({ "key": i["identifier"], "title": i["title"], "state": i["state_name"],
                "state_type": i["state_type"], "mine": i["is_me"], "labels": [],
                "created_at": i["created_at"], "url": i["url"] })
        }));
        cursor = page["data"]["next_cursor"].as_str().map(String::from);
        if cursor.is_none() || items.len() - before < rows.len() {
            return Ok(items);
        }
    }
    read["cut"] = json!(true);
    Ok(items)
}

/// The number typed alone, with or without its `#`.
pub fn number(typed: &str) -> Option<u32> {
    typed.trim_start_matches('#').parse().ok()
}

/// The key `typed` names in full, or by its number in this tracker.
pub fn typed_key(read: &Value, typed: &str) -> Option<String> {
    if let Some(number) = number(typed) {
        return Some(format!("{}{number}", read["prefix"].as_str()?));
    }
    let upper = typed.to_uppercase();
    match pr_ref_ok(typed) {
        true => Some(typed.into()),
        false => issue_key_ok(&upper).then_some(upper),
    }
}

/// The issues with `typed` in their number, title or labels, the one whose key
/// it is first.
pub fn search<'a>(read: &'a Value, typed: &str) -> Vec<&'a Value> {
    let (key, text) = (typed_key(read, typed), typed.to_lowercase());
    let text_of = |i: &Value| {
        let key = i["key"].as_str().unwrap_or_default();
        let number = key.find('#').map_or(key, |at| &key[at..]);
        let title = i["title"].as_str().unwrap_or_default();
        format!("{number} {title} {}", labels(i)).to_lowercase()
    };
    let is = |i: &&Value| key.as_deref().is_some_and(|k| same(i, k));
    let all = read["items"].as_array().into_iter().flatten();
    let found = all.filter(|i| is(i) || text_of(i).contains(&text));
    let (mut first, rest): (Vec<_>, Vec<_>) = found.partition(is);
    first.extend(rest);
    first
}

pub fn labels(issue: &Value) -> String {
    let labels = issue["labels"].as_array().into_iter().flatten();
    let labels: Vec<&str> = labels.filter_map(Value::as_str).collect();
    labels.join(", ")
}

pub fn same(row: &Value, key: &str) -> bool {
    (row["key"].as_str()).is_some_and(|k| k.eq_ignore_ascii_case(key))
}

/// Why `key` cannot be queued, from the rows of `queue list` and `lanes`.
pub fn taken(key: &str, queue: &[Value], lanes: &[Value]) -> Option<&'static str> {
    let runs = |l: &&Value| !matches!(l["lane"].as_str(), Some("done" | "queued"));
    if queue.iter().any(|i| same(i, key)) {
        return Some("in the queue");
    }
    let mut lanes = lanes.iter().filter(runs);
    lanes.any(|l| same(l, key)).then_some("in a lane")
}

pub fn run(
    ledger: &Ledger,
    machines: &Machines,
    repo: String,
    typed: &str,
    limit: usize,
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    let checkout = (!repo_slug_ok(&repo)).then(|| repo.clone());
    let repo = resolve_repo(repo)?;
    let read = read(ledger, &repo, checkout.as_deref());
    if let Some(why) = read["error"].as_str() {
        return Err(CliError::Passed(ErrorBody {
            code: "runtime_unavailable",
            message: format!("the open issues of {repo} were not read: {why}"),
            retryable: true,
            details: None,
        }));
    }
    let mut queue = queue::rows(ledger)?;
    let others = machines.add(&mut queue, machines.ask(QUEUE, false));
    let lanes = ledger.lanes(&ledger.now()?, false, None)?;
    let mut lanes = lanes::rows(ledger, &lanes, None, &Value::Null)?;
    machines.add(&mut lanes, machines.ask(LANES, false));
    let source = read["source"].as_str().unwrap_or_default();
    let mut freshness = json!({});
    freshness[source] = json!({ "status": read["status"], "age_secs": read["age_secs"] });
    if let Some(others) = others {
        freshness["machines"] = others;
    }
    meta.source_freshness = Some(freshness);
    let found = search(&read, typed.trim());
    let has_more = read["cut"] == true || found.len() > limit;
    let items = found.into_iter().take(limit).map(|i| {
        let mut row = i.clone();
        row["taken"] = json!(taken(i["key"].as_str().unwrap_or_default(), &queue, &lanes));
        row
    });
    Ok(Outcome::Page(Page {
        items: items.collect(),
        next_cursor: None,
        has_more,
    }))
}
