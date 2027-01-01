//! What the screen shows, read as the commands read it, and the writes it
//! asks for.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chaperone_core::child;
use chaperone_core::ledger::{Actor, Evidence, Ledger, LedgerError, Refusal};
use chaperone_core::merge::prompt_agent;
use chaperone_core::queue::{Level, QueueAdd, SourceText};
use chaperone_core::work::LaneStory;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::cli::{ActorArgs, BotArgs, BotsCmd};
use crate::inbox::PrStates;
use crate::machines::{DAILY, INBOX, LANES, Machines, QUEUE, View, replace, unread};
use crate::merge::typed_from;
use crate::output::{CliError, ErrorBody, Meta, Outcome};
use crate::queue::{Others, issue_text};
use crate::{
    bots, checks, inbox, issues, lanes, merge, old_hooks, orchestrate, plans, queue, said, work,
};

const REREAD_MACHINES: Duration = Duration::from_secs(30);
const LOOK_FOR_WRITES: Duration = Duration::from_millis(400);
const REREAD_FOR_LEASES: Duration = Duration::from_secs(30);
const LOOK_FOR_AGENTS: Duration = Duration::from_secs(3);
const LOOK_FOR_PRS: Duration = Duration::from_secs(30);
const LOOK_FOR_SWEEPS: Duration = Duration::from_secs(30);
const CLI_TIMEOUT: Duration = Duration::from_secs(10);
const GITHUB_TIMEOUT: Duration = Duration::from_secs(30);
/// The repos asked of GitHub, last pushed first; its largest page.
pub const REPOS: usize = 100;
const LAST_NUMBERS: &str = "home-last.json";

#[derive(Default)]
pub struct Snapshot {
    /// `chaperone inbox --json`'s rows.
    pub inbox: Vec<Value>,
    /// `chaperone lanes`' rows, less the lanes done or not started.
    pub lanes: Vec<Value>,
    /// `chaperone queue list`'s rows.
    pub queue: Vec<Value>,
    /// The rest of this machine's `Queue`: its limits, repos, lanes and whether it is paused.
    pub state: Value,
    /// `source_freshness.machines` of each of the three, null with no other
    /// machine.
    pub read: [Value; 3],
    pub page: Option<(i64, Result<Box<LaneStory>, String>)>,
}

pub enum Want {
    Page(Option<i64>),
    Agents(Option<Vec<Value>>),
    Prs(PrStates),
    Reread,
}

pub fn follow(
    ledger: &Ledger,
    machines: &Machines,
    db: &Path,
    wanted: &Receiver<Want>,
    send: impl Fn(Result<Snapshot, String>) -> bool,
) {
    let (mut page, mut agents, mut prs) = (None, None, PrStates::new());
    let (mut seen, mut read) = (None, Instant::now());
    let mut others = None;
    loop {
        let before_read = ledger.data_version().ok();
        let kept = machines.version();
        let wrote = before_read.is_none() || seen != before_read || others != kept;
        if wrote || read.elapsed() > REREAD_FOR_LEASES {
            (seen, others, read) = (before_read, kept, Instant::now());
            let snapshot = snapshot(ledger, machines, db, page, agents.as_deref(), &prs);
            if !send(snapshot.map_err(|e| ErrorBody::from_cli(&e).message)) {
                return;
            }
        }
        let mut next = wanted.recv_timeout(LOOK_FOR_WRITES);
        while let Ok(want) = next {
            match want {
                Want::Page(id) => page = id,
                Want::Agents(found) => agents = found,
                Want::Prs(found) => prs = found,
                Want::Reread => {}
            }
            seen = None;
            next = wanted.try_recv().map_err(|_| RecvTimeoutError::Timeout);
        }
        if let Err(RecvTimeoutError::Disconnected) = next {
            return;
        }
    }
}

pub fn follow_agents(send: impl Fn(Option<Vec<Value>>) -> bool) {
    let mut last = None;
    loop {
        let agents = (lanes::herdr_agents().ok()).and_then(|(a, _)| a.as_array().cloned());
        if agents != last {
            last.clone_from(&agents);
            if !send(agents) {
                return;
            }
        }
        thread::sleep(LOOK_FOR_AGENTS);
    }
}

pub fn follow_prs(db: &Path, send: impl Fn(PrStates) -> bool) {
    let Ok(ledger) = Ledger::open(db) else {
        return;
    };
    let mut last = PrStates::new();
    loop {
        let lanes = ledger.now().and_then(|now| ledger.lanes(&now, false, None));
        if let Ok(mut prs) = lanes.map(|lanes| inbox::pr_states(&lanes)) {
            keep_known(&mut prs, &last);
            if prs != last {
                last.clone_from(&prs);
                if !send(prs) {
                    return;
                }
            }
        }
        thread::sleep(LOOK_FOR_PRS);
    }
}

pub fn keep_known(prs: &mut PrStates, last: &PrStates) {
    for (pr, read) in prs {
        if let (Err(why), Some(Ok(known))) = (&*read, last.get(pr)) {
            let mut known = known.clone();
            let since = known["unread_since"].as_u64().unwrap_or_else(now);
            let secs = now().saturating_sub(since);
            known["unread_since"] = json!(since);
            known["unread"] = json!(format!("not read for {}: {why}", inbox::span(secs)));
            *read = Ok(known);
        }
    }
}

