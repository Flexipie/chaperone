//! `review eval`: the pipeline's lenses and verifier on a checked-in set of
//! past changes, each in a fresh read-only checkout, scored against what
//! the set expects. Writes nothing to the ledger, which it never opens; the
//! sessions' prompts and answers go to the evidence store beside it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

use chaperone_core::checks::NON_BLOCKING_SEVERITIES;
use chaperone_core::git::{self, ChangedFile};
use chaperone_core::ledger::{Evidence, Finding};
use chaperone_core::pipeline::{self, Cli, Pipeline};
use chaperone_core::review::{self, Agents, Facts, Lens};
use chaperone_core::usage::{SPLIT, split};
use chaperone_graph::{code_globs, review_notes};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};

use crate::checks::{
    CHECKOUT_TIMEOUT, Checkout, agents, code, commit_files, diff, refuse, required_lenses, skipped,
};
use crate::output::{CliError, Outcome};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Set {
    entry: Vec<Entry>,
}

/// A past change: `base` its merge base with `head` (else that is used);
/// `goal` what it was for, every lens's, and `body` the issue's text, shown
/// fenced as the owner's words; `bug` what a review must find, one
/// or a list, none when the change was clean; `known` real leftovers a review
/// may find, which neither count against it nor for it; `noise` findings
/// a lane judged wrong or not mattering, counted when a review raises one.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    repo: String,
    base: String,
    head: String,
    goal: String,
    body: Option<String>,
    #[serde(default, deserialize_with = "one_or_many")]
    bug: Vec<Bug>,
    #[serde(default)]
    known: Vec<Bug>,
    #[serde(default)]
    noise: Vec<Bug>,
}

fn one_or_many<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Bug>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Bugs {
        One(Bug),
        Many(Vec<Bug>),
    }
    Ok(match Bugs::deserialize(d)? {
        Bugs::One(b) => vec![b],
        Bugs::Many(bugs) => bugs,
    })
}

/// Found when a standing finding is on one of `paths` and its title or
/// body has one of `words`, in any case; `what` is shown with the outcome.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bug {
    paths: Vec<String>,
    words: Vec<String>,
    what: String,
}

impl Bug {
    fn matches(&self, f: &Finding) -> bool {
        let text = format!("{}\n{}", f.title, f.body).to_lowercase();
        self.paths.iter().any(|p| f.path.as_deref() == Some(p))
            && self.words.iter().any(|w| text.contains(&w.to_lowercase()))
    }
}

/// What an entry scores; the first four are scored. `convention`: a clean
/// entry whose only standing findings are the `design_tests` lens's.
const OUTCOMES: [&str; 7] = [
    "hit",
    "miss",
    "false_alarm",
    "clean",
    "convention",
    "skipped",
    "error",
];

