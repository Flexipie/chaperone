//! `chaperone work ...`: runs a parsed command against the ledger and
//! returns an `Outcome`; rendering is `output`'s.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chaperone_core::bots;
use chaperone_core::checks::{MergedInput, Recorded, never_held};
use chaperone_core::child;
use chaperone_core::cursor::{MAX_LIMIT, Page};
use chaperone_core::github::{self, Api, is_limit};
use chaperone_core::ledger::{Actor, Ledger, Refusal, take_sweep};
use chaperone_core::work::{
    BRIEF_ITEMS, ClaimInput, CreateInput, HandoffInput, UpdateInput, Words, WorkFilter, WorkItem,
};
use chaperone_core::{cases, git, merge, procs, review, work};
use serde::Serialize;
use serde_json::{Value, json};

use crate::captured;
use crate::checks::refuse;
use crate::cleanup;
use crate::cli::{ActorArgs, WorkCmd};
use crate::decision;
use crate::explain;
use crate::holds;
use crate::lane_settings;
use crate::lanes;
use crate::machines::Machines;
use crate::merge::in_agent_session;
use crate::orchestrate;
use crate::output::{CliError, ErrorBody, Meta, Outcome};
use crate::tail;
use crate::update;

const CLAIMED: &str = "a session that was open before this claim still has all its tools: when that \
    is the lane's own, end the turn and ask its owner to start `claude` again in this worktree with \
    the same line, plus session_flags and session_env where given";

/// How long `work merged` waits for `gh pr view`.
const FORGE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long `work handoff` waits for `git rev-parse` in the worktree.
const HEAD_TIMEOUT: Duration = Duration::from_secs(5);

/// A PR closed unmerged can be opened again, so the sweep asks for it this often.
const CLOSED_EVERY: u64 = 3600;

