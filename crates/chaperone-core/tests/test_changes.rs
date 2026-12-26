//! `test_changes::scan` on real `git diff` output, in Rust and in TypeScript.

use std::path::Path;
use std::process::Command;

use chaperone_core::test_changes::{SOURCES, TestChange, edited, scan};

type Files<'a> = &'a [(&'a str, &'a str)];

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output();
    let out = out.unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// The patch of a commit that turns the files `old` into `new`.
fn patch(old: Files, new: Files) -> String {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    git(dir, &["init", "-q"]);
    let tree = |files: Files| {
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        git(dir, &["add", "-A"]);
        for (path, _) in files {
            std::fs::remove_file(dir.join(path)).unwrap();
        }
        git(dir, &["write-tree"]).trim().to_string()
    };
    let (old, new) = (tree(old), tree(new));
    let args = ["diff", "--no-renames", "--unified=100", &old, &new, "--"];
    git(dir, &[&args[..], &SOURCES].concat())
}

/// What `scan` says of `patch`, each as `<kind> <file name>:<line> <name>`.
fn flagged(patch: &str) -> Vec<String> {
    let row = |c: TestChange| {
        let file = c.path.rsplit('/').next().unwrap();
        let (line, name) = (c.line.unwrap(), c.name.unwrap_or("-".into()));
        format!("{} {file}:{line} {name}", c.kind)
    };
    scan(patch).into_iter().map(row).collect()
}

fn changes(old: Files, new: Files) -> Vec<String> {
    flagged(&patch(old, new))
}

const RS: &str = "\
fn helper(n: u32) {
    assert!(n > 0);
}

#[test]
fn adds() {
    let sum = 1 + 1;
    assert_eq!(sum, 2);
    helper(sum);
}

/// Doc.
#[tokio::test(flavor = \"current_thread\")]
async fn lists() {
    let toml = \"
fn = 1\";
    assert_eq!(
        list(),
        [1, 2],
        \"all\"
    );
}

