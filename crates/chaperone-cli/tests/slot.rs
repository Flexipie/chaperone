mod common;

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

fn chaperone(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .env("CHAPERONE_SLOT_DIR", dir)
        .env("HOME", dir)
        .env_remove("XDG_DATA_HOME")
        .env("DAISY_AGENT", "lane-a")
        .env_remove("CHAPERONE_SLOT");
    cmd
}

/// `slot run -- sh -c <script>` in the background.
fn run(dir: &Path, script: &str) -> Child {
    let mut cmd = chaperone(dir, &["slot", "run", "--", "sh", "-c", script]);
    cmd.current_dir(dir).stderr(Stdio::piped()).spawn().unwrap()
}

fn list(dir: &Path) -> Value {
    let out = chaperone(dir, &["slot", "list"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone()
}

/// The commands of those holding and waiting, once `ready` holds of them.
fn until(dir: &Path, ready: impl Fn(&[String], &[String]) -> bool) -> (Vec<String>, Vec<String>) {
    let started = Instant::now();
    loop {
        let data = list(dir);
        let commands = |key: &str| -> Vec<String> {
            let rows = data[key].as_array().unwrap();
            rows.iter()
                .map(|r| r["command"].as_str().unwrap().to_string())
                .collect()
        };
        let (held, waiting) = (commands("held"), commands("waiting"));
        if ready(&held, &waiting) {
            return (held, waiting);
        }
        assert!(started.elapsed() < Duration::from_secs(30), "{data}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Two hold the default two slots and a third waits, saying for whom;
/// a limit that is not a whole number of 1 or more is refused.
#[test]
fn the_limit_holds() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let (a, b) = (
        run(d, "until [ -e go ]; do sleep 0.05; done"),
        run(d, "until [ -e go ]; do sleep 0.05; done"),
    );
    until(d, |held, _| held.len() == 2);
    let mut third = run(d, "echo third >> ran");
    let (held, waiting) = until(d, |_, waiting| waiting.len() == 1);
    assert_eq!(list(d)["limit"], 2);
    assert_eq!(
        (held.len(), waiting),
        (2, vec!["sh -c echo third >> ran".to_string()])
    );
    assert!(!d.join("ran").exists());
    let mut line = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(third.stderr.take().unwrap()),
        &mut line,
    )
    .unwrap();
    let busy = "sh -c until [ -e go ]; do sleep 0.05; done";
    assert_eq!(
        line,
        format!(
            "chaperone: lane-a waits for a heavy slot, held by lane-a `{busy}`, lane-a `{busy}`\n"
        )
    );
    std::fs::write(d.join("go"), "").unwrap();
    for child in [a, b, third] {
        assert!(child.wait_with_output().unwrap().status.success());
    }
    assert_eq!(std::fs::read_to_string(d.join("ran")).unwrap(), "third\n");

    for bad in ["0", "two"] {
        std::fs::write(d.join("limit"), bad).unwrap();
        let out = chaperone(d, &["slot", "run", "--", "true"])
            .output()
            .unwrap();
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(
            (out.status.code(), &err["error"]["code"]),
            (Some(1), &"invalid_input".into())
        );
    }
}

/// With one slot, waiters run in the order they came, each behind the one
/// before.
#[test]
fn waiters_run_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("limit"), "1").unwrap();
    let first = run(d, "until [ -e go ]; do sleep 0.05; done");
    until(d, |held, _| held.len() == 1);
    let mut queued = Vec::new();
    for name in ["b", "c", "d"] {
        queued.push(run(d, &format!("echo {name} >> order")));
        let n = queued.len();
        until(d, |_, waiting| waiting.len() == n);
    }
    let (_, waiting) = until(d, |_, _| true);
    let order: Vec<_> = ["b", "c", "d"]
        .map(|n| format!("sh -c echo {n} >> order"))
        .into();
    assert_eq!(waiting, order);
    let busy = "lane-a `sh -c until [ -e go ]; do sleep 0.05; done`";
    let mut line = String::new();
    let stderr = queued[2].stderr.take().unwrap();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(stderr), &mut line).unwrap();
    let ahead = "lane-a `sh -c echo b >> order`, lane-a `sh -c echo c >> order`";
    let says =
        format!("chaperone: lane-a waits for a heavy slot, held by {busy}; behind {ahead}\n");
    assert_eq!(line, says);
    std::fs::write(d.join("go"), "").unwrap();
    for child in std::iter::once(first).chain(queued) {
        assert!(child.wait_with_output().unwrap().status.success());
    }
    assert_eq!(
        std::fs::read_to_string(d.join("order")).unwrap(),
        "b\nc\nd\n"
    );
}

