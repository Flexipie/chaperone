//! `timer` and the run record of `queue run` (#549).

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use chaperone_core::ledger::{Actor, Ledger};
use chaperone_core::queue::Level;
use serde_json::{Value, json};

const MAC: bool = cfg!(target_os = "macos");

const SYSTEMCTL: &str = r#"[ -e "$H/broken" ] && { echo "Failed to connect to bus" >&2; exit 1; }
case "$2" in
show) [ -e "$H/active" ] && echo active || echo inactive; exit;;
restart) touch "$H/active";;
disable) rm -f "$H/active";;
esac
echo "$*" >> "$H/calls"
"#;
const LAUNCHCTL: &str = r#"[ -e "$H/broken" ] && { echo "Domain does not support specified action" >&2; exit 125; }
case "$1" in
print) [ -e "$H/active" ] || { echo "Could not find service" >&2; exit 113; }; exit;;
bootstrap) [ -e "$H/active" ] && exit 5; touch "$H/active";;
bootout) rm "$H/active" || exit 3;;
esac
echo "$1" >> "$H/calls"
"#;

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Home {
        let h = Home {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(h.path("bin")).unwrap();
        h.script("systemctl", SYSTEMCTL);
        h.script("launchctl", LAUNCHCTL);
        h.script(
            "herdr",
            "echo '{\"result\":{\"agents\":[]}}'\necho \"$*\" >> \"$H/herdr\"\n",
        );
        h.ok(&["migrate"]);
        h
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn script(&self, name: &str, text: &str) {
        let path = self.path("bin").join(name);
        common::program(&path, text);
    }

    fn command(&self, args: &[&str]) -> Command {
        self.command_on(&self.path("ledger.db"), args)
    }

    fn command_on(&self, db: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chaperone"));
        cmd.arg("--db").arg(db).args(args);
        cmd.env("PATH", common::bare_path(&self.path("bin")));
        cmd.env("H", self.dir.path()).env("HOME", self.dir.path());
        cmd.envs([("DAISY_AGENT", "owner"), ("DAISY_SESSION", "s")]);
        for unset in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "DAISY_CLI_READONLY"] {
            cmd.env_remove(unset);
        }
        cmd.env_remove("CHAPERONE_WORK");
        cmd
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.command(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take()
    }

    fn fails(&self, args: &[&str]) -> (Output, String) {
        let out = self.command(args).output().unwrap();
        assert!(!out.status.success(), "{args:?}: {out:?}");
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        let why = err["error"]["message"].as_str().unwrap().into();
        (out, why)
    }

    fn files(&self) -> Vec<PathBuf> {
        let (dir, names) = match MAC {
            true => ("Library/LaunchAgents", &["com.chaperone.queue.plist"][..]),
            false => (
                ".config/systemd/user",
                &["chaperone-queue.service", "chaperone-queue.timer"][..],
            ),
        };
        names.iter().map(|n| self.path(dir).join(n)).collect()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.path("calls")).unwrap_or_default()
    }

    fn checkout(&self) -> String {
        let dir = self.path("checkout");
        let dir = dir.to_str().unwrap();
        let url = "git@github.com:o/r.git";
        for args in [
            &["init", "-q", dir][..],
            &["-C", dir, "remote", "add", "origin", url],
        ] {
            assert!(Command::new("git").args(args).status().unwrap().success());
        }
        dir.into()
    }
}

#[test]
fn install_check_and_remove_can_each_run_again() {
    let h = Home::new();
    let other = h.files()[0].with_file_name("other.timer");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, "mine").unwrap();
    let before = h.ok(&["timer", "check"]);
    assert_eq!(
        (&before["active"], &before["files"]),
        (&json!(false), &json!([]))
    );
    assert!(
        before["todo"]
            .as_str()
            .unwrap()
            .contains("`chaperone timer install`")
    );

    let first = h.ok(&["timer", "install"]);
    assert_eq!(first["files"], json!(h.files()));
    assert_eq!(h.ok(&["timer", "install"]), first);
    let check = h.ok(&["timer", "check"]);
    assert_eq!(
        (&check["active"], &check["todo"]),
        (&json!(true), &json!(null))
    );
    let ours = |f: &PathBuf| json!({ "path": f, "ours": true });
    assert_eq!(
        check["files"],
        json!(h.files().iter().map(ours).collect::<Vec<_>>())
    );

    std::fs::write(&h.files()[0], "# Written by `chaperone timer install`\nold").unwrap();
    h.ok(&["timer", "install"]);
    let now = std::fs::read_to_string(&h.files()[0]).unwrap();
    assert!(now.contains("queue run"), "{now}");

    assert_eq!(h.ok(&["timer", "remove"]), json!({ "removed": h.files() }));
    assert_eq!(h.ok(&["timer", "remove"]), json!({ "removed": [] }));
    assert_eq!(h.ok(&["timer", "check"])["active"], false);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "mine");
    let calls = match MAC {
        true => "bootstrap\nbootout\nbootstrap\nbootout\n".into(),
        false => {
            let install = "--user daemon-reload\n--user enable chaperone-queue.timer\n\
                           --user restart chaperone-queue.timer\n";
            install.repeat(3) + "--user disable --now chaperone-queue.timer\n--user daemon-reload\n"
        }
    };
    assert_eq!(h.calls(), calls);
}