/// Records the merges GitHub made while the UI is open, in a process of its
/// own that outlives it. What fails is tried again when the next is due.
pub fn keep_swept(db: &Path) {
    let (Ok(chaperone), Ok(db)) = (std::env::current_exe(), db.canonicalize()) else {
        return;
    };
    loop {
        if work::sweep_due(&db).unwrap_or(false) {
            let _ = Command::new(&chaperone)
                .arg("--db")
                .arg(&db)
                .args(["work", "sweep-merged"])
                .args(["--agent", "ui", "--session", "sweep"])
                .current_dir(std::env::temp_dir())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .status();
        }
        thread::sleep(LOOK_FOR_SWEEPS);
    }
}

pub fn snapshot(
    ledger: &Ledger,
    machines: &Machines,
    db: &Path,
    page: Option<i64>,
    agents: Option<&[Value]>,
    prs: &PrStates,
) -> Result<Snapshot, CliError> {
    let now = ledger.now()?;
    let own = ledger.lanes(&now, false, None)?;
    let add = |rows: &mut Vec<Value>, view| {
        let read = machines.add(rows, machines.last(view, None));
        read.unwrap_or_default()
    };
    let others = Others::read(ledger, db, false, |view| machines.last(view, None))?;
    let mut inbox = inbox::rows(ledger, db, &others, agents)?;
    inbox.extend(old_hooks::rows(ledger, db, agents.unwrap_or_default())?);
    inbox::merge_queues(ledger, &mut inbox, &own, prs)?;
    let inbox_read = inbox::gather(&mut inbox, machines, machines.last(INBOX, None));
    let inbox_read = inbox_read.unwrap_or_default();
    let mut state = json!(ledger.queue_with(&others.held())?);
    let mut queue = match state["items"].take() {
        Value::Array(items) => items,
        _ => Vec::new(),
    };
    let queue_read = add(&mut queue, QUEUE);
    let mut lanes = lanes::rows(ledger, &own, agents, &Value::Null)?;
    let lanes_read = add(&mut lanes, LANES);
    lanes::sort(&mut lanes);
    lanes.retain(|l| !matches!(l["lane"].as_str(), Some("done" | "queued")));
    lanes.sort_by_key(|l| str(l, "repo").to_lowercase());
    let page = page.map(|id| {
        let story = match ledger.lane_story(&id.to_string(), &now, &Evidence::beside(db)) {
            Ok(Ok(story)) => Ok(Box::new(story)),
            Ok(Err(refusal)) => Err(refusal.to_string()),
            Err(e) => Err(e.to_string()),
        };
        (id, story)
    });
    Ok(Snapshot {
        inbox,
        lanes,
        queue,
        state,
        read: [inbox_read, lanes_read, queue_read],
        page,
    })
}

/// What is not in the ledger and too slow to wait for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Read {
    Repos,
    Issues(String),
    /// What `queue next` says on another machine.
    State(String),
    Lane(String, i64),
    BeforeMerge(String, String),
    /// Every account, by its last reading when that is at most so many seconds old.
    Plans(u32),
    KeptPlans,
    /// What `stats --daily` says, kept for the next start with these [`App::counts`].
    ///
    /// [`App::counts`]: super::app::App::counts
    Daily(Option<[usize; 2]>),
    /// What `lanes --merge-queue` says, each repo with the time (`at`) of its reading.
    MergeQueues,
    /// What `bots list` says, asking the other machines when true, else as last kept; and after
    /// how many actions on a bot it was asked.
    Bots(bool, usize),
}

