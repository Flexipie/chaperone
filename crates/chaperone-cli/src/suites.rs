//! A Mac runs the suites the server's ready lanes still need (#727). The server never connects
//! out (ADR 0492): the Mac's timer offers, the server picks, the Mac runs it and writes it back.
//! The captures of a UI change go the same way (#896), one at a time beside a suite.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chaperone_core::captures::{Ask, Side};
use chaperone_core::checks::RunInput;
use chaperone_core::ledger::{Actor, Evidence, Ledger, LedgerError, replace};
use chaperone_core::merge::short;
use chaperone_core::slot::{Entry as SlotEntry, Rule};
use chaperone_core::suites::{ONLY, Suite};
use chaperone_core::work::{Handoff, LaneRow, WorkItem, may_wait_for_ci};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::captured;
use crate::checks::{
    Checkout, Edited, TESTS_TIMEOUT, edited, harness_git, left_clean, merge_base, real_base,
    refuse, run_commands, run_input, test_slot,
};
use crate::cli::ActorArgs;
use crate::inbox::span;
use crate::machines::{Machines, now, ran_on};
use crate::merge::{from_another, in_agent_session};
use crate::output::{CliError, ErrorBody, Outcome};
use crate::slot;
use crate::work::{observed_head, one};
use crate::worktree::{Needs, commands_in, shoot, system};

pub const WAITS: &str = "waits for a Mac";
pub const FAILED: &str = "failed on a Mac";
/// Three runs of the timer: a machine that said nothing for longer is asleep.
const AWAKE_SECS: u64 = 15 * 60;
/// One run of the timer: by then each machine that is awake has offered.
const ROUND_SECS: u64 = 6 * 60;
const KEPT_SECS: u64 = 24 * 60 * 60;
const FETCH_TIMEOUT: Duration = Duration::from_secs(600);
const SEND_EVERY: Duration = Duration::from_secs(30);
const SENDS: u32 = 20;
/// The `suite` of a job that makes captures.
const CAPTURES: &str = "captures";
/// What a machine's result says of the run; the server adds the rest.
const FIELDS: [&str; 11] = [
    "commands",
    "dirty",
    "elapsed_ms",
    "head_moved",
    "ignored_files",
    "output_truncated",
    "profile_base",
    "slot",
    "status_cut",
    "timed_out",
    "unreliable",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    work_id: i64,
    repo: String,
    head: String,
    suite: String,
    /// The screens to show, where it makes captures and runs no suite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ask: Option<Ask>,
}

