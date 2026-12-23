//! Ledger events and times in plain words.

use chaperone_core::checks::NON_BLOCKING_SEVERITIES;
use chaperone_core::work::LaneEvent;
use serde_json::Value;

/// The checks the lane page lists under "Now"; the rest show only in the
/// timeline.
const NOW_CHECKS: &[&str] = &[
    "plan_check",
    "review",
    "review_round",
    "pr_review",
    "smoke",
    "tests",
    "quality_gate",
    "merge_verdict",
];

/// One timeline line. `pass` is a check's result where it has one.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub at: String,
    pub text: String,
    pub pass: Option<bool>,
    /// A check listed under "Now".
    pub check: bool,
}

/// The lane's events as lines, newest first.
pub fn timeline(events: &[LaneEvent]) -> Vec<Line> {
    let (mut reviews, mut rounds) = (0, 0);
    let mut out: Vec<Line> = events
        .iter()
        .map(|e| {
            let p = &e.payload;
            let (text, pass, check) = match e.kind.as_str() {
                "check.finished" => {
                    let name = s(p, "check");
                    let n = match name {
                        "review" => bump(&mut reviews),
                        "review_round" => bump(&mut rounds),
                        _ => 0,
                    };
                    let (text, pass) = check(p, n);
                    (text, pass, NOW_CHECKS.contains(&name))
                }
                _ => (sentence(e), None, false),
            };
            Line {
                at: e.at.clone(),
                text,
                pass,
                check,
            }
        })
        .collect();
    out.reverse();
    out
}

fn bump(n: &mut usize) -> usize {
    *n += 1;
    *n
}

/// A finished check and whether it passed, when that has a meaning.
fn check(p: &Value, n: usize) -> (String, Option<bool>) {
    let name = s(p, "check");
    let label = words(name);
    if s(p, "outcome") == "skipped" {
        return (format!("{label} skipped"), None);
    }
    match name {
        "review" | "pr_review" | "plan_check" => {
            let all = p["findings"].as_array().map_or(&[][..], Vec::as_slice);
            let blocking = all
                .iter()
                .filter(|f| !NON_BLOCKING_SEVERITIES.contains(&s(f, "severity")))
                .count();
            match name {
                // A plan check's findings never block: the lane answers them.
                "plan_check" => (format!("plan check: {} findings", all.len()), None),
                _ => {
                    let head = if name == "review" {
                        format!("review {n}")
                    } else {
                        label
                    };
                    // A review carried from the last round lists no findings.
                    if p["findings"].is_null() {
                        return (format!("{head}: findings carried over"), None);
                    }
                    let other = all.len() - blocking;
                    let text = format!("{head}: {blocking} blocking, {other} other");
                    (text, Some(blocking == 0))
                }
            }
        }
        "review_round" => (format!("review round {n}"), None),
        "smoke" => match p["run"]["exit"].as_i64() {
            Some(code) => (format!("smoke: exit {code}"), Some(code == 0)),
            None => ("smoke recorded".into(), None),
        },
        "tests" => {
            let cmds = p["commands"].as_array().map_or(&[][..], Vec::as_slice);
            let failed = cmds
                .iter()
                .filter(|c| c["exit"].as_i64() != Some(0))
                .count();
            let text = format!(
                "tests: {} of {} commands passed",
                cmds.len() - failed,
                cmds.len()
            );
            (text, Some(failed == 0))
        }
        "merge_verdict" => {
            let yes = s(p, "decision") == "yes";
            let text = format!("merge verdict: {}", s(p, "decision"));
            (text, Some(yes))
        }
        "diff" => (
            format!(
                "diff: {} files, +{} lines",
                p["files"].as_i64().unwrap_or(0),
                p["added"].as_i64().unwrap_or(0)
            ),
            None,
        ),
        _ => (format!("{label} ran"), None),
    }
}

/// Any other event, in a sentence.
fn sentence(e: &LaneEvent) -> String {
    let p = &e.payload;
    let who = e.agent.as_deref().unwrap_or("someone");
    match e.kind.as_str() {
        "lane.created" => "created".into(),
        "lane.claimed" => format!("claimed by {who}"),
        "lane.taken_over" => format!("taken over by {who}"),
        "lane.renewed" => "lease renewed".into(),
        "lane.handed_off" | "phase.entered" if p["handoff"].is_object() => {
            let h = &p["handoff"];
            let to = match s(h, "status") {
                "" if h["ready"] == true => "ready",
                "" => "working",
                st => st,
            };
            format!("handed off ({to}): {}", first_line(s(h, "summary")))
        }
        "phase.entered" => format!("entered {}", s(p, "to")),
        "lane.updated" => {
            let changed: Vec<String> = p["changed"]
                .as_object()
                .map(|c| c.keys().map(|k| words(k)).collect())
                .unwrap_or_default();
            match (changed.is_empty(), s(p, "head_sha").get(..7)) {
                (true, Some(head)) => format!("head moved to {head}"),
                _ => format!("updated {}", changed.join(", ")),
            }
        }
        "gate.denied" => format!("gate {} refused the {}", s(p, "gate"), s(p, "transition")),
        "check.requested" => format!("{} requested", words(s(p, "check"))),
        "finding.updated" => {
            let what = match s(p, "label") {
                "" => s(p, "status"),
                l => l,
            };
            format!("finding marked {what}: {}", first_line(s(p, "reason")))
        }
        "pr.opened" => format!("opened {}", s(p, "pr")),
        "pr.merged" => format!("{} merged", s(p, "pr")),
        "attention.recorded" => {
            format!(
                "{} {}: {}",
                s(p, "by"),
                s(p, "type"),
                first_line(s(p, "note"))
            )
        }
        other => words(other),
    }
}

