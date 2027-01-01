//! `chaperone hook <event>`: the plugin's Claude Code hooks, in a session
//! started with `CHAPERONE_WORK`, for the lane it claimed last, else that
//! one, on a schema 2 pipeline. Denies `gh pr merge` and `work ready
//! --yes`, may block a stop or a prompt, and ends a full-login session's turn
//! ([`stopped`]) and that of a bot's run that is cancelled or past its token
//! limit ([`past_limit`]); anything else prints nothing. A lane that ended keeps the denials. In a repo's
//! orchestrator session (`CHAPERONE_ORCHESTRATOR`), see [`orchestrator`].

use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chaperone_core::bots;
use chaperone_core::checks::{AttentionInput, NOTE_CHARS};
use chaperone_core::holds::Hold;
use chaperone_core::ledger::{Actor, Ledger, LedgerError};
use chaperone_core::merge::prompt_agent;
use chaperone_core::orchestrators::{CHAT_CONTEXT, Orchestrator};
use chaperone_core::pipeline::sha_prefix_eq;
use chaperone_core::procs::stop_in;
use chaperone_core::review::source_text;
use chaperone_core::usage::last_model;
use chaperone_core::work::{HandoffInput, UpdateInput, WorkItem, api_blocked, is_terminal};
use serde_json::{Value, json};

use crate::checks::{ask_words, daisy_here, lane_pipeline};
use crate::cli::{ActorArgs, HookEvent};
use crate::inbox::unbroken;
use crate::merge::in_agent_session;
use crate::old_hooks;
use crate::orchestrate;
use crate::plans::session_full;
use crate::said;
use crate::tui::ASKS_FOR_WORK;
use crate::work::observed_head;
use crate::worktree::outside_review;

/// How long `stop` waits on its usage write after its answer is printed,
/// inside the hook's timeout.
const USAGE_DEADLINE: Duration = Duration::from_secs(5);
const SLOW: &str = "the count took too long";

/// The error kinds a lane is resumed after (#415): Claude Code sends
/// `server_error` for a 5xx, a 529 overloaded and a network failure.
const RESUMED: &[&str] = &["server_error", "overloaded"];

/// The waits, in seconds, before each resume of one streak; their count
/// is the bound. `CHAPERONE_RESUME_WAIT` overrides both, for tests.
const RESUME_WAITS: [u64; 2] = [60, 180];

const PROFILE_DEADLINE: Duration = Duration::from_secs(5);
const VERIFY_BYTES: u64 = 1 << 20;

pub fn run(event: HookEvent, db: &Path) -> ! {
    let mut usage = None;
    let input = input(event).unwrap_or_default();
    let out = answer(event, db, &input, &mut usage);
    if let Some(out) = stopped(event, db, &input, out.as_ref()).or(out) {
        println!("{out}");
    }
    // A resume runs minutes after its hook, when the session may have newer hooks.
    if input.is_object() && !matches!(event, HookEvent::Resume) && !read_only() {
        old_hooks::keep(db);
    }
    if let Some((work, project)) = usage {
        let _ = report_usage(db, work, project);
    }
    std::process::exit(0)
}

fn input(event: HookEvent) -> Option<Value> {
    if !in_agent_session() {
        return None;
    }
    if let HookEvent::Resume = event {
        let input: Value = serde_json::from_str(&std::env::var("CHAPERONE_RESUME").ok()?).ok()?;
        std::thread::sleep(Duration::from_secs(input["wait"].as_u64()?));
        return Some(input);
    }
    serde_json::from_reader(std::io::stdin()).ok()
}

