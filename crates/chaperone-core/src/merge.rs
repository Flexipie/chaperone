//! The owner's merge of a lane's PR (#117), the CLI's: as
//! `/merge` does it, GitHub first, then `pr.merged`, then the done
//! handoff when no live lease holds the lane or its agent is gone, else a
//! herdr prompt that tells the lane's agent to hand off done.

use std::ffi::OsStr;
use std::time::Duration;

use serde_json::Value;

use crate::checks::MergedInput;
use crate::child;
use crate::ledger::{Actor, Checked, Ledger, LedgerError, held_by};
use crate::pipeline::sha_prefix_eq;
use crate::procs::{self, Stopped};
use crate::risk::orchestrates;
use crate::work::{HandoffInput, WorkItem, unread_reviews};

/// How long one gh or herdr call may take.
const CLI_TIMEOUT: Duration = Duration::from_secs(30);

/// How long `herdr agent list` may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Merged {
    /// The merge commit.
    pub sha: String,
    pub done: Done,
}

/// How the lane comes to be done after its merge.
pub enum Done {
    /// It was done already.
    Was,
    /// Its lease was not live, or its agent is gone: the merge handed it off
    /// done, and stopped what was left running in its worktree
    /// ([`procs::stop_in`]).
    HandedOff(Option<Result<Vec<Stopped>, String>>),
    /// Its lease is live: only its agent hands off done. `Err` says why
    /// the herdr prompt that tells it did not reach it.
    ByLane(Result<(), String>),
}

/// The merge record of `pr`, merged from `head`, from `gh pr view`'s
/// answer `v` (`mergeCommit`, `mergedAt`).
pub fn merged_input(work: i64, pr: &str, head: String, v: &Value) -> MergedInput {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    MergedInput {
        work,
        pr: pr.into(),
        merge_sha: text(&v["mergeCommit"]["oid"]),
        head,
        // GitHub gives seconds; the ledger takes milliseconds.
        merged_at: format!("{}.000Z", text(&v["mergedAt"]).trim_end_matches('Z')),
        patch_id: None,
    }
}

