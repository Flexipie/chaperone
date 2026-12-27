//! The owner's scheduled bots (#734), as the command in `bots.toml` beside the ledger prints them
//! (docs/bots.md).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::checks::line_break;
use chaperone_core::child::{self, Failed};
use chaperone_core::ledger::{Ledger, Refusal, redact_text};
use chaperone_core::queue::Elsewhere;
use chaperone_core::runner::{codex_login, session_var};
use chaperone_core::work::pr_ref_ok;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::checks::refuse;
use crate::cli::{BotArgs, BotsCmd};
use crate::issues::same;
use crate::lanes::{SHARED_SECS, things};
use crate::machines::{ALL_LANES, BOTS, Machines, QUEUE};
use crate::merge::from_another;
use crate::output::{CliError, ErrorBody, Meta, Outcome};
use crate::queue;
use crate::work::items;

/// Another machine's whole `bots list` gets 20 s.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// With [`LIST_TIMEOUT`] before it, under the 60 s of a write to another machine.
const ACT_TIMEOUT: Duration = Duration::from_secs(30);
const OUT_CAP: usize = 1 << 20;
const MAX_BOTS: usize = 50;
const MAX_RUNS: usize = 10;
const MAX_CHARS: usize = 500;
/// The owner's own settings among what [`session_var`] matches.
const SETTINGS: [&str; 6] = [
    "CHAPERONE_CLAUDE_ACCOUNTS",
    "CHAPERONE_DAISY_CLI",
    "CHAPERONE_EXTRA_REVIEWERS",
    "CHAPERONE_PROFILE",
    "CHAPERONE_SLOT_DIR",
    "DAISY_CLI_READONLY",
];
/// GraphQL refuses one name for two enums, so each `state` has its own.
const STATES: &str = "... on PullRequest { pr: state } ... on Issue { issue: state stateReason }";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    command: Vec<String>,
}

#[derive(Deserialize)]
struct Answer {
    bots: Vec<Bot>,
}

#[derive(Deserialize, Serialize)]
struct Bot {
    id: String,
    title: Option<String>,
    running: Option<Running>,
    paused: bool,
    stopped: bool,
    next_run_at: Option<String>,
    tokens_today: Option<u64>,
    token_limit: Option<u64>,
    runs: Vec<Run>,
}