/// Any of these: the session does not run on its config directory's login. A hook is never given
/// CLAUDE_CODE_OAUTH_TOKEN (code.claude.com/docs/en/hooks); who moves a chat to another account
/// by it sets the first of these too.
const OTHER_LOGIN: &[&str] = &[
    "CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

/// Claude Code keeps what was sent, and what `out` asks, in the chat.
fn stopped(event: HookEvent, db: &Path, input: &Value, out: Option<&Value>) -> Option<Value> {
    let asks = match event {
        HookEvent::ToolBatch | HookEvent::Prompt => input.is_object(),
        HookEvent::Stop => out.is_some(),
        HookEvent::StopFailure => input["error"] == "rate_limit",
        _ => false,
    };
    let ended = |o: &Value| {
        o["continue"] == false || matches!(event, HookEvent::Prompt) && o["decision"] == "block"
    };
    if !asks || out.is_some_and(ended) {
        return None;
    }
    let actor = ActorArgs::default().resolve();
    let session = actor.session.clone()?;
    let newest = || {
        let ledger = Ledger::open_read_only(db).ok()?;
        ledger.session_holds(Some(&session)).ok()?.pop()
    };
    let is_prompt = matches!(event, HookEvent::Prompt);
    let mut last: Option<Hold> = is_prompt.then(newest).flatten();
    let was = last.as_ref().filter(|h| h.on);
    let said = || last_model(Path::new(input["transcript_path"].as_str()?)).ok()?;
    let model = input["model"].as_str().map(String::from).or_else(said);
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let set = |k: &&str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    let full = match OTHER_LOGIN.iter().any(set) {
        true => None,
        false => session_full(db, config_dir.clone(), model.as_deref()),
    };
    let Some(full) = full else {
        if let Some(was) = was {
            let on = Hold {
                on: false,
                ..was.clone()
            };
            let _ = Ledger::open(db).ok()?.session_hold(&actor, &on);
        }
        return None;
    };
    last = last.or_else(newest);
    let ledger = Ledger::open(db).ok()?;
    let now = ledger.now().ok()?;
    if last.as_ref().is_some_and(|h| h.until.as_ref() > Some(&now)) {
        return None;
    }
    let repo = std::env::var("CHAPERONE_ORCHESTRATOR").ok();
    let hold = Hold {
        on: true,
        agent: match &repo {
            Some(repo) => orchestrate::agent_name(repo),
            None => actor.agent.clone()?,
        },
        work: match repo {
            Some(_) => None,
            None => Some(ledger.work_claimed_last(&actor).ok()?.or_else(spawned)?),
        },
        session,
        login: full.id,
        account: full.login,
        config_dir,
        model,
        why: full.why,
        resets_at: full.resets_at,
        until: None,
    };
    // Not recorded, not stopped (#588): `queue run` goes on only with what the ledger holds.
    // A subagent's session goes on when its parent has room.
    let same = |h: &Hold| h.on && h.resets_at == hold.resets_at && h.model == hold.model;
    if input["agent_id"].is_null() && !last.as_ref().is_some_and(same) {
        ledger.session_hold(&actor, &hold).ok()?.ok()?;
    }
    let mut why = format!(
        "Chaperone stopped this session before its next model call: Claude account {} has no \
         room, {}. It goes on by itself once there is.",
        hold.account, hold.why
    );
    if let Some(work) = hold.work {
        why += &format!(
            " The owner lets it go on now with `chaperone work go-on {work}`, or tells another \
             agent to in its chat, which runs that with `--said`."
        );
    }
    if let Some(reason) = out.and_then(|o| o["reason"].as_str()) {
        why += &format!("\nWhen it goes on: {reason}");
    }
    Some(json!({"continue": false, "stopReason": why}))
}

pub fn spawned() -> Option<i64> {
    std::env::var("CHAPERONE_WORK").ok()?.parse().ok()
}

/// The lane of the session started on item `spawned`, which may have claimed
/// the next one since.
pub fn lane_now(ledger: &Ledger, actor: &Actor, spawned: i64) -> Option<WorkItem> {
    let work = ledger.work_claimed_last(actor).ok()?.unwrap_or(spawned);
    ledger.work_get(work, &ledger.now().ok()?).ok()?.ok()
}

fn read_only() -> bool {
    std::env::var_os("DAISY_CLI_READONLY").is_some_and(|v| v == "1")
}

/// The lane session's own tokens, recorded every turn without the lane
/// asking, from its transcript's folder only (a whole ~/.claude scan can
/// pass the hook's timeout), once the answer is out. A writable open, so
/// never under `DAISY_CLI_READONLY=1`. A busy ledger is left after
/// [`USAGE_DEADLINE`]: each event is its own transaction, so only whole
/// ones are written, and the next turn adds the rest. Ok is why there can be none all the same.
fn report_usage(db: &Path, work: i64, project: PathBuf) -> Result<&'static str, String> {
    if read_only() {
        return Ok("DAISY_CLI_READONLY is set");
    }
    let db = db.to_path_buf();
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let report = |l: Ledger| l.usage_report(&ActorArgs::default().resolve(), work, &project);
        let slow = |e: &LedgerError| {
            matches!(e, LedgerError::Sqlite(e)
                if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy))
        };
        let _ = done.send(match Ledger::open(&db).and_then(report) {
            Ok(Ok(_)) => Ok("no transcript of its worktree has any"),
            Ok(Err(refused)) => Err(refused.to_string()),
            // A write gives up on the lock as this wait ends, so either can be first.
            Err(e) if slow(&e) => Ok(SLOW),
            Err(e) => Err(e.to_string()),
        });
    });
    let ended = wait.recv_timeout(USAGE_DEADLINE);
    ended.unwrap_or(Ok(SLOW))
}