#[test]
fn a_timer_it_did_not_write_is_refused_and_left_as_it_is() {
    let h = Home::new();
    std::fs::write(h.path("active"), "").unwrap();
    let (_, why) = h.fails(&["timer", "install"]);
    assert!(why.contains("did not install"), "{why}");
    assert!(!h.files()[0].exists());

    let last = h.files().pop().unwrap();
    std::fs::create_dir_all(last.parent().unwrap()).unwrap();
    std::fs::write(&last, "copied by hand").unwrap();
    for cmd in ["install", "remove"] {
        let (_, why) = h.fails(&["timer", cmd]);
        assert!(why.contains(last.to_str().unwrap()), "{why}");
        assert_eq!(std::fs::read_to_string(&last).unwrap(), "copied by hand");
    }
    let there = h.files().into_iter().filter(|f| f.exists());
    assert_eq!(there.collect::<Vec<_>>(), [last]);
    assert_eq!(h.ok(&["timer", "check"])["files"][0]["ours"], false);
    assert_eq!(h.calls(), "");
}

#[test]
fn a_level_says_when_no_timer_runs_and_when_that_cannot_be_read() {
    let h = Home::new();
    let checkout = h.checkout();
    let level = |level: &str| h.ok(&["queue", "level", level, &checkout])["timer"].take();
    for on in ["watch", "auto"] {
        let why = level(on).to_string();
        assert!(why.contains("`chaperone timer install`"), "{why}");
    }
    h.ok(&["timer", "install"]);
    assert_eq!(level("watch"), Value::Null);

    std::fs::write(h.path("broken"), "").unwrap();
    let why = level("auto").to_string();
    assert!(why.contains("not known"), "{why}");
    let check = h.ok(&["timer", "check"]);
    assert_eq!(check["active"], Value::Null);
    assert!(check["todo"].as_str().unwrap().contains("not known"));
    for file in h.files() {
        std::fs::remove_file(file).unwrap();
    }
    h.fails(&["timer", "install"]);
    assert!(!h.files()[0].exists());
}

#[test]
fn each_run_leaves_when_it_ran_and_what_came_of_it() {
    let h = Home::new();
    let last = || h.ok(&["timer", "check"])["last_run"].take();
    assert_eq!(last(), Value::Null);

    let did = h.ok(&["queue", "run"]);
    let run = last();
    assert_eq!((&run["did"], &run["error"]), (&did, &Value::Null));
    assert_eq!(
        (&did["started"], &did["orchestrators"]),
        (&json!([]), &json!([]))
    );
    assert!(run["started_at"].as_str() <= run["ended_at"].as_str());
    assert!(!h.path("herdr").exists(), "an idle run opens nothing");

    let db = rusqlite::Connection::open(h.path("ledger.db")).unwrap();
    db.pragma_update(None, "user_version", 999).unwrap();
    let (out, why) = h.fails(&["queue", "run"]);
    assert_eq!(out.status.code(), Some(3));
    let run = last();
    assert_eq!((&run["did"], &run["error"]), (&Value::Null, &json!(why)));
    assert!(run["ended_at"].is_string());

    std::fs::write(h.path("ledger.db.run"), "{cut").unwrap();
    assert!(last()["error"].is_string());
}

#[test]
fn a_record_that_cannot_be_written_takes_nothing_from_the_run() {
    let h = Home::new();
    let run = |db: &str| {
        let mut cmd = h.command_on(db.as_ref(), &["queue", "run"]);
        cmd.current_dir(h.dir.path()).output().unwrap()
    };
    assert!(run("ledger.db").status.success());
    let record = h.path("ledger.db.run");
    assert!(record.exists());

    assert!(!run("typo/ledger.db").status.success());
    assert!(!h.path("typo").exists());

    std::fs::remove_file(&record).unwrap();
    std::fs::create_dir(&record).unwrap();
    let did = h.ok(&["queue", "run"]);
    assert_eq!(did["started"], json!([]));
    assert!(did["record_error"].is_string());
}

#[test]
fn a_run_that_was_killed_shows_as_one_that_never_ended() {
    let h = Home::new();
    let checkout = h.checkout();
    let who = Actor {
        agent: Some("owner".into()),
        session: Some("s".into()),
    };
    let ledger = Ledger::open(&h.path("ledger.db")).unwrap();
    let set = ledger.level_set(&who, "o/r", Level::Watch, &checkout, None, false);
    set.unwrap().unwrap();
    h.script("herdr", "touch \"$H/asked\"\nexec sleep 3\n");
    let mut run = h.command(&["queue", "run"]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !h.path("asked").exists() {
        assert!(Instant::now() < deadline, "the run asked herdr nothing");
        std::thread::sleep(Duration::from_millis(10));
    }
    run.kill().unwrap();
    run.wait().unwrap();
    let run = h.ok(&["timer", "check"])["last_run"].take();
    assert!(run["started_at"].is_string());
    assert_eq!(run["ended_at"], Value::Null);
}

/// macOS keeps `lsof` there, which `cleanup` and a cancelled handoff call.
#[test]
fn the_macs_timer_has_usr_sbin_on_its_path() {
    let plist = include_str!("../../../timers/com.chaperone.queue.plist");
    let path = plist.split('"').find(|s| s.contains(":/usr/bin")).unwrap();
    assert!(path.split(':').any(|dir| dir == "/usr/sbin"), "{path}");
}
