use std::fmt::Write;
use std::path::Path;

use chaperone_core::card::NO_CARD;
use chaperone_core::checks::{LaneCheck, LaneFinding, NOTE_CHARS};
use chaperone_core::ledger::{Evidence, Ledger};
use chaperone_core::usage::new_cached_total;
use chaperone_core::work::{LaneStory, Mark};
use serde_json::Value;

use crate::inbox;
use crate::lanes;
use crate::machines::Remote;
use crate::output::{self, CliError, Outcome};
use crate::suites;
use crate::tui::lasted;

pub fn run(
    ledger: &Ledger,
    db: &Path,
    lane: &str,
    merge: bool,
    text: bool,
) -> Result<Outcome, CliError> {
    let mut story = ledger.lane_story(lane, &ledger.now()?, &Evidence::beside(db))??;
    let handoff = story.page.handoff.as_ref();
    let on_mac = suites::on_mac(ledger, &story.item, story.ready, handoff)?;
    let repo = story.item.repo_slug.as_deref();
    if let Some(at) = suites::captures_said(ledger, &story.item)? {
        story.ready_reason = Some(at);
    } else if let Some((state, why)) = suites::said(ledger, story.item.id, repo, &on_mac)? {
        story.ready_reason = Some(format!("{state}: {why}"));
    }
    if merge {
        return before_merge(story, text);
    }
    if text {
        return Ok(output::write_text(&page(&story)));
    }
    crate::work::one(&story)
}

pub fn there(remote: &Remote, lane: &str, merge: bool, text: bool) -> Result<Outcome, CliError> {
    let mut data = remote.lane(lane)?;
    if merge {
        return before_merge(story(data).map_err(CliError::Internal)?, text);
    }
    if text {
        let story = story(data).map_err(CliError::Internal)?;
        return Ok(output::write_text(&page(&story)));
    }
    inbox::mark_older(std::slice::from_mut(&mut data));
    Ok(Outcome::One(data))
}

fn before_merge(story: LaneStory, text: bool) -> Result<Outcome, CliError> {
    let w = &story.item;
    let title = format!(
        "{}  {}",
        w.source_id.as_deref().unwrap_or("(no key)"),
        w.title
    );
    let mut page = story.merge_page.ok_or_else(|| {
        let old = "its chaperone is older and prints no merge page: update it";
        CliError::Internal(old.into())
    })?;
    lanes::fill(&mut page);
    if !text {
        return crate::work::one(&page);
    }
    let pr = page.pr.as_deref().unwrap_or("no PR");
    let mut out = format!("{title}\n{pr} at {}\n", short(page.head.as_deref()));
    let _ = writeln!(out, "{}", page.merges.said());
    out += "✓ shown  ! wrong  ? not checked, or yours to check\n";
    if page.card.is_none() {
        let _ = writeln!(out, "? {NO_CARD}");
    }
    for s in &page.sections {
        let rows = s.rows.iter();
        let rows = rows.map(|r| format!("{} {}", symbol(r.mark), r.text));
        section(&mut out, &s.name, rows);
    }
    Ok(output::write_text(&out))
}

fn symbol(mark: Mark) -> &'static str {
    match mark {
        Mark::Ok => "✓",
        Mark::Bad => "!",
        Mark::Unchecked => "?",
        Mark::Note => "·",
    }
}

/// What the three numbers of [`spent`] count.
pub const COUNTED: &str = "New is fresh input, cache writes and output; read from cache is input the \
    model had read before; total is both. All three count chaperone's own reviewers, not the extra ones.";

pub fn spent([new, cached, total]: [Option<i64>; 3], show: impl Fn(i64) -> String) -> String {
    let n = |n: Option<i64>| n.map_or("?".into(), &show);
    format!(
        "{} new, {} read from cache, {} total",
        n(new),
        n(cached),
        n(total)
    )
}

/// When the lane started, how long it ran (a finished one until its merge, else its last update),
/// and when it was last taken over and reopened; `time` prints a time.
pub fn started(s: &LaneStory, time: impl Fn(&str) -> String) -> String {
    let Some(at) = &s.started_at else {
        return "none recorded".into();
    };
    let merged = s.page.merged_at.as_ref();
    let over = matches!(s.item.status.as_str(), "done" | "cancelled");
    let end = over.then(|| merged.unwrap_or(&s.item.updated_at).as_str());
    let verb = if over { "ran" } else { "running" };
    let mut text = format!("{}, {verb} {}", time(at), lasted(at, end));
    for (what, at) in [
        ("taken over", &s.taken_over_at),
        ("reopened", &s.reopened_at),
    ] {
        if let Some(at) = at {
            let _ = write!(text, ", {what} {}", time(at));
        }
    }
    text
}

pub fn story(data: Value) -> Result<LaneStory, String> {
    serde_json::from_value(data).map_err(|e| format!("its chaperone prints another lane page: {e}"))
}