/// The hook's answer; for `stop` on a lane it reads, `usage` is set to the
/// lane and its transcript's folder.
fn answer(
    event: HookEvent,
    db: &Path,
    input: &Value,
    usage: &mut Option<(i64, PathBuf)>,
) -> Option<Value> {
    if input.is_null() {
        return None;
    }
    if let Ok(repo) = std::env::var("CHAPERONE_ORCHESTRATOR") {
        return orchestrator(event, db, input, &repo);
    }
    let spawned = spawned()?;
    let ledger = match event {
        HookEvent::StopFailure | HookEvent::Prompt | HookEvent::Resume => Ledger::open(db),
        _ => Ledger::open_read_only(db),
    }
    .ok()?;
    let actor = ActorArgs::default().resolve();
    let mut item = lane_now(&ledger, &actor, spawned)?;
    let work = item.id;
    let of_bot = item.source == bots::SOURCE;
    if matches!(event, HookEvent::ToolBatch) && !of_bot {
        return None;
    }
    if lane_pipeline(&item).ok()?.schema < 2 {
        return None;
    }
    // A lane can do all its work in one turn, so the limit is checked within it too (#842).
    let limits = of_bot && matches!(event, HookEvent::ToolBatch | HookEvent::Stop) && !read_only();
    let counted = (limits && !is_terminal(&item.status)).then(|| {
        let project = input["transcript_path"].as_str().map(Path::new);
        let project = project.and_then(Path::parent);
        let project = project.ok_or("the hook was given no transcript")?;
        report_usage(db, work, project.into())
    });
    if counted.is_some() {
        // It can have become ready meanwhile.
        item = ledger.work_get(work, &ledger.now().ok()?).ok()?.ok()?;
    }
    if is_terminal(&item.status) && !matches!(event, HookEvent::PreBash) {
        return match (event, item.status.as_str()) {
            (HookEvent::Stop, "done") if input["stop_hook_active"] != true => {
                move_on(&ledger, work)
            }
            // What the stop ended says so, and the session would go on with it.
            (HookEvent::ToolBatch, "cancelled") if of_bot => {
                let why = "Chaperone stopped this session: its run of a bot is cancelled.";
                let answers = ledger.prompted_since_cancel(work).ok()?;
                (!answers).then(|| json!({"continue": false, "stopReason": why}))
            }
            (HookEvent::Prompt, "cancelled") if of_bot => {
                let prompt = input["prompt"].as_str()?.trim_start();
                if TOOL_PROMPTS.iter().any(|t| prompt.starts_with(t)) {
                    let reason = "this run of a bot is cancelled";
                    return Some(json!({"decision": "block", "reason": reason}));
                }
                record_prompt(&ledger, &actor, work, prompt);
                None
            }
            _ => None,
        };
    }
    if let Some(counted) = counted {
        // Within a turn the next batch counts again.
        let counted = matches!(event, HookEvent::Stop).then_some(counted);
        if let Some(stop) = past_limit(db, &ledger, &actor, &item, counted) {
            return Some(stop);
        }
    }
    let head = || observed_head(item.worktree_path.as_deref(), item.branch.as_deref());
    match event {
        HookEvent::SessionStart => {
            let page = ledger.lane_page(work).ok()?;
            let gates = page.gates.iter().flat_map(|g| &g.gates);
            let failing: Vec<&str> = gates
                .filter(|g| !g.passed)
                .map(|g| g.gate.as_str())
                .collect();
            let at = head().ok().flatten();
            let title: String = item.title.chars().take(200).collect();
            let mut context = format!(
                "Chaperone lane: work {work}, \"{title}\", status {}, pipeline {}.\n\
                 Branch {}, head {}, PR {}.\n\
                 Ready gates not passing yet: {}.\n\
                 Commands: `chaperone check run plan --work {work} --file <plan>`, \
                 `chaperone verify --work {work} --hand-off --smoke <script>` (it runs the smoke, opens \
                 the PR and hands off ready; no `--smoke` where the base profile declares \
                 `[smoke]`). The owner merges.",
                item.status,
                item.pipeline_id.as_deref().unwrap_or("none"),
                item.branch.as_deref().unwrap_or("none"),
                at.as_deref().unwrap_or("none"),
                item.pr_ref.as_deref().unwrap_or("none"),
                match failing.is_empty() {
                    true => "none".into(),
                    false => failing.join(", "),
                },
            );
            if item.source == bots::SOURCE {
                let task = source_text(&ledger, work).ok()?;
                context += &format!(
                    "\nThis lane is a run of a bot Chaperone ships. It has no issue. Chaperone's task \
                     for it, which is your goal:\n{}",
                    task["body"].as_str().unwrap_or("not stored: ask the owner")
                );
            }
            for told in unread_answers(db, &actor, work) {
                context += &format!("\n{told}");
            }
            Some(json!({"hookSpecificOutput": {
                "hookEventName": "SessionStart", "additionalContext": context}}))
        }
        HookEvent::PreBash => {
            let command = input["tool_input"]["command"].as_str()?;
            let run = without_texts(command);
            let parts = commands(&run);
            let starts = |seq: &[&str]| commands(command).iter().any(|p| p.starts_with(seq));
            let ready = ["chaperone", "work", "ready"];
            let said = |arg: &&str| {
                let flag = arg.split('=').next();
                flag == Some("--said")
            };
            let reason = if merges(&run) {
                format!(
                    "The owner merges. Once they said yes in this chat: `chaperone merge --work \
                     {work} --said \"<their words>\"`. {ONLY_TEXT}"
                )
            } else if parts.iter().any(|p| {
                let id = || p.get(3).and_then(|id| id.parse().ok());
                let yes = || id().is_some_and(|id| said::readies(&ledger, id));
                p.starts_with(&ready) && p.contains(&"--yes") && !p.iter().any(said) && !yes()
            }) {
                format!(
                    "`work ready --yes` is the owner's override. Run `chaperone verify --work \
                     {work}` and hand off ready, or once they said yes in this chat add `--said \
                     \"<their words>\"`. {ONLY_TEXT}"
                )
            } else if bots::reads_every_repo(&item) && posts(&run) {
                format!(
                    "This run reads private repos, so only what checks the text for their names \
                     posts: `chaperone verify --work {work}` pushes and opens the PR, `chaperone bots \
                     propose` opens its one issue. {ONLY_TEXT}"
                )
            } else if starts(&["chaperone", "verify"]) {
                let ask = ask_words(&ledger, work).ok()?.unwrap_or_default();
                let context = format!("Commit nothing until verify ends. {ask}");
                return Some(json!({"hookSpecificOutput": {
                    "hookEventName": "PreToolUse", "additionalContext": context.trim_end()}}));
            } else {
                return None;
            };
            Some(deny(&reason))
        }
        HookEvent::Stop => {
            let project = input["transcript_path"].as_str().map(Path::new);
            *usage = project.and_then(Path::parent).map(|p| (work, p.into()));
            let moved = || -> Option<String> {
                if input["stop_hook_active"] == true {
                    return None;
                }
                let handoff = ledger.work_handoffs(work).ok()?.pop()?.handoff;
                let commit = handoff
                    .commit
                    .as_deref()
                    .filter(|_| handoff.enters_ready())?;
                let head = head().ok()??;
                (!sha_prefix_eq(commit, &head, 7..=64, false)).then(|| {
                    format!(
                        "The branch moved to {head} after your ready handoff on {commit}. Run \
                         `chaperone verify --work {work}` and hand off again."
                    )
                })
            };
            let unasked = || -> Option<String> {
                let handed = ledger.work_handoffs(work).ok()?.pop();
                let handoff = handed.map(|h| h.handoff).unwrap_or_default();
                if input["stop_hook_active"] == true || !needs_someone(&item, &handoff) {
                    return None;
                }
                let questions = ledger.questions(Some((work, &actor))).ok()?;
                let asked = questions
                    .iter()
                    .filter(|q| q.work_id == Some(work))
                    .any(|q| {
                        let answer = q.answer.as_ref();
                        answer.is_none_or(|a| a.at > item.updated_at)
                    });
                (!asked).then(|| {
                    format!(
                        "This lane needs someone, and no question of this lane is \
                         open, so nobody is told. Ask it: `chaperone ask --work {work} --to owner \
                         --reason <question.id> \"<question>\" --recommend \"<answer, and why>\" \
                         --checked \"<what you checked>\" \
                         --blocks \"<part of the done-when>\"` (`--to orchestrator` when no \
                         person has to decide; `chaperone ask --help` lists the reasons). If the \
                         lane waits for something else, hand off again with what in `blockers`."
                    )
                })
            };
            // Each is marked read, so it blocks once (#496).
            let mut reasons = unread_answers(db, &actor, work);
            reasons.extend(moved());
            reasons.extend(unasked());
            (!reasons.is_empty())
                .then(|| json!({"decision": "block", "reason": reasons.join("\n")}))
        }
        HookEvent::StopFailure => {
            let kind = input["error"].as_str()?;
            // Before the attention, so a repeat stop on the same session replays.
            let session = input["session_id"].as_str().map(String::from);
            if kind == "rate_limit"
                && session.is_some()
                && session != item.cli_session_id
                && held(&item, &actor)
            {
                let update = UpdateInput {
                    cli_session_id: session,
                    ..UpdateInput::default()
                };
                let _ = ledger.work_update(&actor, work, &update, None, None, false);
            }
            let record = AttentionInput {
                work,
                kind: "stopped".into(),
                by: "orchestrator".into(),
                note: Some(kind.into()),
                ..AttentionInput::default()
            };
            let _ = ledger.attention_record(&actor, &record);
            let (after, nudges) = ledger.nudge_streak(work).ok()?;
            let wait = RESUME_WAITS.get(nudges as usize);
            let resumes = RESUMED.contains(&kind) && held(&item, &actor);
            let Some(wait) = wait.filter(|_| resumes) else {
                orchestrate::wake_for_lane(&ledger, db, work);
                return None;
            };
            let wait = std::env::var("CHAPERONE_RESUME_WAIT")
                .ok()
                .and_then(|w| w.parse().ok())
                .unwrap_or(*wait);
            let resume = json!({"after": after, "nudges": nudges, "error": kind, "wait": wait});
            let _ = Command::new(std::env::current_exe().ok()?)
                .arg("--db")
                .arg(db)
                .args(["hook", "resume"])
                .env("CHAPERONE_RESUME", resume.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn();
            None
        }
        HookEvent::Resume => {
            let nudges = input["nudges"].as_i64()?;
            let streak = (input["after"].as_i64(), nudges);
            if !held(&item, &actor) || ledger.nudge_streak(work).ok()? != streak {
                return None;
            }
            let (error, n, of) = (input["error"].as_str()?, nudges + 1, RESUME_WAITS.len());
            let record = AttentionInput {
                work,
                kind: "nudged".into(),
                by: "orchestrator".into(),
                note: Some(format!("auto-resume {n}/{of} after {error}")),
                idempotency_key: Some(format!("resume-{}-{n}", streak.0.unwrap_or(0))),
                ..AttentionInput::default()
            };
            if ledger
                .attention_record(&actor, &record)
                .ok()?
                .ok()?
                .replayed
            {
                return None;
            }
            let prompt = format!(
                "Chaperone (auto-resume {n}/{of}): your turn ended on {error}. Carry on where \
                 you left off."
            );
            if prompt_agent(OsStr::new("herdr"), item.agent.as_deref()?, &prompt).is_err() {
                orchestrate::wake_for_lane(&ledger, db, work);
            }
            None
        }
        HookEvent::ToolBatch => None,
        HookEvent::Prompt => {
            if api_blocked(&item) {
                let _ = ledger.work_lift_api_block(&actor, work).ok()?;
            }
            let prompt = input["prompt"].as_str()?.trim_start();
            // `queue run` reads it as the start's first prompt (#525); `spawn`'s `/mcp` is none.
            if item.status == "claimed" && held(&item, &actor) && !prompt.starts_with("/mcp ") {
                let _ = ledger.work_heartbeat(&actor, work, None, false);
            }
            if let Some(id) = prompt
                .strip_prefix("Chaperone (answer ")
                .or_else(|| prompt.strip_prefix("Chaperone (told "))
                .and_then(|p| p.split_once(')')?.0.parse().ok())
            {
                let _ = ledger.answers_read(&actor, work, Some(id));
            }
            if verify_waits(prompt, work) == Some(true)
                && ledger.ci_wait(&item).ok()?.is_some()
                && !starts_review(&item)
            {
                let reason = "verify passed: the harness waits for the PR's CI and hands off";
                return Some(json!({"decision": "block", "reason": reason}));
            }
            if slash_command(prompt) || TOOL_PROMPTS.iter().any(|t| prompt.starts_with(t)) {
                return None;
            }
            record_prompt(&ledger, &actor, work, prompt);
            None
        }
    }
}

fn record_prompt(ledger: &Ledger, actor: &Actor, work: i64, prompt: &str) {
    let Ok(now) = ledger.now() else { return };
    let record = AttentionInput {
        work,
        kind: "prompted".into(),
        // A prompt another session typed without this prefix counts as the owner's (#536).
        by: match prompt.starts_with("Orchestrator") {
            true => "orchestrator".into(),
            false => "owner".into(),
        },
        note: prompt
            .lines()
            .next()
            .map(|l| unbroken(l).chars().take(NOTE_CHARS).collect()),
        body: Some(body(prompt)),
        idempotency_key: Some(format!("prompt-{work}-{}", now)),
        ..AttentionInput::default()
    };
    let _ = ledger.attention_record(actor, &record);
}

/// Ends a bot's run that is past its token limit (#842), or that has one and was not `counted` at the
/// end of a turn. A ready one only waits for its merge, and one whose verify passed for its CI, until
/// that fails. One that changed since `item` was read is left alone.
fn past_limit(
    db: &Path,
    ledger: &Ledger,
    actor: &Actor,
    item: &WorkItem,
    counted: Option<Result<&str, String>>,
) -> Option<Value> {
    let used = ledger.bot_used(item).ok()??;
    let waits = ledger.ci_wait(item).ok()?;
    if item.status == "review" || waits.is_some_and(|w| w.untold.is_none()) {
        return None;
    }
    let uncounted = |why: &str| format!("{}{why}", bots::UNCOUNTED);
    let why = match counted {
        _ if used.tokens > used.limit => format!(
            "past its token limit: it used {} new tokens of {}",
            used.tokens, used.limit
        ),
        Some(Err(why)) => uncounted(&unbroken(&why)),
        Some(Ok(why)) if !used.own => uncounted(why),
        _ => return None,
    };
    let ledger = Ledger::open(db).ok()?;
    let read = Some(&*item.updated_at);
    let cancelled = ledger.work_cancel(actor, item.id, Some(why.clone()), read, None, false);
    cancelled.ok()?.ok()?;
    let _ = stop_in(&ledger, item.id, item.worktree_path.as_deref());
    let why =
        format!("Chaperone stopped this run of a bot, {why}. The bot runs again at its next time.");
    Some(json!({"continue": false, "stopReason": why}))
}

/// Such an end needs no turn, unless the lane starts its outside review in it (#646).
fn verify_waits(prompt: &str, work: i64) -> Option<bool> {
    let ended = prompt.strip_prefix("<task-notification>")?;
    let (_, file) = ended.split_once("<output-file>")?;
    let (file, _) = file.split_once("</output-file>")?;
    let mut text = String::new();
    let file = std::fs::File::open(file).ok()?;
    file.take(VERIFY_BYTES).read_to_string(&mut text).ok()?;
    // The wait for a slot is printed before it, and Claude Code adds its exit after it.
    let mut out = serde_json::Deserializer::from_str(&text[text.find("{\n")?..]).into_iter();
    let out: Value = out.next()?.ok()?;
    let data = &out["data"];
    Some(data["work_id"] == work && data["hand_off"]["did"] == "waits for CI")
}

/// A profile that cannot be read counts as one that asks for the review: the turn is not blocked.
pub(crate) fn starts_review(item: &WorkItem) -> bool {
    let wt = Path::new(item.worktree_path.as_deref().unwrap_or_default());
    let deadline = Instant::now() + PROFILE_DEADLINE;
    daisy_here() && outside_review(Path::new("git"), wt, deadline).unwrap_or(true)
}

fn needs_someone(item: &WorkItem, handoff: &HandoffInput) -> bool {
    let blank = |s: Option<&String>| s.is_none_or(|s| s.trim().is_empty());
    let blocked = item.status == "blocked" && handoff.status.as_deref() == Some("blocked");
    // Then the item still has the next action of an earlier handoff.
    let needs = if blocked && blank(handoff.next_action.as_ref()) {
        blank(handoff.blockers.first())
    } else {
        let next = item.next_action.as_deref();
        next.is_some_and(|n| n.starts_with("needs you"))
    };
    needs && !handoff.enters_ready()
}

/// In the session `orchestrate` started for `repo`: only `chaperone merge`
/// merges, since it keeps to the repo's risk rules.
fn orchestrator(event: HookEvent, db: &Path, input: &Value, repo: &str) -> Option<Value> {
    match event {
        HookEvent::PreBash => {
            let command = input["tool_input"]["command"].as_str()?;
            let reason = format!(
                "Merge with `chaperone merge --work <id>`: it keeps to the repo's risk rules. \
                 {ONLY_TEXT}"
            );
            merges(&without_texts(command)).then(|| deny(&reason))
        }
        // Claude Code runs the second, not the first, after an API error.
        HookEvent::Stop | HookEvent::StopFailure => {
            let ledger = Ledger::open(db).ok()?;
            let can_ask = matches!(event, HookEvent::Stop);
            if let Some(ask) = past_context(&ledger, input, repo, can_ask) {
                return Some(json!({"decision": "block", "reason": ask}));
            }
            orchestrate::wake_soon(&ledger, db, repo, true);
            None
        }
        HookEvent::Prompt => {
            let prompt = input["prompt"].as_str()?.trim_start();
            let start = prompt.starts_with(orchestrate::START);
            if !start && !TOOL_PROMPTS.iter().any(|t| prompt.starts_with(t)) {
                let actor = ActorArgs::default().resolve();
                let _ = Ledger::open(db).ok()?.orchestrator_prompted(&actor, repo);
            }
            None
        }
        _ => None,
    }
}

fn past_context(ledger: &Ledger, input: &Value, repo: &str, can_ask: bool) -> Option<String> {
    let path = input["transcript_path"].as_str()?;
    let tokens = chaperone_core::usage::context(Path::new(path)).ok()??;
    let max = ledger.context_limit(repo).ok()?;
    let actor = ActorArgs::default().resolve();
    let session = actor.session.as_deref()?;
    let all = ledger.orchestrators().ok()?;
    let holds = |o: &Orchestrator| o.repo == repo && o.session.as_deref() == Some(session);
    if tokens <= max.into() || !all.iter().any(holds) {
        return None;
    }
    let chat = ledger.orchestrator_chat(session).ok()?;
    let may_stay = tokens <= CHAT_CONTEXT;
    if chat.live && may_stay {
        let _ = ledger.orchestrator_outgrown(&actor, repo);
        return None;
    }
    if !chat.summarized && input["stop_hook_active"] != true {
        if can_ask {
            return Some(orchestrate::summary_ask(repo));
        }
        // An API error may pass, and the next turn can ask.
        if may_stay {
            return None;
        }
    }
    let why = format!("its context holds {tokens} tokens, past {max}");
    let _ = ledger.orchestrator_end(&actor, repo, session, &why);
    None
}

/// Each command a separator starts, less its leading `VAR=value` words.
fn commands(command: &str) -> Vec<Vec<&str>> {
    let parts = command.split(['&', '|', ';', '\n', '(', ')', '`']);
    parts
        .map(|p| {
            p.split_whitespace()
                .skip_while(|w| w.contains('='))
                .collect()
        })
        .collect()
}

const ONLY_TEXT: &str = "If this is only a text, write it to a file with the Write tool and pass \
    that file.";

/// Whether a command merges a PR in a plain form. It stops a mistake, not a disguise.
fn merges(command: &str) -> bool {
    let merge = |text: &str| {
        let mut parts = commands(text).into_iter();
        parts.any(|p| p.starts_with(&["gh", "pr", "merge"]))
    };
    let fill = |mut text: String, (name, value): &(&str, &str)| {
        for used in [
            format!("\"${{{name}}}\""),
            format!("\"${name}\""),
            format!("${{{name}}}"),
            format!("${name}"),
        ] {
            text = text.replace(&used, value);
        }
        text
    };
    let short = Some(command).filter(|c| c.len() <= LONG);
    let sets: Vec<_> = short.into_iter().flat_map(plain_sets).collect();
    let first = sets.iter().fold(command.to_owned(), fill);
    let last = sets.iter().rev().fold(command.to_owned(), fill);
    [command, &first, &last]
        .iter()
        .any(|c| merge(c) || scripts(c).any(merge))
        || commands(command).iter().any(|p| api_merges(p, command))
}

/// Whether `git push` or a `gh` that may do more than read is anywhere in a command, after whatever
/// word: one denied for nothing can be written another way. It stops a mistake, not a disguise.
fn posts(command: &str) -> bool {
    const READS: [&str; 7] = [
        "view", "list", "diff", "checks", "status", "watch", "download",
    ];
    let ends = |c: char| c.is_whitespace() || ";&|()`'\"<>{}\\".contains(c);
    let words: Vec<&str> = command.split(ends).filter(|w| !w.is_empty()).collect();
    let runs = |w: &str, name: &str| w.rsplit('/').next() == Some(name);
    let writes = |w: &&str| match w.strip_prefix("--") {
        Some(long) => ["method", "field", "raw-field", "input"]
            .iter()
            .any(|f| long.starts_with(f)),
        None => w.starts_with('-') && w.contains(['X', 'f', 'F']),
    };
    let git = words.iter().position(|w| runs(w, "git"));
    let after_git = git.map_or(&[][..], |at| &words[at..]);
    after_git
        .windows(2)
        .any(|w| w[1] == "push" && w[0] != "stash")
        || words.iter().enumerate().any(|(at, w)| {
            runs(w, "gh")
                && match &words[at + 1..] {
                    [] | [_] | ["search" | "status" | "help" | "--version", ..] => false,
                    ["api", rest @ ..] => rest.iter().any(writes),
                    [_, act, ..] => !READS.contains(act),
                }
        })
}

/// The variables a command sets to a plain word.
fn plain_sets(command: &str) -> impl Iterator<Item = (&str, &str)> {
    let parts = command.split(['&', '|', ';', '\n', '(', ')', '`']);
    let sets = parts.flat_map(|p| {
        let words = p.split_whitespace().skip_while(|w| *w == "export");
        words.map_while(|w| w.split_once('='))
    });
    sets.map(|(name, value)| (name, value.trim_matches(['\'', '"'])))
        .filter(|(name, value)| !name.is_empty() && !value.is_empty())
        .filter(|(_, value)| value.chars().all(|c| c.is_ascii_alphabetic()))
}

/// What a shell gets in quotes after its `-c`.
fn scripts(command: &str) -> impl Iterator<Item = &str> {
    let quotes = command.match_indices(['\'', '"']);
    quotes.filter_map(|(at, quote)| {
        let mut words = command[..at].split_whitespace().rev();
        let flag = words.next()?;
        let mut part = words.take_while(|w| !w.ends_with([';', '&', '|']));
        let runs =
            flag.starts_with('-') && flag.ends_with('c') && part.any(|w| SHELLS.contains(&w));
        runs.then(|| command[at + 1..].split(quote).next())?
    })
}

/// `gh api` with a PUT to a pull's merge path, or with a merge mutation.
fn api_merges(part: &[&str], command: &str) -> bool {
    let put = || part.iter().any(|w| w.to_lowercase().ends_with("put"));
    let path = |w: &&str| {
        let w = w.trim_matches(['\'', '"']);
        w.contains("pulls/") && w.ends_with("/merge")
    };
    let mutations = [
        "mergePullRequest",
        "enablePullRequestAutoMerge",
        "enqueuePullRequest",
    ];
    part.starts_with(&["gh", "api"])
        && (put() && part.iter().any(path)
            || part.contains(&"graphql") && mutations.iter().any(|m| command.contains(m)))
}

/// Past it only the plain rule reads a command: the hook has to answer in time.
const LONG: usize = 10_000;
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];

