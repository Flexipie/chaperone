//! Cost reviews of the hosted backends a repo can use (#522).

use std::io;
use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::checks::{NON_BLOCKING_SEVERITIES, NOTE_CHARS};
use crate::git::{self, ChangedFile, Failure};
use crate::ledger::{Finding, Ledger, LedgerError};
use crate::merge::short;
use crate::review::{self, cut};
use crate::work::{Mark, Point};

pub struct Backend {
    pub name: &'static str,
    pub title: &'static str,
    package: &'static str,
    folder: &'static str,
    /// POSIX extended syntax.
    usage: &'static str,
}

pub const BACKENDS: [Backend; 1] = [Backend {
    name: "convex",
    title: "Convex",
    package: "convex",
    folder: "convex",
    usage: r#"["'][^"']*(convex|_generated/(api|server))[^"']*["']|(query|queries|mutation|action|subscription)\((api|internal)\."#,
}];

const SOURCES: [&str; 10] = [
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "vue", "svelte",
];
const NOT_RUN: [&str; 4] = [".test.", ".spec.", "__tests__/", "_generated/"];
const LIST_BYTES: usize = 1024 * 1024;

pub fn named(lens: &str) -> Option<&'static Backend> {
    BACKENDS.iter().find(|b| b.name == lens)
}

impl Backend {
    pub fn used(&self, wt: &Path, head: &str, deadline: Instant) -> Result<bool, String> {
        let named = format!("\"{}\"[[:space:]]*:", self.package);
        let args = ["grep", "-lE", "-e", &named, head, "--", "*package.json"];
        Ok(!grep(wt, &args, deadline)?.is_empty())
    }

    pub fn touched(
        &self,
        wt: &Path,
        head: &str,
        files: &[ChangedFile],
        deadline: Instant,
    ) -> Result<bool, String> {
        let source = |p: &&str| {
            let ext = p.rsplit('.').next().unwrap_or_default();
            SOURCES.contains(&ext) && !NOT_RUN.iter().any(|n| p.contains(n))
        };
        let paths = files.iter().map(|f| f.path.as_str()).filter(source);
        let paths: Vec<_> = paths.collect();
        if paths.iter().any(|p| p.split('/').any(|d| d == self.folder)) {
            return Ok(true);
        }
        if paths.is_empty() {
            return Ok(false);
        }
        let args = ["--literal-pathspecs", "grep", "-liE", "-e", self.usage];
        let args = [&args[..], &[head, "--"], &paths].concat();
        Ok(!grep(wt, &args, deadline)?.is_empty())
    }

    /// Not rerun on a fix: a recheck is told this bar instead.
    pub(crate) fn recheck(&self) -> String {
        format!(
            "\n## {0} cost\n\nThe reviewed change touches {0}, and its cost was reviewed too. Hold \
             the fix to the same bar: a function, cron or subscription it adds or alters reads, \
             writes, runs and waits no more than before the fix, unless the finding it answers \
             cannot be fixed without it. A read with no bound, a query more writes wake or a call \
             per row that the fix brings is a `risk`, with the before and after in its body.\n",
            self.title
        )
    }
}

fn grep(wt: &Path, args: &[&str], deadline: Instant) -> Result<Vec<u8>, String> {
    match git::git(Path::new("git"), wt, args, deadline, LIST_BYTES) {
        Ok((out, _)) => Ok(out),
        // Exit 1 with nothing on stderr: no line matches.
        Err(Failure::Other(e)) if e.ends_with(": ") => Ok(Vec::new()),
        Err(Failure::Other(e)) => Err(e),
        Err(Failure::TimedOut) => Err("git grep: timed out".into()),
        Err(Failure::BadRevision) => Err("git grep: a commit this clone lacks".into()),
    }
}

/// Kept in a `lenses` row as `cost`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cost {
    pub documents: Vec<String>,
    pub compared: Vec<Compared>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compared {
    pub function: String,
    pub path: String,
    pub line: Option<u64>,
    pub before: String,
    pub after: String,
    pub result: String,
    pub numbers: String,
}

const RESULTS: [&str; 4] = ["better", "same", "worse", "justified"];
const NUMBERS: [&str; 2] = ["measured", "estimate"];

