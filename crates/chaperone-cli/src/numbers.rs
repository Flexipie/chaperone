//! `bots numbers`: what a bot compares, of every machine (#895). A bot runs on the machine that is
//! connected to, which reads no other (ADR 0492), so the one that connects out sends its own there.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chaperone_core::bots::{self, BOTS};
use chaperone_core::ledger::{Ledger, LedgerError};
use chaperone_core::stats::Merge;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::checks::{harness_git, refuse, scan_reverts};
use crate::cli::ActorArgs;
use crate::machines::{Machines, READ_TIMEOUT, keep, make_dir, now};
use crate::merge::{from_another, in_agent_session};
use crate::output::{CliError, ErrorBody, Outcome};
use crate::private;

const SEND_EVERY_SECS: u64 = 6 * 60 * 60;
const SENT_DAYS: u16 = 30;
const MAX_RUNS: usize = 10;
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
/// The other machine reads the commits of each of its repos on GitHub.
const SCAN_TIMEOUT: Duration = Duration::from_secs(600);
const SUFFIX: &str = "-numbers.json";
/// The texts a machine is sent of a repo that may not run there, beside its numbers and times.
const PLAIN: [&str; 4] = ["pipeline_id", "profile", "status", "version"];

/// What of a repo may not be posted elsewhere (#901).
#[derive(Default, Serialize, Deserialize)]
pub struct Names {
    /// What its issue keys start with, `ABC` of `ABC-12`.
    pub keys: BTreeSet<String>,
    /// Of its issues.
    pub authors: BTreeSet<String>,
    /// The names, emails and logins of who committed in the last year. None: they could not be read, or no checkout of it is known.
    pub people: Option<BTreeSet<String>>,
}

/// By repo, in lower case.
pub fn names(ledger: &Ledger) -> Result<BTreeMap<String, Names>, CliError> {
    let paths = ledger.bot_repos()?.into_iter();
    let paths: BTreeMap<String, String> = paths.map(|(r, p)| (r.to_lowercase(), p)).collect();
    let start = |key: &String| {
        let (start, n) = key.rsplit_once('-')?;
        let is_key = n.parse::<u64>().is_ok() && start.chars().all(char::is_alphanumeric);
        is_key.then(|| start.to_string())
    };
    let of = |(repo, [keys, authors]): (String, [BTreeSet<String>; 2])| {
        let people = paths.get(&repo);
        let people = match repo.is_empty() {
            true => Some(BTreeSet::new()),
            false => people.and_then(|path| committers(Path::new(path))),
        };
        let keys = keys.iter().filter_map(start).collect();
        let names = Names {
            keys,
            authors,
            people,
        };
        (repo, names)
    };
    Ok(ledger.repo_names()?.into_iter().map(of).collect())
}

fn committers(checkout: &Path) -> Option<BTreeSet<String>> {
    let args = ["shortlog", "-sne", "--all", "--since=1 year ago"];
    let (log, cut) = harness_git(checkout, &args, Instant::now() + GIT_TIMEOUT).ok()?;
    let mut people = BTreeSet::new();
    for line in log.lines() {
        let (name, email) = line.split_once('\t')?.1.rsplit_once(" <")?;
        let email = email.trim_end_matches('>');
        let login = email.strip_suffix("@users.noreply.github.com");
        let login = login.map(|l| l.rsplit_once('+').map_or(l, |(_, login)| login));
        let all = [Some(name), Some(email), login].into_iter().flatten();
        let all = all.filter(|w| !w.is_empty() && !w.ends_with("[bot]"));
        people.extend(all.map(String::from));
    }
    (!cut).then_some(people)
}

fn file(machines: &Machines, name: &str) -> PathBuf {
    machines.beside("machines-last").join(name)
}

/// Each other machine's last numbers and when they came, null where its file cannot be read.
pub fn kept(machines: &Machines) -> Result<Vec<(String, Value)>, CliError> {
    let dir = match std::fs::read_dir(machines.beside("machines-last")) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        dir => dir.map_err(LedgerError::from)?,
    };
    let mut kept = Vec::new();
    for entry in dir {
        let entry = entry.map_err(LedgerError::from)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(machine) = name.strip_suffix(SUFFIX) {
            kept.push((machine.into(), stored(&entry.path())));
        }
    }
    Ok(kept)
}

