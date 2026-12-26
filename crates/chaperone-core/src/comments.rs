/// A comment a tool acts on is code.
const DIRECTIVES: [&str; 46] = [
    "#!",
    "+build",
    "<amd",
    "<reference",
    "@flow",
    "@jest-environment",
    "@jsx",
    "@license",
    "@preserve",
    "@ts-",
    "@vite-ignore",
    "@vitest-environment",
    "Copyright",
    "SAFETY",
    "SPDX",
    "__PURE__",
    "biome",
    "c8 ",
    "coding:",
    "coding=",
    "cspell",
    "deno-",
    "dprint",
    "eslint",
    "fmt:",
    "go:",
    "isort",
    "istanbul",
    "mypy",
    "nolint",
    "noqa",
    "nosec",
    "nosemgrep",
    "oxlint",
    "pragma",
    "prettier",
    "pylint",
    "pyright",
    "ruff",
    "sourceMappingURL",
    "stylelint",
    "tslint",
    "type:",
    "v8 ",
    "webpack",
    "yapf",
];

fn directive(comment: &str) -> bool {
    DIRECTIVES.iter().any(|d| comment.contains(d))
}

/// False for a language this cannot read: its change is code.
pub fn only_comments(path: &str, before: &str, after: &str) -> bool {
    let code = |text| code(path, text);
    code(before).is_some_and(|b| Some(b) == code(after))
}

/// `text` without its comments, each line inside a string whole.
fn code(path: &str, text: &str) -> Option<Vec<String>> {
    let ext = path.rsplit('.').next().unwrap_or_default();
    let (rust, ts) = (ext == "rs", ["ts", "mts", "cts"].contains(&ext));
    let mark = match ext {
        "py" | "toml" => "#",
        _ if rust || ts => "//",
        _ => return None,
    };
    let mut out = Vec::new();
    let (mut string, mut depth) = (None::<String>, 0);
    for line in text.lines() {
        let (mut kept, mut at) = (String::new(), 0);
        if depth > 0 && directive(line) {
            return None;
        }
        let begins_in_string = string.is_some();
        while let Some(c) = line[at..].chars().next() {
            let rest = &line[at..];
            let mut n = c.len_utf8();
            if let Some(end) = &string {
                let raw = rust && end != "\"" || ext == "toml" && end.starts_with('\'');
                if end == "`" && rest.starts_with("${") && !closes(&rest[2..]) {
                    return None;
                }
                if c == '\\' && !raw {
                    n += rest[n..].chars().next().map_or(0, char::len_utf8);
                } else if rest.starts_with(end.as_str()) {
                    n = end.len();
                    string = None;
                }
            } else if depth > 0 {
                if rest.starts_with("*/") {
                    (depth, n) = (depth - 1, 2);
                } else if rust && rest.starts_with("/*") {
                    (depth, n) = (depth + 1, 2);
                }
                at += n;
                continue;
            } else if rest.starts_with(mark) && !kept.ends_with(|c: char| !c.is_whitespace()) {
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
                string = end;
            }
            kept += &rest[..n];
            at += n;
        }
        let long = |end: &String| rust || end.len() == 3 || end == "`";
        string = string.filter(long);
        let kept = match begins_in_string || string.is_some() {
            true => kept.as_str(),
            false => kept.trim_end(),
        };
        if begins_in_string || !kept.is_empty() {
            out.push(kept.to_string());
        }
    }
    Some(out)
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
            let end = after
                .char_indices()
                .skip(from)
                .take(9)
                .find(|(_, c)| *c == '\'');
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
            ("a.rs", "a();\n", "b();\n"),
        ];
        for (path, before, after) in code {
            assert!(!only_comments(path, before, after), "{before}");
        }
    }
}
