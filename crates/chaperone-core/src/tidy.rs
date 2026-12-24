//! `verify`'s tidy step on a pipeline that names the two tidy checks (#483): what it lists
//! holds the lane until it is fixed or kept with a reason (#521).

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use rusqlite::params;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checks::{BODY_CHARS, Recorded, RunInput};
use crate::ledger::{Actor, Checked, Evidence, Ledger, LedgerError, Payload};
use crate::pipeline::Pipeline;
use crate::review::{self, Agents, Facts, PROMPT_DIFF_BYTES, Planned, TRAILER, cut, fenced};
use crate::work::Mark;

pub const CHECK: &str = "tidy";
const COMMENTS: &str = "tidy_comments";
const DOCS: &str = "tidy_docs";
/// The limit on the passes that start sessions; what is added after the last is the owner's to read.
pub const PASSES: &str = "tidy_passes";

pub fn plan(pipeline: &Pipeline) -> Result<Option<[Planned<'_>; 2]>, String> {
    if !pipeline.checks.contains_key(COMMENTS) {
        return Ok(None);
    }
    Ok(Some([
        review::planned(pipeline, COMMENTS, COMMENTS)?,
        review::planned(pipeline, DOCS, DOCS)?,
    ]))
}

/// What the lane's tidy steps so far say, oldest first.
#[derive(Default)]
pub struct Past {
    pub passes: i64,
    /// The commit the docs session last read.
    pub docs_at: Option<String>,
    items: Vec<Item>,
    seen: BTreeSet<String>,
    /// The newest one.
    pub newest: Option<Recorded>,
}

pub fn past(ledger: &Ledger, work: i64) -> Result<Past, LedgerError> {
    let mut stmt = ledger.conn().prepare(
        "SELECT id, at, payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
           AND json_extract(payload_json, '$.check') = ?2 ORDER BY id",
    )?;
    let rows = stmt.query_map(params![work, CHECK], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))
    })?;
    let mut past = Past::default();
    for row in rows {
        let (event_id, at, p) = row?;
        let payload: Payload = serde_json::from_str(&p).map_err(io::Error::other)?;
        let sessions = payload.rest.get("sessions").and_then(Value::as_array);
        let sessions = sessions.map_or(&[][..], Vec::as_slice);
        past.passes += i64::from(!sessions.is_empty());
        if sessions
            .iter()
            .any(|s| s["lens"] == DOCS && s["ran"] == true)
        {
            past.docs_at = payload.head_sha.clone();
        }
        past.items.extend(listed::<Item>(&payload, "items")?);
        past.seen.extend(listed::<String>(&payload, "seen")?);
        past.newest = Some(Recorded {
            event_id,
            work_id: Some(work),
            kind: "check.finished",
            replayed: true,
            at,
            payload,
        });
    }
    Ok(past)
}

/// The list `key` of a tidy step, empty where it has none.
pub fn listed<T: DeserializeOwned>(p: &Payload, key: &str) -> Result<Vec<T>, LedgerError> {
    let list = p.rest.get(key).cloned().unwrap_or(json!([]));
    Ok(serde_json::from_value(list).map_err(io::Error::other)?)
}

/// Whether `reason` puts the work off instead of saying why the finding is wrong.
pub fn defers(reason: &str) -> bool {
    let said = reason.to_lowercase().replace('-', " ");
    let words: Vec<_> = said
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let said = format!(" {} ", words.join(" "));
    let later = [words.first(), words.last()].contains(&Some(&"later"));
    let off = [
        " out of scope ",
        " follow up ",
        " followup ",
        " separate pr ",
        " another pr ",
        " next pr ",
        " later pr ",
        " fix later ",
        " rounds spent ",
        " todo ",
    ];
    later || off.iter().any(|o| said.contains(o))
}

