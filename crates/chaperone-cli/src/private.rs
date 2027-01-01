//! What a run of a bot that reads every repo may not post (#901): the name of another repo, one of
//! its issue keys or its people. What cannot be read refuses.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};

use chaperone_core::bots;
use chaperone_core::child;
use chaperone_core::ledger::Ledger;
use chaperone_core::work::{WorkItem, is_terminal};
use serde_json::{Value, json};

use crate::checks::{harness_git, refuse};
use crate::cli::ActorArgs;
use crate::hook::{lane_now, spawned};
use crate::machines::Machines;
use crate::numbers::{self, Names};
use crate::output::{CliError, Outcome};

const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const GH_TIMEOUT: Duration = Duration::from_secs(60);
/// A shorter name of a repo is a plain word too often: only `owner/name` is looked for.
const SHORT: usize = 4;

/// By repo, in lower case.
type Repos = BTreeMap<String, Names>;

/// Of every repo in this ledger and in each other machine's last numbers. What was not read refuses.
pub fn names(ledger: &Ledger, machines: &Machines) -> Result<Repos, CliError> {
    let unread = |why: String| {
        refuse(format!(
            "nothing can be posted, as the text cannot be checked for private names: {why}"
        ))
    };
    let mut repos = numbers::names(ledger)?;
    let kept = numbers::kept(machines)?;
    if let Some(name) = machines.others().find(|n| kept.iter().all(|(k, _)| k != n)) {
        return Err(unread(format!(
            "those of {name} were never read: run `chaperone bots numbers`"
        )));
    }
    for (machine, mut last) in kept {
        let theirs: Repos = serde_json::from_value(last["numbers"]["names"].take())
            .map_err(|e| unread(format!("those of {machine}: {e}")))?;
        for (repo, names) in theirs {
            let of = repos.entry(repo).or_default();
            of.keys.extend(names.keys);
            of.authors.extend(names.authors);
            // The same people commit to it, whichever machine could read them.
            if let Some(people) = names.people {
                of.people.get_or_insert_default().extend(people);
            }
        }
    }
    match repos.iter().find(|(_, of)| of.people.is_none()) {
        None => Ok(repos),
        Some((repo, _)) => Err(unread(format!(
            "no machine could read who commits to {repo}: it has to be at `auto` on one, with its checkout \
             there"
        ))),
    }
}

/// In lower case, each word less the marks around it: a name can be wrapped, in a comment too.
fn plain(text: &str) -> String {
    let words = text.split_whitespace();
    let words = words.map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()));
    let words: Vec<&str> = words.filter(|w| !w.is_empty()).collect();
    words.join(" ").to_lowercase()
}

/// The first word of `text` that names a repo but `here`, a key or a person of one.
fn named(text: &str, here: &str, repos: &Repos) -> Option<String> {
    let (text, words) = (text.to_lowercase(), plain(text));
    let here = here.to_lowercase();
    let none = Names::default();
    let ours = repos.get(&here).unwrap_or(&none);
    let lower = |of: &Names| -> BTreeSet<String> {
        let people = of.people.iter().flatten().chain(&of.authors);
        people.map(|p| plain(p)).filter(|p| !p.is_empty()).collect()
    };
    let known = lower(ours);
    let (owner, name) = here.split_once('/').unwrap_or_default();
    let has = |text: &str, word: &str| {
        let mut after = ends(text, word);
        after.any(|rest| !rest.starts_with(char::is_alphanumeric))
    };
    for (repo, of) in repos.iter().filter(|(repo, _)| **repo != here) {
        let (their, repo_name) = repo.split_once('/').unwrap_or_default();
        let theirs = (their != owner).then_some(their);
        let short = repo_name == name || repo_name.len() < SHORT;
        let names = [Some(&**repo), theirs, Some(repo_name).filter(|_| !short)];
        // The lanes with no repo have no name.
        let mut names = names.into_iter().flatten().filter(|w| !w.is_empty());
        if let Some(word) = names.find(|w| has(&text, w)) {
            return Some(word.into());
        }
        for start in of.keys.difference(&ours.keys) {
            let start = format!("{}-", start.to_lowercase());
            if let Some(rest) =
                ends(&text, &start).find(|r| r.starts_with(|c: char| c.is_ascii_digit()))
            {
                let n: String = rest.chars().take_while(char::is_ascii_digit).collect();
                return Some(format!("{start}{n}"));
            }
        }
        if let Some(who) = lower(of).difference(&known).find(|p| has(&words, p)) {
            return Some(who.clone());
        }
    }
    None
}

