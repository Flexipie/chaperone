//! `check run` through the binary: `diff` measures the lane's commit in its
//! worktree, `tests` runs the base profile's commands in a checkout of it;
//! each writes one harness check, or nothing.

mod common;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use chaperone_core::ledger::{Actor, EventKind, Evidence, Ledger, Mutation, lock_lane};
use chaperone_core::slot::{self, Entry, Held};
use common::git_with as git;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

/// The exit code, and `data` on success or `error` on a refusal.
fn run(db: &Path, args: &[&str]) -> (i32, Value) {
    let mut cmd = Command::new(BIN);
    cmd.arg("--db").arg(db).args(args);
    cmd.env("PATH", common::path())
        .env("CHAPERONE_SLOT_DIR", slots(db))
        .env_remove("CHAPERONE_SLOT");
    if args != ["migrate"] {
        cmd.args(["--agent", "a", "--session", "s"]);
    }
    let out = cmd.output().unwrap();
    let ok = out.status.success();
    let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
    (
        out.status.code().unwrap(),
        v[if ok { "data" } else { "error" }].clone(),
    )
}

fn events(db: &Path) -> i64 {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .unwrap()
}

/// A ledger and a repo `wt` in `dir` with one commit, whose sha it returns.
fn setup(dir: &Path) -> String {
    let wt = dir.join("wt");
    std::fs::create_dir(&wt).unwrap();
    git(&wt, &["init", "-q", "-b", "main"], &[("lib.rs", b"a\nb\n")]);
    git(&wt, &["add", "."], &[]);
    git(&wt, &["commit", "-qm", "base"], &[]);
    assert_eq!(run(&dir.join("ledger.db"), &["migrate"]).0, 0);
    git(&wt, &["rev-parse", "HEAD"], &[])
}

/// The tier `check run diff` gives a commit, by the base profile's `[risk]`:
/// low only when every file is low, high over low, the harness's own rules
/// and files over the profile, and the lane's copy of the profile unread.
/// A bad `[risk]` refuses, and a diff from before the tier measures again.
#[test]
fn the_tier_comes_from_the_base_profile() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let (db, wt) = (dir.path().join("ledger.db"), dir.path().join("wt"));
    let base = |profile: &str| {
        git(&wt, &["checkout", "-q", "main"], &[]);
        let test = b"#[test]\nfn a() {\n    assert!(x());\n}\n";
        let files: &[(&str, &[u8])] = &[
            (".chaperone/profile.toml", profile.as_bytes()),
            ("tests/a.rs", test),
        ];
        git(&wt, &["add", "."], files);
        git(&wt, &["commit", "-q", "--allow-empty", "-m", "base"], &[]);
        git(
            &wt,
            &["update-ref", "refs/remotes/origin/main", "main"],
            &[],
        );
    };
    let id = lane(
        &db,
        &["--worktree", wt.to_str().unwrap(), "--branch", "feat"],
    );
    let diff = ["check", "run", "diff", "--work", &id];
    let risk = |files: &[(&str, &[u8])]| {
        git(&wt, &["checkout", "-qB", "feat", "main"], &[]);
        git(&wt, &["add", "."], files);
        let why = "feat\n\nTest-change: tests/a.rs r";
        git(&wt, &["commit", "-qm", why], &[]);
        let (code, out) = run(&db, &diff);
        assert_eq!(code, 0, "{out}");
        let r = out["payload"]["risk"].clone();
        let text = |k: &str| r[k].as_str().unwrap().to_string();
        (text("tier"), text("why"), text("orchestrator"))
    };
    let is = |tier: &str, why: &str, by: &str| (tier.into(), why.into(), by.into());

    base("[tests]\ncommands = [[\"true\"]]\n");
    let none = is("medium", "\"docs/a.md\" is not in [risk] low", "low");
    assert_eq!(risk(&[("docs/a.md", b"x\n")]), none);

    base(
        "[risk]\nlow = [\"docs/**\", \"tests/**\", \".github/**\", \".chaperone/**\"]\n\
         high = [\"docs/contract.md\"]\norchestrator = \"medium\"\n",
    );
    let low = is("low", "every file is in [risk] low", "medium");
    assert_eq!(risk(&[("docs/a.md", b"x\n")]), low);
    for (files, tier, why) in [
        (
            &[("docs/a.md", &b"x\n"[..]), ("src/b.rs", b"x\n")][..],
            "medium",
            "\"src/b.rs\" is not in [risk] low",
        ),
        (
            &[("docs/contract.md", b"x\n")],
            "high",
            "\"docs/contract.md\" is in [risk] high",
        ),
        (
            &[(".github/workflows/ci.yml", b"x\n")],
            "high",
            "\".github/workflows/ci.yml\" is always high",
        ),
        (
            &[(".chaperone/profile.toml", b"[risk]\nlow = [\"**\"]\n")],
            "high",
            "\".chaperone/profile.toml\" is always high",
        ),
        (
            &[("tests/a.rs", b"fn a() {}\n")],
            "high",
            "test_removed in \"tests/a.rs\"",
        ),
        (
            &[("tests/a.rs", b"#[test]\nfn a() {\n    x();\n}\n")],
            "high",
            "assertion_removed in \"tests/a.rs\"",
        ),
        (
            &[(
                "tests/a.rs",
                b"#[test]\n#[ignore]\nfn a() {\n    assert!(x());\n}\n",
            )],
            "high",
            "skip_added in \"tests/a.rs\"",
        ),
        (
            &[("tests/a.rs", b"#[test]\nfn a() {\n    assert!(y());\n}\n")],
            "medium",
            "assertion_changed in \"tests/a.rs\"",
        ),
    ] {
        assert_eq!(risk(files), is(tier, why, "medium"));
    }

    let conn = rusqlite::Connection::open(&db).unwrap();
    let old = "UPDATE events SET payload_json = json_set(json_remove(payload_json, '$.risk'),
        '$.profile', replace(payload_json->>'profile', '+risk1', ''))
        WHERE payload_json->>'check' = 'diff'";
    conn.execute(old, []).unwrap();
    let again = run(&db, &diff).1;
    assert_eq!(again["replayed"], false);
    assert_eq!(again["payload"]["risk"]["tier"], "medium");

    for bad in ["lows = []", "orchestrator = \"high\"", "low = \"docs/**\""] {
        base(&format!("[risk]\n{bad}\n"));
        let before = events(&db);
        let (code, err) = run(&db, &diff);
        assert!(code != 0 && err["code"] == "invalid_input", "{bad}: {err}");
        assert_eq!(events(&db), before, "{bad}");
    }
}

/// A new lane claimed with these flags; its id.
fn lane(db: &Path, claim: &[&str]) -> String {
    let id = run(db, &["work", "create", "--title", "t"]).1["id"].to_string();
    let stamp = claim.iter().position(|a| *a == "--pipeline");
    let mut args = claim.to_vec();
    if let Some(i) = stamp {
        args.drain(i..i + 2);
    }
    assert_eq!(run(db, &[&["work", "claim", &id][..], &args].concat()).0, 0);
    if let Some(i) = stamp {
        common::restamp(db, id.parse().unwrap(), claim[i + 1]);
    }
    id
}

/// A diff recorded before `code_lines` counted added lines only (no
/// measure in its `profile`, no `removed_code`) does not replay: the same
/// commit measures again.
#[test]
fn an_old_measure_does_not_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (base, db, wt) = (
        setup(dir.path()),
        dir.path().join("ledger.db"),
        dir.path().join("wt"),
    );
    git(&wt, &["update-ref", "refs/remotes/origin/main", &base], &[]);
    git(&wt, &["checkout", "-qb", "feat"], &[("lib.rs", b"a\nc\n")]);
    git(&wt, &["commit", "-qam", "feat"], &[]);
    let id = lane(
        &db,
        &["--worktree", wt.to_str().unwrap(), "--branch", "feat"],
    );
    let diff = ["check", "run", "diff", "--work", &id];
    assert_eq!(run(&db, &diff).0, 0);
    let conn = rusqlite::Connection::open(&db).unwrap();
    let old = "UPDATE events SET payload_json = json_set(json_remove(payload_json, '$.profile',
        '$.removed_code'), '$.code_lines', 2) WHERE payload_json->>'check' = 'diff'";
    conn.execute(old, []).unwrap();
    let (code, again) = run(&db, &diff);
    assert_eq!(code, 0, "{again}");
    let p = &again["payload"];
    let got = (&again["replayed"], &p["code_lines"], &p["removed_code"]);
    assert_eq!(got, (&json!(false), &json!(1), &json!(1)));
}