pub fn run(
    db: &Path,
    set: &Path,
    repos: &Path,
    only: Option<String>,
    runs: usize,
    pipeline: Option<String>,
) -> Result<Outcome, CliError> {
    let text = std::fs::read_to_string(set)
        .map_err(|e| refuse(format!("could not read {}: {e}", set.display())))?;
    let mut set: Set = toml::from_str(&text)
        .map_err(|e| refuse(format!("{} is not a review eval set: {e}", set.display())))?;
    // A name is part of a directory the checkout removes first.
    for name in set.entry.iter().map(|e| &e.name) {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(refuse(format!("entry name {name:?} is not a-z0-9-")));
        }
    }
    let mut names = BTreeSet::new();
    for e in &set.entry {
        let mut matchers = e.bug.iter().chain(&e.known).chain(&e.noise);
        if matchers.any(|b| b.paths.is_empty() || b.words.is_empty()) {
            return Err(refuse(format!(
                "entry {:?} has a bug, known or noise with no paths or no words",
                e.name
            )));
        }
        let whats: BTreeSet<_> = e.known.iter().map(|k| &k.what).collect();
        if !names.insert(&e.name) || whats.len() < e.known.len() {
            return Err(refuse(format!(
                "entry {:?} repeats a name or a known's what",
                e.name
            )));
        }
    }
    if let Some(only) = &only {
        set.entry.retain(|e| &e.name == only);
        if set.entry.is_empty() {
            return Err(refuse(format!("the set has no entry {only:?}")));
        }
    }
    let pipeline = match pipeline {
        None => pipeline::current(),
        Some(id) => pipeline::by_id(&id)
            .ok_or_else(|| refuse(format!("this binary has no pipeline {id:?}")))?,
    };
    let plan = review::plan(pipeline).map_err(refuse)?;
    let started = agents(None, plan.sessions(None))?;
    let agents = Agents::of(&started);
    let store = Evidence::beside(db);
    let home = std::path::absolute(db).map_err(|e| CliError::Internal(e.to_string()))?;
    let checkouts = home.parent().unwrap_or(Path::new("/")).join("checkouts");
    // The checkout fetches from inside its own directory.
    let repos = std::path::absolute(repos).map_err(|e| CliError::Internal(e.to_string()))?;
    let mut totals = BTreeMap::from(OUTCOMES.map(|o| (o, 0)));
    for count in ["fallbacks", "bugs", "found", "noise", "standing"] {
        totals.insert(count, 0);
    }
    let (mut entries, mut per_entry, mut reviewed) = (Vec::new(), BTreeMap::new(), 0);
    let (mut unused_known, mut tokens) = (Vec::new(), Map::new());
    for e in &set.entry {
        let clone = repos.join(e.repo.rsplit('/').next().unwrap_or_default());
        let base = base(&clone, e);
        // Its own, so a run beside it never removes it.
        let checkout = match &base {
            Err(_) => None,
            Ok(_) => {
                let dir = checkouts.join(format!("eval-{}-{}", std::process::id(), e.name));
                let deadline = Instant::now() + CHECKOUT_TIMEOUT;
                Some(Checkout::fresh(&clone, dir, &e.head, deadline)?)
            }
        };
        reviewed += i64::from(checkout.is_some());
        let counts: &mut BTreeMap<&str, i64> = per_entry.entry(&e.name).or_default();
        let mut matched = BTreeSet::new();
        for n in 1..=runs {
            let (outcome, mut row) = match (&checkout, &base) {
                (Some(c), Ok((base, moved))) => {
                    let mut out = review_one(pipeline, &agents, (&clone, &c.dir), e, base, &store)?;
                    if *moved {
                        out.1["merge_base"] = json!(base);
                    }
                    out
                }
                (_, why) => ("skipped", json!({"why": why.as_ref().err()})),
            };
            *totals.entry(outcome).or_default() += 1;
            *counts.entry(outcome).or_default() += 1;
            if outcome != "skipped" && outcome != "error" {
                *totals.entry("bugs").or_default() += e.bug.len() as i64;
                for count in ["found", "noise", "standing"] {
                    *totals.entry(count).or_default() += row[count].as_i64().unwrap_or(0);
                }
            }
            let fallbacks = row["fallbacks"].as_i64().unwrap_or(0);
            if fallbacks > 0 {
                *totals.entry("fallbacks").or_default() += fallbacks;
                *counts.entry("fallbacks").or_default() += fallbacks;
            }
            if let Some(spent) = row["tokens"].as_object() {
                add(&mut tokens, spent);
            }
            let known = row["known"].as_array().into_iter().flatten();
            matched.extend(known.filter_map(|f| f["known"].as_str().map(String::from)));
            row["name"] = json!(e.name);
            row["outcome"] = json!(outcome);
            row["run"] = json!(n);
            entries.push(row);
        }
        if OUTCOMES[..5].iter().any(|o| counts.contains_key(o)) {
            let unused = e.known.iter().filter(|k| !matched.contains(&k.what));
            unused_known.extend(unused.map(|k| json!({"name": e.name, "what": k.what})));
        }
    }
    let scored: i64 = OUTCOMES[..4].iter().map(|o| totals[o]).sum();
    let good = totals["hit"] + totals["clean"];
    Ok(Outcome::One(json!({
        "pipeline": {"id": pipeline.id, "hash": pipeline.hash},
        "runs": runs,
        "entries": entries,
        "per_entry": per_entry,
        "totals": totals,
        "tokens": tokens,
        "score": format!("{good}/{scored}"),
        "mean": mean(good, scored, reviewed),
        "unused_known": unused_known,
    })))
}

/// The score of one run over the `entries` reviewed (not skipped): the rate
/// of `good` (hit plus clean) in the `scored` rows of every run, so a row
/// out of the score (convention, error) counts on neither side.
fn mean(good: i64, scored: i64, entries: i64) -> f64 {
    if scored == 0 {
        return 0.0;
    }
    let mean = (good * entries) as f64 / scored as f64;
    (mean * 100.0).round() / 100.0
}

/// Adds each count of `part` to `total`'s, skipping a null: a count no
/// session reported stays unknown, never 0.
fn add(total: &mut Map<String, Value>, part: &Map<String, Value>) {
    for (k, n) in part {
        let sum = total.entry(k.clone()).or_insert(Value::Null);
        if let Some(n) = n.as_i64() {
            *sum = json!(sum.as_i64().unwrap_or(0) + n);
        }
    }
}

