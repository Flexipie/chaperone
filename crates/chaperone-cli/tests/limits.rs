//! `pipeline limits` through the binary.

mod common;

use std::process::Command;

use serde_json::Value;

/// Each lane prints its own pipeline's table: a v21 lane's, a lean4 lane's.
#[test]
fn limits_are_the_lanes_pipelines() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let run = |args: &[&str]| -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
            .arg("--db")
            .arg(&db)
            .args(args)
            .envs([("DAISY_AGENT", "lane"), ("DAISY_SESSION", "lane")])
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone()
    };
    run(&["migrate"]);
    run(&["work", "create", "--title", "t"]);
    run(&["work", "create", "--title", "u"]);
    run(&["work", "claim", "1"]);
    run(&["work", "claim", "2"]);
    common::restamp(&db, 1, "v21");
    let v21 = run(&["pipeline", "limits", "--work", "1"]);
    assert_eq!(v21["pipeline"]["id"], "v21");
    assert_eq!(v21["limits"]["review_rounds"], 3);
    let lean4 = run(&["pipeline", "limits", "--work", "2"]);
    assert_eq!(lean4["pipeline"]["id"], "lean4");
    assert_eq!(lean4["limits"]["review_rounds"], 1);
}
