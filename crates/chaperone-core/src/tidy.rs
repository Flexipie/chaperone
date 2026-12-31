//! On a pipeline with [`PASSES`] the lane holds until each item is settled.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use rusqlite::params;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checks::{BODY_CHARS, Recorded, RunInput, pipeline_of};
use crate::comments::{only_comments, open_brackets};
use crate::ledger::{Actor, Checked, Evidence, Ledger, LedgerError, Payload};
use crate::off_limits;
use crate::pipeline::Pipeline;
use crate::review::{self, Facts, PROMPT_DIFF_BYTES, Planned, TRAILER, cut, fenced};
use crate::runner::Agent;
use crate::work::Mark;

pub const CHECK: &str = "tidy";
const COMMENTS: &str = "tidy_comments";
const DOCS: &str = "tidy_docs";
/// What is added after the last pass is the owner's to read.
pub const PASSES: &str = "tidy_passes";

pub fn runs(pipeline: &Pipeline) -> bool {
    pipeline.checks.contains_key(COMMENTS)
}

pub fn applies(pipeline: &Pipeline) -> bool {
    !pipeline.limits.contains_key(PASSES)
}

pub fn plan(pipeline: &Pipeline) -> Result<[Planned<'_>; 2], String> {
    Ok([
        review::planned(pipeline, COMMENTS, COMMENTS)?,
        review::planned(pipeline, DOCS, DOCS)?,
    ])
}