impl Read {
    pub fn run(&self, db: &Path, machines: &Machines) -> Result<Vec<Value>, String> {
        let gh = |args: &[&str]| -> Result<Vec<Value>, String> {
            let out = child::cli("gh", OsStr::new("gh"), args, GITHUB_TIMEOUT, "")?;
            serde_json::from_str(&out).map_err(|e| format!("gh {}: {e}", args[0]))
        };
        match self {
            Read::Repos => {
                let page = format!("user/repos?sort=pushed&per_page={REPOS}");
                gh(&["api", &page])
            }
            Read::Issues(repo) => {
                let ledger = Ledger::open(db).map_err(|e| e.to_string())?;
                Ok(vec![issues::read(&ledger, repo, None)])
            }
            Read::State(machine) => {
                let asked = machines.remote(Some(machine)).and_then(|r| match r {
                    Some(remote) => remote.write(&["queue", "next"].map(String::from)),
                    None => Ok(Value::Null),
                });
                Ok(vec![asked.map_err(|e| ErrorBody::from_cli(&e).message)?])
            }
            Read::Lane(machine, work) => {
                let asked = machines.remote(Some(machine)).and_then(|r| match r {
                    Some(remote) => remote.lane(&work.to_string()),
                    None => Ok(Value::Null),
                });
                Ok(vec![asked.map_err(|e| ErrorBody::from_cli(&e).message)?])
            }
            Read::BeforeMerge(pr, head) => {
                let rows = lanes::before_merge(Some(pr), head);
                Ok(rows.iter().map(|rows| json!(rows)).collect())
            }
            Read::MergeQueues => {
                let mut meta = Meta::default();
                let read = Ledger::open(db).map_err(CliError::from);
                let read = read.and_then(|ledger| {
                    lanes::merge_queues(&ledger, machines, false, None, false, &mut meta)
                });
                let rows = match read.map_err(|e| ErrorBody::from_cli(&e).message)? {
                    Outcome::Page(page) => page.items,
                    _ => Vec::new(),
                };
                let mut repos = meta.source_freshness.unwrap_or_default()["merge_queues"].take();
                for read in repos
                    .as_object_mut()
                    .into_iter()
                    .flat_map(|r| r.values_mut())
                {
                    read["at"] = json!(read["age_secs"].as_u64().map(|age| now() - age));
                }
                Ok(vec![json!({ "rows": rows, "repos": repos })])
            }
            Read::Daily(counts) => {
                let read = || -> Result<Value, CliError> {
                    let ledger = Ledger::open(db)?;
                    let now = ledger.now()?;
                    let mut prs = ledger.merged_prs(&now)?;
                    let read = machines.add(&mut prs, machines.last(DAILY, None));
                    let mut daily = ledger.daily(&now, &machines.machine, prs)??;
                    daily["machines"] = json!(read);
                    daily["counts"] = json!(counts);
                    Ok(daily)
                };
                let daily = read().map_err(|e| ErrorBody::from_cli(&e).message)?;
                let _ = replace(&db.with_file_name(LAST_NUMBERS), &daily);
                Ok(vec![daily])
            }
            Read::Bots(live, _) => Ok(vec![read_bots(db, machines, *live)]),
            Read::Plans(_) | Read::KeptPlans => {
                let max_age = match self {
                    Read::Plans(max_age) => Some(*max_age),
                    _ => None,
                };
                let list = db.with_file_name("plans.toml");
                if max_age.is_none() && !list.exists() {
                    let list = list.display();
                    return Err(format!(
                        "No account is listed. Write them in {list}, as `chaperone plans --help` says"
                    ));
                }
                let rows = Ledger::open(db)
                    .map_err(CliError::from)
                    .and_then(|ledger| plans::run(&ledger, db, true, max_age, false));
                match rows.map_err(|e| ErrorBody::from_cli(&e).message)? {
                    Outcome::Page(page) => Ok(page.items),
                    _ => Ok(Vec::new()),
                }
            }
        }
    }
}

/// What [`Read::Daily`] kept last, null when it never did.
pub fn last_numbers(db: &Path) -> Value {
    let kept = std::fs::read(db.with_file_name(LAST_NUMBERS));
    let kept = kept.map(|text| serde_json::from_slice(&text).unwrap_or_default());
    kept.unwrap_or_default()
}

/// The bots, each with the time (`at`) of its reading, and what was `unread` and why, by machine.
fn read_bots(db: &Path, machines: &Machines, live: bool) -> Value {
    let (list, mut meta) = (BotsCmd::List { live }, Meta::default());
    let read = Ledger::open(db).map_err(CliError::from);
    let read = read.and_then(|l| bots::run(&l, machines, None, list, &[], &mut meta));
    let fresh = meta.source_freshness.unwrap_or_default();
    let (mut rows, mut why) = (Vec::new(), BTreeMap::new());
    match read {
        Ok(Outcome::Page(page)) => rows = page.items,
        Ok(_) => {}
        Err(e) => drop(why.insert(&*machines.machine, ErrorBody::from_cli(&e).message)),
    }
    for (name, read) in fresh["machines"].as_object().into_iter().flatten() {
        if let Some(not) = unread(read) {
            why.insert(name, not);
        }
    }
    if let Some(not) = fresh["github"]["error"].as_str() {
        why.insert("GitHub", not.into());
    }
    for row in &mut rows {
        row["at"] = json!(now() - row["age_secs"].as_u64().unwrap_or(0));
    }
    json!({ "rows": rows, "unread": why })
}

/// Identity taken when the UI opens; `replaced` compares against it.
pub struct Binary {
    path: PathBuf,
    was: [u64; 4],
}

impl Binary {
    pub fn running() -> Option<Binary> {
        Binary::at(std::env::current_exe().ok()?)
    }

    pub fn at(path: PathBuf) -> Option<Binary> {
        let was = identity(&path)?;
        Some(Binary { path, was })
    }

    /// No file at all is an install under way, so it does not count as replaced.
    pub fn replaced(&self) -> bool {
        identity(&self.path).is_some_and(|now| now != self.was)
    }
}

fn identity(path: &Path) -> Option<[u64; 4]> {
    let m = path.metadata().ok()?;
    Some([m.ino(), m.size(), m.mtime() as u64, m.mtime_nsec() as u64])
}

/// This machine's host name without its domain, `-` when it cannot be read.
pub fn machine() -> String {
    let name = child::cli("hostname", OsStr::new("hostname"), &["-s"], CLI_TIMEOUT, "");
    name.map_or("-".into(), |n| n.trim().to_string())
}