/// A failing command's exit code is `slot run`'s, a command that cannot
/// start is refused, and the slot is free after each.
#[test]
fn a_failing_command_frees_its_slot() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("limit"), "1").unwrap();
    let out = chaperone(d, &["slot", "run", "--", "sh", "-c", "exit 3"])
        .output()
        .unwrap();
    assert_eq!((out.status.code(), out.stdout.len()), (Some(3), 0));
    let killed = chaperone(d, &["slot", "run", "--", "sh", "-c", "kill -9 $$"])
        .output()
        .unwrap();
    assert_eq!(killed.status.code(), Some(128 + 9));
    let missing = chaperone(d, &["slot", "run", "--", "./no-such-command"])
        .output()
        .unwrap();
    let err: serde_json::Value = serde_json::from_slice(&missing.stderr).unwrap();
    let got = (missing.status.code(), &err["error"]["code"]);
    assert_eq!(got, (Some(1), &"invalid_input".into()), "{err}");
    assert_eq!(until(d, |_, _| true), (vec![], vec![]));
    let out = chaperone(d, &["slot", "run", "--", "true"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn a_program_is_found_in_the_cargo_folder() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("limit"), "1").unwrap();
    let program = |folder: &str, name: &str| {
        let folder = d.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join(name);
        common::program(&file, format!("echo {name} of $0\n"));
        file.display().to_string()
    };
    let only = program(".cargo/bin", "only-cargo-has");
    program(".cargo/bin", "both-have");
    let first = program("bin", "both-have");
    let run_in = |command: &[&str]| {
        let path = format!("{}:/usr/bin:/bin", d.join("bin").display());
        let mut cmd = chaperone(d, &[&["slot", "run", "--"], command].concat());
        cmd.env("HOME", d).env("PATH", path).output().unwrap()
    };
    let says = |command: &[&str]| String::from_utf8(run_in(command).stdout).unwrap();
    let found = format!("only-cargo-has of {only}\n");
    assert_eq!(says(&["only-cargo-has"]), found);
    assert_eq!(says(&["sh", "-c", "only-cargo-has"]), found);
    assert_eq!(says(&["both-have"]), format!("both-have of {first}\n"));

    std::fs::write(d.join("script"), "").unwrap();
    let denied = run_in(&[d.join("script").to_str().unwrap()]);
    let err = String::from_utf8(denied.stderr).unwrap();
    assert!(err.contains("Permission denied"), "{err}");

    let mut holder = run(d, "until [ -e go ]; do sleep 0.05; done");
    until(d, |held, _| held.len() == 1);
    let out = run_in(&["nowhere"]);
    std::fs::write(d.join("go"), "").unwrap();
    assert!(holder.wait().unwrap().success());
    let err: Value = serde_json::from_slice(&out.stderr).expect("no line of a wait before it");
    assert_eq!(err["error"]["code"], "invalid_input");
    let message = err["error"]["message"].as_str().unwrap();
    assert!(message.contains("~/.cargo/bin; install it"), "{message}");
}

/// A holder and a waiter killed with SIGKILL leave no trace: the next run
/// starts at once.
#[test]
fn a_dead_holder_and_waiter_are_taken_back() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("limit"), "1").unwrap();
    // Null stdio, a bounded sleep: an orphan left by the kill holds no pipe
    // of the test's, and ends by itself.
    let mut holder = chaperone(d, &["slot", "run", "--", "sleep", "5"]);
    let mut holder = holder
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    until(d, |held, _| held.len() == 1);
    let mut waiter = run(d, "true");
    until(d, |_, waiting| waiting.len() == 1);
    for child in [&mut waiter, &mut holder] {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    let started = Instant::now();
    let out = chaperone(d, &["slot", "run", "--", "true"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(until(d, |_, _| true), (vec![], vec![]));
}

/// A command inside the only slot that runs `slot run` again runs at once.
#[test]
fn a_slot_holder_runs_slot_run_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("limit"), "1").unwrap();
    let out = chaperone(
        d,
        &[
            "slot",
            "run",
            "--",
            BIN,
            "slot",
            "run",
            "--",
            "sh",
            "-c",
            "echo $CHAPERONE_SLOT",
        ],
    )
    .output()
    .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "0\n");
}