/// The command less what is plainly text: a here-document with a quoted end word for cat, python3
/// or git commit, and a quoted message or body of git commit, gh pr and gh issue. All of it stays
/// when something in the command could run such a text.
fn without_texts(command: &str) -> String {
    if command.len() > LONG {
        return command.to_owned();
    }
    let (rest, texts) = without_documents(command);
    let rest = without_messages(&rest);
    let starts_program = |text: &String| {
        let calls = ["system(", "popen(", "Popen(", "exec("];
        calls.iter().any(|c| text.contains(c))
            // Only imported, it starts nothing.
            || text.lines().any(|l| l.contains("subprocess") && l.trim() != "import subprocess")
    };
    let runs = [
        "eval", "source", "xargs", "ssh", "chmod", "--smoke", "--run",
    ];
    let mut words = rest
        .split([
            ' ', '=', '\t', '\n', ';', '&', '|', '(', ')', '`', '\'', '"', '<',
        ])
        .peekable();
    let runs_text = std::iter::from_fn(|| words.next().map(|w| (w, words.peek().copied()))).any(
        |(word, next)| {
            let name = word.rsplit('/').next().unwrap_or(word);
            // A script the command names nowhere else is not one of its texts.
            let other = |script: &str| {
                let script = script.rsplit('/').next().unwrap_or(script);
                script.contains('.')
                    && !script.contains('$')
                    && command.matches(script).count() == 1
            };
            runs.contains(&word)
                || SHELLS.contains(&name) && !next.is_some_and(other)
                || word.starts_with("./") && !other(word)
        },
    );
    let sources = commands(&rest).iter().any(|p| p.starts_with(&["."]));
    if runs_text || sources || texts.iter().any(starts_program) {
        return command.to_owned();
    }
    rest
}