/// Keeps the other machines' readings new while the screen is open.
pub fn follow_machines(machines: &Machines) {
    loop {
        reread(machines, &[INBOX, LANES, QUEUE, DAILY]);
        if let Ok(ledger) = Ledger::open(machines.db()) {
            // A machine that is not read is named by its rows.
            let _ = crate::said::fetch(&ledger, machines.db());
        }
        thread::sleep(REREAD_MACHINES);
    }
}

fn reread(machines: &Machines, views: &[View]) {
    thread::scope(|s| {
        for (view, args) in views {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            s.spawn(move || machines.reread(view, &args));
        }
    });
}

#[derive(Debug, PartialEq)]
pub enum Job {
    Answer {
        machine: Option<String>,
        id: i64,
        text: String,
    },
    Overrule {
        machine: Option<String>,
        id: i64,
        text: String,
    },
    Merge {
        machine: Option<String>,
        work: i64,
        head: String,
    },
    Approve {
        machine: Option<String>,
        work: i64,
        head: String,
    },
    Jump {
        pane: Option<String>,
        workspace: String,
    },
    Send {
        machine: Option<String>,
        repo: String,
        keys: Vec<String>,
        label: Option<String>,
    },
    Write {
        machine: Option<String>,
        repo: String,
        text: String,
        start: bool,
    },
    Move {
        machine: Option<String>,
        key: String,
        before: Option<String>,
    },
    Remove {
        machine: Option<String>,
        key: String,
    },
    FullSend {
        machine: Option<String>,
        /// A lane's work id, or a queue item's key.
        name: String,
        on: bool,
    },
    Pause(Option<String>, bool),
    Orchestrator(Option<String>, String, bool),
    /// Lanes at once, by machine and repo; no repo is the whole machine.
    Limit(Vec<(Option<String>, Option<String>, u32)>),
    Level(Vec<(Option<String>, String, Level)>),
    /// `run`, `pause` or `resume` a bot; `repo` is where it runs.
    Bot {
        machine: Option<String>,
        act: &'static str,
        id: String,
        repo: String,
    },
}