/// The [`SPLIT`] the sessions of `lenses` used, and how many there were,
/// a fallback's down first engine included.
pub(crate) fn spent<'a, T: 'a>(
    lenses: impl IntoIterator<Item = &'a Lens<T>>,
) -> Map<String, Value> {
    let mut out: Map<String, Value> = SPLIT.iter().map(|k| (k.to_string(), Value::Null)).collect();
    out.insert("sessions".into(), json!(0));
    for l in lenses {
        let first = l.fallback.as_ref().map(|f| (f.cli, &f.run));
        for (cli, run) in first.into_iter().chain([(l.cli, &l.run)]) {
            let Some(run) = run else { continue };
            let mut one = split(cli == Cli::Codex, &run.model_usage);
            one.insert("sessions".into(), json!(1));
            add(&mut out, &one);
        }
    }
    out
}

/// The merge base of `e`'s base and head in its clone, and whether it is
/// not the base; or why `e` cannot run on this machine: no clone, a commit
/// it lacks, or no merge base.
fn base(clone: &Path, e: &Entry) -> Result<(String, bool), String> {
    if !clone.join(".git").exists() {
        return Err(format!("no clone of {} at {}", e.repo, clone.display()));
    }
    let (bin, deadline) = (Path::new("git"), Instant::now() + CHECKOUT_TIMEOUT);
    let mut shas = [&e.base, &e.head].into_iter().map(|sha| {
        git::commit(bin, clone, sha, deadline)?
            .ok_or_else(|| format!("{} has no commit {sha}", clone.display()))
    });
    let (base, head) = (shas.next().unwrap()?, shas.next().unwrap()?);
    let args = ["merge-base", "--end-of-options", &base, &head];
    let found = match git::git(bin, clone, &args, deadline, 4096) {
        Ok((out, _)) => String::from_utf8_lossy(&out).trim().to_string(),
        Err(git::Failure::TimedOut) => return Err("git merge-base: timed out".into()),
        Err(_) => return Err(format!("{base} and {head} have no merge base")),
    };
    let moved = found != base;
    Ok((found, moved))
}

/// What a review with no lane is shown of commit `head`, checked out in
/// `dir`: its size as a lane measures it (code and test lines, by the
/// `clone`'s base profile; none with a file git counts no lines of), that
/// profile's test bar and the base's `REVIEW.md`, and no plan or smoke.
pub(crate) fn facts(
    (clone, dir): (&Path, &Path),
    base: String,
    head: &str,
    files: Vec<ChangedFile>,
    goal: String,
) -> Result<Facts, CliError> {
    let found = code_globs(Path::new("git"), clone, Instant::now() + CHECKOUT_TIMEOUT)?;
    let globs = found
        .as_ref()
        .map_or((&[][..], &[][..]), |f| (&f.code, &f.not_code));
    let (_, (added, removed), _) = code(&files, globs.0, globs.1, &[]);
    let counted = files.iter().all(|f| f.added.is_some());
    let notes = review_notes(Path::new("git"), clone, Instant::now() + CHECKOUT_TIMEOUT)?;
    Ok(Facts {
        skipped: skipped(&files, notes.as_ref()),
        max_nits: notes.as_ref().and_then(|n| n.max_nits),
        notes: notes.map(|n| n.text),
        diff: diff(dir, &base, head)?,
        base,
        head: head.into(),
        files,
        goal,
        plan_text: None,
        smoke: Value::Null,
        plan: String::new(),
        code_lines: counted.then_some((added + removed) as i64),
        assets: Vec::new(),
        over_cap: None,
        since: None,
        cases: String::new(),
        test_bar: found.and_then(|f| f.test_bar),
        stack: None,
    })
}