#[test]
fn shows() {
    insta::assert_snapshot!(show(), @r#\"
    total: 2
    \"#);
    after();
}
";

const TS: &str = "\
import { expect, it } from 'vitest';

function helper(n: number) {
  expect(n).toBeGreaterThan(0);
}

describe('sums', () => {
  it('adds', async () => {
    const sum = 1 + 1;
    expect(sum).toBe(2);
    helper(sum);
  });

  test.each([
    [1, 2],
  ])('doubles %i', (a, b) => {
    expect(
      double(a),
    ).toBe(b);
    expect(a)
      .not.toBe(b);
  });

  it('is short', () => expect(one()).toBe(1));
});
";

/// Each edit of one file (`from` replaced by `to`) and what it is flagged as.
#[test]
fn an_edit_is_flagged_for_what_it_does_to_a_test() {
    let adds_rs = "#[test]\nfn adds() {\n    let sum = 1 + 1;\n    assert_eq!(sum, 2);\n    helper(sum);\n}\n";
    let adds_ts = "  it('adds', async () => {\n    const sum = 1 + 1;\n    expect(sum).toBe(2);\n    helper(sum);\n  });\n";
    let short_ts = "  it('is short', () => expect(one()).toBe(1));\n";
    let rs: &[(&str, &str, &[&str])] = &[
        (adds_rs, "", &["test_removed t.rs:6 adds"]),
        ("#[test]\nfn adds", "fn adds", &["test_removed t.rs:6 adds"]),
        ("fn adds", "fn sums", &["test_removed t.rs:6 adds"]),
        ("#[test]\n", "#[tokio::test]\n", &[]),
        (
            "    assert_eq!(sum, 2);\n",
            "",
            &["assertion_removed t.rs:8 adds"],
        ),
        (
            "    assert_eq!",
            "    // assert_eq!",
            &["assertion_removed t.rs:8 adds"],
        ),
        (
            adds_rs,
            &format!("/*\n{adds_rs}*/\n"),
            &["test_removed t.rs:6 adds"],
        ),
        (
            "    assert_eq!(sum, 2);\n",
            "    /*\n    assert_eq!(sum, 2);\n    */\n",
            &["assertion_removed t.rs:8 adds"],
        ),
        ("total: 2", "total: 3", &["assertion_changed t.rs:26 shows"]),
        ("after()", "later()", &[]),
        (
            "    total: 2\n    \"#);\n    after();\n",
            "    total: 2\"#);\n    after();\n    assert!(true);\n",
            &["assertion_changed t.rs:26 shows"],
        ),
        (
            "    helper(sum);\n",
            "    /* why */\n    helper(sum);\n",
            &[],
        ),
        (
            "    helper(sum);\n",
            "    /*\n     * why\n     */\n    helper(sum);\n",
            &[],
        ),
        (
            "        [1, 2],\n",
            "        /* [1, 2], */\n",
            &["assertion_changed t.rs:17 lists"],
        ),
        ("(sum, 2)", "(sum, sum)", &["assertion_changed t.rs:8 adds"]),
        (
            "    assert_eq!(sum, 2);\n",
            "    if false {\n        assert_eq!(sum, 2);\n    }\n",
            &["assertion_changed t.rs:8 adds"],
        ),
        (
            "    assert_eq!(sum, 2);\n    helper(sum);\n",
            "    helper(sum);\n    assert_eq!(sum, 2);\n",
            &[],
        ),
        (
            "    assert!(n > 0);\n",
            "",
            &["assertion_removed t.rs:2 helper"],
        ),
        ("[1, 2],", "[1],", &["assertion_changed t.rs:17 lists"]),
        (
            "        \"all\"\n",
            "",
            &["assertion_changed t.rs:17 lists"],
        ),
        (
            "[1, 2],",
            "[1, 2]\n            .max(list()),",
            &["assertion_changed t.rs:17 lists"],
        ),
        (
            "#[test]\n",
            "#[test]\n#[ignore]\n",
            &["skip_added t.rs:6 adds"],
        ),
        (
            "/// Doc.\n",
            "/// Doc.\n#[cfg_attr(miri, ignore = \"slow\")]\n",
            &["skip_added t.rs:13 lists"],
        ),
        (
            "/// Doc.\n",
            "#[test]\nfn new() {\n    assert!(true);\n}\n\n/// Doc.\n",
            &[],
        ),
        (
            "    let sum = 1 + 1;\n",
            "    let sum = 2;\n    assert!(sum > 0);\n",
            &[],
        ),
    ];
    let expects = "    expect(sum).toBe(2);\n";
    let ts: &[(&str, &str, &[&str])] = &[
        (adds_ts, "", &["test_removed t.ts:8 adds"]),
        (short_ts, "", &["test_removed t.ts:24 is short"]),
        (
            "  it('adds'",
            "  // it('adds'",
            &["test_removed t.ts:8 adds"],
        ),
        ("it('adds'", "it('sums'", &["test_removed t.ts:8 adds"]),
        ("it('adds'", "test('adds'", &[]),
        (
            "'doubles %i'",
            "'twice %i'",
            &["test_removed t.ts:16 doubles %i"],
        ),
        (expects, "", &["assertion_removed t.ts:10 adds"]),
        (
            "toBe(2)",
            "toBeDefined()",
            &["assertion_changed t.ts:10 adds"],
        ),
        ("double(a)", "a", &["assertion_changed t.ts:17 doubles %i"]),
        (
            ".not.toBe(b)",
            ".toBeDefined()",
            &["assertion_changed t.ts:20 doubles %i"],
        ),
        (
            "one()).toBe(1)",
            "1).toBe(1)",
            &["assertion_changed t.ts:24 is short"],
        ),
        (
            "  expect(n).toBeGreaterThan(0);\n",
            "",
            &["assertion_removed t.ts:4 helper"],
        ),
        ("helper(sum);", "helper(2);", &[]),
        ("it('adds'", "it.skip('adds'", &["skip_added t.ts:8 adds"]),
        ("it('adds'", "it.only('adds'", &["skip_added t.ts:8 adds"]),
        ("it('adds'", "fit('adds'", &["skip_added t.ts:8 adds"]),
        ("test.each([", "fit.each([", &["skip_added t.ts:14 -"]),
        (
            "import",
            "fit.each`\n  a\n  ${1}\n`('is $a', ({ a }) => {});\nimport",
            &["skip_added t.ts:1 -"],
        ),
        (
            "import",
            "fit(c.name, () => {});\nimport",
            &["skip_added t.ts:1 -"],
        ),
        (
            "import",
            "fit(bounds);\nfooTest.describe('x', () => {});\nimport",
            &[],
        ),
        ("describe(", "fdescribe(", &["skip_added t.ts:7 sums"]),
        (
            adds_ts,
            &format!("  /*\n{adds_ts}  */\n"),
            &["test_removed t.ts:8 adds"],
        ),
        ("it('adds'", "xit('adds'", &["skip_added t.ts:8 adds"]),
        (
            "it('adds'",
            "it.skipIf(ci)('adds'",
            &["skip_added t.ts:8 adds"],
        ),
        ("test.each([", "test.skip.each([", &["skip_added t.ts:14 -"]),
        ("describe(", "describe.skip(", &["skip_added t.ts:7 sums"]),
        ("describe(", "xdescribe(", &["skip_added t.ts:7 sums"]),
        (
            adds_ts,
            "  it.todo('adds');\n",
            &["skip_added t.ts:8 adds", "assertion_removed t.ts:10 adds"],
        ),
        (
            short_ts,
            "  it('is short', () => expect(one()).toBe(1));\n\n  it('new', () => {\n    expect(two()).toBe(2);\n  });\n",
            &[],
        ),
        ("import", "const assertion = /a/.test('b');\nimport", &[]),
    ];
    // One git diff for them all, each edit's file scanned on its own.
    let (mut old, mut new, mut want) = (Vec::new(), Vec::new(), Vec::new());
    for (file, text, edits) in [("t.rs", RS, rs), ("t.ts", TS, ts)] {
        for (from, to, flags) in edits {
            assert!(text.contains(from), "{from}");
            let path = format!("{:02}/{file}", want.len());
            old.push((path.clone(), text));
            new.push((path, text.replacen(from, to, 1)));
            want.push((format!("{from} -> {to}"), *flags));
        }
    }
    let old: Vec<_> = old.iter().map(|(p, t)| (p.as_str(), *t)).collect();
    let new: Vec<_> = new.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();
    let all = patch(&old, &new);
    let files: Vec<_> = all.split("diff --git ").skip(1).collect();
    assert_eq!(files.len(), want.len());
    for (file, (edit, flags)) in files.iter().zip(want) {
        assert_eq!(flagged(file), flags, "{edit}");
    }
    let none: [&str; 0] = [];
    assert_eq!(changes(&[], &[("t.rs", RS), ("t.ts", TS)]), none);
}

/// A test that moves to another file is no change but for what it no longer
/// asserts; a test of the same name that stays covers no removed one; a
/// skip that was there already is not new.
#[test]
fn a_moved_test_is_not_a_removed_one() {
    let test = "#[test]\nfn works() {\n    assert!(a());\n    assert!(b());\n}\n";
    let ignored = test.replace("fn", "#[ignore]\nfn");
    let weaker = test.replace("    assert!(b());\n", "");
    let none: [&str; 0] = [];
    assert_eq!(changes(&[("a.rs", test)], &[("b.rs", test)]), none);
    assert_eq!(changes(&[("a.rs", &ignored)], &[("b.rs", &ignored)]), none);
    assert_eq!(
        changes(&[("a.rs", test)], &[("b.rs", &weaker)]),
        ["assertion_removed a.rs:4 works"]
    );
    assert_eq!(
        changes(&[("a.rs", test)], &[("b.rs", &ignored)]),
        ["skip_added b.rs:2 works"]
    );
    let touched = format!("use x;\n{test}");
    assert_eq!(
        changes(&[("a.rs", test), ("b.rs", test)], &[("b.rs", &touched)]),
        ["test_removed a.rs:2 works"]
    );
    let reason = ignored.replace("#[ignore]", "#[ignore = \"slow\"]");
    assert_eq!(changes(&[("a.rs", &ignored)], &[("a.rs", &reason)]), none);

    let test = "it.skip('works', () => {\n  expect(a()).toBe(1);\n});\n";
    let nested = "describe('all', () => {\n  it.skip('works', () => {\n    expect(a()).toBe(1);\n  });\n});\n";
    assert_eq!(changes(&[("a.ts", test)], &[("b.tsx", nested)]), none);
    // What comes after a raw string that closes mid-line is its own.
    let page =
        "#[test]\nfn page() {\n    assert_eq!(render(), r#\"\n<p>hi</p>\"#);\n    after();\n}\n";
    let more = format!("{page}\n#[test]\nfn new() {{\n    b();\n}}\n");
    assert_eq!(changes(&[("a.rs", page)], &[("a.rs", &more)]), none);

    let two = |a: &str, b: &str| format!("{a}('works', () => a());\n\n{b}('works', () => b());\n");
    assert_eq!(
        changes(
            &[("a.js", &two("it", "it.skip"))],
            &[("a.js", &two("it.skip", "it"))]
        ),
        ["skip_added a.js:1 works"]
    );
}

/// Whether a commit from the file `old` to `new` edits the test `name`.
fn edits(path: &str, old: &str, new: &str, name: &str) -> Option<bool> {
    edited(&patch(&[(path, old)], &[(path, new)]), name)
}

/// case neighbour, case lane-helper, case unknown-test: a failed test is
/// the lane's when a line of it or of a helper in its file changed, not
/// when another test was added, changed or removed; a name the file does
/// not define is not known.
#[test]
fn an_edited_test_is_told_from_its_neighbours() {
    let at = |new: &str, name| edits("tests/it.rs", RS, new, name);
    let body = RS.replace("1 + 1", "1 + 2");
    assert_eq!(at(&body, "adds"), Some(true));
    assert_eq!(at(&body, "it::adds"), Some(true));
    assert_eq!(at(&body, "lists"), Some(false));
    assert_eq!(at(&body, "it::shows"), Some(false));
    for unknown in ["adds::case_1", "it::re_adds", "sum", "helper"] {
        assert_eq!(at(&body, unknown), None, "{unknown}");
    }
    let marked = RS.replace("#[test]\nfn adds", "#[test]\n#[ignore]\nfn adds");
    assert_eq!(at(&marked, "adds"), Some(true));
    assert_eq!(at(&marked, "shows"), Some(false));

    let helper = RS.replace("n > 0", "n > 1");
    assert_eq!(at(&helper, "lists"), Some(true));

    let new = "/// More.\n#[test]\nfn new() {\n    let n = 1;\n    assert_eq!(n, 1);\n}\n\n";
    let added = RS.replace("#[test]\nfn adds", &format!("{new}#[test]\nfn adds"));
    for (old, now) in [(RS, &*added), (&added, RS)] {
        assert_eq!(edits("tests/it.rs", old, now, "adds"), Some(false));
        assert_eq!(edits("tests/it.rs", old, now, "shows"), Some(false));
    }
    assert_eq!(at(&added, "new"), Some(true));
    assert_eq!(at(RS, "adds"), None);
}

/// In a source file only its `#[cfg(test)]` module is the test's file: the
/// code above it is what the test is for.
#[test]
fn code_above_the_test_module_is_not_the_tests() {
    let tests = "    fn two() -> u32 {\n        2\n    }\n\n    #[test]\n    fn adds() {\n        assert_eq!(add(), two());\n    }\n";
    let file = |sum: &str, tests: &str| {
        format!("fn add() -> u32 {{\n    {sum}\n}}\n\n#[cfg(test)]\nmod tests {{\n{tests}}}\n")
    };
    let old = file("1 + 1", tests);
    let at = |new: &str| edits("src/lib.rs", &old, new, "tests::adds");
    assert_eq!(at(&file("2", tests)), Some(false));
    assert_eq!(at(&file("1 + 1", &tests.replace("  2", "  3"))), Some(true));
}

#[test]
fn an_edited_vitest_test_is_named_by_its_title() {
    let test = |title: &str, n: u32| {
        format!("  it('{title}', () => {{\n    expect(add()).toBe({n});\n  }});\n")
    };
    let file = |one: u32, two: u32| {
        format!(
            "describe('sums', () => {{\n{}\n{}}});\n",
            test("adds one", one),
            test("adds two", two)
        )
    };
    let at = |name| edits("src/a.test.ts", &file(1, 2), &file(1, 3), name);
    assert_eq!(at("src/a.test.ts > sums > adds one"), Some(false));
    assert_eq!(at("src/a.test.ts > sums > adds two"), Some(true));
    assert_eq!(at("src/a.test.ts > sums > adds 3"), None);
}