/// Squash-merges `pr` at `head`, the handoff head the owner confirmed
/// (default: the lane's handoff head), once the ledger and GitHub both
/// still hold it; a PR already merged at that head is only recorded.
/// `by` is who the caller says it acts as: an orchestrator does not merge
/// above the repo's tier ([`crate::risk`]) without the owner's approval of
/// that commit, full send on the lane or the repo's standing approval, or before CI has passed.
/// `from` names the caller in the done handoff and the prompt; `herdr`
/// is the CLI the prompt goes through, `held` the caller's own refusal of an
/// open PR, and `fits` its last one, not asked where a merge queue tests the
/// PR with its base. `Ok(Err(why))` is a refusal,
/// before any merge; `Ok(Ok(None))`, the PR added to its repo's merge
/// queue, which merges it later.
#[allow(clippy::too_many_arguments)]
pub fn merge(
    ledger: &Ledger,
    actor: &Actor,
    gh: &OsStr,
    herdr: &OsStr,
    work: i64,
    pr: &str,
    head: Option<&str>,
    by: Option<&str>,
    from: &str,
    held: &dyn Fn(&str) -> Result<(), String>,
    fits: &dyn Fn(&str) -> Result<(), String>,
) -> Result<Result<Option<Merged>, String>, String> {
    let read = |e: LedgerError| e.to_string();
    if actor.session.is_none() {
        return Ok(Err("merge needs a session: pass --session".into()));
    }
    if held_by(ledger.conn(), work, actor).map_err(read)? {
        return Ok(Err("only the owner merges this lane; ask the owner".into()));
    }
    let now = ledger.now().map_err(read)?;
    // What the confirm showed, read again now: a YES verdict on the
    // handoff head the owner confirmed, on the PR the lane holds.
    let page = ledger.lane_page(work).map_err(read)?;
    let gates = page.gates.as_ref();
    let passed = |id: &str| gates.is_some_and(|g| g.passed(id));
    let handed = gates.and_then(|g| g.head.as_deref()).unwrap_or_default();
    let head = head.unwrap_or(handed);
    let item = done(ledger.work_get(work, &now))?;
    let board = ledger.work_board_item(work, &now).map_err(read)?;
    let not = |why: String| Ok(Err(why));
    // A ready row may take a no (`yes_or_spent`): the merge never does.
    let facts = ledger.project(work, Some(handed)).map_err(read)?;
    let doc = item.pipeline_id.as_deref().and_then(crate::pipeline::by_id);
    let yes = doc.is_some_and(|d| d.holds("verdict_is_yes", &facts) == Some(true));
    if !passed("verdict_is_yes") && !yes {
        return not(format!(
            "the verdict is not YES: `chaperone lane {work} --merge` shows why"
        ));
    }
    if !passed("verdict_on_head") {
        return not(format!(
            "the verdict is not on the handoff head {}: the lane runs `chaperone verify --work {work}`",
            short(handed)
        ));
    }
    if !(7..=40).contains(&head.len()) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return not(format!(
            "--head {head} is not a commit sha: give the full sha"
        ));
    }
    if !sha_prefix_eq(head, handed, 7..=40, true) {
        return not(format!(
            "the lane handed off {handed} since you confirmed {head}"
        ));
    }
    if item.pr_ref.as_deref() != Some(pr) {
        return not(format!(
            "the lane's PR is now {}",
            item.pr_ref.as_deref().unwrap_or("none")
        ));
    }
    // A recorded merge is finished, whatever the lane says since.
    if page.merged.is_none() && !board.is_some_and(|b| b.ready) {
        return not(format!(
            "the lane is not ready: `chaperone lane {work}` says why"
        ));
    }
    let Some((repo, n)) = pr.split_once('#') else {
        return not(format!("{pr} is not owner/repo#N"));
    };
    let cli = |args: &[&str]| child::cli("gh", gh, args, CLI_TIMEOUT, "");
    let view = || -> Result<Value, String> {
        let fields = "state,headRefOid,mergeCommit,mergedAt";
        let out = cli(&["pr", "view", n, "-R", repo, "--json", fields])?;
        serde_json::from_str(&out).map_err(|e| format!("gh pr view: {e}"))
    };
    let mut v = view()?;
    let oid = v["headRefOid"].as_str().unwrap_or_default().to_string();
    if !sha_prefix_eq(head, &oid, 7..=40, false) {
        return not(format!(
            "the PR head moved to {oid}; the verdict is on {head}: the lane runs `chaperone verify \
             --work {work}` and hands off again"
        ));
    }
    // Never --admin or --auto; GitHub refuses a head that moved since.
    match v["state"].as_str().unwrap_or_default() {
        // Finish skipped the confirm and the ready check: it only records.
        "OPEN" if page.merged.is_some() => {
            return not(format!("{pr} is recorded as merged but GitHub has it open"));
        }
        "OPEN" => {
            let refused = || ledger.merge_refusal(actor, by, (work, pr), handed, &oid);
            if let Some(why) = refused().map_err(read)? {
                return not(why);
            }
            if let Some(why) = ledger.suites_refusal(work, handed).map_err(read)? {
                return not(why);
            }
            let words = ledger.said.borrow().is_some();
            if (words || orchestrates(actor, by))
                && let Some(why) = ci_refusal(&cli, repo, n, &oid)?
            {
                return not(format!(
                    "{pr} {why}, with `chaperone merge --work {work}` typed in a terminal: \
                     `--said` passes no CI"
                ));
            }
            if doc.is_some()
                && let Some(why) = unread_reviews(ledger, work, handed).map_err(read)?
            {
                return not(why);
            }
            if let Err(why) = held(&oid) {
                return not(why);
            }
            let queue = merge_queue(&cli, repo, n)?;
            if let Some(paused) = ledger.orchestrator_brake(actor).map_err(read)? {
                return not(paused.to_string());
            }
            let holds = || ledger.overrule_holds(work, Some(pr), &oid);
            if orchestrates(actor, by) && holds().map_err(read)? {
                return not(format!(
                    "the owner overruled a choice on lane {work}, and it has not handed off since it \
                     read that: not to merge until it does, or the owner approves {} after it",
                    short(&oid)
                ));
            }
            if queue.is_none()
                && let Err(why) = fits(&oid)
            {
                return not(why);
            }
            // Full send can have gone off while GitHub was read (#791).
            if let Some(why) = refused().map_err(read)? {
                return not(why);
            }
            let standing = ledger.without_yes((work, pr), handed, &oid);
            if orchestrates(actor, by) && standing.map_err(read)? {
                done(ledger.standing_record(actor, (work, pr), &oid))?;
            }
            let merge = match &queue {
                Some(Queue { joined: true, .. }) => Ok(()),
                Some(Queue { id, .. }) => enqueue(&cli, id, &oid),
                None => {
                    let squash = ["--squash", "--delete-branch", "--match-head-commit", &oid];
                    cli(&[&["pr", "merge", n, "-R", repo], &squash[..]].concat()).map(drop)
                }
            };
            // gh can fail after GitHub merged (say, deleting the branch).
            v = match (view(), &merge) {
                (Ok(v), _) => v,
                (Err(e), Ok(_)) if queue.is_some() => return Err(format!("Queued on GitHub; {e}")),
                (Err(e), Ok(_)) => {
                    return Err(format!(
                        "Merged on GitHub; {e} (run merge again to record it)"
                    ));
                }
                (Err(_), Err(e)) => return Err(e.clone()),
            };
            if v["state"] != "MERGED" || v["headRefOid"] != oid.as_str() {
                merge?;
                if queue.is_some() && v["state"] == "OPEN" && v["headRefOid"] == oid.as_str() {
                    return Ok(Ok(None));
                }
                return Err(format!("Not merged yet: GitHub has {pr} queued or open."));
            }
        }
        // A merge cut short before it was recorded: record it now.
        "MERGED" => {}
        state => return not(format!("{pr} is {state} on GitHub")),
    }
    let sha = v["mergeCommit"]["oid"].as_str().unwrap_or_default();
    let input = merged_input(work, pr, oid, &v);
    let merged = format!("Merged {pr} as {}", short(sha));
    ledger.merged.set(true);
    done(ledger.work_merged(actor, &input)).map_err(|e| {
        format!("{merged} on GitHub; recording failed: {e} (run merge again to record it).")
    })?;
    let done = finish(ledger, actor, herdr, work, pr, sha, from)?;
    Ok(Ok(Some(Merged {
        sha: sha.into(),
        done,
    })))
}