/// The branch tip is measured exactly against the remote base, past a
/// local branch named like it, while a later layer is checked out; the same
/// commit replays, a reworded one and a return to the first append; docs
/// and lines git does not count are no code lines, a lock file's are.
#[test]
fn a_run_measures_the_lane_commit() {
    let dir = tempfile::tempdir().unwrap();
    let (base, db, wt) = (
        setup(dir.path()),
        dir.path().join("ledger.db"),
        dir.path().join("wt"),
    );
    git(&wt, &["update-ref", "refs/remotes/origin/main", &base], &[]);
    let files: &[(&str, &[u8])] = &[
        ("lib.rs", b"a\nc\nd\n"),
        ("docs/n.md", b"x\n"),
        ("blob.bin", &[0, 1]),
    ];
    git(&wt, &["checkout", "-qb", "feat"], files);
    git(&wt, &["add", "."], &[]);
    git(&wt, &["commit", "-qm", "feat"], &[]);
    let (tip, tree) = (
        git(&wt, &["rev-parse", "HEAD"], &[]),
        git(&wt, &["rev-parse", "HEAD^{tree}"], &[]),
    );
    // A local branch that `origin/main` alone would name first.
    git(&wt, &["branch", "origin/main", &tip], &[]);
    git(&wt, &["checkout", "-qb", "layer-2"], &[]);
    git(&wt, &["commit", "-q", "--allow-empty", "-m", "two"], &[]);
    let claim = |branch| ["--worktree", wt.to_str().unwrap(), "--branch", branch];
    let id = lane(&db, &claim("feat"));
    let diff = ["check", "run", "diff", "--work", &id];
    let (code, first) = run(&db, &diff);
    assert_eq!(code, 0, "{first}");
    let mut p = first["payload"].clone();
    let producer = p.as_object_mut().unwrap().remove("producer").unwrap();
    let evidence = p.as_object_mut().unwrap().remove("evidence_ref").unwrap();
    assert!(
        p.as_object_mut()
            .unwrap()
            .remove("elapsed_ms")
            .unwrap()
            .is_u64()
    );
    let want = json!({"check": "diff", "outcome": "ran", "head_sha": tip, "tree": tree,
        "base": "origin/main", "profile": "added+tc1+risk1+req1+dep1+why1", "files": 3, "added": 3, "removed": 1, "code_lines": 2, "removed_code": 1,
        "test_lines": 0, "changes_code": true, "uncounted_files": 1, "asset_files": 0, "files_truncated": false,
        "test_changes": 0, "test_changes_list": [], "test_changes_truncated": false,
        "risk": {"tier": "medium", "why": "\"blob.bin\" is not in [risk] low", "orchestrator": "low"},
        "required_reviews": [], "deploy_order": [], "machine": {"name": "local", "system": std::env::consts::OS}});
    assert_eq!(p, want);
    assert_eq!(producer["kind"], "harness");
    assert!(producer["bin"].as_str().unwrap().ends_with("/chaperone"));
    assert!(
        producer["version"]
            .as_str()
            .unwrap()
            .starts_with(env!("CARGO_PKG_VERSION"))
    );
    let list = Evidence::beside(&db)
        .get(evidence.as_str().unwrap())
        .unwrap();
    let rows: Vec<Value> = list
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let rows: Vec<_> = rows
        .iter()
        .map(|f| json!([f["path"], f["added"], f["removed"]]))
        .collect();
    let want = [
        json!(["blob.bin", null, null]),
        json!(["docs/n.md", 1, 0]),
        json!(["lib.rs", 2, 1]),
    ];
    assert_eq!(rows, want);

    let event = |want_replayed: bool| {
        let got = run(&db, &diff).1;
        assert_eq!(got["replayed"], want_replayed, "{got}");
        (got["event_id"].clone(), got["payload"]["head_sha"].clone())
    };
    assert_eq!(event(true).0, first["event_id"]);
    git(&wt, &["checkout", "-q", "feat"], &[]);
    git(&wt, &["commit", "-q", "--amend", "-m", "reworded"], &[]);
    let reworded = git(&wt, &["rev-parse", "HEAD"], &[]);
    let (second, head) = event(false);
    assert_eq!(head, reworded);
    git(&wt, &["reset", "-q", "--hard", &tip], &[]);
    let (third, head) = event(false);
    assert_eq!(head, tip);
    assert!(third != first["event_id"] && third != second);

    let attributes: &[(&str, &[u8])] = &[(".git/info/attributes", b"README.md -diff\n")];
    git(&wt, &["checkout", "-qb", "docs", &base], attributes);
    let docs: &[(&str, &[u8])] = &[
        ("docs/a.md", b"x\n"),
        ("README.md", b"r\n"),
        ("Cargo.lock", b"l\n"),
    ];
    git(&wt, &["add", "."], docs);
    git(&wt, &["commit", "-qm", "docs only"], &[]);
    let id = lane(&db, &claim("docs"));
    let p = &run(&db, &["check", "run", "diff", "--work", &id]).1["payload"];
    let got = ["files", "uncounted_files", "code_lines", "changes_code"].map(|k| &p[k]);
    assert_eq!(got, [&json!(3), &json!(1), &json!(1), &json!(true)]);

    git(&wt, &["checkout", "-qb", "prompt", &base], &[]);
    git(&wt, &["add", "."], &[("pipelines/p.md", b"x\n")]);
    git(&wt, &["commit", "-qm", "prompt"], &[]);
    let id = lane(&db, &claim("prompt"));
    let measured = || {
        let p = &run(&db, &["check", "run", "diff", "--work", &id]).1["payload"];
        [
            p["code_lines"].clone(),
            p["changes_code"].clone(),
            p["profile_base"].clone(),
        ]
    };
    assert_eq!(measured(), [json!(0), json!(false), Value::Null]);
    git(&wt, &["checkout", "-q", "main"], &[]);
    let profile: &[(&str, &[u8])] = &[(
        ".chaperone/profile.toml",
        b"[diff]\ncode = [\"pipelines/**\"]\n",
    )];
    git(&wt, &["add", "."], profile);
    git(&wt, &["commit", "-qm", "profile"], &[]);
    git(
        &wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    let at = json!({"ref": "origin/main", "commit": git(&wt, &["rev-parse", "HEAD"], &[])});
    git(&wt, &["checkout", "-q", "prompt"], &[]);
    assert_eq!(measured(), [json!(1), json!(true), at]);
}

/// Code files a base profile's `[size] tests` glob names count as test
/// lines, not code lines; they are still code. A `[size]` that does not
/// load is refused and writes nothing, as is a size waiver for a lane
/// with no worktree to read its commit in.
#[test]
fn test_files_are_test_lines() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt) = (dir.path().join("ledger.db"), dir.path().join("wt"));
    setup(dir.path());
    let profile: &[(&str, &[u8])] = &[(
        ".chaperone/profile.toml",
        b"[size]\ntests = [\"tests/**\"]\n",
    )];
    git(&wt, &["add", "."], profile);
    git(&wt, &["commit", "-qm", "profile"], &[]);
    git(
        &wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    let tests = "t\n".repeat(401);
    let files: &[(&str, &[u8])] = &[("lib.rs", b"a\nb\nc\n"), ("tests/t.rs", tests.as_bytes())];
    git(&wt, &["checkout", "-qb", "feat"], files);
    git(&wt, &["add", "."], &[]);
    git(&wt, &["commit", "-qm", "feat"], &[]);
    let id = lane(
        &db,
        &["--worktree", wt.to_str().unwrap(), "--branch", "feat"],
    );
    let p = &run(&db, &["check", "run", "diff", "--work", &id]).1["payload"];
    let got = ["code_lines", "test_lines", "changes_code"].map(|k| &p[k]);
    assert_eq!(got, [&json!(1), &json!(401), &json!(true)]);

    git(&wt, &["checkout", "-q", "main"], &[]);
    let bad: &[(&str, &[u8])] = &[(".chaperone/profile.toml", b"[size]\ntest = [\"t/**\"]\n")];
    git(&wt, &["add", "."], bad);
    git(&wt, &["commit", "-qm", "bad"], &[]);
    git(
        &wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(&wt, &["checkout", "-q", "feat"], &[]);
    let before = events(&db);
    let (code, err) = run(&db, &["check", "run", "diff", "--work", &id]);
    assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("unknown field `test`"),
        "{err}"
    );
    assert_eq!(events(&db), before);

    let bare = lane(&db, &["--pipeline", "lean7"]);
    let waive = [
        "check", "waive", "size", "--work", &bare, "--lines", "5", "--reason", "r",
    ];
    let (code, err) = run(&db, &waive);
    assert_eq!(code, 1, "{err}");
    assert!(
        err["message"].as_str().unwrap().contains("has no worktree"),
        "{err}"
    );
    assert_eq!(events(&db), before + 2, "the lane's create and claim only");
}

/// A binary file an `[assets]` glob names, added or deleted, is an asset,
/// not uncounted; a binary no glob names, text an attributes rule hides and
/// any file once the diff changes a `.gitattributes` stay uncounted; a text
/// file a glob names keeps its lines; no table behaves as before, and a
/// table that does not load is refused and writes nothing.
#[test]
fn assets_are_named_not_uncounted() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt) = (dir.path().join("ledger.db"), dir.path().join("wt"));
    setup(dir.path());
    let base = |profile: &[u8]| {
        git(&wt, &["checkout", "-q", "main"], &[]);
        git(&wt, &["add", "."], &[(".chaperone/profile.toml", profile)]);
        git(&wt, &["commit", "-qm", "profile"], &[]);
        git(
            &wt,
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
            &[],
        );
        git(&wt, &["checkout", "-q", "feat"], &[]);
        git(&wt, &["rebase", "-q", "main"], &[]);
    };
    git(&wt, &["add", "."], &[("old.png", b"\0old")]);
    git(&wt, &["commit", "-qm", "old"], &[]);
    git(&wt, &["checkout", "-qb", "feat"], &[]);
    base(b"[assets]\nglobs = [\"**/*.png\", \"*.svg\", \"*.txt\"]\n");
    let attributes: &[(&str, &[u8])] = &[(".git/info/attributes", b"hidden.txt -diff\n")];
    git(&wt, &["rm", "-q", "old.png"], attributes);
    let files: &[(&str, &[u8])] = &[
        ("img/a.png", b"\x89PNG\0\x01"),
        ("blob.bin", b"\0\x01"),
        ("icon.svg", b"<svg/>\n"),
        ("hidden.txt", b"fn x() {}\n"),
    ];
    git(&wt, &["add", "."], files);
    git(&wt, &["commit", "-qm", "feat"], &[]);
    let id = lane(
        &db,
        &["--worktree", wt.to_str().unwrap(), "--branch", "feat"],
    );
    let diff = ["check", "run", "diff", "--work", &id];
    let measured = || {
        let (code, data) = run(&db, &diff);
        assert_eq!(code, 0, "{data}");
        let p = &data["payload"];
        let got = ["asset_files", "uncounted_files", "code_lines"].map(|k| p[k].clone());
        (
            got,
            p["evidence_ref"].as_str().unwrap_or_default().to_string(),
        )
    };
    let (got, evidence) = measured();
    assert_eq!(got, [json!(2), json!(2), json!(1)]);
    let list = Evidence::beside(&db).get(&evidence).unwrap();
    let marked: Vec<_> = list
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|r| r["asset"] == true)
        .map(|r| r["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(marked, ["img/a.png", "old.png"]);

    git(
        &wt,
        &["add", "."],
        &[("img/.gitattributes", b"*.png binary\n")],
    );
    git(&wt, &["commit", "-qm", "attributes"], &[]);
    assert_eq!(measured().0, [json!(0), json!(4), json!(2)]);

    base(b"[size]\ntests = []\n");
    assert_eq!(measured().0, [json!(0), json!(4), json!(2)]);

    base(b"[assets]\nglob = [\"*.png\"]\n");
    let before = events(&db);
    let (code, err) = run(&db, &diff);
    assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("unknown field `glob`"),
        "{err}"
    );
    assert_eq!(events(&db), before);
}

/// A commit that changes a file a base profile's companion rule names
/// without one it needs is refused and writes nothing; the needed file, or
/// a lane commit's `No-companion` trailer naming the rule and why, passes. A rule
/// with an empty list does not load.
#[test]
fn a_companion_rule_needs_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt) = (dir.path().join("ledger.db"), dir.path().join("wt"));
    setup(dir.path());
    let rule = "[[companions]]\nname = \"contract\"\nwhen = [\"*.rs\"]\n";
    let profile = format!("{rule}needs = [\"docs/contract.md\"]\n");
    git(
        &wt,
        &["add", "."],
        &[(".chaperone/profile.toml", profile.as_bytes())],
    );
    git(&wt, &["commit", "-qm", "profile"], &[]);
    git(
        &wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(
        &wt,
        &["checkout", "-qb", "feat"],
        &[("lib.rs", b"changed\n")],
    );
    git(&wt, &["commit", "-qam", "code"], &[]);
    let id = lane(
        &db,
        &["--worktree", wt.to_str().unwrap(), "--branch", "feat"],
    );
    let diff = ["check", "run", "diff", "--work", &id];
    let before = events(&db);
    let (code, err) = run(&db, &diff);
    assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
    let why = "companion rule contract: lib.rs changed but not docs/contract.md";
    assert!(err["message"].as_str().unwrap().contains(why), "{err}");
    assert_eq!(events(&db), before);

    let bare = "skip\n\nNo-companion: contract";
    git(&wt, &["commit", "-q", "--allow-empty", "-m", bare], &[]);
    assert_eq!(run(&db, &diff).0, 1, "a waiver needs a why");
    git(&wt, &["reset", "-q", "--hard", "HEAD~1"], &[]);
    let folded = "skip\n\nNo-companion: other because\n contract is named on a continuation";
    git(&wt, &["commit", "-q", "--allow-empty", "-m", folded], &[]);
    assert_eq!(run(&db, &diff).0, 1, "a continuation line waives nothing");
    git(&wt, &["reset", "-q", "--hard", "HEAD~1"], &[]);
    let long = dir.path().join("long");
    let text = format!("skip\n\nNo-companion: contract {}", "x".repeat(1 << 20));
    std::fs::write(&long, text).unwrap();
    let file = long.to_str().unwrap();
    git(&wt, &["commit", "-q", "--allow-empty", "-F", file], &[]);
    let (code, err) = run(&db, &diff);
    assert_eq!(code, 1, "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("over the output limit")
    );
    git(&wt, &["reset", "-q", "--hard", "HEAD~1"], &[]);
    let waive = "skip\n\nNo-companion: contract no behaviour change";
    git(&wt, &["commit", "-q", "--allow-empty", "-m", waive], &[]);
    assert_eq!(run(&db, &diff).0, 0);
    git(&wt, &["reset", "-q", "--hard", "HEAD~1"], &[]);
    assert_eq!(run(&db, &diff).0, 1);
    git(&wt, &["add", "."], &[("docs/contract.md", b"x\n")]);
    git(&wt, &["commit", "-qm", "doc"], &[]);
    assert_eq!(run(&db, &diff).0, 0);

    git(&wt, &["checkout", "-q", "main"], &[]);
    let needs = "needs = [\"docs/contract.md\"]\n";
    let bad = [
        format!("{rule}needs = []\n"),
        rule.replace("contract", "a b") + needs,
        rule.replace("contract", "a:b") + needs,
        rule.replace("contract", "") + needs,
    ];
    for profile in bad {
        let files: &[(&str, &[u8])] = &[(".chaperone/profile.toml", profile.as_bytes())];
        git(&wt, &["add", "."], files);
        git(&wt, &["commit", "-qm", "bad"], &[]);
        git(
            &wt,
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
            &[],
        );
        let (code, err) = run(&db, &diff);
        assert_eq!(code, 1, "{profile}: {err}");
        let message = err["message"].as_str().unwrap();
        assert!(
            message.contains("non-empty `when` and `needs`"),
            "{profile}: {err}"
        );
    }
}