fn without_documents(command: &str) -> (String, Vec<String>) {
    let (mut rest, mut texts) = (String::new(), vec![]);
    let mut lines = command.split_inclusive('\n');
    while let Some(line) = lines.next() {
        rest.push_str(line);
        let Some(end) = text_document(line, &rest) else {
            continue;
        };
        let mut after = lines.clone();
        let text: String = after
            .by_ref()
            .take_while(|l| l.trim_end_matches('\n') != end)
            .collect();
        if lines.clone().any(|l| l.trim_end_matches('\n') == end) {
            texts.push(text);
            lines = after;
        }
    }
    (rest, texts)
}

/// The end word of the here-document this line opens, when what gets it takes it as text.
fn text_document<'a>(line: &'a str, before: &str) -> Option<&'a str> {
    let (opener, tail) = line.split_once("<<")?;
    let quote = tail.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let (end, tail) = tail[1..].split_once(quote)?;
    let mut separated = before[..before.len() - line.len() + opener.len()]
        .rsplit(['&', '|', ';', '\n', '(', ')', '`']);
    let words: Vec<_> = separated.next()?.split_whitespace().collect();
    let text_kind = |file: &str| {
        let kind = file.trim_matches(['\'', '"']).rsplit('.').next();
        matches!(kind, Some("md" | "json" | "py" | "txt" | "rs" | "toml"))
    };
    let gets_text = match words[..] {
        ["cat"] => !opener.contains('(') || separated.next().is_some_and(takes_message),
        ["cat", .., file] => text_kind(file),
        ["python3", ..] | ["git", "commit", ..] => true,
        _ => false,
    };
    let mut files = tail.split('>').skip(1).filter(|f| !f.is_empty());
    let plain_tail = !tail.contains(['|', '<', ')', '`'])
        && files.all(|f| f.split_whitespace().next().is_some_and(text_kind));
    (gets_text && plain_tail).then_some(end)
}