pub(crate) fn schema() -> Value {
    let word = json!({"type": "string"});
    let mut schema = review::schema();
    schema["required"] = json!(["documents", "compared", "findings"]);
    schema["properties"]["documents"] = json!({"type": "array", "items": word});
    schema["properties"]["compared"] = json!({"type": "array", "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["function", "path", "line", "before", "after", "result", "numbers"],
        "properties": {
            "function": word, "path": word, "line": {"type": ["integer", "null"]},
            "before": word, "after": word,
            "result": {"type": "string", "enum": RESULTS},
            "numbers": {"type": "string", "enum": NUMBERS},
        },
    }});
    schema
}

/// A `worse` row must block: one is raised when no blocking finding names its function.
pub(crate) fn said(lens: &str, output: Value) -> Result<(Vec<Finding>, Cost), String> {
    let Value::Object(mut said) = output else {
        return Err("not a cost answer: not an object".into());
    };
    let mut items = said.remove("findings").unwrap_or_default();
    let mut cost: Cost = serde_json::from_value(Value::Object(said))
        .map_err(|e| format!("not a cost answer: {e}"))?;
    for c in &mut cost.compared {
        if !RESULTS.contains(&c.result.as_str()) || !NUMBERS.contains(&c.numbers.as_str()) {
            return Err(format!("not a cost answer: {} {}", c.result, c.numbers));
        }
        for text in [&mut c.function, &mut c.before, &mut c.after] {
            *text = cut(text, NOTE_CHARS);
        }
        let raised = |f: &Value| {
            let severity = f["severity"].as_str().unwrap_or_default();
            let word = |ch: char| ch.is_alphanumeric() || ch == '_';
            let bare = c.function.split(" (").next().unwrap_or_default();
            let name = bare.rsplit(|ch| !word(ch)).find(|w| !w.is_empty());
            let named = |k: &str| {
                let text = f[k].as_str().unwrap_or_default();
                name.is_some_and(|n| text.split(|ch| !word(ch)).any(|w| w == n))
            };
            (named("title") || named("body")) && !NON_BLOCKING_SEVERITIES.contains(&severity)
        };
        if let Some(items) = items.as_array_mut()
            && c.result == "worse"
            && !items.iter().any(raised)
        {
            items.push(json!({"severity": "risk", "path": c.path, "line": c.line,
                "title": format!("{} costs more than before", c.function),
                "body": format!("Before: {}. After: {}. ({})", c.before, c.after, c.numbers)}));
        }
    }
    Ok((review::findings(lens, json!({"findings": items}))?, cost))
}

/// Shown in the PR body and the lane's page; one line per backend.
pub fn lines(ledger: &Ledger, work: i64) -> Result<Vec<String>, LedgerError> {
    let points = points(ledger, work, None)?;
    Ok(points.into_iter().map(|p| p.text).collect())
}

/// [`lines`] for the merge page, marked for the commit `head` it is about.
pub(crate) fn points(
    ledger: &Ledger,
    work: i64,
    head: Option<&str>,
) -> Result<Vec<Point>, LedgerError> {
    let mut stmt = ledger.conn().prepare(
        "SELECT payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
           AND payload_json->>'check' = 'review' AND payload_json->>'$.producer.kind' = 'harness'
         ORDER BY id DESC",
    )?;
    let rows = stmt.query_map([work], |r| r.get::<_, String>(0))?;
    let mut reviews: Vec<Value> = Vec::new();
    for row in rows {
        reviews.push(serde_json::from_str(&row?).map_err(io::Error::other)?);
    }
    let mut out = Vec::new();
    for b in &BACKENDS {
        let row = |r: &Value| {
            let lenses = r["lenses"].as_array()?;
            lenses.iter().find(|l| l["lens"] == b.name).cloned()
        };
        // A finding has today's status, so only the newest review's commit can read as settled.
        let newest = reviews.first().map(|r| &r["head_sha"]);
        let other = head.is_some_and(|head| newest.is_some_and(|sha| sha != head));
        let mut unread = false;
        let (mut read, mut recheck) = (None, None);
        for r in &reviews {
            if !r["carried_from"].is_null() {
                unread |= r["carried_by"] == "after_review" && r["code_lines_after_review"] != 0;
                continue;
            }
            if !r[review::VERDICT_FROM].is_null() && row(r).is_none() {
                unread |= r[review::AFTER_REVIEW_LINES] != 0;
                continue;
            }
            // A review a fix first called for ran beside the recheck, on the whole change.
            let late = !r["rechecked_from"].is_null();
            if late && row(r).is_none() {
                if read.is_none() {
                    recheck.get_or_insert(r["complete"] == true);
                }
                continue;
            }
            match row(r) {
                Some(row) => _ = read.get_or_insert((r, row)),
                None => unread = true,
            }
            // One with `reviewed_since` was shown only the diff since the review before it.
            if read.is_some() && (late || r["reviewed_since"].is_null()) {
                break;
            }
        }
        let Some((r, row)) = read else {
            continue;
        };
        let findings = ledger.lane_findings(work)?;
        let open = |lens: &str| {
            let of = |key: &str| key.strip_prefix(lens).is_some_and(|k| k.starts_with('-'));
            let own = findings.iter().filter(|f| f.check == "review" && f.blocks);
            own.filter(|f| of(&f.finding_key)).count()
        };
        let (ran, complete) = (row["ran"] == true, r["complete"] == true);
        let (own, raised) = (open(b.name), open("recheck"));
        let said = match ran && !complete {
            true => "not settled, the review did not complete".into(),
            false => shown(&row, own),
        };
        let at = short(r["head_sha"].as_str().unwrap_or_default());
        let mut text = format!("{} cost: {said}, at {at}", b.title);
        text += &match recheck {
            None => String::new(),
            Some(false) => "; the recheck of its fix did not complete".into(),
            Some(true) if raised == 0 => "; its fix was rechecked".into(),
            Some(true) => format!("; the recheck of its fix raised {raised} that still block"),
        };
        if unread {
            text += "; some of the code was not read for cost";
        }
        if other {
            text += "; the newest review is of another commit than this page";
        }
        let settled = !unread && !other && recheck != Some(false) && raised == 0;
        let mark = match (ran && complete, settled) {
            (true, _) if own > 0 => Mark::Bad,
            (true, true) if head.is_some() => Mark::Ok,
            (_, true) if row["skipped"].is_string() && recheck.is_none() => Mark::Note,
            _ => Mark::Unchecked,
        };
        out.push(Point::new(mark, text));
    }
    Ok(out)
}

