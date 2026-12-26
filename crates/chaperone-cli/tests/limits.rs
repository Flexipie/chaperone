//! `pipeline limits` through the binary.

mod common;

use std::process::Command;

use serde_json::Value;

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
    run(&["work", "claim", "1"]);
    let lean7 = run(&["pipeline", "limits", "--work", "1"]);
    assert_eq!(lean7["pipeline"]["id"], "lean7");
    assert_eq!(lean7["limits"]["tidy_tokens"], 300_000);
}