/// A commit that removes a test or changes a snapshot (a default's or one the base
/// profile names) is refused and writes nothing until each file has a lane
/// commit's `Test-change` trailer with a why, which the payload then holds;
/// a new test and a new snapshot need none. A `[test_changes]` that does not
/// load is refused.
#[test]
fn a_test_change_needs_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt) = (dir.path().join("ledger.db"), dir.path().join("wt"));
    setup(dir.path());
    let base = |profile: &[u8]| {
        let files: &[(&str, &[u8])] = &[
            (".chaperone/profile.toml", profile),
            (
                "lib.rs",
                b"fn a() {}\n\n#[test]\nfn works() {\n    assert!(a());\n}\n",
            ),
            ("snapshots/help.txt", b"a\n"),
            ("s/old.snap", b"a\n"),
        ];
        git(&wt, &["add", "."], files);
        git(&wt, &["commit", "-qm", "profile"], &[]);
        let to = ["update-ref", "refs/remotes/origin/main", "HEAD"];
        git(&wt, &to, &[]);
    };
    base(b"[test_changes]\nsnapshots = [\"snapshots/**\"]\n");
    git(&wt, &["checkout", "-qb", "feat"], &[]);
    let id = lane(
        &db,
        &["--worktree", wt.to_str().unwrap(), "--branch", "feat"],
    );
    let diff = ["check", "run", "diff", "--work", &id];
    let refused = || {
        let before = events(&db);
        let (code, err) = run(&db, &diff);
        assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
        assert_eq!(events(&db), before);
        err["message"].as_str().unwrap().to_string()
    };
    let new: &[(&str, &[u8])] = &[
        ("new.rs", b"#[test]\nfn new() {\n    assert!(true);\n}\n"),
        ("s/new.snap", b"a\n"),
    ];
    git(&wt, &["add", "."], new);
    git(&wt, &["commit", "-qm", "add"], &[]);
    let (code, out) = run(&db, &diff);
    assert_eq!(
        (code, &out["payload"]["test_changes"]),
        (0, &json!(0)),
        "{out}"
    );

    let files: &[(&str, &[u8])] = &[
        ("lib.rs", b"fn a() {}\n"),
        ("snapshots/help.txt", b"a\nb\n"),
    ];
    git(&wt, &["rm", "-q", "s/old.snap"], files);
    git(&wt, &["commit", "-qam", "change"], &[]);
    let why = refused();
    let all = "test changes need a reason: test_removed lib.rs:4 works; \
               snapshot_changed s/old.snap; snapshot_changed snapshots/help.txt; add a trailer";
    assert!(why.contains(all), "{why}");
    let bare = "why\n\nTest-change: lib.rs\nTest-change: s/old.snap unused\n\
                Test-change: snapshots/help.txt a new flag";
    git(&wt, &["commit", "-q", "--allow-empty", "-m", bare], &[]);
    let why = refused();
    assert!(
        why.contains("reason: test_removed lib.rs:4 works; add"),
        "{why}"
    );
    let given = "why\n\nTest-change: lib.rs works tested nothing";
    git(&wt, &["commit", "-q", "--allow-empty", "-m", given], &[]);
    let (code, out) = run(&db, &diff);
    assert_eq!(code, 0, "{out}");
    let p = &out["payload"];
    assert_eq!(p["test_changes"], 3);
    let snapshot = |path: &str, why: &str| json!({"kind": "snapshot_changed", "path": path, "line": null, "name": null, "reason": why});
    let list = json!([
        {"kind": "test_removed", "path": "lib.rs", "line": 4, "name": "works",
         "reason": "works tested nothing"},
        snapshot("s/old.snap", "unused"),
        snapshot("snapshots/help.txt", "a new flag"),
    ]);
    assert_eq!(p["test_changes_list"], list);

    git(&wt, &["checkout", "-q", "main"], &[]);
    base(b"[test_changes]\nsnapshot = []\n");
    git(&wt, &["checkout", "-q", "feat"], &[]);
    let why = refused();
    assert!(why.contains("unknown field `snapshot`"), "{why}");
}

/// Nothing to measure, git that fails and a run already on the lane are
/// refused and write nothing; once a lane has a harness check its worktree
/// may not move, while a lane without one still may.
#[test]
fn refusals_write_nothing_and_the_worktree_freezes() {
    let dir = tempfile::tempdir().unwrap();
    let (base, db) = (setup(dir.path()), dir.path().join("ledger.db"));
    let wt = dir.path().join("wt").to_str().unwrap().to_string();
    let (empty, gone) = (dir.path().to_str().unwrap(), format!("{wt}/gone"));
    // `rel` stands for a relative path an older binary let a claim store.
    for (claim, why) in [
        (&[][..], "has no worktree to measure"),
        (&["rel"], "has no worktree to measure"),
        (&["--worktree", &gone], "has no worktree to measure"),
        (&["--worktree", empty], "could not read the commit in"),
        (&["--worktree", &wt], "could not diff"),
    ] {
        let id = lane(&db, if claim == ["rel"] { &[] } else { claim });
        if claim == ["rel"] {
            let conn = rusqlite::Connection::open(&db).unwrap();
            let sql = "UPDATE lanes SET worktree_path = 'wt' WHERE id = ?1";
            assert_eq!(conn.execute(sql, [&id]).unwrap(), 1);
        }
        let before = events(&db);
        let (code, err) = run(&db, &["check", "run", "diff", "--work", &id]);
        assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
        assert!(err["message"].as_str().unwrap().contains(why), "{err}");
        assert_eq!(events(&db), before, "{claim:?}");
    }
    assert_eq!(
        run(&db, &["check", "run", "diff", "--work", "99"]).1["code"],
        "not_found"
    );

    let id = lane(&db, &["--worktree", &wt, "--base-sha", &base]);
    let diff = ["check", "run", "diff", "--work", &id];
    let (held, before) = (
        lock_lane(&db, id.parse().unwrap()).unwrap().unwrap(),
        events(&db),
    );
    let (code, err) = run(&db, &diff);
    assert_eq!(
        (code, &err["code"], events(&db)),
        (4, &json!("conflict"), before)
    );
    drop(held);
    assert_eq!(run(&db, &diff).0, 0);

    let (code, err) = run(&db, &["work", "claim", &id, "--worktree", empty]);
    assert!(
        code == 1
            && err["message"]
                .as_str()
                .unwrap()
                .starts_with("worktree_path is frozen")
    );
    let slash = format!("{wt}/");
    assert_eq!(run(&db, &["work", "claim", &id, "--worktree", &slash]).0, 0);
    // The lane had no branch when it was checked: it may set one, once.
    assert_eq!(run(&db, &["work", "claim", &id, "--branch", "one"]).0, 0);
    let err = run(&db, &["work", "claim", &id, "--branch", "other"]).1;
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .starts_with("branch is frozen"),
        "{err}"
    );
    // Lane 4 (the folder that is no repository) never ran a harness check.
    assert_eq!(run(&db, &["work", "claim", "4", "--worktree", &wt]).0, 0);
}

/// A repo whose lane `feat` changes `lib.rs` to `a c`, ignores `built`
/// and carries its own profile that would pass, a ledger and the lane on
/// it; the db, the worktree and the lane's id.
fn tests_lane(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let (db, wt) = (dir.join("ledger.db"), dir.join("wt"));
    setup(dir);
    let own: &[u8] = b"[tests]\ncommands = [[\"true\"]]\n";
    let files: &[(&str, &[u8])] = &[
        (".chaperone/profile.toml", own),
        (".gitignore", b"built\n*.o\n"),
    ];
    git(&wt, &["checkout", "-qb", "feat"], files);
    git(&wt, &["add", "."], &[("lib.rs", b"a\nc\n")]);
    git(&wt, &["commit", "-qm", "feat"], &[]);
    let id = lane(
        &db,
        &["--worktree", wt.to_str().unwrap(), "--branch", "feat"],
    );
    (db, wt, id)
}

/// Points `origin/main` at a new commit on `main` whose profile has these
/// `[tests]` lines, or none, and checks the lane's branch out again.
fn base_tests(wt: &Path, tests: Option<&str>) {
    git(wt, &["checkout", "-q", "main"], &[]);
    match tests {
        Some(t) => {
            let profile = format!("[tests]\n{t}\n");
            git(
                wt,
                &["add", "."],
                &[(".chaperone/profile.toml", profile.as_bytes())],
            )
        }
        None => git(
            wt,
            &["rm", "-q", "--ignore-unmatch", ".chaperone/profile.toml"],
            &[],
        ),
    };
    git(wt, &["commit", "-q", "--allow-empty", "-m", "profile"], &[]);
    git(wt, &["update-ref", "refs/remotes/origin/main", "HEAD"], &[]);
    git(wt, &["checkout", "-q", "feat"], &[]);
}

/// What a run may not change in the lane's repository.
fn lane_repo(wt: &Path) -> [String; 4] {
    [
        "status --porcelain",
        "rev-parse HEAD",
        "for-each-ref",
        "worktree list",
    ]
    .map(|args| git(wt, &args.split(' ').collect::<Vec<_>>(), &[]))
}