impl Job {
    pub fn run(self, db: &Path, owner: &ActorArgs, read_only: bool) -> Result<String, String> {
        let said = |e: CliError| ErrorBody::from_cli(&e).message;
        let who = || owner.or_owner().map_err(|e| said(e.into()));
        let open = |command| match read_only {
            true => Err(said(CliError::ReadOnly(command))),
            false => Ledger::open(db).map_err(|e| said(e.into())),
        };
        let one = |outcome| match outcome {
            Outcome::One(v) => v,
            _ => Value::Null,
        };
        let queue = |command, machine| -> Result<Queue, String> {
            Ok(Queue {
                ledger: open(command)?,
                machines: Machines::load(db).map_err(said)?,
                machine,
                who: who()?,
            })
        };
        match self {
            Job::Answer { machine, id, text } => {
                let ledger = open("answer")?;
                let machines = Machines::load(db).map_err(said)?;
                let (id, from) = ((machine, id), typed_from("ui"));
                let from = from.as_deref();
                let out = inbox::answer(
                    &ledger,
                    &machines,
                    id,
                    &text,
                    None,
                    (None, false),
                    from,
                    owner,
                )
                .map_err(said)?;
                let out = one(out);
                let told = match out["tell_error"].as_str() {
                    None => "Answered, and the lane was told".into(),
                    Some(why) => format!("Answered, not yet read: {why}"),
                };
                Ok(match out["not_passed_on"].as_str() {
                    None => told,
                    Some(why) => format!("{told}; {why}"),
                })
            }
            Job::Overrule { machine, id, text } => {
                let ledger = open("overrule")?;
                let machines = Machines::load(db).map_err(said)?;
                let to = (machine, id);
                let out = orchestrate::overrule(&ledger, db, &machines, to, &text, owner);
                Ok(match one(out.map_err(said)?)["tell_error"].as_str() {
                    None => "Overruled, and the lane was told".into(),
                    Some(why) => format!("Overruled. The lane was not told yet: {why}"),
                })
            }
            Job::Merge {
                machine,
                work,
                head,
            } => {
                let ledger = open("merge")?;
                let (actor, by) = owner.merges(None).map_err(|e| said(e.into()))?;
                let machines = Machines::load(db).map_err(said)?;
                let (out, on) = match machines.remote(machine.as_deref()).map_err(said)? {
                    Some(remote) => {
                        let (work, head) = (format!("--work={work}"), format!("--head={head}"));
                        let args = as_actor(vec!["merge", &work, &head], "--agent", &actor);
                        let out = remote.merge(&args).map_err(said)?;
                        reread(&machines, &[INBOX, LANES]);
                        (out, format!(" on {}", machine.unwrap_or_default()))
                    }
                    None => {
                        let by = by.as_deref();
                        let out = merge::merge(
                            &ledger,
                            db,
                            work,
                            Some(head),
                            None,
                            by,
                            &actor,
                            &|_| (),
                            None,
                        );
                        (one(out.map_err(said)?), String::new())
                    }
                };
                let mut said = match out["merge_sha"].as_str() {
                    Some(sha) => format!("Merged {} as {}{on}", str(&out, "pr"), short(sha)),
                    None => format!("{} is in GitHub's merge queue", str(&out, "pr")),
                };
                let warnings = out["warnings"].as_array().into_iter().flatten();
                let mut warnings = warnings.filter_map(Value::as_str);
                if let Some(why) = warnings.find_map(|w| w.strip_prefix("fits: ")) {
                    said += &format!(", {why}");
                }
                if let Some(why) = out["tell_error"].as_str() {
                    said += &format!(", but the lane was not told: {why}");
                }
                if let Some(why) = out["stop_error"].as_str() {
                    said += &format!(", but its processes may still run: {why}");
                }
                Ok(said)
            }
            Job::Approve {
                machine,
                work,
                head,
            } => {
                let ledger = open("approve")?;
                merge::approves(work).map_err(|e| said(e.into()))?;
                let machines = Machines::load(db).map_err(said)?;
                let on = match machines.remote(machine.as_deref()).map_err(said)? {
                    Some(remote) => {
                        let args = ["approve".into(), format!("--work={work}")];
                        let args = [&args[..], &[format!("--head={head}")]].concat();
                        remote.write(&args).map_err(said)?;
                        reread(&machines, &[LANES]);
                        format!(" on {}", machine.unwrap_or_default())
                    }
                    None => {
                        checks::approve(&ledger, work, Some(&head)).map_err(said)?;
                        String::new()
                    }
                };
                Ok(format!(
                    "Approved {}{on}: the repo's orchestrator, if it has one on, merges it once its checks pass",
                    short(&head)
                ))
            }
            Job::Jump { pane, workspace } => {
                let args = match &pane {
                    Some(pane) => ["agent", "focus", pane],
                    None => ["workspace", "focus", &workspace],
                };
                child::cli("herdr", OsStr::new("herdr"), &args, CLI_TIMEOUT, "")?;
                Ok("Herdr shows its terminal".into())
            }
            Job::Send {
                machine,
                repo,
                keys,
                label,
            } => {
                let to = queue("queue add", machine)?;
                (to.machines.may_run(&repo, to.name())).map_err(said)?;
                let label_arg = label.as_ref().map(|l| format!("--label={l}"));
                let (mut sent, mut refused) = (0, Vec::new());
                let (mut unchecked, mut unread) = (BTreeSet::new(), Vec::new());
                let others =
                    Others::for_add(&to.ledger, db, &to.machines, to.name(), false, |view| {
                        to.machines.last(view, None)
                    });
                let others = others.map_err(said)?;
                let target = to.name().unwrap_or(&to.machines.machine);
                let there = to.machines.remote(to.name()).map_err(said)?.is_some();
                for key in &keys {
                    let mut add = QueueAdd {
                        key: key.clone(),
                        repo: Some(repo.clone()),
                        label: label.clone(),
                        ..QueueAdd::default()
                    };
                    let mut words = vec!["add", key, "--repo", &repo];
                    words.extend(label_arg.as_deref());
                    let free = others.refuse_taken(target, key);
                    let done = free.and_then(|not| {
                        let (text, why) = issue_text(key, None, there)?;
                        add.source_text = text.clone();
                        let here = |l: &Ledger, who: &Actor| l.queue_add(who, &add, false);
                        let done = to.write_with(&words, text.as_ref(), here)?;
                        let why = why.or(done["no_text"].as_str().map(String::from));
                        unread.extend(why.map(|why| format!("{key}: {why}")));
                        Ok(not)
                    });
                    match done {
                        Ok(not) => {
                            sent += 1;
                            unchecked.extend(not);
                        }
                        Err(e) => {
                            let e = ErrorBody::from_cli(&e);
                            refused.push(e.message);
                            if e.code == "runtime_unavailable" {
                                break;
                            }
                        }
                    }
                }
                if sent > 0 && !there {
                    orchestrate::wake_soon(&to.ledger, db, &repo, false);
                }
                let mut on = to.done();
                if !unchecked.is_empty() {
                    let unchecked: Vec<String> = unchecked.into_iter().collect();
                    on += &format!(" (not checked: {})", unchecked.join("; "));
                }
                if sent > 0 && !unread.is_empty() {
                    on += &format!(" (title and text not read: {})", unread.join("; "));
                }
                match (sent, refused.join("; ")) {
                    (0, why) => Err(why),
                    (_, why) if !why.is_empty() => Ok(format!(
                        "Sent {sent} of {} to the queue{on}: {why}",
                        keys.len()
                    )),
                    (1, _) => Ok(format!("Sent {} to the queue{on}", keys[0])),
                    _ => Ok(format!("Sent {sent} issues to the queue{on}")),
                }
            }
            Job::Write {
                machine,
                repo,
                text,
                start,
            } => {
                if read_only {
                    return Err(said(CliError::ReadOnly("write to the orchestrator")));
                }
                let machines = Machines::load(db).map_err(said)?;
                match machines.remote(machine.as_deref()).map_err(said)? {
                    Some(remote) => drop(remote.tell(&repo, &text, start).map_err(said)?),
                    None if start => {
                        let ledger = open("write to the orchestrator")?;
                        orchestrate::start_with(&ledger, db, &who()?, repo, &text).map_err(said)?;
                    }
                    None => tell_orchestrator(&lanes::herdr_agents()?.0, &repo, &text)?,
                }
                Ok(
                    "Its orchestrator has it, and asks you in its terminal before it files any"
                        .into(),
                )
            }
            Job::Move {
                machine,
                key,
                before,
            } => {
                let to = queue("queue move", machine)?;
                let mut words = vec!["move", &key];
                match &before {
                    Some(before) => words.extend(["--before", before]),
                    None => words.push("--last"),
                }
                let moved = to.write(&words, |l, who| {
                    l.queue_move(who, &key, before.as_deref(), false)
                });
                let on = to.done();
                moved.map_err(said)?;
                Ok(format!("Moved {key}{on}"))
            }
            Job::Remove { machine, key } => {
                let to = queue("queue remove", machine)?;
                let removed =
                    to.write(&["remove", &key], |l, who| l.queue_remove(who, &key, false));
                let on = to.done();
                removed.map_err(said)?;
                Ok(format!("Took {key} out of the queue{on}"))
            }
            Job::FullSend { machine, name, on } => {
                if on && said::by_agent(owner) {
                    return Err(said(said::refusal("queue full-send on")));
                }
                let to = queue("queue full-send", machine)?;
                let state = if on { "on" } else { "off" };
                let done = match to.machines.remote(to.name()).map_err(said)? {
                    Some(remote) => {
                        let args = vec!["queue", "full-send", state, &name];
                        let done = remote.full_send(&as_actor(args, "--agent", &to.who));
                        reread(&to.machines, &[INBOX, LANES, QUEUE]);
                        done
                    }
                    None => queue::switch(&to.ledger, db, &to.who, &name, on, false),
                };
                let done = done.map_err(said)?;
                let there = to.name().map_or(String::new(), |m| format!(" on {m}"));
                let key = str(&done["payload"], "key");
                let note = done["note"].as_str().map(|note| format!(": {note}"));
                let note = note.unwrap_or_default();
                Ok(format!("Full send is {state} for {key}{there}{note}"))
            }
            Job::Pause(machine, pause) => {
                let to = queue("queue pause", machine)?;
                let word = if pause { "pause" } else { "resume" };
                to.write(&[word], |l, who| l.queue_switch(who, !pause, false))
                    .map_err(said)?;
                let on = to.done();
                Ok(match pause {
                    true => format!("Paused{on}: no lane starts, running lanes go on"),
                    false => format!("Resumed{on}"),
                })
            }
            Job::Orchestrator(machine, repo, pause) => {
                let word = if pause { "pause" } else { "resume" };
                let to = queue("queue pause", machine)?;
                match to.machines.remote(to.name()).map_err(said)? {
                    Some(remote) => {
                        let args = vec!["queue", word, "--orchestrator", &repo];
                        let done = remote.write(&as_actor(args, "--agent", &to.who));
                        reread(&to.machines, &[INBOX]);
                        done
                    }
                    None => orchestrate::pause(&to.ledger, db, &to.who, repo.clone(), pause, false),
                }
                .map_err(said)?;
                let on = to.name().map_or(String::new(), |m| format!(" on {m}"));
                Ok(match pause {
                    true => format!(
                        "Paused the orchestrator of {repo}{on}. Its lanes go on, and a merge \
                         already handed to GitHub cannot be called back"
                    ),
                    false => format!("Resumed the orchestrator of {repo}{on}"),
                })
            }
            Job::Limit(limits) => {
                for (machine, repo, lanes) in limits {
                    let to = queue("queue limit", machine)?;
                    let n = lanes.to_string();
                    let mut words = vec!["limit", &n];
                    words.extend(repo.iter().flat_map(|r| ["--repo", r]));
                    to.write(&words, |l, who| {
                        l.queue_limit(who, repo.clone(), lanes, false)
                    })
                    .map_err(said)?;
                    to.done();
                }
                Ok("Limits saved".into())
            }
            Job::Level(levels) => {
                let mut told = Vec::new();
                for (machine, repo, level) in levels {
                    let to = queue("queue level", machine)?;
                    let done = match to.machines.remote(to.name()).map_err(said)? {
                        Some(remote) => {
                            let args = vec!["queue", "level", level.name(), &repo];
                            remote.level(&as_actor(args, "--agent", &to.who))
                        }
                        None => {
                            let (ledger, who) = (&to.ledger, &to.who);
                            let repo = repo.clone();
                            orchestrate::set_level(ledger, db, who, repo, level, None, false)
                        }
                    };
                    let on = to.done();
                    let done = done.map_err(said)?;
                    let mut line = format!("{repo} is at {}{on}", str(&done, "level"));
                    if let Some(why) = done["close_error"].as_str() {
                        line += &format!(", but its orchestrator may still be open: {why}");
                    }
                    if let Some(why) = done["timer"].as_str() {
                        line += &format!(", but {why}");
                    }
                    told.push(line);
                }
                Ok(told.join(". "))
            }
            Job::Bot {
                machine,
                act,
                id,
                repo,
            } => {
                let ledger = open("bots")?;
                let machines = Machines::load(db).map_err(said)?;
                let who = who()?;
                let run = [&id, "--repo", &repo];
                let args = if act == "run" { &run[..] } else { &run[..1] };
                let there = as_actor([&["bots", act], args].concat(), "--agent", &who);
                let bot = BotArgs {
                    id: id.clone(),
                    actor: owner.clone(),
                };
                let (cmd, done) = match act {
                    "run" => (BotsCmd::Run { repo, bot }, "Queued a run of"),
                    "pause" => (BotsCmd::Pause(bot), "Paused"),
                    _ => (BotsCmd::Resume(bot), "Resumed"),
                };
                let (on, meta) = (machine.as_deref(), &mut Meta::default());
                let ran = bots::run(&ledger, &machines, on, cmd, &there, meta).map_err(said)?;
                let on = on.map_or(String::new(), |m| format!(" on {m}"));
                let waits = match &ran {
                    Outcome::One(ran) => ran["will_not_start"].as_str(),
                    _ => None,
                };
                let waits = waits.map_or(String::new(), |why| format!(", but {why}"));
                Ok(format!("{done} {id}{on}{waits}"))
            }
        }
    }
}

