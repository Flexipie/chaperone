//! `chaperone queue ...`: runs a parsed command against the ledger's queue.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{IsTerminal, Read};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::child::{self, Failed};
use chaperone_core::full_send;
use chaperone_core::github::{self, Api};
use chaperone_core::ledger::{Actor, Ledger, Refusal, lock_queue};
use chaperone_core::merge::agents;
use chaperone_core::pipeline::sha_prefix_eq;
use chaperone_core::queue::{
    Elsewhere, LaneThere, Level, Mark, Queue, QueueAdd, QueueItem, QueuedThere, SourceText,
    Spawned, unafter,
};
use chaperone_core::why::Cause;
use chaperone_core::work::{issue_key_ok, pr_ref_ok};
use serde_json::{Value, json};

use crate::blockers;
use crate::bots;
use crate::checks::{daisy, daisy_here, harness_git, refuse};
use crate::cli::QueueCmd;
use crate::high_risk;
use crate::holds;
use crate::inbox::span;
use crate::issues;
use crate::lanes::{self, in_repo};
use crate::machines::{ALL_LANES, Asked, DECISIONS, LANES, Machines, QUEUE, View, argv, unread};
use crate::numbers;
use crate::orchestrate;
use crate::output::{CliError, ErrorBody, Meta, Outcome};
use crate::plans::lane_account;
use crate::quiet;
use crate::starts;
use crate::suites;
use crate::tail;
use crate::work::{
    github_issue, items, observed_head, one, resolve_repo, sweep_due, sweep_merged, value,
};

const STATUS_TIMEOUT: Duration = Duration::from_secs(30);
const SPAWN_TIMEOUT: Duration = Duration::from_secs(600);
/// `spawn`'s exit code when it cannot start any lane now: no plan has enough left.
const NOTHING_CAN_START: i32 = 3;
const STDIN_CAP: u64 = 1 << 20;

type Rows = (Vec<Value>, Option<Value>);

#[derive(Default)]
pub struct Others {
    pub queue: Rows,
    pub lanes: Rows,
    all_lanes: Rows,
    issues: BTreeMap<String, Option<String>>,
}

