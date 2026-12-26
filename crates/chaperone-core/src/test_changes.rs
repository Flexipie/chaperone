//! What a commit's patch does to the tests it already had: a removed test,
//! a removed or changed assertion, a new skip. Rust, and TypeScript or
//! JavaScript under vitest, jest or alike, read by line and indentation as
//! their formatters lay code out; no git, no I/O.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;

use serde::Serialize;

/// The files [`scan`] reads, as git pathspecs.
pub const SOURCES: [&str; 9] = [
    "*.rs", "*.ts", "*.tsx", "*.mts", "*.cts", "*.js", "*.jsx", "*.mjs", "*.cjs",
];

/// One change to a test that needs a reason.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct TestChange {
    pub path: String,
    /// In the base's file; in the commit's for a `skip_added`.
    pub line: Option<u64>,
    /// `test_removed`, `assertion_removed`, `assertion_changed`,
    /// `skip_added` or `snapshot_changed` (which [`scan`] never gives).
    pub kind: &'static str,
    /// The function or the test's title (a skipped group's) it is in, when the patch shows it.
    pub name: Option<String>,
}

/// Changed lines with more unchanged lines than this between them are in
/// two hunks, as in git's default diff.
const HUNK_GAP: usize = 6;

struct Line<'a> {
    path: &'a str,
    /// ` `, `-` or `+`.
    sign: char,
    text: &'a str,
    old: u64,
    new: u64,
    /// The patch's own hunk: lines of two are not next to each other.
    section: usize,
    hunk: usize,
}

struct Func<'a> {
    path: &'a str,
    name: &'a str,
    indent: usize,
    test: bool,
    head: usize,
}

struct Assertion {
    func: Option<usize>,
    head: usize,
    /// Its indentation within its function: one wrapped in a branch is not the same.
    depth: usize,
    text: String,
    /// Some line of it changed.
    touched: bool,
}

struct Skip<'a> {
    func: Option<usize>,
    name: Option<&'a str>,
    at: usize,
}

#[derive(Default)]
struct Side<'a> {
    funcs: Vec<Func<'a>>,
    assertions: Vec<Assertion>,
    skips: Vec<Skip<'a>>,
}

/// The test changes in `patch`, a `git diff` of [`SOURCES`] with no renames
/// and a context wide enough to show the function a change is in. An
/// assertion counts anywhere in a file, as a helper's is a test's too. A
/// function removed here and added by the same name there has moved: only
/// what it asserted and no longer does is a change.
pub fn scan(patch: &str) -> Vec<TestChange> {
    let lines = parse(patch);
    let (old, new) = (side(&lines, '-'), side(&lines, '+'));
    let moved = matched(&lines, &old, &new);
    let mut found = Vec::new();
    let mut add = |kind, at: usize, name: Option<&str>| {
        let l = &lines[at];
        found.push(TestChange {
            path: l.path.into(),
            line: Some(if l.sign == '+' { l.new } else { l.old }),
            kind,
            name: name.filter(|n| !n.is_empty()).map(Into::into),
        });
    };
    let gone = |f: usize| old.funcs[f].test && moved[f].is_none();
    for (i, f) in old.funcs.iter().enumerate() {
        if gone(i) {
            add("test_removed", f.head, Some(f.name));
        }
    }

    let kept: BTreeSet<_> = new.assertions.iter().map(|a| a.head).collect();
    let mut in_place = BTreeSet::new();
    for (side, a) in [&new, &old]
        .into_iter()
        .flat_map(|s| s.assertions.iter().map(move |a| (s, a)))
    {
        if lines[a.head].sign == ' '
            && a.touched
            && kept.contains(&a.head)
            && in_place.insert(a.head)
        {
            let name = a.func.map(|f| side.funcs[f].name);
            add("assertion_changed", a.head, name);
        }
    }
    let mut added: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    let mut hunks: BTreeMap<usize, usize> = BTreeMap::new();
    for a in new.assertions.iter().filter(|a| lines[a.head].sign == '+') {
        let hunk = lines[a.head].hunk;
        *hunks.entry(hunk).or_default() += 1;
        let key = (a.func, a.depth, a.text.as_str());
        added.entry(key).or_default().push(hunk);
    }
    let mut removed = Vec::new();
    // One on a line the commit kept, but in a comment now, is gone too.
    for a in old.assertions.iter().filter(|a| !kept.contains(&a.head)) {
        if a.func.is_some_and(gone) {
            continue;
        }
        let to = a.func.and_then(|f| moved[f]);
        let same = to.and_then(|to| added.get_mut(&(Some(to), a.depth, a.text.as_str())));
        match same.and_then(Vec::pop) {
            Some(hunk) => *hunks.entry(hunk).or_default() -= 1,
            None => removed.push(a),
        }
    }
    for a in removed {
        let kind = match hunks.get(&lines[a.head].hunk) {
            Some(1..) => "assertion_changed",
            _ => "assertion_removed",
        };
        add(kind, a.head, a.func.map(|f| old.funcs[f].name));
    }

    let mut had: Vec<_> = (old.skips.iter())
        .filter(|s| lines[s.at].sign == '-')
        .map(|s| {
            let to = s.func.and_then(|f| moved[f]);
            let path = to.map_or(lines[s.at].path, |to| new.funcs[to].path);
            (to, path, s.name)
        })
        .collect();
    for s in new.skips.iter().filter(|s| lines[s.at].sign == '+') {
        match had
            .iter()
            .position(|h| *h == (s.func, lines[s.at].path, s.name))
        {
            Some(i) => drop(had.swap_remove(i)),
            None => add("skip_added", s.at, s.name),
        }
    }
    found.sort();
    found
}