/// The lenses on `e` in `dir`, the verifier on what they found, and the
/// score.
fn review_one(
    pipeline: &'static Pipeline,
    agents: &Agents<'_>,
    (clone, dir): (&Path, &Path),
    e: &Entry,
    base: &str,
    store: &Evidence,
) -> Result<(&'static str, Value), CliError> {
    let (base, files) = commit_files(dir, Some(base), &e.head)?;
    let goal = match &e.body {
        Some(body) => e.goal.clone() + "\n" + &review::owner_text("The issue's text", body),
        None => e.goal.clone(),
    };
    let facts = facts((clone, dir), base, &e.head, files, goal)?;
    // The repo's required lenses too, as a lane's review runs them.
    let required = required_lenses(clone, &facts.files)?;
    let required = review::required(pipeline, &required).map_err(refuse)?;
    let mut plan = review::plan(pipeline).map_err(refuse)?;
    let (test_bar, notes) = (facts.test_bar.as_deref(), facts.notes.as_deref());
    plan.require(pipeline, &required, test_bar, notes);
    let io = |e: std::io::Error| CliError::Internal(e.to_string());
    let review = review::run(
        &plan.lenses,
        plan.disputes.is_some(),
        !plan.recheck_findings,
        agents,
        dir,
        &facts,
        store,
    )
    .map_err(io)?;
    let found: Vec<_> = review.found().cloned().collect();
    let verify = |p| review::verify(p, agents, dir, &facts, &found, &[], store);
    let verifier = plan.verifier.as_ref().filter(|_| !found.is_empty());
    let verifier = verifier.map(verify).transpose().map_err(io)?;
    let lenses = review
        .lenses
        .iter()
        .map(|l| (&l.lens, l.outcome.as_ref().err()));
    let mut ran = lenses.chain(verifier.iter().map(|v| (&v.lens, v.outcome.as_ref().err())));
    let fallbacks = review
        .lenses
        .iter()
        .filter(|l| l.fallback.is_some())
        .count()
        + verifier.iter().filter(|v| v.fallback.is_some()).count();
    let mut tokens = spent(&review.lenses);
    add(&mut tokens, &spent(&verifier));
    if let Some((lens, Some(why))) = ran.find(|s| s.1.is_some()) {
        let why = format!("{lens} did not run: {why}");
        return Ok((
            "error",
            json!({ "why": why, "fallbacks": fallbacks, "tokens": tokens }),
        ));
    }
    let rulings = verifier
        .iter()
        .filter_map(|v| v.outcome.as_ref().ok())
        .flatten();
    let out: BTreeSet<_> = rulings
        .filter(|r| r.verdict == "refuted" || r.verdict == "unproven")
        .map(|r| &r.key)
        .collect();
    let standing: Vec<_> = found
        .iter()
        .filter(|f| !NON_BLOCKING_SEVERITIES.contains(&f.severity.as_str()))
        .filter(|f| !out.contains(&f.finding_key))
        .collect();
    let (outcome, mut row) = score(e, &standing);
    row["fallbacks"] = json!(fallbacks);
    row["tokens"] = json!(tokens);
    Ok((outcome, row))
}

/// `e`'s outcome and row from its `standing` findings: a `known` match is
/// listed apart and neither found nor noise.
fn score(e: &Entry, standing: &[&Finding]) -> (&'static str, Value) {
    let shown = |f: &Finding| json!({"lens": f.rest["lens"], "severity": f.severity, "title": f.title, "path": f.path});
    let (mut findings, mut known) = (Vec::new(), Vec::new());
    for f in standing {
        match e.known.iter().find(|k| k.matches(f)) {
            Some(k) => {
                let mut row = shown(f);
                row["known"] = json!(k.what);
                known.push(row);
            }
            None => findings.push(*f),
        }
    }
    let outcome = outcome(&e.bug, &findings);
    let found = e
        .bug
        .iter()
        .filter(|b| findings.iter().any(|f| b.matches(f)));
    let noise = findings
        .iter()
        .filter(|f| e.noise.iter().any(|n| n.matches(f)));
    let (found, noise) = (found.count(), noise.count());
    let findings: Vec<_> = findings.into_iter().map(shown).collect();
    let bug: Vec<_> = e.bug.iter().map(|b| &b.what).collect();
    (
        outcome,
        json!({ "findings": findings, "known": known, "bug": bug, "found": found, "noise": noise,
            "standing": standing.len() }),
    )
}

