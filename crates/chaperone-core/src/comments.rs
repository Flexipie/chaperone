/// A comment a tool acts on, or a licence, is code. In lower case.
const DIRECTIVES: [&str; 97] = [
    "# %%",
    "#!",
    "#:schema",
    "$expecttype",
    "(c) ",
    "+build",
    "//@",
    "<amd",
    "<reference",
    "@flow",
    "@generated",
    "@internal",
    "@jest-environment",
    "@jsx",
    "@preserve",
    "@ts-",
    "@vite-ignore",
    "@vitest-environment",
    "__key__",
    "__pure__",
    "all rights reserved",
    "apache-",
    "ast-grep",
    "autoflake",
    "biome",
    "bsd-",
    "c8 ",
    "codeql",
    "coding:",
    "coding=",
    "copyright",
    "cspell",
    "cython",
    "deno-",
    "distutils",
    "doctest:",
    "dprint",
    "eslint",
    "fall through",
    "fall-through",
    "falls through",
    "fallthrough",
    "flake8",
    "fmt:",
    "free software",
    "gitleaks",
    "go:",
    "gpl-",
    "isort",
    "istanbul",
    "keep-sorted",
    "language=",
    "lcov",
    "lgtm",
    "licen",
    "mpl-",
    "mypy",
    "no_side_effects",
    "noinspection",
    "nolint",
    "noqa",
    "nosec",
    "nosemgrep",
    "nosonar",
    "oxfmt",
    "oxlint",
    "permission is hereby granted",
    "pragma",
    "prettier",
    "public domain",
    "pylint",
    "pyre-",
    "pyrefly",
    "pyright",
    "pytype",
    "redistribution",
    "release-please",
    "renovate:",
    "ruff",
    "safety",
    "skipcq",
    "software is provided",
    "sourcemappingurl",
    "sourcery",
    "spdx",
    "stylelint",
    "tslint",
    "turbopack",
    "ty: ignore",
    "ty:ignore",
    "type:",
    "typos:",
    "v8 ",
    "warrant",
    "webpack",
    "yapf",
    "©",
];

fn directive(comment: &str) -> bool {
    let comment = comment.to_lowercase();
    DIRECTIVES.iter().any(|d| comment.contains(d))
}

/// False for a language this cannot read: its change is code.
pub fn only_comments(path: &str, before: &str, after: &str) -> bool {
    let code = |text| code(path, text).map(|(lines, _)| lines);
    code(before).is_some_and(|b| Some(b) == code(after))
}

/// The lines of `text` without comments, docstrings and blank lines, for any language. What it cannot
/// tell from a comment it leaves out too, so equal lines may still hide a change, as in a string of
/// several lines that has a comment's mark in it.
pub fn code_lines(path: &str, text: &str) -> Vec<String> {
    let name = path.rsplit('/').next().unwrap_or_default();
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    let hash = [
        "", "py", "pyi", "toml", "sh", "bash", "zsh", "yml", "yaml", "rb", "tf", "nix",
    ];
    let (line_mark, blocks): (&str, &[(&str, &str)]) = match ext {
        "md" | "mdx" | "txt" | "html" => ("", &[("<!--", "-->")]),
        "py" | "pyi" => ("#", &[("\"\"\"", "\"\"\""), ("\'\'\'", "\'\'\'")]),
        _ if hash.contains(&ext) => ("#", &[]),
        "sql" | "lua" => ("--", &[("--[[", "]]"), ("/*", "*/")]),
        "css" => ("", &[("/*", "*/")]),
        _ => ("//", &[("/*", "*/"), ("<!--", "-->")]),
    };
    // `$#` and `a#b` are code there.
    let spaced = ["", "sh", "bash", "zsh", "yml", "yaml"].contains(&ext);
    let quotes: &[char] = match ext {
        "md" | "mdx" | "txt" | "html" => &[],
        // A lifetime is no string.
        "rs" => &['"'],
        _ => &['"', '\'', '`'],
    };
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some((open, close)) = blocks.iter().find(|(open, _)| rest.starts_with(open)) {
            let inner = &rest[open.len()..];
            rest = inner
                .find(close)
                .map_or("", |at| &inner[at + close.len()..]);
            if out.is_empty() || out.ends_with([' ', '\t', '\n']) {
                rest = rest.trim_start_matches([' ', '\t']);
            }
            continue;
        }
        let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
        if !line_mark.is_empty()
            && line.starts_with(line_mark)
            && (!spaced || out.is_empty() || out.ends_with(char::is_whitespace))
        {
            rest = &rest[line.len()..];
            continue;
        }
        let mut len = c.len_utf8();
        if quotes.contains(&c) {
            let mut escaped = false;
            let end = line[len..].find(|x| {
                let ends = x == c && !escaped;
                escaped = x == '\\' && !escaped;
                ends
            });
            len += end.map_or(0, |end| end + len);
        }
        out.push_str(&rest[..len]);
        rest = &rest[len..];
    }
    if ["tsx", "jsx"].contains(&ext) {
        out = out.replace("{}", "");
    }
    // Where a line starts means something in these.
    let indented = line_mark != "//" && ext != "css";
    out.lines()
        .map(|line| {
            if indented {
                line.trim_end()
            } else {
                line.trim()
            }
        })
        .filter(|line| !line.trim().is_empty())
        .map(String::from)
        .collect()
}

