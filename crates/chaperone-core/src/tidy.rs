//! `verify`'s first step on a pipeline that names the two tidy checks (#483). No gate reads it.

use std::io;
use std::path::Path;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::checks::{BODY_CHARS, Recorded, RunInput};
use crate::ledger::{Actor, Checked, Evidence, Ledger, LedgerError, Payload};
use crate::pipeline::Pipeline;
use crate::review::{self, Agents, Facts, PROMPT_DIFF_BYTES, Planned, TRAILER, cut, fenced};

pub const CHECK: &str = "tidy";
const COMMENTS: &str = "tidy_comments";
const DOCS: &str = "tidy_docs";

pub fn plan(pipeline: &Pipeline) -> Result<Option<[Planned<'_>; 2]>, String> {
    if !pipeline.checks.contains_key(COMMENTS) {
        return Ok(None);
    }
    Ok(Some([
        review::planned(pipeline, COMMENTS, COMMENTS)?,
        review::planned(pipeline, DOCS, DOCS)?,
    ]))
}

pub fn due(ledger: &Ledger, input: &RunInput) -> Result<bool, LedgerError> {
    Ok(ledger.conn().query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
           AND json_extract(payload_json, '$.producer.kind') = 'harness'
           AND (json_extract(payload_json, '$.check') = 'review'
               AND json_extract(payload_json, '$.complete') = 1
             OR json_extract(payload_json, '$.check') = ?2
               AND (json_array_length(payload_json, '$.items') > 0
                 OR json_extract(payload_json, '$.outcome') = 'ran'
                   AND json_extract(payload_json, '$.tree') = ?3)))",
        params![input.work, CHECK, input.tree],
        |r| r.get(0),
    )?)
}

pub fn newest(ledger: &Ledger, work: i64) -> Result<Option<(Payload, Vec<Item>)>, LedgerError> {
    let p: Option<String> = ledger
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
               AND json_extract(payload_json, '$.check') = ?2
             ORDER BY json_array_length(payload_json, '$.items') > 0 DESC, id DESC LIMIT 1",
            params![work, CHECK],
            |r| r.get(0),
        )
        .optional()?;
    let Some(p) = p else { return Ok(None) };
    let p: Payload = serde_json::from_str(&p).map_err(io::Error::other)?;
    let items = p.rest.get("items").cloned().unwrap_or_default();
    let items = serde_json::from_value(items).map_err(io::Error::other)?;
    Ok(Some((p, items)))
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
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

fn item(kind: &str, path: &str, (line, end): (u64, u64), text: &str, why: &str) -> Item {
    Item {
        kind: kind.into(),
        path: path.into(),
        line,
        end,
        text: cut(text, BODY_CHARS),
        why: cut(why, BODY_CHARS),
        was: String::new(),
    }
}

fn read(dir: &Path, path: &str) -> Option<String> {
    let dir = dir.canonicalize().ok()?;
    let at = dir.join(path).canonicalize().ok()?;
    let inside = at.starts_with(&dir) && at.is_file();
    inside.then(|| std::fs::read_to_string(at).ok()).flatten()
}

/// `ran`, or `skipped` with `reason` `no_answer` when either session gave none.
#[allow(clippy::too_many_arguments)]
pub fn record(
    ledger: &Ledger,
    actor: &Actor,
    mut input: RunInput,
    [comments, docs]: &[Planned<'_>; 2],
    agents: &Agents<'_>,
    dir: &Path,
    facts: &Facts,
    rules: &str,
    store: &Evidence,
) -> Checked<Recorded> {
    let diff = review::without(&facts.diff, &facts.skipped);
    let shown = review::whole_lines(&diff, PROMPT_DIFF_BYTES);
    let blocks = blocks(shown);
    let diff_section = format!(
        "## The diff\n\n{}\n{TRAILER}",
        fenced("diff", &numbered(shown))
    );
    let listed: String = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| format!("c{} {}:{}-{}\n{}", i + 1, b.path, b.line, b.end, b.text))
        .collect();
    let rules = match rules.is_empty() {
        true => "Nothing.\n".into(),
        false => fenced("", rules),
    };
    let asked = format!(
        "{}\n\n## What the repo writes about comments\n\n{rules}\n## The comments\n\n{}\n{diff_section}",
        comments.check.text,
        fenced("", &listed)
    );
    let word = json!({"type": "string"});
    let rulings = schema(
        "comments",
        json!({"id": word, "why": word, "text": word,
            "verdict": {"type": "string", "enum": ["cut", "shorten", "keep"]}}),
    );
    let stale = schema(
        "lines",
        json!({"path": word, "line": {"type": "integer"}, "quote": word, "now": word}),
    );
    let looked = format!(
        "{}\n\n## What the change is for\n\n{}\n{diff_section}",
        docs.check.text,
        fenced("", &facts.goal)
    );
    let (ruled, found) = std::thread::scope(|s| {
        let first = (!blocks.is_empty()).then(|| {
            s.spawn(|| {
                let parse = |out| ruled(&blocks, out);
                review::one(comments, agents, dir, asked, &rulings, store, parse)
            })
        });
        let found = review::one(docs, agents, dir, looked, &stale, store, |out| {
            let found: Vec<Stale> = answer("lines", out)?;
            let one = |s: Stale| item("stale", &s.path, (s.line, s.line), &s.now, &s.quote);
            Ok(found.into_iter().map(one).collect())
        });
        let panicked = |_| Err(io::Error::other("a tidy session panicked"));
        (first.map(|t| t.join().unwrap_or_else(panicked)), found)
    });
    let sessions = [ruled.transpose()?, Some(found?)];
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
        !i.was.is_empty()
    });
    input.fields.extend([
        ("items".into(), json!(items)),
        ("comments_seen".into(), json!(blocks.len())),
        ("sessions".into(), json!(rows)),
        ("diff_cut".into(), json!(shown.len() < diff.len())),
    ]);
    if !ran {
        input.fields.insert("reason".into(), json!("no_answer"));
    }
    let key = ledger.tree_key(&input, "tidy")?;
    ledger.finish_run(actor, &input, ran, &key)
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

pub fn unchanged(wt: &Path, items: Vec<Item>) -> Vec<Item> {
    let stands = |i: &Item| {
        let text = joined(read(wt, &i.path).unwrap_or_default().lines());
        format!("\n{text}\n").contains(&format!("\n{}\n", i.was))
    };
    items.into_iter().filter(stands).collect()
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
}