/// The text of `key` in `v`, or "".
pub fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn words(name: &str) -> String {
    name.replace(['_', '.'], " ")
}

/// The first line, cut to 140 characters.
pub fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("");
    match line.char_indices().nth(140) {
        Some((i, _)) => format!("{}...", &line[..i]),
        None => line.into(),
    }
}

/// Markdown links `[text](url)` as their text alone.
pub fn unlink(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut rest = md;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let link = after.find("](").and_then(|mid| {
            let close = after[mid + 2..].find(')')?;
            Some((mid, mid + 2 + close))
        });
        match link {
            Some((mid, end)) if !after[..mid].contains(['[', '\n']) => {
                out.push_str(&rest[..open]);
                out.push_str(&after[..mid]);
                rest = &after[end + 1..];
            }
            _ => {
                out.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Seconds since the epoch of a time as the ledger writes it
/// (`2026-12-08T07:46:35.717Z`), None for any other form.
pub fn secs(at: &str) -> Option<i64> {
    if at.len() < 20 || !at.ends_with('Z') || at.as_bytes()[10] != b'T' {
        return None;
    }
    let n = |a: usize, b: usize| at.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    // Days since 1970-01-01, Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?)
}

/// From `then` to `now`, seconds since the epoch: `just now`, `4m ago`,
/// `3h ago`, `2d ago`.
pub fn ago(then: i64, now: i64) -> String {
    match (now - then).max(0) {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

/// A ledger time as a local clock, `14:05`, with the date before it when
/// it is not `now`'s day: `Dec 7 14:05`. `offset` is local minus UTC in
/// seconds.
pub fn clock(at: &str, now: i64, offset: i64) -> String {
    let Some(t) = secs(at) else {
        return at.into();
    };
    let (t, now) = (t + offset, now + offset);
    let hm = format!(
        "{:02}:{:02}",
        t.rem_euclid(86_400) / 3600,
        t.rem_euclid(3600) / 60
    );
    if t.div_euclid(86_400) == now.div_euclid(86_400) {
        return hm;
    }
    // Hinnant's civil_from_days, for the month and day.
    let z = t.div_euclid(86_400) + 719_468;
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    const MONTHS: [&str; 12] = [
        "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec", "Jan", "Feb",
    ];
    format!("{} {day} {hm}", MONTHS[mp as usize])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ev(kind: &str, payload: Value) -> LaneEvent {
        LaneEvent {
            id: 0,
            kind: kind.into(),
            agent: Some("core-1".into()),
            payload,
            at: "2026-12-08T11:50:00.000Z".into(),
        }
    }

    #[test]
    fn links_as_text() {
        let md = "see [CORE-5093: mint](https://x.y/a) and [o/r#4](https://g/h), [not a link";
        assert_eq!(unlink(md), "see CORE-5093: mint and o/r#4, [not a link");
    }

    #[test]
    fn times() {
        assert_eq!(secs("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(secs("2026-12-08T07:46:35.717Z"), Some(1_796_715_995));
        assert_eq!(secs("2024-02-29T00:00:00.000Z"), Some(1_709_164_800));
        assert_eq!(secs("not a time"), None);
        assert_eq!(ago(100, 130), "just now");
        assert_eq!(ago(0, 4 * 60), "4m ago");
        assert_eq!(ago(0, 3 * 3600 + 5), "3h ago");
        assert_eq!(ago(0, 2 * 86_400), "2d ago");
        let now = secs("2026-12-08T13:00:00.000Z").unwrap();
        assert_eq!(clock("2026-12-08T11:50:00.000Z", now, 3600), "12:50");
        assert_eq!(clock("2026-12-07T11:50:00.000Z", now, 3600), "Dec 7 12:50");
        assert_eq!(clock("2026-01-31T23:30:00.000Z", now, 3600), "Feb 1 00:30");
    }

    #[test]
    fn events_in_words() {
        let finding = |sev: &str| json!({"severity": sev, "title": "t"});
        let events = [
            ev("lane.claimed", json!({})),
            ev(
                "check.finished",
                json!({"check": "review", "outcome": "ran",
                       "findings": [finding("bug"), finding("nit")]}),
            ),
            ev(
                "check.finished",
                json!({"check": "review", "outcome": "ran", "findings": []}),
            ),
            ev(
                "check.finished",
                json!({"check": "smoke", "outcome": "ran", "run": {"exit": 1}}),
            ),
            ev(
                "check.finished",
                json!({"check": "plan_check", "outcome": "skipped"}),
            ),
            ev(
                "lane.handed_off",
                json!({"handoff": {"summary": "built it\nmore", "ready": true}}),
            ),
            ev(
                "attention.recorded",
                json!({"by": "owner", "type": "asked", "note": "which table?"}),
            ),
            ev(
                "gate.denied",
                json!({"gate": "review_complete", "transition": "handoff"}),
            ),
            ev("pr.merged", json!({"pr": "o/r#4"})),
        ];
        let got: Vec<(String, Option<bool>, bool)> = timeline(&events)
            .into_iter()
            .rev()
            .map(|l| (l.text, l.pass, l.check))
            .collect();
        let want = [
            ("claimed by core-1", None, false),
            ("review 1: 1 blocking, 1 other", Some(false), true),
            ("review 2: 0 blocking, 0 other", Some(true), true),
            ("smoke: exit 1", Some(false), true),
            ("plan check skipped", None, true),
            ("handed off (ready): built it", None, false),
            ("owner asked: which table?", None, false),
            ("gate review_complete refused the handoff", None, false),
            ("o/r#4 merged", None, false),
        ];
        let want: Vec<_> = want
            .into_iter()
            .map(|(t, p, c)| (t.to_string(), p, c))
            .collect();
        assert_eq!(got, want);
    }
}