#[derive(Deserialize, Serialize)]
struct Running {
    since: String,
    on: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Run {
    at: String,
    ok: bool,
    result: String,
    said: Option<String>,
    opened: Option<String>,
    /// Never the command's to say.
    #[serde(skip_deserializing)]
    became: Option<String>,
}

struct Bots {
    file: PathBuf,
    command: Vec<String>,
}

/// `there` is `cmd` as another machine is given it.
pub fn run(
    ledger: &Ledger,
    db: &Path,
    machines: &Machines,
    on: Option<&str>,
    cmd: BotsCmd,
    there: &[String],
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    let (act, BotArgs { id, actor }) = match cmd {
        BotsCmd::List { live } => return list(ledger, db, machines, on, live, meta),
        BotsCmd::Run(bot) => ("run", bot),
        BotsCmd::Pause(bot) => ("pause", bot),
        BotsCmd::Resume(bot) => ("resume", bot),
    };
    if let Some(remote) = machines.remote(on)? {
        let mut done = remote.bot(there)?;
        done["machine"] = json!(on);
        let _ = machines.refresh(BOTS);
        return Ok(Outcome::One(done));
    }
    let actor = actor.or_owner()?;
    let bots = Bots::named(db)?.ok_or_else(|| {
        refuse("no bots.toml beside the ledger names a command for this machine's bots".into())
    })?;
    if !bots.list()?.iter().any(|b| b["id"] == id.as_str()) {
        return Err(Refusal::NotFoundRef {
            entity: "bot",
            reference: id,
        }
        .into());
    }
    ledger.bot_asked(&actor, &id, act)??;
    bots.call(&[act, &id])?;
    let machine = &machines.machine;
    Ok(Outcome::One(
        json!({ "id": id, "act": act, "machine": machine }),
    ))
}

fn list(
    ledger: &Ledger,
    db: &Path,
    machines: &Machines,
    on: Option<&str>,
    live: bool,
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    machines.remote(on)?;
    let others = machines.ask(BOTS, live);
    let own = Bots::named(db).and_then(|b| b.map_or(Ok(Vec::new()), |b| b.list()));
    let (mut rows, failed) = match own {
        Ok(rows) => (rows, None),
        Err(e) if machines.others().next().is_none() => return Err(e),
        Err(e) => (Vec::new(), Some(ErrorBody::from_cli(&e).message)),
    };
    let there = machines.add(&mut rows, others);
    rows.retain(|r| on.is_none_or(|on| r["machine"] == on));
    let mut fresh = json!({ "machines": there.unwrap_or_else(|| json!({})) });
    if let Some(why) = failed {
        fresh["machines"][&machines.machine] = json!({ "status": "error", "error": why });
    }
    // The machine that asks knows every queue and lane, this one only its own.
    if !from_another() {
        became(ledger, machines, live, &mut rows, &mut fresh)?;
    }
    meta.source_freshness = Some(fresh);
    items(rows)
}

fn became(
    ledger: &Ledger,
    machines: &Machines,
    live: bool,
    bots: &mut [Value],
    fresh: &mut Value,
) -> Result<(), CliError> {
    let runs = bots.iter_mut().filter_map(|b| b["runs"].as_array_mut());
    let mut runs: Vec<&mut Value> = runs.flatten().collect();
    let opened = runs.iter().filter_map(|r| r["opened"].as_str());
    let opened: BTreeSet<String> = opened.map(str::to_lowercase).collect();
    if opened.is_empty() {
        return Ok(());
    }
    let (queued, built) = (machines.ask(QUEUE, live), machines.ask(ALL_LANES, live));
    let mut queue = queue::rows(ledger, &Elsewhere::default())?;
    fresh["queue"] = json!(machines.add(&mut queue, queued));
    let own = ledger.lanes(&ledger.now()?, true, None)?;
    let own = own.iter().map(|l| {
        let w = &l.item;
        json!({ "key": w.source_id, "pr": w.pr_ref, "status": w.status, "merged_at": l.merged_at })
    });
    let mut lanes: Vec<Value> = own.collect();
    fresh["lanes"] = json!(machines.add(&mut lanes, built));
    let known = |key: &String| Some((key.clone(), here(key, &queue, &lanes)?));
    let mut is: BTreeMap<String, &str> = opened.iter().filter_map(known).collect();
    let unknown = opened.into_iter().filter(|k| !is.contains_key(k));
    let unknown: Vec<String> = unknown.filter(|k| pr_ref_ok(k)).collect();
    if !unknown.is_empty() {
        let mut unread = Vec::new();
        for (key, read) in things(&unknown, "issueOrPullRequest", STATES, SHARED_SECS) {
            match read {
                Ok(thing) => drop(is.insert(key, on_github(&thing))),
                Err(why) => unread.push(why),
            }
        }
        fresh["github"] = match unread.first() {
            None => json!({ "status": "fresh" }),
            Some(why) => {
                let why = format!("{} not read, the first: {why}", unread.len());
                json!({ "status": "error", "error": why })
            }
        };
    }
    for run in &mut runs {
        let key = run["opened"].as_str().map(str::to_lowercase);
        run["became"] = json!(key.and_then(|k| is.get(&k)));
    }
    Ok(())
}

/// What the queues and lanes say of an issue or PR; None: they do not know how it ended.
fn here(key: &str, queue: &[Value], lanes: &[Value]) -> Option<&'static str> {
    if queue.iter().any(|i| same(i, key)) {
        return Some("queued");
    }
    let is_pr = |l: &Value| (l["pr"].as_str()).is_some_and(|pr| pr.eq_ignore_ascii_case(key));
    let of = || lanes.iter().filter(|l| same(l, key) || is_pr(l));
    let merged = |l: &&Value| !l["merged_at"].is_null();
    // A merged lane stays open until its session hands off done.
    if let Some(open) = of().find(|l| l["status"] != "done" && !merged(l)) {
        return Some(match open["status"] == "queued" {
            true => "queued",
            false => "being built",
        });
    }
    of().any(|l| merged(&l)).then_some("merged")
}

fn on_github(thing: &Value) -> &'static str {
    let is = |k: &str| thing[k].as_str().unwrap_or_default();
    match (is("pr"), is("issue"), is("stateReason")) {
        ("MERGED", ..) => "merged",
        ("OPEN", ..) | (_, "OPEN", _) => "open",
        ("CLOSED", ..) | (.., "NOT_PLANNED" | "DUPLICATE") => "closed without a change",
        _ => "closed as completed",
    }
}