fn page(s: &LaneStory) -> String {
    let w = &s.item;
    let or = |v: &Option<String>, none: &str| v.clone().unwrap_or_else(|| none.into());
    let mut out = format!("{}  {}\n", or(&w.source_id, "(no key)"), w.title);
    let mut line = |name: &str, value: String| {
        let _ = writeln!(out, "{name:<10}{value}");
    };
    line(
        "lane",
        format!("{}, {}", w.id, or(&w.repo_slug, "no repo recorded")),
    );
    if !s.other_lanes.is_empty() {
        let ids: Vec<String> = s.other_lanes.iter().map(i64::to_string).collect();
        line("also", format!("lanes {} on this key", ids.join(", ")));
    }
    let round = s
        .progress
        .review_round
        .map_or(String::new(), |n| format!(", review round {n}"));
    line(
        "step",
        format!(
            "{}{round}, last activity {}",
            s.progress.step, s.progress.last_activity_at
        ),
    );
    line("status", w.status.clone());
    line("started", started(s, str::to_string));
    if let Some(check) = &s.progress.running_check {
        line("working", format!("its {check} is running"));
    }
    let blocker = w.blocker.as_ref().filter(|_| w.status == "blocked");
    for (name, value) in [
        ("ready", s.ready_reason.as_ref()),
        ("blocker", blocker),
        ("next", w.next_action.as_ref()),
    ] {
        if let Some(v) = value {
            line(name, v.clone());
        }
    }
    let merged = s.page.merged_at.as_ref().map(|at| {
        let sha = short(s.page.merged.as_deref());
        format!(", merged {at} as {sha}")
    });
    line(
        "pr",
        or(&w.pr_ref, "none") + merged.as_deref().unwrap_or_default(),
    );
    for cost in &s.costs {
        line("cost", cost.clone());
    }
    let merges = s.merge_page.as_ref().filter(|_| merged.is_none());
    if let Some(page) = merges {
        line("merge", page.merges.said());
    }
    line("tokens", tokens(&s.tokens));

    section(&mut out, "Goal", s.goal.iter().cloned());
    let questions = s.questions.iter().map(|q| {
        let mut text = format!("- {} ({})", q.question, q.asked_at);
        for a in &q.answers {
            let _ = write!(text, "\n  answer: {a}");
        }
        if let Some(said) = &q.said
            && let Some(machine) = &said.machine
        {
            let words: String = said.words.chars().take(NOTE_CHARS).collect();
            let _ = write!(text, "\n  the owner's words, checked on {machine}: {words}");
        }
        if q.answers.is_empty() {
            text += if q.open {
                "\n  open"
            } else {
                "\n  closed, no answer recorded"
            };
        }
        text
    });
    section(&mut out, "Questions", questions);
    section(
        &mut out,
        "Decisions",
        s.decisions.iter().map(|d| format!("- {d}")),
    );
    section(&mut out, "Findings", s.findings.iter().map(finding));
    section(&mut out, "Checks", s.checks.iter().map(check));
    let plan = s.plan.iter().map(|p| match (&p.text, &p.error) {
        (Some(text), _) => text.trim_end().to_string(),
        (None, e) => format!(
            "stored {} as {}, but it could not be read: {}",
            p.at,
            p.plan_ref,
            or(e, "unknown")
        ),
    });
    section(&mut out, "Plan", plan);
    out
}

fn section(out: &mut String, title: &str, lines: impl Iterator<Item = String>) {
    let mut text: String = lines.map(|l| l + "\n").collect();
    if text.is_empty() {
        text = "none recorded\n".into();
    }
    let _ = write!(out, "\n{title}\n{text}");
}

fn short(sha: Option<&str>) -> &str {
    sha.map_or("?", |s| s.get(..7).unwrap_or(s))
}

fn finding(f: &LaneFinding) -> String {
    let place = match (&f.path, f.line) {
        (Some(p), Some(n)) => format!(" {p}:{n}"),
        (Some(p), None) => format!(" {p}"),
        _ => String::new(),
    };
    let became = f.outcome.as_ref().unwrap_or(&f.status);
    let mut text = format!("- [{}] {}{place}\n  {became}", f.severity, f.title);
    if f.fixed_in.is_some() {
        let _ = write!(text, " in {}", short(f.fixed_in.as_deref()));
    }
    if let Some(reason) = &f.reason {
        let _ = write!(text, ": {reason}");
    }
    if f.blocks {
        text += " (blocks)";
    }
    text
}

fn check(c: &LaneCheck) -> String {
    let name = c.check.as_deref().unwrap_or("?");
    let outcome = c.outcome.as_deref().unwrap_or("?");
    let head = short(c.head_sha.as_deref());
    let mut text = format!("- {} {head} {name} {outcome}", c.at);
    for said in [&c.result, &c.decision, &c.reason, &c.note]
        .into_iter()
        .flatten()
    {
        let _ = write!(text, ", {said}");
    }
    for (what, n) in [
        ("exit", c.exit),
        ("findings", c.findings),
        ("carried from", c.carried_from),
    ] {
        if let Some(n) = n {
            let _ = write!(text, ", {what} {n}");
        }
    }
    text
}

fn tokens(t: &Value) -> String {
    let Some(steps) = t["steps"].as_object() else {
        return "none recorded".into();
    };
    let counts = |v: &Value| {
        let n = |k: &str| v[k].as_i64().map_or("?".into(), |n| n.to_string());
        format!(
            "{} fresh, {} cache write, {} cache read, {} output",
            n("uncached_input"),
            n("cache_write"),
            n("cache_read"),
            n("output")
        )
    };
    let three = spent(new_cached_total(&t["total"]), |n| n.to_string());
    let mut text = format!(
        "{three}\n          {COUNTED}\n          all: {}",
        counts(&t["total"])
    );
    for (step, v) in steps {
        let _ = write!(text, "\n          {step}: {}", counts(v));
    }
    text
}
