//! Whether a change to a source file is only to its comments (#521).

const C_LIKE: [&str; 18] = [
    "c", "cc", "cjs", "cpp", "cs", "cts", "dart", "go", "h", "java", "js", "jsx", "kt", "mjs",
    "mts", "swift", "ts", "tsx",
];
/// A comment a tool acts on is code.
const DIRECTIVES: [&str; 15] = [
    "#!", "+build", "@jsx", "@ts-", "SAFETY", "biome", "c8 ", "eslint", "go:", "istanbul", "noqa",
    "nolint", "pragma", "prettier", "type:",
];

/// False for a language this cannot read: its change is code.
pub fn only_comments(path: &str, before: &str, after: &str) -> bool {
    let code = |text| code(path, text);
    code(before).is_some_and(|b| Some(b) == code(after))
}

/// The lines of `text` without its comments, blank ones dropped, and each line inside a string whole.
fn code(path: &str, text: &str) -> Option<Vec<String>> {
    let ext = path.rsplit('.').next().unwrap_or_default();
    let rust = ext == "rs";
    let mark = match ext {
        "py" | "toml" => "#",
        _ if rust || C_LIKE.contains(&ext) => "//",
        _ => return None,
    };
    let (mut out, mut fence) = (Vec::new(), false);
    // What ends the string that is open, and how many block comments are.
    let (mut string, mut depth) = (None::<String>, 0);
    for line in text.lines() {
        let (mut kept, mut at) = (String::new(), 0);
        let begins_in_string = string.is_some();
        while let Some(c) = line[at..].chars().next() {
            let rest = &line[at..];
            let mut n = c.len_utf8();
            if let Some(end) = &string {
                let raw = rust && end != "\"";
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
                let doc = rust && (rest.starts_with("///") || rest.starts_with("//!"));
                let example = doc && (fence || rest.contains("```"));
                fence ^= doc && rest.contains("```");
                if example || DIRECTIVES.iter().any(|d| rest.contains(d)) {
                    kept += rest;
                }
                break;
            } else if mark == "//" && rest.starts_with("/*") {
                if DIRECTIVES.iter().any(|d| rest.contains(d)) {
                    kept += rest;
                }
                (depth, n) = (1, 2);
                at += n;
                continue;
            } else {
                let (end, len) = opens(rest, rust, kept.chars().last());
                n = len.unwrap_or(n);
                string = end;
            }
            kept += &rest[..n];
            at += n;
        }
        // Only these run past the end of a line.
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

/// The string `rest` opens, by what ends it, and the bytes to step over.
fn opens(rest: &str, rust: bool, before: Option<char>) -> (Option<String>, Option<usize>) {
    if rust {
        let hashes = rest.bytes().skip(1).take_while(|b| *b == b'#').count();
        let word =
            before.is_some_and(|c| (c.is_alphanumeric() && c != 'b' && c != 'c') || c == '_');
        if rest.starts_with('r') && !word && rest[1 + hashes..].starts_with('"') {
            return (Some(format!("\"{}", "#".repeat(hashes))), Some(hashes + 2));
        }
        if let Some(after) = rest.strip_prefix('\'') {
            // A char, else a lifetime.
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
                "/// Doc.\nfn f<'a>(c: char) { c == '\"' } // x\n",
                "fn f<'a>(c: char) { c == '\"' }\n",
            ),
            (
                "a.ts",
                "const u = 'https://x'; // old\n",
                "const u = 'https://x'; // new\n\n",
            ),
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
            (
                "a.rs",
                "/// ```\n/// f(1);\n/// ```\nfn f() {}\n",
                "/// ```\n/// f(2);\n/// ```\nfn f() {}\n",
            ),
            ("a.ts", "q(`\n// x\n`);\n", "q(`\n// y\n`);\n"),
            ("a.ts", "// eslint-disable-next-line\na();\n", "a();\n"),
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