/// Why CI on `repo`'s PR `n` at `head` keeps an orchestrator from merging
/// it: a check or a workflow run not finished or not passed (as GitHub counts
/// it, a neutral or skipped one passes), each named, or no check at all. A run
/// that never started its jobs, or has jobs still to start, shows only as a
/// run. A cancelled run that a newer run of its workflow replaced does not
/// count, nor do its checks, unless the newer one or a job of it was skipped.
/// An answer without the checks of `head`, or without all its runs, is an
/// error. A job that never got a machine, alone, is a wait (#725).
fn ci_refusal(
    cli: &impl Fn(&[&str]) -> Result<String, String>,
    repo: &str,
    n: &str,
    head: &str,
) -> Result<Option<String>, String> {
    let read = |args: &[&str]| -> Result<Value, String> {
        serde_json::from_str(&cli(args)?).map_err(|e| format!("gh {}: {e}", args[0]))
    };
    let fields = "headRefOid,statusCheckRollup";
    let v = read(&["pr", "view", n, "-R", repo, "--json", fields])?;
    let checks = match v.get("statusCheckRollup") {
        Some(Value::Array(checks)) if v["headRefOid"] == head => &checks[..],
        Some(Value::Null) if v["headRefOid"] == head => &[],
        _ => return Err(format!("gh pr view: no answer on the checks of {head}")),
    };
    // GitHub lists a run once, as its latest attempt.
    let path = format!("repos/{repo}/actions/runs?head_sha={head}&per_page=100");
    let jq = "{total: .total_count, runs: [.workflow_runs[] | {id, workflow_id, name, status, \
              conclusion}]}";
    let v = read(&["api", &path, "--jq", jq])?;
    let runs = match v["runs"].as_array() {
        Some(runs) if v["total"] == runs.len() => runs,
        _ => {
            return Err(format!(
                "gh api: not every workflow run of {head} was listed"
            ));
        }
    };
    let is_of = |c: &Value, run: &Value| {
        let url = c["detailsUrl"].as_str().unwrap_or_default();
        let ids = url.split_once("/actions/runs/").map(|(_, ids)| ids);
        let id = ids.and_then(|ids| ids.split('/').next()?.parse::<u64>().ok());
        id.is_some_and(|id| run["id"] == id)
    };
    let replaced = |run: &Value| {
        let skipped = |c: &Value| c["conclusion"] == "SKIPPED";
        let newer = |r: &Value| {
            r["workflow_id"].is_u64()
                && r["workflow_id"] == run["workflow_id"]
                && r["id"].as_u64() > run["id"].as_u64()
                && r["conclusion"] != "skipped"
                && !checks.iter().any(|c| skipped(c) && is_of(c, r))
        };
        run["conclusion"] == "cancelled" && runs.iter().any(newer)
    };
    let (old, runs): (Vec<_>, Vec<_>) = runs.iter().cloned().partition(replaced);
    let of_old = |c: &Value| old.iter().any(|run| is_of(c, run));
    let checks: Vec<_> = checks.iter().filter(|c| !of_old(c)).cloned().collect();
    // A run has a name, a status and a conclusion, as a check run does; a
    // commit status a context and a state.
    let first = |c: &Value, keys: &[&str]| {
        let mut said = keys.iter().filter_map(|k| c[*k].as_str());
        let said = said.find(|s| !s.is_empty());
        said.unwrap_or("unknown").to_string()
    };
    let mut lost = Vec::new();
    for c in checks.iter().filter(|c| c["conclusion"] == "CANCELLED") {
        let url = c["detailsUrl"].as_str().unwrap_or_default();
        let ids = url.split_once("/actions/runs/").map(|(_, ids)| ids);
        let Some((run, job)) = ids.and_then(|ids| ids.split_once("/job/")) else {
            continue;
        };
        let path = format!("repos/{repo}/actions/jobs/{job}");
        let jq = "{lost: (.runner_id == 0 and (.steps | length) == 0)}";
        if read(&["api", &path, "--jq", jq])?["lost"] == true {
            lost.push((url, run, first(c, &["name"])));
        }
    }
    let of_lost = |c: &Value| {
        let run = c["id"].to_string();
        let mut lost = lost.iter();
        lost.any(|(url, id, _)| c["detailsUrl"] == *url || run == *id)
    };
    let not_passed = |list: &[Value], what: &str| -> Vec<(bool, String)> {
        let said = |c| first(c, &["conclusion", "state", "status"]).to_lowercase();
        list.iter()
            .map(|c| (first(c, &["name", "context"]), said(c), of_lost(c)))
            .filter(|(_, said, _)| !["success", "neutral", "skipped"].contains(&said.as_str()))
            .map(|(name, said, lost)| (lost, format!("{what}{name} ({said})")))
            .collect()
    };
    let named = [not_passed(&checks, ""), not_passed(&runs, "workflow ")].concat();
    if !named.is_empty() && named.iter().all(|(lost, _)| *lost) {
        let names: Vec<_> = lost.iter().map(|(.., name)| &**name).collect();
        return Ok(Some(format!(
            "waits for CI: {} never got a machine, and `chaperone queue run` reruns it: leave it \
             open, or the owner merges",
            names.join(", ")
        )));
    }
    let named: Vec<_> = named.into_iter().map(|(_, named)| named).collect();
    Ok(match (named.is_empty(), checks.is_empty()) {
        (false, _) => Some(format!(
            "has checks that have not passed: {}: rerun it, or the owner merges",
            named.join(", ")
        )),
        (_, true) => Some(
            "has no checks on its head, so nothing shows it passes: only the owner merges it"
                .into(),
        ),
        _ => None,
    })
}