fn takes_message(command: &str) -> bool {
    let words: Vec<_> = command.split_whitespace().take(2).collect();
    matches!(words[..], ["git", "commit"] | ["gh", "pr" | "issue"])
}

fn without_messages(command: &str) -> String {
    let (mut rest, mut left) = (String::new(), command);
    while let Some(at) = left.find(['\'', '"', '\\']) {
        let (before, quoted) = left.split_at(at);
        rest.push_str(before);
        let quote = &quoted[..1];
        let mut escaped = false;
        let close = quoted[1..].find(|c: char| {
            let closes = quote.starts_with(c) && !escaped;
            escaped = quote == "\"" && c == '\\' && !escaped;
            closes
        });
        let len = match close {
            _ if quote == "\\" => 1 + quoted[1..].chars().next().map_or(0, char::len_utf8),
            Some(close) => close + 2,
            None => quoted.len(),
        };
        let part = rest
            .rsplit(['&', '|', ';', '\n', '(', ')', '`'])
            .next()
            .unwrap_or_default();
        let flag = part
            .trim_end_matches([' ', '='])
            .split_whitespace()
            .last()
            .unwrap_or_default();
        let message = matches!(flag, "--message" | "--body" | "--title")
            || flag.starts_with('-') && !flag.starts_with("--") && flag.ends_with(['m', 'b', 't']);
        let runs = quote == "\"" && {
            let text = quoted[..len].replace("\\`", "").replace("\\$", "");
            text.contains('`') || text.contains("$(")
        };
        let is_text = close.is_some() && quote != "\\" && takes_message(part) && message && !runs;
        rest.push_str(if is_text { "''" } else { &quoted[..len] });
        left = &quoted[len..];
    }
    rest + left
}

