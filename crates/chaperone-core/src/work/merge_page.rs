//! From the ledger alone (#519): what nothing checked has a row that says so.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Handoff, Plan, WorkItem};
use crate::checks::LaneFinding;
use crate::ledger::{Evidence, Ledger, LedgerError};
use crate::merge::short;
use crate::pipeline::Fact;
use crate::risk::Merges;
use crate::{backend, cases, explain, plan, tidy};

pub const WHAT: &str = "What changes";
pub const CI: &str = "CI";
pub const PEOPLE: &str = "Comments from people";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MergePage {
    pub pr: Option<String>,
    pub head: Option<String>,
    pub merges: Merges,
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
    fn of<'a>(&'a self, check: &'a str) -> impl Iterator<Item = &'a (i64, Value)> {
        self.0.iter().filter(move |(_, p)| p["check"] == check)
    }

    fn on<'a>(&'a self, check: &'a str, head: &str) -> Option<&'a Value> {
        let mut found = self.of(check).map(|(_, p)| p);
        found.find(|p| p["outcome"] == "ran" && p["head_sha"] == head)
    }

    /// Never an `after_review` carry: nobody reviewed the commits it was carried to.
    fn reviews(&self) -> impl Iterator<Item = &Value> {
        let harness = |p: &Value| p["producer"]["kind"] == "harness" && p["complete"] == true;
        let read = move |p: &&Value| harness(p) && p["carried_by"] != "after_review";
        self.of("review").map(|(_, p)| p).filter(read)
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
    let mut stmt = ledger.conn().prepare(
        "SELECT id, payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
          ORDER BY id DESC",
    )?;
    let rows = stmt.query_map([item.id], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
    let mut checks = Checks(Vec::new());
    for row in rows {
        let (id, p) = row?;
        let p = serde_json::from_str(&p).map_err(std::io::Error::other)?;
        checks.0.push((id, p));
    }
    let handoff = handoff.map(|h| &h.handoff);
    let handed = handoff.and_then(|h| h.commit.clone());
    let whole = handed.as_deref().and_then(|handed| {
        let shas = checks.0.iter().map(|(_, p)| str(p, "head_sha"));
        let shas = shas.filter(|sha| sha.starts_with(handed));
        shas.max_by_key(|sha| sha.len()).map(String::from)
    });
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

    let by_hand = brief.check_by_hand.iter();
    let mut by_hand: Vec<Point> = by_hand.map(|c| Point::new(Unchecked, c)).collect();
    if by_hand.is_empty() {
        by_hand.push(Point::new(Note, "the lane lists nothing"));
    }
    let unread = || vec![Point::new(Unchecked, "not read from GitHub")];
    let mut required = required(&checks, at);
    required.extend(backend::points(ledger, item.id, head.as_deref())?);
    let sections = [
        (WHAT, what),
        ("Done when", done_when(ledger, store, item.id, plan, at)?),
        ("Review", review(&checks, at)),
        ("Findings", found(&checks, findings)),
        ("Comments and docs", tidied(ledger, item.id, at)?),
        ("Tests", tests(ledger, &checks, item.id, at)?),
        ("Required reviews", required),
        (CI, unread()),
        (PEOPLE, unread()),
        ("Check by hand", by_hand),
    ];
    let sections = sections.map(|(name, rows)| {
        let name = name.into();
        Section { name, rows }
    });
    Ok(MergePage {
        pr: item.pr_ref.clone(),
        merges: ledger.risk(item.id, at)?.merges(),
        head,
        sections: sections.into(),
    })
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

fn done_when(
    ledger: &Ledger,
    store: &Evidence,
    work: i64,
    plan: Option<&Plan>,
    head: &str,
) -> Result<Vec<Point>, LedgerError> {
    let facts = ledger.project(work, Some(head))?;
    let is = |fact: &str| facts.get(fact) == &Fact::Bool(true);
    let smoke = match (facts.get("smoke.passed"), facts.get("smoke.from")) {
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
    };
    let mut out = vec![smoke];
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
    let Some(newest) = checks.reviews().next() else {
        out.push(Point::new(Unchecked, "no review read this change"));
        return out;
    };
    let read = str(newest, "head_sha");
    let whole = checks.reviews().find(|p| p["rechecked_from"].is_null());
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
    let own = findings.iter().filter(|f| f.same_as.is_none());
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

fn tidied(ledger: &Ledger, work: i64, head: &str) -> Result<Vec<Point>, LedgerError> {
    let Some((p, items)) = tidy::newest(ledger, work)? else {
        return Ok(vec![Point::new(Unchecked, "not checked")]);
    };
    let sessions = p.rest.get("sessions").and_then(Value::as_array);
    let silent = sessions.into_iter().flatten().filter(|s| s["ran"] != true);
    let mut out: Vec<Point> = silent
        .map(|s| Point::new(Unchecked, format!("no answer from {}", str(s, "lens"))))
        .collect();
    if p.rest.get("diff_cut") == Some(&Value::Bool(true)) {
        let cut = "the change was too long to show whole: its end was not checked";
        out.push(Point::new(Unchecked, cut));
    }
    if p.head_sha.as_deref() != Some(head) {
        let read = short(p.head_sha.as_deref().unwrap_or_default());
        let after = format!("checked at {read}, not the commits after it");
        out.push(Point::new(Unchecked, after));
    }
    match items.len() {
        0 if out.is_empty() => out.push(Point::new(Good, "nothing to fix")),
        0 => {}
        n => out.push(Point::new(
            Note,
            format!("{n} to fix, listed before the review; the PR says which were left"),
        )),
    }
    Ok(out)
}

fn tests(
    ledger: &Ledger,
    checks: &Checks,
    work: i64,
    head: &str,
) -> Result<Vec<Point>, LedgerError> {
    let facts = ledger.project(work, Some(head))?;
    let ran = match facts.get("tests.passed") {
        Fact::Bool(true) => Point::new(Good, "the tests passed on this commit"),
        Fact::Bool(false) => Point::new(Bad, "the tests failed on this commit"),
        _ if facts.get("tests.carried") == &Fact::Bool(true) => {
            Point::new(Good, "the tests passed; no code changed since")
        }
        _ => Point::new(Unchecked, "the harness ran no tests on this commit"),
    };
    let mut out = vec![ran];
    match checks.on("diff", head) {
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
                .reviews()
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