struct Queue {
    id: String,
    joined: bool,
}

fn merge_queue(
    cli: &impl Fn(&[&str]) -> Result<String, String>,
    repo: &str,
    n: &str,
) -> Result<Option<Queue>, String> {
    let (owner, name) = repo.split_once('/').unwrap_or((repo, ""));
    let query = "query($o:String!,$r:String!,$n:Int!){repository(owner:$o,name:$r)\
                 {pullRequest(number:$n){id isMergeQueueEnabled isInMergeQueue}}}";
    let jq = ".data.repository.pullRequest";
    let (o, r, num) = (format!("o={owner}"), format!("r={name}"), format!("n={n}"));
    let q = format!("query={query}");
    let args = [
        "api", "graphql", "-f", &q, "-f", &o, "-f", &r, "-F", &num, "--jq", jq,
    ];
    let out = cli(&args)?;
    let v: Value = serde_json::from_str(&out).unwrap_or_default();
    let is = |key: &str| v[key].as_bool();
    match (is("isMergeQueueEnabled"), is("isInMergeQueue"), &v["id"]) {
        (Some(false), ..) => Ok(None),
        (Some(true), Some(joined), Value::String(id)) => Ok(Some(Queue {
            id: id.clone(),
            joined,
        })),
        _ => Err(format!(
            "gh api graphql: no answer on the merge queue: {:?}",
            out.trim()
        )),
    }
}