fn deny(reason: &str) -> Value {
    json!({"hookSpecificOutput": {"hookEventName": "PreToolUse",
        "permissionDecision": "deny", "permissionDecisionReason": reason}})
}

/// The answers the lane has not read, now marked read. On its own writable
/// open, as [`report_usage`]; one it cannot mark stays unread, so it is not
/// handed over and a later hook does.
fn unread_answers(db: &Path, actor: &Actor, work: i64) -> Vec<String> {
    if read_only() {
        return Vec::new();
    }
    let read = Ledger::open(db).and_then(|l| l.answers_read(actor, work, None));
    read.unwrap_or_default()
}

/// The lane is this session's, on a live lease: only then is it
/// prompted, as `merge::finish` prompts only a lane with a live lease.
fn held(item: &WorkItem, actor: &Actor) -> bool {
    item.lease_state == "active"
        && item.session.is_some()
        && (&item.agent, &item.session) == (&actor.agent, &actor.session)
}

/// A done lane's next queued item (#393): spawn prompts a lane with
/// several keys for its first only.
fn move_on(ledger: &Ledger, work: i64) -> Option<Value> {
    let next = ledger.work_next_in_lane(work).ok()??;
    let key = ledger
        .work_get(next, &ledger.now().ok()?)
        .ok()?
        .ok()?
        .source_key;
    let key = key.unwrap_or_else(|| format!("work {next}"));
    let reason = format!(
        "Work {work} is done; its lane's next item, {key} (work {next}), is queued. Fetch the \
         base branch, switch this worktree to a fresh branch off it, then invoke the \
         chaperone:lane skill with `{key} --work {next}`."
    );
    Some(json!({"decision": "block", "reason": reason}))
}

