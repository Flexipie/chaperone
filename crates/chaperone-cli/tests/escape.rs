//! `stats --scan-reverts` through the binary, with a fake `gh` first on
//! `PATH` that logs its argv and lists the base branch's commits.

mod common;

use std::path::{Path, PathBuf};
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

/// A ledger with lanes 1 and 2 merged on `o/r` in January and lane 3 on
/// `o/other`, and a fake `gh` listing five base-branch commits: a revert of
/// lane 1's merge commit, a squashed revert PR of lane 2's PR, a commit
/// naming no lane's merge, a second revert of lane 1's PR, and a revert of
/// lane 3's merge commit with an empty subject.
fn setup(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let (db, bin, log) = (dir.join("ledger.db"), dir.join("bin"), dir.join("gh.log"));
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
        json!(["ddddddd4", "Revert \"t (#1)\" (#7)\n\nReverts o/r#1"]),
        json!(["eeeeeee5", "\nThis reverts commit 3333333."]),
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
    for (id, repo, sha, at) in [
        ("1", "o/r", SHA1, "2026-01-01T00:00:00.000Z"),
        ("2", "o/r", "2222222", "2026-01-03T00:00:00.000Z"),
        ("3", "o/other", "3333333", "2026-01-03T00:00:00.000Z"),
    ] {
        run(
            &db,
            &bin,
            &["work", "create", "--title", "t", "--repo", repo],
        );
        let claimed = run(&db, &bin, &["work", "claim", id, "--branch", "b"]);
        common::restamp(&db, id.parse().unwrap(), "v20");
        let pr = format!("{repo}#{id}");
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
    (db, bin, log)
}

const CALL: &str = "api --paginate repos/o/r/commits?since=2026-01-01T00:00:00.000Z&per_page=100 --jq .[] | [.sha, .commit.message] | @json\n";

/// A revert of a lane's merge commit, and a squashed revert PR naming
/// another lane's PR, are each recorded once, on the lane that merged it,
/// however often the scan runs; a commit naming no lane's merge is not, nor
/// a second revert of a merge already reverted.
#[test]
fn the_scan_records_each_revert_once() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bin, log) = setup(dir.path());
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
    assert_eq!(std::fs::read_to_string(&log).unwrap(), CALL.repeat(2));
    // The note is the subject, a line separator read as a space.
    assert_eq!(notes(&db, 1), ["Revert \"t u\""]);
    // A revert with an empty subject is noted as one.
    run(&db, &bin, &["stats", "--work", "3", "--scan-reverts"]);
    assert_eq!(notes(&db, 3), ["revert"]);
    // Without the scan, reverts are not known.
    let plain = run(&db, &bin, &["stats", "--work", "1"]);
    assert_eq!(plain["cohort"]["reverts"], Value::Null);
}

/// `pipeline history --repo o/r --scan-reverts` scans only that repo's
/// merges and prints the version's reverts; a merge already holding a
/// revert recorded by hand, under another fix, is not recorded again.
#[test]
fn pipeline_history_scans_its_repo() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bin, log) = setup(dir.path());
    let manual = [
        "escape",
        "record",
        "--pr",
        "o/r#2",
        "--fix",
        "o/r#5",
        "--note",
        "reverted, it reached users",
        "--reached-prod",
        "--revert",
    ];
    run(&db, &bin, &manual);
    let dotfiles = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../chaperone-core/tests/fixtures/dotfiles"
    );
    let history = [
        "pipeline",
        "history",
        "--dotfiles",
        dotfiles,
        "--repo",
        "o/r",
        "--scan-reverts",
    ];
    let out = run(&db, &bin, &history);
    let versions = out["versions"].as_array().unwrap();
    let row = versions
        .iter()
        .find(|v| v["lane_ids"] == json!([1, 2]))
        .unwrap();
    let reverts = json!({"count": 2, "per_merged_pr": 1.0, "reached_prod": 1, "lanes": [1, 2]});
    assert_eq!(row["cohort"]["reverts"], reverts);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), CALL);
    assert_eq!(notes(&db, 2), ["reverted, it reached users"]);
}

/// The notes of `lane`'s `escape.recorded`, in log order.
fn notes(db: &Path, lane: i64) -> Vec<String> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let sql = "SELECT json_extract(payload_json, '$.note') FROM events
        WHERE kind = 'escape.recorded' AND lane_id = ?1 ORDER BY id";
    let mut stmt = conn.prepare(sql).unwrap();
    let rows = stmt.query_map([lane], |r| r.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}