/// A pass on the base's commands, in the harness's own checkout of the
/// lane's commit, with the lane's repository untouched and an ignored file
/// the commands made recorded; a failure stops at its command and runs
/// again; a pass replays without running anything.
#[test]
fn tests_run_in_a_checkout_and_a_pass_replays() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = tests_lane(dir.path());
    let (mark, flag) = (dir.path().join("mark"), dir.path().join("flag"));
    let (mark, flag) = (mark.to_str().unwrap(), flag.to_str().unwrap());
    let first = format!(r#"echo run >> {mark}; test ! -e {flag} && grep -qx c lib.rs"#);
    let second = format!(r#"echo \"second $T\" >> {mark}; touch built"#);
    let commands = format!(
        "commands = [[\"sh\", \"-c\", \"{first}\"], [\"sh\", \"-c\", \"{second}\"]]\ntarget_dir = \"T\""
    );
    base_tests(&wt, Some(&commands));
    let tests = ["check", "run", "tests", "--work", &id];
    let marks = || std::fs::read_to_string(dir.path().join("mark")).unwrap_or_default();
    let before = lane_repo(&wt);

    std::fs::write(flag, "").unwrap();
    let (code, failed) = run(&db, &tests);
    assert_eq!(code, 0, "{failed}");
    let p = &failed["payload"];
    let got = (&p["result"], &p["dirty"], &p["commands"][0]["exit"]);
    assert_eq!(got, (&json!("fail"), &Value::Null, &json!(1)));
    assert_eq!(p["commands"].as_array().unwrap().len(), 1);
    assert_eq!(marks(), "run\n");
    let again = run(&db, &tests).1;
    assert_eq!(
        (&again["replayed"], marks().as_str()),
        (&json!(false), "run\nrun\n")
    );

    std::fs::remove_file(flag).unwrap();
    let passed = run(&db, &tests).1;
    let p = &passed["payload"];
    let target = std::path::absolute(dir.path())
        .unwrap()
        .join("targets")
        .join(format!("lane-{id}"));
    assert_eq!(
        marks(),
        format!("run\nrun\nrun\nsecond {}\n", target.display())
    );
    let got = (&p["check"], &p["outcome"], &p["result"], &p["timed_out"]);
    assert_eq!(
        got,
        (
            &json!("tests"),
            &json!("ran"),
            &json!("pass"),
            &json!(false)
        )
    );
    let got = (&p["dirty"], &p["ignored_files"], &p["producer"]["kind"]);
    assert_eq!(got, (&json!(false), &json!(1), &json!("harness")));
    assert_eq!(p["head_sha"], git(&wt, &["rev-parse", "feat"], &[]));
    assert_eq!(p["tree"], git(&wt, &["rev-parse", "feat^{tree}"], &[]));
    assert_eq!(p["profile"].as_str().unwrap().len(), 64);
    assert_eq!(
        (&p["scope"], &p["changed_base"]),
        (&json!("full"), &Value::Null)
    );
    let base = git(&wt, &["rev-parse", "refs/remotes/origin/main"], &[]);
    assert_eq!(
        p["profile_base"],
        json!({"ref": "origin/main", "commit": base})
    );
    let exits: Vec<_> = p["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["exit"])
        .collect();
    assert_eq!(exits, [&json!(0), &json!(0)]);
    let output = Evidence::beside(&db)
        .get(p["evidence_ref"].as_str().unwrap())
        .unwrap();
    let listing = "$ git status --porcelain --untracked-files=normal --ignored\n!! built\n$ [";
    assert!(output.starts_with(listing), "{output}");
    let after = (&p["dirty"], &p["head_moved"], &p["status_cut"]);
    assert_eq!(after, (&json!(false), &json!(false), &json!(false)));
    assert!(
        !dir.path()
            .join("checkouts")
            .join(format!("lane-{id}"))
            .exists()
    );

    let replayed = run(&db, &tests).1;
    assert_eq!(
        (&replayed["replayed"], &replayed["event_id"]),
        (&json!(true), &passed["event_id"])
    );
    assert_eq!(marks().lines().count(), 4);
    assert_eq!(lane_repo(&wt), before);
}

/// With the base's `[tests] changed`, only that argv runs, given the merge
/// base, the head and a file of the changed paths, and the record says so;
/// the lane's own `changed` is not read, a pass replays, and a base moved
/// onto the lane's first commit runs again on that commit's paths.
#[test]
fn changed_tests_run_in_place_of_the_suite() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = tests_lane(dir.path());
    let own = b"[tests]\ncommands = [[\"true\"]]\nchanged = [\"false\"]\n";
    let files: &[(&str, &[u8])] = &[(".chaperone/profile.toml", own), ("other.rs", b"x\n")];
    git(&wt, &["add", "."], files);
    git(&wt, &["commit", "-qm", "own"], &[]);
    let tests = ["check", "run", "tests", "--work", &id];
    let payload = || run(&db, &tests).1["payload"].clone();
    base_tests(&wt, Some(r#"commands = [["true"]]"#));
    let p = payload();
    let got = (&p["scope"], &p["changed_base"], &p["result"]);
    assert_eq!(got, (&json!("full"), &Value::Null, &json!("pass")));

    let out = dir.path().join("out");
    let changed = format!(
        "commands = [[\"false\"]]\nchanged = [\"sh\", \"-c\", \"echo $CHAPERONE_BASE $CHAPERONE_HEAD > {}; cat $CHAPERONE_CHANGED >> {0}\"]",
        out.display()
    );
    base_tests(&wt, Some(&changed));
    let (root, head) = (
        git(&wt, &["merge-base", "main", "feat"], &[]),
        git(&wt, &["rev-parse", "feat"], &[]),
    );
    let passed = run(&db, &tests).1;
    let p = &passed["payload"];
    let got = (&p["scope"], &p["changed_base"], &p["result"]);
    assert_eq!(got, (&json!("changed"), &json!(root), &json!("pass")));
    assert!(
        p["profile"]
            .as_str()
            .unwrap()
            .ends_with(&format!("+{root}"))
    );
    assert_eq!(p["commands"].as_array().unwrap().len(), 1);
    let paths = ".chaperone/profile.toml\n.gitignore\nlib.rs\nother.rs\n";
    let read = || std::fs::read_to_string(&out).unwrap();
    assert_eq!(read(), format!("{root} {head}\n{paths}"));
    std::fs::remove_file(&out).unwrap();
    let again = run(&db, &tests).1;
    assert_eq!(
        (&again["replayed"], &again["event_id"]),
        (&json!(true), &passed["event_id"])
    );
    assert!(!out.exists());

    git(&wt, &["checkout", "-q", "--detach", "feat~1"], &[]);
    let first = git(&wt, &["rev-parse", "HEAD"], &[]);
    let profile = format!("[tests]\n{changed}\n");
    git(
        &wt,
        &["add", "."],
        &[(".chaperone/profile.toml", profile.as_bytes())],
    );
    git(&wt, &["commit", "-qm", "base moved"], &[]);
    git(
        &wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(&wt, &["checkout", "-q", "feat"], &[]);
    let moved = run(&db, &tests).1;
    let got = (&moved["replayed"], &moved["payload"]["changed_base"]);
    assert_eq!(got, (&json!(false), &json!(first)));
    assert_eq!(
        read(),
        format!("{first} {head}\n.chaperone/profile.toml\nother.rs\n")
    );
}

/// The lane repository's hooks and replace refs never reach the checkout,
/// nor does config the caller's environment passes git: the commit's own
/// tree is tested, and run from a relative `--db`.
#[test]
fn tests_ignore_the_lane_repos_hooks_and_replace_refs() {
    let dir = tempfile::tempdir().unwrap();
    let (_, wt, id) = tests_lane(dir.path());
    base_tests(
        &wt,
        Some(
            r#"commands = [["sh", "-c", "test ! -e hooked && test -z \"$GIT_CONFIG_COUNT$GIT_CONFIG_PARAMETERS\" && grep -qx c lib.rs"]]"#,
        ),
    );
    let hook = wt.join(".git/hooks/post-checkout");
    common::program(&hook, "touch hooked\n");
    let (feat, main) = (
        git(&wt, &["rev-parse", "feat"], &[]),
        git(&wt, &["rev-parse", "main~1"], &[]),
    );
    git(&wt, &["replace", &feat, &main], &[]);
    let before = lane_repo(&wt);
    let hooks = wt.join(".git/hooks");
    let mut cmd = Command::new(BIN);
    cmd.env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", &hooks)
        .env(
            "GIT_CONFIG_PARAMETERS",
            format!("'core.hookspath'='{}'", hooks.display()),
        );
    cmd.current_dir(dir.path())
        .args(["--db", "ledger.db", "check", "run", "tests", "--work", &id]);
    cmd.env("CHAPERONE_SLOT_DIR", dir.path().join("ledger.slots"))
        .env_remove("CHAPERONE_SLOT");
    let out = cmd
        .args(["--agent", "a", "--session", "s"])
        .output()
        .unwrap();
    let data: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let p = &data["data"]["payload"];
    assert_eq!(
        (&p["result"], &p["head_sha"]),
        (&json!("pass"), &json!(feat))
    );
    let tree = git(
        &wt,
        &["--no-replace-objects", "rev-parse", "feat^{tree}"],
        &[],
    );
    assert_eq!(p["tree"], tree);
    assert_eq!(lane_repo(&wt), before);
}

/// The base's profile is the one run, not the lane's; a tree the commands
/// dirty, a run past its time and a command killed by a signal fail; a
/// profile with no tests or a bad `[tests]`, a command that cannot start,
/// and a run already on the lane, write nothing.
#[test]
fn tests_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = tests_lane(dir.path());
    let tests = ["check", "run", "tests", "--work", &id];
    let payload = |profile: &str| {
        base_tests(&wt, Some(profile));
        let (code, out) = run(&db, &tests);
        assert_eq!(code, 0, "{out}");
        out["payload"].clone()
    };
    assert_eq!(payload(r#"commands = [["false"]]"#)["result"], "fail");
    let p = payload(r#"commands = [["sh", "-c", "echo x > new.txt"]]"#);
    assert_eq!((&p["result"], &p["dirty"]), (&json!("fail"), &json!(true)));
    for (profile, timed_out) in [
        (
            "commands = [[\"sleep\", \"10\"], [\"true\"]]\ntimeout_secs = 3",
            true,
        ),
        (
            r#"commands = [["sh", "-c", "kill -9 $$"], ["true"]]"#,
            false,
        ),
    ] {
        let p = payload(profile);
        let got = (&p["result"], &p["timed_out"], &p["commands"][0]["exit"]);
        assert_eq!(
            got,
            (&json!("fail"), &json!(timed_out), &Value::Null),
            "{profile}"
        );
        assert_eq!(p["commands"].as_array().unwrap().len(), 1);
    }

    git(&wt, &["add", "."], &[("noexec.sh", b"true\n")]);
    git(&wt, &["commit", "-qm", "script"], &[]);
    for (profile, why) in [
        (None, "no .chaperone/profile.toml on the base"),
        (Some("commands = []"), "no [tests] commands"),
        (
            Some("commands = [[\"true\"]]\nshell = true"),
            "unknown field `shell`",
        ),
        (
            Some("commands = [[\"true\"]]\ntimeout_secs = 0"),
            "timeout_secs must be 1 to 86400",
        ),
        (
            Some("commands = [[\"true\"]]\ntimeout_secs = 9223372036854775807"),
            "timeout_secs must be",
        ),
        (
            Some("commands = [[\"true\"]]\ntarget_dir = \"PATH\""),
            "target_dir must be a variable name",
        ),
        (
            Some("commands = [[\"true\"]]\ntarget_dir = \"t\""),
            "target_dir must be a variable name",
        ),
        (
            Some("commands = [[\"true\"]]\nchanged = []"),
            "[tests] changed must be a non-empty argv",
        ),
        (
            Some(
                "[[tests.suites]]\nname = \"a\"\nneeds = { system = \"windows\" }\ncommands = [[\"true\"]]",
            ),
            "unknown variant `windows`",
        ),
        (
            Some("[[tests.suites]]\nname = \" \"\ncommands = [[\"true\"]]"),
            "each of [[tests.suites]] needs a name",
        ),
        (
            Some(
                "[[tests.suites]]\nname = \"a\"\ncommands = [[\"true\"]]\n[[tests.suites]]\nname = \"a\"\ncommands = [[\"true\"]]",
            ),
            "two of [[tests.suites]] are named \"a\"",
        ),
        (
            Some("[[tests.suites]]\nname = \"a\"\ncommands = []"),
            "each of [[tests.suites]] needs a name",
        ),
        (
            Some(
                "[[tests.suites]]\nname = \"a\"\nneeds = { tools = [\"/bin/sh\"] }\ncommands = [[\"true\"]]",
            ),
            "tool \"/bin/sh\" is not a name",
        ),
        (
            Some("commands = [[\"/no/such/command\"]]"),
            "could not start",
        ),
        (
            Some("commands = [[\"./noexec.sh\"]]"),
            "could not start [\"./noexec.sh\"]: not an executable file",
        ),
        (
            Some("commands = [[\"no-such-tool\"]]"),
            "could not start [\"no-such-tool\"]: not an executable file",
        ),
    ] {
        base_tests(&wt, profile);
        let before = events(&db);
        let (code, err) = run(&db, &tests);
        let got = (code, &err["code"], events(&db));
        assert_eq!(got, (1, &json!("invalid_input"), before), "{profile:?}");
        assert!(err["message"].as_str().unwrap().contains(why), "{err}");
    }

    base_tests(&wt, Some(r#"commands = [["true"]]"#));
    let held = lock_lane(&db, id.parse().unwrap()).unwrap().unwrap();
    let before = events(&db);
    let (code, err) = run(&db, &tests);
    assert_eq!(
        (code, &err["code"], events(&db)),
        (4, &json!("conflict"), before)
    );
    drop(held);
    assert_eq!(payload(r#"commands = [["true"]]"#)["result"], "pass");
}

/// A suite the machine lacks something for is named and never read as passed, also when it is all
/// there is; it runs, on the same commit, once the machine has what it needs.
#[test]
fn a_suite_runs_only_on_a_machine_that_can() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = tests_lane(dir.path());
    std::fs::write(dir.path().join("machines.toml"), "machine = 'box'").unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let path = format!("{}:{}", bin.display(), common::path());
    let tests = || {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&db)
            .args(["check", "run", "tests", "--work", &id])
            .args(["--agent", "a", "--session", "s"])
            .env("PATH", &path)
            .env("CHAPERONE_SLOT_DIR", slots(&db))
            .env_remove("CHAPERONE_SLOT")
            .output()
            .unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["data"].clone()
    };
    let here = std::env::consts::OS;
    let other = if here == "macos" { "linux" } else { "macos" };
    let suite = |name: &str, needs: &str, command: &str| {
        format!(
            "[[tests.suites]]\nname = \"{name}\"\nneeds = {{ {needs} }}\ncommands = [[\"{command}\"]]\n"
        )
    };
    let elsewhere = suite("elsewhere", &format!("system = \"{other}\""), "false");
    let lacks = json!([{"name": "elsewhere",
        "why": format!("needs {other}, this machine is {here}"),
        "needs": {"system": other, "tools": []}}]);

    let own = suite("own", &format!("system = \"{here}\""), "echo");
    base_tests(
        &wt,
        Some(&format!("commands = [[\"true\"]]\n{own}{elsewhere}")),
    );
    let p = tests()["payload"].clone();
    assert_eq!((&p["result"], &p["not_run"]), (&json!("pass"), &lacks));
    let ran: Vec<_> = p["commands"].as_array().unwrap().iter().collect();
    let ran: Vec<_> = ran.iter().map(|c| &c["argv"][0]).collect();
    assert_eq!(ran, ["true", "echo"]);
    assert_eq!(p["machine"], json!({"name": "box", "system": here}));

    // `changed` runs in place of the commands, so a suite that is one of them still runs.
    let same = suite("same", &format!("system = \"{here}\""), "true");
    let changed = "commands = [[\"true\"]]\nchanged = [\"echo\"]\n";
    base_tests(&wt, Some(&format!("{changed}{same}")));
    let p = tests()["payload"].clone();
    let ran = p["commands"].as_array().unwrap().iter();
    let ran: Vec<_> = ran.map(|c| c["argv"][0].as_str().unwrap()).collect();
    assert_eq!(
        (&*ran, &p["suites"]),
        (&["echo", "true"][..], &json!(["same"]))
    );

    let own = suite("own", &format!("system = \"{here}\""), "false");
    base_tests(&wt, Some(&format!("commands = [[\"true\"]]\n{own}")));
    let p = tests()["payload"].clone();
    assert_eq!(
        (&p["result"], &p["not_run"]),
        (&json!("fail"), &Value::Null)
    );

    base_tests(&wt, Some(&elsewhere));
    let p = tests()["payload"].clone();
    let got = (&p["outcome"], &p["reason"], &p["result"], &p["not_run"]);
    let want = (&json!("skipped"), &json!("machine"), &Value::Null, &lacks);
    assert_eq!(got, want);
    let head = git(&wt, &["rev-parse", "feat"], &[]);
    let ledger = chaperone_core::ledger::Ledger::open(&db).unwrap();
    let facts = ledger.project(id.parse().unwrap(), Some(&head)).unwrap();
    let passed = facts.get("tests.passed");
    assert_eq!(passed, &chaperone_core::pipeline::Fact::Absent);

    let tool = suite("tool", "tools = [\"some-tool\"]", "some-tool");
    base_tests(&wt, Some(&format!("commands = [[\"true\"]]\n{tool}")));
    let first = tests();
    let why = &first["payload"]["not_run"][0]["why"];
    assert_eq!(why, "needs some-tool, not on this machine's PATH");
    assert_eq!(tests()["replayed"], true);
    common::program(bin.join("some-tool"), "");
    let again = tests();
    let p = &again["payload"];
    assert_eq!(
        (&again["replayed"], &p["not_run"]),
        (&json!(false), &Value::Null)
    );
    assert_eq!(p["commands"][1]["argv"][0], "some-tool");
    assert_eq!(p["suites"], json!(["tool"]));
}

/// A suite that failed is not passed by a run that could not run it.
#[test]
fn a_shorter_path_passes_no_failed_suite() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = tests_lane(dir.path());
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    common::program(bin.join("some-tool"), "exit 1");
    base_tests(
        &wt,
        Some(
            "commands = [[\"true\"]]\n[[tests.suites]]\nname = \"tool\"\n\
             needs = { tools = [\"some-tool\"] }\ncommands = [[\"some-tool\"]]",
        ),
    );
    let tests = |path: &str| {
        let mut cmd = Command::new(BIN);
        cmd.arg("--db").arg(&db);
        cmd.args(["check", "run", "tests", "--work", &id]);
        cmd.args(["--agent", "a", "--session", "s"])
            .env("PATH", path);
        cmd.env("CHAPERONE_SLOT_DIR", slots(&db));
        let out = cmd.env_remove("CHAPERONE_SLOT").output().unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["data"]["payload"].clone()
    };
    let head = git(&wt, &["rev-parse", "feat"], &[]);
    let passed = || {
        let ledger = chaperone_core::ledger::Ledger::open(&db).unwrap();
        let facts = ledger.project(id.parse().unwrap(), Some(&head)).unwrap();
        facts.get("tests.passed").clone()
    };
    let (short, whole) = (
        common::path(),
        format!("{}:{}", bin.display(), common::path()),
    );
    let p = tests(&whole);
    assert_eq!(
        (&p["result"], &p["suites"]),
        (&json!("fail"), &json!(["tool"]))
    );
    let p = tests(short);
    assert_eq!(
        (&p["result"], &p["not_run"][0]["name"]),
        (&json!("pass"), &json!("tool"))
    );
    assert_eq!(passed(), chaperone_core::pipeline::Fact::Bool(false));
    common::program(bin.join("some-tool"), "");
    assert_eq!(tests(&whole)["result"], "pass");
    assert_eq!(passed(), chaperone_core::pipeline::Fact::Bool(true));
}

fn rerun_lane(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let (db, wt) = (dir.join("ledger.db"), dir.join("wt"));
    setup(dir);
    let runner = r#"at=$1; shift
echo "run $*" >> "$at/calls"
list=fails; [ $# = 0 ] || list=again
[ ! -e "$at/slow" ] || [ $# = 0 ] || sleep 20
bad=0
for t in $(cat "$at/$list" 2>/dev/null); do echo "  FAIL [0.1s] it $t"; bad=1; done
[ ! -e "$at/long" ] || [ $# != 0 ] || head -c 40000 /dev/zero | tr '\\0' 'x'
exit $bad
"#;
    let tests = b"#[test]\nfn flaky() {\n    one();\n}\n\n#[test]\nfn steady() {\n    two();\n}\n";
    git(
        &wt,
        &["add", "."],
        &[("tests/it.rs", tests), ("run.sh", runner.as_bytes())],
    );
    let base = rerun_profile(dir, "[\"true\"]");
    git(
        &wt,
        &["add", ".chaperone"],
        &[(".chaperone/profile.toml", base.as_bytes())],
    );
    git(&wt, &["commit", "-qm", "tests"], &[]);
    git(
        &wt,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &[],
    );
    git(&wt, &["checkout", "-qfb", "feat"], &[]);
    git(&wt, &["add", "."], &[("lib.rs", b"a\nc\n")]);
    git(&wt, &["commit", "-qm", "feat"], &[]);
    let id = lane(
        &db,
        &["--worktree", wt.to_str().unwrap(), "--branch", "feat"],
    );
    (db, wt, id)
}

fn rerun_profile(dir: &Path, last: &str) -> String {
    let runner = format!("\"sh\", \"run.sh\", \"{}\"", dir.display());
    format!(
        "[tests]\ncommands = [[{runner}], {last}]\n[rerun]\ncommand = [{runner}]\nfailed = \"FAIL [*] * {{name}}\"\n"
    )
}

#[test]
fn failed_tests_run_once_more() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = rerun_lane(dir.path());
    let tests = ["check", "run", "tests", "--work", &id];
    let set = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    let calls = || std::fs::read_to_string(dir.path().join("calls")).unwrap();
    set("fails", "it::steady flaky");
    set("again", "flaky");
    let p = run(&db, &tests).1["payload"].clone();
    let got = (&p["result"], &p["unreliable"], calls());
    let both = "run \nrun flaky it::steady\n";
    assert_eq!(got, (&json!("fail"), &json!([]), both.into()));

    set("again", "");
    set("long", "");
    let passed = run(&db, &tests).1;
    let p = &passed["payload"];
    let names = json!(["flaky", "it::steady"]);
    assert_eq!((&p["result"], &p["unreliable"]), (&json!("pass"), &names));
    assert_eq!(p["head_sha"], git(&wt, &["rev-parse", "feat"], &[]));
    let exits: Vec<_> = p["commands"].as_array().unwrap().iter().collect();
    let exits: Vec<_> = exits.iter().map(|c| &c["exit"]).collect();
    assert_eq!(exits, [&json!(1), &json!(0), &json!(0)]);
    assert_eq!(p["output_truncated"], true);
    let kept = Evidence::beside(&db)
        .get(p["evidence_ref"].as_str().unwrap())
        .unwrap();
    assert!(kept.len() < 20_000, "{}", kept.len());

    let before = calls();
    let again = run(&db, &tests).1;
    assert_eq!(
        (&again["replayed"], &again["payload"]["unreliable"]),
        (&json!(true), &names)
    );
    assert_eq!(calls(), before);
}

#[test]
fn a_failure_that_may_be_the_lanes_fails() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = rerun_lane(dir.path());
    let set = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    let ran = || {
        set("calls", "");
        let p = run(&db, &["check", "run", "tests", "--work", &id]).1["payload"].clone();
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        let kept = Evidence::beside(&db).get(p["evidence_ref"].as_str().unwrap());
        assert_eq!(
            (&p["result"], &p["unreliable"]),
            (&json!("fail"), &json!([]))
        );
        (calls.lines().count(), kept.unwrap(), p)
    };
    let base = |profile: &str| {
        git(&wt, &["checkout", "-q", "main"], &[]);
        git(
            &wt,
            &["commit", "-qam", "profile"],
            &[(".chaperone/profile.toml", profile.as_bytes())],
        );
        git(
            &wt,
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
            &[],
        );
        git(&wt, &["checkout", "-q", "feat"], &[]);
    };
    set("fails", "steady it::made_by_a_macro");
    let (calls, why, _) = ran();
    assert_eq!(calls, 1);
    assert!(
        why.contains("may have changed it::made_by_a_macro"),
        "{why}"
    );
    set("fails", "");
    let bad = r#"["sh", "-c", "echo 'FAIL [1s] it steady'; exit 1"]"#;
    base(&rerun_profile(dir.path(), bad));
    let (calls, why, _) = ran();
    assert_eq!((calls, why.contains("second run")), (1, false), "{why}");

    let runner = rerun_profile(dir.path(), r#"["true"]"#);
    base(&runner.replace("FAIL [*]", "BAD [*]"));
    set("fails", "steady");
    let (calls, why, _) = ran();
    assert_eq!(calls, 1);
    assert!(why.contains("no failed test's name was read"), "{why}");

    base(&runner.replace("[rerun]", "timeout_secs = 5\n[rerun]"));
    set("slow", "");
    let (calls, _, p) = ran();
    assert_eq!((calls, &p["timed_out"]), (2, &json!(true)));

    let own = b"#[test]\nfn flaky() {\n    one();\n}\n\n#[test]\nfn steady() {\n    three();\n}\n";
    git(&wt, &["commit", "-qam", "own"], &[("tests/it.rs", own)]);
    set("fails", "flaky steady");
    let (calls, why, _) = ran();
    assert_eq!(calls, 1);
    assert!(
        why.contains("the lane's diff may have changed steady"),
        "{why}"
    );
}

/// Nothing a run's commands write into the harness's repository reaches a
/// later run: a first run turns on a sparse checkout that would leave out
/// the file the second commit's test needs, and the second still fails.
#[test]
fn tests_start_from_a_fresh_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = tests_lane(dir.path());
    let sparse =
        "git config core.sparseCheckout true && printf 'lib.rs\\\\n' > .git/info/sparse-checkout";
    let command = format!(r#"if [ -e strict ]; then false; else {sparse}; fi"#);
    base_tests(
        &wt,
        Some(&format!(r#"commands = [["sh", "-c", "{command}"]]"#)),
    );
    let tests = ["check", "run", "tests", "--work", &id];
    let checkout = dir.path().join("checkouts").join(format!("lane-{id}"));
    assert_eq!(run(&db, &tests).1["payload"]["result"], "pass");
    assert!(!checkout.exists());
    git(&wt, &["add", "."], &[("strict", b"x\n")]);
    git(&wt, &["commit", "-qm", "strict"], &[]);
    assert_eq!(run(&db, &tests).1["payload"]["result"], "fail");
    assert!(!checkout.exists());
}

/// After commands that passed, the checkout must still be at the commit
/// and its listing whole: a test that commits fails, an ignored directory
/// is one entry however many files it holds, and a listing past its cap
/// fails.
#[test]
fn tests_check_the_checkout_after() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = tests_lane(dir.path());
    let tests = ["check", "run", "tests", "--work", &id];
    let payload = |profile: &str| {
        base_tests(&wt, Some(profile));
        let (code, out) = run(&db, &tests);
        assert_eq!(code, 0, "{out}");
        out["payload"].clone()
    };
    let commit = r#"git -c user.name=t -c user.email=t@t commit -q --allow-empty -m own"#;
    let p = payload(&format!(r#"commands = [["sh", "-c", "{commit}"]]"#));
    let got = (&p["result"], &p["head_moved"], &p["dirty"]);
    assert_eq!(got, (&json!("fail"), &json!(true), &json!(false)));
    let many = r#"mkdir built && cd built && seq 1 5000 | xargs touch"#;
    let p = payload(&format!(r#"commands = [["sh", "-c", "{many}"]]"#));
    let got = (&p["result"], &p["ignored_files"], &p["status_cut"]);
    assert_eq!(got, (&json!("pass"), &json!(1), &json!(false)));
    let long = r#"seq -f %0240g.o 1 4600 | xargs touch"#;
    let p = payload(&format!(r#"commands = [["sh", "-c", "{long}"]]"#));
    assert_eq!(
        (&p["result"], &p["status_cut"]),
        (&json!("fail"), &json!(true))
    );
}

/// `--file` goes with plan only, and is required there; each refusal
/// writes nothing. (The plan file and code rules are unit tests of
/// `checks.rs`.)
#[test]
fn a_plan_check_needs_a_plan_file() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let (db, wt) = (dir.path().join("ledger.db"), dir.path().join("wt"));
    let id = lane(&db, &["--worktree", wt.to_str().unwrap()]);
    let good = dir.path().join("plan.md");
    std::fs::write(&good, b"1. change lib.rs\n").unwrap();
    let good = good.to_str().unwrap();
    let refused = |args: &[&str], why: &str| {
        let before = events(&db);
        let (code, err) = run(&db, args);
        assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
        assert_eq!(err["message"], why);
        assert_eq!(events(&db), before);
    };
    let file = "--file <plan> goes with plan, and is required there";
    refused(&["check", "run", "plan", "--work", &id], file);
    refused(
        &["check", "run", "diff", "--work", &id, "--file", good],
        file,
    );
}

/// A smoke's evidence files are the claim of the session that records it,
/// stored by hash: a text file in the worktree is kept, by its path there.
/// One outside it, reached through a link that leaves it, under `.git` or
/// `.chaperone`, a FIFO, not text or not there, files on another check,
/// and a record from a session that held the lane, are refused: no event,
/// and no file in the evidence store.
#[test]
fn smoke_evidence_stays_in_the_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let base = setup(dir.path());
    let (db, wt) = (dir.path().join("ledger.db"), dir.path().join("wt"));
    let id = lane(&db, &["--worktree", wt.to_str().unwrap()]);
    common::unstamp(&db, id.parse().unwrap());
    let outside = dir.path().join("outside.log");
    for (path, bytes) in [
        (wt.join("out/smoke.log"), &b"ran: ok\n"[..]),
        (outside.clone(), b"secret\n"),
        (wt.join(".chaperone/x.txt"), b"x\n"),
        (wt.join("bin.dat"), &[0, 1]),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    std::os::unix::fs::symlink(&outside, wt.join("link.log")).unwrap();
    let fifo = Command::new("mkfifo").arg(wt.join("pipe.log")).status();
    assert!(fifo.unwrap().success());
    let in_store = || {
        let mut find = Command::new("find");
        let files = find.arg(dir.path().join("evidence")).args(["-type", "f"]);
        let out = files.output().unwrap().stdout;
        String::from_utf8(out).unwrap().lines().count()
    };
    // `fresh` never held the lane, as `check record` needs; `s` did.
    let record_as = |session: &str, check: &[&str], file: &str| {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&db)
            .args([
                "check",
                "record",
                "--work",
                &id,
                "--head",
                &base,
                "--outcome",
                "ran",
            ])
            .args(check)
            .args(["--evidence", file, "--agent", "a", "--session", session])
            .output()
            .unwrap();
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        (ok, v[if ok { "data" } else { "error" }].clone())
    };
    let record = |check: &[&str], file: &str| record_as("fresh", check, file);
    let smoke = ["--check", "smoke"];
    let (ok, kept) = record(&smoke, "out/smoke.log");
    assert!(ok, "{kept}");
    let p = &kept["payload"];
    let file = &p["evidence_files"][0];
    let got = (&file["path"], &file["bytes"], &p["producer"]["kind"]);
    assert_eq!(got, (&json!("out/smoke.log"), &json!(8), &json!("session")));
    let stored = Evidence::beside(&db).get(file["sha256"].as_str().unwrap());
    assert_eq!(stored.unwrap(), "ran: ok\n");

    let plan = ["--check", "plan_check", "--findings", "0"];
    for (check, file, why) in [
        (
            &smoke[..],
            outside.to_str().unwrap(),
            "outside the lane's worktree",
        ),
        (&smoke, "link.log", "outside the lane's worktree"),
        (&smoke, ".git/config", "under .git or .chaperone"),
        (&smoke, ".chaperone/x.txt", "under .git or .chaperone"),
        (&smoke, "bin.dat", "not UTF-8 text"),
        (&smoke, "gone.log", "No such file"),
        (&smoke, "pipe.log", "not a regular file"),
        (&plan, "out/smoke.log", "--evidence goes with smoke only"),
    ] {
        let before = (events(&db), in_store());
        let (ok, err) = record(check, file);
        assert!(!ok && err["code"] == "invalid_input", "{file}: {err}");
        assert!(err["message"].as_str().unwrap().contains(why), "{err}");
        assert_eq!((events(&db), in_store()), before);
    }
    std::fs::write(wt.join("out/new.log"), "new\n").unwrap();
    let before = (events(&db), in_store());
    let (ok, err) = record_as("s", &smoke, "out/new.log");
    assert!(
        !ok && err["message"].as_str().unwrap().contains("has held lane"),
        "{err}"
    );
    assert_eq!((events(&db), in_store()), before);
}

#[test]
fn a_smoke_claim_runs_its_command() {
    let dir = tempfile::tempdir().unwrap();
    let base = setup(dir.path());
    let (db, wt) = (dir.path().join("ledger.db"), dir.path().join("wt"));
    let id = lane(&db, &["--worktree", wt.to_str().unwrap()]);
    std::fs::write(wt.join("smoke.sh"), "echo hello from smoke\n").unwrap();
    std::fs::write(wt.join("bad.sh"), "echo boom\nexit 3\n").unwrap();
    // Named like a bash option, it still runs as a script.
    std::fs::write(wt.join("-s"), "echo boom\nexit 3\n").unwrap();
    // Output past the 16 KiB a stream keeps, and a secret in the script.
    let long = "printf '%20000s' x\n# ghp_0123456789abcdefghijklmnopqrstuvwxyzAB\n";
    std::fs::write(wt.join("long.sh"), long).unwrap();
    let claim = |how: &str, file: &str| {
        let args = ["check", "record", "--work", &id, "--check", "smoke"];
        let rest = ["--head", &base, "--outcome", "ran", how, file];
        run(&db, &[&args[..], &rest].concat())
    };
    let before = events(&db);
    let (code, err) = claim("--evidence", "smoke.sh");
    assert_eq!(
        (code, &err["code"], events(&db)),
        (1, &json!("invalid_input"), before)
    );
    assert!(
        err["message"].as_str().unwrap().contains("--run <script>"),
        "{err}"
    );

    for (script, exit) in [("smoke.sh", 0), ("bad.sh", 3), ("./-s", 3)] {
        let (code, kept) = claim("--run", script);
        assert_eq!(code, 0, "{kept}");
        let p = &kept["payload"];
        let path = script.trim_start_matches("./");
        let text = std::fs::read_to_string(wt.join(script)).unwrap();
        let hash = chaperone_core::ledger::Evidence::beside(&db)
            .put(&text)
            .unwrap()
            .hash;
        let argv = json!({"argv": ["bash", "--", path], "exit": exit, "script": hash});
        assert_eq!(p["run"], argv);
        let file = &p["evidence_files"][0];
        let stored = Evidence::beside(&db).get(file["sha256"].as_str().unwrap());
        let stored = stored.unwrap();
        let printed = if exit == 0 {
            "hello from smoke"
        } else {
            "boom"
        };
        assert!(stored.contains(printed), "{stored}");
        assert!(stored.ends_with(&format!("exit {exit}\n")), "{stored}");
    }
    // The same run again, with the same output, replays and writes nothing.
    let before = events(&db);
    let (code, again) = claim("--run", "./-s");
    assert_eq!(
        (code, &again["replayed"], events(&db)),
        (0, &json!(true), before)
    );
    // A skipped smoke ran nothing: no run goes with it, and none starts.
    let before = events(&db);
    let skipped = [
        "check",
        "record",
        "--work",
        &id,
        "--check",
        "smoke",
        "--head",
        &base,
        "--outcome",
        "skipped",
        "--reason",
        "nothing_runs",
        "--run",
        "smoke.sh",
    ];
    let (code, err) = run(&db, &skipped);
    assert_eq!(
        (code, &err["code"], events(&db)),
        (1, &json!("invalid_input"), before)
    );
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("--run goes with a smoke that ran"),
        "{err}"
    );
    let (code, kept) = claim("--run", "long.sh");
    assert_eq!(code, 0, "{kept}");
    let file = &kept["payload"]["evidence_files"][0];
    assert_eq!(
        (&file["truncated"], &file["redactions"]),
        (&json!(true), &json!(1))
    );
}

/// A run first removes the build directories and leftover checkouts of
/// lanes that are done, cancelled or not in the ledger; a live lane's, the
/// running one's included, stay.
#[test]
fn a_run_sweeps_finished_lanes_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = tests_lane(dir.path());
    base_tests(&wt, None);
    let create = || run(&db, &["work", "create", "--title", "t"]).1["id"].to_string();
    let (live, cancelled, done) = (create(), create(), create());
    assert_eq!(run(&db, &["work", "cancel", &cancelled]).0, 0);
    // No lane here passes the done gate; the sweep reads only the status.
    let conn = rusqlite::Connection::open(&db).unwrap();
    let sql = "UPDATE lanes SET status = 'done' WHERE id = ?1";
    assert_eq!(conn.execute(sql, [&done]).unwrap(), 1);
    let path = |d: &str, id: &str| dir.path().join(d).join(format!("lane-{id}"));
    let dirs = [
        ("targets", id.as_str()),
        ("targets", &live),
        ("targets", &cancelled),
        ("targets", &done),
        ("checkouts", &done),
        ("targets", "99"),
    ];
    for (d, id) in dirs {
        std::fs::create_dir_all(path(d, id).join("deps")).unwrap();
    }
    assert_eq!(run(&db, &["check", "run", "diff", "--work", &id]).0, 0);
    let kept: Vec<_> = dirs.iter().map(|(d, id)| path(d, id).exists()).collect();
    assert_eq!(kept, [true, true, false, false, false, false]);
}

/// `check prune` removes the build directory of a lane in `review` whose
/// PR merged (its agent never handed off done), keeps one whose PR has not
/// merged and one that took another PR since, and skips a merged one whose
/// run lock is held.
#[test]
fn prune_removes_merged_lanes_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    assert_eq!(run(&db, &["migrate"]).0, 0);
    let conn = rusqlite::Connection::open(&db).unwrap();
    let lane = |n: &str, merged: bool, next: Option<&str>| {
        let (_, item) = run(&db, &["work", "create", "--title", n]);
        let (id, at) = (item["id"].to_string(), item["updated_at"].as_str().unwrap());
        let pr = format!("o/r#{n}");
        let update = [
            "work",
            "update",
            &id,
            "--pr",
            &pr,
            "--expected-updated-at",
            at,
        ];
        assert_eq!(run(&db, &update).0, 0);
        let sql = "UPDATE lanes SET status = 'review' WHERE id = ?1";
        assert_eq!(conn.execute(sql, [&id]).unwrap(), 1);
        if merged {
            let at = "2026-11-17T00:00:00.000Z";
            let args = [
                "--merge-sha",
                "abcdef1",
                "--head",
                "1234567",
                "--merged-at",
                at,
            ];
            let (code, out) = run(
                &db,
                &[&["work", "merged", &id, "--pr", &pr], &args[..]].concat(),
            );
            assert_eq!(code, 0, "{out}");
        }
        if let Some(next) = next {
            let sql = "SELECT updated_at FROM lanes WHERE id = ?1";
            let at: String = conn.query_row(sql, [&id], |r| r.get(0)).unwrap();
            let update = [
                "work",
                "update",
                &id,
                "--pr",
                next,
                "--expected-updated-at",
                &at,
            ];
            assert_eq!(run(&db, &update).0, 0);
        }
        std::fs::create_dir_all(
            dir.path()
                .join("targets")
                .join(format!("lane-{id}"))
                .join("deps"),
        )
        .unwrap();
        id
    };
    let (merged, open) = (lane("1", true, None), lane("2", false, None));
    let (locked, moved) = (lane("3", true, None), lane("4", true, Some("o/r#5")));
    let _held = lock_lane(&db, locked.parse().unwrap()).unwrap().unwrap();
    let out = Command::new(BIN)
        .arg("--db")
        .arg(&db)
        .args(["check", "prune"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let data = serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone();
    let path = |id: &str| dir.path().join("targets").join(format!("lane-{id}"));
    let why = format!("lane {locked} has a check run in progress");
    let shown = |id: &str| path(id).display().to_string();
    assert_eq!(
        data,
        json!({"removed": [shown(&merged)], "skipped": [{"path": shown(&locked), "why": why}]})
    );
    let kept = [&merged, &open, &locked, &moved].map(|id| path(id).exists());
    assert_eq!(kept, [false, true, true, true]);
}

/// `check prune` removes only directories named `lane-<digits>`, never
/// through a symlink named like one, and skips a lane whose run lock is
/// held, saying so.
#[test]
fn prune_removes_only_lane_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    assert_eq!(run(&db, &["migrate"]).0, 0);
    let targets = dir.path().join("targets");
    for name in ["lane-8", "lane-9", "lane-", "lane-+1", "lane-1x", "other"] {
        std::fs::create_dir_all(targets.join(name)).unwrap();
    }
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("keep"), "x").unwrap();
    std::os::unix::fs::symlink(&outside, targets.join("lane-7")).unwrap();
    let _held = lock_lane(&db, 9).unwrap().unwrap();
    let out = Command::new(BIN)
        .arg("--db")
        .arg(&db)
        .args(["check", "prune"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let data = serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone();
    let path = |name: &str| targets.join(name).display().to_string();
    let why = "lane 9 has a check run in progress";
    assert_eq!(
        data,
        json!({"removed": [path("lane-8")], "skipped": [{"path": path("lane-9"), "why": why}]})
    );
    let mut left: Vec<_> = std::fs::read_dir(&targets)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(
        left,
        ["lane-", "lane-+1", "lane-1x", "lane-7", "lane-9", "other"]
    );
    assert!(outside.join("keep").exists());
}
/// The machine slot directory a test's runs on ledger `db` share.
fn slots(db: &Path) -> std::path::PathBuf {
    db.with_extension("slots")
}

/// A slot in `db`'s slot directory, held for lane `lane`.
fn hold(db: &Path, lane: &str) -> Held {
    let entry = Entry::new(lane.into(), "hold".into());
    slot::take(&slots(db), &entry, |_, _| {}).unwrap().unwrap()
}

/// `check run tests` on lane `id` with one machine slot.
fn tests_on_one_slot(db: &Path, id: &str) -> std::process::Child {
    run_on_slots(db, "tests", id, "1")
}

/// `check run <check>` on lane `id` with the slot `limit` file `limit`.
fn run_on_slots(db: &Path, check: &str, id: &str, limit: &str) -> std::process::Child {
    on_slots(db, check, id, limit).spawn().unwrap()
}

fn on_slots(db: &Path, check: &str, id: &str, limit: &str) -> Command {
    std::fs::create_dir_all(slots(db)).unwrap();
    std::fs::write(slots(db).join("limit"), limit).unwrap();
    let mut cmd = Command::new(BIN);
    cmd.arg("--db")
        .arg(db)
        .args(["check", "run", check, "--work", id]);
    cmd.args(["--agent", "a", "--session", "s"])
        .env("CHAPERONE_SLOT_DIR", slots(db))
        .env_remove("CHAPERONE_SLOT");
    let piped = std::process::Stdio::piped;
    cmd.stdout(piped()).stderr(piped());
    cmd
}

/// The line a run writes to stderr once it waits for a slot.
fn waits(child: &mut std::process::Child) -> String {
    let mut line = String::new();
    let stderr = child.stderr.take().unwrap();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(stderr), &mut line).unwrap();
    line
}

/// The run's `data`, and its stderr when not read already.
fn finished(child: std::process::Child) -> (Value, String) {
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    (v["data"].clone(), String::from_utf8(out.stderr).unwrap())
}

/// A run waits while the machine slot is held, says for whom, then runs
/// its commands inside the slot and records the wait; a replay takes no
/// slot, and a run inside a slot already takes none.
#[test]
fn runs_share_a_slot_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = tests_lane(dir.path());
    base_tests(
        &wt,
        Some(r#"commands = [["sh", "-c", "test -n \"$CHAPERONE_SLOT\""]]"#),
    );
    for limit in ["0", "x"] {
        let before = events(&db);
        let out = run_on_slots(&db, "tests", &id, limit)
            .wait_with_output()
            .unwrap();
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        let got = (out.status.code(), &err["error"]["code"], events(&db));
        assert_eq!(got, (Some(1), &json!("invalid_input"), before), "{limit}");
        let file = slots(&db).join("limit");
        let why = format!(
            "{} must be a whole number of 1 or more, not \"{limit}\"",
            file.display()
        );
        assert_eq!(err["error"]["message"], why);
    }
    std::fs::write(slots(&db).join("limit"), "1").unwrap();
    let unnamed = std::fs::File::create(slots(&db).join("slot-0")).unwrap();
    unnamed.try_lock().unwrap();
    let mut waiting = tests_on_one_slot(&db, &id);
    assert!(waits(&mut waiting).ends_with("held by ? `?`\n"));
    waiting.kill().unwrap();
    waiting.wait().unwrap();
    drop(unnamed);
    let held = hold(&db, "99");
    let mut waiting = tests_on_one_slot(&db, &id);
    let line = "chaperone: a waits for a heavy slot, held by 99 `hold`\n";
    assert_eq!(waits(&mut waiting), line);
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        waiting.try_wait().unwrap().is_none(),
        "ran past a held slot"
    );
    drop(held);
    let (data, _) = finished(waiting);
    let slot = &data["payload"]["slot"];
    assert_eq!(data["payload"]["result"], "pass");
    assert_eq!(slot["slots"], 1);
    assert!(slot["wait_ms"].as_u64().unwrap() >= 300, "{slot}");

    let _held = hold(&db, "99");
    let (again, err) = finished(tests_on_one_slot(&db, &id));
    assert_eq!((&again["replayed"], err.as_str()), (&json!(true), ""));

    git(&wt, &["add", "."], &[("more", b"x\n")]);
    git(&wt, &["commit", "-qm", "more"], &[]);
    let mut inside = on_slots(&db, "tests", &id, "1");
    let (data, err) = finished(inside.env("CHAPERONE_SLOT", "7").spawn().unwrap());
    let got = (
        &data["payload"]["result"],
        &data["payload"]["slot"],
        err.as_str(),
    );
    let slot = json!({"slots": 1, "wait_ms": 0, "inherited": "7"});
    assert_eq!(got, (&json!("pass"), &slot, ""));
}

/// A holder killed mid-run frees the slot for the lane waiting on it.
#[test]
fn a_killed_holder_frees_the_slot() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, first) = tests_lane(dir.path());
    let hold = r#"commands = [["sh", "-c", "if [ -e hold ]; then sleep 20; fi"]]"#;
    base_tests(&wt, Some(hold));
    let wt2 = dir.path().join("wt2");
    git(
        dir.path(),
        &["clone", "-q", wt.to_str().unwrap(), "wt2"],
        &[],
    );
    git(
        &wt2,
        &["update-ref", "refs/remotes/origin/main", "origin/main"],
        &[],
    );
    let second = lane(
        &db,
        &["--worktree", wt2.to_str().unwrap(), "--branch", "feat"],
    );
    git(&wt, &["add", "."], &[("hold", b"x\n")]);
    git(&wt, &["commit", "-qm", "hold"], &[]);

    let mut holder = tests_on_one_slot(&db, &first);
    let slot = slots(&db).join("slot-0");
    let named = format!("--work {first}\"");
    let started = std::time::Instant::now();
    while !std::fs::read_to_string(&slot)
        .unwrap_or_default()
        .contains(&named)
    {
        assert!(started.elapsed() < Duration::from_secs(60), "never held");
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut waiting = tests_on_one_slot(&db, &second);
    assert!(waits(&mut waiting).contains(&format!("--work {first}`")));
    holder.kill().unwrap();
    holder.wait().unwrap();
    let (data, _) = finished(waiting);
    let waited = data["payload"]["slot"]["wait_ms"].as_u64().unwrap();
    assert_eq!(data["payload"]["result"], "pass");
    assert!(waited < 15_000, "waited {waited} ms, for the sleep");
}

/// A run waits while a slot is held for its lane's repo, though another
/// is free, says so, then runs and records the wait; a slot held for
/// another repo does not hold it back.
#[test]
fn one_run_at_a_time_per_repo() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, _) = tests_lane(dir.path());
    base_tests(&wt, Some(r#"commands = [["true"]]"#));
    let main = git(&wt, &["rev-parse", "refs/remotes/origin/main"], &[]);
    let gh = dir.path().join("gh");
    common::program(&gh, format!("echo main {main}\n"));
    let id = run(&db, &["work", "create", "--title", "t", "--repo", "o/r"]).1["id"].to_string();
    let claim = ["work", "claim", &id, "--worktree", wt.to_str().unwrap()];
    assert_eq!(run(&db, &[&claim[..], &["--branch", "feat"]].concat()).0, 0);
    let hold = |repo: &str| {
        let entry = Entry {
            repo: Some(repo.into()),
            ..Entry::new("99".into(), "hold".into())
        };
        slot::take(&slots(&db), &entry, |_, _| {}).unwrap().unwrap()
    };
    std::fs::create_dir_all(slots(&db)).unwrap();
    let other = hold("o/other");
    let held = hold("o/r");
    drop(other);
    let path = std::env::var("PATH").unwrap();
    let path = format!("{}:{path}", dir.path().display());
    let mut waiting = on_slots(&db, "tests", &id, "2");
    let mut waiting = waiting.env("PATH", path).spawn().unwrap();
    let line = "chaperone: a waits for a heavy slot (one at a time on o/r), \
                held by 99 `hold` on o/r\n";
    assert_eq!(waits(&mut waiting), line);
    std::thread::sleep(Duration::from_millis(300));
    assert!(waiting.try_wait().unwrap().is_none(), "ran beside its repo");
    let _other = hold("o/other");
    drop(held);
    let (data, _) = finished(waiting);
    assert_eq!(data["payload"]["result"], "pass");
    let waited = data["payload"]["slot"]["wait_ms"].as_u64().unwrap();
    assert!(waited >= 300, "waited {waited} ms");
}

/// A harness smoke runs while the only machine slot is held.
#[test]
fn a_smoke_takes_no_slot() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, _) = tests_lane(dir.path());
    let profile = "commands = [[\"true\"]]\n[smoke]\ncommands = [[\"true\"]]";
    base_tests(&wt, Some(profile));
    let wt2 = dir.path().join("wt2");
    git(
        dir.path(),
        &["clone", "-q", wt.to_str().unwrap(), "wt2"],
        &[],
    );
    git(
        &wt2,
        &["update-ref", "refs/remotes/origin/main", "origin/main"],
        &[],
    );
    git(&wt2, &["remote", "set-head", "origin", "-d"], &[]);
    let claim = ["--worktree", wt2.to_str().unwrap()];
    let id = lane(&db, &[&claim[..], &["--branch", "feat"]].concat());
    let mut smoke = on_slots(&db, "smoke", &id, "1");
    let _held = hold(&db, "99");
    let mut smoke = smoke.spawn().unwrap();
    let started = std::time::Instant::now();
    while smoke.try_wait().unwrap().is_none() {
        if started.elapsed() > Duration::from_secs(60) {
            smoke.kill().unwrap();
            panic!("the smoke waited for a slot");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let (data, err) = finished(smoke);
    let got = (
        &data["payload"]["result"],
        &data["payload"]["slot"],
        err.as_str(),
    );
    assert_eq!(got, (&json!("pass"), &Value::Null, ""));
}

#[test]
fn a_slot_run_in_a_smoke_counts_for_the_lanes_repo() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, _) = tests_lane(dir.path());
    let script = format!(
        "CHAPERONE_SLOT_DIR={} {BIN} slot run -- {BIN} slot list",
        slots(&db).display()
    );
    let profile = json!(["sh", "-c", script]);
    let profile = format!("commands = [[\"true\"]]\n[smoke]\ncommands = [{profile}]");
    base_tests(&wt, Some(&profile));
    std::fs::write(wt.join("smoke.sh"), script).unwrap();
    let main = git(&wt, &["rev-parse", "refs/remotes/origin/main"], &[]);
    common::program(dir.path().join("gh"), format!("echo main {main}\n"));
    let id = run(&db, &["work", "create", "--title", "t", "--repo", "o/r"]).1["id"].to_string();
    let claim = ["work", "claim", &id, "--worktree", wt.to_str().unwrap()];
    assert_eq!(run(&db, &[&claim[..], &["--branch", "feat"]].concat()).0, 0);
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );

    let mut harness = on_slots(&db, "smoke", &id, "1");
    let (of_harness, _) = finished(harness.env("PATH", &path).spawn().unwrap());
    let head = git(&wt, &["rev-parse", "feat"], &[]);
    let args = [
        "check", "record", "--work", &id, "--check", "smoke", "--head",
    ];
    let rest = [&head, "--outcome", "ran", "--run", "smoke.sh"];
    let (code, claim) = run(&db, &[&args[..], &rest].concat());
    assert_eq!(code, 0, "{claim}");
    let kept = [
        &of_harness["payload"]["evidence_ref"],
        &claim["payload"]["evidence_files"][0]["sha256"],
    ];
    for hash in kept {
        let printed = Evidence::beside(&db).get(hash.as_str().unwrap()).unwrap();
        assert!(printed.contains(r#""repo": "o/r""#), "{printed}");
    }
}

/// A relative `PATH` entry names a directory of the checkout, where the
/// command runs.
#[test]
fn a_relative_path_entry_is_the_checkouts() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, id) = tests_lane(dir.path());
    std::fs::create_dir(wt.join("bin")).unwrap();
    common::program(wt.join("bin/tool"), "true");
    git(&wt, &["add", "bin"], &[]);
    git(&wt, &["commit", "-qm", "tool"], &[]);
    base_tests(&wt, Some(r#"commands = [["tool"]]"#));
    let path = format!("bin:{}", std::env::var("PATH").unwrap());
    let mut cmd = Command::new(BIN);
    cmd.arg("--db")
        .arg(&db)
        .args(["check", "run", "tests", "--work", &id]);
    cmd.env("CHAPERONE_SLOT_DIR", slots(&db))
        .env_remove("CHAPERONE_SLOT");
    let out = cmd
        .args(["--agent", "a", "--session", "s"])
        .env("PATH", path);
    let out = out.current_dir(dir.path()).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["payload"]["result"], "pass");
}

/// Only a failure on a commit with none of the lane's work, that ran to its end and is the newest
/// there, shows the cause was there before the change.
#[test]
fn a_smoke_that_failed_on_the_base_is_in_the_diff() {
    let dir = tempfile::tempdir().unwrap();
    let (base, db, wt) = (
        setup(dir.path()),
        dir.path().join("ledger.db"),
        dir.path().join("wt"),
    );
    git(&wt, &["update-ref", "refs/remotes/origin/main", &base], &[]);
    git(&wt, &["checkout", "-qb", "feat"], &[]);
    let id = lane(
        &db,
        &["--worktree", wt.to_str().unwrap(), "--branch", "feat"],
    );
    let smoke = |script: &[u8]| {
        std::fs::write(wt.join("smoke.sh"), script).unwrap();
        let head = git(&wt, &["rev-parse", "HEAD"], &[]);
        let args = [
            "check", "record", "--work", &id, "--check", "smoke", "--head", &head,
        ];
        let ran = run(
            &db,
            &[&args[..], &["--outcome", "ran", "--run", "smoke.sh"]].concat(),
        );
        assert_eq!(ran.0, 0, "{}", ran.1);
    };
    let before = |n: &str| {
        git(&wt, &["add", "lib.rs"], &[("lib.rs", n.as_bytes())]);
        git(&wt, &["commit", "-qm", n], &[]);
        run(&db, &["check", "run", "diff", "--work", &id]).1["payload"]["smoke_failed_before"]
            .clone()
    };
    smoke(b"exit 1");
    assert_eq!(before("one"), base.as_str());
    smoke(b"exit 1");
    assert_eq!(before("two"), base.as_str());
    git(&wt, &["checkout", "-q", "--detach", &base], &[]);
    smoke(b"exit 0");
    git(&wt, &["checkout", "-q", "feat"], &[]);
    assert_eq!(before("three"), Value::Null);
    let ledger = Ledger::open(&db).unwrap();
    let timed_out = json!({"check": "smoke", "outcome": "ran", "head_sha": base, "result": "fail",
        "timed_out": true, "producer": {"kind": "harness"}});
    let event = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(id.parse().unwrap()),
        spec_id: None,
        payload: serde_json::from_value(timed_out).unwrap(),
    };
    let me = Actor {
        agent: Some("a".into()),
        session: Some("s".into()),
    };
    ledger
        .apply(&me, None, &ledger.now().unwrap(), event)
        .unwrap();
    assert_eq!(before("four"), Value::Null);
}

/// A lane on `o/r` whose GitHub, `gh` beside the ledger, has its `main` at `github/main`, with
/// `fits` in the base's profile. `uses.sh` prints an error unless `lib.rs` has `b`.
struct Fits {
    dir: tempfile::TempDir,
    db: std::path::PathBuf,
    wt: std::path::PathBuf,
    github: std::path::PathBuf,
}

impl Fits {
    fn new(fits: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        setup(dir.path());
        let at = |name: &str| dir.path().join(name);
        let (db, wt, github) = (at("ledger.db"), at("wt"), at("github"));
        let script = format!(
            "[ \"$2\" = graphql ] || exit 0\necho main $(git -C {} rev-parse main)\n",
            github.display()
        );
        common::program(at("gh"), script);
        std::fs::rename(&wt, &github).unwrap();
        let f = Fits {
            dir,
            db,
            wt,
            github,
        };
        f.push(&[(
            ".chaperone/profile.toml",
            format!("[fits]\n{fits}\n").as_bytes(),
        )]);
        let (from, to) = (f.github.to_str().unwrap(), f.wt.to_str().unwrap());
        git(f.dir.path(), &["clone", "-q", from, to], &[]);
        f
    }

    /// Commits `files` to GitHub's `main`; its commit.
    fn push(&self, files: &[(&str, &[u8])]) -> String {
        git(&self.github, &["add", "."], files);
        git(&self.github, &["commit", "-qm", "base"], &[]);
        git(&self.github, &["rev-parse", "HEAD"], &[])
    }

    /// The lane of a new branch `name` that commits `files` to the clone's `origin/main`.
    fn lane(&self, name: &str, files: &[(&str, &[u8])]) -> String {
        git(&self.wt, &["checkout", "-qb", name, "origin/main"], &[]);
        git(&self.wt, &["add", "."], files);
        git(&self.wt, &["commit", "-qm", name], &[]);
        let made = run(
            &self.db,
            &["work", "create", "--title", "t", "--repo", "o/r"],
        )
        .1;
        let id = made["id"].to_string();
        let claim = [
            "work",
            "claim",
            &id,
            "--worktree",
            self.wt.to_str().unwrap(),
        ];
        let claim = [&claim[..], &["--branch", name]].concat();
        assert_eq!(run(&self.db, &claim).0, 0);
        id
    }

    fn check(&self, id: &str, flags: &[&str]) -> (i32, Value) {
        let mut cmd = on_slots(&self.db, "fits", id, "1");
        cmd.args(flags);
        let config = self.dir.path().join("gitconfig");
        let rules = "[merge]\nverifySignatures = true\nff = only\n[commit]\ngpgSign = true\n";
        std::fs::write(&config, rules).unwrap();
        cmd.env("GIT_CONFIG_GLOBAL", config);
        let path = format!("{}:{}", self.dir.path().display(), common::path());
        let out = cmd.env("PATH", path).output().unwrap();
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        let data = v[if ok { "data" } else { "error" }].clone();
        (out.status.code().unwrap(), data)
    }

    fn fits(&self, id: &str) -> Value {
        let (code, data) = self.check(id, &[]);
        assert_eq!(code, 0, "{data}");
        assert!(
            !self
                .dir
                .path()
                .join(format!("checkouts/lane-{id}"))
                .exists()
        );
        data
    }
}

const BUILD: &str =
    r#"commands = [["sh", "-c", "test -n \"$CHAPERONE_SLOT\" && for f in *.sh; do sh $f; done"]]"#;
const USES_B: &[u8] = b"grep -qx b lib.rs || { echo 'error: no b in lib.rs' >&2; exit 1; }\n";

/// Two PRs that merge cleanly, once the first is in: one that needs what it took out fails and
/// says so, one that does not passes. Each result replays and leaves the lane's repo alone.
#[test]
fn a_pr_is_built_with_the_base_as_it_is_now() {
    let f = Fits::new(BUILD);
    let breaks = f.lane("breaks", &[("uses.sh", USES_B)]);
    assert_eq!(f.fits(&breaks)["payload"]["result"], "pass");
    let base = f.push(&[("lib.rs", b"a\n")]);
    git(&f.wt, &["fetch", "-q"], &[]);
    let before = lane_repo(&f.wt);

    let failed = f.fits(&breaks);
    let p = &failed["payload"];
    assert_eq!((&p["result"], &p["base"]), (&json!("fail"), &json!(base)));
    assert_eq!(p["head_sha"], git(&f.wt, &["rev-parse", "breaks"], &[]));
    assert!(p["why"].as_str().unwrap().contains("error: no b in lib.rs"));
    assert_eq!(p["slot"]["slots"], 1);
    let again = f.fits(&breaks);
    assert_eq!(again["replayed"], true);
    assert_eq!(again["event_id"], failed["event_id"]);
    assert_eq!(lane_repo(&f.wt), before);

    let fits = f.lane("fits", &[("other.sh", b"grep -qx a lib.rs\n")]);
    let passed = f.fits(&fits);
    let p = &passed["payload"];
    assert_eq!((&p["result"], &p["why"]), (&json!("pass"), &Value::Null));
    assert_eq!(f.fits(&fits)["event_id"], passed["event_id"]);
}

/// A base that moved on GitHub is fetched first; one that cannot be fetched writes nothing.
#[test]
fn fits_reads_the_base_from_github() {
    let f = Fits::new(BUILD);
    let id = f.lane("feat", &[("uses.sh", USES_B)]);
    assert_eq!(f.fits(&id)["payload"]["result"], "pass");
    let moved = f.push(&[("lib.rs", b"a\n")]);
    let p = f.fits(&id)["payload"].take();
    assert_eq!((&p["result"], &p["base"]), (&json!("fail"), &json!(moved)));

    f.push(&[("lib.rs", b"a\nb\n")]);
    git(&f.wt, &["remote", "set-url", "origin", "/nonexistent"], &[]);
    let before = events(&f.db);
    let (code, err) = f.check(&id, &[]);
    let got = (code, &err["code"], events(&f.db));
    assert_eq!(got, (1, &json!("invalid_input"), before), "{err}");
    assert!(err["message"].as_str().unwrap().contains("after a fetch"));
}

#[test]
fn a_fits_no_machine_here_can_run_names_its_base() {
    let f = Fits::new(
        "[[fits.suites]]\nname = \"far\"\nneeds = { tools = [\"no-such-tool\"] }\n\
         commands = [[\"no-such-tool\"]]",
    );
    let id = f.lane("feat", &[("uses.sh", USES_B)]);
    let skipped = |base: &str| {
        let data = f.fits(&id);
        let p = &data["payload"];
        let got = (&p["outcome"], &p["result"], &p["base"]);
        assert_eq!(got, (&json!("skipped"), &Value::Null, &json!(base)));
        let profile = p["profile"].as_str().unwrap();
        assert!(profile.contains(&format!("+{base}-")), "{profile}");
        data["event_id"].clone()
    };
    let first = skipped(&git(&f.github, &["rev-parse", "main"], &[]));
    let moved = f.push(&[("lib.rs", b"a\n")]);
    assert_ne!(skipped(&moved), first);
}

#[test]
fn a_conflict_with_the_base_is_a_result() {
    let f = Fits::new(BUILD);
    let id = f.lane("feat", &[("lib.rs", b"a\nc\n")]);
    f.push(&[("lib.rs", b"a\nd\n")]);
    let data = f.fits(&id);
    let p = &data["payload"];
    assert_eq!(
        (&p["result"], &p["commands"]),
        (&json!("conflict"), &json!([]))
    );
    assert_eq!(p["why"], "files in conflict:\nlib.rs\n");
    assert_eq!(f.fits(&id)["event_id"], data["event_id"]);
}

/// A command that never exited says nothing about the pair, so it runs again; a failure does only
/// with `--again`, and then the newer result is the one that replays.
#[test]
fn a_failed_fits_runs_again_when_asked() {
    for unfinished in [
        "commands = [[\"sleep\", \"20\"]]\ntimeout_secs = 3",
        r#"commands = [["sh", "-c", "kill -9 $$"]]"#,
    ] {
        let f = Fits::new(unfinished);
        let id = f.lane("feat", &[("new", b"x\n")]);
        let p = f.fits(&id)["payload"].take();
        let got = (&p["result"], &p["commands"][0]["exit"]);
        assert_eq!(got, (&json!("fail"), &Value::Null), "{unfinished}");
        assert_eq!(f.fits(&id)["replayed"], false, "{unfinished}");
    }

    let flag = tempfile::NamedTempFile::new().unwrap();
    let noise = "for i in $(seq 50); do echo step; done";
    let script = format!(
        "echo no space >&2; {noise}; test ! -e {}",
        flag.path().display()
    );
    let f = Fits::new(&format!("commands = [{}]", json!(["sh", "-c", script])));
    let id = f.lane("feat", &[("new", b"x\n")]);
    let failed = f.fits(&id);
    let why = failed["payload"]["why"].as_str().unwrap();
    assert!(why.starts_with("no space\nstep\n"), "{why}");
    drop(flag);
    assert_eq!(f.fits(&id)["event_id"], failed["event_id"]);
    let (code, passed) = f.check(&id, &["--again"]);
    assert_eq!((code, &passed["payload"]["result"]), (0, &json!("pass")));
    assert_eq!(f.fits(&id)["event_id"], passed["event_id"]);
    let (_, again) = f.check(&id, &["--again"]);
    assert_eq!(again["event_id"], passed["event_id"]);
}

#[test]
fn fits_needs_a_table_and_a_repo() {
    let f = Fits::new("commands = []");
    let id = f.lane("feat", &[("new", b"x\n")]);
    let (code, err) = f.check(&id, &[]);
    assert_eq!(code, 1);
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("no [fits] commands")
    );

    f.push(&[(
        ".chaperone/profile.toml",
        format!("[fits]\n{BUILD}\n").as_bytes(),
    )]);
    git(&f.wt, &["fetch", "-q"], &[]);
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    conn.execute("UPDATE lanes SET repo_slug = NULL", [])
        .unwrap();
    let (code, err) = f.check(&id, &[]);
    assert_eq!(code, 1, "{err}");
    assert!(err["message"].as_str().unwrap().contains("has no repo"));
}