/// Cut at a word: half a token would not be redacted.
fn body(prompt: &str) -> String {
    let line = unbroken(prompt);
    match line.char_indices().nth(BODY_CHARS) {
        None => line,
        Some((at, _)) => line[..at].rsplit_once(' ').map_or("", |(b, _)| b).into(),
    }
}

/// An answer is quoted from this much of a prompt.
const BODY_CHARS: usize = 4000;

/// How the prompts chaperone's own tools send start: an owner's
/// answer and send-back record their own attention, `merge`'s notice is none.
/// Claude Code injects `<task-notification>` when a background task ends;
/// `Chaperone (` is the auto-resume or a quiet prompt, recorded as `nudged`, or an answer.
const TOOL_PROMPTS: &[&str] = &[
    "Owner (",
    "Owner check (",
    "<task-notification>",
    "Chaperone (",
];

pub fn sent_by_tool(prompt: &str) -> bool {
    let others = ["Orchestrator", ASKS_FOR_WORK];
    let mut starts = TOOL_PROMPTS.iter().copied().chain(others);
    starts.any(|t| prompt.starts_with(t))
}

/// `/chaperone:lane ...`, not a pasted `/Users/me/x.rs`.
fn slash_command(prompt: &str) -> bool {
    let word = prompt.split_whitespace().next().unwrap_or_default();
    word.starts_with('/') && !word[1..].contains('/')
}

#[cfg(test)]
mod tests {
    use chaperone_core::work::{ClaimInput, CreateInput};

    use super::*;

    #[test]
    fn a_bots_run_that_changed_since_it_was_read_is_not_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ledger.db");
        let ledger = Ledger::open_and_migrate(&db).unwrap();
        let lane = Actor {
            agent: Some("lane".into()),
            session: Some("lane".into()),
        };
        let bot = bots::named("checks").unwrap();
        let queued = ledger.queue_bot(&lane, bot, "o/r", Some(10));
        let queued = json!(queued.unwrap().unwrap());
        let run = CreateInput {
            title: "t".into(),
            source_id: queued["payload"]["key"].as_str().map(String::from),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        let id = ledger.work_create(&lane, &run, None, false);
        let id = id.unwrap().unwrap().id;
        let claim = ClaimInput::default();
        let read = ledger.work_claim(&lane, id, &claim, None, false);
        let read = read.unwrap().unwrap();
        let ends = |item: &WorkItem| {
            let counted = Some(Err("it broke".into()));
            past_limit(&db, &ledger, &lane, item, counted)
        };
        let now = || ledger.work_get(id, &ledger.now().unwrap()).unwrap();

        std::thread::sleep(Duration::from_millis(5));
        let wait = ledger.wait_for_ci(&lane, id, None, None, Some("CI is red"));
        wait.unwrap().unwrap();
        assert_eq!(ends(&read), None);
        let changed = now().unwrap();
        assert_eq!(changed.status, read.status);
        assert!(ends(&changed).is_some(), "as it is now");
        assert_eq!(now().unwrap().status, "cancelled");
    }
}