/// Whether `patch`, one of whole files with no renames, changes the test a
/// runner names `name` (its path ends in the function or the title), None
/// when no file of [`SOURCES`] in it has that test. A line of a helper in
/// the test's file (in Rust, its `#[cfg(test)]` module) is a change to it;
/// one of another test is not.
pub fn edited(patch: &str, name: &str) -> Option<bool> {
    let lines = parse(patch);
    let (old, new) = (side(&lines, '-'), side(&lines, '+'));
    let named = |f: &Func| {
        let before = name.strip_suffix(f.name).filter(|_| !f.name.is_empty());
        before.is_some_and(|b| !b.ends_with(ident))
    };
    let source = |f: &Func| SOURCES.iter().any(|g| f.path.ends_with(&g[1..]));
    let mut found = (new.funcs.iter())
        .filter(|f| f.test && source(f) && named(f))
        .peekable();
    found.peek()?;
    let spans = |side: &Side, sign, path: &str| -> Vec<_> {
        let tests = side.funcs.iter().filter(|f| f.test && f.path == path);
        tests.map(|f| (named(f), span(&lines, f, sign))).collect()
    };
    Some(found.any(|f| {
        let from = module(&lines, f);
        [('-', &old), ('+', &new)].into_iter().any(|(sign, side)| {
            let spans = spans(side, sign, f.path);
            let within = |at, own| spans.iter().any(|(n, s)| *n == own && s.contains(&at));
            lines.iter().enumerate().any(|(at, l)| {
                l.sign == sign
                    && l.path == f.path
                    && l.text.contains(char::is_alphanumeric)
                    && (within(at, true) || (at >= from && !within(at, false)))
            })
        })
    }))
}

/// The lines of `f` on its side of the patch, from its attributes and
/// comments to the line that closes it.
fn span(lines: &[Line], f: &Func, sign: char) -> RangeInclusive<usize> {
    let shown = |at: &usize| [' ', sign].contains(&lines[*at].sign);
    let start = (0..f.head).rev().filter(shown).take_while(|at| {
        let text = lines[*at].text.trim();
        lines[*at].path == f.path && !text.is_empty() && !text.ends_with(['{', '}', ';'])
    });
    let start = start.last().unwrap_or(f.head);
    if lines[f.head].text.trim_end().ends_with(['}', ';']) {
        return start..=f.head;
    }
    let mut after = (f.head + 1..lines.len()).filter(shown);
    let end = after.find(|at| {
        let text = lines[*at].text.trim_start();
        lines[*at].text.len() - text.len() <= f.indent && text.starts_with(['}', ')'])
    });
    start..=end.unwrap_or(f.head)
}