/// `gh pr merge` would go through auto-merge, which the repo may not allow.
fn enqueue(
    cli: &impl Fn(&[&str]) -> Result<String, String>,
    id: &str,
    head: &str,
) -> Result<(), String> {
    let q = "query=mutation($id:ID!,$head:GitObjectID!){enqueuePullRequest(input:\
             {pullRequestId:$id,expectedHeadOid:$head}){mergeQueueEntry{id}}}";
    let (id, head) = (format!("id={id}"), format!("head={head}"));
    let jq = ".data.enqueuePullRequest.mergeQueueEntry.id";
    let out = cli(&[
        "api", "graphql", "-f", q, "-f", &id, "-f", &head, "--jq", jq,
    ])?;
    match out.trim() {
        "" | "null" => Err("gh api graphql: GitHub gave no merge queue entry".into()),
        _ => Ok(()),
    }
}

/// After `pr` of lane `work` is recorded as merged as `sha`: the done
/// handoff when no live lease holds the lane or its agent is gone, else a
/// herdr prompt that tells its agent to hand off done. `from` names the
/// caller in both.
pub fn finish(
    ledger: &Ledger,
    actor: &Actor,
    herdr: &OsStr,
    work: i64,
    pr: &str,
    sha: &str,
    from: &str,
) -> Result<Done, String> {
    let read = |e: LedgerError| e.to_string();
    let now = ledger.now().map_err(read)?;
    let item = done(ledger.work_get(work, &now))?;
    if item.status == "done" {
        return Ok(Done::Was);
    }
    if item.lease_state == "active" {
        let key = item.source_key.clone();
        let key = key.unwrap_or_else(|| format!("work {work}"));
        let prompt = format!(
            "Owner ({from}): merged {pr} as {sha} (work merged recorded). Hand off {key} \
             `done`: `ready` false, the ready handoff's `commit`, `next_action` `done: merged as \
             {sha}`."
        );
        let told = match &item.agent {
            Some(agent) => prompt_agent(herdr, agent, &prompt),
            None => Err("no agent recorded for the lane".into()),
        };
        if told.is_ok() {
            std::fs::write(told_file(ledger, work)?, sha).map_err(|e| e.to_string())?;
        }
        if told.is_ok() || !agent_gone(herdr, &item) {
            return Ok(Done::ByLane(told));
        }
    }
    let page = ledger.lane_page(work).map_err(read)?;
    let handed = page.gates.and_then(|g| g.head);
    let newest = page.handoff.map(|h| h.handoff).unwrap_or_default();
    let merged = format!("Merged {pr} as {}", short(sha));
    let input = HandoffInput {
        summary: format!("{merged} from {from}."),
        status: Some("done".into()),
        ready: Some(false),
        next_action: Some(format!("done: merged as {sha}")),
        commit: handed.or(newest.commit.clone()),
        pull_request: Some(pr.into()),
        ..newest
    };
    done(ledger.work_done_merged(actor, work, &input, item.session.as_deref()))
        .map_err(|e| format!("{merged}; the done handoff failed: {e}"))?;
    let worktree = item.worktree_path.as_deref();
    Ok(Done::HandedOff(procs::stop_in(ledger, work, worktree)))
}

