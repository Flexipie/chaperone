//! `issues` (#510) through the binary: a checkout whose base branch has the
//! profile, a stand-in daisy-cli that prints `page-<cursor>.json`, a fake gh.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

const LINEAR: &str = "[tracker]\nkind = 'linear'\nteam = 'CORE'\n";
const DAISY: &str = r#"echo "$*" >> "$H/calls"
cursor=1; while [ $# -gt 0 ]; do [ "$1" = --cursor ] && cursor=$2; shift; done
cat "$H/page-$cursor.json""#;
const GH: &str = r#"case "$*" in
"api user"*) echo me ;;
"api "*) [ -e "$H/profile" ] && exec cat "$H/profile"; echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
"issue list -R o/r "*) cat "$H/github.json" ;;
esac"#;

struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    fn new() -> Setup {
        let s = Setup {
            dir: tempfile::tempdir().unwrap(),
        };
        for (name, body) in [("daisy", DAISY), ("gh", GH)] {
            s.set(name, &format!("#!/bin/sh\n{body}\n"));
            let mode = PermissionsExt::from_mode(0o755);
            std::fs::set_permissions(s.path(name), mode).unwrap();
        }
        s.ok(&["migrate"]);
        s
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    /// A page of the mirror, of `(number, state type, mine, day created)`.
    fn page(&self, name: &str, rows: &[(u32, &str, bool, u32)], next: Option<&str>, age: Value) {
        let row = |(n, state, mine, day): &(u32, &str, bool, u32)| {
            json!({"identifier": format!("CORE-{n}"), "title": format!("title {n}"),
                "state_type": state, "state_name": state, "is_me": mine,
                "created_at": format!("2026-01-{day:02}T00:00:00.000Z"), "url": "u"})
        };
        let synced = age.as_i64().map(|_| "2026-01-01T00:00:00.000Z");
        let status = if age == 60 { "fresh" } else { "stale" };
        let linear = json!({"status": status, "age_secs": age, "last_synced_at": synced});
        let items: Vec<Value> = rows.iter().map(row).collect();
        let page = json!({"ok": true, "data": {"items": items, "next_cursor": next},
            "meta": {"source_freshness": {"linear": linear}}});
        self.set(&format!("page-{name}.json"), &page.to_string());
    }

    fn run(&self, args: &[&str]) -> (Option<i32>, Value) {
        let path = std::env::var("PATH").unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
            .arg("--db")
            .arg(self.path("ledger.db"))
            .args(args)
            .env("PATH", format!("{}:{path}", self.dir.path().display()))
            .env("H", self.dir.path())
            .env("CHAPERONE_DAISY_CLI", self.path("daisy"))
            .envs([("DAISY_AGENT", "a"), ("DAISY_SESSION", "s")])
            .env_remove("DAISY_CLI_READONLY")
            .output()
            .unwrap();
        let text = if out.status.success() {
            &out.stdout
        } else {
            &out.stderr
        };
        let answer = serde_json::from_slice(text);
        (
            out.status.code(),
            answer.unwrap_or_else(|_| panic!("{out:?}")),
        )
    }

    fn ok(&self, args: &[&str]) -> Value {
        let (code, answer) = self.run(args);
        assert_eq!(code, Some(0), "{args:?}: {answer}");
        answer
    }

    fn keys(&self, args: &[&str]) -> Vec<String> {
        let answer = self.ok(&[&["issues", "--repo", "o/r"], args].concat());
        let items = answer["data"]["items"].as_array().unwrap().iter();
        items.map(|i| i["key"].as_str().unwrap().into()).collect()
    }
}