/// Where the `#[cfg(test)]` module `f` is in starts, else 0: its whole file.
fn module(lines: &[Line], f: &Func) -> usize {
    let mut above = (0..f.head)
        .rev()
        .filter(|at| lines[*at].sign != '-' && lines[*at].path == f.path)
        .peekable();
    while let Some(at) = above.next() {
        let opens = lines[at].text.starts_with("mod ") && lines[at].text.ends_with('{');
        if opens
            && above
                .peek()
                .is_some_and(|up| lines[*up].text == "#[cfg(test)]")
        {
            return at;
        }
    }
    0
}

/// Where each of `old`'s functions is in `new`: the same line when the
/// commit kept it, else one it added by that name, in the same file first.
/// None for a test that is no test there.
fn matched(lines: &[Line], old: &Side, new: &Side) -> Vec<Option<usize>> {
    let mut kept = BTreeMap::new();
    let mut added: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (i, f) in new.funcs.iter().enumerate() {
        match lines[f.head].sign {
            ' ' => drop(kept.insert(f.head, i)),
            _ => added.entry(f.name).or_default().push(i),
        }
    }
    let mut moved = vec![None; old.funcs.len()];
    for same_file in [true, false] {
        for (i, f) in old.funcs.iter().enumerate() {
            let fits = |to: usize| new.funcs[to].test || !f.test;
            if lines[f.head].sign == ' ' {
                moved[i] = kept.get(&f.head).copied().filter(|to| fits(*to));
            } else if moved[i].is_none()
                && !f.name.is_empty()
                && let Some(to) = added.get_mut(f.name)
                && let Some(at) = to
                    .iter()
                    .position(|to| fits(*to) && (!same_file || new.funcs[*to].path == f.path))
            {
                moved[i] = Some(to.remove(at));
            }
        }
    }
    moved
}

/// The patch's lines, read by each hunk's own counts, so no line of a file
/// reads as a header.
fn parse(patch: &str) -> Vec<Line<'_>> {
    let mut lines: Vec<Line> = Vec::new();
    let (mut path, mut section, mut hunk, mut quiet) = ("", 0, 0, 0);
    let (mut old, mut new, mut old_left, mut new_left) = (0, 0, 0u64, 0u64);
    for row in patch.split('\n') {
        if old_left == 0 && new_left == 0 {
            // Git quotes an unusual path, and ends one with a space in it in a tab.
            let file = |sign, side| {
                let p = row.strip_prefix(sign)?.trim_start_matches('"');
                Some(p.strip_prefix(side)?.trim_end_matches(['"', '\t']))
            };
            if let Some(p) = file("--- ", "a/").or(file("+++ ", "b/")) {
                path = p;
            } else if let Some((a, b)) = row
                .strip_prefix("@@ -")
                .and_then(|r| r.split_once(" @@"))
                .and_then(|(r, _)| r.split_once(" +"))
            {
                let range = |r: &str| {
                    let (at, n) = r.split_once(',').unwrap_or((r, "1"));
                    (at.parse().unwrap_or(0), n.parse().unwrap_or(0))
                };
                ((old, old_left), (new, new_left)) = (range(a), range(b));
                (section, hunk, quiet) = (section + 1, hunk + 1, 0);
            }
            continue;
        }
        let sign = match row.chars().next() {
            Some('\\') => continue,
            Some(c @ ('-' | '+')) => c,
            _ => ' ',
        };
        if sign == ' ' {
            quiet += 1;
        } else {
            hunk += usize::from(quiet > HUNK_GAP);
            quiet = 0;
        }
        lines.push(Line {
            path,
            sign,
            text: row.get(1..).unwrap_or_default(),
            old,
            new,
            section,
            hunk,
        });
        if sign != '+' {
            (old, old_left) = (old + 1, old_left.saturating_sub(1));
        }
        if sign != '-' {
            (new, new_left) = (new + 1, new_left.saturating_sub(1));
        }
    }
    lines
}

