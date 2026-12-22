//! What a commit's patch does to the tests it already had: a removed test,
//! a removed or changed assertion, a new skip. Rust and Python, read by
//! line and indentation as their formatters lay code out; no git, no I/O.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

/// The files [`scan`] reads, as git pathspecs.
pub const SOURCES: [&str; 2] = ["*.rs", "*.py"];

/// One change to a test that needs a reason.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct TestChange {
    pub path: String,
    /// In the base's file; in the commit's for a `skip_added`.
    pub line: Option<u64>,
    /// `test_removed`, `assertion_removed`, `assertion_changed`,
    /// `skip_added` or `snapshot_changed` (which [`scan`] never gives).
    pub kind: &'static str,
    /// The function (or the class a skip is on) it is in, when the patch shows it.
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
            name: name.map(Into::into),
        });
    };
    let gone = |f: usize| old.funcs[f].test && moved[f].is_none();
    for (i, f) in old.funcs.iter().enumerate() {
        if gone(i) {
            add("test_removed", f.head, Some(f.name));
        }
    }

    let mut in_place = BTreeSet::new();
    for (side, a) in [&old, &new]
        .into_iter()
        .flat_map(|s| s.assertions.iter().map(move |a| (s, a)))
    {
        if lines[a.head].sign == ' ' && a.touched && in_place.insert(a.head) {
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
    for a in old.assertions.iter().filter(|a| lines[a.head].sign == '-') {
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
        .map(|s| match s.func.and_then(|f| moved[f]) {
            Some(to) => (new.funcs[to].path, s.name),
            None => (lines[s.at].path, s.name),
        })
        .collect();
    for s in new.skips.iter().filter(|s| lines[s.at].sign == '+') {
        match had.iter().position(|h| *h == (lines[s.at].path, s.name)) {
            Some(i) => drop(had.swap_remove(i)),
            None => add("skip_added", s.at, s.name),
        }
    }
    found.sort();
    found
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
    // The attributes or decorators above the next item: line, test, skip.
    let mut marks: Vec<(usize, bool, bool)> = Vec::new();
    for (at, l) in lines.iter().enumerate() {
        if l.sign != ' ' && l.sign != sign {
            continue;
        }
        if l.section != section {
            (section, func, open) = (l.section, None, None);
            marks.clear();
        }
        let rust = l.path.ends_with(".rs");
        let text = l.text.trim();
        let indent = l.text.len() - l.text.trim_start().len();
        if text.is_empty() {
            continue;
        }
        if let (Some(from), Some(a)) = (open, out.assertions.last_mut()) {
            let closes = indent == from && text.starts_with([')', ']', '}']);
            if closes || indent > from {
                a.text += text;
                a.touched |= l.sign != ' ';
                open = open.filter(|_| !closes);
                continue;
            }
            open = None;
        }
        if text.starts_with("//") || (!rust && text.starts_with('#')) {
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
        let skips = !rust && py_skip(text);
        if !rust && text.starts_with('@') {
            marks.push((at, false, skips));
            continue;
        }
        let nested = func.is_some_and(|f| indent > out.funcs[f].indent);
        let item = item(code, rust);
        if let Some((is_fn, name)) = item {
            if !nested {
                func = is_fn.then_some(out.funcs.len());
            }
            if is_fn && !nested {
                out.funcs.push(Func {
                    path: l.path,
                    name,
                    indent,
                    test: match rust {
                        true => marks.iter().any(|m| m.1),
                        false => name.starts_with("test"),
                    },
                    head: at,
                });
            }
            for (at, _, _) in marks.drain(..).filter(|m| m.2) {
                let name = Some(name);
                out.skips.push(Skip { func, name, at });
            }
        } else if rust && text.ends_with([';', '}']) {
            marks.clear();
        }
        if skips {
            let name = func.map(|f| out.funcs[f].name);
            out.skips.push(Skip { func, name, at });
        }
        if (rust || item.is_none()) && asserts(code, rust) {
            out.assertions.push(Assertion {
                func,
                head: at,
                depth: func.map_or(indent, |f| indent.saturating_sub(out.funcs[f].indent)),
                text: text.into(),
                touched: l.sign != ' ',
            });
            // A Python line that ends in `:` opens a block, not an argument list.
            open = (rust || !text.ends_with(':')).then_some(indent);
        }
    }
    out
}

/// The item `code` starts, and whether it is a function.
fn item(code: &str, rust: bool) -> Option<(bool, &str)> {
    let mut rest = code;
    let before: &[&str] = match rust {
        true => &[
            "pub(crate) ",
            "pub(super) ",
            "pub ",
            "const ",
            "async ",
            "unsafe ",
        ],
        false => &["async "],
    };
    for word in before {
        rest = rest.strip_prefix(word).unwrap_or(rest);
    }
    let kinds: &[(&str, bool)] = match rust {
        true => &[
            ("fn ", true),
            ("mod ", false),
            ("impl", false),
            ("trait ", false),
        ],
        false => &[("def ", true), ("class ", false)],
    };
    kinds.iter().find_map(|(word, is_fn)| {
        let name = rest.strip_prefix(word)?.trim_start();
        let end = name.find(|c| !ident(c)).unwrap_or(name.len());
        // `fn = 1` in a string is no function.
        (end > 0 || !is_fn).then_some((*is_fn, &name[..end]))
    })
}

fn ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A Rust macro call or a Python call whose name starts or ends as an
/// assertion's does (`assert_eq!`, `prop_assert!`, `self.assertEqual(`),
/// Python's `assert` statement or `pytest.raises(`.
fn asserts(code: &str, rust: bool) -> bool {
    if !rust && (code.starts_with("assert ") || code.contains("pytest.raises(")) {
        return true;
    }
    let call = if rust { '!' } else { '(' };
    code.match_indices(call).any(|(at, _)| {
        let name = code[..at].rsplit(|c| !ident(c)).next();
        name.is_some_and(|n| n.contains("assert"))
    })
}

fn py_skip(text: &str) -> bool {
    let calls = [
        "mark.skip",
        "mark.xfail",
        "unittest.skip",
        "pytest.skip(",
        ".skipTest(",
    ];
    calls.iter().any(|c| text.contains(c))
}