/// The queue a job writes to: this ledger's, or another machine's over ssh.
struct Queue {
    ledger: Ledger,
    machines: Machines,
    machine: Option<String>,
    who: Actor,
}

impl Queue {
    fn name(&self) -> Option<&str> {
        self.machine.as_deref()
    }

    /// `queue <words>` there, or `here` on this ledger.
    fn write<T>(
        &self,
        words: &[&str],
        here: impl FnOnce(&Ledger, &Actor) -> Result<Result<T, Refusal>, LedgerError>,
    ) -> Result<(), CliError> {
        self.write_with(words, None, here).map(drop)
    }

    fn write_with<T>(
        &self,
        words: &[&str],
        text: Option<&SourceText>,
        here: impl FnOnce(&Ledger, &Actor) -> Result<Result<T, Refusal>, LedgerError>,
    ) -> Result<Value, CliError> {
        let Some(remote) = self.machines.remote(self.name())? else {
            here(&self.ledger, &self.who)??;
            return Ok(Value::Null);
        };
        let args = [&["queue"], words].concat();
        let agent = match words[0] {
            "add" => "--actor-agent",
            _ => "--agent",
        };
        let args = as_actor(args, agent, &self.who);
        remote.queue_add(&args, text)
    }

    /// Reads the other machine's rows again, so the screen shows the write.
    /// Returns how a message names it.
    fn done(&self) -> String {
        let Some(name) = &self.machine else {
            return String::new();
        };
        reread(&self.machines, &[QUEUE]);
        format!(" on {name}")
    }
}

