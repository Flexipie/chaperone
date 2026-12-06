//! `merge` through the binary, with a fake `gh` first on `PATH` that logs
//! its argv, answers `pr view` from view.json and turns it MERGED on `pr
//! merge`, and a fake `herdr` that logs its argv. The gates, GitHub's head
//! and the replay are writer.rs's tests.

mod common;

use std::process::Command;

use chaperone_core::ledger::{Actor, Applied, EventKind, Ledger, Mutation};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

/// The lane's session, and its agent under a new session, are refused
/// before any gh call; the owner's run without --head merges the handoff
/// head with the exact argv and, the lease live, tells the lane once. A
/// herdr that fails is reported, and the merge still succeeds.
#[test]
fn merge_is_the_owners_and_defaults_to_the_handoff_head() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bin) = (dir.path().join("ledger.db"), dir.path().join("bin"));
    std::fs::create_dir(&bin).unwrap();
    let (log, view, merged) = (
        dir.path().join("gh.log"),
        dir.path().join("view.json"),
        dir.path().join("merged.json"),
    );
    let gh = bin.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$*\" >> {log:?}\n\
             case $2 in view) cat {view:?};; merge) cp {merged:?} {view:?};; esac\n"
        ),
    )
    .unwrap();
    let herdr_log = dir.path().join("herdr.log");
    let herdr = bin.join("herdr");
    let fake_herdr = |exit: u8| {
        let body = format!("#!/bin/sh\necho \"$*\" >> {herdr_log:?}\necho down >&2\nexit {exit}\n");
        std::fs::write(&herdr, body).unwrap();
    };
    fake_herdr(0);
    for f in [&gh, &herdr] {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(f, mode).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |agent: &str, session: &str, args: &[&str]| -> (bool, Value) {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&db)
            .args(args)
            .args(["--agent", agent, "--session", session])
            .env("PATH", &path)
            .output()
            .unwrap();
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        (ok, v[if ok { "data" } else { "error" }].clone())
    };
    let migrate = Command::new(BIN)
        .arg("--db")
        .arg(&db)
        .arg("migrate")
        .status();
    assert!(migrate.unwrap().success());
    let head = format!("abc1234{}", "d".repeat(33));
    let handoff = dir.path().join("handoff.json");
    let body = json!({"summary": "s", "commit": head, "pull_request": "o/r#1"});
    std::fs::write(&handoff, body.to_string()).unwrap();
    for args in [
        &["work", "create", "--title", "t"][..],
        &["work", "claim", "1"],
    ] {
        assert!(run("lane", "lane", args).0, "{args:?}");
    }
    for (who, args) in [
        (
            "lane",
            &["work", "handoff", "1", handoff.to_str().unwrap()][..],
        ),
        ("owner", &["work", "ready", "1", "--yes"]),
    ] {
        let (ok, out) = run(who, who, args);
        assert!(ok, "{args:?}: {out}");
    }
    // The harness's YES verdict on the handoff head.
    let verdict = json!({"check": "merge_verdict", "outcome": "ran", "head_sha": head,
        "decision": "yes", "producer": {"kind": "harness"}});
    let m = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(verdict).unwrap(),
    };
    let actor = Actor {
        agent: Some("verdict".into()),
        session: Some("verdict".into()),
    };
    let ledger = Ledger::open(&db).unwrap();
    let at = ledger.now().unwrap();
    let applied = ledger.apply(&actor, None, &at, m).unwrap();
    assert!(matches!(applied, Applied::Committed(_)), "{applied:?}");
    let pr = |file: &std::path::Path, state: &str| {
        let pr = json!({"state": state, "headRefOid": head, "mergeCommit": {"oid": "e".repeat(40)},
            "mergedAt": "2026-11-09T10:00:00Z"});
        std::fs::write(file, pr.to_string()).unwrap();
    };
    pr(&view, "OPEN");
    pr(&merged, "MERGED");
    for session in ["lane", "fresh"] {
        let (ok, err) = run("lane", session, &["merge", "--work", "1"]);
        assert!(!ok && err["code"] == "invalid_input", "{err}");
        assert_eq!(
            err["message"],
            "only the owner merges this lane; ask the owner"
        );
        assert!(!log.exists());
    }

    let args = ["merge", "--work", "1", "--rating", "clean"];
    let (ok, out) = run("owner", "owner", &args);
    assert!(ok, "{out}");
    let sha = "e".repeat(40);
    let mut done = json!({"work_id": 1, "pr": "o/r#1", "merge_sha": sha, "done_by": "lane",
        "told": true, "tell_error": null, "rating": "clean"});
    assert_eq!(out, done);
    let told = format!(
        "agent prompt lane Owner (chaperone merge): merged o/r#1 as {sha} (work merged \
         recorded). Hand off work 1 done the /ship way.\n"
    );
    assert_eq!(std::fs::read_to_string(&herdr_log).unwrap(), told);
    fake_herdr(1);
    let (ok, out) = run("owner", "owner", &["merge", "--work", "1"]);
    assert!(ok, "{out}");
    done["told"] = json!(false);
    done["tell_error"] = json!("herdr agent prompt: down");
    done["rating"] = json!(null);
    assert_eq!(out, done);
    let log = std::fs::read_to_string(&log).unwrap();
    let merges: Vec<_> = log.lines().filter(|l| l.starts_with("pr merge")).collect();
    let merge = format!("pr merge 1 -R o/r --squash --delete-branch --match-head-commit {head}");
    assert_eq!(merges, [merge]);
}