/// The rows on the lane's comments and docs, for the PR body and the merge page: what was
/// fixed, what was kept and why, what is open and what nothing checked.
pub fn page(ledger: &Ledger, work: i64, head: &str) -> Result<Vec<(Mark, String)>, LedgerError> {
    let mut out = Vec::new();
    let mut fixed = 0;
    let past = past(ledger, work)?;
    if let Some(p) = past.newest.map(|n| n.payload) {
        fixed += p.rest.get("fixed").and_then(Value::as_u64).unwrap_or(0);
        for (key, mark) in [("open", Mark::Bad), ("kept", Mark::Note)] {
            for i in listed::<Item>(&p, key)? {
                let why = i
                    .kept
                    .as_deref()
                    .map_or(String::new(), |k| format!(": {k}"));
                out.push((
                    mark,
                    format!("{key}: {} {}:{}{why}", i.kind, i.path, i.line),
                ));
            }
        }
        let unread = listed::<String>(&p, "unread")?;
        if !unread.is_empty() {
            let what = format!(
                "added after the last pass, for you to read: {}",
                unread.join(", ")
            );
            out.push((Mark::Unchecked, what));
        }
        if p.rest.get("diff_cut") == Some(&json!(true)) {
            let cut = "the change was too long to show whole: its end was not checked";
            out.push((Mark::Unchecked, cut.into()));
        }
        if p.rest.get("docs_unread") == Some(&json!(true)) {
            let docs = "what the last commits made false in the docs was not checked";
            out.push((Mark::Unchecked, docs.into()));
        }
        let at = p.head_sha.unwrap_or_default();
        if at != head || !p.rest.contains_key("open") {
            let after = format!(
                "checked at {}, not the commits after it",
                crate::merge::short(&at)
            );
            out.push((Mark::Unchecked, after));
        }
    } else {
        out.push((Mark::Unchecked, "not checked".into()));
    }
    for f in ledger.lane_findings(work)?.iter().filter(|f| f.wording()) {
        let why = f.reason.as_deref().unwrap_or_default();
        match f.outcome.as_deref() {
            Some("fixed") => fixed += 1,
            Some(_) => out.push((Mark::Note, format!("kept: {}: {why}", f.title))),
            None if f.status == "open" => out.push((Mark::Bad, format!("open: {}", f.title))),
            None => out.push((Mark::Note, format!("{}: {}: {why}", f.status, f.title))),
        }
    }
    match (fixed, out.is_empty()) {
        (0, true) => out.push((Mark::Ok, "nothing to fix".into())),
        (0, false) => {}
        (n, _) => out.insert(0, (Mark::Ok, format!("{n} fixed"))),
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// `cut` or `shorten` for a comment, `stale` for a line now false.
    pub kind: String,
    pub path: String,
    pub line: u64,
    pub end: u64,
    /// The shorter comment, or what is true now.
    pub text: String,
    pub why: String,
    pub was: String,
    /// How often the file held `was` when it was listed.
    #[serde(default = "one_copy")]
    pub copies: usize,
    /// How many trailers named its path and line before it was listed.
    #[serde(default)]
    pub trailers: usize,
    /// The lane's reason for keeping it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

fn one_copy() -> usize {
    1
}

#[derive(Debug, PartialEq)]
pub struct Block {
    pub path: String,
    pub line: u64,
    pub end: u64,
    pub text: String,
}

const SLASHES: [&str; 21] = [
    "c", "cc", "cjs", "cpp", "cs", "css", "cts", "dart", "go", "h", "java", "js", "jsx", "kt",
    "mjs", "mts", "php", "rs", "scss", "swift", "ts",
];
const HASHES: [&str; 11] = [
    "bash", "ex", "exs", "py", "rb", "sh", "tf", "toml", "yaml", "yml", "zsh",
];

const BLOCK: (&str, &str) = ("/*", "*/");
const MARKUP: (&str, &str) = ("<!--", "-->");
const DOCSTRING: (&str, &str) = ("\"\"\"", "\"\"\"");

fn marks(path: &str) -> Option<(&'static str, &'static [(&'static str, &'static str)])> {
    let ext = path.rsplit('.').next().unwrap_or_default();
    match ext {
        "tsx" => Some(("//", &[BLOCK])),
        "vue" | "svelte" => Some(("//", &[BLOCK, MARKUP])),
        "sql" | "lua" => Some(("--", &[BLOCK])),
        "html" | "xml" => Some(("<!--", &[MARKUP])),
        _ if SLASHES.contains(&ext) => Some(("//", &[BLOCK])),
        _ if HASHES.contains(&ext) || path.ends_with("file") => Some(("#", &[DOCSTRING])),
        _ => None,
    }
}

/// Whether a review thread on `path`, whose diff ends at the line it is on, is about a doc or a
/// comment.
pub fn on_wording(path: &str, hunk: &str) -> bool {
    let line = hunk.lines().last().unwrap_or_default();
    let line = line.get(1..).unwrap_or_default().trim_start();
    let comment = |(mark, pairs): (&str, &[(&str, &str)])| {
        let opens = pairs.iter().any(|p| line.starts_with(p.0));
        opens || line.starts_with(mark) || pairs.contains(&BLOCK) && line.starts_with("* ")
    };
    is_doc(path) || marks(path).is_some_and(comment)
}

pub fn is_doc(path: &str) -> bool {
    path.starts_with("docs/") || path.ends_with(".md")
}

/// Read by how a line starts, so a string that looks like a comment is listed too.
pub fn blocks(diff: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let mut run: Option<Block> = None;
    let mut open: Option<&str> = None;
    let mut before = "";
    let mut string = false;
    let mut flush = |run: &mut Option<Block>| out.extend(run.take().filter(|b| b.line > 0));
    for (path, line, sign, text) in lines(diff) {
        if sign == '@' || run.as_ref().is_some_and(|b| b.path != path) {
            flush(&mut run);
            (open, before, string) = (None, "", false);
        }
        let Some((mark, pairs)) = marks(path).filter(|_| sign != '@') else {
            continue;
        };
        let text = text.trim();
        let quotes = text.matches(DOCSTRING.0).count() % 2 == 1;
        if string {
            string = !quotes;
            continue;
        }
        let bare = text.trim_start_matches('{').trim_start();
        // The same `"""` ends a string, whose start the diff may not show.
        let def = ["def ", "async def ", "class ", ")"]
            .iter()
            .any(|d| before.starts_with(d));
        let doc = line == 1 || def && before.ends_with(':');
        let starts = |p: &&(&str, &str)| bare.starts_with(p.0) && (**p != DOCSTRING || doc);
        let begins = pairs.iter().find(starts).filter(|_| open.is_none());
        // A `*` line whose opening the diff does not show.
        let inside =
            pairs.contains(&BLOCK) && (text == "*" || text.starts_with("* ") || text == "*/");
        let whole = text.starts_with(mark) && !text.starts_with("#!");
        let comment = open.is_some() || begins.is_some() || inside || whole;
        if !text.is_empty() {
            before = text;
        }
        if begins.is_some() || !comment {
            flush(&mut run);
        }
        let trails = sign == '+' && text.contains(&format!(" {mark} "));
        string = !comment && quotes && pairs.contains(&DOCSTRING) && !text.starts_with(DOCSTRING.0);
        if !comment && !trails {
            continue;
        }
        let b = run.get_or_insert_with(|| Block {
            path: path.into(),
            line: 0,
            end: 0,
            text: String::new(),
        });
        if sign == '+' {
            b.line = if b.line == 0 { line } else { b.line };
            b.end = line;
        }
        b.text += &format!("{sign} {text}\n");
        let rest = begins.map_or(text, |p| &bare[p.0.len()..]);
        let end = open.or(begins.map(|p| p.1)).or(inside.then_some(BLOCK.1));
        let closes = end.is_some_and(|e| rest.contains(e));
        open = open.or(begins.map(|p| p.1)).filter(|_| !closes);
        if closes || !comment {
            flush(&mut run);
        }
    }
    flush(&mut run);
    out
}

fn lines(diff: &str) -> impl Iterator<Item = (&str, u64, char, &str)> {
    let (mut path, mut line, mut hunk) = ("", 0, false);
    diff.lines().filter_map(move |l| {
        if l.starts_with("diff --git ") {
            hunk = false;
        } else if let Some(p) = l.strip_prefix("+++ ").filter(|_| !hunk) {
            path = p.strip_prefix("b/").unwrap_or(p);
        } else if l.starts_with("@@ ") {
            (line, hunk) = (review::hunk_start(l), true);
            return Some((path, line, '@', ""));
        } else if hunk && !l.starts_with(['-', '\\']) {
            line += 1;
            let sign = if l.starts_with('+') { '+' } else { ' ' };
            return Some((path, line - 1, sign, l.get(1..).unwrap_or_default()));
        }
        None
    })
}

fn numbered(diff: &str) -> String {
    let mut new = lines(diff).filter(|l| l.2 != '@');
    let mut hunk = false;
    let mut out = String::new();
    for l in diff.lines() {
        hunk = (hunk || l.starts_with("@@ ")) && !l.starts_with("diff --git ");
        let shown = hunk && !l.starts_with(['-', '\\', '@']);
        if let Some((_, n, ..)) = shown.then(|| new.next()).flatten() {
            out += &n.to_string();
        }
        out += &format!("\t{l}\n");
    }
    out
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ruling {
    id: String,
    why: String,
    verdict: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stale {
    path: String,
    line: u64,
    quote: String,
    now: String,
}

fn schema(name: &str, fields: Value) -> Value {
    let required: Vec<_> = fields
        .as_object()
        .into_iter()
        .flat_map(|f| f.keys())
        .collect();
    json!({"type": "object", "additionalProperties": false, "required": [name],
        "properties": {name: {"type": "array", "items": {"type": "object",
            "additionalProperties": false, "required": required, "properties": fields}}}})
}

fn answer<T: DeserializeOwned>(name: &str, mut out: Value) -> Result<Vec<T>, String> {
    serde_json::from_value(out[name].take()).map_err(|e| format!("not a tidy answer: {e}"))
}

fn ruled(blocks: &[Block], out: Value) -> Result<Vec<Item>, String> {
    let rulings: Vec<Ruling> = answer("comments", out)?;
    if rulings.len() != blocks.len() {
        return Err(format!(
            "{} rulings on {} comments",
            rulings.len(),
            blocks.len()
        ));
    }
    let mut items = Vec::new();
    for (i, (b, r)) in blocks.iter().zip(rulings).enumerate() {
        if r.id != format!("c{}", i + 1) {
            return Err(format!("no ruling on c{}", i + 1));
        }
        if r.verdict != "keep" {
            items.push(item(&r.verdict, &b.path, (b.line, b.end), &r.text, &r.why));
        }
    }
    Ok(items)
}

fn whys<'a>(kept: &'a [String], i: &Item) -> impl Iterator<Item = &'a str> {
    let at = format!("{}:{} ", i.path, i.line);
    kept.iter()
        .filter_map(move |k| k.strip_prefix(&at))
        .map(str::trim)
}

fn item(kind: &str, path: &str, (line, end): (u64, u64), text: &str, why: &str) -> Item {
    Item {
        kind: kind.into(),
        path: path.into(),
        line,
        end,
        text: cut(text, BODY_CHARS),
        why: cut(why, BODY_CHARS),
        was: String::new(),
        copies: 1,
        trailers: 0,
        kept: None,
    }
}

fn read(dir: &Path, path: &str) -> Option<String> {
    let dir = dir.canonicalize().ok()?;
    let at = dir.join(path).canonicalize().ok()?;
    let inside = at.starts_with(&dir) && at.is_file();
    inside.then(|| std::fs::read_to_string(at).ok()).flatten()
}

/// What [`record`] reads of the lane's commit.
pub struct Change<'a> {
    /// Its checkout.
    pub dir: &'a Path,
    pub facts: &'a Facts,
    /// What the repo writes about comments.
    pub rules: &'a str,
    /// The diff the docs session has not read; none when there is nothing for it.
    pub unread: Option<&'a str>,
    /// The lane's `Tidy-kept` trailers, newest first, each `<path>:<line> <why>`.
    pub kept: &'a [String],
}

/// The sessions of one pass, none without `agents`, on the comments no pass ruled on and the diff
/// the docs session has not read; then where each item of every pass stands on the commit. `ran`,
/// or `skipped` with `reason` `no_answer` when a session gave none.
#[allow(clippy::too_many_arguments)]
pub fn record(
    ledger: &Ledger,
    actor: &Actor,
    mut input: RunInput,
    [comments, docs]: &[Planned<'_>; 2],
    agents: Option<&Agents<'_>>,
    past: Past,
    on: &Change<'_>,
    store: &Evidence,
) -> Checked<Recorded> {
    let Change { dir, facts, .. } = *on;
    let diff = review::without(&facts.diff, &facts.skipped);
    let shown = review::whole_lines(&diff, PROMPT_DIFF_BYTES);
    // The harness's own words for a comment need no second ruling.
    let given: BTreeSet<_> = past
        .items
        .iter()
        .map(|i| words(&i.text))
        .filter(|w| !w.is_empty())
        .collect();
    let mut blocks = blocks(shown);
    blocks.retain(|b| !past.seen.contains(&digest(b)) && !given.contains(&words(&b.text)));
    let paths: BTreeSet<_> = blocks.iter().map(|b| b.path.as_str()).collect();
    let others = facts.files.iter().map(|f| f.path.clone());
    let others: Vec<_> = others.filter(|p| !paths.contains(p.as_str())).collect();
    let section = |diff: &str| {
        let diff = fenced(
            "diff",
            &numbered(review::whole_lines(diff, PROMPT_DIFF_BYTES)),
        );
        format!("## The diff\n\n{diff}\n{TRAILER}")
    };
    let word = json!({"type": "string"});
    let (ruled, found) = std::thread::scope(|s| {
        let first = agents.filter(|_| !blocks.is_empty()).map(|agents| {
            let listed: String = blocks
                .iter()
                .enumerate()
                .map(|(i, b)| format!("c{} {}:{}-{}\n{}", i + 1, b.path, b.line, b.end, b.text))
                .collect();
            let rules = match on.rules.is_empty() {
                true => "Nothing.\n".into(),
                false => fenced("", on.rules),
            };
            let asked = format!(
                "{}\n\n## What the repo writes about comments\n\n{rules}\n## The comments\n\n{}\n{}",
                comments.check.text,
                fenced("", &listed),
                section(&review::without(shown, &others))
            );
            let rulings = schema(
                "comments",
                json!({"id": word, "why": word, "text": word,
                    "verdict": {"type": "string", "enum": ["cut", "shorten", "keep"]}}),
            );
            let blocks = &blocks;
            s.spawn(move || {
                let parse = |out| ruled(blocks, out);
                review::one(comments, agents, dir, asked, &rulings, store, parse)
            })
        });
        let found = agents.zip(on.unread).map(|(agents, unread)| {
            let looked = format!(
                "{}\n\n## What the change is for\n\n{}\n{}",
                docs.check.text,
                fenced("", &facts.goal),
                section(&review::without(unread, &facts.skipped))
            );
            let stale = schema(
                "lines",
                json!({"path": word, "line": {"type": "integer"}, "quote": word, "now": word}),
            );
            review::one(docs, agents, dir, looked, &stale, store, |out| {
                let found: Vec<Stale> = answer("lines", out)?;
                let one = |s: Stale| item("stale", &s.path, (s.line, s.line), &s.now, &s.quote);
                Ok(found.into_iter().map(one).collect())
            })
        });
        let panicked = |_| Err(io::Error::other("a tidy session panicked"));
        (first.map(|t| t.join().unwrap_or_else(panicked)), found)
    });
    let docs_ran = matches!(&found, Some(Ok(s)) if s.outcome.is_ok());
    let mut seen = Vec::new();
    if matches!(&ruled, Some(Ok(s)) if s.outcome.is_ok()) {
        seen.extend(blocks.iter().map(digest));
        blocks.clear();
    }
    let sessions = [ruled.transpose()?, found.transpose()?];
    let (mut items, mut rows, mut ran) = (Vec::new(), Vec::new(), true);
    for s in sessions.into_iter().flatten() {
        if let Err(r) = review::usage(ledger, actor, input.work, CHECK, &s)? {
            return Ok(Err(r));
        }
        rows.push(s.row());
        ran &= s.outcome.is_ok();
        items.extend(s.outcome.unwrap_or_default());
    }
    items.retain_mut(|i: &mut Item| {
        let text = read(dir, &i.path).unwrap_or_default();
        if i.kind == "stale" {
            i.line = quoted(&text, &i.why, i.line);
            i.end = i.line;
        }
        let from = usize::try_from(i.line)
            .unwrap_or_default()
            .saturating_sub(1);
        let n = usize::try_from(i.end - i.line).unwrap_or_default() + 1;
        i.was = joined(text.lines().skip(from).take(n));
        i.copies = copies(&text, &i.was);
        i.trailers = whys(on.kept, i).count();
        let told = |p: &Item| p.path == i.path && p.was == i.was;
        !i.was.is_empty() && !past.items.iter().any(told)
    });
    let (mut open, mut kept, mut fixed) = (Vec::new(), Vec::new(), 0);
    for i in past.items.iter().chain(&items) {
        let since = whys(on.kept, i).count().saturating_sub(i.trailers);
        let mut since = whys(on.kept, i).take(since);
        let why = since.find(|w| !w.is_empty() && !defers(w));
        if copies(&read(dir, &i.path).unwrap_or_default(), &i.was) < i.copies {
            fixed += 1;
        } else if let Some(why) = why {
            let kept_for = Some(cut(why, BODY_CHARS));
            kept.push(Item {
                kept: kept_for,
                ..i.clone()
            });
        } else {
            open.push(i.clone());
        }
    }
    let unread = blocks.iter().map(|b| format!("{}:{}", b.path, b.line));
    input.fields.extend([
        ("items".into(), json!(items)),
        ("open".into(), json!(open)),
        ("kept".into(), json!(kept)),
        ("fixed".into(), json!(fixed)),
        ("comments_seen".into(), json!(seen.len())),
        ("seen".into(), json!(seen)),
        ("unread".into(), json!(unread.collect::<Vec<_>>())),
        (
            "docs_unread".into(),
            json!(on.unread.is_some() && !docs_ran),
        ),
        ("sessions".into(), json!(rows)),
        ("diff_cut".into(), json!(shown.len() < diff.len())),
    ]);
    if !ran {
        input.fields.insert("reason".into(), json!("no_answer"));
    }
    let key = ledger.tree_key(&input, "tidy")?;
    ledger.finish_run(actor, &input, ran, &key)
}

fn words(comment: &str) -> String {
    comment.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn digest(b: &Block) -> String {
    let hash = format!("{:x}", Sha256::digest(format!("{}\0{}", b.path, b.text)));
    hash[..12].into()
}

/// `line`, or the line nearest to it that holds `quote`'s first line.
fn quoted(text: &str, quote: &str, line: u64) -> u64 {
    let quote = quote.trim().lines().next().unwrap_or_default();
    let at = (1..).zip(text.lines());
    at.filter(|(_, l)| !quote.is_empty() && l.contains(quote))
        .map(|(n, _)| n)
        .min_by_key(|n: &u64| n.abs_diff(line))
        .unwrap_or(line)
}

fn joined<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    lines.map(str::trim).collect::<Vec<_>>().join("\n")
}

/// How often `text` holds the whole lines `was`.
fn copies(text: &str, was: &str) -> usize {
    let (lines, was): (Vec<_>, Vec<_>) =
        (text.lines().map(str::trim).collect(), was.lines().collect());
    lines
        .windows(was.len().max(1))
        .filter(|w| *w == was)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_is_its_added_lines() {
        let diff = "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1,6 +1,12 @@\n\
            \x20// was here\n+const a = 1; // trails\n+// one\n+// two\n const b = 2;\n\
            +/**\n+ * doc\n+ */\n+/** next */\n /**\n  * old\n+ * new\n  */\n\
            -// gone\n+const url = \"https://x\";\n\
            diff --git a/b.py b/b.py\n--- a/b.py\n+++ b/b.py\n@@ -8 +8,4 @@\n def f():\n\
            +    \"\"\"Doc\n+    more.\n+    \"\"\"\n\
            diff --git a/c.md b/c.md\n--- a/c.md\n+++ b/c.md\n@@ -0,0 +1 @@\n+# Title\n";
        let got: Vec<_> = blocks(diff)
            .into_iter()
            .map(|b| (b.path, b.line, b.end))
            .collect();
        let want = [
            ("a.ts", 2, 2),
            ("a.ts", 3, 4),
            ("a.ts", 6, 8),
            ("a.ts", 9, 9),
            ("a.ts", 12, 12),
            ("b.py", 9, 11),
        ];
        assert_eq!(got, want.map(|(p, a, b)| (p.to_string(), a, b)));
        assert!(numbered(diff).contains("\n12\t+ * new\n13\t  */\n\t-// gone\n14\t+const url"));
    }

    #[test]
    fn markup_comments_are_listed_and_a_strings_end_opens_none() {
        let diff = "diff --git a/S.tsx b/S.tsx\n--- a/S.tsx\n+++ b/S.tsx\n@@ -0,0 +1,5 @@\n\
            +      {/* Header */}\n+      <View />\n+      {/* a\n+          b */}\n+      <Text />\n\
            diff --git a/P.vue b/P.vue\n--- a/P.vue\n+++ b/P.vue\n@@ -0,0 +1,4 @@\n\
            +  <!-- a\n+  b -->\n+  <p />\n+  // c\n\
            diff --git a/q.py b/q.py\n--- a/q.py\n+++ b/q.py\n@@ -0,0 +1,8 @@\n+\"\"\"Module.\"\"\"\n\
            +SQL = \"\"\"\n+SELECT 1\n+\"\"\"\n+# one\n+x = f()\n+# two\n+y = g()\n\
            diff --git a/r.py b/r.py\n--- a/r.py\n+++ b/r.py\n@@ -0,0 +2,5 @@\n+P = \"\"\"\n\
            +class A:\n+\"\"\"\n+# one\n+x = f()\n@@ -20,0 +30,4 @@\n+Answer this:\n+\"\"\"\n\
            +# two\n+y = g()\n";
        let got: Vec<_> = blocks(diff).iter().map(|b| (b.line, b.end)).collect();
        assert_eq!(
            got,
            [
                (1, 1),
                (3, 4),
                (1, 2),
                (4, 4),
                (1, 1),
                (5, 5),
                (7, 7),
                (5, 5),
                (32, 32)
            ]
        );
    }

    #[test]
    fn a_stale_line_is_where_its_quote_is() {
        let text = "a\n\n  the rule\nb\nthe rule\n";
        assert_eq!(quoted(text, "the rule", 2), 3);
        assert_eq!(quoted(text, "the rule", 5), 5);
        assert_eq!(quoted(text, "not there", 4), 4);
        assert_eq!(quoted(text, "", 4), 4);
    }

    #[test]
    fn every_comment_needs_its_ruling() {
        let block = |line| Block {
            path: "a.rs".into(),
            line,
            end: line,
            text: "+ // x\n".into(),
        };
        let blocks = [block(1), block(5)];
        let rule =
            |id: &str, verdict: &str| json!({"id": id, "why": "w", "verdict": verdict, "text": ""});
        let said = |r: Value| ruled(&blocks, json!({"comments": r}));
        let got = said(json!([rule("c1", "keep"), rule("c2", "cut")])).unwrap();
        assert_eq!(
            (got.len(), got[0].line, got[0].kind.as_str()),
            (1, 5, "cut")
        );
        assert!(said(json!([rule("c1", "keep")])).is_err());
        assert!(said(json!([rule("c1", "keep"), rule("c3", "cut")])).is_err());
    }

    #[test]
    fn a_deferral_is_no_reason() {
        for why in [
            "later",
            "Fix in a follow-up",
            "out of scope here",
            "todo",
            "will do later.",
        ] {
            assert!(defers(why), "{why}");
        }
        for why in [
            "a later call reads it",
            "the vendor's scope rule",
            "it is still true",
        ] {
            assert!(!defers(why), "{why}");
        }
    }
}
