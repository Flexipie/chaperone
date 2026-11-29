//! `stats --scan-reverts` through the binary, with a fake `gh` first on
//! `PATH` that logs its argv and lists the base branch's commits.

mod common;

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");
const SHA1: &str = "1111111111111111111111111111111111111111";

fn run(db: &Path, bin: &Path, args: &[&str]) -> Value {
    let path = std::env::var("PATH").unwrap();
    let out = Command::new(BIN)
        .arg("--db")
        .arg(db)
        .args(args)
        .args(["--agent", "o", "--session", "o"])
        .env("PATH", format!("{}:{path}", bin.display()))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone()
}

/// A revert of a lane's merge commit, and a squashed revert PR naming
/// another lane's PR, are each recorded once, on the lane that merged it,
/// however often the scan runs; a commit naming no lane's merge is not.
#[test]
fn the_scan_records_each_revert_once() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bin, log) = (
        dir.path().join("ledger.db"),
        dir.path().join("bin"),
        dir.path().join("gh.log"),
    );
    std::fs::create_dir(&bin).unwrap();
    let commits = [
        json!([
            "aaaaaaa1",
            format!("Revert \"t\u{2028}u\"\n\nThis reverts commit {SHA1}.")
        ]),
        json!(["bbbbbbb2", "Revert \"t (#2)\" (#5)\n\nReverts o/r#2"]),
        json!([
            "ccccccc3",
            "fix: other (#6)\n\nThis reverts commit 9999999."
        ]),
    ];
    let lines: Vec<String> = commits
        .iter()
        .map(|c| format!("printf '%s\\n' '{c}'"))
        .collect();
    let gh = bin.join("gh");
    std::fs::write(
        &gh,
        format!("#!/bin/sh\necho \"$*\" >> {log:?}\n{}\n", lines.join("\n")),
    )
    .unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&gh, mode).unwrap();
    assert!(
        Command::new(BIN)
            .arg("--db")
            .arg(&db)
            .arg("migrate")
            .status()
            .unwrap()
            .success()
    );
    for (id, sha, at) in [
        ("1", SHA1, "2026-01-01T00:00:00.000Z"),
        ("2", "2222222", "2026-01-03T00:00:00.000Z"),
    ] {
        run(
            &db,
            &bin,
            &["work", "create", "--title", "t", "--repo", "o/r"],
        );
        let claimed = run(&db, &bin, &["work", "claim", id, "--branch", "b"]);
        common::restamp(&db, id.parse().unwrap(), "v20");
        let pr = format!("o/r#{id}");
        let updated = claimed["updated_at"].as_str().unwrap();
        let update = [
            "work",
            "update",
            id,
            "--pr",
            &pr,
            "--expected-updated-at",
            updated,
        ];
        run(&db, &bin, &update);
        let merged = [
            "work",
            "merged",
            id,
            "--pr",
            &pr,
            "--merge-sha",
            sha,
            "--head",
            sha,
            "--merged-at",
            at,
        ];
        run(&db, &bin, &merged);
    }
    let scan = ["stats", "--work", "1", "--work", "2", "--scan-reverts"];
    let first = run(&db, &bin, &scan);
    let second = run(&db, &bin, &scan);
    let reverts = json!({"count": 2, "per_merged_pr": 1.0, "reached_prod": 0, "lanes": [1, 2]});
    assert_eq!(first["cohort"]["reverts"], reverts);
    assert_eq!(second["cohort"]["reverts"], reverts);
    let fixes = |lane: usize| second["lanes"][lane]["escapes"].clone();
    assert_eq!(
        fixes(0),
        json!([{"fix": "aaaaaaa1", "revert": true, "reached_prod": false}])
    );
    assert_eq!(
        fixes(1),
        json!([{"fix": "bbbbbbb2", "revert": true, "reached_prod": false}])
    );
    let called = std::fs::read_to_string(&log).unwrap();
    let once = "api --paginate repos/o/r/commits?since=2026-01-01T00:00:00.000Z&per_page=100 --jq .[] | [.sha, .commit.message] | @json\n";
    assert_eq!(called, once.repeat(2));
    // Without the scan, reverts are not known.
    let plain = run(&db, &bin, &["stats", "--work", "1"]);
    assert_eq!(plain["cohort"]["reverts"], Value::Null);
}