pub fn run(ledger: &Ledger, db: &Path, cmd: WorkCmd, meta: &mut Meta) -> Result<Outcome, CliError> {
    let mut dry = |dry_run: bool| {
        if dry_run {
            meta.dry_run = Some(true);
        }
        dry_run
    };
    match cmd {
        WorkCmd::Create {
            title,
            source,
            source_id,
            repo,
            next_action,
            idempotency_key,
            spec,
            lane,
            lane_pos,
            kind,
            pr_flow,
            dry_run,
            actor,
        } => {
            let input = CreateInput {
                title,
                source,
                source_id,
                repo: repo.map(resolve_repo).transpose()?,
                next_action,
                idempotency_key,
                spec,
                lane_key: lane,
                lane_pos,
                kind,
                pr_flow,
            };
            one(ledger.work_create(&actor.resolve(), &input, None, dry(dry_run))??)
        }
        WorkCmd::Claim {
            id,
            worktree,
            branch,
            base_sha,
            lease_secs,
            takeover,
            pipeline,
            source_text_file,
            account,
            dry_run,
            actor,
        } => {
            let item = ledger.work_get(id, &ledger.now()?)??;
            let supplied = source_text_file.as_deref().map(supplied_text).transpose()?;
            if supplied.is_some() && item.pipeline_id.is_some() {
                return Err(refuse(format!(
                    "work item {id} is claimed already; --source-text-file goes with its first claim only"
                )));
            }
            let input = ClaimInput {
                worktree_path: worktree,
                branch,
                base_sha,
                lease_secs,
                takeover,
                pipeline,
                source_text: item
                    .pipeline_id
                    .is_none()
                    .then(|| source_text(&item, supplied))
                    .flatten(),
                account,
            };
            let dry_run = dry(dry_run);
            let actor = actor.resolve();
            let new = item.session.is_none() || item.session != actor.session;
            let item = ledger.work_claim(&actor, id, &input, None, dry_run)??;
            let worktree = item.worktree_path.as_deref().map(Path::new);
            let settings = worktree
                .filter(|wt| !dry_run && wt.is_absolute() && wt.is_dir())
                .map(|wt| lane_settings::write(db, wt, item.repo_slug.as_deref()));
            let mut out = value(item)?;
            if new && matches!(settings, Some(Ok(_))) && !in_agent_session() {
                out["next"] = json!(CLAIMED);
            }
            match settings {
                Some(Err(why)) => out["settings_warning"] = json!(why),
                Some(Ok(Some(session))) => {
                    out["session_flags"] = json!(session.flags);
                    out["session_env"] = session.env;
                    out["settings_warning"] = json!(session.note);
                }
                Some(Ok(None)) | None => {}
            }
            Ok(Outcome::One(out))
        }
        WorkCmd::Heartbeat { id, dry_run, actor } => {
            one(ledger.work_heartbeat(&actor.resolve(), id, None, dry(dry_run))??)
        }
        WorkCmd::Update {
            id,
            status,
            reason,
            blocker,
            next_action,
            pr,
            branch,
            base_sha,
            spec,
            lane,
            lane_pos,
            repo,
            expected_updated_at,
            dry_run,
            actor,
        } => {
            let input = UpdateInput {
                status,
                reason,
                blocker,
                next_action,
                pr_ref: pr,
                branch,
                base_sha,
                spec,
                lane_key: lane,
                lane_pos,
                head_sha: None,
                repo: repo.map(resolve_repo).transpose()?,
                cli_session_id: None,
            };
            let dry_run = dry(dry_run);
            let item = ledger.work_update(
                &actor.resolve(),
                id,
                &input,
                Some(&expected_updated_at),
                None,
                dry_run,
            )??;
            let blocks = input.status.as_deref() == Some("blocked");
            if blocks && !dry_run && !work::api_blocked(&item) {
                orchestrate::wake_for_lane(ledger, db, id);
            }
            one(item)
        }
        WorkCmd::Cancel {
            id,
            reason,
            expected_updated_at,
            dry_run,
            actor,
        } => one(ledger.work_cancel(
            &actor.resolve(),
            id,
            reason,
            expected_updated_at.as_deref(),
            None,
            dry(dry_run),
        )??),
        WorkCmd::Handoff {
            id,
            file,
            stdin: _,
            dry_run,
            actor,
        } => {
            let raw = read_json(file)?;
            let input: HandoffInput = serde_json::from_str(&raw)
                .map_err(|e| Refusal::InvalidInput(format!("handoff JSON: {e}")))?;
            hand_off(ledger, db, id, input, None, dry(dry_run), &actor.resolve())
        }
        WorkCmd::Words {
            id,
            file,
            dry_run,
            actor,
        } => {
            let mut words: Words = serde_json::from_str(&read_json(file)?)
                .map_err(|e| Refusal::InvalidInput(format!("words JSON: {e}")))?;
            let item = ledger.work_get(id, &ledger.now()?)??;
            words.commit = observed_head(item.worktree_path.as_deref(), item.branch.as_deref())?;
            ledger.work_words(&actor.resolve(), id, &words, dry(dry_run))??;
            one(json!({"work_id": id, "commit": words.commit}))
        }
        WorkCmd::Captures {
            id,
            file,
            none,
            actor,
        } => {
            let screens = match none {
                Some(why) => Err(why),
                None => Ok(read_json(file)?),
            };
            captured::store(ledger, db, id, screens, &actor.resolve())
        }
        WorkCmd::Handoffs { id } => items(ledger.work_handoffs(id)?),
        WorkCmd::Merged {
            id,
            pr,
            merge_sha,
            head,
            merged_at,
            patch_id,
            actor,
        } => {
            let actor = actor.or_owner()?;
            let item = ledger.work_get(id, &ledger.now()?)??;
            if item.pipeline_id.is_some() {
                let recorded = merged_on_github(ledger, &actor, &item, pr.trim(), patch_id)??;
                return one(tell(ledger, &actor, &item, recorded)?);
            }
            let input = {
                let given = |flag: &str, v: Option<String>| {
                    v.ok_or_else(|| refuse(format!("{flag} is required on a lane never claimed")))
                };
                MergedInput {
                    work: id,
                    pr,
                    merge_sha: given("--merge-sha", merge_sha)?,
                    head: given("--head", head)?,
                    merged_at: given("--merged-at", merged_at)?,
                    patch_id,
                }
            };
            one(ledger.work_merged(&actor, &input)??)
        }
        WorkCmd::SweepMerged { actor } => {
            let from = "chaperone work sweep-merged";
            one(sweep_merged(ledger, db, &actor.resolve(), from)?)
        }
        WorkCmd::GoOn { id, actor } => holds::let_go(ledger, id, &actor),
        WorkCmd::Rate {
            id,
            rating,
            note,
            actor,
        } => one(ledger.lane_rate(&actor.resolve(), id, &rating, note.as_deref())??),
        WorkCmd::Events { id } => items(ledger.work_events(id)?),
        WorkCmd::Ready {
            id,
            yes,
            no: _,
            clear,
            reason,
            dry_run,
            by,
            actor,
        } => {
            // The group makes exactly one of the three true.
            let ready = (!clear).then_some(yes);
            let dry_run = dry(dry_run);
            let (actor, by) = (actor.resolve(), by.resolve());
            let gates = ledger.lane_page(id)?.gates;
            let head = gates.and_then(|g| g.head).unwrap_or_default();
            let what = "overrides its ready";
            if let Some(why) = ledger.risk_refusal(&actor, by, id, &head, what)? {
                return Err(refuse(why));
            }
            ledger.work_ready(&actor, id, ready, reason, None, dry_run)??;
            if dry_run {
                return one(json!({ "id": id, "ready_override": ready }));
            }
            // Daisy's answer: what the board now says, or for an item off
            // it (done or cancelled) the override echoed.
            match ledger.work_board_item(id, &ledger.now()?)? {
                Some(b) => {
                    one(json!({ "id": id, "ready": b.ready, "ready_reason": b.ready_reason }))
                }
                None => one(json!({ "id": id, "ready_override": ready, "on_board": false })),
            }
        }
        WorkCmd::Get { id } => {
            let got = ledger.work_get(id, &ledger.now()?)??;
            let spec = got.spec_id.map(|id| id.to_string());
            let slice = match &got.source_key {
                Some(key) => ledger.spec_slice(spec.as_deref(), key, None)?.ok(),
                None => None,
            };
            let mut item = value(got)?;
            item["owner_decisions"] = decision::of_lane(ledger, &Machines::load(db)?, id)?;
            item["slice"] = value(slice)?;
            let text = review::source_text(ledger, id)?;
            item["issue_text"] = match (&text["error"], &text["title"]) {
                (Value::String(_), _) => json!("error"),
                (_, Value::String(_)) => json!(text["from"].as_str().unwrap_or("harness")),
                _ => Value::Null,
            };
            Ok(Outcome::One(item))
        }
        WorkCmd::List {
            status,
            agent,
            mine,
            all,
            limit,
            cursor,
            session,
            mine_agent,
        } => {
            let (agent, session) = if mine {
                let me = ActorArgs {
                    agent: mine_agent,
                    session,
                }
                .resolve();
                if me.agent.is_none() || me.session.is_none() {
                    return Err(Refusal::InvalidInput(
                        "--mine needs an agent and a session (--mine-agent/--session or \
                         DAISY_AGENT/DAISY_SESSION)"
                            .into(),
                    )
                    .into());
                }
                (me.agent, me.session)
            } else {
                (agent, None)
            };
            let filter = WorkFilter {
                status,
                agent,
                session,
                include_terminal: all,
            };
            let page = ledger.work_list(&filter, limit, cursor.as_deref(), &ledger.now()?)??;
            Ok(Outcome::Page(Page {
                items: page.items.iter().map(value).collect::<Result<_, _>>()?,
                next_cursor: page.next_cursor,
                has_more: page.has_more,
            }))
        }
    }
}

