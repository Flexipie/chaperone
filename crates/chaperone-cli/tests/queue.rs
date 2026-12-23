//! `queue` through the binary.

use std::process::Command;

use serde_json::Value;

/// `queue add --agent` is the CLI that runs the lane, never the writer.
#[test]
fn the_agent_of_an_item_is_not_who_queued_it() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
            .arg("--db")
            .arg(dir.path().join("ledger.db"))
            .args(args)
            .envs([("DAISY_AGENT", "orchestrator"), ("DAISY_SESSION", "s")])
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone()
    };
    run(&["migrate"]);
    run(&["queue", "limit", "1"]);
    let tracker = ["core-7", "--repo", "o/r", "--agent", "codex"];
    run(&[&["queue", "add"][..], &tracker].concat());
    let next = run(&["queue", "next"]);
    assert_eq!(next["start"][0]["key"], "CORE-7");
    assert_eq!(next["start"][0]["agent"], "codex");
}