/// The brackets `text` leaves open, those in strings and comments aside.
pub fn open_brackets(path: &str, text: &str) -> Option<i64> {
    code(path, text).map(|(_, open)| open)
}

/// `text` without its comments, each line inside a string whole, and the brackets it leaves open.
/// None where what is a string and what a comment is not certain.
fn code(path: &str, text: &str) -> Option<(Vec<String>, i64)> {
    let ext = path.rsplit('.').next().unwrap_or_default();
    let (rust, ts) = (ext == "rs", ["ts", "mts", "cts"].contains(&ext));
    let mark = match ext {
        "py" | "toml" => "#",
        _ if rust || ts => "//",
        _ => return None,
    };
    // A comment ends at these too, but `lines` does not.
    if text
        .replace("\r\n", "\n")
        .contains(['\r', '\u{2028}', '\u{2029}'])
    {
        return None;
    }
    let mut out = Vec::new();
    let mut continues = false;
    let (mut string, mut depth) = (None::<String>, 0);
    let (mut raw, mut fields, mut script, mut open) = (false, false, false, 0);
    for line in text.lines() {
        // PEP 723: a script's dependencies are comments a tool reads.
        script |= ext == "py" && string.is_none() && line.starts_with("# /// ");
        if script {
            script = line.trim_end() != "# ///";
            out.push(line.to_string());
            continue;
        }
        if continues && (line.trim().is_empty() || line.trim_start().starts_with('#')) {
            return None;
        }
        let (mut kept, mut at) = (String::new(), 0);
        if depth > 0 && directive(line) {
            return None;
        }
        let begins_in_string = string.is_some();
        while let Some(c) = line[at..].chars().next() {
            let rest = &line[at..];
            let mut n = c.len_utf8();
            if let Some(end) = &string {
                if end == "`" && rest.starts_with("${") && !closes(&rest[2..]) {
                    return None;
                }
                if fields && rest.starts_with("{{") {
                    n = 2;
                } else if fields && c == '{' && !field_ends(&rest[1..], end) {
                    return None;
                }
                if c == '\\' && !raw && !(fields && rest[1..].starts_with('{')) {
                    n += rest[n..].chars().next().map_or(0, char::len_utf8);
                } else if rest.starts_with(end.as_str()) {
                    n = end.len();
                    if !rust && n == 3 && rest[n..].starts_with(&end[..1]) {
                        return None;
                    }
                    string = None;
                }
            } else if depth > 0 {
                if let Some(after) = rest.strip_prefix("*/") {
                    (depth, n) = (depth - 1, 2);
                    let glued = |c: Option<char>| c.is_some_and(|c| !c.is_whitespace());
                    if depth == 0 && glued(kept.chars().last()) && glued(after.chars().next()) {
                        return None;
                    }
                } else if rust && rest.starts_with("/*") {
                    (depth, n) = (depth + 1, 2);
                }
                at += n;
                continue;
            } else if rest.starts_with(mark) {
                if kept.ends_with(|c: char| !c.is_whitespace()) {
                    return None;
                }
                // Macros read a Rust doc comment: clap's help text is one.
                let doc = rust && (rest.starts_with("///") || rest.starts_with("//!"));
                if doc || directive(rest) {
                    kept += rest;
                }
                break;
            } else if mark == "//" && rest.starts_with("/*") {
                let doc = rust && (rest.starts_with("/**") || rest.starts_with("/*!"));
                if doc || directive(rest) {
                    return None;
                }
                (depth, n) = (1, 2);
                at += n;
                continue;
            } else if ts && c == '/' && rest[1..].contains(['/', '*', '"', '\'', '`']) {
                // A regex, or a division that reads like one.
                return None;
            } else {
                let (end, len) = opens(rest, rust, kept.chars().last());
                n = len.unwrap_or(n);
                if let Some(end) = &end {
                    raw = rust && c == 'r' || ext == "toml" && end.starts_with('\'');
                    let prefix = kept.chars().rev().take_while(|c| c.is_alphabetic());
                    let prefix: String = prefix.take(3).collect();
                    fields =
                        ext == "py" && prefix.len() < 3 && prefix.contains(['f', 'F', 't', 'T']);
                } else if n == 1 {
                    open += i64::from("([{".contains(c)) - i64::from(")]}".contains(c));
                }
                string = end;
            }
            kept += &rest[..n];
            at += n;
        }
        let long = |end: &String| rust || end.len() == 3 || end == "`";
        continues = ext == "py" && string.is_none() && kept.ends_with('\\');
        if !string.iter().all(long) {
            return None;
        }
        let kept = match begins_in_string || string.is_some() {
            true => kept.as_str(),
            false => kept.trim_end(),
        };
        if begins_in_string || !kept.is_empty() {
            out.push(kept.to_string());
        }
    }
    (string.is_none() && depth == 0).then_some((out, open))
}