fn read_json(file: Option<PathBuf>) -> Result<String, CliError> {
    match file.filter(|f| f.as_os_str() != "-") {
        Some(path) => Ok(std::fs::read_to_string(&path).map_err(|e| {
            Refusal::InvalidInput(format!("could not read {}: {e}", path.display()))
        })?),
        None => read_stdin(),
    }
}

/// Daisy's `arg_or_stdin`: a terminal on stdin is a usage error, not a hang.
fn read_stdin() -> Result<String, CliError> {
    if std::io::stdin().is_terminal() {
        return Err(CliError::Usage {
            message: "no handoff file and stdin is a terminal; pass a file or pipe the JSON in"
                .into(),
            kind: "MissingRequiredArgument".into(),
            help: String::new(),
        });
    }
    let mut buf = String::new();
    std::io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| CliError::Internal(format!("reading stdin: {e}")))?;
    Ok(buf)
}

pub(crate) fn items(v: Vec<impl Serialize>) -> Result<Outcome, CliError> {
    Ok(Outcome::Page(Page {
        items: v.into_iter().map(value).collect::<Result<_, _>>()?,
        next_cursor: None,
        has_more: false,
    }))
}

pub(crate) fn hand_off(
    ledger: &Ledger,
    db: &Path,
    id: i64,
    mut input: HandoffInput,
    read: Option<&Value>,
    dry_run: bool,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    if input.enters_ready()
        && let Some(words) = ledger.lane_words(id)?
    {
        input.or_words(words);
    }
    let head = if input.enters_ready() {
        // An unknown item is the write's to refuse.
        let item = ledger.work_get(id, &ledger.now()?)?.ok();
        let (wt, branch) = item
            .map(|i| (i.worktree_path, i.branch))
            .unwrap_or_default();
        observed_head(wt.as_deref(), branch.as_deref())?
    } else {
        None
    };
    if input.enters_ready()
        && let Some(at) = head.clone().or_else(|| input.commit.clone())
    {
        to_owner(ledger, id, &at, &mut input)?;
    }
    let done = input.status.as_deref() == Some("done");
    if (input.enters_ready() || done)
        && !dry_run
        && let Some(at) = head.as_ref().or(input.commit.as_ref())
    {
        let pr = input.pull_request.as_deref();
        tail::tests_by_ci(ledger, id, (pr, read), (at, done), actor)?;
    }
    let written = ledger.work_handoff(actor, id, &input, head.as_deref(), None, dry_run)??;
    let mut out = value(written)?;
    let blocks = input.status.as_deref() == Some("blocked");
    if !dry_run && (blocks || input.enters_ready()) {
        orchestrate::wake_for_lane(ledger, db, id);
    }
    out["unclosed_questions"] = json!(ledger.answered_in_chat(id)?);
    let ended = input.status.as_deref().is_some_and(work::is_terminal);
    if dry_run || !(ended || input.enters_ready()) {
        return one(out);
    }
    let item = ledger.work_get(id, &ledger.now()?)??;
    if ended {
        put_stopped(
            &mut out,
            procs::stop_in(ledger, id, item.worktree_path.as_deref()),
        );
        return one(out);
    }
    let _ = explain::start(db, id, actor);
    let wt = item.worktree_path.as_deref().map(Path::new);
    let wt = wt.filter(|wt| wt.is_absolute());
    let url = input.pull_request.as_deref().and_then(crate::checks::pr_of);
    let (Some(pr), Some(wt)) = (item.pr_ref.clone().or(url), wt) else {
        return one(out);
    };
    if let Some(at) = head.or(input.commit)
        && let Err(e) = crate::checks::same_steps(ledger, db, &item, &pr, &at)
    {
        out["pr_body_error"] = json!(ErrorBody::from_cli(&e).message);
    }
    out["reviewers"] = match crate::checks::request_reviewers(wt, &pr) {
        Ok(requested) => json!({"requested": requested}),
        Err(error) => json!({"error": error}),
    };
    one(out)
}