/// On v21 `work merged` asks GitHub: a PR in another repo, from a fork,
/// from another branch or not merged is refused, each saying which; else the merge is GitHub's (not the
/// flags'), and a lane with no PR takes it as its `pr_ref`; a lane with one
/// refuses any other. Bad input makes no gh call, and a gh that fails is
/// `internal`. lean1 asks GitHub too; off both the merge's flags are required.
#[test]
fn work_merged_on_v21_records_what_github_shows() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bin, view) = (
        dir.path().join("ledger.db"),
        dir.path().join("bin"),
        dir.path().join("view.json"),
    );
    std::fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    let log = dir.path().join("gh.log");
    std::fs::write(
        &gh,
        format!("#!/bin/sh\necho \"$*\" >> {log:?}\ncat {view:?}\n"),
    )
    .unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&gh, mode).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |args: &[&str]| -> (bool, Value) {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&db)
            .args(args)
            .envs([("DAISY_AGENT", "lane"), ("DAISY_SESSION", "lane")])
            .env("PATH", &path)
            .output()
            .unwrap();
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        (ok, v[if ok { "data" } else { "error" }].clone())
    };
    for args in [
        &["migrate"][..],
        &["work", "create", "--title", "t", "--repo", "o/r"],
        &["work", "claim", "1", "--branch", "lane-b"],
        &["work", "create", "--title", "t"],
        &["work", "claim", "2"],
    ] {
        assert!(run(args).0, "{args:?}");
    }
    common::restamp(&db, 2, "v20");
    let (ok, err) = run(&["work", "merged", "2", "--pr", "o/r#9"]);
    assert!(
        !ok && err["message"] == "--merge-sha is required off v21",
        "{err}"
    );
    common::restamp(&db, 2, "lean1");
    let (ok, err) = run(&["work", "merged", "2", "--pr", "o/r"]);
    assert!(
        !ok && err["message"] == "--pr must be owner/repo#N, got o/r",
        "{err}"
    );
    // A branch "fork" is the lane's branch name from another repository.
    let merged = |pr: &str, branch: &str, state: &str| {
        let fork = branch == "fork";
        let v = json!({"headRefName": if fork { "lane-b" } else { branch },
            "isCrossRepository": fork, "headRefOid": "1234567abc", "state": state,
            "mergeCommit": {"oid": "abcdef1"}, "mergedAt": "2026-11-05T10:00:00Z"});
        std::fs::write(&view, v.to_string()).unwrap();
        // The flags are not GitHub's, so they are not what is recorded.
        let flags = ["--merge-sha", "fffffff", "--head", "eeeeeee"];
        run(&[&["work", "merged", "1", "--pr", pr][..], &flags].concat())
    };
    for (pr, branch, state, why) in [
        (
            "x/y#5",
            "lane-b",
            "MERGED",
            "x/y#5 is not in the lane's repo o/r",
        ),
        (
            "o/r#5",
            "fork",
            "MERGED",
            "o/r#5 has its head in another repository on GitHub",
        ),
        (
            "o/r#5",
            "other",
            "MERGED",
            "o/r#5 has head branch other on GitHub, not the lane's branch lane-b",
        ),
        ("o/r#5", "lane-b", "OPEN", "o/r#5 is not merged on GitHub"),
    ] {
        let (ok, err) = merged(pr, branch, state);
        assert!(!ok && err["message"] == why, "{why}: {err}");
    }
    std::fs::remove_file(&log).unwrap();
    for bad in ["not a pr", "o/r#abc"] {
        let (ok, err) = merged(bad, "lane-b", "MERGED");
        assert!(
            !ok && err["code"] == "invalid_input" && !log.exists(),
            "{err}"
        );
    }
    std::fs::remove_file(&view).unwrap();
    let (ok, err) = run(&["work", "merged", "1", "--pr", "o/r#5"]);
    assert!(!ok && err["code"] == "internal", "{err}");
    let (ok, out) = merged("o/r#5", "lane-b", "MERGED");
    assert!(ok, "{out}");
    let p = &out["payload"];
    assert_eq!(
        (&p["merge_sha"], &p["head_sha"], &p["merged_at"]),
        (
            &json!("abcdef1"),
            &json!("1234567abc"),
            &json!("2026-11-05T10:00:00.000Z")
        )
    );
    assert_eq!(run(&["work", "get", "1"]).1["pr_ref"], "o/r#5");
    // The lane moves on to another PR; the old merge is not its PR now.
    let at = run(&["work", "get", "1"]).1["updated_at"].clone();
    let update = ["work", "update", "1", "--pr", "o/r#6"];
    let cas = ["--expected-updated-at", at.as_str().unwrap()];
    assert!(run(&[&update[..], &cas].concat()).0);
    let (ok, err) = merged("o/r#5", "lane-b", "MERGED");
    assert!(
        !ok && err["message"] == "o/r#5 is not the lane's PR o/r#6",
        "{err}"
    );
    assert_eq!(run(&["work", "get", "1"]).1["pr_ref"], "o/r#6");
}