/// An entry's outcome from the standing findings no `known` of it matches:
/// `hit` when any of its bugs is found.
fn outcome(bugs: &[Bug], left: &[&Finding]) -> &'static str {
    match bugs {
        [_, ..] if bugs.iter().any(|b| left.iter().any(|f| b.matches(f))) => "hit",
        [_, ..] => "miss",
        [] if left.is_empty() => "clean",
        [] if left.iter().all(|f| f.rest["lens"] == "design_tests") => "convention",
        [] => "false_alarm",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn finding(lens: &str, path: &str, title: &str) -> Finding {
        let said = json!({"findings": [{"severity": "risk", "title": title, "body": "b",
            "path": path, "line": null}]});
        review::findings(lens, said).unwrap().remove(0)
    }

    /// A `known` drops what it matches; a clean entry left with only
    /// design_tests findings is `convention`, with any other `false_alarm`.
    #[test]
    fn known_and_convention_findings() {
        let toml = r#"
            name = "e"
            repo = "o/r"
            base = "a"
            head = "b"
            goal = "g"
            known = [{ paths = ["a.rs"], words = ["STALE"], what = "w" }]
        "#;
        let e: Entry = toml::from_str(toml).unwrap();
        let stale = finding("correctness", "a.rs", "a stale todo");
        let (other_path, other_word) = (
            finding("correctness", "b.rs", "stale"),
            finding("correctness", "a.rs", "fresh"),
        );
        let tests = finding("design_tests", "a.rs", "no test");
        assert!(e.known[0].matches(&stale));
        assert!(!e.known[0].matches(&other_path) && !e.known[0].matches(&other_word));
        assert_eq!(outcome(&[], &[]), "clean");
        assert_eq!(outcome(&[], &[&tests]), "convention");
        assert_eq!(outcome(&[], &[&tests, &other_word]), "false_alarm");
        let bug = &e.known[..];
        assert_eq!(outcome(bug, &[&tests, &stale]), "hit");
        assert_eq!(outcome(bug, &[&tests]), "miss");
    }

    fn entry(rest: &str) -> Entry {
        toml::from_str(&format!(
            "name = \"e\"\nrepo = \"o/r\"\nbase = \"a\"\nhead = \"b\"\ngoal = \"g\"\n{rest}"
        ))
        .unwrap()
    }

    /// One bug table still parses; of a list, each bug found counts once,
    /// and any one found is a hit.
    #[test]
    fn bugs_found_of_a_list() {
        let one = entry(r#"bug = { paths = ["a.rs"], words = ["race"], what = "w" }"#);
        let race = finding("lean", "a.rs", "a race");
        assert_eq!(score(&one, &[&race]).1["found"], 1);
        let two = entry(
            r#"bug = [{ paths = ["a.rs"], words = ["race"], what = "r" },
                      { paths = ["b.rs"], words = ["leak"], what = "l" }]"#,
        );
        let leak = finding("lean", "b.rs", "a leak");
        let (outcome, row) = score(&two, &[&leak, &leak]);
        assert_eq!(
            (outcome, &row["found"], &row["bug"]),
            ("hit", &json!(1), &json!(["r", "l"]))
        );
        let (outcome, row) = score(&entry(""), &[&leak]);
        assert_eq!(
            (outcome, &row["found"], &row["bug"]),
            ("false_alarm", &json!(0), &json!([]))
        );
    }

    /// A finding a `noise` matches counts as noise and standing; one a
    /// `known` matches too is only known.
    #[test]
    fn noise_after_known() {
        let e = entry(
            r#"known = [{ paths = ["a.rs"], words = ["todo"], what = "k" }]
               noise = [{ paths = ["a.rs"], words = ["todo", "unused"], what = "n" }]"#,
        );
        let (todo, unused) = (
            finding("lean", "a.rs", "a todo"),
            finding("lean", "a.rs", "unused arg"),
        );
        let row = score(&e, &[&todo, &unused]).1;
        assert_eq!((&row["noise"], &row["standing"]), (&json!(1), &json!(2)));
        assert_eq!(row["known"][0]["known"], "k");
    }

    /// A matcher with no paths or no words never matches, so it is refused
    /// before any session runs.
    #[test]
    fn empty_matchers_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let set = dir.path().join("set.toml");
        let head =
            "[[entry]]\nname = \"e\"\nrepo = \"o/r\"\nbase = \"a\"\nhead = \"b\"\ngoal = \"g\"\n";
        for bad in [
            r#"bug = { paths = ["a.rs"], words = [], what = "w" }"#,
            r#"known = [{ paths = ["a.rs"], words = [], what = "w" }]"#,
            r#"noise = [{ paths = [], words = ["x"], what = "w" }]"#,
        ] {
            std::fs::write(&set, format!("{head}{bad}\n")).unwrap();
            let db = dir.path().join("ledger.db");
            let Err(CliError::Refused(why)) = run(&db, &set, dir.path(), None, 1, None) else {
                panic!("{bad} was not refused");
            };
            assert!(why.to_string().contains("no paths or no words"), "{why}");
        }
    }

    /// Rows out of the score count on neither side of the mean.
    #[test]
    fn mean_leaves_out_unscored_rows() {
        assert_eq!(mean(26, 45, 15), 8.67);
        assert_eq!(mean(26, 43, 15), 9.07);
        assert_eq!(mean(0, 0, 0), 0.0);
    }
}
