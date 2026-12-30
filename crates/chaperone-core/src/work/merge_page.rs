//! From the ledger alone (#519): what nothing checked has a row that says so.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Handoff, Plan, WorkItem};
use crate::card::Card;
use crate::checks::{HIGH_RISK, LaneFinding};
use crate::ledger::{Evidence, Ledger, LedgerError};
use crate::merge::short;
use crate::pipeline::{Fact, FactBundle, by_id};
use crate::risk::{Merges, Tier};
use crate::why::{self, Why};
use crate::{backend, cases, explain, extra, overlap, plan, review as reviews, suites, tidy};

pub const CARD: &str = "In short";
pub const ORDER: &str = "Merge order";
pub const WHY: &str = "Why this exists";
pub const WHAT: &str = "What changes";
pub const CI: &str = "CI";
pub const WORDING: &str = "Comments and docs";
pub const PEOPLE: &str = "Comments from people";
pub const OVERLAP: &str = "Other open PRs";
pub const DEPLOY: &str = "Deploy order";
const SMOKE: &str = "smoke";
pub const GITHUB: [&str; 3] = [CI, PEOPLE, OVERLAP];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MergePage {
    pub pr: Option<String>,
    pub head: Option<String>,
    pub merges: Merges,
    /// None in the page of an older chaperone.
    #[serde(default)]
    pub card: Option<Card>,
    pub sections: Vec<Section>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub name: String,
    pub rows: Vec<Point>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub mark: Mark,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    Ok,
    Bad,
    Unchecked,
    Note,
}

impl Point {
    pub fn new(mark: Mark, text: impl Into<String>) -> Point {
        let text = text.into();
        Point { mark, text }
    }
}

use Mark::{Bad, Note, Ok as Good, Unchecked};

struct Checks(Vec<(i64, Value)>);

