//! The cost reviews Chaperone ships, one per hosted backend a repo can use (#522): which the
//! repo uses, which changed files touch it, the review's answer and the line that shows it.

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

pub struct Backend {
    /// The lens; the pipeline's check for it is `review_<name>`.
    pub name: &'static str,
    pub title: &'static str,
    /// The npm package whose dependents use it.
    package: &'static str,
    /// The folder its functions live in.
    folder: &'static str,
    /// What a line of a file that uses it matches (POSIX extended).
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
    /// Whether the commit `head` of the repo at `wt` uses it.
    pub fn used(&self, wt: &Path, head: &str, deadline: Instant) -> Result<bool, String> {
        let named = format!("\"{}\"[[:space:]]*:", self.package);
        let args = ["grep", "-lE", "-e", &named, head, "--", "*package.json"];
        Ok(!grep(wt, &args, deadline)?.is_empty())
    }

    /// Whether `files`, changed at `head`, hold one of its functions or a use of one.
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

    /// What a recheck of a fix is told, since this review does not run again.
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

/// What the review found, kept in its `lenses` row as `cost`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cost {
    /// The repo's own documents it followed.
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
    /// One of [`RESULTS`].
    pub result: String,
    /// One of [`NUMBERS`].
    pub numbers: String,
}

const RESULTS: [&str; 4] = ["better", "same", "worse", "justified"];
const NUMBERS: [&str; 2] = ["measured", "estimate"];

/// [`review::schema`] with [`Cost`]'s fields.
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

/// The answer's findings and [`Cost`]. A `worse` row blocks: with no blocking finding on its
/// file or that names its function, one is raised from it.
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
            (f["path"] == c.path || named("title") || named("body"))
                && !NON_BLOCKING_SEVERITIES.contains(&severity)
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

/// One line for each backend whose cost a review of lane `work` read or found not needed, as
/// the PR body and the lane's page show it.
pub fn lines(ledger: &Ledger, work: i64) -> Result<Vec<String>, LedgerError> {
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
        let mut since = "";
        for r in &reviews {
            if r["carried_by"] == "after_review" && r["code_lines_after_review"] != 0 {
                since = "; the code after it was not reviewed for cost";
            }
            if !r["carried_from"].is_null() {
                continue;
            }
            let Some(row) = row(r) else {
                if !r["rechecked_from"].is_null() && since.is_empty() {
                    since = "; its fix was rechecked";
                }
                continue;
            };
            let open = ledger.lane_findings(work)?.into_iter().filter(|f| {
                f.check == "review"
                    && f.blocks
                    && f.finding_key.starts_with(&format!("{}-", b.name))
            });
            let said = shown(&row, open.count());
            let head = short(r["head_sha"].as_str().unwrap_or_default());
            out.push(format!("{} cost: {said}, at {head}{since}", b.title));
            break;
        }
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
        let found = |severity: &str| {
            json!({"severity": severity, "title": "t", "body": "b", "path": "convex/a.ts",
                "line": 3})
        };
        let caller = |body: &str| {
            json!({"severity": "risk", "title": "t", "body": body, "path": "convex/b.ts",
                "line": 1})
        };
        let raised = |findings: Value| {
            let out = json!({"documents": [], "compared": [row("convex/a.ts")],
                "findings": findings});
            let (found, _) = said("convex", out).unwrap();
            found.into_iter().map(|f| f.severity).collect::<Vec<_>>()
        };
        assert_eq!(raised(json!([])), ["risk"]);
        assert_eq!(
            raised(json!([found("improvement")])),
            ["improvement", "risk"]
        );
        assert_eq!(raised(json!([found("blocker")])), ["blocker"]);
        assert_eq!(raised(json!([caller("wakes `m.list` too")])), ["risk"]);
        assert_eq!(raised(json!([caller("listing")])), ["risk", "risk"]);
    }
}