#[derive(Default)]
pub struct Past {
    pub passes: i64,
    pub docs_at: Option<String>,
    items: Vec<Item>,
    cut: Vec<(String, Item)>,
    seen: BTreeSet<String>,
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
        past.seen.extend(listed::<String>(&payload, "seen")?);
        let commit = made(&payload).unwrap_or_default();
        let cut = listed::<Item>(&payload, "cut")?;
        for i in &cut {
            let text = i.was.lines().map(|l| format!("+ {l}\n")).collect();
            past.seen.remove(&digest(&i.path, text));
        }
        let left = listed::<Item>(&payload, "items")?.into_iter();
        past.items.extend(left.filter(|i| !cut.contains(i)));
        past.cut
            .extend(cut.into_iter().map(|i| (commit.to_string(), i)));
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

pub fn made(p: &Payload) -> Option<&str> {
    p.rest.get("commit").and_then(Value::as_str)
}

pub fn listed<T: DeserializeOwned>(p: &Payload, key: &str) -> Result<Vec<T>, LedgerError> {
    let list = p.rest.get(key).cloned().unwrap_or(json!([]));
    Ok(serde_json::from_value(list).map_err(io::Error::other)?)
}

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

/// The rows on the lane's comments and docs, for the PR body and the merge page. On a pipeline
/// without the passes only the review's findings are, so there may be none.
pub fn page(ledger: &Ledger, work: i64, head: &str) -> Result<Vec<(Mark, String)>, LedgerError> {
    let mut out = Vec::new();
    let mut fixed = 0;
    let past = past(ledger, work)?;
    let passes = pipeline_of(ledger.conn(), work)?.is_none_or(runs);
    for (commit, i) in &past.cut {
        for (n, line) in (i.line..).zip(i.was.lines()) {
            let commit = crate::merge::short(commit);
            let what = format!("cut by the harness in {commit}: {}:{n}: {line}", i.path);
            out.push((Mark::Note, what));
        }
    }
    if let Some(p) = past.newest.map(|n| n.payload) {
        fixed += p.rest.get("fixed").and_then(Value::as_u64).unwrap_or(0);
        for (key, mark) in [("open", Mark::Bad), ("kept", Mark::Note)] {
            for i in listed::<Item>(&p, key)? {
                let why = i
                    .kept
                    .as_deref()
                    .map_or(String::new(), |k| format!(": {k}"));
                let mark = match i.kind.as_str() {
                    _ if key == "kept" || !p.rest.contains_key("cut") => mark,
                    "shorten" => Mark::Note,
                    _ => Mark::Unchecked,
                };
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
        let at = made(&p).or(p.head_sha.as_deref()).unwrap_or_default();
        if at != head || !p.rest.contains_key("open") {
            let after = format!(
                "checked at {}, not the commits after it",
                crate::merge::short(at)
            );
            out.push((Mark::Unchecked, after));
        }
    } else if passes {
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
        (0, true) if passes => out.push((Mark::Ok, "nothing to fix".into())),
        (0, _) => {}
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
    #[serde(default = "one_copy")]
    pub copies: usize,
    #[serde(default)]
    pub trailers: usize,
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

/// `hunk` ends at the line the thread is on (GitHub's diffHunk).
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

pub fn read(dir: &Path, path: &str) -> Option<String> {
    let dir = dir.canonicalize().ok()?;
    let at = dir.join(path).canonicalize().ok()?;
    let inside = at.starts_with(&dir) && at.is_file();
    inside.then(|| std::fs::read_to_string(at).ok()).flatten()
}

/// Elsewhere a formatter may join the lines a comment kept apart, and its check fail.
fn between_statements(path: &str, before: &[&str], below: &str) -> bool {
    if path.ends_with(".py") || path.ends_with(".toml") {
        return open_brackets(path, &before.concat()) == Some(0);
    }
    let mut above = before.iter().rev().map(|l| l.trim());
    let above = above.find(|l| !l.is_empty()).unwrap_or_default();
    let block = above.ends_with('{') && !above.ends_with("=> {") && !above.ends_with("| {");
    let begins = below.is_empty() || below.starts_with("//") || below.ends_with([';', '{', '(']);
    let goes_on = below.starts_with(['.', '?', '&', '|', '+', '-', '*', '/', '=', ':', ')', ']'])
        && !below.starts_with("//")
        || below.starts_with("else");
    let pinned = above.starts_with("//") || above.contains(" // ");
    let ends = above.is_empty() || above.ends_with([';', '}']) || pinned;
    ends && !goes_on || block && begins
}

pub fn uncommented(path: &str, text: &str, cuts: &[&Item]) -> (String, Vec<Item>) {
    let mut cuts = cuts.to_vec();
    cuts.sort_by_key(|i| std::cmp::Reverse(i.line));
    let (mut text, mut made) = (text.to_string(), Vec::new());
    for i in cuts {
        let mut lines: Vec<_> = text.split_inclusive('\n').collect();
        let (from, to) = (i.line.saturating_sub(1) as usize, i.end as usize);
        if from >= to || to > lines.len() {
            continue;
        }
        let last = to == lines.len();
        let above = from.checked_sub(1).map_or("", |n| lines[n].trim());
        let below = lines.get(to).map_or("", |l| l.trim());
        let opens = above.ends_with(['{', '(', '[']);
        let closes = below.starts_with(['}', ')', ']']);
        if opens && closes || !between_statements(path, &lines[..from], below) {
            continue;
        }
        let blank = if !last && below.is_empty() && (above.is_empty() || opens) {
            from..to + 1
        } else if from > 0 && above.is_empty() && (last || closes) {
            from - 1..to
        } else {
            from..to
        };
        lines.drain(blank);
        let left = lines.concat();
        if only_comments(path, &text, &left) {
            text = left;
            made.push(i.clone());
        }
    }
    (text, made)
}

pub fn doubts(ledger: &Ledger, work: i64, dir: &Path) -> Result<String, LedgerError> {
    let newest = past(ledger, work)?.newest.map(|n| n.payload);
    let Some(p) = newest.filter(|p| p.rest.contains_key("cut")) else {
        return Ok(String::new());
    };
    let mut rows = String::new();
    for i in listed::<Item>(&p, "open")? {
        let text = read(dir, &i.path).unwrap_or_default();
        if i.kind != "shorten" && copies(&text, &i.was) > 0 {
            let line = quoted(&text, &i.was, i.line);
            let row = json!({"kind": i.kind, "path": i.path, "line": line, "text": i.was,
                "why": i.why, "now": i.text});
            rows += &format!("{row}\n");
        }
    }
    if rows.is_empty() {
        return Ok(rows);
    }
    Ok(format!(
        "\n## Lines a quick check doubts\n\nA smaller check read this change before you. Each `stale` \
         line below it takes for one the change made false (`now` is what it says is true), each `cut` \
         one for a comment that only restates the code. It is often wrong: read each line, raise the ones \
         that hold as findings of your own (`rule` for a doc, `comment` for a comment), and leave out the \
         rest.\n\n{}",
        fenced("jsonl", &rows)
    ))
}

pub fn unread(facts: &Facts, past: &Past) -> Vec<Block> {
    let diff = review::without(&facts.diff, &facts.skipped);
    let given: BTreeSet<_> = past
        .items
        .iter()
        .map(|i| words(&i.text))
        .filter(|w| !w.is_empty())
        .collect();
    let mut blocks = blocks(review::whole_lines(&diff, PROMPT_DIFF_BYTES));
    blocks.retain(|b| {
        !past.seen.contains(&digest(&b.path, b.text.clone())) && !given.contains(&words(&b.text))
    });
    blocks
}

pub type Apply<'a> = dyn Fn(&[Item]) -> Option<(String, Vec<Item>)> + 'a;

pub struct Held {
    pub path: String,
    pub line: usize,
    pub text: String,
    pub why: String,
}

pub struct Change<'a> {
    pub dir: &'a Path,
    pub facts: &'a Facts,
    pub rules: &'a str,
    pub unread: Option<&'a str>,
    /// The lane's `Tidy-kept` trailers, newest first.
    pub kept: &'a [String],
    /// The same trailers, each with the file on its own commit, where the harness makes the cuts.
    pub held: &'a [Held],
    pub apply: Option<&'a Apply<'a>>,
}

/// `ran`, or `skipped` with `reason` `no_answer` when a session gave none.
#[allow(clippy::too_many_arguments)]
pub fn record(
    ledger: &Ledger,
    actor: &Actor,
    mut input: RunInput,
    [comments, docs]: &[Planned<'_>; 2],
    claude: Option<&Agent>,
    past: Past,
    on: &Change<'_>,
    store: &Evidence,
) -> Checked<Recorded> {
    let Change { dir, facts, .. } = *on;
    let diff = review::without(&facts.diff, &facts.skipped);
    let shown = review::whole_lines(&diff, PROMPT_DIFF_BYTES);
    let mut blocks = unread(facts, &past);
    let added = blocks
        .iter()
        .filter(|b| b.text.lines().all(|l| l.starts_with('+')));
    let added: BTreeSet<_> = added.map(|b| (b.path.clone(), b.line)).collect();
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
        let first = claude.filter(|_| !blocks.is_empty()).map(|claude| {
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
                review::one(comments, claude, dir, asked, &rulings, store, parse)
            })
        });
        let found = claude.zip(on.unread).map(|(claude, unread)| {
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
            review::one(docs, claude, dir, looked, &stale, store, |out| {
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
        seen.extend(blocks.iter().map(|b| digest(&b.path, b.text.clone())));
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
    let given = |i: &Item| {
        let since = whys(on.kept, i).count().saturating_sub(i.trailers);
        let mut since = whys(on.kept, i).take(since);
        let why = since.find(|w| !w.is_empty() && !defers(w));
        why.map(String::from)
    };
    let reason = |i: &Item| {
        // Where the harness makes the cuts, an open item holds no lane and the review rules on it.
        if on.apply.is_none() && i.kind == "stale" && off_limits::names(facts, &i.path) {
            return Some(format!("agents may not edit this file. Now: {}", i.text));
        }
        let names = |h: &&Held| {
            let (lines, was): (Vec<_>, Vec<_>) = (
                h.text.lines().map(str::trim).collect(),
                i.was.lines().collect(),
            );
            let mut at = lines.windows(was.len().max(1)).enumerate();
            let on = |n: usize| (n + 1..=n + was.len()).contains(&h.line);
            h.path == i.path && at.any(|(n, w)| w == was && on(n))
        };
        let mut held = on.held.iter().filter(names).map(|h| &h.why);
        let before = past.cut.iter().map(|(_, c)| c);
        let mut before = before.filter(|c| c.path == i.path && c.was == i.was);
        let why = given(i).or_else(|| before.find_map(given));
        why.or_else(|| held.find(|w| !w.is_empty() && !defers(w)).cloned())
    };
    let ours = |i: &&Item| {
        i.kind == "cut" && added.contains(&(i.path.clone(), i.line)) && reason(i).is_none()
    };
    let cuts: Vec<_> = items.iter().filter(ours).cloned().collect();
    let applied = on.apply.filter(|_| !cuts.is_empty());
    let (commit, done) = applied.and_then(|apply| apply(&cuts)).unzip();
    let done: Vec<Item> = done.unwrap_or_default();
    let (mut open, mut kept, mut fixed) = (Vec::new(), Vec::new(), 0);
    let left = items.iter().filter(|i| !done.contains(i));
    let every = past.items.iter().chain(left);
    let mut every: Vec<_> = every.map(|i| (i, reason(i))).collect();
    // Items with a reason sort last: a gone copy settles one without first.
    every.sort_by_key(|(_, why)| why.is_some());
    let mut settled = BTreeMap::new();
    for (i, why) in every {
        let now = copies(&read(dir, &i.path).unwrap_or_default(), &i.was);
        let gone: &mut BTreeSet<_> = settled.entry((&i.path, &i.was)).or_default();
        if gone.contains(&i.line) || now + gone.len() < i.copies {
            gone.insert(i.line);
            fixed += 1;
        } else if let Some(why) = why {
            let kept_for = Some(cut(&why, BODY_CHARS));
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
    if on.apply.is_some() {
        input.fields.insert("cut".into(), json!(done));
    }
    if let Some(commit) = commit {
        input.fields.insert("commit".into(), json!(commit));
    }
    if !ran {
        input.fields.insert("reason".into(), json!("no_answer"));
    }
    let key = ledger.tree_key(&input, "tidy")?;
    ledger.finish_run(actor, &input, ran, &key)
}

fn words(comment: &str) -> String {
    comment.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn digest(path: &str, text: String) -> String {
    let hash = format!("{:x}", Sha256::digest(format!("{path}\0{text}")));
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
    fn only_whole_comment_lines_are_cut() {
        let cut = |path: &str, text: &str, at: &[(u64, u64)]| {
            let items: Vec<_> = at.iter().map(|at| item("cut", path, *at, "", "")).collect();
            uncommented(path, text, &items.iter().collect::<Vec<_>>()).0
        };
        for (path, text, at, left) in [
            ("a.rs", "a();\n// x\n// y\nb();\n", (2, 3), "a();\nb();\n"),
            ("a.rs", "a();\n\n// x\n\nb();\n", (3, 3), "a();\n\nb();\n"),
            (
                "a.rs",
                "f() {\n    // x\n\n    b();\n}\n",
                (2, 2),
                "f() {\n    b();\n}\n",
            ),
            ("a.rs", "a();\n\n// x\n}\n", (3, 3), "a();\n}\n"),
            (
                "a.py",
                "x = 1\r\n# x\r\ny = 2\r\n",
                (2, 2),
                "x = 1\r\ny = 2\r\n",
            ),
        ] {
            assert_eq!(cut(path, text, &[at]), left, "{text}");
        }
        for (path, text) in [
            ("a.rs", "a();\nb(); // x\nc();\n"),
            ("a.rs", "a();\n/// x\nfn b() {}\n"),
            ("a.rs", "a();\n// SAFETY: x\nb();\n"),
            ("a.py", "a()\n# pylint: disable=x\nb()\n"),
            ("a.ts", "a();\n/// <reference types=\"x\" />\nb();\n"),
            ("a.sh", "a\n# x\nb\n"),
            ("a.rs", "s = \"\n// x\n\";\n"),
            ("a.rs", "f() {\n// x\n}\n"),
            ("a.rs", "A => {\n// x\nb()\n}\n"),
            ("a.rs", "a\n// x\n.b();\n"),
            ("a.rs", "    a,\n// x\n    b,\n"),
            ("a.rs", "    a\n// x\n        && b;\n"),
            ("a.rs", "    a,\n// x\n);\n"),
            ("a.rs", "    S {}\n// x\n);\n"),
            ("a.rs", "let s = S {\n// x\n    a: 1,\n};\n"),
            ("a.rs", "let s = if c {\n// x\n    a\n} else {\n    b\n};\n"),
            ("a.py", "f(a,\n# x\nb)\n"),
            ("a.py", "q = f(a, # 1)\n# x\nb)\n"),
            ("a.py", "q = (a\n# x\n    .b())\n"),
            ("a.py", "q = [a\n# x\n    for a in b]\n"),
            ("a.toml", "a = [\n# x\n1]\n"),
        ] {
            assert_eq!(cut(path, text, &[(2, 2)]), text);
        }
        let both = cut(
            "a.rs",
            "// x\na();\nb(); // y\n// z\nc();\n",
            &[(1, 1), (3, 3), (4, 4)],
        );
        assert_eq!(both, "a();\nb(); // y\nc();\n");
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