/// A ready handoff's `brief.check_by_hand` with each `owner:` finding a
/// recheck ruled fixed ([`review::owner_fixed`]) and each item the harness's
/// newest `cases` on `head` left for the owner (#360), once each; past the
/// brief's limit the lane's own items give way from the end. `next_action`
/// names how many. Never a refusal.
fn to_owner(
    ledger: &Ledger,
    work: i64,
    head: &str,
    input: &mut HandoffInput,
) -> Result<(), CliError> {
    let mut items = review::owner_fixed(ledger, work)?;
    let owner = items.len();
    let c = cases::on_head(ledger, work, head)?;
    let cases = c.as_ref().and_then(|c| c.rest.get("to_owner"));
    let cases = cases.and_then(Value::as_array).into_iter().flatten();
    items.extend(cases.filter_map(Value::as_str).map(String::from));
    items.truncate(BRIEF_ITEMS);
    if items.is_empty() {
        return Ok(());
    }
    let hand = &mut input.brief.get_or_insert_default().check_by_hand;
    hand.retain(|h| !items.contains(h));
    hand.truncate(BRIEF_ITEMS.saturating_sub(items.len()));
    hand.extend(items.iter().cloned());
    let mut said = Vec::new();
    if owner > 0 {
        said.push(format!(
            "{owner} `owner:` finding(s) the recheck says the fix answers, for the owner to confirm"
        ));
    }
    if items.len() > owner {
        let n = items.len() - owner;
        said.push(format!("{n} case(s) the harness could not see shown"));
    }
    let note = format!("check by hand: {}", said.join("; "));
    input.next_action = Some(match input.next_action.take() {
        Some(n) if n.contains("check by hand") => n,
        Some(n) if !n.trim().is_empty() => format!("{n}; {note}"),
        _ => note,
    });
    Ok(())
}

/// What [`procs::stop_in`] stopped as `stopped`, or why it could not as
/// `stop_error`; nothing when the lane had no worktree to look in.
pub(crate) fn put_stopped(out: &mut Value, stopped: Option<Result<Vec<procs::Stopped>, String>>) {
    match stopped {
        Some(Ok(stopped)) => out["stopped"] = json!(stopped),
        Some(Err(e)) => out["stop_error"] = json!(e),
        None => {}
    }
}

