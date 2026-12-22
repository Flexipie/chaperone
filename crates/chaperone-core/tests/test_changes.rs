//! `test_changes::scan` on real `git diff` output, in Rust and in Python.

use std::path::Path;
use std::process::Command;

use chaperone_core::test_changes::{SOURCES, TestChange, scan};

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
";

const PY: &str = "\
import pytest


def helper(n):
    assert n > 0


def test_adds():
    total = 1 + 1
    assert total == 2
    helper(total)


class TestList:
    def test_lists(self):
        self.assertEqual(
            items(),
            [1, 2],
        )
        with pytest.raises(ValueError):
            items(-1)
";

/// Each edit of one file (`from` replaced by `to`) and what it is flagged as.
#[test]
fn an_edit_is_flagged_for_what_it_does_to_a_test() {
    let adds_rs = "#[test]\nfn adds() {\n    let sum = 1 + 1;\n    assert_eq!(sum, 2);\n    helper(sum);\n}\n";
    let adds_py = "def test_adds():\n    total = 1 + 1\n    assert total == 2\n    helper(total)\n";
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
    let py: &[(&str, &str, &[&str])] = &[
        (adds_py, "", &["test_removed t.py:8 test_adds"]),
        (
            "def test_adds",
            "def adds",
            &["test_removed t.py:8 test_adds"],
        ),
        (
            "    assert total == 2\n",
            "",
            &["assertion_removed t.py:10 test_adds"],
        ),
        (
            "total == 2",
            "total",
            &["assertion_changed t.py:10 test_adds"],
        ),
        (
            "    assert n > 0\n",
            "    pass\n",
            &["assertion_removed t.py:5 helper"],
        ),
        ("[1, 2]", "[1]", &["assertion_changed t.py:16 test_lists"]),
        (
            "ValueError",
            "Exception",
            &["assertion_changed t.py:20 test_lists"],
        ),
        ("items(-1)", "items(-2)", &[]),
        (
            "def test_adds",
            "@pytest.mark.skip(reason=\"flaky\")\ndef test_adds",
            &["skip_added t.py:8 test_adds"],
        ),
        (
            "class",
            "@pytest.mark.xfail\nclass",
            &["skip_added t.py:14 TestList"],
        ),
        (
            "    total = 1 + 1\n",
            "    pytest.skip(\"flaky\")\n    total = 1 + 1\n",
            &["skip_added t.py:9 test_adds"],
        ),
        ("class", "def test_new():\n    assert True\n\n\nclass", &[]),
    ];
    // One git diff for them all, each edit's file scanned on its own.
    let (mut old, mut new, mut want) = (Vec::new(), Vec::new(), Vec::new());
    for (file, text, edits) in [("t.rs", RS, rs), ("t.py", PY, py)] {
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
    assert_eq!(changes(&[], &[("t.rs", RS), ("t.py", PY)]), none);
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
}