/// Lane 1 on o/a, held by lane-a's session s1, in the ledger beside `dir`.
fn lane(dir: &Path) -> impl Fn(&[&str]) -> Command {
    let db = dir.join("ledger.db").display().to_string();
    let dir = dir.to_path_buf();
    let on = move |args: &[&str]| {
        let mut cmd = chaperone(&dir, &[&["--db", &db], args].concat());
        cmd.env("DAISY_SESSION", "s1").env("CHAPERONE_WORK", "1");
        cmd
    };
    let create = ["work", "create", "--title", "t", "--repo", "o/a"];
    for args in [&["migrate"][..], &create, &["work", "claim", "1"]] {
        let out = on(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    on
}

fn data(mut cmd: Command) -> Value {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take()
}

/// A lane's job counts for the lane's repo, `--repo` wins, and outside a
/// lane, or with no ledger to read it from, a job has none.
#[test]
fn a_lanes_job_counts_for_its_repo() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let on = lane(d);
    let list = [BIN, "slot", "list"];
    let repo = |mut cmd: Command| {
        data({
            cmd.args(list);
            cmd
        })["held"][0]["repo"]
            .take()
    };
    assert_eq!(repo(on(&["slot", "run", "--"])), "o/a");
    assert_eq!(repo(on(&["slot", "run", "--repo", "o/x", "--"])), "o/x");
    let mut outside = on(&["slot", "run", "--"]);
    outside.env_remove("CHAPERONE_WORK");
    assert_eq!(repo(outside), Value::Null);
    let mut unknown = on(&["slot", "run", "--"]);
    unknown
        .env("CHAPERONE_WORK", "9")
        .env("DAISY_SESSION", "s9");
    assert_eq!(repo(unknown), Value::Null);
    let mut no_ledger = chaperone(d, &["--db", "/nowhere/l.db", "slot", "run", "--"]);
    no_ledger.env("CHAPERONE_WORK", "1");
    assert_eq!(repo(no_ledger), Value::Null);
}

/// The lane's wait and run are in `stats`; a write that is refused, or a
/// read-only session, leaves the command's own exit code and no record.
#[test]
fn a_lanes_wait_and_run_are_recorded_apart() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let on = lane(d);
    std::fs::write(d.join("limit"), "1").unwrap();
    let timing = || data(on(&["stats", "--work", "1"]))["lanes"][0]["timing"].take();
    let fails = ["slot", "run", "--", "sh", "-c", "exit 3"];

    let mut read_only = on(&fails);
    read_only.env("DAISY_CLI_READONLY", "1");
    assert_eq!(read_only.output().unwrap().status.code(), Some(3));
    let mut other = on(&fails);
    other.env("DAISY_SESSION", "s2");
    assert_eq!(other.output().unwrap().status.code(), Some(3));
    assert_eq!(timing(), Value::Null);

    let mut holder = run(d, "until [ -e go ]; do sleep 0.05; done");
    until(d, |held, _| held.len() == 1);
    let script = "sleep 0.3; exit 3";
    let mut waits = on(&["slot", "run", "--", "sh", "-c", script]);
    let mut waits = waits.stderr(Stdio::null()).spawn().unwrap();
    until(d, |_, waiting| waiting.len() == 1);
    std::thread::sleep(Duration::from_millis(1000));
    std::fs::write(d.join("go"), "").unwrap();
    assert!(holder.wait().unwrap().success());
    assert_eq!(waits.wait().unwrap().code(), Some(3));
    let timing = timing();
    let ms = |step: &str| timing[step]["total_ms"].as_i64().unwrap();
    assert_eq!(timing["slot_wait"]["runs"], json!(1), "{timing}");
    assert!(ms("slot_wait") >= 1000, "{timing}");
    assert!((300..1000).contains(&ms("slot_run")), "{timing}");
}