fn as_actor<'a>(mut args: Vec<&'a str>, agent: &'a str, who: &'a Actor) -> Vec<String> {
    for (flag, value) in [(agent, &who.agent), ("--session", &who.session)] {
        args.extend(value.iter().flat_map(|v| [flag, v]));
    }
    args.into_iter().map(String::from).collect()
}

/// How [`tell_orchestrator`]'s refusal starts when there is no session to tell.
pub const NONE_OPEN: &str = "No orchestrator of ";

pub fn orchestrator_agent<'a>(agents: &'a Value, repo: &str) -> Option<&'a Value> {
    let name = orchestrate::agent_name(repo);
    let mut all = agents.as_array().into_iter().flatten();
    all.find(|a| a["name"] == name.as_str())
}

pub fn tell_orchestrator(agents: &Value, repo: &str, text: &str) -> Result<(), String> {
    match orchestrator_agent(agents, repo) {
        None => {
            return Err(format!(
                "{NONE_OPEN}{repo} is open in Herdr: \
                 `chaperone orchestrate --repo <path to its checkout>` starts one"
            ));
        }
        Some(a) if matches!(str(a, "agent_status"), "idle" | "done") => {}
        Some(a) => {
            let status = str(a, "agent_status");
            return Err(format!(
                "The orchestrator of {repo} is {status}: send it again when it waits for a prompt"
            ));
        }
    }
    let name = orchestrate::agent_name(repo);
    prompt_agent(OsStr::new("herdr"), &name, &owner_asks(repo, text))
}

pub const ASKS_FOR_WORK: &str = "The owner asks for new work in ";

pub fn owner_asks(repo: &str, text: &str) -> String {
    format!(
        "{ASKS_FOR_WORK}{repo}: {text}\n\
         Draft the issue or issues it needs and show them here. File none until the owner says \
         yes in this terminal; then file all of those first, and add each with `chaperone queue add` \
         last."
    )
}

/// Where a row's why names a command, says the key that does it instead.
pub fn says(row: &Value) -> String {
    let first = |fields: &[&str]| {
        let mut texts = fields.iter().map(|f| str(row, f));
        texts.find(|t| !t.is_empty()).unwrap_or_default().into()
    };
    match str(row, "group") {
        "repo" => repo_says(row),
        "queue" | "" => with_key(first(&["why", "waiting"])),
        "blocked" => str(row, "why").into(),
        _ => first(&["why", "question", "title", "state"]),
    }
}