/// A lane created with no --repo takes the repo of the lane its session
/// holds, or of one with its lane key, so its merge records and its done
/// handoff passes (#385). One with nothing to take is given a repo once.
#[test]
fn a_lane_split_off_without_a_repo_records_its_merge() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bin, view) = (
        dir.path().join("ledger.db"),
        dir.path().join("bin"),
        dir.path().join("view.json"),
    );
    std::fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, format!("#!/bin/sh\ncat {view:?}\n")).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&gh, mode).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |session: &str, args: &[&str]| -> (bool, Value) {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&db)
            .args(args)
            .envs([("DAISY_AGENT", "lane"), ("DAISY_SESSION", session)])
            .env("PATH", &path)
            .output()
            .unwrap();
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        (ok, v[if ok { "data" } else { "error" }].clone())
    };
    let repo = |id: &str| run("s", &["work", "get", id]).1["repo_slug"].clone();
    let lane_key = ["--lane", "K:A"];
    let spec_file = dir.path().join("spec.md");
    std::fs::write(&spec_file, "# s\n").unwrap();
    let spec = spec_file.to_str().unwrap();
    for (session, args) in [
        ("s", &["migrate"][..]),
        (
            "s",
            &[
                "work", "create", "--title", "a", "--repo", "o/r", "--lane", "K:A",
            ],
        ),
        ("s", &["work", "claim", "1"]),
        ("s", &["work", "create", "--title", "b"]),
        ("t", &["work", "claim", "2", "--branch", "b"]),
        ("u", &["work", "create", "--title", "c"]),
        (
            "u",
            &[&["work", "create", "--title", "d"][..], &lane_key].concat(),
        ),
        ("u", &["work", "create", "--title", "e", "--repo", "x/y"]),
        (
            "u",
            &["spec", "create", "--parent", "o/r#1", "--file", spec],
        ),
        (
            "u",
            &[
                &["work", "create", "--title", "g", "--spec", "o/r#1"][..],
                &lane_key,
            ]
            .concat(),
        ),
    ] {
        assert!(run(session, args).0, "{args:?}");
    }
    assert_eq!(
        ["2", "3", "4", "5", "6"].map(repo),
        [
            json!("o/r"),
            Value::Null,
            json!("o/r"),
            json!("x/y"),
            Value::Null
        ]
    );
    let v = json!({"headRefName": "b", "isCrossRepository": false, "headRefOid": "1234567abc",
        "state": "MERGED", "mergeCommit": {"oid": "abcdef1"}, "mergedAt": "2026-12-05T10:00:00Z"});
    std::fs::write(&view, v.to_string()).unwrap();
    let (ok, out) = run("t", &["work", "merged", "2", "--pr", "o/r#7"]);
    assert!(ok, "{out}");
    let handoff = dir.path().join("done.json");
    let body = json!({"summary": "s", "status": "done", "commit": "1234567abc"});
    std::fs::write(&handoff, body.to_string()).unwrap();
    let (ok, out) = run("t", &["work", "handoff", "2", handoff.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert_eq!(run("s", &["work", "get", "2"]).1["status"], "done");
    // Done let go of lane 2, so its session holds no lane to take from.
    let (ok, out) = run("t", &["work", "create", "--title", "f"]);
    assert!(ok && out["repo_slug"].is_null(), "{out}");

    let set = |to: &str| {
        let at = run("u", &["work", "get", "3"]).1["updated_at"].clone();
        let cas = ["--expected-updated-at", at.as_str().unwrap()];
        run(
            "u",
            &[&["work", "update", "3", "--repo", to][..], &cas].concat(),
        )
    };
    assert!(set("o/r").0);
    let (ok, err) = set("x/y");
    assert!(
        !ok && err["message"] == "work item 3 is in o/r; its repo is set once",
        "{err}"
    );
    assert_eq!(repo("3"), "o/r");
}