/// What follows each `word` in `text` that starts there.
fn ends<'a>(text: &'a str, word: &'a str) -> impl Iterator<Item = &'a str> {
    let starts = |at: usize| !text[..at].ends_with(char::is_alphanumeric);
    let found = text.match_indices(word).filter(move |(at, _)| starts(*at));
    found.map(move |(at, _)| &text[at + word.len()..])
}

/// Refuses `texts` of a run of a bot that reads every repo when one names what is private.
pub fn checked(
    ledger: &Ledger,
    db: &Path,
    item: &WorkItem,
    texts: &[&str],
) -> Result<(), CliError> {
    if !bots::reads_every_repo(item) {
        return Ok(());
    }
    let here = item.repo_slug.as_deref().unwrap_or_default();
    let repos = names(ledger, &Machines::load(db)?)?;
    match texts.iter().find_map(|text| named(text, here, &repos)) {
        None => Ok(()),
        Some(word) => Err(refuse(format!(
            "nothing was posted: the text names {word:?}, of another repo, and {here} may be public. Say \
             it in your own words without it: in the branch, the commits (their messages too), \
             `work words`, the title or the text"
        ))),
    }
}

/// [`checked`] with what the commits `range` add and say.
pub fn checked_commits(
    ledger: &Ledger,
    db: &Path,
    item: &WorkItem,
    wt: &Path,
    range: &str,
    texts: &[&str],
) -> Result<(), CliError> {
    if !bots::reads_every_repo(item) {
        return Ok(());
    }
    let mut said = String::new();
    // Each commit is pushed, so also what a later one took out again.
    let diff = "--unified=0 --text --no-color --no-ext-diff --no-textconv";
    // `--remerge-diff`: what a merge has beside its parents.
    for (args, only_added) in [
        (format!("log --no-color --format=%B {range}"), false),
        (
            format!("log -p --remerge-diff --format= {diff} {range}"),
            true,
        ),
        (format!("diff {diff} {range}"), true),
    ] {
        let args: Vec<&str> = args.split(' ').collect();
        let (out, cut) = harness_git(wt, &args, Instant::now() + GIT_TIMEOUT)?;
        if cut {
            let why = "nothing was posted: the commits are too long to check for names";
            return Err(refuse(why.into()));
        }
        let kept = out
            .lines()
            .filter(|l| !only_added || !l.starts_with(['-', '@']));
        let kept = kept.map(|l| l.strip_prefix('+').filter(|_| only_added).unwrap_or(l));
        kept.for_each(|line| said.extend([line, "\n"]));
    }
    checked(ledger, db, item, &[texts, &[&said]].concat())
}

/// `bots propose`: the one issue of the run this session is.
pub fn propose(
    ledger: &Ledger,
    machines: &Machines,
    title: &str,
    file: &Path,
) -> Result<Outcome, CliError> {
    let run = spawned().and_then(|work| lane_now(ledger, &ActorArgs::default().resolve(), work));
    let run = run.filter(|i| bots::reads_every_repo(i) && !is_terminal(&i.status));
    let run = run.ok_or_else(|| {
        refuse("only the session of a run of a bot that reads every repo proposes an issue".into())
    })?;
    if let Some(pr) = &run.pr_ref {
        return Err(refuse(format!(
            "this run has its PR, {pr}: it is one PR or one issue"
        )));
    }
    let body = std::fs::read_to_string(file);
    let body = body.map_err(|e| refuse(format!("{}: {e}", file.display())))?;
    let (repo, key) = (run.repo_slug.as_deref(), run.source_id.as_deref());
    let (repo, key) = (repo.unwrap_or_default(), key.unwrap_or_default());
    let mark = format!("Proposed by a bot of Chaperone's, run `{key}`.");
    let body = format!("{}\n\n{mark}\n", body.trim_end());
    checked(ledger, &machines.beside("ledger.db"), &run, &[title, &body])?;
    let late = "; run the same again: it opens no second one";
    let gh = |args: &[&str]| {
        child::cli("gh", OsStr::new("gh"), args, GH_TIMEOUT, late).map_err(CliError::Internal)
    };
    let list = [
        "issue", "list", "-R", repo, "--state", "all", "--limit", "100", "--json", "url,body",
    ];
    let listed: Vec<Value> = serde_json::from_str(&gh(&list)?)
        .map_err(|e| CliError::Internal(format!("gh issue list: {e}")))?;
    let mut opened = listed
        .iter()
        .filter(|i| i["body"].as_str().is_some_and(|b| b.contains(&mark)));
    if let Some(issue) = opened.next() {
        return Ok(Outcome::One(
            json!({ "issue": issue["url"], "created": false }),
        ));
    }
    let create = [
        "issue", "create", "-R", repo, "--title", title, "--body", &body,
    ];
    let url = gh(&create)?;
    Ok(Outcome::One(
        json!({ "issue": url.trim(), "created": true }),
    ))
}