fn repo_says(row: &Value) -> String {
    let watched = match str(row, "level") {
        "auto" => "runs by itself",
        "watch" => "watched",
        "off" => return "not watched: s in the Queue changes that".into(),
        _ => return str(row, "why").into(),
    };
    let now = match (str(row, "state"), str(row, "orchestrator")) {
        ("looked after", "busy") => "its orchestrator is at work",
        ("looked after", "not known") => "but Herdr does not say if its orchestrator is open",
        ("looked after", _) => "all quiet",
        ("not looked after", _) => "but it needs you: its other row says why",
        _ => return str(row, "why").into(),
    };
    format!("{watched}, {now}")
}

pub fn with_key(why: String) -> String {
    let keys = [
        (
            " is at off, so its queued issues do not start",
            " is not watched, so nothing starts: s changes that",
        ),
        (
            " is at watch, so its queued issues do not start",
            " is only watched, so nothing starts: s changes that",
        ),
        (
            " waits for you to merge or answer",
            " waits for you: m merges and a answers, on the rows above",
        ),
        (
            " waits for the owner's answer",
            " waits for you: a in the Inbox answers it",
        ),
        (
            " (to try again: queue remove",
            ": x in the Queue takes it out, n sends it again",
        ),
        (
            " (to change it: `chaperone queue level",
            ": m on a ready one in the Inbox makes room",
        ),
        (
            ": `chaperone queue resume --orchestrator",
            ": s in the Queue, then p on the repo, lets it go on",
        ),
        (
            "paused: `chaperone queue",
            "the queue is paused: p on this row resumes it",
        ),
        (
            "no machine limit is set: `chaperone queue",
            "no limit is set, so nothing starts: l sets one",
        ),
    ];
    let mut told = keys.iter().filter_map(|(command, key)| {
        let (before, _) = why.split_once(command)?;
        Some(format!("{before}{key}"))
    });
    told.next().unwrap_or(why)
}

pub fn checks_itself(row: &Value) -> bool {
    row["lane"] == "working" && row["running_check"].is_string()
}

pub fn works(row: &Value) -> bool {
    row["agent"] == "working" || checks_itself(row)
}

pub fn str<'a>(row: &'a Value, field: &str) -> &'a str {
    row[field].as_str().unwrap_or_default()
}

pub fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

pub fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs())
}

pub fn seconds_since(at: &str) -> Option<i64> {
    Some(now() as i64 - epoch(at)?)
}

/// `2h 10m` until `at`, `3d 4h` when it is days away; none when it is past.
pub fn until(at: &str) -> Option<String> {
    let mins = (-seconds_since(at)? + 59) / 60;
    match mins {
        ..=0 => None,
        m if m < 60 => Some(format!("{m}m")),
        m if m < 1440 => Some(format!("{}h {:02}m", m / 60, m % 60)),
        m => Some(format!("{}d {}h", m / 1440, m % 1440 / 60)),
    }
}

pub fn age(at: &str) -> String {
    let Some(since) = seconds_since(at) else {
        return "-".into();
    };
    match since.max(0) {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 2 * 86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

/// How long a lane has run, `8h30`, in at most 5 characters: until `end`, or now.
pub fn lasted(start: &str, end: Option<&str>) -> String {
    let end = end.map_or(Some(now() as i64), epoch);
    let Some(ran) = end.zip(epoch(start)).map(|(end, start)| end - start) else {
        return "-".into();
    };
    match ran.max(0) / 60 {
        m if m < 60 => format!("{m}m"),
        m if m < 48 * 60 => format!("{}h{:02}", m / 60, m % 60),
        m if m < 10 * 1440 => format!("{}d{}h", m / 1440, m % 1440 / 60),
        m => format!("{}d", m / 1440),
    }
}

/// `at` in local time: `09:12`, or `24 Dec 09:12` when that is not today.
pub fn local(at: &str) -> String {
    thread_local!(static CLOCK: Option<Connection> = Connection::open_in_memory().ok());
    let sql = "SELECT iif(date(at) = date('now', 'localtime'), '', strftime('%d ', at)
        || substr('JanFebMarAprMayJunJulAugSepOctNovDec', 3 * strftime('%m', at) - 2, 3) || ' ')
        || strftime('%H:%M', at) FROM (SELECT datetime(?1, 'localtime') AS at)";
    let read = |c: &Connection| {
        let mut read = c.prepare_cached(sql).ok()?;
        read.query_row([at], |r| r.get(0)).ok()
    };
    CLOCK
        .with(|c| c.as_ref().and_then(read))
        .unwrap_or("-".into())
}

/// The seconds since 1970 of `YYYY-MM-DDTHH:MM:SS...`, by Howard Hinnant's
/// days_from_civil (<https://howardhinnant.github.io/date_algorithms.html>).
fn epoch(at: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| at.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

pub fn count(n: i64) -> String {
    match n {
        n if n < 1000 => n.to_string(),
        n if n < 1_000_000 => format!("{}k", n / 1000),
        n => format!("{:.1}M", n as f64 / 1e6),
    }
}