/// The file before (`-`) or after (`+`), as far as the patch shows it.
fn side<'a>(lines: &[Line<'a>], sign: char) -> Side<'a> {
    let mut out = Side::default();
    let mut section = 0;
    let mut func: Option<usize> = None;
    let mut open: Option<usize> = None;
    // In a raw string of the open assertion, what ends it; in a `/*` comment.
    let (mut raw, mut comment): (Option<String>, bool) = (None, false);
    // The attributes above the next Rust item: line, test, skip.
    let mut marks: Vec<(usize, bool, bool)> = Vec::new();
    for (at, l) in lines.iter().enumerate() {
        if l.sign != ' ' && l.sign != sign {
            continue;
        }
        if l.section != section {
            (section, func, open) = (l.section, None, None);
            (raw, comment) = (None, false);
            marks.clear();
        }
        let rust = l.path.ends_with(".rs");
        let text = l.text.trim();
        let indent = l.text.len() - l.text.trim_start().len();
        if text.is_empty() {
            continue;
        }
        let opens = raw.is_none() && !comment && text.starts_with("/*");
        if opens {
            open = open.filter(|from| indent > *from);
        }
        if opens || comment {
            comment = !text[if opens { 2 } else { 0 }..].contains("*/");
            if let Some(a) = open.and(out.assertions.last_mut()) {
                a.touched |= l.sign != ' ';
            }
            continue;
        }
        if let (Some(from), Some(a)) = (open, out.assertions.last_mut()) {
            let ends = raw.as_ref().is_some_and(|end| text.contains(end));
            let closes = match &raw {
                Some(_) => ends && text.ends_with(';'),
                None => indent == from && text.starts_with([')', ']', '}']),
            };
            if raw.is_some() || closes || indent > from {
                a.text += text;
                a.touched |= l.sign != ' ';
                raw = raw
                    .filter(|_| !ends)
                    .or_else(|| raw_string(text).filter(|_| rust));
                open = open.filter(|_| !closes);
                continue;
            }
            open = None;
        }
        if text.starts_with("//") {
            continue;
        }
        let mut code = text;
        while let Some(attr) = code.strip_prefix("#[").filter(|_| rust) {
            let (attr, rest) = attr.split_once(']').unwrap_or((attr, ""));
            let name = attr.split(['(', '=', ' ']).next().unwrap_or_default();
            let test = name.rsplit("::").next().is_some_and(|n| n.contains("test"));
            let skip = name == "ignore" || (name == "cfg_attr" && attr.contains("ignore"));
            marks.push((at, test, skip));
            code = rest.trim_start();
        }
        let item = if rust { rust_item(code) } else { js_item(code) };
        let test = item.as_ref().is_some_and(|i| i.test) || marks.iter().any(|m| m.1);
        let nested = (rust || !test) && func.is_some_and(|f| indent > out.funcs[f].indent);
        if let Some(i) = &item {
            if !nested {
                func = i.func.then_some(out.funcs.len());
                out.funcs.extend(i.func.then_some(Func {
                    path: l.path,
                    name: i.name,
                    indent,
                    test,
                    head: at,
                }));
            }
            let marked = marks.drain(..).filter(|m| m.2).map(|m| m.0);
            for at in marked.chain(i.skip.then_some(at)) {
                let name = Some(i.name);
                out.skips.push(Skip { func, name, at });
            }
        } else if rust && text.ends_with([';', '}']) {
            marks.clear();
        } else if !rust && !nested && !text.starts_with([')', ']', '}']) {
            func = None;
        }
        if (rust && rust_asserts(code)) || (!rust && (item.is_none() || test) && js_asserts(code)) {
            out.assertions.push(Assertion {
                func,
                head: at,
                depth: func.map_or(indent, |f| indent.saturating_sub(out.funcs[f].indent)),
                text: text.into(),
                touched: l.sign != ' ',
            });
            open = item.is_none().then_some(indent);
            raw = open.and_then(|_| raw_string(text)).filter(|_| rust);
        }
    }
    out
}

/// What ends the Rust raw string (or insta's `@"`) `text` ends by opening:
/// its lines may be indented less than the assertion they are in.
fn raw_string(text: &str) -> Option<String> {
    let before = text.strip_suffix('"')?;
    let start = before.trim_end_matches('#');
    let word = start.strip_suffix('r').unwrap_or(start);
    let opens = text.matches('"').count() % 2 == 1
        && (word.ends_with('@') || (word != start && !word.ends_with(ident)));
    opens.then(|| format!("\"{}", &before[start.len()..]))
}

/// What a line starts: a function or test, else a group that may hold some.
struct Item<'a> {
    name: &'a str,
    func: bool,
    test: bool,
    skip: bool,
}