impl Others {
    pub fn read(
        ledger: &Ledger,
        db: &Path,
        lanes: bool,
        ask: impl Fn(View<'static>) -> Asked,
    ) -> Result<Others, CliError> {
        let items = ledger.queue()?.items;
        let after = items.iter().any(|i| !i.after.is_empty());
        let queue = ask(QUEUE);
        let lanes = (lanes || !items.is_empty()).then(|| ask(LANES));
        let all_lanes = after.then(|| ask(ALL_LANES));
        Ok(Others {
            queue: queue.join(),
            lanes: lanes.map(Asked::join).unwrap_or_default(),
            all_lanes: all_lanes.map(Asked::join).unwrap_or_default(),
            issues: blockers::kept(db),
        })
    }

    /// For another machine that is this one too: it cannot look here itself.
    pub fn for_add(
        ledger: &Ledger,
        db: &Path,
        machines: &Machines,
        on: Option<&str>,
        after: bool,
        ask: impl Fn(View<'static>) -> Asked,
    ) -> Result<Others, CliError> {
        let mut others = Others::read(ledger, db, true, &ask)?;
        if after && others.all_lanes.1.is_none() {
            others.all_lanes = ask(ALL_LANES).join();
        }
        if machines.remote(on)?.is_some() {
            let open = ledger.lanes(&ledger.now()?, false, None)?;
            let mut lanes = lanes::rows(ledger, &open, None, &Value::Null)?;
            let mut queue = rows(ledger, &Elsewhere::default())?;
            machines.mark_own(&mut lanes);
            machines.mark_own(&mut queue);
            others.lanes.0.append(&mut lanes);
            others.queue.0.append(&mut queue);
        }
        Ok(others)
    }

    pub fn held(&self) -> Elsewhere {
        let text = |row: &Value, k: &str| row[k].as_str().unwrap_or_default().to_string();
        let done = |r: &&Value| r["status"] == "done";
        let lanes = self.lanes.0.iter();
        let lanes = lanes.chain(self.all_lanes.0.iter().filter(done));
        let unread = reads([&self.queue, &self.lanes, &self.all_lanes]);
        Elsewhere {
            lanes: lanes
                .map(|r| LaneThere {
                    machine: text(r, "machine"),
                    key: text(r, "key"),
                    work_id: r["work_id"].as_i64().unwrap_or_default(),
                    status: text(r, "status"),
                    step: text(r, "step"),
                    merged: !r["merged_at"].is_null(),
                })
                .collect(),
            queued: (self.queue.0.iter())
                .map(|r| QueuedThere {
                    machine: text(r, "machine"),
                    key: text(r, "key"),
                    added_at: text(r, "added_at"),
                })
                .collect(),
            unread: unread.into_values().filter_map(Result::err).collect(),
            issues: self.issues.clone(),
            github: github::waits(Api::Graphql),
            claude: None,
        }
    }

    pub fn reads(&self) -> BTreeMap<String, Result<u64, String>> {
        reads([&self.queue, &self.lanes])
    }

    /// `on` refuses for itself, so it is left out.
    pub fn refuse_taken(&self, on: &str, key: &str) -> Result<Vec<String>, CliError> {
        let (held, reads, key) = (self.held(), self.reads(), key.trim());
        let mut unchecked: BTreeMap<&str, String> = (reads.iter())
            .filter(|(name, _)| *name != on)
            .filter_map(|(name, read)| Some((&**name, read.as_ref().err()?.clone())))
            .collect();
        for (machine, what) in held.holds(key, None).filter(|(m, _)| *m != on) {
            if let Some(why) = unchecked.get_mut(machine) {
                *why += &format!("; {key} was {what} then");
                continue;
            }
            let age = match reads.get(machine) {
                Some(Ok(secs)) => format!(" (read {} ago)", span(*secs)),
                _ => String::new(),
            };
            return Err(Refusal::Conflict {
                entity: "queue item",
                message: format!("{key} is {what}{age}"),
            }
            .into());
        }
        Ok(unchecked.into_values().collect())
    }
}

fn reads<const N: usize>(reads: [&Rows; N]) -> BTreeMap<String, Result<u64, String>> {
    let mut worst = BTreeMap::new();
    let all = reads.into_iter().flat_map(|(_, read)| read);
    for (name, fresh) in all.flat_map(Value::as_object).flatten() {
        let read = match unread(fresh) {
            Some(why) => Err(format!("{name} not read: {why}")),
            None => Ok(fresh["age_secs"].as_u64().unwrap_or_default()),
        };
        let kept = worst.entry(name.clone()).or_insert_with(|| read.clone());
        if kept.is_ok() && read > *kept {
            *kept = read;
        }
    }
    worst
}

pub fn run(
    ledger: &Ledger,
    db: &Path,
    machines: &Machines,
    machine: Option<String>,
    mut cmd: QueueCmd,
    meta: &mut Meta,
) -> Result<Outcome, CliError> {
    let on = machine.as_deref();
    let remote = machines.remote(on)?;
    if let QueueCmd::Add { repo, .. } | QueueCmd::Limit { repo, .. } = &mut cmd {
        if remote.is_some() {
            in_repo(repo.as_deref())?;
        }
        *repo = repo.take().map(resolve_repo).transpose()?;
    }
    if let QueueCmd::Add { key, repo, .. } = &cmd {
        let own = key.trim().split_once('#').map(|(repo, _)| repo);
        if let Some(repo) = repo.as_deref().or(own) {
            machines.may_run(repo, on)?;
        }
    }
    let kept = |view: View<'static>| machines.ask(view, false);
    let mut held = Elsewhere::default();
    let unchecked = match &cmd {
        QueueCmd::Add { key, after, .. } => {
            let others = Others::for_add(ledger, db, machines, on, !after.is_empty(), kept)?;
            held = others.held();
            Some(others.refuse_taken(on.unwrap_or(&machines.machine), key)?)
        }
        _ => None,
    };
    let (text, text_unread) = match &cmd {
        QueueCmd::Add {
            key,
            title,
            source_text_stdin,
            ..
        } => issue_text(
            key,
            given(title.as_deref(), *source_text_stdin)?,
            remote.is_some(),
        )?,
        _ => (None, None),
    };
    let mut dry = |dry_run: bool| {
        if dry_run {
            meta.dry_run = Some(true);
        }
        dry_run
    };
    if let (Some(remote), false) = (remote, matches!(cmd, QueueCmd::List { .. })) {
        if let QueueCmd::Run { .. } = cmd {
            return Err(refuse("each machine's own timer runs its queue".into()));
        }
        let args = argv();
        dry(args.iter().any(|a| a == "--dry-run"));
        let mut done = match cmd {
            QueueCmd::Level { .. } => remote.level(&args)?,
            QueueCmd::Add { .. } => remote.queue_add(&args, text.as_ref())?,
            QueueCmd::FullSend { .. } => remote.full_send(&args)?,
            _ => remote.write(&args)?,
        };
        let _ = machines.refresh(QUEUE);
        if let QueueCmd::FullSend { .. } = cmd {
            let _ = machines.refresh(LANES);
        }
        if let Some(unchecked) = unchecked {
            done["unchecked"] = json!(unchecked);
            say_level(&mut done, on);
            say_unseen(&mut done, &[], on);
            let unread = done.get("no_text").is_none_or(|v| !v.is_null());
            if unread && text_unread.is_some() {
                say_unread(&mut done, text_unread, on);
            }
        }
        return Ok(Outcome::One(done));
    }
    match cmd {
        QueueCmd::Add {
            key,
            repo,
            label,
            after,
            title: _,
            source_text_stdin: _,
            reason,
            when,
            link,
            agent,
            orchestrator: _,
            direct,
            approve,
            full_send,
            dry_run,
            actor,
        } => {
            let marks = [(direct, Mark::Direct), (approve, Mark::Approve)];
            let mark = marks.into_iter().find(|(on, _)| *on);
            let add = QueueAdd {
                key,
                repo,
                label,
                agent,
                after,
                source_text: text,
                cause: reason.map(|why| Cause { why, when, link }),
            };
            let dry_run = dry(dry_run);
            let actor = actor.or_owner()?;
            if let Some(refused) = full_send::refusal(&actor).filter(|_| full_send) {
                return Err(refused.into());
            }
            let mut added = value(ledger.queue_add(&actor, &add, dry_run)??)?;
            if let (Some((_, mark)), false) = (mark, dry_run) {
                ledger.queue_mark(&actor, &add.key, mark, false)??;
            }
            if full_send && !dry_run {
                added["full_send"] = switch(ledger, db, &actor, &add.key, true, false)?;
            }
            let repo = added["payload"]["repo"].as_str().unwrap_or_default();
            let level = ledger.levels()?.remove(&repo.to_lowercase());
            if level == Some(Level::Auto) && !dry_run {
                orchestrate::wake_soon(ledger, db, repo, false);
            }
            added["level"] = json!(level.unwrap_or(Level::Off));
            say_level(&mut added, None);
            say_unread(&mut added, text_unread, None);
            if let Some(text) = added.pointer_mut("/payload/source_text") {
                text.as_object_mut().map(|t| t.remove("body"));
            }
            added["unchecked"] = json!(unchecked);
            let after: Vec<String> = serde_json::from_value(added["payload"]["after"].clone())
                .map_err(|e| CliError::Internal(e.to_string()))?;
            let mut unseen = ledger.queue_unseen(after, &held)?;
            unseen.retain(|key| !key.contains('#'));
            added["unseen"] = json!(unseen);
            say_unseen(&mut added, &held.unread, None);
            one(added)
        }
        QueueCmd::List { live } => {
            let others = Others::read(ledger, db, false, |view| machines.ask(view, live))?;
            let found = hold(ledger, db, &mut others.held(), false)?.0.items;
            let mut rows: Vec<Value> = found.into_iter().map(value).collect::<Result<_, _>>()?;
            machines.mark_own(&mut rows);
            let (theirs, read) = others.queue;
            rows.extend(theirs);
            rows.retain(|r| on.is_none_or(|on| r["machine"] == on));
            meta.source_freshness = read.map(|m| json!({ "machines": m }));
            if on.is_none_or(|on| on == machines.machine) {
                meta.lanes = Some(ledger.queue()?.lanes(None));
            }
            items(rows)
        }
        QueueCmd::Next => {
            let mut held = Others::read(ledger, db, false, kept)?.held();
            let (queue, _) = hold(ledger, db, &mut held, false)?;
            let (start, waiting): (Vec<_>, Vec<_>) =
                queue.items.iter().partition(|i| i.waiting.is_none());
            one(json!({
                "start": start, "waiting": waiting, "running": queue.running,
                "lanes": queue.lanes(None), "limits": queue.limits,
                "repos": queue.repos, "levels": queue.levels, "paused": queue.paused,
                "stopped": queue.stopped, "stops": queue.stops, "unchecked": held.unread,
            }))
        }
        QueueCmd::Run { actor } => {
            let actor = match actor.resolve() {
                // The timer's.
                Actor {
                    agent: None,
                    session: None,
                } => Actor {
                    agent: Some("queue".into()),
                    session: Some("run".into()),
                },
                actor => actor,
            };
            let swept = sweep_due(db).and_then(|due| match due {
                true => sweep_merged(ledger, db, &actor, "chaperone queue run"),
                false => Ok(Value::Null),
            });
            let merges = match swept {
                Ok(swept) => swept,
                Err(e) => json!({ "error": ErrorBody::from_cli(&e).message }),
            };
            let ci = tail::run(ledger, db);
            let high_risk = high_risk::start(ledger, db);
            let quiet = quiet::nudge(ledger, &actor);
            // Before the reads of all rows, which a slow link does not end in time (#812).
            let [suites, captures] = suites::serve(db, machines);
            // In a process of its own, so a slow link holds up no suite and no lane.
            let _ = numbers::start(machines);
            // Kept for the lanes and the orchestrator here, which wait for no reading.
            let decisions = machines.ask(DECISIONS, true);
            let mut others = Others::read(ledger, db, true, |view| machines.ask(view, true))?;
            decisions.join();
            let asked = blockers::ask(ledger, db, &others.held())?;
            others.issues = blockers::kept(db);
            let orchestrators = match orchestrate::tend(ledger, db, &actor, None, false, &others) {
                Ok(rows) => json!(rows),
                Err(e) => {
                    let e = ErrorBody::from_cli(&e);
                    json!({ "error": e.message, "code": e.code })
                }
            };
            let mut ran = start_all(ledger, db, machines, &actor, merges, quiet, orchestrators)?;
            if let Outcome::One(ran) = &mut ran {
                ran["ci"] = ci;
                ran["high_risk"] = high_risk;
                ran["suites"] = suites;
                ran["captures"] = captures;
            }
            if let (Outcome::One(ran), Some(why)) = (&mut ran, asked)
                && let Some(unchecked) = ran["unchecked"].as_array_mut()
            {
                unchecked.push(json!(why));
            }
            Ok(ran)
        }
        QueueCmd::Level {
            level,
            repo,
            ready,
            dry_run,
            actor,
        } => {
            let actor = actor.or_owner()?;
            let dry_run = dry(dry_run);
            one(orchestrate::set_level(
                ledger, db, &actor, repo, level, ready, dry_run,
            )?)
        }
        QueueCmd::Pause {
            orchestrator,
            dry_run,
            actor,
        } => {
            let actor = actor.or_owner()?;
            let dry_run = dry(dry_run);
            match orchestrator {
                Some(repo) => one(orchestrate::pause(ledger, db, &actor, repo, true, dry_run)?),
                None => one(ledger.queue_switch(&actor, false, dry_run)??),
            }
        }
        QueueCmd::Resume {
            orchestrator,
            dry_run,
            actor,
        } => {
            let actor = actor.or_owner()?;
            let dry_run = dry(dry_run);
            match orchestrator {
                Some(repo) => one(orchestrate::pause(
                    ledger, db, &actor, repo, false, dry_run,
                )?),
                None => one(ledger.queue_switch(&actor, true, dry_run)??),
            }
        }
        QueueCmd::Direct {
            key,
            dry_run,
            actor,
        } => {
            let actor = actor.or_owner()?;
            one(ledger.queue_mark(&actor, &key, Mark::Direct, dry(dry_run))??)
        }
        QueueCmd::FullSend {
            state,
            lane,
            dry_run,
            actor,
        } => {
            let actor = actor.or_owner()?;
            one(switch(ledger, db, &actor, &lane, state, dry(dry_run))?)
        }
        QueueCmd::Move {
            key,
            before,
            last: _,
            dry_run,
            actor,
        } => {
            one(ledger.queue_move(&actor.or_owner()?, &key, before.as_deref(), dry(dry_run))??)
        }
        QueueCmd::Remove {
            key,
            after,
            dry_run,
            actor,
        } => {
            let (actor, dry_run) = (actor.or_owner()?, dry(dry_run));
            one(match after.is_empty() {
                true => ledger.queue_remove(&actor, &key, dry_run)??,
                false => ledger.queue_unafter(&actor, &key, &after, dry_run)??,
            })
        }
        QueueCmd::Limit {
            lanes,
            repo,
            dry_run,
            actor,
        } => one(ledger.queue_limit(&actor.or_owner()?, repo, lanes, dry(dry_run))??),
    }
}

/// Turns full send on or off. `note` is what that does not do.
pub fn switch(
    ledger: &Ledger,
    db: &Path,
    actor: &Actor,
    lane: &str,
    on: bool,
    dry_run: bool,
) -> Result<Value, CliError> {
    let target = ledger.full_send_target(lane)??;
    let mut done = value(ledger.full_send_switch(actor, lane, on, dry_run)??)?;
    let repo = target.repo.as_deref().unwrap_or_default();
    done["note"] = json!(match (on, &target.pr) {
        (true, _) => {
            let queue = ledger.queue()?.repos.remove(&repo.to_lowercase());
            let checkout = target.worktree.or(queue.map(|r| r.path));
            let limit = issues::profile(repo, checkout.as_deref()).map(|p| {
                p.get("risk")?
                    .get("orchestrator")?
                    .as_str()
                    .map(String::from)
            });
            match limit {
                Ok(limit) if limit.as_deref() == Some("none") => Some(format!(
                    "{repo} leaves every merge to the owner ([risk] orchestrator = \"none\"), so \
                     its orchestrator still merges nothing; it answers the lane's questions"
                )),
                Ok(_) => None,
                Err(why) => Some(format!(
                    "whether {repo} leaves every merge to the owner was not read: {why}"
                )),
            }
        }
        (false, Some(pr)) => Some(format!(
            "if {pr} is in GitHub's merge queue already, it stays there and merges"
        )),
        (false, None) => None,
    });
    if on && !dry_run {
        orchestrate::wake_soon(ledger, db, repo, false);
    }
    Ok(done)
}

fn say_level(added: &mut Value, on: Option<&str>) {
    let level = added["level"].as_str().and_then(Level::named);
    let repo = added["payload"]["repo"].as_str().unwrap_or_default();
    added["will_not_start"] = json!(level.and_then(|l| l.holds(repo, on)));
}

fn say_unseen(added: &mut Value, unread: &[String], on: Option<&str>) {
    let item = added["payload"]["key"].as_str().unwrap_or_default();
    let here = on.unwrap_or("this machine");
    let unread: String = unread.iter().map(|why| format!("; {why}")).collect();
    let unseen = added["unseen"].as_array().into_iter().flatten();
    let said: Vec<Value> = (unseen.filter_map(Value::as_str))
        .map(|key| {
            let how = unafter(item, key, on);
            json!(format!(
                "after {key}: {here} knows no lane of it{unread}; {item} waits until one it can read is merged ({how})"
            ))
        })
        .collect();
    if let Some(unchecked) = added["unchecked"].as_array_mut() {
        unchecked.extend(said);
    }
}

fn say_unread(added: &mut Value, why: Option<String>, on: Option<&str>) {
    let text = |k: &str| added["payload"][k].as_str().unwrap_or_default();
    let how = give_title(text("key"), text("repo"), on);
    let github = text("key").contains('#');
    let why = why.map(|why| match github {
        true => format!(
            "the issue's title and text were not read ({why}), so the queue does not have them; \
             its lane reads them again when it starts"
        ),
        false => format!(
            "the issue's title and text were not read ({why}). Where daisy cannot read them either, its lane \
             starts only once a plan names it, and its reviewers do not get the text. {how}"
        )
    });
    added["no_text"] = json!(why);
}

fn give_title(key: &str, repo: &str, on: Option<&str>) -> String {
    let queue = on.map_or("chaperone queue".into(), |m| {
        format!("chaperone queue --machine {m}")
    });
    format!(
        "To give them: `{queue} remove {key}`, then `{queue} add {key} --repo {repo} --title \"<title>\"`, \
         or `--source-text-stdin` for both"
    )
}

fn given(title: Option<&str>, stdin: bool) -> Result<Option<SourceText>, CliError> {
    if !stdin {
        return Ok(title.map(|title| SourceText {
            title: title.into(),
            body: None,
            url: None,
        }));
    }
    let bad = |why: String| refuse(format!("--source-text-stdin: {why}"));
    let input = std::io::stdin();
    if input.is_terminal() {
        return Err(bad("stdin is a terminal; pipe the JSON in".into()));
    }
    let mut raw = Vec::new();
    let read = input.take(STDIN_CAP + 1).read_to_end(&mut raw);
    read.map_err(|e| bad(e.to_string()))?;
    if raw.len() as u64 > STDIN_CAP {
        return Err(bad(format!("over {STDIN_CAP} bytes")));
    }
    let text = serde_json::from_slice(&raw).map_err(|e| bad(e.to_string()))?;
    Ok(Some(text))
}

/// A GitHub issue for another machine (`there`) is read by that machine: an older chaperone
/// refuses a text for one.
pub fn issue_text(
    key: &str,
    given: Option<SourceText>,
    there: bool,
) -> Result<(Option<SourceText>, Option<String>), CliError> {
    if let Some((repo, n)) = key.trim().split_once('#') {
        if given.is_some() {
            return Err(refuse(
                "--title and --source-text-stdin go with a tracker key: gh reads a GitHub issue"
                    .into(),
            ));
        }
        if there || !pr_ref_ok(key.trim()) {
            return Ok((None, None));
        }
        let read = github_issue(repo, n).and_then(|issue| {
            let title = issue["title"].as_str().filter(|t| !t.trim().is_empty());
            Ok(SourceText {
                title: title.ok_or("gh has no title for it")?.into(),
                body: Some(issue["body"].as_str().unwrap_or_default().into()),
                url: None,
            })
        });
        return Ok(match read {
            Ok(text) => (Some(text), None),
            Err(why) => (None, Some(why)),
        });
    }
    let key = key.trim().to_uppercase();
    if given.is_some() || !issue_key_ok(&key) {
        return Ok((given, None));
    }
    if !daisy_here() {
        return Ok((None, Some("daisy is not on this machine".into())));
    }
    let read = match daisy(&["linear", "get", &key]) {
        Ok(read) => read,
        Err(e) => return Ok((None, Some(ErrorBody::from_cli(&e).message))),
    };
    let data = &read["data"];
    let issue = data.get("issue").unwrap_or(data);
    let body = issue["description"].as_str().or(issue["body"].as_str());
    let title = issue["title"].as_str().filter(|t| !t.trim().is_empty());
    let text = title.map(|title| SourceText {
        title: title.into(),
        body: Some(body.unwrap_or_default().into()),
        url: issue["url"].as_str().map(String::from),
    });
    let why = text.is_none().then(|| "daisy has no title for it".into());
    Ok((text, why))
}

/// This ledger's items, as `queue list` prints them.
pub fn rows(ledger: &Ledger, held: &Elsewhere) -> Result<Vec<Value>, CliError> {
    let items = ledger.queue_with(held)?.items;
    items.into_iter().map(value).collect()
}

/// The queue, and the account a Claude item must start on. The account is read only when one could
/// start, as that can take a call to the CLI.
fn hold(
    ledger: &Ledger,
    db: &Path,
    held: &mut Elsewhere,
    read: bool,
) -> Result<(Queue, Option<String>), CliError> {
    let queue = ledger.queue_with(held)?;
    let next = |i: &QueueItem| i.waiting.is_none() && i.on_claude();
    if !queue.items.iter().any(next) {
        return Ok((queue, None));
    }
    match lane_account(db, read)? {
        Ok(account) => Ok((queue, account)),
        Err(why) => {
            held.claude = Some(why);
            Ok((ledger.queue_with(held)?, None))
        }
    }
}

/// Only places in the queue: the ready gate, the verdict and `merge` read none of it (#628).
fn settle(ledger: &Ledger, actor: &Actor) -> Result<Vec<Value>, CliError> {
    let quiet = ledger.now_plus(&format!("-{} seconds", starts::quiet_secs()))?;
    let lanes = ledger.queue()?.running.into_iter();
    let lanes = lanes.filter_map(|l| Some((l.work_id, l.told?)));
    let lanes: Vec<_> = lanes.filter(|(_, t)| t.settled || t.at <= quiet).collect();
    if lanes.is_empty() {
        return Ok(Vec::new());
    }
    let agents = agents(OsStr::new("herdr")).unwrap_or_default();
    let mut done = Vec::new();
    for (id, told) in lanes {
        let lane = ledger.work_get(id, &ledger.now()?)??;
        let (wt, name) = (lane.worktree_path.as_deref(), lane.agent.as_deref());
        let Ok(Some(head)) = observed_head(wt, lane.branch.as_deref()) else {
            continue;
        };
        let same = sha_prefix_eq(&told.commit, &head, 7..=40, false);
        let mut listed = agents.as_array().into_iter().flatten();
        let agent = listed.find(|a| name.is_some() && a["name"].as_str() == name);
        let status = agent.and_then(|a| a["agent_status"].as_str());
        let clean = || {
            let until = Instant::now() + STATUS_TIMEOUT;
            let status = harness_git(Path::new(wt?), &["status", "--porcelain"], until);
            status.ok().filter(|(out, _)| out.is_empty())
        };
        let turns = match told.settled {
            true => !same || status == Some("working"),
            false => same && matches!(status, Some("idle" | "done")) && clean().is_some(),
        };
        if !turns {
            continue;
        }
        if ledger.queue_settle(actor, id, &told, &head)?.is_ok() {
            done.push(json!({ "work_id": id, "waits_for_merge": !told.settled }));
        }
    }
    Ok(done)
}

/// Starts what may start, each item at most once. A start takes long enough
/// for the queue and the other machines to change.
fn start_all(
    ledger: &Ledger,
    db: &Path,
    machines: &Machines,
    actor: &Actor,
    merges: Value,
    quiet: Value,
    orchestrators: Value,
) -> Result<Outcome, CliError> {
    let _held = lock_queue(db)??;
    let went_on = holds::go_on(ledger, db, actor);
    let settled = settle(ledger, actor)?;
    let (mut started, mut failed) = (Vec::new(), Vec::new());
    let (mut tried, mut unchecked) = (HashSet::new(), BTreeSet::new());
    let (prompted, bots) = match ledger.queue()?.paused {
        true => (HashMap::new(), Value::Null),
        false => (
            starts::retry(ledger)?,
            bots::start(ledger, machines, actor)
                .unwrap_or_else(|e| json!({ "error": ErrorBody::from_cli(&e).message })),
        ),
    };
    let stopped = loop {
        let others = Others::read(ledger, db, false, |view| machines.ask(view, true))?;
        let mut held = others.held();
        let (queue, account) = hold(ledger, db, &mut held, true)?;
        unchecked.extend(held.unread);
        let next = |i: &&QueueItem| i.waiting.is_none() && !tried.contains(&i.key);
        let Some(item) = queue.items.iter().find(next) else {
            break None;
        };
        tried.insert(item.key.clone());
        let repo = &queue.repos[&item.repo.to_lowercase()];
        let room = format!(
            "next in the queue, with {} of {} lanes working",
            queue.lanes(None).working,
            queue.limits.machine.unwrap_or_default()
        );
        let spawned = match ledger.queue_reopen(actor, &item.key)? {
            Ok(()) => {
                let text = ledger.queue_text(&item.key)?;
                spawn(item, text, &repo.path, &room, account.as_deref())
            }
            Err(refused) => Ok(Spawned::Failed(refused.to_string())),
        };
        let spawned = match spawned {
            Ok(spawned) => spawned,
            Err(why) => {
                if !queue.stopped.is_some_and(|told| same_reason(&told, &why)) {
                    ledger.queue_stop(actor, &why)??;
                }
                break Some(why);
            }
        };
        if let Spawned::Failed(why) = &spawned
            && pr_ref_ok(&item.key)
            && github::is_limit(why)
            && ledger.queue()?.items.iter().any(|i| i.key == item.key)
        {
            let why = github::refused(Api::Graphql);
            unchecked.insert(format!("{} not started: {why}", item.key));
            continue;
        }
        let row = match ledger.queue_start(actor, item, spawned)? {
            Ok(row) => row,
            Err(refused) => {
                failed.push(json!({ "key": item.key, "why": refused.to_string() }));
                continue;
            }
        };
        let row = json!(row);
        let (kind, row) = (row["kind"].clone(), row["payload"].clone());
        if kind == "queue.started" {
            started.push(row);
            continue;
        }
        failed.push(row);
    };
    let unstarted = starts::watch(ledger, actor, prompted)?;
    started.retain(|s| !unstarted.iter().any(|u| u["work_id"] == s["work_id"]));
    failed.extend(unstarted);
    one(json!({
        "started": started, "failed": failed, "stopped": stopped, "merges": merges,
        "went_on": went_on, "settled": settled, "quiet": quiet, "orchestrators": orchestrators,
        "unchecked": unchecked, "bots": bots,
    }))
}

/// Runs `spawn` for `item`. An error is why no item can start now. `spawn` is the owner's own
/// program (#489): it makes the worktree, claims the lane, starts the agent, and its last line on
/// stdout is JSON with `status` (`started`) and `why` (the plan it picked).
fn spawn(
    item: &QueueItem,
    text: Option<SourceText>,
    checkout: &str,
    room: &str,
    account: Option<&str>,
) -> Result<Spawned, String> {
    let mut cmd = Command::new("spawn");
    cmd.args(["--repo", checkout, "--no-focus"]);
    for (flag, value) in [("--agent", &item.agent), ("--spec", &item.spec)] {
        if let Some(value) = value {
            cmd.args([flag, value]);
        }
    }
    if let Some(account) = account.filter(|_| item.on_claude()) {
        cmd.args(["--account", account]);
    }
    let mut input = None;
    if !pr_ref_ok(&item.key) {
        match &item.title {
            Some(title) => drop(cmd.args(["--title", &format!("{}={title}", item.key)])),
            None if daisy_here() => {}
            None => {
                return Ok(Spawned::Failed(format!(
                    "{} has no title, and daisy is not on this machine to read it. {}",
                    item.key,
                    give_title(&item.key, &item.repo, None)
                )));
            }
        }
        if let Some(text) = text.filter(|t| t.body.is_some()) {
            cmd.arg("--source-text-stdin");
            input = Some(json!(text).to_string());
        }
    }
    cmd.arg(&item.key).current_dir(std::env::temp_dir());
    let input = input.as_ref().map(String::as_bytes);
    let done = match child::run_fed(&mut cmd, input, Instant::now() + SPAWN_TIMEOUT, 1 << 20) {
        Ok(done) => done,
        Err(Failed::Spawn(e)) => return Err(format!("spawn did not start: {e}")),
        Err(Failed::TimedOut) => {
            let secs = SPAWN_TIMEOUT.as_secs();
            return Ok(Spawned::Failed(format!("spawn: no answer in {secs}s")));
        }
        Err(Failed::Wait(e)) => return Ok(Spawned::Failed(format!("spawn: {e}"))),
    };
    if !done.status.success() {
        let why = match last_line(&done.err) {
            line if line.is_empty() => format!("spawn: {}", done.status),
            line => line,
        };
        return if done.status.code() == Some(NOTHING_CAN_START) {
            Err(why)
        } else {
            Ok(Spawned::Failed(why))
        };
    }
    let said: Value = serde_json::from_str(&last_line(&done.out)).unwrap_or_default();
    Ok(match said["status"].as_str() {
        Some("started") => {
            let plan = said["why"].as_str().map(|w| format!("; plan: {w}"));
            Spawned::Started(format!("{room}{}", plan.unwrap_or_default()))
        }
        status => Spawned::Nothing(format!(
            "spawn started no lane: it said {}",
            status.unwrap_or("nothing")
        )),
    })
}

fn last_line(out: &[u8]) -> String {
    let text = String::from_utf8_lossy(out);
    let line = text.lines().rev().find(|l| !l.trim().is_empty());
    line.unwrap_or_default().trim().to_string()
}

/// Whether two reasons differ only in their numbers: what a plan has left
/// changes with each reading.
fn same_reason(a: &str, b: &str) -> bool {
    let words = |s: &str| s.replace(|c: char| c.is_ascii_digit(), "");
    words(a) == words(b)
}