/// The commit the lane is on, read just before a ready handoff is written:
/// the tip of its `branch` (stack layers share one worktree, so `HEAD` may
/// be a later layer's), or `HEAD` when the item names no branch or the
/// worktree does not have it. None when the lane has no worktree or it is
/// gone (removed after a merge): there is nothing to compare with. A
/// worktree that is there and cannot be read refuses, so a broken checkout
/// is not a pass.
pub(crate) fn observed_head(
    worktree: Option<&str>,
    branch: Option<&str>,
) -> Result<Option<String>, Refusal> {
    // A relative path would be read against this process's directory.
    let Some(wt) = worktree
        .map(Path::new)
        .filter(|wt| wt.is_absolute() && wt.is_dir())
    else {
        return Ok(None);
    };
    // One or two calls, so plain `git`: finding the real binary costs one too.
    let (bin, deadline) = (Path::new("git"), Instant::now() + HEAD_TIMEOUT);
    let tip = match branch {
        Some(b) => git::commit(bin, wt, &format!("refs/heads/{b}"), deadline),
        None => Ok(None),
    };
    tip.and_then(|tip| match tip {
        Some(tip) => Ok(tip),
        None => git::head(bin, wt, deadline),
    })
    .map(Some)
    .map_err(|e| {
        Refusal::InvalidInput(format!(
            "could not read the commit in {}: {e}",
            wt.display()
        ))
    })
}

/// `--repo` as `owner/name`: given so, as it is; a path to a git checkout,
/// the `owner/name` its `origin` remote's URL ends in.
pub(crate) fn resolve_repo(repo: String) -> Result<String, CliError> {
    if work::repo_slug_ok(&repo) {
        return Ok(repo);
    }
    let deadline = Instant::now() + HEAD_TIMEOUT;
    let args = ["remote", "get-url", "origin"];
    let url = git::git(Path::new("git"), Path::new(&repo), &args, deadline, 4096)
        .ok()
        .map(|(out, _)| String::from_utf8_lossy(&out).trim().to_string());
    let slug = url.as_deref().and_then(|u| {
        let (_, path) = u.split_once("://").or_else(|| u.split_once(':'))?;
        let mut parts = path
            .trim_end_matches('/')
            .trim_end_matches(".git")
            .rsplit('/');
        let (name, owner) = (parts.next()?, parts.next()?);
        Some(format!("{owner}/{name}")).filter(|s| work::repo_slug_ok(s))
    });
    slug.ok_or_else(|| {
        refuse(format!(
            "--repo must be owner/name or a path to a git checkout whose origin remote ends in owner/name, got '{repo}'"
        ))
    })
}

pub(crate) fn value(v: impl Serialize) -> Result<Value, CliError> {
    serde_json::to_value(v).map_err(|e| CliError::Internal(e.to_string()))
}

pub(crate) fn one(v: impl Serialize) -> Result<Outcome, CliError> {
    Ok(Outcome::One(value(v)?))
}

/// The issue's text the caller hands in: JSON `{title, body}` (what
/// `gh issue view --json title,body` prints), a non-empty title, at most
/// [`SOURCE_TEXT_BYTES`].
fn supplied_text(path: &Path) -> Result<Value, CliError> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Text {
        title: String,
        body: String,
    }
    let bad = |why: String| refuse(format!("--source-text-file {}: {why}", path.display()));
    let raw = crate::checks::text_file(path, SOURCE_TEXT_BYTES).map_err(bad)?;
    let t: Text = serde_json::from_str(&raw).map_err(|e| bad(e.to_string()))?;
    if t.title.trim().is_empty() {
        return Err(bad("the title is empty".into()));
    }
    Ok(json!({"title": t.title, "body": t.body, "from": "caller"}))
}

const SOURCE_TEXT_BYTES: usize = 64 * 1024;

/// A github lane's issue as `gh` reads it now (`from: harness`), else the
/// caller's text, else why gh could not (`{error}`): a lane starts either
/// way, and its review is told which. A bot's lane has the task Chaperone ships. A lane of another source has only the
/// caller's text, or none; `work create` refuses a github one whose
/// `source_id` is not `owner/repo#N`.
fn source_text(item: &WorkItem, supplied: Option<Value>) -> Option<Value> {
    if item.source == bots::SOURCE {
        let bot = bots::named(bots::of_key(item.source_id.as_deref()?)?);
        return Some(match bot {
            Ok(bot) => json!({"title": bot.title, "body": bot.task, "from": "chaperone"}),
            Err(gone) => json!({"error": gone.to_string()}),
        });
    }
    let Some((repo, n)) = item
        .source_id
        .as_deref()
        .filter(|_| item.source == "github")
        .and_then(|s| s.rsplit_once('#'))
    else {
        return supplied;
    };
    let read = github_issue(repo, n);
    Some(read.unwrap_or_else(|e| supplied.unwrap_or_else(|| json!({"error": e}))))
}