/// Whether [`finish`] told the lane's agent of the merge `sha`.
pub fn told(ledger: &Ledger, work: i64, sha: &str) -> Result<bool, String> {
    match std::fs::read_to_string(told_file(ledger, work)?) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        read => read.map(|told| told == sha).map_err(|e| e.to_string()),
    }
}

fn told_file(ledger: &Ledger, work: i64) -> Result<String, String> {
    let db = ledger.conn().path().ok_or("the ledger has no path")?;
    Ok(format!("{db}.lane-{work}.told"))
}

/// The agents `herdr agent list` shows, a JSON array.
pub fn agents(herdr: &OsStr) -> Result<Value, String> {
    let out = child::cli("herdr", herdr, &["agent", "list"], LIST_TIMEOUT, "")?;
    let v: Value = serde_json::from_str(&out).map_err(|e| format!("herdr agent list: {e}"))?;
    match &v["result"]["agents"] {
        Value::Array(_) => Ok(v["result"]["agents"].clone()),
        _ => Err("herdr agent list: no agents in its answer".into()),
    }
}

/// A list that cannot be read shows nothing gone.
pub fn agent_gone(herdr: &OsStr, item: &WorkItem) -> bool {
    agents(herdr).is_ok_and(|a| !runs_agent(a.as_array().map_or(&[], Vec::as_slice), item))
}

pub fn runs_agent(agents: &[Value], item: &WorkItem) -> bool {
    let is = |v: &Value, held: &Option<String>| held.is_some() && v.as_str() == held.as_deref();
    let mut agents = agents.iter();
    agents.any(|a| is(&a["name"], &item.agent) || is(&a["workspace_id"], &item.session))
}

/// `herdr agent prompt`: types `prompt` into `agent`'s pane.
pub fn prompt_agent(herdr: &OsStr, agent: &str, prompt: &str) -> Result<(), String> {
    let args = ["agent", "prompt", agent, prompt];
    child::cli("herdr", herdr, &args, CLI_TIMEOUT, "").map(drop)
}

/// A write's value, else its refusal or error as one line.
pub fn done<T>(c: Checked<T>) -> Result<T, String> {
    match c {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(r)) => Err(format!("refused: {r}")),
        Err(e) => Err(e.to_string()),
    }
}

pub fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}
