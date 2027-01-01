mod common;

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

struct Machine(tempfile::TempDir);

impl Machine {
    fn ready(profile: &str) -> Machine {
        let m = Machine(tempfile::tempdir().unwrap());
        for dir in ["bin", "home"] {
            std::fs::create_dir(m.path(dir)).unwrap();
        }
        let repo = m.path("repo");
        let git = |args: &[&str]| {
            let mut git = Command::new("git");
            git.args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"]);
            assert!(git.arg(&repo).args(args).status().unwrap().success());
        };
        std::fs::create_dir_all(repo.join(".chaperone")).unwrap();
        std::fs::write(repo.join(".chaperone/profile.toml"), profile).unwrap();
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-qm", "c"]);
        git(&["remote", "add", "origin", "git@github.com:o/r.git"]);
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        for bin in ["gh", "claude", "runner"] {
            m.bin(bin, "exit 0");
        }
        m.bin("cargo", "echo '    nextest  runs tests'");
        m.trust(
            &json!({"projects": {repo.to_str().unwrap(): {"hasTrustDialogAccepted": true}}})
                .to_string(),
        );
        m.run(&["migrate"]);
        m.run(&["queue", "level", "auto", repo.to_str().unwrap()]);
        m
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().canonicalize().unwrap().join(name)
    }

    fn bin(&self, name: &str, body: &str) {
        let at = self.path("bin").join(name);
        common::program(&at, body);
    }

    fn trust(&self, state: &str) {
        std::fs::write(self.path("home/.claude.json"), state).unwrap();
    }

    fn run(&self, args: &[&str]) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
            .arg("--db")
            .arg(self.path("ledger.db"))
            .args(args)
            .envs([("DAISY_AGENT", "owner"), ("DAISY_SESSION", "s")])
            .env_remove("CHAPERONE_WORK")
            .env("HOME", self.path("home"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("PATH", common::bare_path(&self.path("bin")))
            .output()
            .unwrap();
        let body = if out.status.success() {
            out.stdout
        } else {
            out.stderr
        };
        serde_json::from_slice(&body).unwrap()
    }

    fn found(&self) -> Vec<String> {
        let out = self.run(&["doctor"]);
        assert_eq!(out["error"]["code"], "drift", "{out}");
        let found = out["error"]["details"]["findings"]
            .as_array()
            .unwrap()
            .clone();
        let text = |f: &Value| {
            format!(
                "{}: {}",
                f["kind"].as_str().unwrap(),
                f["message"].as_str().unwrap()
            )
        };
        let mut found: Vec<_> = found.iter().map(text).collect();
        found.sort();
        found
    }
}

const PROFILE: &str = r#"[tests]
commands = [["env", "A=1", "cargo", "nextest", "run"], ["runner"]]
[smoke]
commands = [["./smoke.sh"]]
"#;

#[test]
fn doctor_names_what_would_stop_a_first_lane() {
    let m = Machine::ready(PROFILE);
    let smoke = m.path("repo/smoke.sh");
    common::program(&smoke, "");
    let clean = m.run(&["doctor"]);
    assert_eq!(
        clean["data"]["repos"]["o/r"],
        m.path("repo").to_str().unwrap(),
        "{clean}"
    );

    std::fs::remove_file(&smoke).unwrap();
    std::fs::remove_file(m.path("bin/runner")).unwrap();
    m.bin("cargo", "echo '    test  runs tests'");
    m.bin("gh", "echo 'no account' >&2; exit 1");
    m.trust(r#"{"projects": {}}"#);
    let want = [
        "login: gh is not logged in (`gh auth login`): gh auth status: no account",
        "tool: o/r: ./smoke.sh is not on PATH",
        "tool: o/r: cargo has no `nextest`",
        "tool: o/r: runner is not on PATH",
        "trust: o/r: Claude Code does not trust this folder: run `claude` in it once",
    ];
    assert_eq!(m.found(), want);

    std::fs::remove_dir_all(m.path("repo")).unwrap();
    assert_eq!(m.found()[0], "checkout: o/r: no checkout here");
}

#[test]
fn doctor_reports_what_it_cannot_read() {
    let m = Machine::ready("[tests]\ncommands = 1\n");
    m.trust("{");
    let found = m.found();
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found[0].starts_with("profile: o/r: profile "), "{found:?}");
    assert!(found[1].starts_with("trust: o/r: ") && found[1].contains(".claude.json: "));
    std::fs::remove_file(m.path("home/.claude.json")).unwrap();
    assert!(m.found()[1].contains(".claude.json: No such file"));
}

#[test]
fn doctor_names_tests_this_machine_can_run_none_of() {
    let here = std::env::consts::OS;
    let other = if here == "macos" { "linux" } else { "macos" };
    let suite = format!(
        "[[tests.suites]]\nname = \"far\"\nneeds = {{ system = \"{other}\" }}\ncommands = [[\"x\"]]\n"
    );
    let m = Machine::ready(&suite);
    let why = format!("far needs {other}, this machine is {here}");
    let want = [format!(
        "tool: o/r: this machine can run none of the tests: {why}"
    )];
    assert_eq!(m.found(), want);
    let m = Machine::ready(&format!("[tests]\ncommands = [[\"true\"]]\n{suite}"));
    let clean = m.run(&["doctor"]);
    assert!(clean["data"]["repos"]["o/r"].is_string(), "{clean}");
}

#[test]
fn doctor_finds_the_cargo_command_after_its_options() {
    for options in [
        &["--config", "net.offline=true"][..],
        &["--color", "always"],
        &["-Z", "unstable-options"],
        &["-C", "crates"],
        &["--explain", "E0308"],
        &["+nightly", "-Z", "unstable-options", "-C", "crates"],
        &["--color=always"],
        &["-Zunstable-options"],
        &["--locked", "-q"],
    ] {
        let doctor = |command: &[&str]| {
            let argv = [&["cargo"], options, command].concat();
            Machine::ready(&format!("[tests]\ncommands = [{argv:?}]\n"))
        };
        for command in [&["nextest", "run"][..], &[]] {
            let clean = doctor(command).run(&["doctor"]);
            assert_eq!(clean["ok"], true, "{options:?} {command:?}: {clean}");
        }
        let m = doctor(&["nextest", "run"]);
        m.bin("cargo", "echo '    test  runs tests'");
        let want = ["tool: o/r: cargo has no `nextest`"];
        assert_eq!(m.found(), want, "{options:?}");
    }
}