fn rust_item(code: &str) -> Option<Item<'_>> {
    let mut rest = code;
    for word in [
        "pub(crate) ",
        "pub(super) ",
        "pub ",
        "const ",
        "async ",
        "unsafe ",
    ] {
        rest = rest.strip_prefix(word).unwrap_or(rest);
    }
    let group = ["mod ", "impl", "trait "]
        .iter()
        .any(|w| rest.starts_with(w));
    // `fn = 1` in a string is no function.
    let name = rest.strip_prefix("fn ").map_or("", leading_ident);
    (group || !name.is_empty()).then_some(Item {
        name,
        func: !group,
        test: false,
        skip: false,
    })
}

/// A `function`, or a call of `it`, `test` or `describe`, with its
/// modifiers: `it.skip('adds', ...)`, `test.each([1])('adds %i', ...)`.
fn js_item(code: &str) -> Option<Item<'_>> {
    let mut rest = code;
    for word in ["export ", "default ", "async "] {
        rest = rest.strip_prefix(word).unwrap_or(rest);
    }
    if let Some(rest) = rest.strip_prefix("function ") {
        return Some(Item {
            name: leading_ident(rest),
            func: true,
            test: false,
            skip: false,
        });
    }
    // The call after a table or a condition: its title comes there.
    let second = |s| str::split_once(s, ")(").or(s.split_once("`(")).map(|s| s.1);
    if code.starts_with([')', ']', '`']) {
        return Some(Item {
            name: title(second(code)?)?,
            func: true,
            test: true,
            skip: false,
        });
    }
    let (callee, args) = code.split_at(code.find(['(', '<', '`'])?);
    let mut words = callee.split('.');
    let base = words.next()?;
    let modifiers: Vec<_> = words.collect();
    let has = |any: &[&str]| modifiers.iter().any(|m| any.contains(m));
    let group =
        ["describe", "suite", "xdescribe", "fdescribe"].contains(&base) || has(&["describe"]);
    let skips = [
        "only", "skip", "todo", "skipIf", "runIf", "fails", "failing", "fixme",
    ];
    let others = ["each", "for", "concurrent", "sequential", "describe"];
    if !(group || ["it", "test", "xit", "xtest", "fit"].contains(&base))
        || !modifiers
            .iter()
            .all(|m| skips.contains(m) || others.contains(m))
    {
        return None;
    }
    let twice = has(&["each", "for", "skipIf", "runIf"]);
    let name = match twice {
        true => second(args).and_then(title),
        false => args.strip_prefix('(').and_then(title),
    };
    // App code has a `fit(bounds)` of its own; a test's takes a callback.
    let callback = args.contains("=>") || args.contains("function");
    if base == "fit" && modifiers.is_empty() && name.is_none() && !callback {
        return None;
    }
    let test = !group && (name.is_some() || !twice);
    Some(Item {
        name: name.unwrap_or_default(),
        func: test,
        test,
        skip: ["xit", "xtest", "xdescribe", "fit", "fdescribe"].contains(&base) || has(&skips),
    })
}

/// The string literal `args` starts with.
fn title(args: &str) -> Option<&str> {
    let quote = args.chars().next().filter(|c| "'\"`".contains(*c))?;
    args[1..].split(quote).next()
}

fn ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn leading_ident(code: &str) -> &str {
    code.split(|c| !ident(c)).next().unwrap_or_default()
}

/// A macro call named as an assertion: `assert_eq!`, `prop_assert!`.
fn rust_asserts(code: &str) -> bool {
    code.match_indices('!').any(|(at, _)| {
        let name = code[..at].rsplit(|c| !ident(c)).next();
        name.is_some_and(|n| n.contains("assert"))
    })
}

/// A call of `expect` or `assert`, of a method of one (`expect.soft`), or of
/// a helper named for it (`expectTypeOf`).
fn js_asserts(code: &str) -> bool {
    let named = |word: &str| {
        let helper = word.strip_prefix("expect");
        word == "assert" || helper.is_some_and(|rest| !rest.starts_with(char::is_lowercase))
    };
    code.match_indices(['(', '<']).any(|(at, _)| {
        let callee = code[..at].rsplit(|c| !ident(c) && c != '.').next();
        callee.is_some_and(|c| c.split('.').any(named))
    })
}