#[test]
fn the_mirrors_open_issues_are_all_listed_in_order_and_say_when_taken() {
    let s = Setup::new();
    s.set("profile", LINEAR);
    let first = [
        (120, "started", false, 1),
        (2, "backlog", true, 1),
        (3, "backlog", false, 9),
    ];
    s.page("1", &first, Some("2"), json!(60));
    let second = [
        (12, "backlog", false, 2),
        (5, "triage", false, 1),
        (6, "unstarted", false, 1),
        (7, "completed", true, 1),
    ];
    s.page("2", &second, Some("never-read"), json!(7200));
    let order = [
        "CORE-2", "CORE-120", "CORE-6", "CORE-5", "CORE-3", "CORE-12",
    ];
    assert_eq!(s.keys(&[]), order);
    let asked = std::fs::read_to_string(s.path("calls")).unwrap();
    assert!(
        asked.contains("linear list --limit 500 --team CORE"),
        "{asked}"
    );
    for typed in ["12", "core-12"] {
        assert_eq!(s.keys(&[typed]), ["CORE-12", "CORE-120"]);
    }
    assert_eq!(s.keys(&["title 6"]), ["CORE-6"]);

    s.ok(&["queue", "add", "CORE-12", "--repo", "o/r"]);
    let lane = ["work", "create", "--title=t", "--source=linear"];
    s.ok(&[&lane[..], &["--source-id=CORE-120"]].concat());
    s.ok(&["work", "claim", "1"]);
    let some = s.ok(&["issues", "--repo", "o/r", "--limit", "2", "12"]);
    let taken = |i: usize| some["data"]["items"][i]["taken"].clone();
    assert_eq!([taken(0), taken(1)], ["in the queue", "in a lane"]);
    let mirror = json!({"status": "stale", "age_secs": 7200});
    assert_eq!(some["meta"]["source_freshness"]["linear"], mirror);
    let one = s.ok(&["issues", "--repo", "o/r", "--limit", "1"]);
    assert_eq!(one["data"]["has_more"], true);
}

#[test]
fn a_list_that_cannot_be_read_says_why_and_that_a_key_still_works() {
    let s = Setup::new();
    let fails = |why: &str| {
        let (code, answer) = s.run(&["issues", "--repo", "o/r"]);
        let message = answer["error"]["message"].as_str().unwrap();
        assert_eq!(code, Some(5));
        assert!(message.contains(why), "{message}");
        assert!(message.contains("typed in full still works"), "{message}");
    };
    s.set("profile", "[tracker]\nkind = 'jira'\n");
    fails("'jira'");
    s.set("profile", LINEAR);
    s.page("1", &[], None, Value::Null);
    fails("never read Linear");
    std::fs::remove_file(s.path("daisy")).unwrap();
    fails("could not run");
}

/// The queue knows this repo's checkout: its base branch names the tracker,
/// and gh is not asked.
#[test]
fn a_checkout_the_queue_knows_names_the_tracker() {
    let s = Setup::new();
    let dir = s.path("checkout");
    std::fs::create_dir_all(dir.join(".chaperone")).unwrap();
    s.set("checkout/.chaperone/profile.toml", LINEAR);
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", "git@github.com:o/r.git"],
        &["add", "."],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "p",
        ],
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    ] {
        let ran = Command::new("git").args(args).current_dir(&dir).status();
        assert!(ran.unwrap().success(), "{args:?}");
    }
    s.page("1", &[(1, "started", false, 1)], None, json!(60));
    s.set("gh", "#!/bin/sh\nexit 1\n");
    s.ok(&["queue", "on", dir.to_str().unwrap()]);
    assert_eq!(s.keys(&[]), ["CORE-1"]);
}

#[test]
fn a_repo_without_a_profile_lists_github_the_owners_own_first() {
    let s = Setup::new();
    let issue = |n: u32, who: &str| {
        json!({"number": n, "title": format!("title {n}"), "labels": [{"name": "bug"}],
            "assignees": [{"login": who}], "createdAt": format!("2026-01-0{n}T00:00:00Z"),
            "url": "u"})
    };
    let all = json!([issue(4, "you"), issue(3, "you"), issue(1, "me")]);
    s.set("github.json", &all.to_string());
    assert_eq!(s.keys(&[]), ["o/r#1", "o/r#4", "o/r#3"]);
    assert_eq!(s.keys(&["#3"]), ["o/r#3"]);
    assert_eq!(s.keys(&["BUG"]).len(), 3);
}