fn stored(path: &Path) -> Value {
    let text = std::fs::read(path).unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

fn store(machines: &Machines, machine: &str, numbers: &Value) -> Result<(), CliError> {
    let kept = json!({ "at": now(), "numbers": numbers });
    let path = file(machines, &format!("{machine}{SUFFIX}"));
    Ok(keep(&path, &kept).map_err(LedgerError::from)?)
}

/// With `scan`, first records the reverts of the lanes, as `stats --scan-reverts` does; `reverts_unknown`
/// says why a lane with none may have one.
fn own(ledger: &Ledger, machines: &Machines, days: u16, scan: bool) -> Result<Value, CliError> {
    let mut own = ledger.numbers(days)??;
    let mut unknown = Some("not scanned for: --scan-reverts".to_string());
    if scan {
        let lanes = own["lanes"].as_array().into_iter().flatten();
        let lanes: Vec<i64> = lanes.filter_map(|l| l["work_id"].as_i64()).collect();
        let actor = ActorArgs::default().or_owner()?;
        let mut by_repo: BTreeMap<String, Vec<Merge>> = BTreeMap::new();
        for merge in ledger.merges(&lanes)? {
            let repo = merge.pr.rsplit_once('#').map_or("", |(repo, _)| repo);
            by_repo.entry(repo.to_lowercase()).or_default().push(merge);
        }
        // One repo that cannot be read keeps no other from its scan.
        let failed = by_repo.into_iter().filter_map(|(repo, merges)| {
            let why = scan_reverts(ledger, &actor, merges).err()?;
            Some(format!("{repo}: {}", ErrorBody::from_cli(&why).message))
        });
        let failed: Vec<String> = failed.collect();
        unknown = (!failed.is_empty()).then(|| failed.join("; "));
        own = ledger.numbers(days)??;
    }
    own["reverts_unknown"] = json!(unknown);
    let every = |key: &str| {
        let id = bots::of_key(key);
        BOTS.iter().any(|b| b.reads_every_repo && id == Some(b.id))
    };
    let runs = ledger.bot_runs()?.into_iter().filter(|r| every(&r.key));
    let runs = runs.take(MAX_RUNS).map(|r| {
        json!({ "key": r.key, "repo": r.repo, "queued_at": r.at, "status": r.status, "said": r.said,
            "pr": r.pr, "merged": r.merged, "tokens": r.tokens })
    });
    own["runs"] = runs.collect();
    own["machine"] = json!(machines.machine);
    Ok(own)
}

/// Every machine's; to another machine only this one's, with the names of its repos.
pub fn run(
    ledger: &Ledger,
    machines: &Machines,
    days: u16,
    scan: bool,
) -> Result<Outcome, CliError> {
    let mut here = own(ledger, machines, days, scan)?;
    if from_another() {
        here["names"] = json!(names(ledger)?);
        return Ok(Outcome::One(here));
    }
    let (mut all, mut not_read) = (vec![here], Vec::new());
    let mut missed = |machine: &str, why: String| {
        not_read.push(json!({ "machine": machine, "why": why }));
    };
    let mut ask = vec!["bots".into(), "numbers".into(), format!("--days={days}")];
    ask.extend(scan.then(|| "--scan-reverts".into()));
    for (name, read) in machines.ask_unkept(&ask, if scan { SCAN_TIMEOUT } else { READ_TIMEOUT }) {
        let stopped = |_| Err(CliError::Internal(format!("{name}: the read stopped")));
        match read.join().unwrap_or_else(stopped) {
            Ok(numbers) => store(machines, &name, &numbers)?,
            Err(e) => missed(
                &name,
                match ErrorBody::from_cli(&e) {
                    e if e.code == "usage" => {
                        format!("{name}: its chaperone has no such numbers: update chaperone there")
                    }
                    e => e.message,
                },
            ),
        }
    }
    for (machine, mut last) in kept(machines)? {
        let (at, mut numbers) = (last["at"].as_u64(), last["numbers"].take());
        let (Some(at), Some(of)) = (at, numbers.as_object_mut()) else {
            missed(&machine, format!("{machine}{SUFFIX} cannot be read"));
            continue;
        };
        of.remove("names");
        of.insert("machine".into(), json!(machine));
        of.insert("age_secs".into(), json!(now().saturating_sub(at)));
        all.push(numbers);
    }
    let note = "no other machine is named here and none ever sent its numbers: if there is one, it is \
                missing in these";
    let alone = all.len() == 1 && not_read.is_empty();
    let cannot_post = private::names(ledger, machines).err();
    let cannot_post = cannot_post.map(|e| ErrorBody::from_cli(&e).message);
    Ok(Outcome::One(json!({ "machines": all, "not_read": not_read,
        "note": alone.then_some(note), "cannot_post": cannot_post })))
}

/// `queue run`'s part: leaves [`send`] behind when a machine was sent none for hours.
pub fn start(machines: &Machines) -> std::io::Result<()> {
    match machines.others().any(|name| due(machines, name)) {
        true => machines.leave(&["bots", "send"]),
        false => Ok(()),
    }
}

fn sent(machines: &Machines, name: &str) -> PathBuf {
    file(machines, &format!("{name}-sent.json"))
}

fn due(machines: &Machines, name: &str) -> bool {
    let at = stored(&sent(machines, name))["at"].as_u64().unwrap_or(0);
    now().saturating_sub(at) >= SEND_EVERY_SECS
}

/// `bots send`: this machine's numbers to each other one that has a bot on that reads every repo.
pub fn send(ledger: &Ledger, machines: &Machines) -> Result<Outcome, CliError> {
    let lock = file(machines, "sent.lock");
    make_dir(&lock).map_err(LedgerError::from)?;
    let lock = File::create(lock).map_err(LedgerError::from)?;
    let mut done = BTreeMap::new();
    if lock.try_lock().is_ok() {
        for name in machines.others().filter(|name| due(machines, name)) {
            done.insert(
                name,
                match send_to(ledger, machines, name) {
                    Ok(true) => "sent".into(),
                    Ok(false) => "no bot that reads every repo is on there".into(),
                    Err(e) => ErrorBody::from_cli(&e).message,
                },
            );
        }
    }
    Ok(Outcome::One(json!(done)))
}

fn send_to(ledger: &Ledger, machines: &Machines, name: &str) -> Result<bool, CliError> {
    let Some(remote) = machines.remote(Some(name))? else {
        return Ok(false);
    };
    if !remote.reads_every_repo()? {
        return Ok(false);
    }
    let mut numbers = own(ledger, machines, SENT_DAYS, true)?;
    numbers["names"] = json!(names(ledger)?);
    // An error of gh names the repo.
    if !numbers["reverts_unknown"].is_null() {
        numbers["reverts_unknown"] = json!("the scan of a repo failed there");
    }
    without_text(&mut numbers, |repo| {
        machines.may_run(repo, Some(name)).is_ok()
    });
    remote.take_numbers(&numbers)?;
    keep(&sent(machines, name), &json!({ "at": now() })).map_err(LedgerError::from)?;
    Ok(true)
}

/// Leaves of a repo `may` refuses only numbers, times and [`PLAIN`].
fn without_text(numbers: &mut Value, may: impl Fn(&str) -> bool) {
    if let Some(names) = numbers["names"].as_object_mut() {
        names.retain(|repo, _| may(repo));
    }
    for list in ["lanes", "not_merged", "silent_lanes", "questions", "runs"] {
        let rows = numbers[list].as_array_mut().into_iter().flatten();
        rows.filter(|r| !r["repo"].as_str().is_some_and(&may))
            .for_each(strip);
    }
}

fn strip(value: &mut Value) {
    match value {
        Value::Array(all) => {
            all.retain(|v| !v.is_string());
            all.iter_mut().for_each(strip);
        }
        Value::Object(all) => {
            let time = |name: &str| name.ends_with("_at") || ["since", "from"].contains(&name);
            all.retain(|name, v| !v.is_string() || time(name) || PLAIN.contains(&&**name));
            all.values_mut().for_each(strip);
        }
        _ => {}
    }
}

/// `bots take`: from another machine's timer, never a session.
pub fn take(machines: &Machines) -> Result<Outcome, CliError> {
    if !from_another() || in_agent_session() {
        let why = "only another machine's timer sends its numbers";
        return Err(refuse(why.into()));
    }
    let numbers: Value = serde_json::from_reader(std::io::stdin().lock())
        .map_err(|e| refuse(format!("stdin: {e}")))?;
    let name = numbers["machine"].as_str().unwrap_or_default();
    let ok = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    if name.is_empty() || !name.chars().all(ok) {
        return Err(refuse("stdin: not the numbers of a named machine".into()));
    }
    store(machines, name, &numbers)?;
    Ok(Outcome::One(json!({ "machine": name })))
}