pub(crate) fn github_issue(repo: &str, n: &str) -> Result<Value, String> {
    let fields = "title,body,author,createdAt";
    let args = ["issue", "view", n, "-R", repo, "--json", fields];
    let out = child::cli("gh", OsStr::new("gh"), &args, FORGE_TIMEOUT, "")?;
    let v: Value = serde_json::from_str(&out).map_err(|e| format!("gh issue view: {e}"))?;
    Ok(
        json!({"title": v["title"], "body": v["body"], "from": "harness",
        "author": v["author"]["login"], "created_at": v["createdAt"]}),
    )
}

/// [`take_sweep`] now.
pub fn sweep_due(db: &Path) -> Result<bool, CliError> {
    Ok(take_sweep(db, unix_now())?)
}

fn unix_now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs())
}

fn closed_lately(db: &Path, now: u64) -> BTreeMap<String, u64> {
    let text = std::fs::read(cleanup::beside(db, ".closed")).unwrap_or_default();
    let mut closed: BTreeMap<String, u64> = serde_json::from_slice(&text).unwrap_or_default();
    closed.retain(|_, at| *at <= now && now - *at < CLOSED_EVERY);
    closed
}

/// Each repo's PRs in one GraphQL query, to spare GitHub's points.
pub fn sweep_merged(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    from: &str,
) -> Result<Value, CliError> {
    let herdr = OsStr::new("herdr");
    let filter = WorkFilter::default();
    let (mut lanes, mut cursor) = (Vec::new(), None);
    loop {
        let page = ledger.work_list(&filter, MAX_LIMIT, cursor.as_deref(), &ledger.now()?)??;
        lanes.extend(page.items);
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let now = unix_now();
    let mut shut = closed_lately(db, now);
    let mut asked = Vec::new();
    for item in lanes.iter().filter(|item| !holds(actor, item)) {
        let pr = item.pr_ref.as_ref().filter(|pr| work::pr_ref_ok(pr));
        if let Some(pr) = pr.filter(|pr| !shut.contains_key(*pr))
            && ledger.lane_page(item.id)?.merged.is_none()
        {
            asked.push(pr.clone());
        }
    }
    let pulls = lanes::pulls(&asked, PULL_FIELDS, 0);
    let mut waits = None;
    let (mut recorded, mut open, mut closed, mut skipped, mut errors) =
        (vec![], vec![], vec![], vec![], vec![]);
    for item in lanes {
        let (id, Some(pr)) = (item.id, item.pr_ref.clone()) else {
            continue;
        };
        let entry = json!({"work_id": id, "pr": pr});
        let held = holds(actor, &item);
        let seen = match ledger.lane_page(id)?.merged {
            _ if held => Seen::Skipped("the caller holds the lane"),
            Some(sha) if runs_told(ledger, &item, &sha)? => {
                Seen::Skipped("merge recorded; its agent hands off done")
            }
            Some(sha) => Seen::Merged(sha),
            None if shut.contains_key(&pr) => Seen::Closed,
            None => sweep_one(ledger, actor, &item, &pr, pulls.get(&pr))?,
        };
        match seen {
            Seen::Merged(sha) => match merge::finish(ledger, actor, herdr, id, &pr, &sha, from) {
                Ok(done) => {
                    let mut entry = json!({"work_id": id, "pr": pr, "merge_sha": sha});
                    put_done(&mut entry, done, "sweep");
                    recorded.push(entry);
                }
                Err(error) => errors.push(json!({"work_id": id, "pr": pr, "error": error})),
            },
            Seen::Open => open.push(entry),
            Seen::Closed => {
                shut.entry(pr).or_insert(now);
                closed.push(entry);
            }
            Seen::Skipped(why) => skipped.push(json!({"work_id": id, "pr": pr, "why": why})),
            Seen::Failed(error) if is_limit(&error) => {
                waits = github::waits(Api::Graphql).or(Some(error));
            }
            Seen::Failed(error) => errors.push(json!({"work_id": id, "pr": pr, "error": error})),
        }
    }
    cleanup::write_beside(db, ".closed", &json!(shut))?;
    Ok(
        json!({"recorded": recorded, "open": open, "closed": closed, "skipped": skipped,
        "errors": errors, "waits": waits, "updates": update::run(ledger, db, actor)?,
        "cleanup": cleanup::run(ledger, db)?, "builds": cleanup::builds(ledger, db)?}),
    )
}

fn runs_told(ledger: &Ledger, item: &WorkItem, sha: &str) -> Result<bool, CliError> {
    Ok(item.lease_state == "active"
        && merge::told(ledger, item.id, sha).map_err(CliError::Internal)?
        && !merge::agent_gone(OsStr::new("herdr"), item))
}

fn holds(actor: &Actor, item: &WorkItem) -> bool {
    item.session.is_some() && (&item.agent, &item.session) == (&actor.agent, &actor.session)
}

fn put_done(out: &mut Value, done: merge::Done, by: &str) {
    let (done_by, told, tell_error, stopped) = match done {
        merge::Done::Was => ("already", false, None, None),
        merge::Done::HandedOff(stopped) => (by, false, None, stopped),
        merge::Done::ByLane(told) => ("lane", told.is_ok(), told.err(), None),
    };
    out["done_by"] = json!(done_by);
    out["told"] = json!(told);
    out["tell_error"] = json!(tell_error);
    put_stopped(out, stopped);
}

/// Not for the lane's own holder, which hands off itself.
fn tell(
    ledger: &Ledger,
    actor: &Actor,
    item: &WorkItem,
    recorded: Recorded,
) -> Result<Value, CliError> {
    let herdr = OsStr::new("herdr");
    let sha = recorded.payload.rest["merge_sha"].as_str();
    let sha = sha.unwrap_or_default().to_string();
    let pr = recorded.payload.rest["pr"].as_str();
    let pr = pr.unwrap_or_default().to_string();
    let told = runs_told(ledger, item, &sha)?;
    let mut out = value(recorded)?;
    if told || work::is_terminal(&item.status) || holds(actor, item) {
        return Ok(out);
    }
    let from = "chaperone work merged";
    match merge::finish(ledger, actor, herdr, item.id, &pr, &sha, from) {
        Ok(done) => put_done(&mut out, done, "merged"),
        Err(error) => out["done_error"] = json!(error),
    }
    Ok(out)
}

/// What the sweep found of one lane's PR.
enum Seen {
    /// Merged, and recorded, as this commit.
    Merged(String),
    Open,
    /// Closed unmerged.
    Closed,
    Skipped(&'static str),
    Failed(String),
}

fn sweep_one(
    ledger: &Ledger,
    actor: &Actor,
    item: &WorkItem,
    pr: &str,
    read: Option<&Result<Value, String>>,
) -> Result<Seen, CliError> {
    let v = match read {
        Some(Ok(v)) => v,
        Some(Err(e)) => return Ok(Seen::Failed(e.clone())),
        None => return Ok(Seen::Failed(format!("{pr} is not owner/repo#N"))),
    };
    Ok(match v["state"].as_str() {
        Some("OPEN") => Seen::Open,
        Some("CLOSED") => Seen::Closed,
        _ => match record_viewed(ledger, actor, item, pr, v, None, false) {
            Ok(Ok(_)) => Seen::Merged(v["mergeCommit"]["oid"].as_str().unwrap_or_default().into()),
            Ok(Err(r)) | Err(CliError::Refused(r)) => Seen::Failed(format!("refused: {r}")),
            Err(e) => return Err(e),
        },
    })
}

/// A stamped lane's merge, as GitHub shows it (#308); the owner may name a PR
/// of any branch.
fn merged_on_github(
    ledger: &Ledger,
    actor: &Actor,
    item: &WorkItem,
    pr: &str,
    patch_id: Option<String>,
) -> Result<Result<Recorded, Refusal>, CliError> {
    let (repo, n) = match pr.rsplit_once('#') {
        Some(ref_) if work::pr_ref_ok(pr) => ref_,
        _ => return Err(refuse(format!("--pr must be owner/repo#N, got {pr}"))),
    };
    let owner = ledger.is_owner(actor, item.id)?;
    if let Some(held) = item
        .pr_ref
        .as_deref()
        .filter(|h| !owner && !h.eq_ignore_ascii_case(pr))
    {
        return Err(refuse(format!("{pr} is not the lane's PR {held}")));
    }
    let v = pr_view(repo, n).map_err(CliError::Internal)?;
    record_viewed(ledger, actor, item, pr, &v, patch_id, owner)
}

const PULL_FIELDS: &str =
    "state headRefName headRefOid isCrossRepository mergeCommit { oid } mergedAt";

/// `gh pr view` of PR `n` in `repo`, with what a merge record needs.
fn pr_view(repo: &str, n: &str) -> Result<Value, String> {
    let fields = "state,headRefName,headRefOid,isCrossRepository,mergeCommit,mergedAt";
    let args = ["pr", "view", n, "-R", repo, "--json", fields];
    let out = child::cli("gh", OsStr::new("gh"), &args, FORGE_TIMEOUT, "")?;
    serde_json::from_str(&out).map_err(|e| format!("gh pr view: {e}"))
}

/// Records `pr` of the lane as merged from GitHub's answer `v` once it is
/// in the lane's repo, merged and, unless the `owner` named it, from the
/// lane's branch.
fn record_viewed(
    ledger: &Ledger,
    actor: &Actor,
    item: &WorkItem,
    pr: &str,
    v: &Value,
    patch_id: Option<String>,
    owner: bool,
) -> Result<Result<Recorded, Refusal>, CliError> {
    let repo = pr.rsplit_once('#').map_or(pr, |(r, _)| r);
    let (lane_repo, lane_branch) = (
        item.repo_slug.as_deref().unwrap_or("(none)"),
        item.branch.as_deref().unwrap_or("(none)"),
    );
    let branch = v["headRefName"].as_str().unwrap_or_default();
    let why = if !item
        .repo_slug
        .as_deref()
        .is_some_and(|r| r.eq_ignore_ascii_case(repo))
    {
        format!("is not in the lane's repo {lane_repo}")
    } else if v["isCrossRepository"] != json!(false) {
        "has its head in another repository on GitHub".into()
    } else if !owner && item.branch.as_deref() != Some(branch) {
        format!("has head branch {branch} on GitHub, not the lane's branch {lane_branch}")
    } else if v["state"] != "MERGED" {
        "is not merged on GitHub".into()
    } else {
        String::new()
    };
    if !why.is_empty() {
        return Err(refuse(format!("{pr} {why}")));
    }
    let head = v["headRefOid"].as_str().unwrap_or_default().to_string();
    let input = MergedInput {
        patch_id,
        ..merge::merged_input(item.id, pr, head, v)
    };
    let take = |dry_run: bool| {
        let take = UpdateInput {
            pr_ref: Some(pr.into()),
            ..UpdateInput::default()
        };
        ledger.work_update(actor, item.id, &take, None, None, dry_run)
    };
    let held = item.pr_ref.as_deref();
    let replaces = owner && !held.is_some_and(|h| h.eq_ignore_ascii_case(pr));
    if replaces {
        take(true)??;
    }
    Ok(match ledger.work_merged(actor, &input)? {
        Err(Refusal::InvalidInput(m)) if m == never_held(item.id, pr) => {
            take(false)??;
            ledger.work_merged(actor, &input)?
        }
        Ok(r) if replaces => {
            take(false)??;
            Ok(r)
        }
        r => r,
    })
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    /// The lane's branch tip is read, else the worktree's HEAD; a lane with
    /// no worktree, one that is gone or a relative path has none; a
    /// directory that is no repository refuses.
    #[test]
    fn observed_head_reads_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().to_str().unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(wt)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        assert_eq!(observed_head(None, None).unwrap(), None);
        let gone = dir.path().join("gone");
        assert_eq!(observed_head(gone.to_str(), None).unwrap(), None);
        assert_eq!(observed_head(Some("."), None).unwrap(), None);
        let Err(Refusal::InvalidInput(why)) = observed_head(Some(wt), None) else {
            panic!("a directory that is no repository was read");
        };
        assert!(why.starts_with("could not read the commit in "), "{why}");
        git(&["init", "-q", "-b", "layer-1"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        let one = git(&["rev-parse", "HEAD"]);
        assert_eq!(observed_head(Some(wt), None).unwrap(), Some(one.clone()));
        // A stack's next layer is checked out: the lower layer is still at
        // its own tip, and a branch the worktree lacks reads HEAD.
        git(&["checkout", "-q", "-b", "layer-2"]);
        git(&["commit", "-q", "--allow-empty", "-m", "two"]);
        let two = git(&["rev-parse", "HEAD"]);
        assert_ne!(one, two);
        assert_eq!(observed_head(Some(wt), Some("layer-1")).unwrap(), Some(one));
        assert_eq!(observed_head(Some(wt), Some("gone")).unwrap(), Some(two));
    }
}