/// A suite a ready lane waits for.
#[derive(Serialize, Deserialize)]
struct Waits {
    #[serde(flatten)]
    job: Job,
    needs: Value,
    /// Why the lane's commit could not be read.
    #[serde(skip)]
    unread: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Machine {
    name: String,
    system: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Offer {
    machine: Machine,
    free: bool,
    jobs: Vec<Job>,
    running: Option<Job>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Report {
    job: Job,
    machine: Machine,
    /// Why it could not be run: nothing is recorded then.
    error: Option<String>,
    #[serde(default)]
    result: String,
    #[serde(default)]
    tree: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    bin: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    fields: Map<String, Value>,
}

/// Who offers to run what, in a file beside the ledger: worth nothing a day later.
#[derive(Default, Serialize, Deserialize)]
struct Board(BTreeMap<String, Entry>);

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Entry {
    since: u64,
    offers: BTreeMap<String, Seen>,
    taken: Option<Taken>,
    error: Option<Failed>,
}

#[derive(Serialize, Deserialize)]
struct Failed {
    at: u64,
    why: String,
}

#[derive(Serialize, Deserialize)]
struct Seen {
    at: u64,
    free: bool,
}

#[derive(Serialize, Deserialize)]
struct Taken {
    machine: String,
    at: u64,
    why: String,
}

fn awake(at: u64) -> bool {
    now().saturating_sub(at) < AWAKE_SECS
}

fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn id(work: i64, commit: &str, suite: &str) -> String {
    format!("{work}:{commit}:{suite}")
}

/// Apart from a suite of any name.
fn captures_id(work: i64, commit: &str) -> String {
    format!("{CAPTURES}:{}", id(work, commit, ""))
}

fn is_captures(id: &str) -> bool {
    id.starts_with(CAPTURES)
}

impl Job {
    fn id(&self) -> String {
        match self.ask {
            Some(_) => captures_id(self.work_id, &self.head),
            None => id(self.work_id, &self.head, &self.suite),
        }
    }
}

impl Board {
    fn read(db: &Path) -> Board {
        let text = std::fs::read(beside(db, ".suites")).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    fn change<T>(db: &Path, change: impl FnOnce(&mut Board) -> T) -> Result<T, CliError> {
        let lock = File::create(beside(db, ".suites.lock")).map_err(LedgerError::from)?;
        lock.lock().map_err(LedgerError::from)?;
        let mut board = Board::read(db);
        let done = change(&mut board);
        // The last machine that asked stays named, however long it sleeps.
        let offers = board.0.values().flat_map(|e| e.offers.values());
        let last = offers.map(|o| o.at).max().unwrap_or_default();
        let recent = |at: u64| now().saturating_sub(at) < KEPT_SECS;
        (board.0).retain(|_, e| {
            e.offers.values().any(|o| recent(o.at) || o.at == last)
                || e.taken.as_ref().is_some_and(|t| recent(t.at))
                || e.error.as_ref().is_some_and(|f| recent(f.at))
        });
        replace(&beside(db, ".suites"), &json!(board)).map_err(LedgerError::from)?;
        Ok(done)
    }

    fn entry(&mut self, id: String) -> &mut Entry {
        self.0.entry(id).or_insert_with(|| Entry {
            since: now(),
            ..Entry::default()
        })
    }

    /// The machine to run `id` and why: the owner's, else of those awake one that runs no other
    /// suite, with a free slot, then the quickest so far. One never timed goes first, so that it is.
    fn pick(
        &self,
        id: &str,
        fixed: Option<&str>,
        times: &[(String, i64)],
    ) -> Option<(String, String)> {
        let busy = |name: &str| {
            let same = |other: &str| other != id && is_captures(other) == is_captures(id);
            let mut others = self.0.iter().filter(|(other, _)| same(other));
            others.any(|(_, e)| e.runs_on().is_some_and(|t| t.machine == name))
        };
        let on = self.0.get(id)?.offers.iter().filter(|(_, o)| awake(o.at));
        let on = on.filter(|(name, _)| fixed.is_none_or(|fixed| fixed == *name));
        let key =
            |(name, o): &(&String, &Seen)| (busy(name), !o.free, took(times, name).unwrap_or(0));
        let (name, seen) = on.min_by_key(key)?;
        let why = match (fixed, took(times, name)) {
            (Some(_), _) => "machines.toml names it".into(),
            (None, took) => {
                let slot = if seen.free {
                    "a free slot"
                } else {
                    "no free slot"
                };
                let took = took.map(|ms| span(ms.unsigned_abs() / 1000));
                let took = took.map_or("never timed".into(), |t| format!("took {t} before"));
                format!("awake, {slot}, {took}")
            }
        };
        Some((name.clone(), why))
    }
}

fn took(times: &[(String, i64)], name: &str) -> Option<i64> {
    times.iter().find(|(m, _)| m == name).map(|(_, ms)| *ms)
}

impl Entry {
    fn runs_on(&self) -> Option<&Taken> {
        self.taken.as_ref().filter(|t| awake(t.at))
    }
}

/// The commit a lane handed off ready. A suite that failed takes `ready` back, not the lane's word.
pub fn handed<'a>(item: &WorkItem, ready: bool, handoff: Option<&'a Handoff>) -> Option<&'a str> {
    let handoff = &handoff?.handoff;
    let said = item.status == "review" && handoff.ready == Some(true);
    handoff.commit.as_deref().filter(|_| ready || said)
}

/// The suites that need a Mac of a lane that handed off ready.
pub fn on_mac(
    ledger: &Ledger,
    item: &WorkItem,
    ready: bool,
    handoff: Option<&Handoff>,
) -> Result<Vec<Suite>, CliError> {
    let Some(head) = handed(item, ready, handoff) else {
        return Ok(Vec::new());
    };
    let mut suites = ledger.suites(item.id, head)?;
    // Without a failed one something else took `ready` back, and that says why.
    let failed = |s: &Suite| s.ran.as_ref().is_some_and(|r| !r.passed);
    if !ready && !suites.iter().any(failed) {
        suites.clear();
    }
    Ok(suites)
}

pub fn of_ready(ledger: &Ledger, lane: &LaneRow) -> Result<Vec<Suite>, CliError> {
    match lane.board.as_ref().filter(|_| lane.merged_at.is_none()) {
        Some(b) => on_mac(ledger, &lane.item, b.ready, b.handoff.as_ref()),
        None => Ok(Vec::new()),
    }
}

pub fn of_lane(
    ledger: &Ledger,
    lane: &LaneRow,
) -> Result<Option<(&'static str, String)>, CliError> {
    let repo = lane.item.repo_slug.as_deref();
    said(ledger, lane.item.id, repo, &of_ready(ledger, lane)?)
}

/// What keeps a lane with `suites` from its merge: [`WAITS`] or [`FAILED`], and where each is.
pub fn said(
    ledger: &Ledger,
    work: i64,
    repo: Option<&str>,
    suites: &[Suite],
) -> Result<Option<(&'static str, String)>, CliError> {
    let failed = suites.iter().find_map(|s| {
        let run = s.ran.as_ref().filter(|r| !r.passed)?;
        let log = run.evidence.as_deref().unwrap_or("none");
        let (name, at) = (&s.name, short(&s.commit));
        let text = format!(
            "{name} on {} at {at}: `chaperone evidence show {log}`",
            run.machine
        );
        Some((FAILED, text))
    });
    let waits: Vec<_> = suites.iter().filter(|s| s.ran.is_none()).collect();
    let (None, false, Some(db)) = (&failed, waits.is_empty(), ledger.file()) else {
        return Ok(failed);
    };
    let mut said = Vec::new();
    for s in waits {
        let id = id(work, &s.commit, &s.name);
        let at = at(ledger, &db, &id, repo.unwrap_or_default(), &s.name)?;
        said.push(format!("{} {at}", s.name));
    }
    Ok(Some((WAITS, said.join("; "))))
}

/// Where the captures of `ask` are, when lane `work` waits for them.
pub fn captures_at(ledger: &Ledger, item: &WorkItem, ask: &Ask) -> Result<String, CliError> {
    let Some(db) = ledger.file() else {
        return Ok(String::new());
    };
    let id = captures_id(item.id, &ask.at);
    let repo = item.repo_slug.as_deref().unwrap_or_default();
    let at = at(ledger, &db, &id, repo, CAPTURES)?;
    Ok(format!("its captures of {}: {at}", short(&ask.at)))
}

/// What the pages say of the captures a lane that is not ready waits for, and whether they failed.
pub fn captures_said(ledger: &Ledger, item: &WorkItem) -> Result<Option<(String, bool)>, CliError> {
    let ask = ledger.lane_capture_ask(item.id)?;
    let Some(ask) = ask.filter(|_| may_wait_for_ci(&item.status)) else {
        return Ok(None);
    };
    // One that cannot be read is still shown: it may hold.
    let now = commit_now(ledger, item).and_then(|now| captured::open(ledger, item, &now));
    if matches!(now, Ok(None)) {
        return Ok(None);
    }
    let said = match &ask.failed {
        Some(why) => format!("no machine made its captures: {why}"),
        None => captures_at(ledger, item, &ask)?,
    };
    Ok(Some((said, ask.failed.is_some())))
}

fn at(ledger: &Ledger, db: &Path, id: &str, repo: &str, name: &str) -> Result<String, CliError> {
    let (board, machines) = (Board::read(db), Machines::load(db)?);
    let none = Entry::default();
    let entry = board.0.get(id).unwrap_or(&none);
    let fixed = machines.fixed(repo, name);
    let next = board.pick(id, fixed, &ledger.suite_times(repo, name)?);
    Ok(match (entry.runs_on(), &entry.error, next) {
        (Some(t), ..) => format!("runs on {} ({})", t.machine, t.why),
        (_, Some(f), _) => format!("could not be run: {}", f.why),
        (_, _, Some((name, _))) => format!("is next on {name}"),
        _ => {
            let all = board.0.values().flat_map(|e| &e.offers);
            let last = all.max_by_key(|(_, o)| o.at);
            let last = last.map(|(m, o)| {
                let ago = span(now().saturating_sub(o.at));
                format!(" ({m} last asked {ago} ago)")
            });
            let last = last.unwrap_or(" (none has asked yet)".into());
            match fixed {
                Some(m) => {
                    format!("needs {m}, as machines.toml says, which is not awake{last}")
                }
                None => format!("needs a Mac, and none is awake{last}"),
            }
        }
    })
}

/// Only another machine's own chaperone, as its owner: a lane would else pass its own tests.
fn asked_by_a_machine(ledger: &Ledger, works: &[i64]) -> Result<(), CliError> {
    let actor = ActorArgs::default().or_owner()?;
    let mut ok = from_another() && !in_agent_session();
    for work in works {
        ok = ok && ledger.is_owner(&actor, *work)?;
    }
    match ok {
        true => Ok(()),
        false => Err(refuse(
            "only another machine's timer offers to run suites and records them, never a session"
                .into(),
        )),
    }
}

fn input<T: serde::de::DeserializeOwned>() -> Result<T, CliError> {
    serde_json::from_reader(std::io::stdin().lock()).map_err(|e| refuse(format!("stdin: {e}")))
}

/// Lane `item`'s commit now: its branch's, or the one it handed off when its worktree is gone.
fn commit_now(ledger: &Ledger, item: &WorkItem) -> Result<String, CliError> {
    let now = observed_head(item.worktree_path.as_deref(), item.branch.as_deref())?;
    let handed = || -> Result<Option<String>, CliError> {
        let last = ledger.work_handoffs(item.id)?.pop();
        Ok(last.and_then(|h| h.handoff.commit))
    };
    Ok(now
        .map_or_else(handed, |now| Ok(Some(now)))?
        .unwrap_or_default())
}

/// The suites that ready lanes need a machine that runs `system` for.
fn waiting(ledger: &Ledger, system: &str) -> Result<Vec<Waits>, CliError> {
    let mut waiting = Vec::new();
    for lane in ledger.lanes(&ledger.now()?, false, None)? {
        let mut suites = of_ready(ledger, &lane)?;
        suites.retain(|s| s.ran.is_none() && s.needs["system"] == *system);
        if suites.is_empty() {
            continue;
        }
        // Its result would be refused once the lane has a newer commit.
        let unread = match commit_now(ledger, &lane.item) {
            Ok(head) => {
                let still = ledger.suites(lane.item.id, &head)?;
                suites.retain(|s| still.contains(s));
                None
            }
            Err(e) => Some(ErrorBody::from_cli(&e).message),
        };
        waiting.extend(suites.into_iter().map(|s| Waits {
            job: Job {
                work_id: lane.item.id,
                repo: lane.item.repo_slug.clone().unwrap_or_default(),
                head: s.commit,
                suite: s.name,
                ask: None,
            },
            needs: s.needs,
            unread: unread.clone(),
        }));
    }
    Ok(waiting)
}

/// The captures that lanes need a machine that runs `system` for, as soon as they ask.
fn to_show(ledger: &Ledger, system: &str) -> Result<Vec<Waits>, CliError> {
    let mut waiting = Vec::new();
    for lane in ledger.lanes(&ledger.now()?, false, None)? {
        let item = &lane.item;
        if lane.merged_at.is_some() || !may_wait_for_ci(&item.status) {
            continue;
        }
        let ask = ledger.lane_capture_ask(item.id)?;
        let on = |ask: &Ask| ask.needs["system"] == *system || ask.needs["system"] == "any";
        let Some(ask) = ask.filter(|a| a.failed.is_none() && on(a)) else {
            continue;
        };
        let now = commit_now(ledger, item).and_then(|now| captured::open(ledger, item, &now));
        let unread = match now {
            Ok(Some(_)) => None,
            Ok(None) => continue,
            Err(e) => Some(ErrorBody::from_cli(&e).message),
        };
        waiting.push(Waits {
            job: Job {
                work_id: item.id,
                repo: item.repo_slug.clone().unwrap_or_default(),
                head: ask.at.clone(),
                suite: CAPTURES.into(),
                ask: Some(ask.clone()),
            },
            needs: ask.needs,
            unread,
        });
    }
    Ok(waiting)
}

/// `suite wanted`: what another machine's timer reads before it offers, small enough for a slow
/// link. A lane that could not be read is in it, as only the offer writes down why.
pub fn wanted(ledger: &Ledger, system: &str, captures: bool) -> Result<Outcome, CliError> {
    let items = match captures {
        true => to_show(ledger, system)?,
        false => waiting(ledger, system)?,
    };
    one(json!({ "items": items }))
}

/// `suite offer`: what the machine that asks runs now, if anything.
pub fn offer(ledger: &Ledger, db: &Path) -> Result<Outcome, CliError> {
    let offer: Offer = input()?;
    let me = &offer.machine.name;
    let works: Vec<i64> = offer
        .jobs
        .iter()
        .chain(&offer.running)
        .map(|j| j.work_id)
        .collect();
    asked_by_a_machine(ledger, &works)?;
    let machines = Machines::load(db)?;
    let (mut waits, mut unread) = (Vec::new(), Vec::new());
    let captures = offer.jobs.first().is_some_and(|j| j.ask.is_some());
    let wanted = match captures {
        true => to_show(ledger, &offer.machine.system)?,
        false => waiting(ledger, &offer.machine.system)?,
    };
    for w in wanted {
        match w.unread {
            Some(why) => unread.push((w.job.id(), why)),
            None => waits.push(w.job),
        }
    }
    let jobs: Vec<_> = offer.jobs.iter().filter(|j| waits.contains(j)).collect();
    let mut times = Vec::new();
    for job in &jobs {
        times.push(ledger.suite_times(&job.repo, &job.suite)?);
    }
    let take = Board::change(db, |board| {
        for (id, why) in unread {
            board.entry(id).error = Some(Failed { at: now(), why });
        }
        if let Some(job) = &offer.running {
            let taken = board.0.get_mut(&job.id()).and_then(|e| e.taken.as_mut());
            if let Some(taken) = taken.filter(|t| t.machine == *me) {
                taken.at = now();
            }
            for seen in board.0.values_mut().filter_map(|e| e.offers.get_mut(me)) {
                (seen.at, seen.free) = (now(), offer.free);
            }
            return None;
        }
        for job in &jobs {
            let seen = Seen {
                at: now(),
                free: offer.free,
            };
            board.entry(job.id()).offers.insert(me.clone(), seen);
        }
        // It runs none now: what it took before ended unsaid, and goes first.
        let mut mine = BTreeSet::new();
        for (id, entry) in &mut board.0 {
            if is_captures(id) == captures && entry.taken.take_if(|t| t.machine == *me).is_some() {
                mine.insert(id.clone());
            }
        }
        let mut order: Vec<_> = jobs.iter().zip(&times).collect();
        let failed = |job: &Job| board.0[&job.id()].error.as_ref().map_or(0, |f| f.at);
        order.sort_by_key(|(job, _)| (!mine.contains(&job.id()), failed(job)));
        let found = order.into_iter().find_map(|(job, times)| {
            let entry = &board.0[&job.id()];
            let fixed = machines.fixed(&job.repo, &job.suite);
            let (name, why) = board.pick(&job.id(), fixed, times)?;
            // A better machine may be awake and not have asked since the suite waits.
            let mine = took(times, me).unwrap_or(0);
            let settled = fixed.is_some()
                || now().saturating_sub(entry.since) >= ROUND_SECS
                || offer.free && times.iter().all(|(_, ms)| mine <= *ms);
            (settled && entry.runs_on().is_none() && name == *me).then(|| ((*job).clone(), why))
        });
        let (job, why) = found?;
        let entry = board.entry(job.id());
        let (machine, at) = (me.clone(), now());
        entry.taken = Some(Taken { machine, at, why });
        Some(job)
    })?;
    one(json!({ "take": take }))
}

/// `suite record`: the result of a suite this ledger waits for, as a harness's `tests`.
pub fn record(ledger: &Ledger, db: &Path) -> Result<Outcome, CliError> {
    let r: Report = input()?;
    let (job, work) = (&r.job, r.job.work_id);
    asked_by_a_machine(ledger, &[work])?;
    if let Some(why) = r.error {
        Board::change(db, |board| {
            if let Some(entry) = board.0.get_mut(&job.id()) {
                entry.taken = None;
                entry.offers.remove(&r.machine.name);
                let why = format!("{}: {why}", r.machine.name);
                entry.error = Some(Failed { at: now(), why });
            }
        })?;
        return one(json!({ "work_id": work, "recorded": false }));
    }
    let item = ledger.work_get(work, &ledger.now()?)??;
    if let Some(ask) = &job.ask {
        let now = ledger.lane_capture_ask(work)?;
        if now.as_ref() != Some(ask) {
            return Err(refuse(format!(
                "lane {work} no longer waits for these captures"
            )));
        }
        let made = match &*r.result {
            "pass" => Ok((sha_of(&r.fields)?, exts_of(&r.fields)?)),
            _ => {
                let log = Evidence::beside(db)
                    .put(&r.text)
                    .map_err(LedgerError::from)?;
                let (machine, log) = (&r.machine.name, log.hash);
                let why = r
                    .fields
                    .get("why")
                    .and_then(Value::as_str)
                    .unwrap_or("it failed");
                Err(format!("{machine}: {why}: `chaperone evidence show {log}`"))
            }
        };
        captured::arrived(ledger, &item, ask, made)?;
        Board::change(db, |board| board.0.remove(&job.id()))?;
        return one(json!({ "work_id": work, "recorded": true }));
    }
    let key = format!("suite:{}", job.id());
    if let Some(stored) = ledger.run_replay(&key)? {
        return one(stored);
    }
    let suites = ledger.suites(work, &commit_now(ledger, &item)?)?;
    let is = |s: &&Suite| s.name == job.suite && s.commit == job.head && s.ran.is_none();
    let waited = suites.iter().find(is);
    if waited.is_none_or(|s| s.needs["system"] != *r.machine.system) {
        return Err(refuse(format!(
            "lane {work} does not wait for {} on {} from a machine that runs {}: its commit may \
             have moved",
            job.suite,
            short(&job.head),
            r.machine.system
        )));
    }
    if !matches!(&*r.result, "pass" | "fail") {
        return Err(refuse(format!("{:?} is no result", r.result)));
    }
    let stored = Evidence::beside(db)
        .put(&r.text)
        .map_err(LedgerError::from)?;
    let mut fields = r.fields;
    fields.retain(|k, _| FIELDS.contains(&&**k));
    if stored.truncated {
        fields.insert("output_truncated".into(), json!(true));
    }
    fields.extend([
        ("result".into(), json!(r.result)),
        ("suites".into(), json!([job.suite])),
        (ONLY.into(), json!(true)),
    ]);
    let input = RunInput {
        work,
        check: "tests".into(),
        head: job.head.clone(),
        tree: r.tree,
        profile: Some(r.profile),
        bin: r.bin,
        version: r.version,
        machine: Some(json!(r.machine)),
        evidence_ref: Some(stored.hash),
        fields,
        ..RunInput::default()
    };
    let recorded = ledger.finish_run(&timer(), &input, true, &key)??;
    Board::change(db, |board| board.0.remove(&job.id()))?;
    one(recorded)
}

fn sha_of(fields: &Map<String, Value>) -> Result<String, CliError> {
    let commit = fields.get("commit").and_then(Value::as_str);
    let commit = commit.filter(|c| is_sha(c)).map(String::from);
    commit.ok_or_else(|| refuse("the captures name no commit".into()))
}

fn exts_of(fields: &Map<String, Value>) -> Result<Vec<String>, CliError> {
    let exts = fields.get("exts").cloned().unwrap_or_default();
    serde_json::from_value(exts).map_err(|e| refuse(format!("the captures' types: {e}")))
}

fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn timer() -> Actor {
    Actor {
        agent: Some("queue".into()),
        session: Some("run".into()),
    }
}

/// The file that names what this machine runs, beside its lock: captures have their own, so that
/// neither they nor a suite wait for the other.
fn running_file(captures: bool) -> &'static str {
    match captures {
        true => ".captures-run",
        false => ".suite-run",
    }
}

/// Held while this machine runs a suite, or makes captures, which it names.
fn lock(db: &Path, captures: bool) -> Result<Option<File>, CliError> {
    let name = format!("{}.lock", running_file(captures));
    let file = File::create(beside(db, &name)).map_err(LedgerError::from)?;
    Ok(file.try_lock().is_ok().then_some(file))
}

/// `queue run`'s part here: offers what this machine can run of what the others' lanes wait for,
/// and leaves a process behind that runs the one it is given. The same for captures, at once: a
/// slow link is waited for once.
pub fn serve(db: &Path, machines: &Machines) -> [Value; 2] {
    // Read once: two reads at once take each other's probe of a slot for a holder.
    let free = match slot::free() {
        Ok(free) => free,
        Err(e) => {
            let error = json!({ "error": ErrorBody::from_cli(&e).message });
            return [error.clone(), error];
        }
    };
    let offer = |captures| match offer_all(db, machines, free, captures) {
        Ok(did) => did,
        Err(e) => json!({ "error": ErrorBody::from_cli(&e).message }),
    };
    std::thread::scope(|s| {
        let captures = s.spawn(|| offer(true));
        let suites = offer(false);
        let stopped = |_| json!({ "error": "the offer stopped" });
        [suites, captures.join().unwrap_or_else(stopped)]
    })
}

fn offer_all(
    db: &Path,
    machines: &Machines,
    free: bool,
    captures: bool,
) -> Result<Value, CliError> {
    let running = match lock(db, captures)? {
        Some(_) => Value::Null,
        None => {
            let text = std::fs::read(beside(db, running_file(captures))).unwrap_or_default();
            serde_json::from_slice(&text).unwrap_or_default()
        }
    };
    let mut offer = Offer {
        machine: here(db)?,
        free,
        jobs: Vec::new(),
        running: None,
    };
    if let Some(there) = running["machine"].as_str() {
        offer.running = serde_json::from_value(running["job"].clone()).ok();
        if let Some(remote) = machines.remote(Some(there))? {
            remote.suite("offer", &json!(offer))?;
        }
        return Ok(json!({ "running": running }));
    }
    let (mut wanted, mut errors) = (Vec::new(), Vec::new());
    let mut ask = vec!["suite", "wanted", "--system", &offer.machine.system];
    ask.extend(captures.then_some("--captures"));
    let ask: Vec<_> = ask.into_iter().map(String::from).collect();
    for (there, read) in machines.ask_unkept(&ask) {
        let stopped = |_| Err(CliError::Internal(format!("{there}: the read stopped")));
        let items = read.join().unwrap_or_else(stopped).and_then(|mut answer| {
            let items = serde_json::from_value(answer["items"].take());
            items.map_err(|e| refuse(format!("{there}: its suites that wait: {e}")))
        });
        match items {
            Ok(items) => wanted.push((there, jobs(machines, items))),
            Err(e) => errors.push(match ErrorBody::from_cli(&e) {
                e if e.code == "usage" => format!(
                    "{there}: its chaperone is too old to say which suites wait: update chaperone \
                     on {there}"
                ),
                e => e.message,
            }),
        }
    }
    for (there, jobs) in wanted {
        offer.jobs = jobs;
        let Some(remote) = machines
            .remote(Some(&there))?
            .filter(|_| !offer.jobs.is_empty())
        else {
            continue;
        };
        let took = match remote.suite("offer", &json!(offer)) {
            Ok(took) => took,
            Err(e) => {
                errors.push(ErrorBody::from_cli(&e).message);
                continue;
            }
        };
        let Some(job) = offer.jobs.iter().find(|j| took["take"] == json!(j)) else {
            continue;
        };
        Command::new(std::env::current_exe().map_err(LedgerError::from)?)
            .arg("--db")
            .arg(db)
            .args([
                "suite",
                "run",
                "--machine",
                &there,
                "--",
                &json!(job).to_string(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(LedgerError::from)?;
        return Ok(json!({ "started": job, "for": there, "errors": errors }));
    }
    Ok(json!({ "started": null, "errors": errors }))
}

fn here(db: &Path) -> Result<Machine, CliError> {
    let name = ran_on(db)?["name"].as_str().unwrap_or_default().into();
    Ok(Machine {
        name,
        system: system(),
    })
}

/// What this machine may and can run of another's `suite wanted`. The answer is data: a repo has to
/// be one the owner lets run here by name, and a commit a whole sha.
fn jobs(machines: &Machines, items: Vec<Waits>) -> Vec<Job> {
    let can = |w: &Waits| {
        let needs = serde_json::from_value::<Needs>(w.needs.clone());
        needs.is_ok_and(|n| n.lacks().is_none())
    };
    let fetched = |job: &Job| is_sha(&job.head) && job.ask.as_ref().is_none_or(askable);
    let mine = items.into_iter();
    let mine = mine.filter(|w| machines.names_here(&w.job.repo) && fetched(&w.job) && can(w));
    mine.map(|w| w.job).collect()
}

/// Whether an ask, which is another machine's word, names only commits, lines and a capture branch.
fn askable(ask: &Ask) -> bool {
    let branch = |c: char| c.is_ascii_graphic() && !":*?[\\^~".contains(c);
    is_sha(&ask.at)
        && is_sha(&ask.before)
        && ask.branch.starts_with("captures/")
        && ask.branch.chars().all(branch)
        && captured::check(ask).is_ok()
}

/// `suite run`, in a process of its own: the job, then the answer to the machine that gave it.
pub fn run(db: &Path, there: &str, job: &str) -> Result<Outcome, CliError> {
    let job: Job = serde_json::from_str(job).map_err(|e| refuse(e.to_string()))?;
    let captures = job.ask.is_some();
    let Some(_lock) = lock(db, captures)? else {
        return Ok(Outcome::Written);
    };
    let running = json!({ "machine": there, "job": job });
    replace(&beside(db, running_file(captures)), &running).map_err(LedgerError::from)?;
    let machines = Machines::load(db)?;
    let remote = machines.remote(Some(there))?;
    let remote = remote.ok_or_else(|| refuse(format!("{there} is this machine")))?;
    let report = match &job.ask {
        Some(ask) => show_here(db, &job, ask),
        None => run_here(db, &job),
    };
    let report = report.unwrap_or_else(|e| {
        let error = ErrorBody::from_cli(&e).message;
        json!({ "job": job, "machine": here(db).ok(), "error": error })
    });
    let mut sends = 0;
    loop {
        sends += 1;
        match remote.suite("record", &report) {
            Err(CliError::Passed(e)) if e.retryable && sends < SENDS => {
                std::thread::sleep(SEND_EVERY);
            }
            sent => return sent.map(Outcome::One),
        }
    }
}

/// The clone kept for the job's repo, with its commits and the base branch as GitHub has them.
fn fetched(clone: PathBuf, job: &Job, until: Instant) -> Result<PathBuf, CliError> {
    std::fs::create_dir_all(&clone).map_err(LedgerError::from)?;
    let url = format!("https://github.com/{}.git", job.repo);
    let login = "credential.https://github.com.helper";
    let mut fetch = vec![
        "fetch",
        "-q",
        "--no-tags",
        "origin",
        "+HEAD:refs/remotes/origin/HEAD",
        &job.head,
    ];
    fetch.extend(job.ask.as_ref().map(|ask| &*ask.before));
    for args in [
        &["init", "-q"][..],
        &["config", "core.hooksPath", "/dev/null"],
        &["config", login, "!gh auth git-credential"],
        &["config", "remote.origin.url", &url],
        &fetch,
    ] {
        harness_git(&clone, args, until)?;
    }
    real_base(Some(&job.repo), &clone, None)?;
    Ok(clone)
}

fn show_here(db: &Path, job: &Job, ask: &Ask) -> Result<Value, CliError> {
    let db = std::path::absolute(db).map_err(LedgerError::from)?;
    let (result, text, fields) = match show(&db, job, ask)? {
        Ok(made) => ("pass", String::new(), made),
        Err((why, text)) => ("fail", text, json!({ "why": why })),
    };
    let by = run_input(job.work_id, CAPTURES, job.head.clone(), String::new())?;
    Ok(
        json!({"job": job, "machine": here(&db)?, "result": result, "text": text, "fields": fields,
        "bin": by.bin, "version": by.version}),
    )
}

/// The commit and the types of the files that the base profile's `[captures]` command made in a
/// checkout of each commit `ask` shows, or why the lane has to change its ask, with the output.
/// The screens reach the command in a file, as data.
fn show(db: &Path, job: &Job, ask: &Ask) -> Result<Result<Value, (String, String)>, CliError> {
    let home = db.parent().unwrap_or(Path::new("/"));
    let until = Instant::now() + FETCH_TIMEOUT;
    let name = job.repo.to_lowercase().replace('/', "-");
    let clone = fetched(home.join("clones/captures").join(name), job, until)?;
    let shoot = shoot(Path::new("git"), &clone, until)?;
    let shoot = shoot.ok_or_else(|| refuse("the base branch has no [captures]".into()))?;
    if let Some(why) = shoot.needs.lacks() {
        return Err(refuse(why));
    }
    let held = slot::take(&slot_entry(job))?;
    let timeout = shoot.timeout_secs.map(Duration::from_secs);
    let deadline = Instant::now() + timeout.unwrap_or(TESTS_TIMEOUT);
    let out = home.join("checkouts/captures-out");
    let _ = std::fs::remove_dir_all(&out);
    for (side, commit) in [(Side::Before, &ask.before), (Side::After, &ask.at)] {
        let of_side = captured::sides(ask).filter(|(_, of, _)| *of == side);
        let screens: Vec<_> = of_side
            .map(|(n, _, s)| json!({"n": n, "label": s.label, "open": s.open, "moves": s.moves}))
            .collect();
        if screens.is_empty() {
            continue;
        }
        let (dir, list) = (out.join(side.name()), out.join("screens.json"));
        std::fs::create_dir_all(&dir).map_err(LedgerError::from)?;
        std::fs::write(&list, json!(screens).to_string()).map_err(LedgerError::from)?;
        let checkout = Checkout::fresh(&clone, home.join("checkouts/captures"), commit, deadline)?;
        let env = vec![
            ("CHAPERONE_SLOT".into(), held.n.to_string().into()),
            ("CHAPERONE_SCREENS".into(), list.into_os_string()),
            ("CHAPERONE_OUT".into(), dir.into_os_string()),
        ];
        let command = std::slice::from_ref(&shoot.command);
        let ran = match run_commands(command, &checkout.dir, env, deadline, None) {
            Ok(ran) => ran,
            // Such as a script this commit does not have: only the lane can change that.
            Err(e) => {
                let why = ErrorBody::from_cli(&e).message;
                let why = format!("on {} ({}): {why}", short(commit), side.name());
                return Ok(Err((why.clone(), why)));
            }
        };
        if !ran.passed {
            let how = if ran.timed_out {
                "ran out of time"
            } else {
                "failed"
            };
            let why = format!(
                "the captures command {how} on {} ({})",
                short(commit),
                side.name()
            );
            return Ok(Err((why, ran.text)));
        }
    }
    let (mut made, mut exts) = (Vec::new(), Vec::new());
    for (n, side, screen) in captured::sides(ask) {
        let files = std::fs::read_dir(out.join(side.name())).map_err(LedgerError::from)?;
        let n = n.to_string();
        let mut files = files.flatten().map(|f| f.path());
        let file = files.find(|f| f.file_stem().is_some_and(|stem| stem == &*n));
        let file = file
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        match captured::kind(&file) {
            Ok((_, ext)) => exts.push(ext.to_string()),
            Err(e) => {
                let why = ErrorBody::from_cli(&e).message;
                let why = format!("no {} of {}: {why}", side.name(), screen.label);
                return Ok(Err((why.clone(), why)));
            }
        }
        made.push(file);
    }
    let files = match captured::files_of(ask, &exts) {
        Ok(files) => files,
        Err(e) => {
            let why = ErrorBody::from_cli(&e).message;
            return Ok(Err((why.clone(), why)));
        }
    };
    let files: Vec<_> = files.iter().map(|f| &*f.path).zip(&made).collect();
    let commit = captured::push(db, &clone, &ask.branch, &files, &ask.at, None)?;
    let _ = std::fs::remove_dir_all(&out);
    Ok(Ok(json!({"commit": commit, "exts": exts})))
}

/// Shares the machine's slots with the suite that may run beside it.
fn slot_entry(job: &Job) -> SlotEntry {
    SlotEntry {
        repo: Some(job.repo.clone()),
        rule: Some(Rule::Shares),
        ..SlotEntry::new("queue".into(), format!("captures --work {}", job.work_id))
    }
}

/// The suite as the base branch's profile on GitHub has it, on the commit fetched from there: the
/// other machine names both, and nothing it sends is run.
fn run_here(db: &Path, job: &Job) -> Result<Value, CliError> {
    let db = std::path::absolute(db).map_err(LedgerError::from)?;
    let home = db.parent().unwrap_or(Path::new("/"));
    let name = job.repo.to_lowercase().replace('/', "-");
    let until = Instant::now() + FETCH_TIMEOUT;
    let clone = fetched(home.join("clones").join(&name), job, until)?;
    let base = commands_in(Path::new("git"), &clone, "tests", until)?;
    let suite = base.tests.suites.iter().find(|s| s.name == job.suite);
    let suite =
        suite.ok_or_else(|| refuse(format!("the base branch has no suite {}", job.suite)))?;
    if let Some(why) = suite.needs.lacks() {
        return Err(refuse(why));
    }
    let (n, _held, slot) = test_slot(&timer(), job.work_id, Some(job.repo.clone()), "tests")?;
    let started = Instant::now();
    let timeout = base.tests.timeout_secs.map(Duration::from_secs);
    let deadline = started + timeout.unwrap_or(TESTS_TIMEOUT);
    let checkout = Checkout::fresh(&clone, home.join("checkouts/suite"), &job.head, deadline)?;
    let tree = ["rev-parse", "--verify", &format!("{}^{{tree}}", job.head)];
    let tree = harness_git(&clone, &tree, deadline)?.0;
    let mut env = vec![("CHAPERONE_SLOT".into(), n.into())];
    if let Some(var) = &base.tests.target_dir {
        let target = home.join("targets").join(format!("suite-{name}"));
        env.push((var.into(), target.into_os_string()));
    }
    let edited = |names: &BTreeSet<String>| {
        let from = merge_base(&clone, &base.commit, &job.head)?;
        edited(&clone, &from, &job.head, names)
    };
    let rerun = base.rerun.as_ref().map(|r| (r, &edited as &Edited));
    let ran = run_commands(&suite.commands, &checkout.dir, env, deadline, rerun)?;
    let (passed, mut fields, text) = left_clean(&ran, &checkout.dir, &job.head, deadline)?;
    fields.extend([
        ("commands".into(), json!(ran.commands)),
        ("timed_out".into(), json!(ran.timed_out)),
        ("output_truncated".into(), json!(ran.cut)),
        ("unreliable".into(), json!(ran.unreliable)),
        (
            "profile_base".into(),
            json!({"ref": base.base, "commit": base.commit}),
        ),
        ("slot".into(), slot),
        (
            "elapsed_ms".into(),
            json!(started.elapsed().as_millis() as u64),
        ),
    ]);
    let by = run_input(job.work_id, "tests", job.head.clone(), String::new())?;
    Ok(json!(Report {
        job: job.clone(),
        machine: here(&db)?,
        error: None,
        result: if passed { "pass" } else { "fail" }.into(),
        tree: tree.trim().into(),
        profile: base.hash,
        bin: by.bin,
        version: by.version,
        text,
        fields,
    }))
}
