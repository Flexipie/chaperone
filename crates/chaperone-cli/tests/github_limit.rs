//! GitHub's limit through the binary, with a fake `gh` that logs its calls and refuses while
//! `refuse` holds the words to refuse with.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const GRAPHQL: &str = "GraphQL: API rate limit already exceeded for user ID 1.";
const REST: &str = "gh: API rate limit exceeded for user ID 1. (HTTP 403)";
const GH: &str = r#"#!/bin/sh
echo "$*" >>"$H/calls"
[ "$2" = rate_limit ] && exec cat "$H/limits"
[ -s "$H/refuse" ] && { cat "$H/refuse" >&2; exit 1; }
echo 'gh: Not Found (HTTP 404)' >&2; [ "$1" = api ] && exit 1
echo '{"state":"OPEN","headRefName":"b","isCrossRepository":false}'
"#;

struct Setup {
    dir: tempfile::TempDir,
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap().as_secs()
}

fn clock(at: u64) -> String {
    let minutes = at.div_ceil(60);
    format!("{:02}:{:02} UTC", minutes / 60 % 24, minutes % 60)
}

impl Setup {
    fn new() -> Setup {
        let s = Setup {
            dir: tempfile::tempdir().unwrap(),
        };
        s.set("gh", GH);
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(s.path("gh"), mode).unwrap();
        s.run(&["migrate"]);
        s.run(&["work", "create", "--title=t", "--repo=o/r"]);
        s.run(&["work", "claim", "1", "--branch=b"]);
        s
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    fn left(&self, graphql: u64, core: u64, reset: u64) {
        let of = |left: u64| json!({ "limit": 5000, "remaining": left, "reset": reset });
        let limits = json!({ "resources": { "graphql": of(graphql), "core": of(core) } });
        self.set("limits", &limits.to_string());
    }

    fn run(&self, args: &[&str]) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
            .arg("--db")
            .arg(self.path("ledger.db"))
            .args(args)
            .envs([("DAISY_AGENT", "a"), ("DAISY_SESSION", "s")])
            .env_remove("CHAPERONE_WORK")
            .env("H", self.dir.path())
            .env("PATH", common::bare_path(self.dir.path()))
            .output()
            .unwrap();
        let text = match out.status.success() {
            true => &out.stdout,
            false => &out.stderr,
        };
        serde_json::from_slice(text).unwrap_or_else(|_| panic!("{out:?}"))
    }

    /// By GraphQL.
    fn merged(&self) -> Value {
        self.run(&["work", "merged", "1", "--pr", "o/r#10"])["error"].take()
    }

    /// The repo's profile, by REST.
    fn profile(&self) -> String {
        let said = self.run(&["issues", "--repo", "o/r"]);
        said["error"]["message"].as_str().unwrap().into()
    }

    /// Since the last time it was asked.
    fn calls(&self) -> Vec<String> {
        let calls = std::fs::read_to_string(self.path("calls")).unwrap_or_default();
        self.set("calls", "");
        calls.lines().map(String::from).collect()
    }

    fn kept(&self) -> Value {
        let text = std::fs::read(self.path("ledger.db.github-limit")).unwrap();
        serde_json::from_slice(&text).unwrap()
    }

    fn keep(&self, until: u64, unknown: u32) {
        let kept = json!({ "graphql": { "until": until, "unknown": unknown } });
        self.set("ledger.db.github-limit", &kept.to_string());
    }
}

fn message(error: &Value) -> &str {
    error["message"].as_str().unwrap()
}

#[test]
fn a_used_up_limit_says_its_reset_and_no_process_asks_before_it() {
    let s = Setup::new();
    let reset = now() + 1800;
    s.left(0, 4000, reset);
    s.set("refuse", GRAPHQL);
    let says = format!(
        "GitHub's hourly limit is used up, it resets at {}",
        clock(reset)
    );
    let error = s.merged();
    assert!(message(&error).contains(&says), "{error}");
    assert_eq!(error["retryable"], true);
    assert_eq!(s.calls().len(), 2, "the call and rate_limit");

    s.set("refuse", "");
    let error = s.merged();
    assert!(message(&error).contains(&says), "{error}");
    assert_eq!(s.calls(), [""; 0]);

    s.keep(now() - 1, 0);
    assert!(message(&s.merged()).contains("is not merged on GitHub"));
    assert_eq!(s.calls().len(), 1);
    assert_eq!(s.kept(), json!({}));
}

#[test]
fn a_refusal_with_points_left_waits_longer_each_time_and_gives_no_reset() {
    let s = Setup::new();
    s.set("refuse", GRAPHQL);
    let waited = |unknown: u32| {
        s.keep(now() - 1, unknown);
        let error = s.merged();
        assert!(message(&error).contains("is not known"), "{error}");
        assert_eq!(error["retryable"], true);
        let kept = s.kept()["graphql"].clone();
        assert_eq!(kept["unknown"], unknown + 1);
        kept["until"].as_u64().unwrap() - now()
    };
    s.left(4807, 5000, now() + 1800);
    assert!((110..=120).contains(&waited(0)));
    assert!((230..=240).contains(&waited(1)));
    assert!((590..=600).contains(&waited(30)));
    std::fs::remove_file(s.path("limits")).unwrap();
    assert!((110..=120).contains(&waited(0)), "rate_limit not read");
}

#[test]
fn graphql_and_rest_wait_apart() {
    for (left, words) in [((0, 5000), GRAPHQL), ((5000, 0), REST)] {
        let s = Setup::new();
        s.left(left.0, left.1, now() + 1800);
        s.set("refuse", words);
        let (used, other) = match left.0 {
            0 => (message(&s.merged()).to_string(), "api "),
            _ => (s.profile(), "pr view"),
        };
        assert!(used.contains("resets at"), "{used}");
        s.set("refuse", "");
        s.calls();
        s.merged();
        s.profile();
        let calls = s.calls();
        assert!(!calls.is_empty(), "{words}");
        assert!(calls.iter().all(|c| c.starts_with(other)), "{calls:?}");
    }
}

#[test]
fn a_broken_wait_holds_nothing() {
    let s = Setup::new();
    s.set("ledger.db.github-limit", "{\"graphql\":");
    s.merged();
    assert_eq!(s.calls().len(), 1);
    s.keep(now() + 86400, 0);
    s.merged();
    assert_eq!(s.calls().len(), 1);
}