/// Whether the f-string field `rest` starts in closes on its line, before the string's own `end`.
fn field_ends(rest: &str, end: &str) -> bool {
    let (mut depth, mut inner) = (1, None);
    for (i, c) in rest.char_indices() {
        if c == '\\' || rest[i..].starts_with(end) {
            return false;
        }
        match inner {
            Some(q) if q == c => inner = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => inner = Some(c),
            None => depth += i32::from(c == '{') - i32::from(c == '}'),
        }
        if depth == 0 {
            return true;
        }
    }
    false
}

fn closes(rest: &str) -> bool {
    let end = rest.find(['`', '{', '}', '"', '\'']);
    end.is_some_and(|i| rest[i..].starts_with('}'))
}

fn opens(rest: &str, rust: bool, before: Option<char>) -> (Option<String>, Option<usize>) {
    if rust {
        let hashes = rest.bytes().skip(1).take_while(|b| *b == b'#').count();
        let word =
            before.is_some_and(|c| (c.is_alphanumeric() && c != 'b' && c != 'c') || c == '_');
        if rest.starts_with('r') && !word && rest[1 + hashes..].starts_with('"') {
            return (Some(format!("\"{}", "#".repeat(hashes))), Some(hashes + 2));
        }
        if let Some(after) = rest.strip_prefix('\'') {
            let from = if after.starts_with('\\') { 2 } else { 1 };
            let end = after.char_indices().skip(from).find(|(_, c)| *c == '\'');
            let one = end.filter(|(i, _)| from == 2 || after[..*i].chars().count() == 1);
            return (None, one.map(|(i, _)| i + 2));
        }
        return (rest.starts_with('"').then(|| "\"".into()), None);
    }
    let long = ["\"\"\"", "'''"].into_iter().find(|q| rest.starts_with(q));
    let one = ["\"", "'", "`"].into_iter().find(|q| rest.starts_with(q));
    let end = long.or(one);
    (end.map(String::from), end.map(str::len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_lines_leave_out_comments_of_any_language() {
        let same = [
            (
                "a.rs",
                "/*\n old words\n*/\na();\n",
                "/*\n new\n words\n*/\na();\n",
            ),
            ("a.rs", "/// Doc.\n//! x\na(); // y\n", "  a();\n"),
            ("a.ts", "f(a, /* x */ b);\n", "f(a, b);\n"),
            ("a.tsx", "<p>\n{/* x\n y */}\n</p>\n", "<p>\n</p>\n"),
            (
                "a.py",
                "def f():\n    \"\"\"Old.\n    x\"\"\"\n    a()\n",
                "def f():\n    a()  # b\n",
            ),
            ("a.sh", "a # x\n", "a # y\n"),
            ("a.sql", "-- x\nSELECT 1;\n", "SELECT 1;\n"),
            ("a.go", "/* never closed", "/* never"),
        ];
        for (path, before, after) in same {
            assert_eq!(
                code_lines(path, before),
                code_lines(path, after),
                "{before}"
            );
        }
        let code = [
            ("a.rs", "work();\nauth()?;\n", "auth()?;\nwork();\n"),
            (
                "a.py",
                "for x in y:\n    a()\n    return 1\n",
                "for x in y:\n    a()\nreturn 1\n",
            ),
            ("a.ts", "g('https://x');\n", "g('https://y');\n"),
            ("a.ts", "g('src/**');\na();\n", "g('src/**');\nb();\n"),
            (
                "a.rs",
                "fn f<'a>(x: &'a str) {}\n",
                "fn f<'a>(y: &'a str) {}\n",
            ),
            ("a.sh", "a $# 1\n", "a $# 2\n"),
            ("a.md", "Old.\n", "New.\n"),
        ];
        for (path, before, after) in code {
            assert_ne!(
                code_lines(path, before),
                code_lines(path, after),
                "{before}"
            );
        }
    }

    #[test]
    fn only_a_comment_is_no_code() {
        let same = [
            ("a.rs", "a(); // x\n/* y\n z */ b();\n", "a();\n b();\n"),
            (
                "a.rs",
                "fn f<'a>(c: char) { c == '\"' } // x\n",
                "fn f<'a>(c: char) { c == '\"' }\n",
            ),
            (
                "a.ts",
                "const u = 'https://x'; // old\n",
                "const u = 'https://x'; // new\n\n",
            ),
            ("a.ts", "q(`a ${b} c`); // x\n", "q(`a ${b} c`);\n"),
            ("a.py", "# a\nx = 1  # b\n", "x = 1\n"),
            (
                "a.rs",
                "p(r\"C:\\\");\n// x\nq(\"b\");\n",
                "p(r\"C:\\\");\nq(\"b\");\n",
            ),
            (
                "a.py",
                "s = f\"{{ {d['a']}\"\n# x\n",
                "s = f\"{{ {d['a']}\"\n",
            ),
        ];
        for (path, before, after) in same {
            assert!(only_comments(path, before, after), "{before}");
        }
        let code = [
            ("a.rs", "a(\"\n// x\n\");\n", "a(\"\n// y\n\");\n"),
            (
                "a.rs",
                "a(r#\"\n\" // x\n\"#);\n",
                "a(r#\"\n\" // y\n\"#);\n",
            ),
            ("a.rs", "/// Doc.\nfn f() {}\n", "fn f() {}\n"),
            ("a.rs", "/** Doc.\n x */\nfn f() {}\n", "fn f() {}\n"),
            (
                "a.ts",
                "s.replace(/\\/*$/, '');\npay(1);\n",
                "s.replace(/\\/*$/, '');\npay(2);\n",
            ),
            ("a.ts", "q(/['\"]/); // x\n", "q(/['\"]/);\n"),
            (
                "a.ts",
                "q(`a ${f(`x // y`)} b`);\n",
                "q(`a ${f(`x // z`)} b`);\n",
            ),
            (
                "a.ts",
                "q(`a ${\n  f(`x // y`)\n} b`);\n",
                "q(`a ${\n  f(`x // z`)\n} b`);\n",
            ),
            ("a.tsx", "<p>a // b</p>\n", "<p>a // c</p>\n"),
            ("a.ts", "q(`\n// x\n`);\n", "q(`\n// y\n`);\n"),
            ("a.ts", "// eslint-disable-next-line\na();\n", "a();\n"),
            (
                "a.ts",
                "// @vitest-environment jsdom\na();\n",
                "// @vitest-environment node\na();\n",
            ),
            (
                "a.ts",
                "/**\n * @jest-environment jsdom\n */\na();\n",
                "/**\n * @jest-environment node\n */\na();\n",
            ),
            (
                "a.ts",
                "import(/* @vite-ignore */ u);\n",
                "import(/* x */ u);\n",
            ),
            (
                "a.ts",
                "import(/* webpackChunkName: \"a\" */ './x');\n",
                "import(/* webpackChunkName: \"b\" */ './x');\n",
            ),
            (
                "a.ts",
                "const a = /* @__PURE__ */ f();\n",
                "const a = /* x */ f();\n",
            ),
            ("a.py", "# fmt: off\nx = 1\n", "x = 1\n"),
            ("a.py", "# -*- coding: latin-1 -*-\nx = 1\n", "x = 1\n"),
            ("a.py", "# coding=latin-1\nx = 1\n", "x = 1\n"),
            ("a.ts", "f('http://a')\n", "f('http://b')\n"),
            (
                "a.py",
                "s = \"\"\"\n# x\n\"\"\"\n",
                "s = \"\"\"\n# y\n\"\"\"\n",
            ),
            ("a.py", "if a:\n    b()\n", "if a:\nb()\n"),
            ("a.sh", "# a\nx\n", "x\n"),
            (
                "a.rs",
                "p(r\"C:\\\", \"\n// x\n\");\n",
                "p(r\"C:\\\", \"\n\");\n",
            ),
            ("a.py", "s = 'a\\\n# x\\\nb'\n", "s = 'a\\\nb'\n"),
            (
                "a.py",
                "s = f\"{d[\"a # x\"]}\"\n",
                "s = f\"{d[\"a # y\"]}\"\n",
            ),
            ("a.py", "x = 1 \\\n# c\n-1\n", "x = 1 \\\n-1\n"),
            (
                "a.rs",
                "let a = ['\\u{10_FFFF}', '\"']; p(\" // x\");\n",
                "let a = ['\\u{10_FFFF}', '\"']; p(\" // y\");\n",
            ),
            ("a.ts", "a -/* n */-b;\n", "a --b;\n"),
            (
                "a.toml",
                "a = [\"\"\"x\"\"\"\", \" # b\"]\n",
                "a = [\"\"\"x\"\"\"\", \" # c\"]\n",
            ),
            (
                "a.py",
                "s = f\"{'}' + \" # x\"}\"\n",
                "s = f\"{'}' + \" # y\"}\"\n",
            ),
            (
                "a.py",
                "s = rf\"\\{d[\" # x\"]}\"\n",
                "s = rf\"\\{d[\" # y\"]}\"\n",
            ),
            ("a.py", "# x\ry = 1\n", "# x\ry = 2\n"),
            ("a.ts", "// x\u{2028}pay(1)\n", "// x\u{2028}pay(2)\n"),
            ("a.ts", "s = 'a\\\n// x\\\nb';\n", "s = 'a\\\nb';\n"),
            ("a.rs", "a();\n// x\nb(\"\n", "a();\nb(\"\n"),
            (
                "a.py",
                "# /// script\n# dependencies = [\"x\"]\n# ///\n",
                "# /// script\n# ///\n",
            ),
            ("a.rs", "a();\n", "b();\n"),
        ];
        for (path, before, after) in code {
            assert!(!only_comments(path, before, after), "{before}");
        }
        for comment in [
            "falls through",
            "#:schema x.json",
            "renovate: x",
            "NOSONAR",
            "Safety: x",
            "ty:ignore",
            "turbopackIgnore: true",
            "GPL-3.0-or-later",
            "Licensed under the MIT terms",
            "Permission is hereby granted, free of charge",
        ] {
            let before = format!("// {comment}\na();\n");
            assert!(!only_comments("a.ts", &before, "a();\n"), "{comment}");
        }
    }
}