impl Bots {
    fn named(db: &Path) -> Result<Option<Bots>, CliError> {
        let file = db.with_file_name("bots.toml");
        let refused = |why: String| refuse(format!("{}: {why}", file.display()));
        let text = match std::fs::read_to_string(&file) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            read => read.map_err(|e| refused(e.to_string()))?,
        };
        let set: Settings = toml::from_str(&text).map_err(|e| refused(e.to_string()))?;
        if set.command.first().is_none_or(|program| program.is_empty()) {
            return Err(refused("`command` names no program".into()));
        }
        let file = std::path::absolute(&file).map_err(|e| refused(e.to_string()))?;
        let command = set.command;
        Ok(Some(Bots { file, command }))
    }

    fn list(&self) -> Result<Vec<Value>, CliError> {
        let out = self.call(&["list"])?;
        let answer = serde_json::from_slice(&out).map_err(|e| e.to_string());
        let rows = answer.and_then(|a: Answer| checked(a.bots));
        rows.map_err(|why| {
            self.failed("list", &format!("its answer is not as docs/bots.md: {why}"))
        })
    }

    /// Run beside `bots.toml`, so a relative path never finds a program of the repo it is called in.
    fn call(&self, args: &[&str]) -> Result<Vec<u8>, CliError> {
        let failed = |why: String| self.failed(args[0], &why);
        let dir = self.file.with_file_name("");
        let program = match self.command[0].contains('/') {
            true => dir.join(&self.command[0]),
            false => PathBuf::from(&self.command[0]),
        };
        let mut cmd = Command::new(program);
        cmd.args(&self.command[1..]).args(args).current_dir(dir);
        // With these the bot would pass for the owner's link from another machine, or for the
        // session that started it.
        let callers = std::env::vars_os().map(|(name, _)| name);
        let kept = |name: &OsString| codex_login(name) || SETTINGS.iter().any(|s| name == s);
        for var in callers.filter(|name| session_var(name) && !kept(name)) {
            cmd.env_remove(var);
        }
        let (limit, out) = match args {
            ["list"] => {
                let until = Instant::now() + LIST_TIMEOUT;
                (
                    LIST_TIMEOUT,
                    child::run_input(&mut cmd, None, until, OUT_CAP),
                )
            }
            // `run_input` would also stop the bot that `run` left running.
            _ => {
                let until = Instant::now() + ACT_TIMEOUT;
                (ACT_TIMEOUT, child::run(&mut cmd, until, OUT_CAP))
            }
        };
        let out = out.map_err(|e| {
            failed(match e {
                Failed::Spawn(e) => format!("it did not start: {e}"),
                Failed::TimedOut => format!("it was not done in {}s", limit.as_secs()),
                Failed::Wait(e) => e.to_string(),
            })
        })?;
        if out.cut {
            return Err(failed(format!("its answer is past {OUT_CAP} bytes")));
        }
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.err);
            let last = err.trim().lines().last().unwrap_or("it says no reason");
            return Err(failed(format!("{}: {}", out.status, line(last))));
        }
        Ok(out.out)
    }

    fn failed(&self, call: &str, why: &str) -> CliError {
        CliError::Passed(ErrorBody {
            code: "runtime_unavailable",
            message: format!("`{call}` of the command in {}: {why}", self.file.display()),
            retryable: true,
            details: None,
        })
    }
}

fn checked(mut bots: Vec<Bot>) -> Result<Vec<Value>, String> {
    if bots.len() > MAX_BOTS {
        return Err(format!(
            "{} bots, over the {MAX_BOTS} it may list",
            bots.len()
        ));
    }
    let mut ids = BTreeSet::new();
    for bot in &mut bots {
        let ok = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
        let (id, len) = (&bot.id, bot.id.len());
        if !(1..=80).contains(&len) || id.starts_with('-') || !id.chars().all(ok) {
            return Err(format!("{:?} is no id", line(id)));
        }
        if !ids.insert(id.clone()) {
            return Err(format!("the id {id} is there twice"));
        }
        bot.runs.sort_by(|a, b| b.at.cmp(&a.at));
        bot.runs.truncate(MAX_RUNS);
        for run in &mut bot.runs {
            run.opened = run.opened.take().filter(|key| !line(key).is_empty());
        }
    }
    let Value::Array(mut rows) = json!(bots) else {
        return Ok(Vec::new());
    };
    rows.iter_mut().for_each(clean);
    Ok(rows)
}

fn clean(value: &mut Value) {
    match value {
        Value::String(text) => *text = line(text),
        Value::Array(all) => all.iter_mut().for_each(clean),
        Value::Object(fields) => fields.values_mut().for_each(clean),
        _ => {}
    }
}

fn line(text: &str) -> String {
    let (text, _) = redact_text(text);
    let text = text.replace(line_break, " ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(MAX_CHARS) {
        Some(_) => text.chars().take(MAX_CHARS - 1).chain(['…']).collect(),
        None => text,
    }
}