fn shown(row: &Value, open: usize) -> String {
    if let Some(why) = row["skipped"].as_str() {
        return why.into();
    }
    if row["ran"] != true {
        let why = row["error"].as_str().unwrap_or("no answer");
        return format!("not reviewed: {why}");
    }
    let cost: Cost = serde_json::from_value(row["cost"].clone()).unwrap_or_default();
    let all = &cost.compared;
    let of = |result: &str| all.iter().filter(|c| c.result == result).count();
    let mut out = match (open, of("worse")) {
        (0, 0) => "no worse than before".to_string(),
        (0, n) => format!("{n} worse, none still open"),
        (n, _) => format!("{n} finding(s) still block"),
    };
    let measured = all.iter().filter(|c| c.numbers == "measured").count();
    out += &match all.len() {
        0 => ", nothing with a cost to compare".into(),
        n if n == measured => format!(", {n} compared, all measured"),
        n if measured == 0 => format!(", {n} compared, the numbers are an estimate"),
        n => format!(", {n} compared, {measured} measured and the rest an estimate"),
    };
    let changed = all.iter().filter(|c| c.result != "same").take(5);
    let changed = changed.map(|c| format!("`{}` {}", c.function, c.result));
    let changed = changed.collect::<Vec<_>>().join(", ");
    if !changed.is_empty() {
        out += &format!(" ({changed})");
    }
    if !cost.documents.is_empty() {
        out += &format!(", by {}", cost.documents.join(", "));
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worse_row_with_no_blocking_finding_raises_one() {
        let row = |path: &str| {
            json!({"function": "m:list", "path": path, "line": 3, "before": "20 documents",
                "after": "all", "result": "worse", "numbers": "estimate"})
        };
        let found = |severity: &str, title: &str, path: &str| json!({"severity": severity, "title": title, "body": "b", "path": path, "line": 3});
        let raised = |findings: Value| {
            let out = json!({"documents": [], "compared": [row("convex/a.ts")],
                "findings": findings});
            let (found, _) = said("convex", out).unwrap();
            found.into_iter().map(|f| f.severity).collect::<Vec<_>>()
        };
        assert_eq!(raised(json!([])), ["risk"]);
        for (severity, title, path, want) in [
            ("improvement", "m:list", "convex/a.ts", 2),
            ("blocker", "m:list", "convex/a.ts", 1),
            ("risk", "wakes `m.list` too", "convex/b.ts", 1),
            ("risk", "m:count, not listing", "convex/a.ts", 2),
        ] {
            let all = raised(json!([found(severity, title, path)]));
            assert_eq!(all.len(), want, "{severity} {title}");
        }
    }
}
