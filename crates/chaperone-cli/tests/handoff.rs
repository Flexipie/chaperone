//! `work handoff` through the binary: the CLI reads the lane's commit in
//! its worktree and the write compares the handoff with it.

use std::process::Command;

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

/// A ready handoff that names another commit than the lane's branch is on
/// is refused with the real one; a done handoff is left to the gate.
#[test]
fn a_ready_handoff_is_checked_against_the_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let (wt, db) = (dir.path().join("wt"), dir.path().join("ledger.db"));
    std::fs::create_dir(&wt).unwrap();
    let (wt, db) = (wt.to_str().unwrap(), db.to_str().unwrap());
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-C", wt, "-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "feat"]);
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    let head = git(&["rev-parse", "HEAD"]);
    // The error object on a refusal, None when the command succeeded.
    let run = |args: &[&str]| -> Option<Value> {
        let out = Command::new(BIN)
            .args(["--db", db])
            .args(args)
            .args(["--agent", "claude", "--session", "lane"])
            .output()
            .unwrap();
        (!out.status.success()).then(|| serde_json::from_slice(&out.stderr).unwrap())
    };
    assert!(
        Command::new(BIN)
            .args(["--db", db, "migrate"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(run(&["work", "create", "--title", "t"]), None);
    assert_eq!(
        run(&["work", "claim", "1", "--worktree", wt, "--branch", "feat"]),
        None
    );
    let handoff = |status: &str| {
        let file = dir.path().join("handoff.json");
        let json =
            format!(r#"{{"summary":"s","status":"{status}","ready":true,"commit":"def5678"}}"#);
        std::fs::write(&file, json).unwrap();
        run(&["work", "handoff", "1", file.to_str().unwrap()]).unwrap()["error"].clone()
    };
    let refused = handoff("review");
    assert_eq!(refused["code"], "invalid_input");
    assert!(
        refused["message"].as_str().unwrap().contains(&head),
        "{refused}"
    );
    assert_eq!(handoff("done")["code"], "gate_denied");
}

/// A cancelled handoff stops what still runs in the lane's worktree, lists
/// it, and leaves a process elsewhere running.
#[test]
fn a_cancelled_handoff_stops_what_runs_in_the_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let (wt, elsewhere) = (dir.path().join("wt"), dir.path().join("elsewhere"));
    std::fs::create_dir_all(wt.join("sub")).unwrap();
    std::fs::create_dir(&elsewhere).unwrap();
    let db = dir.path().join("ledger.db");
    let chaperone = |args: &[&str]| {
        let out = Command::new(BIN).arg("--db").arg(&db).args(args).output();
        let out = out.unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    // As a lane leaves a dev server once its agent is gone: an orphan in a
    // session of its own, with no terminal.
    let sleep = |cwd: &std::path::Path| -> String {
        let setsid = "perl -MPOSIX -e 'POSIX::setsid() or die; exec @ARGV' sleep 600";
        let script = format!("{setsid} </dev/null >/dev/null 2>&1 & echo $!");
        let out = Command::new("sh")
            .args(["-c", &script])
            .current_dir(cwd)
            .output();
        let pid = String::from_utf8(out.unwrap().stdout).unwrap();
        let pid = pid.trim().to_string();
        // Until perl's setsid it is in the caller's group, which is spared.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let mut ps = Command::new("ps");
            let ps = ps.args(["-o", "command=", "-p", &pid]).output();
            let ps = ps.unwrap().stdout;
            if String::from_utf8_lossy(&ps).trim() == "sleep 600" {
                return pid;
            }
            assert!(std::time::Instant::now() < until, "{pid} never started");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    let alive = |pid: &str| {
        Command::new("/bin/kill")
            .args(["-0", pid])
            .status()
            .unwrap()
            .success()
    };
    let (inside, outside) = (sleep(&wt.join("sub")), sleep(&elsewhere));
    let actor = ["--agent", "claude", "--session", "lane"];
    chaperone(&["migrate"]);
    chaperone(&[&["work", "create", "--title", "t"][..], &actor].concat());
    let claim = ["work", "claim", "1", "--worktree", wt.to_str().unwrap()];
    chaperone(&[&claim[..], &actor].concat());
    let file = dir.path().join("handoff.json");
    std::fs::write(&file, r#"{"summary":"s","status":"cancelled"}"#).unwrap();
    let handoff = ["work", "handoff", "1", file.to_str().unwrap()];
    let out = chaperone(&[&handoff[..], &actor].concat());
    let stopped = &out["data"]["stopped"];
    assert_eq!(stopped.as_array().map(Vec::len), Some(1), "{out}");
    assert_eq!(stopped[0]["pid"].to_string(), inside, "{out}");
    assert_eq!(stopped[0]["command"], "sleep 600", "{out}");
    let real = wt.join("sub").canonicalize().unwrap();
    assert_eq!(stopped[0]["cwd"], real.to_str().unwrap(), "{out}");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while alive(&inside) && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!alive(&inside));
    assert!(alive(&outside));
    assert!(
        Command::new("/bin/kill")
            .arg(&outside)
            .status()
            .unwrap()
            .success()
    );
}