impl Checks {
    fn read(ledger: &Ledger, work: i64) -> Result<Checks, LedgerError> {
        let mut stmt = ledger.conn().prepare(
            "SELECT id, payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
              ORDER BY id DESC",
        )?;
        let rows = stmt.query_map([work], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
        let mut checks = Checks(Vec::new());
        for row in rows {
            let (id, p) = row?;
            let p = serde_json::from_str(&p).map_err(std::io::Error::other)?;
            checks.0.push((id, p));
        }
        Ok(checks)
    }

    fn whole(&self, handed: &str) -> Option<String> {
        let shas = self.0.iter().map(|(_, p)| str(p, "head_sha"));
        let shas = shas.filter(|sha| sha.starts_with(handed));
        shas.max_by_key(|sha| sha.len()).map(String::from)
    }

    fn of<'a>(&'a self, check: &'a str) -> impl Iterator<Item = &'a (i64, Value)> {
        self.0.iter().filter(move |(_, p)| p["check"] == check)
    }

    fn on<'a>(&'a self, check: &'a str, head: &str) -> Option<&'a Value> {
        let mut found = self.of(check).map(|(_, p)| p);
        found.find(|p| p["outcome"] == "ran" && p["head_sha"] == head)
    }

    /// The suites the machine could not run in the harness's newest `check` on `head`, or on
    /// `from`, whose pass stands for it.
    fn not_run<'a>(&'a self, check: &'a str, head: &str, from: Option<&str>) -> Vec<&'a Value> {
        let on = |sha: &str| {
            let mut ran = self.of(check).map(|(_, p)| p);
            ran.find(|p| {
                let whole = p["ci"].is_null() && p[suites::ONLY].is_null();
                p["head_sha"] == sha && p["producer"]["kind"] == "harness" && whole
            })
        };
        let ran = on(head).or_else(|| on(from?));
        ran.into_iter().flat_map(|p| list(p, "not_run")).collect()
    }

    /// Never an `after_review` carry: nobody reviewed the commits it was carried to.
    fn reviews(&self) -> impl Iterator<Item = &Value> {
        let harness = |p: &Value| p["producer"]["kind"] == "harness" && p["complete"] == true;
        let read = move |p: &&Value| harness(p) && p["carried_by"] != "after_review";
        self.of("review").map(|(_, p)| p).filter(read)
    }

    fn whole_reviews(&self) -> impl Iterator<Item = &Value> {
        self.reviews()
            .filter(|p| p[reviews::VERDICT_FROM].is_null())
    }
}

fn str<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

pub(super) fn merge_page(
    ledger: &Ledger,
    store: &Evidence,
    item: &WorkItem,
    handoff: Option<&Handoff>,
    plan: Option<&Plan>,
    findings: &[LaneFinding],
) -> Result<MergePage, LedgerError> {
    let checks = Checks::read(ledger, item.id)?;
    let handoff = handoff.map(|h| &h.handoff);
    let handed = handoff.and_then(|h| h.commit.clone());
    let whole = handed.as_deref().and_then(|handed| checks.whole(handed));
    let head = whole.or(handed);
    let at = head.as_deref().unwrap_or_default();
    let brief = handoff.and_then(|h| h.brief.clone()).unwrap_or_default();

    let mut what = explained(&checks, item.id, at);
    let summary = handoff.map_or("", |h| &h.summary);
    let said = [
        ("goal", &*brief.goal),
        ("the lane says", summary),
        ("why it is safe, the lane says", &brief.merge_case),
    ];
    let said = said.into_iter().filter(|(_, text)| !text.is_empty());
    what.extend(said.map(|(who, text)| Point::new(Note, format!("{who}: {text}"))));
    what.extend(over_cap(&checks, item, at));

    let card = Card::of(ledger, item.id, head.as_deref())?;
    let by_hand = card.by_hand().into_iter();
    let mut by_hand: Vec<Point> = by_hand.map(|c| Point::new(Unchecked, c)).collect();
    if by_hand.is_empty() {
        by_hand.push(Point::new(Note, "the lane lists nothing"));
    }
    let tidied = tidy::page(ledger, item.id, at)?.into_iter();
    let tidied = tidied.map(|(mark, text)| Point::new(mark, text)).collect();
    let unread = || vec![Point::new(Unchecked, "not read from GitHub")];
    let mut required = required(&checks, at);
    required.extend(backend::points(ledger, item.id, head.as_deref())?);
    let done = done_when(ledger, store, item.id, plan, at)?;
    let from = ledger.project(item.id, Some(at))?;
    let from = match from.get("smoke.from") {
        Fact::Str(from) => from.clone(),
        _ => at.to_string(),
    };
    let passed = Some(&*from).filter(|_| done.first().is_some_and(|smoke| smoke.mark == Good));
    let mut reviewed = review(&checks, at);
    let second = extra::second(ledger, item.id)?;
    let mark = if second.answered { Good } else { Unchecked };
    reviewed.push(Point::new(mark, format!("second review: {}", second.said)));
    reviewed.extend(high_risk(ledger, item, at)?);
    let sections = [
        (CARD, card.rows().map(|text| Point::new(Note, text)).into()),
        (WHY, exists(ledger, &checks, item, at, passed)?),
        (WHAT, what),
        ("Done when", done),
        ("Review", reviewed),
        ("Findings", found(&checks, findings)),
        (WORDING, tidied),
        ("Tests", tests(ledger, &checks, item.id, at)?),
        ("Required reviews", required),
        (CI, unread()),
        (PEOPLE, unread()),
        (OVERLAP, unread()),
        (DEPLOY, deploy(&checks, at)),
        ("Check by hand", by_hand),
    ];
    let sections = sections.map(|(name, rows)| {
        let name = name.into();
        Section { name, rows }
    });
    let mut sections = Vec::from(sections);
    sections.retain(|s| s.name != WORDING || !s.rows.is_empty());
    if let Some((first, text)) = overlap::said(&ledger.merge_orders()?, item.id) {
        let mark = if first { Note } else { Unchecked };
        let (name, rows) = (ORDER.into(), vec![Point::new(mark, text)]);
        sections.insert(1, Section { name, rows });
    }
    Ok(MergePage {
        pr: item.pr_ref.clone(),
        merges: ledger.who_merges(item.id, item.pr_ref.as_deref(), at)?,
        head,
        card: Some(card),
        sections,
    })
}

/// Only on a high-risk commit of a pipeline that has the check.
fn high_risk(ledger: &Ledger, item: &WorkItem, head: &str) -> Result<Option<Point>, LedgerError> {
    let pipeline = item.pipeline_id.as_deref().and_then(by_id);
    let has = pipeline.is_some_and(|p| p.checks.contains_key(HIGH_RISK));
    if !has || head.is_empty() || ledger.risk(item.id, head)?.tier != Tier::High {
        return Ok(None);
    }
    let state = reviews::HighRisk::on(ledger, item.id, head)?;
    let last = state.last.as_ref().map(|(_, sha)| short(sha));
    Ok(Some(match last {
        _ if state.read => Point::new(Good, "the high-risk review read this commit"),
        Some(last) => Point::new(
            Unchecked,
            format!("the high-risk review read {last}, not the commits after it"),
        ),
        None => Point::new(Unchecked, "the high-risk review has not read this change"),
    }))
}

fn exists(
    ledger: &Ledger,
    checks: &Checks,
    item: &WorkItem,
    head: &str,
    passed: Option<&str>,
) -> Result<Vec<Point>, LedgerError> {
    let (text, from) = match why::of(ledger, item)? {
        Why::Known { text, from, .. } => (text, from),
        Why::Unknown(why) => {
            return Ok(vec![Point::new(Unchecked, format!("not known: {why}"))]);
        }
    };
    let mut out = vec![Point::new(Note, text)];
    out.extend(from.into_iter().map(|line| Point::new(Note, line)));
    let before = checks
        .on("diff", head)
        .and_then(|d| d["smoke_failed_before"].as_str());
    let newest = |sha: &str| {
        let mut on = checks.of(SMOKE).map(|(_, p)| p);
        on.find(|p| p["outcome"] == "ran" && sha.starts_with(str(p, "head_sha")))
    };
    let same = |before: &&str| {
        let failed = newest(before).and_then(|p| smoke_run(p, false));
        let passes = passed.and_then(newest).and_then(|p| smoke_run(p, true));
        failed.is_some() && failed == passes
    };
    out.push(match before.filter(same) {
        Some(sha) => Point::new(
            Good,
            format!(
                "checked: the same smoke failed on {}, before the change, and passes after it",
                short(sha)
            ),
        ),
        None => Point::new(
            Unchecked,
            "only assumed: no one smoke is recorded that failed before the change and passes after it",
        ),
    });
    Ok(out)
}

fn smoke_run(p: &Value, passed: bool) -> Option<Vec<&Value>> {
    let ended = match (p["run"]["exit"].as_i64(), str(p, "result")) {
        (Some(exit), _) => exit == 0,
        (None, "pass") => true,
        (None, "fail") if p["timed_out"] != true => false,
        _ => return None,
    };
    if ended != passed {
        return None;
    }
    match &p["run"]["script"] {
        Value::Null => {
            let commands = list(p, "commands").map(|c| &c["argv"]);
            Some(commands.collect()).filter(|c: &Vec<_>| !c.is_empty())
        }
        script => Some(vec![script]),
    }
}

fn explained(checks: &Checks, work: i64, head: &str) -> Vec<Point> {
    let again = format!("`chaperone explain {work}`");
    let ran = checks.of(explain::CHECK).map(|(_, p)| p);
    let mut ran = ran.filter(|p| p["outcome"] == "ran");
    let text = checks.on(explain::CHECK, head).or_else(|| ran.next());
    let newest = checks.of(explain::CHECK).next().map(|(_, p)| p);
    let mut out = Vec::new();
    if let Some(p) = newest.filter(|p| p["outcome"] != "ran") {
        let what = match text {
            Some(_) => "writing the plain-words text again failed",
            None => "the plain-words text is not there",
        };
        let failed = format!("{what}: {}; {again} tries again", str(p, "error"));
        out.push(Point::new(Unchecked, failed));
    }
    let Some(p) = text else {
        if out.is_empty() {
            let none = format!("no plain-words text yet: a ready handoff or {again} writes it");
            out.push(Point::new(Unchecked, none));
        }
        return out;
    };
    let of = str(p, "head_sha");
    if of != head {
        let (of, head) = (short(of), short(head));
        out.push(Point::new(
            Unchecked,
            match head {
                "" => format!("this text is about {of}; the newest handoff names no commit"),
                _ => format!(
                    "this text is about {of}, not {head}, the commit handed off since; {again} \
                     writes a new one"
                ),
            },
        ));
    }
    let text = &p["text"];
    let merge = format!("{}. {}", str(text, "merge"), str(text, "why"));
    out.extend([
        Point::new(Note, str(text, "changes")),
        Point::new(Note, format!("could go wrong: {}", str(text, "risks"))),
        Point::new(
            Note,
            format!("worth a second look: {}", str(text, "look_at")),
        ),
        Point::new(Note, format!("merge it: {merge}")),
    ]);
    out
}

/// What the item of a PR to merge says of its commit (#755).
pub(crate) struct Judged {
    pub checked: String,
    pub advice: Option<String>,
    /// Why `merge` refuses this commit, as far as the ledger knows.
    pub refused: Option<String>,
}

pub(crate) fn judged(
    ledger: &Ledger,
    item: &WorkItem,
    handed: &str,
) -> Result<Judged, LedgerError> {
    let checks = Checks::read(ledger, item.id)?;
    let head = checks.whole(handed).unwrap_or_else(|| handed.into());
    let facts = ledger.project(item.id, Some(&head))?;
    let mut rows: Vec<Point> = review(&checks, &head).into_iter().skip(1).take(1).collect();
    rows.extend(high_risk(ledger, item, &head)?);
    rows.push(smoked(&facts));
    let (ran, suites) = tests_ran(ledger, &checks, item.id, &head)?;
    rows.push(ran);
    rows.extend(suites.into_iter().filter(|r| r.mark != Good));
    let rows: Vec<String> = rows.into_iter().map(|r| r.text).collect();
    let pipeline = item.pipeline_id.as_deref().and_then(by_id);
    let yes = pipeline.is_some_and(|p| p.holds("verdict_yes_on_head", &facts) == Some(true));
    let verdict = checks.on("merge_verdict", &head);
    let plain = checks.on(explain::CHECK, &head).map(|p| &p["text"]);
    let advice = verdict.map(|v| match plain.filter(|_| yes) {
        Some(text) => (str(text, "merge"), str(text, "why")),
        None => (str(v, "decision"), str(v, "why")),
    });
    let advice = advice.map(|(merge, why)| {
        let merge = if merge == "yes" {
            "merge it"
        } else {
            "do not merge it"
        };
        format!("{merge}: {}", why::short(why.into()))
    });
    let refused = match yes {
        true => unread_reviews(ledger, item.id, handed)?.map(why::short),
        false => Some("the review gave no yes on this commit".into()),
    };
    Ok(Judged {
        checked: rows.join("; "),
        advice,
        refused,
    })
}

fn over_cap(checks: &Checks, item: &WorkItem, head: &str) -> Option<Point> {
    let cap = reviews::cut_cap(by_id(item.pipeline_id.as_deref()?)?)?;
    let lines = checks.on("diff", head)?["code_lines"].as_i64()?;
    let size = format!("size: {lines} code lines added, over the cap of {cap}");
    (lines > cap).then(|| Point::new(Note, size))
}

fn smoked(facts: &FactBundle) -> Point {
    let is = |fact: &str| facts.get(fact) == &Fact::Bool(true);
    match (facts.get("smoke.passed"), facts.get("smoke.from")) {
        (Fact::Bool(false), _) => Point::new(Bad, "the smoke failed on this commit"),
        (Fact::Bool(true), _) => Point::new(Good, "the smoke passed on this commit"),
        _ if is("smoke.claimed") => Point::new(Good, "the lane's own smoke passed on this commit"),
        (_, Fact::Str(from)) => {
            let from = short(from);
            Point::new(
                Good,
                format!("the smoke passed on {from}; little or no code changed since"),
            )
        }
        _ => Point::new(Unchecked, "no smoke ran on this commit"),
    }
}

fn done_when(
    ledger: &Ledger,
    store: &Evidence,
    work: i64,
    plan: Option<&Plan>,
    head: &str,
) -> Result<Vec<Point>, LedgerError> {
    let mut out = vec![smoked(&ledger.project(work, Some(head))?)];
    let text = plan.and_then(|p| p.text.as_deref()).unwrap_or_default();
    let about = |id: &str| {
        let mut lines = text.lines();
        let line = lines.find(|l| plan::cases(l).first().is_some_and(|c| c.id == id));
        let about = line.and_then(|l| l.split_once(") "));
        about.map_or(id.to_string(), |(_, about)| about.trim().to_string())
    };
    match cases::shown(ledger, store, work, head) {
        Err(LedgerError::Io(e)) => {
            let why = format!("what the smoke showed cannot be read: {e}");
            out.push(Point::new(Bad, why));
        }
        Err(e) => return Err(e),
        Ok(cases) if cases.is_empty() => {
            out.push(Point::new(
                Unchecked,
                "the lane's plan lists nothing to show",
            ));
        }
        Ok(cases) => out.extend(cases.iter().map(|c| {
            let (mark, how) = match str(c, "shown") {
                "test" => (Good, "a test, as the plan says".into()),
                "run" => (Good, "the smoke".into()),
                "hand" => (Unchecked, format!("check by hand: {}", str(c, "why"))),
                _ => (Unchecked, "not shown by the smoke".into()),
            };
            Point::new(mark, format!("{} [{how}]", about(str(c, "id"))))
        })),
    }
    Ok(out)
}

fn review(checks: &Checks, head: &str) -> Vec<Point> {
    let mut out = Vec::new();
    let verdict = checks.on("merge_verdict", head);
    match verdict {
        Some(v) => {
            let mark = if v["decision"] == "yes" { Good } else { Bad };
            let said = format!("merge: {}. {}", str(v, "decision"), str(v, "why"));
            out.push(Point::new(mark, said));
        }
        None => out.push(Point::new(Unchecked, "no verdict on this commit")),
    }
    let Some(newest) = checks.whole_reviews().next() else {
        out.push(Point::new(Unchecked, "no review read this change"));
        return out;
    };
    let read = str(newest, "head_sha");
    let whole = checks
        .whole_reviews()
        .find(|p| p["rechecked_from"].is_null());
    let whole = whole.map_or("", |p| str(p, "head_sha"));
    let mut said = format!("the review read {}", short(whole));
    if !newest["rechecked_from"].is_null() {
        said += &format!(", then only the fixes up to {}", short(read));
    }
    out.push(if read == head {
        Point::new(Good, said)
    } else {
        let after = format!("{said}; the commits after it were not reviewed");
        Point::new(Unchecked, after)
    });
    for (key, mark) in [("proven", Good), ("not_proven", Unchecked)] {
        let items = verdict.into_iter().flat_map(|v| list(v, key));
        let what = key.replace('_', " ");
        out.extend(items.map(|i| {
            let text = i.as_str().unwrap_or_default();
            Point::new(mark, format!("{what}: {text}"))
        }));
    }
    out
}

fn found(checks: &Checks, findings: &[LaneFinding]) -> Vec<Point> {
    let own = findings
        .iter()
        .filter(|f| f.same_as.is_none() && !f.wording());
    let rows: Vec<Point> = own
        .map(|f| {
            let became = f.outcome.as_ref().unwrap_or(&f.status);
            let mark = match became.as_str() {
                _ if f.blocks => Bad,
                "fixed" | "refuted" => Good,
                _ => Note,
            };
            let mut text = format!("{} ({}): {became}", f.title, f.severity);
            if let Some(sha) = &f.fixed_in {
                text += &format!(" in {}", short(sha));
            }
            if let Some(who) = &f.waived_by {
                let kind = f.waiver.as_deref().unwrap_or("no kind");
                text += &format!(" by {who} ({kind})");
            }
            if let Some(why) = &f.reason {
                text += &format!(", {why}");
            }
            Point::new(mark, text)
        })
        .collect();
    match (rows.is_empty(), checks.reviews().next()) {
        (false, _) => rows,
        (_, Some(_)) => vec![Point::new(Good, "the review raised none")],
        _ => vec![Point::new(Unchecked, "no review looked for any")],
    }
}

/// How the tests ended, and a row for each suite a Mac runs or that was not run.
fn tests_ran(
    ledger: &Ledger,
    checks: &Checks,
    work: i64,
    head: &str,
) -> Result<(Point, Vec<Point>), LedgerError> {
    let facts = ledger.project(work, Some(head))?;
    let left_to_ci = facts.get("tests.left_to_ci") == &Fact::Bool(true);
    let diff = checks.on("diff", head);
    let from = diff.and_then(|d| {
        let left = d["tests_left_to_ci"]["from"].as_str();
        d["tests_carried_from"].as_str().or(left)
    });
    let tests_not_run = checks.not_run("tests", head, from);
    let smoke_from = match facts.get("smoke.from") {
        Fact::Str(from) => Some(from.as_str()),
        _ => None,
    };
    let smoke_not_run = checks.not_run("smoke", head, smoke_from);
    let ran = match facts.get("tests.passed") {
        Fact::Bool(true) if left_to_ci => Point::new(
            Good,
            "the tests passed in CI on this commit, which only merges the base",
        ),
        Fact::Bool(true) if !tests_not_run.is_empty() => {
            Point::new(Good, "the tests this machine can run passed on this commit")
        }
        Fact::Bool(true) => Point::new(Good, "the tests passed on this commit"),
        Fact::Bool(false) => Point::new(Bad, "the tests failed on this commit"),
        _ if facts.get("tests.carried") == &Fact::Bool(true) => {
            Point::new(Good, "the tests passed; no code changed since")
        }
        _ if left_to_ci => Point::new(
            Unchecked,
            "the tests are left to CI: this commit only merges the base",
        ),
        _ => Point::new(Unchecked, "the harness ran no tests on this commit"),
    };
    let suites = suite_rows(ledger, work, head, tests_not_run, smoke_not_run)?;
    Ok((ran, suites))
}

/// The first suite of the tests or the smoke with no pass that counts for `head`, on any machine.
pub(crate) fn suite_left(
    ledger: &Ledger,
    work: i64,
    head: &str,
) -> Result<Option<String>, LedgerError> {
    let checks = Checks::read(ledger, work)?;
    let head = checks.whole(head).unwrap_or_else(|| head.into());
    let (_, suites) = tests_ran(ledger, &checks, work, &head)?;
    let left = suites.into_iter().find(|s| s.mark != Good);
    Ok(left.map(|s| s.text))
}

fn suite_rows(
    ledger: &Ledger,
    work: i64,
    head: &str,
    mut tests_not_run: Vec<&Value>,
    smoke_not_run: Vec<&Value>,
) -> Result<Vec<Point>, LedgerError> {
    let mut out = Vec::new();
    let on_mac = ledger.suites(work, head)?;
    tests_not_run.retain(|s| !on_mac.iter().any(|m| m.name == str(s, "name")));
    out.extend(on_mac.iter().map(|s| {
        let (name, at) = (&s.name, short(&s.commit));
        match &s.ran {
            Some(r) if r.passed => {
                Point::new(Good, format!("{name} passed on {} at {at}", r.machine))
            }
            Some(r) => Point::new(Bad, format!("{name} failed on {} at {at}", r.machine)),
            None => Point::new(Bad, format!("{name} waits for a Mac to run it on {at}")),
        }
    }));
    for (check, not_run) in [("tests", tests_not_run), ("smoke", smoke_not_run)] {
        out.extend(not_run.into_iter().map(|s| {
            let (name, why) = (str(s, "name"), str(s, "why"));
            Point::new(Unchecked, format!("not run, {name} ({check}): {why}"))
        }));
    }
    Ok(out)
}

fn tests(
    ledger: &Ledger,
    checks: &Checks,
    work: i64,
    head: &str,
) -> Result<Vec<Point>, LedgerError> {
    let (ran, suites) = tests_ran(ledger, checks, work, head)?;
    let diff = checks.on("diff", head);
    let mut out = vec![ran];
    out.extend(suites);
    let unreliable = ledger.unreliable_tests(work)?.into_iter();
    out.extend(unreliable.map(|test| {
        let what = "unreliable, failed and then passed when run once more by itself";
        Point::new(Note, format!("{what}: {test}"))
    }));
    match diff {
        None => out.push(Point::new(
            Unchecked,
            "which tests changed was not measured",
        )),
        Some(diff) => {
            if let Some(n) = diff["test_lines"].as_u64().filter(|n| *n > 0) {
                let lines = format!("{n} lines added or removed in test files");
                out.push(Point::new(Note, lines));
            }
            out.extend(list(diff, "test_changes_list").map(|c| {
                let (kind, path) = (str(c, "kind").replace('_', " "), str(c, "path"));
                Point::new(Note, format!("{kind} in {path}: {}", str(c, "reason")))
            }));
            if diff["test_changes_truncated"] == true {
                let all = format!("{} such changes in all", diff["test_changes"]);
                out.push(Point::new(Note, all));
            } else if diff["test_changes"] == 0 {
                out.push(Point::new(Good, "no test that was there changed"));
            }
        }
    }
    let of_tests = |f: &&Value| f["kind"] == "test" || f["lens"] == "design_tests";
    let reviews = checks.reviews().filter(|p| p["carried_from"].is_null());
    let raised = reviews.map(|p| list(p, "findings").filter(of_tests).count());
    out.push(match raised.reduce(|a, b| a + b) {
        None => Point::new(Unchecked, "no review read them"),
        Some(0)
            if checks
                .whole_reviews()
                .next()
                .is_some_and(|p| p["head_sha"] == head) =>
        {
            Point::new(Good, "the review raised nothing on them")
        }
        Some(0) => {
            let said = "the review raised nothing on them, but did not read this commit";
            Point::new(Unchecked, said)
        }
        Some(n) => Point::new(
            Note,
            format!("the review raised {n} of its findings on them"),
        ),
    });
    Ok(out)
}

pub(crate) fn unread_reviews(
    ledger: &Ledger,
    work: i64,
    handed: &str,
) -> Result<Option<String>, LedgerError> {
    let checks = Checks::read(ledger, work)?;
    let head = checks.whole(handed).unwrap_or_else(|| handed.into());
    let mut rows = required(&checks, &head);
    rows.retain(|r| matches!(r.mark, Bad | Unchecked));
    let said: Vec<_> = rows.into_iter().map(|r| r.text).collect();
    let how = match checks.on("diff", &head) {
        Some(d) if d["required_reviews"].is_array() => {
            format!("`chaperone verify --work {work}` runs only what is missing")
        }
        _ => format!("`chaperone check run diff --work {work}` measures it"),
    };
    Ok((!said.is_empty()).then(|| {
        format!(
            "a review the repo requires did not read {}: {}; {how}",
            short(&head),
            said.join("; ")
        )
    }))
}

pub fn deploy_order(ledger: &Ledger, work: i64, head: &str) -> Result<Vec<Point>, LedgerError> {
    Ok(deploy(&Checks::read(ledger, work)?, head))
}

fn deploy(checks: &Checks, head: &str) -> Vec<Point> {
    let orders = checks.on("diff", head).map(|d| &d["deploy_order"]);
    let Some(orders) = orders.and_then(Value::as_array) else {
        return vec![Point::new(Unchecked, "not measured on this commit")];
    };
    if orders.is_empty() {
        return vec![Point::new(Note, "the repo names none for these files")];
    }
    let orders = orders.iter().filter_map(Value::as_str);
    orders.map(|o| Point::new(Unchecked, o)).collect()
}

fn required(checks: &Checks, head: &str) -> Vec<Point> {
    let names = checks.on("diff", head).map(|d| &d["required_reviews"]);
    let Some(names) = names.and_then(Value::as_array) else {
        let unknown = "which ones the repo requires was not measured on this commit";
        return vec![Point::new(Unchecked, unknown)];
    };
    if names.is_empty() {
        return vec![Point::new(Note, "the repo requires none for these files")];
    }
    let read = |name: &Value| {
        let ran = |l: &Value| l["lens"] == *name && l["ran"] == true;
        let mut reviews = checks.reviews();
        reviews.find(|p| list(p, "lenses").any(ran))
    };
    let row = |name: &Value| {
        let shown = name.as_str().unwrap_or_default();
        match read(name).map(|p| str(p, "head_sha")) {
            Some(sha) if sha == head => Point::new(Good, format!("{shown}: read this commit")),
            Some(sha) => {
                let sha = short(sha);
                Point::new(
                    Unchecked,
                    format!("{shown}: read {sha}, not the commits after it"),
                )
            }
            None => Point::new(Bad, format!("{shown}: did not run")),
        }
    };
    names.iter().map(row).collect()
}
