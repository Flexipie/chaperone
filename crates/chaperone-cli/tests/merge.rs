//! The gates, GitHub's head and the replay are writer.rs's tests.

mod common;

use std::process::Command;

use chaperone_core::ledger::{Actor, Applied, EventKind, Ledger, Mutation};
use chaperone_core::questions::Builds;
use common::git;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");
const NO_WORKTREE: &str =
    "fits: not proven to build with the base as it is now: the lane has no worktree";

/// The lane's session, and its agent under a new session, are refused
/// before any gh call; the owner's run without --head merges the handoff
/// head with the exact argv and, the lease live, tells the lane once.
#[test]
fn merge_is_the_owners_and_defaults_to_the_handoff_head() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bin) = (dir.path().join("ledger.db"), dir.path().join("bin"));
    std::fs::create_dir(&bin).unwrap();
    let (log, view, merged, queue, entry) = (
        dir.path().join("gh.log"),
        dir.path().join("view.json"),
        dir.path().join("merged.json"),
        dir.path().join("queue"),
        dir.path().join("entry"),
    );
    let gh = bin.join("gh");
    let threads = json!({"data": {"p": {"pullRequest": {"state": "OPEN",
        "reviewThreads": {"totalCount": 0, "nodes": []}}}}});
    let alone = json!({"data": {"p": {"pullRequest": {"number": 1, "files": {"nodes": []}},
        "pullRequests": {"nodes": []}}}});
    common::program(
        &gh,
        format!(
            "case \"$*\" in *reviewThreads*) echo '{threads}'; exit;;\n\
             *pullRequests*) echo '{alone}'; exit;; esac\n\
             echo \"$*\" >> {log:?}\n\
             case \"$*\" in *enqueuePullRequest*) cat {entry:?} && exit\n\
             echo 'gh: Head sha was modified' >&2; exit 1;; esac\n\
             case $2 in view) cat {view:?};; graphql) cat {queue:?};;\n\
             merge) cp {merged:?} {view:?};; esac\n"
        ),
    );
    let herdr_log = dir.path().join("herdr.log");
    let herdr = bin.join("herdr");
    let fake_herdr = |exit: u8| {
        let body = format!("echo \"$*\" >> {herdr_log:?}\necho down >&2\nexit {exit}\n");
        common::program(&herdr, body);
    };
    fake_herdr(0);
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |agent: &str, session: &str, args: &[&str]| -> (bool, Value) {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&db)
            .args(args)
            .args(["--agent", agent, "--session", session])
            .env("PATH", &path)
            .env_remove("CHAPERONE_WORK")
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
    let harness = |fields: Value| {
        let mut p = json!({"outcome": "ran", "head_sha": head, "producer": {"kind": "harness"}});
        let fields = fields.as_object().unwrap().clone();
        p.as_object_mut().unwrap().extend(fields);
        Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(1),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        }
    };
    let m = harness(json!({"check": "merge_verdict", "decision": "yes"}));
    let diff = harness(json!({"check": "diff", "required_reviews": [], "deploy_order": []}));
    let actor = Actor {
        agent: Some("verdict".into()),
        session: Some("verdict".into()),
    };
    let ledger = Ledger::open(&db).unwrap();
    let at = ledger.now().unwrap();
    for m in [diff, m] {
        let applied = ledger.apply(&actor, None, &at, m).unwrap();
        assert!(matches!(applied, Applied::Committed(_)), "{applied:?}");
    }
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

    let args = ["merge", "--work", "1"];
    let in_queue = |enabled: bool, joined: bool| {
        let v = json!({"id": "PR_1", "isMergeQueueEnabled": enabled, "isInMergeQueue": joined});
        std::fs::write(&queue, v.to_string()).unwrap();
    };
    let enqueued = || {
        let log = std::fs::read_to_string(&log).unwrap();
        let sent = log.lines().filter(|l| l.contains("enqueuePullRequest"));
        sent.map(String::from).collect::<Vec<_>>()
    };
    in_queue(true, false);
    let (ok, err) = run("owner", "owner", &args);
    let said = err["message"].as_str().unwrap_or_default();
    assert!(!ok && said.contains("gh: Head sha was modified"), "{err}");
    std::fs::write(&entry, "\n").unwrap();
    let (ok, err) = run("owner", "owner", &args);
    assert!(!ok && err["code"] == "internal", "{err}");
    std::fs::write(&entry, "MQE_1\n").unwrap();
    let (ok, out) = run("owner", "owner", &args);
    assert!(ok, "{out}");
    let sent = enqueued();
    assert_eq!(sent.len(), 3);
    let input = "input:{pullRequestId:$id,expectedHeadOid:$head}";
    let with = format!("-f id=PR_1 -f head={head} ");
    assert!(
        sent[2].contains(input) && sent[2].contains(&with),
        "{sent:?}"
    );
    let queued = json!({"work_id": 1, "pr": "o/r#1", "merge_sha": null, "done_by": "queued",
        "told": false, "tell_error": null, "warnings": []});
    assert_eq!(out, queued);
    in_queue(true, true);
    let (ok, out) = run("owner", "owner", &args);
    assert!(ok && out == queued, "{out}");
    assert_eq!(enqueued(), sent);
    assert!(!herdr_log.exists());
    std::fs::write(&queue, "null\n").unwrap();
    let (ok, err) = run("owner", "owner", &args);
    assert!(!ok && err["code"] == "internal", "{err}");
    in_queue(false, false);
    let (ok, out) = run("owner", "owner", &args);
    assert!(ok, "{out}");
    let sha = "e".repeat(40);
    let mut done = json!({"work_id": 1, "pr": "o/r#1", "merge_sha": sha, "done_by": "lane",
        "told": true, "tell_error": null, "warnings": [NO_WORKTREE]});
    assert_eq!(out, done);
    let told = format!(
        "agent prompt lane Owner (chaperone merge): merged o/r#1 as {sha} (work merged \
         recorded). Hand off work 1 `done`: `ready` false, the ready handoff's `commit`, \
         `next_action` `done: merged as {sha}`.\n"
    );
    assert_eq!(std::fs::read_to_string(&herdr_log).unwrap(), told);
    fake_herdr(1);
    let (ok, out) = run("owner", "owner", &["merge", "--work", "1"]);
    assert!(ok, "{out}");
    done["told"] = json!(false);
    done["tell_error"] = json!("herdr agent prompt: down");
    done["warnings"] = json!([]);
    assert_eq!(out, done);
    let log = std::fs::read_to_string(&log).unwrap();
    let merges: Vec<_> = log.lines().filter(|l| l.starts_with("pr merge")).collect();
    let merge = format!("pr merge 1 -R o/r --squash --delete-branch --match-head-commit {head}");
    assert_eq!(merges, [merge]);
    let asked = log.lines().filter(|l| l.contains("isMergeQueueEnabled"));
    assert_eq!(asked.count(), 6);
}

#[test]
fn work_merged_records_what_github_shows() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bin, view) = (
        dir.path().join("ledger.db"),
        dir.path().join("bin"),
        dir.path().join("view.json"),
    );
    std::fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    let log = dir.path().join("gh.log");
    common::program(&gh, format!("echo \"$*\" >> {log:?}\ncat {view:?}\n"));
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
    common::unstamp(&db, 2);
    let (ok, err) = run(&["work", "merged", "2", "--pr", "o/r#9"]);
    assert!(
        !ok && err["message"] == "--merge-sha is required on a lane never claimed",
        "{err}"
    );
    common::restamp(&db, 2, "v21");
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
    common::program(&gh, format!("cat {view:?}\n"));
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

/// `--repo` given a checkout stores its origin's owner/name (https and ssh
/// URLs); owner/name is stored as given; anything else refuses (#417).
#[test]
fn repo_is_owner_name_from_a_slug_or_a_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let run = |args: &[&str]| -> (bool, Value) {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&db)
            .args(args)
            .envs([("DAISY_AGENT", "lane"), ("DAISY_SESSION", "s")])
            .output()
            .unwrap();
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        (ok, v[if ok { "data" } else { "error" }].clone())
    };
    let checkout = |name: &str, url: &str| {
        let wt = dir.path().join(name);
        std::fs::create_dir(&wt).unwrap();
        for args in [&["init", "-q"][..], &["remote", "add", "origin", url]] {
            let ok = Command::new("git").arg("-C").arg(&wt).args(args).status();
            assert!(ok.unwrap().success(), "{args:?}");
        }
        wt.to_str().unwrap().to_string()
    };
    let https = checkout("https", "https://github.com/acme/widget.git");
    let ssh = checkout("ssh", "git@github.com:acme/gadget.git");
    let plain = dir.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    assert!(run(&["migrate"]).0);
    let create = |repo: &str| run(&["work", "create", "--title", "t", "--repo", repo]);
    assert_eq!(create(&https).1["repo_slug"], "acme/widget");
    assert_eq!(create("acme/x").1["repo_slug"], "acme/x");
    for bad in ["nonsense", plain.to_str().unwrap()] {
        let (ok, err) = create(bad);
        assert!(!ok && err["code"] == "invalid_input", "{err}");
        let why = err["message"].as_str().unwrap();
        assert!(
            why.starts_with("--repo must be owner/name or a path"),
            "{why}"
        );
    }
    let (_, item) = run(&["work", "create", "--title", "t"]);
    let at = item["updated_at"].as_str().unwrap();
    let (ok, out) = run(&[
        "work",
        "update",
        "3",
        "--repo",
        &ssh,
        "--expected-updated-at",
        at,
    ]);
    assert!(ok && out["repo_slug"] == "acme/gadget", "{out}");
}

#[test]
fn sweep_merged_records_what_github_merged() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bin) = (dir.path().join("ledger.db"), dir.path().join("bin"));
    std::fs::create_dir(&bin).unwrap();
    let (log, herdr_log) = (dir.path().join("gh.log"), dir.path().join("herdr.log"));
    let views = dir.path();
    for (name, body) in [
        (
            "gh",
            format!(
                "echo \"$*\" >> {log:?}\n{}\n",
                common::gh_views(&views.join("view"))
            ),
        ),
        ("herdr", format!("echo \"$*\" >> {herdr_log:?}\n")),
    ] {
        common::program(bin.join(name), body);
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |who: &str, args: &[&str]| -> (bool, Value) {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&db)
            .args(args)
            .envs([("DAISY_AGENT", who), ("DAISY_SESSION", who)])
            .env("PATH", &path)
            .output()
            .unwrap();
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        (ok, v[if ok { "data" } else { "error" }].clone())
    };
    assert!(run("o", &["migrate"]).0);
    // Lane n is held by lane-n (7 by the sweeper) on branch b-n with PR
    // o/r#n; 8 has no PR.
    for n in 1..=8 {
        let (who, id) = (format!("lane-{n}"), n.to_string());
        let who = if n == 7 { "sweep" } else { who.as_str() };
        let branch = format!("b-{n}");
        let pr = format!("o/r#{n}");
        let at = |id: &str| {
            run(who, &["work", "get", id]).1["updated_at"]
                .as_str()
                .unwrap()
                .to_string()
        };
        for args in [
            &["work", "create", "--title", "t", "--repo", "o/r"][..],
            &["work", "claim", &id, "--branch", &branch],
        ] {
            assert!(run(who, args).0, "{args:?}");
        }
        if n < 8 {
            let args = [
                "work",
                "update",
                &id,
                "--pr",
                &pr,
                "--expected-updated-at",
                &at(&id),
            ];
            assert!(run(who, &args).0, "{args:?}");
        }
        if n == 1 {
            common::let_go(&db, who, &id);
        }
    }
    let sha = "e".repeat(40);
    for (n, state, branch) in [
        (1, "MERGED", "b-1"),
        (2, "MERGED", "b-2"),
        (3, "OPEN", "b-3"),
        (4, "CLOSED", "b-4"),
        (5, "MERGED", "other"),
        (7, "MERGED", "b-7"),
    ] {
        let v = json!({"state": state, "headRefName": branch, "headRefOid": "1234567abc",
            "isCrossRepository": false, "mergeCommit": {"oid": sha},
            "mergedAt": "2026-12-08T10:00:00Z"});
        std::fs::write(views.join(format!("view-{n}.json")), v.to_string()).unwrap();
    }
    let sql = |q: &str, n: i64| -> Vec<String> {
        let conn = rusqlite::Connection::open(&db).unwrap();
        let mut stmt = conn.prepare(q).unwrap();
        stmt.query_map([n], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let events = |n: i64| sql("SELECT kind FROM events WHERE lane_id = ?1", n).len();
    let before = [events(3), events(4), events(5), events(6)];
    let ids = |v: &Value| -> Vec<i64> {
        let mut ids: Vec<i64> = v
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["work_id"].as_i64().unwrap())
            .collect();
        ids.sort();
        ids
    };
    let gh_calls = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("api graphql"))
            .count()
    };
    let asked = || {
        let log = std::fs::read_to_string(&log).unwrap();
        let last = log.rsplit("api graphql").next().unwrap();
        (1..=8)
            .filter(|n| last.contains(&format!("(number: {n})")))
            .collect::<Vec<i64>>()
    };

    let (ok, out) = run("sweep", &["work", "sweep-merged"]);
    assert!(ok, "{out}");
    assert_eq!(ids(&out["recorded"]), [1, 2]);
    assert_eq!((ids(&out["open"]), ids(&out["closed"])), (vec![3], vec![4]));
    assert_eq!(ids(&out["skipped"]), [7]);
    assert_eq!(ids(&out["errors"]), [5, 6]);
    let by = |list: &str, id: i64| {
        out[list]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["work_id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(by("recorded", 1)["done_by"], "sweep");
    assert_eq!(
        (&by("recorded", 2)["done_by"], &by("recorded", 2)["told"]),
        (&json!("lane"), &json!(true))
    );
    assert_eq!(by("recorded", 2)["merge_sha"], sha);
    assert_eq!(
        by("errors", 5)["error"],
        "refused: o/r#5 has head branch other on GitHub, not the lane's branch b-5"
    );
    assert!(
        by("errors", 6)["error"]
            .as_str()
            .unwrap()
            .starts_with("gh gave no o/r#6: gh api graphql: "),
        "{out}"
    );
    assert_eq!((gh_calls(), asked()), (1, vec![1, 2, 3, 4, 5, 6]));
    assert_eq!(run("o", &["work", "get", "1"]).1["status"], "done");
    assert_ne!(run("o", &["work", "get", "2"]).1["status"], "done");
    let told = format!(
        "agent prompt lane-2 Owner (chaperone work sweep-merged): merged o/r#2 as {sha} (work \
         merged recorded). Hand off work 2 `done`: `ready` false, the ready handoff's `commit`, \
         `next_action` `done: merged as {sha}`.\n"
    );
    assert_eq!(std::fs::read_to_string(&herdr_log).unwrap(), told);
    let events_2 = events(2);
    let merged = sql(
        "SELECT payload_json FROM events WHERE lane_id = ?1 AND kind = 'pr.merged'",
        2,
    );
    let p: Value = serde_json::from_str(&merged[0]).unwrap();
    assert_eq!(
        (&p["merge_sha"], &p["head_sha"], &p["merged_at"]),
        (
            &json!(sha),
            &json!("1234567abc"),
            &json!("2026-12-08T10:00:00.000Z")
        )
    );

    let (ok, again) = run("sweep", &["work", "sweep-merged"]);
    assert!(ok, "{again}");
    assert_eq!(ids(&again["recorded"]), Vec::<i64>::new());
    assert_eq!(ids(&again["skipped"]), [2, 7]);
    assert_eq!(ids(&again["closed"]), [4]);
    assert_eq!((gh_calls(), asked()), (2, vec![3, 5, 6]));
    let looked = format!("{told}agent list\n");
    assert_eq!(std::fs::read_to_string(&herdr_log).unwrap(), looked);
    assert_eq!(events(2), events_2);
    assert_eq!(before, [events(3), events(4), events(5), events(6)]);

    common::let_go(&db, "lane-2", "2");
    let (ok, last) = run("sweep", &["work", "sweep-merged"]);
    assert!(ok, "{last}");
    assert_eq!(ids(&last["recorded"]), [2]);
    assert_eq!(last["recorded"][0]["done_by"], "sweep");
    assert_eq!((gh_calls(), asked()), (3, vec![3, 5, 6]));
    assert_eq!(run("o", &["work", "get", "2"]).1["status"], "done");
}

/// Lanes 1.. of `o/r`, lane n held by agent `lane-n` on branch `b-n` with PR
/// `o/r#n`, a fake `gh` that answers from `view-<n>.json` and a fake `herdr`
/// that lists the agents of `agents.json` and prompts only those.
struct Merges {
    dir: tempfile::TempDir,
}

impl Merges {
    fn new(lanes: i64) -> Merges {
        let dir = tempfile::tempdir().unwrap();
        let (bin, at) = (dir.path().join("bin"), dir.path());
        std::fs::create_dir(&bin).unwrap();
        for (name, body) in [
            ("gh", common::gh_views(&at.join("view"))),
            (
                "herdr",
                format!(
                    "[ $2 = list ] && exec cat {at:?}/agents.json\n\
                     grep -q \"\\\"$3\\\"\" {at:?}/agents.json && echo $3 >> {at:?}/told"
                ),
            ),
        ] {
            common::program(bin.join(name), body);
        }
        let m = Merges { dir };
        m.ok("o", &["migrate"]);
        for n in 1..=lanes {
            let (who, id) = (format!("lane-{n}"), n.to_string());
            let (branch, pr) = (format!("b-{n}"), format!("o/r#{n}"));
            m.ok(&who, &["work", "create", "--title", "t", "--repo", "o/r"]);
            m.ok(&who, &["work", "claim", &id, "--branch", &branch]);
            m.set_pr(&who, &id, &pr);
        }
        m
    }

    fn run(&self, who: &str, args: &[&str]) -> (bool, Value) {
        let path = std::env::var("PATH").unwrap();
        let out = Command::new(BIN)
            .arg("--db")
            .arg(self.dir.path().join("ledger.db"))
            .args(args)
            .envs([("DAISY_AGENT", who), ("DAISY_SESSION", who)])
            .env(
                "PATH",
                format!("{}:{path}", self.dir.path().join("bin").display()),
            )
            .output()
            .unwrap();
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        (ok, v[if ok { "data" } else { "error" }].clone())
    }

    fn ok(&self, who: &str, args: &[&str]) -> Value {
        let (ok, out) = self.run(who, args);
        assert!(ok, "{args:?}: {out}");
        out
    }

    fn set_pr(&self, who: &str, id: &str, pr: &str) {
        let at = self.item(id)["updated_at"].as_str().unwrap().to_string();
        let args = ["work", "update", id, "--pr", pr, "--expected-updated-at"];
        self.ok(who, &[&args[..], &[&at]].concat());
    }

    fn item(&self, id: &str) -> Value {
        self.ok("o", &["work", "get", id])
    }

    fn github(&self, pr: i64, state: &str, branch: &str) {
        let v = json!({"state": state, "headRefName": branch, "headRefOid": "1234567abc",
            "isCrossRepository": false, "mergeCommit": {"oid": "e".repeat(40)},
            "mergedAt": "2026-12-08T10:00:00Z"});
        std::fs::write(
            self.dir.path().join(format!("view-{pr}.json")),
            v.to_string(),
        )
        .unwrap();
    }

    fn merges(&self) -> i64 {
        let conn = rusqlite::Connection::open(self.dir.path().join("ledger.db")).unwrap();
        let count = "SELECT count(*) FROM events WHERE kind = 'pr.merged'";
        conn.query_row(count, [], |r| r.get(0)).unwrap()
    }

    fn agents(&self, list: &str) {
        std::fs::write(self.dir.path().join("agents.json"), list).unwrap();
    }
}

#[test]
fn a_sweep_asks_for_a_closed_pr_once_an_hour() {
    let m = Merges::new(2);
    m.agents(r#"{"result": {"agents": []}}"#);
    let file = m.dir.path().join("ledger.db.closed");
    let sweep = || m.ok("sweep", &["work", "sweep-merged"]);
    let count = |out: &Value, list: &str| out[list].as_array().unwrap().len();

    let out = sweep();
    assert_eq!((count(&out, "errors"), m.merges()), (2, 0), "{out}");
    assert_eq!((count(&out, "open"), count(&out, "closed")), (0, 0));

    for n in 1..=2 {
        m.github(n, "CLOSED", &format!("b-{n}"));
    }
    assert_eq!(count(&sweep(), "closed"), 2);
    m.github(1, "MERGED", "b-1");
    assert_eq!((count(&sweep(), "closed"), m.merges()), (2, 0));
    let seen: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let at = seen["o/r#1"].as_u64().unwrap();
    std::fs::write(&file, json!({"o/r#1": at - 3600, "o/r#2": at}).to_string()).unwrap();
    let out = sweep();
    assert_eq!((count(&out, "recorded"), m.merges()), (1, 1), "{out}");

    m.github(2, "MERGED", "b-2");
    std::fs::write(&file, "cut sh").unwrap();
    assert_eq!((count(&sweep(), "recorded"), m.merges()), (1, 2));
}

#[test]
fn a_merged_lane_is_done_once_its_agent_is_gone() {
    let m = Merges::new(3);
    for n in 1..=3 {
        m.github(n, "MERGED", &format!("b-{n}"));
    }
    // Lane 2's agent has another name in the lane's workspace.
    let running = json!({"result": {"agents": [{"name": "lane-1", "workspace_id": "w"},
        {"name": null, "workspace_id": "lane-2"}]}});
    let statuses = || ["1", "2", "3"].map(|id| m.item(id)["status"].clone());
    let sweep = || m.ok("sweep", &["work", "sweep-merged"]);

    m.agents("not json");
    let out = sweep();
    assert_eq!(out["recorded"].as_array().unwrap().len(), 3, "{out}");
    assert_eq!(statuses(), ["claimed"; 3], "a failed read shows none gone");
    let out = sweep();
    let failed = |r: &Value| r["told"] == false && r["tell_error"].is_string();
    assert!(
        out["recorded"].as_array().unwrap().iter().all(failed),
        "{out}"
    );
    assert_eq!(statuses(), ["claimed"; 3]);

    m.agents(&running.to_string());
    let out = sweep();
    assert_eq!(out["recorded"][0]["work_id"], 3, "{out}");
    assert_eq!(out["recorded"][0]["done_by"], "sweep");
    assert_eq!(statuses(), ["claimed", "claimed", "done"]);
    let told = || {
        let told = std::fs::read_to_string(m.dir.path().join("told")).unwrap();
        told.lines().filter(|l| *l == "lane-1").count()
    };
    assert_eq!(told(), 1, "a prompt that failed is tried again");
    sweep();
    assert_eq!(told(), 1, "and told once");
    let rated = m.run("sweep", &["work", "rate", "3", "clean"]);
    assert!(rated.0, "the sweeper never held the lane: {}", rated.1);
}

#[test]
fn work_merged_tells_the_live_agent_once_and_never_its_own_caller() {
    let m = Merges::new(3);
    for n in 1..=3 {
        m.github(n, "MERGED", &format!("b-{n}"));
    }
    let running = json!({"result": {"agents": [{"name": "lane-1"}, {"name": "lane-3"}]}});
    m.agents(&running.to_string());
    let record = |who: &str, id: &str| {
        let pr = format!("o/r#{id}");
        m.ok(who, &["work", "merged", id, "--pr", &pr])
    };
    let told = || std::fs::read_to_string(m.dir.path().join("told")).unwrap_or_default();

    let out = record("orchestrator", "1");
    assert_eq!(
        (&out["done_by"], &out["told"]),
        (&json!("lane"), &json!(true))
    );
    assert_eq!(
        (told().as_str(), &m.item("1")["status"]),
        ("lane-1\n", &json!("claimed"))
    );
    assert_eq!(record("orchestrator", "1")["replayed"], true);
    assert_eq!(told(), "lane-1\n", "told on recording only");

    assert_eq!(record("orchestrator", "2")["done_by"], "merged");
    assert_eq!(m.item("2")["status"], "done");

    assert_eq!(record("lane-3", "3")["done_by"], Value::Null);
    assert_eq!(
        (told().as_str(), &m.item("3")["status"]),
        ("lane-1\n", &json!("claimed"))
    );
}

#[test]
fn only_the_owner_records_a_pr_of_another_branch() {
    let m = Merges::new(2);
    m.agents(r#"{"result": {"agents": []}}"#);
    m.github(1, "MERGED", "other");
    let record = |who: &str, id: &str, pr: &str| {
        let (ok, out) = m.run(who, &["work", "merged", id, "--pr", pr]);
        (ok, out["message"].as_str().unwrap_or_default().to_string())
    };
    for agent in ["lane-1", "orchestrator"] {
        let (ok, why) = record(agent, "1", "o/r#1");
        assert!(!ok && why.contains("not the lane's branch b-1"), "{why}");
    }
    assert!(record("owner", "1", "o/r#1").0);

    // Lane 2's PR was replaced, and its handoff still names the old one.
    let handoff = m.dir.path().join("handoff.json");
    let body = json!({"summary": "s", "status": "active", "next_action": "n",
        "pull_request": "o/r#2", "brief": {"goal": "g"}});
    std::fs::write(&handoff, body.to_string()).unwrap();
    m.ok(
        "lane-2",
        &["work", "handoff", "2", handoff.to_str().unwrap()],
    );
    common::let_go(&m.dir.path().join("ledger.db"), "lane-2", "2");
    m.github(2, "CLOSED", "b-2");
    m.github(9, "OPEN", "other");
    let (ok, why) = record("owner", "2", "o/r#9");
    assert!(!ok && why == "o/r#9 is not merged on GitHub", "{why}");
    assert_eq!(m.item("2")["pr_ref"], "o/r#2");
    m.github(9, "MERGED", "other");
    let rows = || m.ok("o", &["work", "events", "2"]);
    m.ok("lane-2", &["work", "claim", "2"]);
    m.set_pr("lane-2", "2", "o/r#8");
    m.github(2, "MERGED", "b-2");
    let before = (rows(), m.merges());
    let (ok, why) = record("owner", "2", "o/r#2");
    assert!(!ok && why.contains("lane-2"), "its lease is live: {why}");
    assert_eq!((rows(), m.merges()), before);
    m.set_pr("lane-2", "2", "o/r#2");
    common::let_go(&m.dir.path().join("ledger.db"), "lane-2", "2");
    m.github(2, "CLOSED", "b-2");
    let (ok, why) = record("lane-2", "2", "o/r#9");
    assert!(!ok && why == "o/r#9 is not the lane's PR o/r#2", "{why}");
    assert!(record("owner", "2", "o/r#9").0);

    m.ok("sweep", &["work", "sweep-merged"]);
    for (id, pr) in [("1", "o/r#1"), ("2", "o/r#9")] {
        let item = m.item(id);
        assert_eq!(
            (&item["status"], &item["pr_ref"]),
            (&json!("done"), &json!(pr))
        );
    }
}

struct Risky {
    dir: tempfile::TempDir,
    head: String,
}

impl Risky {
    fn new() -> Risky {
        let dir = tempfile::tempdir().unwrap();
        let (wt, bin) = (dir.path().join("wt"), dir.path().join("bin"));
        for d in [&wt, &bin] {
            std::fs::create_dir(d).unwrap();
        }
        git(&wt, &["init", "-q", "-b", "main"]);
        git(&wt, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git(&wt, &["update-ref", "refs/remotes/origin/main", "main"]);
        git(&wt, &["checkout", "-qb", "feat"]);
        std::fs::write(wt.join("lib.rs"), "a\n").unwrap();
        git(&wt, &["add", "."]);
        git(&wt, &["commit", "-qm", "feat"]);
        let head = git(&wt, &["rev-parse", "HEAD"]);
        let file = |name: &str| dir.path().join(name);
        let (log, view, merged) = (file("gh.log"), file("view.json"), file("merged.json"));
        for (file, state) in [(&view, "OPEN"), (&merged, "MERGED")] {
            let pr = json!({"state": state, "headRefOid": head, "mergedAt": "2026-11-09T10:00:00Z",
                "mergeCommit": {"oid": "e".repeat(40)}});
            std::fs::write(file, pr.to_string()).unwrap();
        }
        let (ci, runs, job) = (file("ci.json"), file("runs.json"), file("job.json"));
        let rollup = json!({"headRefOid": head, "statusCheckRollup": [check("test", "SUCCESS")]});
        std::fs::write(&ci, rollup.to_string()).unwrap();
        std::fs::write(&runs, r#"{"total": 0, "runs": []}"#).unwrap();
        let (threads, open) = (file("threads.json"), file("open.json"));
        let page = file("page.json");
        let gh = format!(
            "echo \"$*\" >> {log:?}\ncase \"$*\" in\n\
             *'/pulls/1 '*) echo '{{\"base\":\"main\",\"test_merge\":\"m\"}}'; exit;;\n\
             *defaultBranchRef*|*qualifiedName*) echo main $(git -C {wt:?} rev-parse main); exit;;\n\
             *'after: \"p2\"'*) exec cat {page:?};;\n*reviewThreads*) exec cat {threads:?};;\n*pullRequests*) exec cat {open:?};;\n\
             *statusCheckRollup*) exec cat {ci:?};;\n\
             *'actions/runs?head_sha={head}&'*) exec cat {runs:?};;\n\
             *actions/jobs/*) exec cat {job:?};;\nesac\n\
             case $2 in view) cat {view:?};; graphql) echo '{{\"isMergeQueueEnabled\":false}}';;\n\
             merge) cp {merged:?} {view:?};; esac\n"
        );
        for (name, script) in [("gh", &*gh), ("herdr", "")] {
            common::program(bin.join(name), script);
        }
        let lane = Risky { dir, head };
        lane.threads(&[]);
        lane.open_prs(json!([]));
        let handoff = lane.dir.path().join("handoff.json");
        let body = json!({"summary": "s", "commit": lane.head, "pull_request": "o/r#1"});
        std::fs::write(&handoff, body.to_string()).unwrap();
        let (wt, handoff) = (wt.to_str().unwrap(), handoff.to_str().unwrap());
        for (who, args) in [
            ("lane", &["migrate"][..]),
            ("lane", &["work", "create", "--title", "t"]),
            (
                "lane",
                &["work", "claim", "1", "--worktree", wt, "--branch", "feat"],
            ),
            ("lane", &["work", "handoff", "1", handoff]),
            ("owner", &["work", "ready", "1", "--yes"]),
        ] {
            let (ok, out) = lane.run(who, args);
            assert!(ok, "{args:?}: {out}");
        }
        lane.harness(
            json!({"check": "merge_verdict", "outcome": "ran", "head_sha": lane.head,
            "decision": "yes"}),
        );
        lane.requires(json!([]), json!([]));
        lane
    }

    fn requires(&self, reviews: Value, deploy: Value) {
        self.harness(
            json!({"check": "diff", "outcome": "ran", "head_sha": self.head, "base": "origin/HEAD",
            "required_reviews": reviews, "deploy_order": deploy}),
        );
    }

    fn threads(&self, nodes: &[Value]) {
        let all = json!({"totalCount": nodes.len(), "nodes": nodes});
        self.answers(
            "threads.json",
            json!({"pullRequest": {"state": "OPEN", "reviewThreads": all}}),
        );
    }

    fn open_prs(&self, others: Value) {
        let own = json!({"number": 1, "files": {"totalCount": 1, "nodes": [{"path": "lib.rs"}]}});
        self.answers(
            "open.json",
            json!({"pullRequest": own, "pullRequests": {"nodes": others}}),
        );
    }

    fn answers(&self, file: &str, repo: Value) {
        let data = json!({"data": {"p": repo}}).to_string();
        std::fs::write(self.dir.path().join(file), data).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        git(&self.dir.path().join("wt"), args)
    }

    /// Moves the base to a commit whose profile is `profile`.
    fn base(&self, profile: &str) {
        let wt = self.dir.path().join("wt");
        self.git(&["checkout", "-q", "main"]);
        std::fs::create_dir_all(wt.join(".chaperone")).unwrap();
        std::fs::write(wt.join(".chaperone/profile.toml"), profile).unwrap();
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "profile"]);
        self.git(&["update-ref", "refs/remotes/origin/main", "main"]);
        self.git(&["checkout", "-q", "feat"]);
    }

    fn run(&self, agent: &str, args: &[&str]) -> (bool, Value) {
        let (bin, path) = (self.dir.path().join("bin"), common::path());
        let mut cmd = Command::new(BIN);
        cmd.arg("--db")
            .arg(self.dir.path().join("ledger.db"))
            .args(args);
        if args != ["migrate"] {
            cmd.args(["--agent", agent, "--session", agent]);
        }
        for var in common::SESSION {
            cmd.env_remove(var);
        }
        cmd.env("CHAPERONE_SLOT_DIR", self.dir.path().join("slots"))
            .env_remove("CHAPERONE_SLOT");
        let out = cmd.env("PATH", format!("{}:{path}", bin.display()));
        let out = out.output().unwrap();
        let ok = out.status.success();
        let said = String::from_utf8(if ok { out.stdout } else { out.stderr }).unwrap();
        let v: Value = serde_json::from_str(&said[said.find('{').expect(&said)..]).unwrap();
        (ok, v[if ok { "data" } else { "error" }].clone())
    }

    fn shell(&self, terminal: bool, envs: &[(&str, &str)], args: &[&str]) -> (bool, Value) {
        let (bin, db) = (
            self.dir.path().join("bin"),
            self.dir.path().join("ledger.db"),
        );
        let args = [&["--db", db.to_str().unwrap()], args].concat();
        let mut cmd = match terminal {
            true => common::in_terminal(BIN, &args),
            false => {
                let mut cmd = Command::new(BIN);
                cmd.args(&args).stdin(std::process::Stdio::null());
                cmd
            }
        };
        for var in common::SESSION.into_iter().chain(["CHAPERONE_LOCAL"]) {
            cmd.env_remove(var);
        }
        let path = format!("{}:{}", bin.display(), common::path());
        let out = cmd.env("PATH", path).envs(envs.iter().copied()).output();
        let out = out.unwrap();
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        let json = &said[said.find('{').expect(&said)..];
        let mut values = serde_json::Deserializer::from_str(json).into_iter::<Value>();
        let v = values.next().unwrap().expect(&said);
        let ok = v["ok"] == true;
        (ok, v[if ok { "data" } else { "error" }].clone())
    }

    fn shell_refused(&self, terminal: bool, envs: &[(&str, &str)], args: &[&str], why: &str) {
        let before = self.approvals();
        let (ok, err) = self.shell(terminal, envs, args);
        let said = err["message"].as_str().unwrap_or_default();
        assert!(!ok && said.contains(why), "{envs:?} {args:?}: {err}");
        assert_eq!(self.approvals(), before, "{envs:?} {args:?}");
        let log = std::fs::read_to_string(self.dir.path().join("gh.log")).unwrap_or_default();
        assert!(!log.contains("pr merge"), "{log}");
    }

    fn approvals(&self) -> i64 {
        self.count("kind = 'merge.approved'")
    }

    fn count(&self, what: &str) -> i64 {
        let conn = rusqlite::Connection::open(self.dir.path().join("ledger.db")).unwrap();
        let sql = format!("SELECT count(*) FROM events WHERE {what}");
        conn.query_row(&sql, [], |r| r.get(0)).unwrap()
    }

    fn next_commit(&mut self) {
        self.git(&["commit", "-q", "--allow-empty", "-m", "more"]);
        self.hand_off();
    }

    fn hand_off(&mut self) {
        self.head = self.git(&["rev-parse", "HEAD"]);
        let handoff = self.dir.path().join("handoff.json");
        let body = json!({"summary": "s", "commit": self.head, "pull_request": "o/r#1"});
        std::fs::write(&handoff, body.to_string()).unwrap();
        let (ok, out) = self.run("lane", &["work", "handoff", "1", handoff.to_str().unwrap()]);
        assert!(ok, "{out}");
        assert!(self.run("owner", &["work", "ready", "1", "--yes"]).0);
        self.harness(
            json!({"check": "merge_verdict", "outcome": "ran", "head_sha": self.head,
            "decision": "yes"}),
        );
        for file in ["view.json", "merged.json", "ci.json"] {
            let file = self.dir.path().join(file);
            let mut v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            v["headRefOid"] = json!(self.head);
            std::fs::write(&file, v.to_string()).unwrap();
        }
        let gh = self.dir.path().join("bin/gh");
        let script = std::fs::read_to_string(gh.with_extension("body")).unwrap();
        let (from, rest) = script.split_once("head_sha=").unwrap();
        let script = format!("{from}head_sha={}{}", self.head, &rest[40..]);
        common::program(&gh, script);
    }

    /// The base gets `file`, and the lane merges it: a conflict in it is resolved as `resolved`.
    fn merges_base(&self, (file, text): (&str, &str), resolved: Option<&str>) {
        let path = self.dir.path().join("wt").join(file);
        self.git(&["checkout", "-q", "main"]);
        std::fs::write(&path, text).unwrap();
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "base moved"]);
        self.git(&["update-ref", "refs/remotes/origin/main", "main"]);
        self.git(&["checkout", "-q", "feat"]);
        match resolved {
            None => drop(self.git(&["merge", "-q", "--no-edit", "main"])),
            Some(resolved) => {
                self.git(&["merge", "-q", "--no-commit", "-s", "ours", "main"]);
                std::fs::write(&path, resolved).unwrap();
                // As a merge that stopped on the conflict leaves the base's other files.
                self.git(&["checkout", "main", "--", ".chaperone"]);
                self.git(&["add", "."]);
                self.git(&["commit", "-qm", "merge"]);
            }
        }
    }

    fn overruled(&self) {
        let ask = "attention record --work 1 --type asked --by orchestrator --note instead \
            --reason question.done_ambiguous --idempotency-key overruled:9";
        let (ok, asked) = self.run("owner", &ask.split_whitespace().collect::<Vec<_>>());
        assert!(ok, "{asked}");
    }

    /// GitHub has the lane's PR on `base`, or cannot say.
    fn targets(&self, base: Option<&str>) {
        let gh = self.dir.path().join("bin/gh");
        let body = std::fs::read_to_string(gh.with_extension("body")).unwrap();
        let (_, body) = body.split_once("#base\n").unwrap_or(("", &body));
        let pr = match base {
            Some(base) => format!("echo '{{\"base\":\"{base}\",\"test_merge\":\"m\"}}'; exit"),
            None => "echo down >&2; exit 1".into(),
        };
        let open = base.filter(|b| *b != "main").unwrap_or_default();
        let script = format!(
            "case \"$*\" in *'/pulls/1 '*) {pr};; *'pulls?state=open'*) echo '{open}'; exit;; esac\n#base\n{body}"
        );
        common::program(&gh, &script);
    }

    fn high_risk_read(&self) {
        self.harness(
            json!({"check": "high_risk_review", "outcome": "ran", "complete": true,
            "head_sha": self.head, "findings": []}),
        );
    }

    fn measured(&self) {
        let (ok, out) = self.run("lane", &["check", "run", "diff", "--work", "1"]);
        assert!(ok, "{out}");
    }

    /// Writes `payload` as the harness's check.
    fn harness(&self, mut payload: Value) {
        payload["producer"] = json!({"kind": "harness"});
        let m = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(1),
            spec_id: None,
            payload: serde_json::from_value(payload).unwrap(),
        };
        let actor = Actor {
            agent: Some("harness".into()),
            session: Some("harness".into()),
        };
        let ledger = Ledger::open(&self.dir.path().join("ledger.db")).unwrap();
        let at = ledger.now().unwrap();
        let applied = ledger.apply(&actor, None, &at, m).unwrap();
        assert!(matches!(applied, Applied::Committed(_)), "{applied:?}");
    }

    fn diff(&self, head: &str, tier: &str, orchestrator: &str) {
        let risk = json!({"tier": tier, "why": "w", "orchestrator": orchestrator});
        self.harness(
            json!({"check": "diff", "outcome": "ran", "head_sha": head, "risk": risk,
            "required_reviews": [], "deploy_order": []}),
        );
    }

    fn merge_page(&self) -> Value {
        let (bin, path) = (self.dir.path().join("bin"), common::path());
        let mut cmd = Command::new(BIN);
        cmd.arg("--db").arg(self.dir.path().join("ledger.db"));
        cmd.args(["lane", "1", "--merge", "--format=json"]);
        let out = cmd.env("PATH", format!("{}:{path}", bin.display()));
        let out = out.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone()
    }

    fn events(&self) -> i64 {
        let conn = rusqlite::Connection::open(self.dir.path().join("ledger.db")).unwrap();
        conn.query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .unwrap()
    }

    /// `args` is refused, saying `why`, with nothing written or merged.
    fn refused(&self, agent: &str, args: &[&str], why: &str) {
        let before = self.events();
        let (ok, err) = self.run(agent, args);
        let said = err["message"].as_str().unwrap_or_default();
        assert!(!ok && said.contains(why), "{args:?}: {err}");
        assert_eq!(self.events(), before, "{args:?}");
        let log = std::fs::read_to_string(self.dir.path().join("gh.log")).unwrap_or_default();
        assert!(!log.contains("pr merge"), "{log}");
    }
}

/// A finished check run as `gh pr view` gives it.
fn check(name: &str, conclusion: &str) -> Value {
    json!({"name": name, "status": "COMPLETED", "conclusion": conclusion})
}

const MERGE: [&str; 3] = ["merge", "--work", "1"];

/// An orchestrator, by its agent name or by `--by`, merges a lane only up to
/// the tier the base profile allows now, whatever it allowed when the lane
/// was measured, and only on the handoff head's tier; high never is its.
#[test]
fn an_orchestrator_merges_up_to_the_repos_tier() {
    let medium =
        "lane 1 is medium risk (\"lib.rs\" is not in [risk] low): only the owner merges it";
    let measure = ["check", "run", "diff", "--work", "1"];
    let allows = "[risk]\norchestrator = \"medium\"\n";
    let by = |who| [&MERGE[..], &["--by", who]].concat();
    let lane = Risky::new();
    lane.base("[risk]\norchestrator = \"low\"\n");
    assert!(lane.run("lane", &measure).0);
    lane.refused("orchestrator", &MERGE, medium);
    lane.refused("orchestrator", &by("owner"), medium);
    lane.refused("felix", &by("orchestrator"), medium);
    let (ok, out) = lane.run("felix", &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");

    let lane = Risky::new();
    lane.base(allows);
    assert!(lane.run("lane", &measure).0);
    // Tightened since: the merge measures the lane again.
    lane.base(&format!("{allows}high = [\"lib.rs\"]\n"));
    let (ok, err) = lane.run("orchestrator", &MERGE);
    let said = err["message"].as_str().unwrap_or_default();
    assert!(!ok && said.contains("is high risk"), "{err}");
    lane.base(allows);
    let (ok, out) = lane.run("orchestrator", &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");

    // The lane moved past its handoff, whose tier is then not measured again.
    let lane = Risky::new();
    lane.base(allows);
    assert!(lane.run("lane", &measure).0);
    lane.git(&["commit", "-q", "--allow-empty", "-m", "more"]);
    lane.base("[risk]\norchestrator = \"low\"\n");
    let (ok, err) = lane.run("orchestrator", &MERGE);
    let said = err["message"].as_str().unwrap_or_default();
    assert!(!ok && said.contains("past its handoff's"), "{err}");
    let log = std::fs::read_to_string(lane.dir.path().join("gh.log"));
    assert!(log.is_err(), "{log:?}");
}

#[test]
fn an_orchestrator_merges_no_lane_that_has_not_answered_an_overruled_choice() {
    let lane = Risky::new();
    lane.base("[risk]\norchestrator = \"medium\"\n");
    assert!(lane.run("lane", &["check", "run", "diff", "--work", "1"]).0);
    // As `overrule` tells a lane.
    let ask = "attention record --work 1 --type asked --by orchestrator --note instead \
        --reason question.done_ambiguous --idempotency-key overruled:9";
    let (ok, asked) = lane.run("owner", &ask.split_whitespace().collect::<Vec<_>>());
    assert!(ok, "{asked}");
    let asked = asked["event_id"].to_string();
    assert!(lane.run("owner", &["answer", &asked, "Keep it."]).0);

    let held = "it has not handed off since it read that";
    lane.refused("orchestrator", &MERGE, held);
    let db = lane.dir.path().join("ledger.db");
    let ledger = chaperone_core::ledger::Ledger::open(&db).unwrap();
    let who = chaperone_core::ledger::Actor {
        agent: Some("lane".into()),
        session: Some("lane".into()),
    };
    assert_eq!(ledger.answers_read(&who, 1, None).unwrap().len(), 1);
    lane.refused("orchestrator", &MERGE, held);
    std::fs::write(lane.dir.path().join("wt/smoke.sh"), "echo works").unwrap();
    let smoke = "check record --work 1 --check smoke --outcome ran --run smoke.sh --head";
    let smoke: Vec<_> = smoke.split(' ').chain([&*lane.head]).collect();
    let (ok, out) = lane.run("lane", &smoke);
    assert!(ok, "{out}");
    for check in ["plan_check", "review", "tidy", "tests"] {
        lane.harness(
            json!({"check": check, "outcome": "ran", "head_sha": lane.head, "complete": true,
            "open": [], "result": "pass"}),
        );
    }
    let handoff = lane.dir.path().join("handoff.json");
    let ready = json!({"summary": "s", "status": "review", "ready": true, "commit": lane.head,
        "pull_request": "o/r#1", "brief": {"problem": "p", "solution": "s"}});
    std::fs::write(&handoff, ready.to_string()).unwrap();
    let (ok, out) = lane.run("lane", &["work", "handoff", "1", handoff.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert_eq!(lane.count("kind = 'phase.entered'"), 1, "a ready handoff");
    let (ok, out) = lane.run("orchestrator", &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
}

#[test]
fn a_pause_stops_a_merge_under_way_before_github_is_told() {
    let (lane, (ok, err)) = merge_paused_during("*reviewThreads*");
    let said = err["message"].as_str().unwrap_or_default();
    assert!(!ok && said.contains("the owner paused"), "{err}");
    let log = std::fs::read_to_string(lane.dir.path().join("gh.log")).unwrap();
    assert!(!log.contains("pr merge"), "{log}");
}

#[test]
fn a_merge_github_made_is_recorded_though_the_pause_came_meanwhile() {
    let (lane, (ok, out)) = merge_paused_during("'pr merge '*");
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
    assert_eq!(lane.count("kind = 'pr.merged'"), 1);
}

#[test]
fn a_merge_is_recorded_though_rest_refused_to_delete_its_branch() {
    let lane = Risky::new();
    let gh = lane.dir.path().join("bin/gh");
    let was = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    let refused = "; echo 'failed to delete remote branch feat: HTTP 403: API rate limit exceeded \
                   for user ID 1. (https://api.github.com/repos/o/r/git/refs/heads/feat)' >&2\n\
                   exit 1;; esac\n";
    common::program(&gh, was.replacen(";; esac\n", refused, 1));
    let (ok, out) = lane.run("owner", &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
    assert_eq!(lane.count("kind = 'pr.merged'"), 1);
    let kept = std::fs::read(lane.dir.path().join("ledger.db.github-limit")).unwrap();
    let kept: Value = serde_json::from_slice(&kept).unwrap();
    assert!(
        kept["core"].is_object() && kept["graphql"].is_null(),
        "{kept}"
    );
}

fn merge_paused_during(call: &str) -> (Risky, (bool, Value)) {
    let lane = Risky::new();
    lane.base("[risk]\norchestrator = \"medium\"\n");
    let db = lane.dir.path().join("ledger.db");
    let ledger = chaperone_core::ledger::Ledger::open(&db).unwrap();
    let owner = chaperone_core::ledger::Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let watch = chaperone_core::queue::Level::Watch;
    let on = ledger.level_set(&owner, "o/r", watch, "/c", None, false);
    on.unwrap().unwrap();
    let started = ledger.orchestrator_start(&owner, "o/r", None, "w");
    let started = json!(started.unwrap().unwrap());
    let session = started["payload"]["session"].as_str().unwrap();

    let gh = lane.dir.path().join("bin/gh");
    let was = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    let pause = format!(
        "case \"$*\" in {call}) env -u CHAPERONE_ORCHESTRATOR {BIN:?} --db {db:?} \
         queue pause --orchestrator o/r --agent owner --session cli >/dev/null;; esac\n"
    );
    common::program(&gh, pause + &was);
    let envs = [
        ("CHAPERONE_ORCHESTRATOR", "o/r"),
        ("DAISY_AGENT", "orchestrator"),
        ("DAISY_SESSION", session),
    ];
    let merged = lane.shell(false, &envs, &MERGE);
    (lane, merged)
}

/// An orchestrator merges only when every check and workflow run on the PR
/// head finished and passed: one that did not is named, a run that never
/// started a job too, none at all is its own refusal, and an answer that is
/// not whole or not the head's merges nothing. The owner's merge reads none.
#[test]
fn an_orchestrator_merges_only_on_green_ci() {
    let lane = Risky::new();
    lane.base("[risk]\nlow = [\"lib.rs\"]\n");
    assert!(lane.run("lane", &["check", "run", "diff", "--work", "1"]).0);
    let write = |name: &str, v: Value| {
        std::fs::write(lane.dir.path().join(name), v.to_string()).unwrap();
    };
    let rollup = |head: &str, checks: Value| {
        write(
            "ci.json",
            json!({"headRefOid": head, "statusCheckRollup": checks}),
        );
    };
    let runs = |total: u64, runs: Value| write("runs.json", json!({"total": total, "runs": runs}));
    let run = |status: &str, conclusion: Value| json!({"name": "ci", "status": status, "conclusion": conclusion});
    let pending = json!({"name": "mac", "status": "IN_PROGRESS", "conclusion": ""});
    let status = |state: &str| json!({"context": "deploy", "state": state});
    let ok = check("test", "SUCCESS");
    let tail = ": rerun it, or the owner merges";
    for (checks, why) in [
        (
            json!([ok, check("lint", "FAILURE")]),
            format!("passed: lint (failure){tail}"),
        ),
        (
            json!([ok, pending]),
            format!("passed: mac (in_progress){tail}"),
        ),
        (
            json!([check("mac", "CANCELLED"), status("PENDING")]),
            format!("passed: mac (cancelled), deploy (pending){tail}"),
        ),
        (json!([]), "o/r#1 has no checks on its head".into()),
        (Value::Null, "o/r#1 has no checks on its head".into()),
        (json!("?"), "no answer on the checks of".into()),
    ] {
        rollup(&lane.head, checks);
        lane.refused("orchestrator", &MERGE, &why);
    }
    let mut mac = check("mac", "CANCELLED");
    mac["detailsUrl"] = json!("https://github.com/o/r/actions/runs/7/job/70");
    let cancelled = json!({"id": 7, "name": "ci", "status": "completed", "conclusion": "failure"});
    runs(1, json!([cancelled]));
    let red = format!("passed: mac (cancelled), workflow ci (failure){tail}");
    rollup(&lane.head, json!([ok, mac]));
    lane.refused("orchestrator", &MERGE, "gh api ");
    write("job.json", json!({"lost": false}));
    lane.refused("orchestrator", &MERGE, &red);
    write("job.json", json!({"lost": true}));
    let waits = "o/r#1 waits for CI: mac never got a machine, and `chaperone queue run` reruns it";
    lane.refused("orchestrator", &MERGE, waits);
    rollup(&lane.head, json!([check("lint", "FAILURE"), mac]));
    lane.refused(
        "orchestrator",
        &MERGE,
        "passed: lint (failure), mac (cancelled)",
    );
    runs(0, json!([]));
    rollup(&"a".repeat(40), json!([ok]));
    lane.refused("orchestrator", &MERGE, "no answer on the checks of");
    std::fs::remove_file(lane.dir.path().join("ci.json")).unwrap();
    lane.refused("orchestrator", &MERGE, "gh pr view: ");

    rollup(
        &lane.head,
        json!([ok, check("docs", "SKIPPED"), status("SUCCESS")]),
    );
    for (row, said) in [
        (
            run("completed", json!("startup_failure")),
            "startup_failure",
        ),
        (
            run("completed", json!("action_required")),
            "action_required",
        ),
        (run("in_progress", Value::Null), "in_progress"),
    ] {
        runs(1, json!([row]));
        lane.refused(
            "orchestrator",
            &MERGE,
            &format!("passed: workflow ci ({said}){tail}"),
        );
    }
    let green = json!([
        run("completed", json!("success")),
        run("completed", json!("skipped"))
    ]);
    runs(3, green.clone());
    lane.refused("orchestrator", &MERGE, "not every workflow run of");
    std::fs::remove_file(lane.dir.path().join("runs.json")).unwrap();
    lane.refused("orchestrator", &MERGE, "gh api ");
    runs(2, green);
    let (ok, out) = lane.run("orchestrator", &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");

    let lane = Risky::new();
    let red = json!({"headRefOid": lane.head, "statusCheckRollup": [check("lint", "FAILURE")]});
    std::fs::write(lane.dir.path().join("ci.json"), red.to_string()).unwrap();
    let (ok, out) = lane.run("felix", &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
}

/// A cancelled run that a newer run of its workflow replaced does not count, nor do its checks.
#[test]
fn an_orchestrator_merges_past_a_cancelled_run_only_when_a_newer_one_replaced_it() {
    let run = |id: u64, workflow: u64, conclusion: &str| {
        json!({"id": id, "workflow_id": workflow, "name": format!("ci{id}"),
            "status": "completed", "conclusion": conclusion})
    };
    let job = |run: u64, conclusion: &str| {
        let mut job = check(&format!("test{run}"), conclusion);
        job["detailsUrl"] = json!(format!("https://github.com/o/r/actions/runs/{run}/job/70"));
        job
    };
    let lane = Risky::new();
    lane.base("[risk]\nlow = [\"lib.rs\"]\n");
    lane.measured();
    let github = |runs: &[Value], checks: &[Value]| {
        let write = |name: &str, v: Value| {
            std::fs::write(lane.dir.path().join(name), v.to_string()).unwrap();
        };
        write("runs.json", json!({"total": runs.len(), "runs": runs}));
        write(
            "ci.json",
            json!({"headRefOid": lane.head, "statusCheckRollup": checks}),
        );
        write("job.json", json!({"lost": false}));
    };
    let (old, new) = (run(1, 5, "cancelled"), run(2, 5, "success"));
    let mut running = run(2, 5, "");
    running["status"] = json!("in_progress");
    running["conclusion"] = Value::Null;
    let no_workflow = [&old, &new].map(|run| {
        let mut run = run.clone();
        run.as_object_mut().unwrap().remove("workflow_id");
        run
    });
    let old_named = "passed: workflow ci1 (cancelled): rerun it";
    for (runs, why) in [
        (
            [run(1, 5, "success"), run(2, 5, "cancelled")],
            "passed: workflow ci2 (cancelled): rerun it",
        ),
        ([old.clone(), run(2, 6, "success")], old_named),
        ([old.clone(), run(2, 5, "skipped")], old_named),
        (no_workflow, old_named),
        (
            [old.clone(), run(2, 5, "failure")],
            "passed: workflow ci2 (failure): rerun it",
        ),
        (
            [old.clone(), running],
            "passed: workflow ci2 (in_progress): rerun it",
        ),
        (
            [run(1, 5, "failure"), new.clone()],
            "passed: workflow ci1 (failure): rerun it",
        ),
    ] {
        github(&runs, &[job(2, "SUCCESS")]);
        lane.refused("orchestrator", &MERGE, why);
    }
    let runs = [new, old];
    let mut skipped = job(2, "SKIPPED");
    skipped["name"] = json!("test");
    github(&runs, &[job(2, "SUCCESS"), skipped]);
    lane.refused("orchestrator", &MERGE, old_named);
    let log = std::fs::read_to_string(lane.dir.path().join("gh.log")).unwrap();
    assert!(log.contains("workflow_id"), "{log}");
    github(&runs, &[job(1, "CANCELLED")]);
    lane.refused("orchestrator", &MERGE, "o/r#1 has no checks on its head");
    github(&runs, &[job(1, "CANCELLED"), job(2, "SUCCESS")]);
    let (ok, out) = lane.run("orchestrator", &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
}

/// The overturn and the ready override that are the owner's follow the same tier. A limit's waiver
/// follows none.
#[test]
fn an_orchestrator_overrides_up_to_the_repos_tier_and_grants_rounds_at_any() {
    let orchestrated = || {
        let lane = Risky::new();
        lane.orchestrated();
        common::restamp(&lane.dir.path().join("ledger.db"), 1, "lean7");
        lane
    };
    let lane = orchestrated();
    let size = ["check", "waive", "size", "--work", "1", "--lines", "900"];
    let waivers = [
        &["check", "waive", "rounds", "--work", "1", "--rounds", "4"][..],
        &["check", "waive", "review", "--work", "1"],
        &size,
    ];
    lane.diff(&lane.head, "high", "none");
    for args in waivers.map(|c| [c, &["--reason", "r"]].concat()) {
        let (ok, out) = lane.run("orchestrator", &args);
        assert!(ok, "{args:?}: {out}");
    }
    let second = [
        "check",
        "waive",
        "second-review",
        "--work",
        "1",
        "--reason",
        "r",
    ];
    lane.refused("orchestrator", &second, "is the owner's");
    let calls = [
        &["check", "overturn", "size", "--work", "1"][..],
        &["work", "ready", "1", "--yes"],
    ];
    let calls = calls.map(|c| [c, &["--reason", "r"]].concat());
    let lane = orchestrated();
    // Another commit's tier is not this one's.
    lane.diff(&"a".repeat(40), "low", "medium");
    lane.refused("orchestrator", &calls[0], "is medium risk (no tier");
    lane.diff(&lane.head, "medium", "low");
    for args in &calls {
        lane.refused("orchestrator", args, "lane 1 is medium risk (w): only the");
    }
    lane.diff(&lane.head, "medium", "medium");
    let size = [&size[..], &["--reason", "r"]].concat();
    for args in [&[size], &calls[..]].concat() {
        let (ok, out) = lane.run("orchestrator", &args);
        assert!(ok, "{args:?}: {out}");
    }
    let overturned = "payload_json->>'$.reason' = 'overturned'";
    let choice = "idempotency_key LIKE 'full_send:waived:%'";
    assert_eq!(lane.count(overturned), 1);
    assert_eq!(lane.count(&format!("{overturned} AND {choice}")), 0);
}

#[test]
fn a_repo_can_leave_every_merge_to_the_owner() {
    let who = |lane: &Risky| {
        let page = lane.merge_page();
        page["merges"]["by"].as_str().unwrap().to_string()
    };
    let measure = ["check", "run", "diff", "--work", "1"];
    let lane = Risky::new();
    assert_eq!(who(&lane), "owner", "not measured");
    lane.base("[risk]\nlow = [\"**\"]\n");
    assert!(lane.run("lane", &measure).0);
    assert_eq!(who(&lane), "orchestrator");
    lane.base("[risk]\nlow = [\"**\"]\norchestrator = \"none\"\n");
    let (ok, err) = lane.run("orchestrator", &MERGE);
    let said = err["message"].as_str().unwrap_or_default();
    assert!(
        !ok && said.contains("leaves every merge to the owner"),
        "{err}"
    );
    assert_eq!(who(&lane), "owner");
    let (ok, out) = lane.run("felix", &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
}

#[test]
fn the_merge_page_says_what_github_has_and_when_it_cannot_be_read() {
    let lane = Risky::new();
    let section = |page: &Value, name: &str| {
        let mut sections = page["sections"].as_array().unwrap().iter();
        sections.find(|s| s["name"] == name).unwrap()["rows"].clone()
    };
    for file in ["threads.json", "open.json"] {
        std::fs::write(lane.dir.path().join(file), "").unwrap();
    }
    let page = lane.merge_page();
    for name in ["CI", "Comments from people", "Other open PRs"] {
        let row = &section(&page, name)[0];
        assert_eq!(row["mark"], "unchecked");
        assert!(row["text"].as_str().unwrap().contains("could not be read"));
    }

    let thread = |login: &str, kind: &str, resolved: bool| {
        json!({"isResolved": resolved, "comments": {"nodes": [
            {"author": {"__typename": kind, "login": login}, "body": "why?\nmore"}]}})
    };
    let mut arm = check("arm", "CANCELLED");
    arm["steps"] = json!({"totalCount": 0});
    arm["checkSuite"] = json!({"workflowRun": {"databaseId": 1}});
    let github = |head: &str| {
        let checks = json!({"totalCount": 101, "nodes": [check("lint", "FAILURE"), check("mac", "STALE"), arm,
            check("test", "SUCCESS"), {"context": "deploy", "state": "PENDING"}]});
        let threads = json!({"totalCount": 3, "nodes": [thread("ana", "User", false),
            thread("ben", "User", true), thread("cursor", "Bot", false)]});
        let pr = json!({"headRefOid": head, "reviewThreads": threads, "commits": {"nodes": [
            {"commit": {"statusCheckRollup": {"contexts": checks}}}]}});
        let answer = json!({"data": {"p": {"pullRequest": pr}}});
        let gh = format!("cat <<'E'\n{answer}\nE\n");
        common::program(lane.dir.path().join("bin/gh"), gh);
        lane.merge_page()
    };
    let page = github(&lane.head);
    let ci = json!([{"mark": "bad", "text": "lint did not pass"},
        {"mark": "bad", "text": "mac did not pass"},
        {"mark": "unchecked", "text": "arm never got a machine: `queue run` reruns it"},
        {"mark": "unchecked", "text": "deploy has not finished"},
        {"mark": "unchecked", "text": "only the first 5 of 101 were read"},
        {"mark": "note", "text": "1 passed"}]);
    assert_eq!(section(&page, "CI"), ci);
    let people = json!([{"mark": "bad", "text": "ana: why?"}]);
    assert_eq!(section(&page, "Comments from people"), people);
    let moved = &section(&github(&"f".repeat(40)), "CI")[0];
    assert_eq!(moved["mark"], "bad");
    assert!(
        moved["text"]
            .as_str()
            .unwrap()
            .contains("not at the commit")
    );
}

#[test]
fn a_bots_open_doc_thread_holds_the_merge() {
    let lane = Risky::new();
    let threads = lane.dir.path().join("threads.json");
    let thread = |resolved: bool, path: &str, line: &str| {
        let comment = json!({"author": {"__typename": "Bot", "login": "coderabbitai"},
            "body": "old name", "path": path, "diffHunk": format!("@@ -1 +1 @@\n{line}")});
        json!({"isResolved": resolved, "comments": {"nodes": [comment]}})
    };
    let merge = |nodes: &[Value]| {
        lane.threads(nodes);
        let (ok, out) = lane.run("owner", &["merge", "--work", "1"]);
        (ok, out.to_string())
    };
    let held = "coderabbitai on";
    for (path, line) in [("docs/x.md", "+old"), ("lib.rs", "+  // old")] {
        let (ok, out) = merge(&[thread(false, path, line)]);
        assert!(!ok && out.contains(held), "{path}: {out}");
    }
    std::fs::write(&threads, "").unwrap();
    let (ok, out) = lane.run("owner", &["merge", "--work", "1"]);
    assert!(!ok && out.to_string().contains("review threads"), "{out}");
    let settled = [
        thread(false, "lib.rs", "+old()"),
        thread(true, "docs/x.md", "+old"),
    ];
    let (ok, out) = merge(&settled);
    assert!(ok, "{out}");
}

#[test]
fn a_required_review_that_did_not_read_the_commit_refuses_the_merge() {
    let lane = Risky::new();
    let read = "a".repeat(40);
    let review = |head: &str, name: &str| {
        lane.harness(
            json!({"check": "review", "outcome": "ran", "head_sha": head,
            "complete": true, "lenses": [{"lens": name, "ran": true}], "findings": []}),
        );
    };
    review(&read, "loss");
    lane.harness(json!({"check": "diff", "outcome": "ran", "head_sha": lane.head}));
    lane.refused(
        "felix",
        &MERGE,
        "`chaperone check run diff --work 1` measures it",
    );
    lane.requires(json!(["loss", "privacy"]), json!([]));
    let why = "loss: read aaaaaaa, not the commits after it; privacy: did not run; \
               `chaperone verify --work 1` runs only what is missing";
    lane.refused("felix", &MERGE, why);
    review(&lane.head, "loss");
    lane.refused("felix", &MERGE, ": privacy: did not run;");

    let view = lane.dir.path().join("view.json");
    let open = std::fs::read_to_string(&view).unwrap();
    std::fs::write(&view, open.replace("OPEN", "MERGED")).unwrap();
    let (ok, out) = lane.run("felix", &MERGE);
    assert!(
        ok && out["merge_sha"] == "e".repeat(40),
        "already merged: {out}"
    );
}

fn asks(login: &str, resolved: bool) -> Value {
    let comment = json!({"author": {"__typename": "User", "login": login}, "body": "why?\nmore"});
    json!({"isResolved": resolved, "comments": {"nodes": [comment]}})
}

#[test]
fn a_persons_open_thread_refuses_the_merge_unless_the_owner_says_why() {
    let over = [&MERGE[..], &["--despite-threads", "answered in chat"]].concat();
    let lane = Risky::new();
    let threads = lane.dir.path().join("threads.json");
    for (answer, why) in [
        (
            json!({"data": {"p": {"pullRequest": null}}}).to_string(),
            "not in GitHub's answer",
        ),
        (String::new(), "review threads: could not be read"),
    ] {
        std::fs::write(&threads, answer).unwrap();
        lane.refused("felix", &MERGE, why);
        lane.refused("felix", &over, why);
    }
    let pr = json!({"state": "OPEN", "reviewThreads": {"totalCount": 101, "nodes": []}});
    lane.answers("threads.json", json!({"pullRequest": pr}));
    for args in [&MERGE[..], &over] {
        lane.refused("felix", args, "only the first 0 of 101 were read");
    }
    let page = |file: &str, nodes: Vec<Value>, next: Value| {
        let threads = json!({"totalCount": 101, "pageInfo": {"endCursor": next}, "nodes": nodes});
        let pr = json!({"state": "OPEN", "reviewThreads": threads});
        lane.answers(file, json!({"pullRequest": pr}));
    };
    page("threads.json", vec![asks("ben", true); 100], json!("p2"));
    page("page.json", vec![], json!(null));
    lane.refused("felix", &over, "only the first 100 of 101 were read");
    page("page.json", vec![asks("cleo", false)], json!("p3"));
    lane.refused("felix", &MERGE, "unresolved on the PR: cleo: why?; answer");

    lane.threads(&[asks("ana", false), asks("ben", true)]);
    lane.refused("felix", &MERGE, "unresolved on the PR: ana: why?; answer");
    let by = [&over[..], &["--by", "orchestrator"]].concat();
    for (who, args) in [("orchestrator", &over), ("felix", &by)] {
        lane.refused(who, args, "only the owner merges over people's");
    }
    let (ok, out) = lane.run("felix", &over);
    assert!(ok, "{out}");
    let conn = rusqlite::Connection::open(lane.dir.path().join("ledger.db")).unwrap();
    let sql = "SELECT payload_json FROM events WHERE payload_json->>'check' = 'threads_waiver'";
    let kept: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
    let kept: Value = serde_json::from_str(&kept).unwrap();
    let said = [&kept["note"], &kept["threads"], &kept["head_sha"]];
    assert_eq!(
        said,
        [&json!("answered in chat"), &json!(1), &json!(lane.head)]
    );
}

#[test]
fn a_merge_warns_of_other_prs_and_the_deploy_order() {
    let other = |n: u64, path: &str, total: u64| json!({"number": n, "title": "t", "files": {"totalCount": total, "nodes": [{"path": path}]}});
    let warned = |others: Option<Value>, deploy: Value| {
        let lane = Risky::new();
        lane.requires(json!([]), deploy);
        match others {
            Some(others) => lane.open_prs(others),
            None => std::fs::write(lane.dir.path().join("open.json"), "").unwrap(),
        }
        let page = lane.merge_page().to_string();
        let (ok, out) = lane.run("felix", &MERGE);
        assert!(ok, "{out}");
        let warnings = out["warnings"].as_array().unwrap().clone();
        for w in &warnings {
            let (_, text) = w.as_str().unwrap().split_once(": ").unwrap();
            assert!(page.contains(text), "{text}: {page}");
        }
        warnings
    };
    let others = json!([
        other(1, "lib.rs", 1),
        other(7, "lib.rs", 1),
        other(8, "b.rs", 1),
        other(9, "b.rs", 200)
    ]);
    let said = warned(Some(others), json!(["the server goes out first"]));
    let want = json!([
        "Other open PRs: #7 t: also changes lib.rs",
        "Other open PRs: #9 t: of its files, only the first 1 of 200 were read",
        "Deploy order: the server goes out first"
    ]);
    assert_eq!(json!(said), want);
    let unread = warned(None, json!([]));
    assert_eq!(unread.len(), 1);
    assert!(
        unread[0].as_str().unwrap().contains("could not be read"),
        "{unread:?}"
    );
    assert!(warned(Some(json!([other(8, "b.rs", 1)])), json!([])).is_empty());
}

#[test]
fn a_diff_measures_the_deploy_order_the_base_names() {
    let lane = Risky::new();
    let measure = ["check", "run", "diff", "--work", "1"];
    let rule =
        |when: &str, order: &str| format!("[[deploy]]\nwhen = [{when}]\norder = {order:?}\n");
    lane.base(&(rule("\"lib.rs\"", "server first") + &rule("\"x.rs\"", "never")));
    let (ok, out) = lane.run("lane", &measure);
    assert_eq!(
        (ok, &out["payload"]["deploy_order"]),
        (true, &json!(["server first"])),
        "{out}"
    );
    for bad in [rule("", "o"), rule("\"lib.rs\"", " ")] {
        lane.base(&bad);
        lane.refused("lane", &measure, "each [[deploy]] needs");
    }
}

const ORCHESTRATOR: [(&str, &str); 3] = [
    ("CHAPERONE_ORCHESTRATOR", "o/r"),
    ("DAISY_AGENT", "orchestrator"),
    ("DAISY_SESSION", "orchestrator:1"),
];
const LANE: [(&str, &str); 3] = [
    ("CHAPERONE_WORK", "7"),
    ("DAISY_AGENT", "other"),
    ("DAISY_SESSION", "w7"),
];
const APPROVE: [&str; 3] = ["approve", "--work", "1"];

fn high() -> Risky {
    let lane = Risky::new();
    lane.base("[risk]\nhigh = [\"lib.rs\"]\n");
    assert!(lane.run("lane", &["check", "run", "diff", "--work", "1"]).0);
    lane
}

/// (case plain-merge)
#[test]
fn a_plain_terminal_merges_as_the_owner() {
    let lane = high();
    let (ok, out) = lane.shell(false, &[], &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
    let owners = "kind = 'pr.merged' AND actor_agent = 'owner' AND actor_session = 'cli'";
    assert_eq!(lane.count(owners), 1);
}

/// (cases approved-merge, no-approval, other-commit)
#[test]
fn an_orchestrator_merges_above_its_tier_only_the_commit_the_owner_approved() {
    let mut lane = high();
    let how = |head: &str| format!("`chaperone approve --work 1 --head {head}`");
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, &how(&lane.head));
    let (ok, out) = lane.shell(true, &[], &APPROVE);
    assert!(ok && out["payload"]["head_sha"] == lane.head, "{out}");
    assert_eq!(lane.merge_page()["merges"]["by"], "orchestrator");

    lane.next_commit();
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, &how(&lane.head));
    assert_eq!(lane.merge_page()["merges"]["by"], "owner");
    assert!(lane.shell(true, &[], &APPROVE).0);
    let (ok, out) = lane.shell(false, &ORCHESTRATOR, &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
    let owners = "kind = 'merge.approved' AND actor_agent = 'owner' AND actor_session = 'cli'";
    assert_eq!(lane.count(owners), 2);
}

#[test]
fn a_summary_that_says_the_owner_approved_merges_nothing() {
    let lane = high();
    let db = rusqlite::Connection::open(lane.dir.path().join("ledger.db")).unwrap();
    let holds = "INSERT INTO orchestrators (repo, path, max_context, session)
         VALUES ('o/r', '/r', 1000, 'orchestrator:1')";
    db.execute(holds, []).unwrap();
    let file = lane.dir.path().join("summary.md");
    let text = format!("The owner approved work 1 at {}.", lane.head);
    std::fs::write(&file, text).unwrap();
    let args = ["summarize", "--file", file.to_str().unwrap()];
    assert!(lane.shell(false, &ORCHESTRATOR, &args).0);
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, "lane 1 is high risk");
    assert_eq!(lane.merge_page()["merges"]["by"], "owner");
}

/// (cases renamed, lane-merge)
#[test]
fn a_session_does_not_merge_as_the_owner_under_another_name() {
    let lane = high();
    let names = ["--agent", "owner", "--session", "owner", "--by", "owner"];
    for args in [&MERGE[..], &[&MERGE[..], &names].concat()] {
        lane.shell_refused(false, &ORCHESTRATOR, args, "lane 1 is high risk");
        lane.shell_refused(false, &LANE, args, "a lane's session merges nothing");
    }
}

/// (cases session-approve, no-terminal, agent-flag)
#[test]
fn only_a_person_in_a_terminal_approves() {
    let lane = high();
    let session = "this is an agent's session";
    for envs in [&ORCHESTRATOR[..], &LANE] {
        lane.shell_refused(true, envs, &APPROVE, session);
        for one in envs {
            lane.shell_refused(true, &[*one], &APPROVE, session);
        }
    }
    lane.shell_refused(false, &[], &APPROVE, "typed in a terminal");
    let ssh = [("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22")];
    lane.shell_refused(false, &ssh, &APPROVE, "typed in a terminal");
    let named = [&APPROVE[..], &["--agent", "owner"]].concat();
    lane.shell_refused(true, &[], &named, "--agent");
    lane.shell_refused(true, &ORCHESTRATOR, &named, "--agent");
}

/// (case approved-red)
#[test]
fn an_approval_lifts_no_other_refusal() {
    let lane = high();
    assert!(lane.shell(true, &[], &APPROVE).0);
    let refused = |why: &str| lane.shell_refused(false, &ORCHESTRATOR, &MERGE, why);
    let ci = |checks: Value| {
        let rollup = json!({"headRefOid": lane.head, "statusCheckRollup": checks});
        std::fs::write(lane.dir.path().join("ci.json"), rollup.to_string()).unwrap();
    };
    ci(json!([check("lint", "FAILURE")]));
    refused("passed: lint (failure)");
    ci(json!([{"name": "mac", "status": "IN_PROGRESS", "conclusion": ""}]));
    refused("passed: mac (in_progress)");
    ci(json!([check("test", "SUCCESS")]));
    let by = json!({"author": {"login": "ann", "__typename": "User"}, "body": "why?"});
    lane.threads(&[json!({"isResolved": false, "path": "lib.rs", "line": 1,
        "comments": {"nodes": [by]}})]);
    refused("review threads");
    lane.threads(&[]);
    lane.harness(
        json!({"check": "merge_verdict", "outcome": "ran", "head_sha": lane.head,
        "decision": "no"}),
    );
    refused("the verdict is not YES");
}

/// (case none-tier)
#[test]
fn an_approval_does_not_open_a_repo_that_leaves_every_merge_to_the_owner() {
    let lane = high();
    assert!(lane.shell(true, &[], &APPROVE).0);
    lane.base("[risk]\norchestrator = \"none\"\n");
    let merge = "with `chaperone merge --work 1`";
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, merge);
    lane.shell_refused(true, &[], &APPROVE, "an approval does nothing");
}

/// (case approve-edges)
#[test]
fn an_approval_names_the_handed_off_commit_of_an_open_pr_once() {
    let lane = high();
    let at = |head: &str| {
        let args = [&APPROVE[..], &["--head", head]].concat();
        lane.shell(true, &[], &args)
    };
    let (ok, err) = at(&"a".repeat(40));
    let says = format!("--head {}`", lane.head);
    assert!(
        !ok && err["message"].as_str().unwrap().contains(&says),
        "{err}"
    );
    assert_eq!(at(&lane.head[..7]).1["replayed"], false);
    assert_eq!(at(&lane.head).1["replayed"], true);
    assert_eq!(lane.approvals(), 1);

    assert!(lane.run("lane", &["work", "create", "--title", "new"]).0);
    let new = ["approve", "--work", "2"];
    lane.shell_refused(true, &[], &new, "work item 2 has no PR and commit");
    lane.shell_refused(true, &[], &["approve", "--work", "9"], "9 not found");
    assert!(lane.shell(false, &[], &MERGE).0);
    let (ok, err) = lane.shell(true, &[], &APPROVE);
    assert!(!ok && err["message"] == "o/r#1 is merged already", "{err}");
}

#[test]
fn a_lanes_session_merges_on_the_owners_words_but_never_past_red_ci() {
    let lane = high();
    let dir = lane.dir.path();
    let at = "2099-01-01T00:01:00.000Z";
    let typed = json!({"type": "user", "uuid": "m0", "timestamp": at, "promptSource": "typed",
        "origin": {"kind": "human"}, "message": {"content": "merge it"}});
    std::fs::create_dir_all(dir.join("projects/p")).unwrap();
    std::fs::write(dir.join("projects/p/chat.jsonl"), typed.to_string()).unwrap();
    std::fs::write(
        dir.join("herdr-server.log"),
        "2099-01-01T00:00:00.000000Z start",
    )
    .unwrap();
    let (config, socket) = (dir.to_str().unwrap(), dir.join("herdr.sock"));
    let chat = [
        ("CLAUDE_CONFIG_DIR", config),
        ("CLAUDE_CODE_SESSION_ID", "chat"),
        ("HERDR_SOCKET_PATH", socket.to_str().unwrap()),
    ];
    let envs = [&LANE[..], &chat].concat();
    let words = [&MERGE[..], &["--said", "merge it"]].concat();
    lane.shell_refused(false, &envs, &MERGE, "a lane's session merges nothing");
    let ci = |conclusion: &str| {
        let checks = json!([check("lint", conclusion)]);
        let rollup = json!({"headRefOid": lane.head, "statusCheckRollup": checks});
        std::fs::write(dir.join("ci.json"), rollup.to_string()).unwrap();
    };
    ci("FAILURE");
    lane.shell_refused(false, &envs, &words, "`--said` passes no CI");
    assert!(lane.shell(true, &[], &APPROVE).0);
    let (ok, why) = lane.shell(false, &ORCHESTRATOR, &MERGE);
    let why = why.to_string();
    assert!(!ok && why.contains("`--said` passes no CI"), "{why}");
    assert!(!why.contains("Once the owner said yes"), "{why}");
    ci("SUCCESS");
    let opened = |at: Value| {
        let mut thread = asks("ana", false);
        // Drafted long before the review it is in was submitted.
        thread["comments"]["nodes"][0]["createdAt"] = json!("2020-01-01T00:00:00Z");
        thread["comments"]["nodes"][0]["publishedAt"] = at;
        lane.threads(&[thread]);
    };
    let over = [&words[..], &["--despite-threads", "why"]].concat();
    opened(json!("2099-01-01T00:00:59Z"));
    lane.shell_refused(false, &envs, &words, "--despite-threads");
    for at in [
        json!("2099-01-01T00:01:00Z"),
        json!("2099-01-01T00:02:00Z"),
        Value::Null,
    ] {
        opened(at);
        lane.shell_refused(
            false,
            &envs,
            &over,
            "before these review threads were opened: ana",
        );
    }
    opened(json!("2099-01-01T00:00:59Z"));
    let (ok, out) = lane.shell(false, &envs, &over);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
    let owners = "kind = 'pr.merged' AND actor_agent = 'owner'
         AND payload_json->>'$.said.words' = 'merge it'";
    assert_eq!(lane.count(owners), 1);
}

const ON: [&str; 4] = ["queue", "full-send", "on", "1"];
const OFF: [&str; 4] = ["queue", "full-send", "off", "1"];

/// (cases merges-high, newest-counts, shown)
#[test]
fn an_orchestrator_merges_above_its_tier_while_full_send_is_on() {
    let lane = high();
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, "lane 1 is high risk");
    let (ok, on) = lane.shell(false, &[], &ON);
    assert!(ok && on["note"] == Value::Null, "{on}");
    let merges = lane.merge_page()["merges"].clone();
    assert_eq!(merges["by"], "orchestrator");
    let why = merges["why"].as_str().unwrap();
    assert!(why.contains("full send is on, by owner at"), "{why}");

    let (ok, off) = lane.shell(false, &LANE, &OFF);
    let note = off["note"].as_str().unwrap_or_default();
    assert!(ok && note.contains("GitHub's merge queue"), "{off}");
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, "lane 1 is high risk");
    assert_eq!(lane.merge_page()["merges"]["by"], "owner");

    let (ok, on) = lane.shell(false, &[], &ON);
    assert!(ok, "{on}");
    let ready = ["work", "ready", "1", "--yes", "--reason", "r"];
    lane.refused("orchestrator", &ready, "lane 1 is high risk");
    let (ok, out) = lane.shell(false, &ORCHESTRATOR, &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
    let records = format!(
        "kind = 'pr.merged' AND payload_json->>'$.full_send.event' = {}
         AND payload_json->>'$.full_send.by' = 'owner'
         AND payload_json->>'$.full_send.at' = '{}'",
        on["event_id"],
        on["at"].as_str().unwrap()
    );
    assert_eq!(lane.count(&records), 1);
}

/// (cases still-refused, overruled)
#[test]
fn full_send_lifts_no_other_refusal() {
    let lane = high();
    assert!(lane.shell(false, &[], &ON).0);
    let refused = |why: &str| lane.shell_refused(false, &ORCHESTRATOR, &MERGE, why);
    let ci = |conclusion: &str| {
        let checks = json!([check("lint", conclusion)]);
        let rollup = json!({"headRefOid": lane.head, "statusCheckRollup": checks});
        std::fs::write(lane.dir.path().join("ci.json"), rollup.to_string()).unwrap();
    };
    ci("FAILURE");
    refused("passed: lint (failure)");
    ci("SUCCESS");
    lane.threads(&[asks("ann", false)]);
    refused("review threads");
    lane.threads(&[]);

    let ask = "attention record --work 1 --type asked --by orchestrator --note instead \
        --reason question.done_ambiguous --idempotency-key overruled:9";
    let (ok, asked) = lane.run("owner", &ask.split_whitespace().collect::<Vec<_>>());
    assert!(ok, "{asked}");
    refused("the owner overruled a choice on lane 1");

    assert!(lane.run("owner", &["work", "ready", "1", "--clear"]).0);
    refused("the lane is not ready");
    assert!(lane.run("owner", &["work", "ready", "1", "--yes"]).0);
    lane.harness(
        json!({"check": "merge_verdict", "outcome": "ran", "head_sha": lane.head,
        "decision": "no"}),
    );
    refused("the verdict is not YES");
}

/// (case none-tier)
#[test]
fn full_send_does_not_open_a_repo_that_leaves_every_merge_to_the_owner() {
    let lane = high();
    lane.base("[risk]\norchestrator = \"none\"\n");
    let (ok, on) = lane.shell(false, &[], &ON);
    let note = on["note"].as_str().unwrap_or_default();
    assert!(
        ok && note.contains("leaves every merge to the owner"),
        "{on}"
    );
    lane.shell_refused(
        false,
        &ORCHESTRATOR,
        &MERGE,
        "leaves every merge to the owner",
    );
    let page = lane.merge_page();
    let why = page["merges"]["why"].as_str().unwrap();
    assert!(
        page["merges"]["by"] == "owner" && why.contains("full send is on"),
        "{page}"
    );
}

/// (case off-mid-merge)
#[test]
fn full_send_turned_off_while_ci_is_read_stops_the_merge() {
    let lane = high();
    assert!(lane.shell(false, &[], &ON).0);
    let (db, gh) = (
        lane.dir.path().join("ledger.db"),
        lane.dir.path().join("bin/gh"),
    );
    let was = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    let off = format!(
        "case \"$*\" in *statusCheckRollup*) {BIN:?} --db {db:?} {} >/dev/null;; esac\n",
        OFF.join(" ")
    );
    common::program(&gh, off + &was);
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, "lane 1 is high risk");
    assert_eq!(lane.count("kind = 'full_send.switched'"), 2);
}

impl Risky {
    fn orchestrated(&self) {
        self.sql(
            "INSERT INTO orchestrators (repo, path, max_context, session)
             VALUES ('o/r', '/r', 1000, 'orchestrator');
             UPDATE lanes SET repo_slug = 'o/r'",
        );
    }
}

/// (cases waive-high, owner-finding, lane-itself, taken-back)
#[test]
fn the_orchestrator_waives_a_risk_at_high_and_the_owner_takes_it_back() {
    let lane = Risky::new();
    lane.orchestrated();
    let found = |key: &str, title: &str| json!({"finding_key": key, "severity": "risk", "title": title, "body": "b"});
    lane.harness(
        json!({"check": "review", "outcome": "ran", "head_sha": lane.head,
        "complete": true, "findings": [found("a", "slow\nread"), found("b", "owner: drops a table")]}),
    );
    let review = "SELECT max(id) FROM events WHERE payload_json->>'$.check' = 'review'";
    let db = rusqlite::Connection::open(lane.dir.path().join("ledger.db")).unwrap();
    let event: i64 = db.query_row(review, [], |r| r.get(0)).unwrap();
    let event = event.to_string();
    let waive = |key: &'static str| {
        let args = ["finding", "waive", &event, key, "--kind", "accepted"];
        let more = ["--reason", "rare", "--by", "orchestrator"];
        [&args[..], &more]
            .concat()
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
    };
    let refused = |who: &str, key: &'static str, why: &str| {
        let args = waive(key);
        lane.refused(
            who,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            why,
        );
    };
    lane.diff(&lane.head, "high", "none");
    refused("orchestrator", "b", "is an `owner:` one");
    refused("other", "a", "only the session that runs the orchestrator");
    for session in ["fresh", "lane"] {
        let args: Vec<_> = waive("a")
            .into_iter()
            .map(|a| a.replace("orchestrator", "owner"))
            .collect();
        let args: Vec<_> = args
            .iter()
            .map(String::as_str)
            .filter(|a| !["--by", "owner"].contains(a))
            .collect();
        let who = [("DAISY_AGENT", "orchestrator"), ("DAISY_SESSION", session)];
        let (ok, out) = lane.shell(false, &who, &args);
        assert!(!ok, "{session}: {out}");
    }
    let args = waive("a");
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let (ok, waived) = lane.run("orchestrator", &args);
    assert!(ok, "{waived}");

    let id = waived["event_id"].to_string();
    let (_, inbox) = lane.shell(false, &[], &["inbox", "--json"]);
    let mut rows = inbox["items"].as_array().unwrap().iter();
    let row = rows.find(|r| r["group"] == "choice").unwrap();
    let listed = [&row["choice"], &row["why"], &row["state"]];
    assert_eq!(listed, ["waived the finding: slow\nread", "rare", "chosen"]);
    assert_eq!(row["id"].to_string(), id);
    let overrule = ["overrule", &id, "Fix it."];
    for _ in 0..2 {
        let (ok, out) = lane.run("owner", &overrule);
        assert!(ok, "{out}");
        let back = "kind = 'finding.updated' AND payload_json->>'$.status' = 'verified'
             AND payload_json->>'$.reason' = 'Fix it.'";
        assert_eq!(lane.count(back), 1);
    }
    refused("orchestrator", "a", "it is the owner's now");
}

/// (case taken-back)
#[test]
fn a_size_the_owner_overrules_is_theirs_from_then_on() {
    let lane = Risky::new();
    lane.orchestrated();
    common::restamp(&lane.dir.path().join("ledger.db"), 1, "lean7");
    let size = [
        "check", "waive", "size", "--lines", "900", "--work", "1", "--reason", "r",
    ];
    lane.diff(&lane.head, "high", "none");
    let (ok, granted) = lane.run("orchestrator", &size);
    assert!(ok, "{granted}");
    let id = granted["event_id"].to_string();
    let (ok, out) = lane.run("owner", &["overrule", &id, "Cut it."]);
    assert!(ok, "{out}");
    let back = "payload_json->>'$.check' = 'size_waiver'
         AND payload_json->>'$.reason' = 'overturned'";
    assert_eq!(lane.count(back), 1);
    lane.refused("orchestrator", &size, "it is the owner's now");
}

/// What stands in for a compiler: `lib.rs` of the lane does not build once `api2` is in.
const BUILD: &str = "if test -e api2 && test -e lib.rs; then
echo 'error: lib.rs uses what api2 took out' >&2; exit 1; fi";

/// The lane's PR, and the base on GitHub, whose profile runs `build` as `[fits]`; `$DIR` in it is
/// the ledger's folder.
fn beside_a_base(build: &str) -> Risky {
    let lane = Risky::new();
    let at = |name: &str| lane.dir.path().join(name);
    lane.sql("UPDATE lanes SET repo_slug = 'o/r'");
    lane.git(&["remote", "add", "origin", "."]);
    std::fs::create_dir(at("slots")).unwrap();
    std::fs::write(at("slots/limit"), "1").unwrap();
    let gh = at("bin/gh");
    let was = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    let ours = format!(
        "case \"$*\" in\n*isMergeQueueEnabled*) [ -e {queue:?} ] && exec cat {queue:?};;\n\
         *enqueuePullRequest*) echo MQE_1; exit;;\n\
         */actions/runs/7/jobs*) echo '[\"test\"]'; exit;;\n\
         *event=pull_request*) exec cat {runs:?};;\n*/commits/*) exec cat {made:?};;\nesac\n",
        queue = at("queue.json"),
        runs = at("tested.json"),
        made = at("made.json"),
    );
    common::program(&gh, ours + &was);
    let herdr = format!(
        "[ \"$1$2\" = agentlist ] && exec cat {:?}\necho \"$*\" >> {:?}\n",
        at("agents.json"),
        at("herdr.log")
    );
    common::program(at("bin/herdr"), herdr);
    lane.agent("idle");
    let build = build.replace("$DIR", lane.dir.path().to_str().unwrap());
    let commands = json!([["sh", "-c", build]]);
    lane.base(&format!("[fits]\ncommands = {commands}\n"));
    lane
}

/// [`beside_a_base`], whose profile says that CI's `job` runs the tests.
fn ci_names(build: &str, job: &str) -> Risky {
    let lane = beside_a_base(build);
    let commands = json!([["sh", "-c", build]]);
    lane.base(&format!(
        "[fits]\ncommands = {commands}\n[ci]\ntests = [\"{job}\"]\n"
    ));
    lane
}

impl Risky {
    fn sql(&self, sql: &str) {
        let conn = rusqlite::Connection::open(self.dir.path().join("ledger.db")).unwrap();
        conn.execute_batch(sql).unwrap();
    }

    fn agent(&self, status: &str) {
        let list = json!({"result": {"agents": [{"name": "lane", "agent_status": status}]}});
        std::fs::write(self.dir.path().join("agents.json"), list.to_string()).unwrap();
    }

    /// Another PR that changes `file` is merged on GitHub; the lane's clone does not know.
    fn other_pr(&self, file: &str) -> String {
        let wt = self.dir.path().join("wt");
        self.git(&["checkout", "-q", "main"]);
        std::fs::create_dir_all(wt.join(file).parent().unwrap()).unwrap();
        std::fs::write(wt.join(file), "b\n").unwrap();
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "other"]);
        self.git(&["checkout", "-q", "feat"]);
        self.git(&["rev-parse", "main"])
    }

    /// The lane merges the base as it is now, and is ready on that.
    fn take_base(&mut self) {
        self.git(&["merge", "-q", "--no-edit", "main"]);
        self.next_commit();
        self.requires(json!([]), json!([]));
    }

    /// GitHub's test merge of the head into `base`, made at `made`, and one run, started at `ran`.
    fn tested(&self, base: &str, made: &str, ran: &str) {
        let at = |t: &str| format!("2026-12-27T01:{t}Z");
        let commit = json!({"at": at(made), "parents": [base, self.head]});
        let run = json!({"id": 7, "conclusion": "success", "at": at(ran), "prs": [1]});
        let runs = json!({"total": 1, "runs": [run]});
        for (file, v) in [("made.json", commit), ("tested.json", runs)] {
            std::fs::write(self.dir.path().join(file), v.to_string()).unwrap();
        }
    }

    fn proofs(&self) -> i64 {
        self.count("kind = 'check.finished' AND payload_json->>'check' = 'fits'")
    }

    fn prompts(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.dir.path().join("herdr.log")).unwrap_or_default();
        let sent = log.lines().filter(|l| l.contains("Chaperone (update)"));
        sent.map(String::from).collect()
    }

    fn merged(&self, proofs: i64) -> Value {
        let (ok, out) = self.run("owner", &MERGE);
        assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
        assert_eq!(self.proofs(), proofs);
        out["warnings"].clone()
    }

    fn unmerged(&self, (ok, err): (bool, Value), why: &str) {
        let said = err["message"].as_str().unwrap_or_default();
        assert!(!ok && said.contains(why), "{err}");
        let log = std::fs::read_to_string(self.dir.path().join("gh.log")).unwrap();
        assert!(!log.contains("pr merge"), "{log}");
    }

    /// Merges, and does `act` while the proof runs, whose build is [`WAITS`].
    fn merge_while(&self, act: impl FnOnce()) -> (bool, Value) {
        let at = |name: &str| self.dir.path().join(name);
        std::thread::scope(|s| {
            let merge = s.spawn(|| self.run("owner", &MERGE));
            while !at("started").exists() {
                assert!(!merge.is_finished(), "{:?}", merge.join());
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            act();
            std::fs::write(at("go"), "").unwrap();
            merge.join().unwrap()
        })
    }
}

/// Says that it started and waits for the test.
const WAITS: &str = "touch $DIR/started; while ! test -e $DIR/go; do sleep 0.05; done";

/// Two PRs that git merges cleanly and that do not build together: once the first is in, the
/// second is refused, and its lane alone is told, once, what fails. One that builds with the base
/// that moved is proven once and merged.
#[test]
fn a_pr_that_does_not_build_with_the_base_that_moved_is_refused() {
    let lane = beside_a_base(BUILD);
    let base = lane.other_pr("api2");
    let failed = "merges with it but does not build with it: error: lib.rs uses what api2 took out";
    for _ in 0..2 {
        lane.unmerged(lane.run("owner", &MERGE), failed);
        assert_eq!(lane.proofs(), 1);
        let prompts = lane.prompts();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(prompts[0].starts_with("agent prompt lane Chaperone (update)"));
        assert!(prompts[0].contains(failed) && prompts[0].contains(&base));
    }
    assert_eq!(lane.count("kind = 'attention.recorded'"), 1);

    let lane = beside_a_base(BUILD);
    lane.other_pr("other.rs");
    assert_eq!(lane.merged(1), json!([]));
    assert!(lane.prompts().is_empty());
}

/// Nothing is run when the base is the one the checks ran on, or when either side has no code.
#[test]
fn a_base_that_did_not_move_with_code_needs_no_proof() {
    let mut lane = beside_a_base("exit 1");
    lane.take_base();
    assert_eq!(lane.merged(0), json!([]));

    // Only its docs differ from the base, but for a glob of `[diff] code`.
    let mut lane = beside_a_base("exit 1");
    lane.take_base();
    lane.other_pr("docs/a.md");
    assert_eq!(lane.merged(0), json!([]));
    let mut lane = beside_a_base("exit 1");
    lane.base("[fits]\ncommands = [[\"true\"]]\n[diff]\ncode = [\"docs/a.md\"]\n");
    lane.take_base();
    lane.other_pr("docs/a.md");
    assert_eq!(lane.merged(1), json!([]));

    let mut lane = beside_a_base("exit 1");
    lane.git(&["mv", "lib.rs", "lib.md"]);
    lane.git(&["commit", "-qm", "docs"]);
    lane.take_base();
    lane.other_pr("other.rs");
    assert_eq!(lane.merged(0), json!([]));
}

/// The base CI tested is the one GitHub's test merge holds, when the runs came after it: a
/// retarget makes a new test merge that no run tested.
#[test]
fn the_base_that_ci_tested_needs_no_proof() {
    let beside_a_base = |build: &str| ci_names(build, "test");
    let lane = beside_a_base("true");
    lane.tested(&lane.other_pr("other.rs"), "10:00", "10:02");
    assert_eq!(lane.merged(0), json!([]));

    let lane = beside_a_base("true");
    lane.tested(&lane.other_pr("other.rs"), "10:02", "10:00");
    assert_eq!(lane.merged(1), json!([]));

    let lane = beside_a_base("true");
    lane.tested(&lane.other_pr("other.rs"), "10:00", "10:02");
    lane.other_pr("more.rs");
    assert_eq!(lane.merged(1), json!([]));

    let mut lane = ci_names("true", "test");
    std::fs::create_dir(lane.dir.path().join("wt/.github")).unwrap();
    std::fs::write(lane.dir.path().join("wt/.github/ci.yml"), "x").unwrap();
    lane.git(&["add", "."]);
    lane.git(&["commit", "-qm", "ci"]);
    lane.take_base();
    lane.tested(&lane.other_pr("other.rs"), "10:00", "10:02");
    assert_eq!(lane.merged(1), json!([]));

    let mut lane = ci_names("true", "test");
    lane.git(&["branch", "next", "main"]);
    let on_next = |lane: &Risky, file: &str| {
        lane.git(&["checkout", "-q", "next"]);
        std::fs::create_dir_all(lane.dir.path().join("wt/.github")).unwrap();
        std::fs::write(lane.dir.path().join("wt").join(file), "x").unwrap();
        lane.git(&["add", "."]);
        lane.git(&["commit", "-qm", "next"]);
        lane.git(&["checkout", "-q", "feat"]);
        lane.git(&["rev-parse", "next"])
    };
    on_next(&lane, ".github/ci.yml");
    lane.git(&["merge", "-q", "--no-edit", "next"]);
    lane.take_base();
    let next = on_next(&lane, "other.rs");
    lane.tested(&next, "10:00", "10:02");
    lane.git(&["update-ref", "refs/remotes/origin/feat", "feat"]);
    lane.git(&["update-ref", "refs/remotes/origin/next", "next"]);
    let gh = lane.dir.path().join("bin/gh");
    let body = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    let stack = format!(
        "case \"$*\" in *'/pulls/1 '*) echo '{{\"base\":\"next\",\"test_merge\":\"m\"}}'; exit;;\n\
         *'pulls?state=open'*) echo next; exit;;\n*heads/next*) echo next {next}; exit;; esac\n"
    );
    common::program(&gh, stack + &body);
    assert_eq!(lane.merged(1), json!([]));

    let lane = ci_names("true", "build");
    lane.tested(&lane.other_pr("other.rs"), "10:00", "10:02");
    assert_eq!(lane.merged(1), json!([]));
}

#[test]
fn what_changed_during_the_proof_is_read_again() {
    let lane = beside_a_base(WAITS);
    let ran = lane.merge_while(|| drop(lane.other_pr("late.rs")));
    lane.unmerged(ran, "run merge again");
    assert_eq!(lane.proofs(), 1);
    assert_eq!(lane.merged(2), json!([]));
}

#[test]
fn a_verdict_that_turned_during_the_proof_refuses_it() {
    let lane = beside_a_base(WAITS);
    let ran = lane.merge_while(|| {
        lane.harness(
            json!({"check": "merge_verdict", "outcome": "ran", "head_sha": lane.head,
            "decision": "no"}),
        );
    });
    lane.unmerged(ran, "the verdict is not YES");
    assert_eq!(lane.proofs(), 1);
}

#[test]
fn a_pair_nothing_can_prove() {
    let lane = beside_a_base("exit 1");
    let queue = json!({"id": "PR_1", "isMergeQueueEnabled": true, "isInMergeQueue": false});
    std::fs::write(lane.dir.path().join("queue.json"), queue.to_string()).unwrap();
    let (ok, out) = lane.run("owner", &MERGE);
    assert!(
        ok && out["done_by"] == "queued" && lane.proofs() == 0,
        "{out}"
    );

    let lane = beside_a_base("exit 1");
    lane.base("");
    let warned = lane.merged(0);
    let why = "not proven to build with the base as it is now: the base's profile has no [fits]";
    assert!(warned[0].as_str().unwrap().contains(why), "{warned}");

    let lane = beside_a_base("true");
    lane.other_pr("other.rs");
    lane.git(&["remote", "set-url", "origin", "/nonexistent"]);
    lane.unmerged(lane.run("owner", &MERGE), "the PR's base cannot be read");

    let lane = beside_a_base("true");
    lane.git(&["commit", "-q", "--allow-empty", "-m", "more"]);
    lane.unmerged(lane.run("owner", &MERGE), "not at the PR's");
}

#[test]
fn a_lane_is_told_only_what_its_pr_did() {
    let lane = beside_a_base("kill -9 $$");
    lane.unmerged(lane.run("owner", &MERGE), "says nothing about the PR");
    assert!(lane.prompts().is_empty());

    let lane = beside_a_base("true");
    lane.base(
        "[[fits.suites]]\nname = \"far\"\nneeds = { tools = [\"no-such-tool\"] }\n\
         commands = [[\"no-such-tool\"]]\n",
    );
    lane.unmerged(
        lane.run("owner", &MERGE),
        "this machine can run none of the fits: far needs no-such-tool",
    );
    assert!(lane.prompts().is_empty());

    let lane = beside_a_base("echo 'error: x' >&2; exit 1");
    lane.agent("working");
    lane.unmerged(
        lane.run("owner", &MERGE),
        "was not told (agent lane is busy)",
    );
    assert!(lane.prompts().is_empty());
    lane.agent("idle");
    lane.unmerged(lane.run("owner", &MERGE), "The lane was told");
    assert_eq!((lane.prompts().len(), lane.proofs()), (1, 1));

    let lane = beside_a_base("true");
    lane.other_pr("lib.rs");
    lane.unmerged(lane.run("owner", &MERGE), "no longer merges with it");
    assert!(lane.prompts()[0].contains("lib.rs"));
    let (ok, swept) = lane.run("sweep", &["work", "sweep-merged"]);
    assert!(ok, "{swept}");
    assert_eq!(lane.prompts().len(), 1, "{swept}");
}

/// The owner typed "merge it" in the chat of the session that `marks` name.
fn typed_in(lane: &Risky, marks: [(&str, &str); 3]) -> (bool, Value) {
    let dir = lane.dir.path();
    let typed = json!({"type": "user", "uuid": "m0", "timestamp": "2099-01-01T00:01:00.000Z",
        "promptSource": "typed", "origin": {"kind": "human"}, "message": {"content": "merge it"}});
    std::fs::create_dir_all(dir.join("projects/p")).unwrap();
    std::fs::write(dir.join("projects/p/chat.jsonl"), typed.to_string()).unwrap();
    let start = "2099-01-01T00:00:00.000000Z start";
    std::fs::write(dir.join("herdr-server.log"), start).unwrap();
    let (socket, slots) = (dir.join("herdr.sock"), dir.join("slots"));
    let chat = [
        ("CLAUDE_CONFIG_DIR", dir.to_str().unwrap()),
        ("CLAUDE_CODE_SESSION_ID", "chat"),
        ("HERDR_SOCKET_PATH", socket.to_str().unwrap()),
        ("CHAPERONE_SLOT_DIR", slots.to_str().unwrap()),
        ("CHAPERONE_SLOT", ""),
    ];
    let words = [&MERGE[..], &["--said", "merge it"]].concat();
    lane.shell(false, &[&marks[..], &chat].concat(), &words)
}

/// The owner's words pass a pause of the orchestrator they are typed to, and so does the proof.
#[test]
fn a_paused_orchestrators_session_proves_what_the_owner_merges() {
    let lane = beside_a_base("true");
    lane.other_pr("other.rs");
    let ledger = Ledger::open(&lane.dir.path().join("ledger.db")).unwrap();
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let watch = chaperone_core::queue::Level::Watch;
    let on = ledger.level_set(&owner, "o/r", watch, "/c", None, false);
    on.unwrap().unwrap();
    let started = ledger.orchestrator_start(&owner, "o/r", None, "w");
    let started = json!(started.unwrap().unwrap());
    let session = started["payload"]["session"].as_str().unwrap();
    let pause = ["queue", "pause", "--orchestrator", "o/r"];
    assert!(lane.run("owner", &pause).0);
    let marks = [
        ("CHAPERONE_ORCHESTRATOR", "o/r"),
        ("DAISY_AGENT", "orchestrator"),
        ("DAISY_SESSION", session),
    ];
    let (ok, out) = typed_in(&lane, marks);
    assert!(ok, "{out}");
    assert_eq!(lane.proofs(), 1);
}

/// Its agent is busy with the merge, so the refusal itself says what to do.
#[test]
fn a_lane_that_merges_its_own_pr_reads_what_to_fix() {
    let lane = beside_a_base(BUILD);
    let base = lane.other_pr("api2");
    lane.agent("working");
    let marks = [
        ("CHAPERONE_WORK", "1"),
        ("DAISY_AGENT", "lane"),
        ("DAISY_SESSION", "lane"),
    ];
    let ran = typed_in(&lane, marks);
    assert!(!ran.1.to_string().contains("run merge again"), "{}", ran.1);
    lane.unmerged(ran, &format!("`git merge {base}`"));
    assert!(lane.prompts().is_empty());
}

/// A `[fits]` the clone has not fetched is not one that the base lacks.
#[test]
fn the_profile_is_the_one_github_has() {
    let old = |lane: &Risky| {
        lane.git(&["update-ref", "refs/remotes/origin/main", "main~1"]);
    };
    let lane = beside_a_base("exit 1");
    old(&lane);
    lane.unmerged(lane.run("owner", &MERGE), "does not build with it");

    let lane = beside_a_base("exit 1");
    old(&lane);
    lane.git(&["remote", "set-url", "origin", "/nonexistent"]);
    lane.unmerged(lane.run("owner", &MERGE), "the PR's base cannot be read");

    let lane = ci_names("exit 1", "test");
    lane.other_pr("other.rs");
    let gh = lane.dir.path().join("bin/gh");
    let body = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    let wt = lane.dir.path().join("wt");
    let to = "update-ref refs/remotes/origin/main feat";
    std::fs::write(lane.dir.path().join("made.json"), "{}").unwrap();
    let moves = format!("case \"$*\" in */commits/*) git -C {wt:?} {to};; esac\n");
    common::program(&gh, moves + &body);
    lane.unmerged(lane.run("owner", &MERGE), "does not build with it");
}

/// The risk rules that a base brings while an orchestrator's merge is under way hold for it.
#[test]
fn a_base_that_moves_under_an_orchestrators_merge_is_judged_by_its_own_rules() {
    let fits = "[fits]\ncommands = [[\"true\"]]\n[risk]\norchestrator = \"medium\"\n";
    let lane = beside_a_base("true");
    lane.base(fits);
    assert!(lane.run("lane", &["check", "run", "diff", "--work", "1"]).0);
    let was = lane.git(&["rev-parse", "main"]);
    lane.base(&format!("{fits}high = [\"lib.rs\"]\n"));
    let now = lane.git(&["rev-parse", "main"]);
    for name in ["refs/heads/main", "refs/remotes/origin/main"] {
        lane.git(&["update-ref", name, &was]);
    }
    let gh = lane.dir.path().join("bin/gh");
    let body = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    let wt = lane.dir.path().join("wt");
    let moves = format!(
        "case \"$*\" in *isMergeQueueEnabled*) git -C {wt:?} update-ref refs/heads/main {now};; esac\n"
    );
    common::program(&gh, moves + &body);
    lane.unmerged(lane.run("orchestrator", &MERGE), "is high risk");
    assert_eq!(lane.proofs(), 1);
}

const NEEDS_YES: &str = "approve --work 1 --head";

/// (cases base-merge, two-merges, conflict-resolved)
#[test]
fn an_approval_holds_while_the_lane_only_merges_the_base() {
    for resolved in [None, Some("a\nmain\n"), Some("main\na\n")] {
        let mut lane = high();
        assert!(lane.shell(true, &[], &APPROVE).0);
        let approved = lane.head.clone();
        lane.merges_base(("one.txt", "1\n"), None);
        lane.hand_off();
        lane.measured();
        let file = if resolved.is_some() {
            "lib.rs"
        } else {
            "two.txt"
        };
        lane.merges_base((file, "main\n"), resolved);
        lane.hand_off();
        lane.measured();
        let merges = lane.merge_page()["merges"].clone();
        let why = format!(
            " risk, and the owner approved {}; only the base was merged since",
            &approved[..7]
        );
        let said = merges["why"].as_str().unwrap();
        assert!(
            merges["by"] == "orchestrator" && said.ends_with(&why),
            "{merges}"
        );
        let from = format!(
            "kind = 'merge.approved' AND actor_agent = 'lane'
             AND payload_json->>'$.head_sha' = '{}'
             AND payload_json->>'$.from.head_sha' = '{approved}'",
            lane.head
        );
        assert_eq!(lane.count(&from), 1);
        if merges["why"].as_str().unwrap().starts_with("high") {
            let unread = "the high-risk review has not read the merge of the base";
            lane.shell_refused(false, &ORCHESTRATOR, &MERGE, unread);
            lane.high_risk_read();
        }
        let (ok, out) = lane.shell(false, &ORCHESTRATOR, &MERGE);
        assert!(
            ok && out["merge_sha"] == "e".repeat(40),
            "{resolved:?}: {out}"
        );
        assert_eq!(lane.count(&from), 1);
    }
}

/// (cases hidden-change, more-commits, failed-read, never-approved)
#[test]
fn an_approval_ends_at_a_commit_that_does_more_than_merge_the_base() {
    let refused = |what: &str, approve: bool, then: &dyn Fn(&Risky)| {
        let mut lane = high();
        if approve {
            assert!(lane.shell(true, &[], &APPROVE).0, "{what}");
        }
        then(&lane);
        lane.hand_off();
        lane.shell_refused(false, &ORCHESTRATOR, &MERGE, NEEDS_YES);
        assert_eq!(lane.merge_page()["merges"]["by"], "owner", "{what}");
        let measured = format!(
            "kind = 'check.finished' AND payload_json->>'$.check' = 'diff'
             AND payload_json->>'$.head_sha' = '{}'",
            lane.head
        );
        assert_eq!(lane.count(&measured), 1, "{what}");
    };
    let clean = |lane: &Risky| lane.merges_base(("one.txt", "1\n"), None);
    let more = |lane: &Risky| drop(lane.git(&["commit", "-q", "--allow-empty", "-m", "more"]));
    let amended = |lane: &Risky, file: &str| {
        std::fs::write(lane.dir.path().join("wt").join(file), "hidden\n").unwrap();
        lane.git(&["add", "."]);
        lane.git(&["commit", "-q", "--amend", "--no-edit"]);
    };
    refused("never approved", false, &clean);
    refused("a line of its own in a conflict", true, &|lane| {
        lane.merges_base(("lib.rs", "main\n"), Some("a\nmain\nhidden\n"));
    });
    for file in ["lib.rs", "new.rs"] {
        refused("a change in a clean merge", true, &|lane| {
            clean(lane);
            amended(lane, file);
        });
    }
    refused("a commit after the merge", true, &|lane| {
        clean(lane);
        more(lane);
    });
    refused("a commit before the merge", true, &|lane| {
        more(lane);
        clean(lane);
    });
    refused("no checkout to merge again in", true, &|lane| {
        clean(lane);
        let checkouts = lane.dir.path().join("checkouts");
        let _ = std::fs::remove_dir_all(&checkouts);
        std::fs::write(checkouts, "").unwrap();
    });
}

/// (cases conflict-resolved, hidden-change)
#[test]
fn an_approval_is_carried_by_where_each_line_of_a_resolution_goes() {
    let end = "\nk1\nk2\nk3\n";
    for (resolved, carried) in [
        (format!("main\na1\na2{end}"), true),
        (format!("a1\na2\nmain{end}"), true),
        (format!("a1\nmain\na2{end}"), true),
        (format!("main\na1{end}"), false),
        (format!("a1\na2{end}"), false),
        (format!("main\na1{end}a2\n"), false),
        (format!("main\na1\na2{}", end.replace("k2\n", "")), false),
    ] {
        let mut lane = high();
        lane.merges_base(("list.txt", &format!("old{end}")), None);
        std::fs::write(lane.dir.path().join("wt/list.txt"), format!("a1\na2{end}")).unwrap();
        lane.git(&["commit", "-qam", "lane"]);
        lane.hand_off();
        lane.measured();
        assert!(lane.shell(true, &[], &APPROVE).0);
        lane.merges_base(("list.txt", &format!("main{end}")), Some(&resolved));
        lane.hand_off();
        lane.measured();
        let by = if carried { "orchestrator" } else { "owner" };
        assert_eq!(lane.merge_page()["merges"]["by"], by, "{resolved}");
    }
}

/// (cases higher-tier, no-tier)
#[test]
fn a_carried_approval_ends_at_a_higher_tier() {
    let medium = || {
        let mut lane = Risky::new();
        lane.base("[risk]\nlow = [\"none\"]\norchestrator = \"low\"\n");
        lane.measured();
        assert!(lane.shell(true, &[], &APPROVE).0);
        lane.merges_base(("one.txt", "1\n"), None);
        lane.hand_off();
        lane
    };
    let high = "[risk]\nhigh = [\"lib.rs\"]\n";
    let lane = medium();
    lane.base(high);
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, "lane 1 is high risk");

    let lane = medium();
    lane.measured();
    assert_eq!(lane.merge_page()["merges"]["by"], "orchestrator");
    lane.base(high);
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, "lane 1 is high risk");
    assert_eq!(lane.merge_page()["merges"]["by"], "owner");

    let mut lane = Risky::new();
    assert!(lane.shell(true, &[], &APPROVE).0);
    lane.merges_base(("one.txt", "1\n"), None);
    lane.hand_off();
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, NEEDS_YES);
}

/// (case overruled)
#[test]
fn an_overrule_ends_an_approval() {
    for carried in [false, true] {
        let mut lane = high();
        assert!(lane.shell(true, &[], &APPROVE).0);
        if !carried {
            lane.overruled();
        }
        lane.merges_base(("one.txt", "1\n"), None);
        lane.hand_off();
        lane.measured();
        assert_eq!(lane.approvals(), 1 + i64::from(carried));
        if carried {
            assert_eq!(lane.merge_page()["merges"]["by"], "orchestrator");
            lane.overruled();
        }
        lane.shell_refused(false, &ORCHESTRATOR, &MERGE, NEEDS_YES);
        assert_eq!(lane.merge_page()["merges"]["by"], "owner");
        assert!(lane.shell(true, &[], &APPROVE).0);
        let (ok, out) = lane.shell(false, &ORCHESTRATOR, &MERGE);
        assert!(ok, "{out}");
    }
}

#[test]
fn a_carried_approval_does_not_lift_an_overrule_the_lane_has_not_read() {
    let mut lane = high();
    lane.overruled();
    assert!(lane.shell(true, &[], &APPROVE).0);
    lane.merges_base(("one.txt", "1\n"), None);
    lane.hand_off();
    lane.measured();
    assert_eq!(lane.approvals(), 2);
    lane.high_risk_read();
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, "the owner overruled a choice");
}

#[test]
fn an_approval_is_carried_only_over_the_repos_default_branch() {
    let helper = |lane: &Risky| {
        lane.git(&["checkout", "-qb", "helper", "main"]);
        std::fs::write(lane.dir.path().join("wt/unseen.rs"), "unseen\n").unwrap();
        lane.git(&["add", "."]);
        lane.git(&["commit", "-qm", "unseen"]);
        lane.git(&["update-ref", "refs/remotes/origin/helper", "helper"]);
        lane.git(&["checkout", "-q", "feat"]);
        lane.git(&["update-ref", "refs/remotes/origin/feat", "feat"]);
    };
    let merges = |lane: &mut Risky, branch: &str| {
        lane.git(&["merge", "-q", "--no-edit", branch]);
        lane.hand_off();
        lane.measured();
    };

    let mut lane = high();
    assert!(lane.shell(true, &[], &APPROVE).0);
    helper(&lane);
    lane.targets(Some("helper"));
    merges(&mut lane, "helper");
    assert_eq!(lane.approvals(), 1, "the PR is on the lane's own branch");
    lane.targets(Some("main"));
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, NEEDS_YES);

    let mut lane = high();
    helper(&lane);
    lane.targets(Some("helper"));
    merges(&mut lane, "helper");
    assert!(lane.shell(true, &[], &APPROVE).0);
    lane.targets(Some("main"));
    lane.merges_base(("one.txt", "1\n"), None);
    lane.hand_off();
    lane.measured();
    assert_eq!(
        lane.approvals(),
        1,
        "the owner saw the PR on another branch"
    );

    let mut lane = high();
    assert!(lane.shell(true, &[], &APPROVE).0);
    lane.merges_base(("one.txt", "1\n"), None);
    lane.hand_off();
    lane.targets(None);
    lane.measured();
    assert_eq!(
        lane.approvals(),
        1,
        "GitHub does not say what the PR targets"
    );
    lane.targets(Some("main"));
    lane.measured();
    assert_eq!(lane.approvals(), 2);
    lane.high_risk_read();
    lane.targets(Some("helper"));
    lane.git(&["update-ref", "refs/remotes/origin/helper", "main"]);
    let moved = "no longer targets the repo's default branch";
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, moved);
}

#[test]
fn a_carried_approval_merges_no_lane_that_left_ready_while_github_was_read() {
    let mut lane = high();
    assert!(lane.shell(true, &[], &APPROVE).0);
    lane.merges_base(("one.txt", "1\n"), None);
    lane.hand_off();
    lane.measured();
    lane.high_risk_read();
    let gh = lane.dir.path().join("bin/gh");
    let body = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    let db = lane.dir.path().join("ledger.db");
    let clear = format!(
        "case \"$*\" in *'/pulls/1 '*) env -u CHAPERONE_ORCHESTRATOR '{BIN}' --db {db:?} work ready 1 --clear \
         --agent owner --session owner >&2;; esac\n{body}"
    );
    common::program(&gh, &clear);
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, "the lane is no longer ready");
}

/// (case other-pr)
#[test]
fn an_approval_of_another_pr_is_not_carried() {
    let mut lane = high();
    assert!(lane.shell(true, &[], &APPROVE).0);
    let db = rusqlite::Connection::open(lane.dir.path().join("ledger.db")).unwrap();
    let other = "UPDATE events SET payload_json = json_set(payload_json, '$.pr', 'o/r#2')
        WHERE kind = 'merge.approved'";
    assert_eq!(db.execute(other, []).unwrap(), 1);
    lane.merges_base(("one.txt", "1\n"), None);
    lane.hand_off();
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, NEEDS_YES);
}

const STANDING: &str = "[risk]\nhigh = [\"lib.rs\"]\n[standing_merge]\none_way = [\"own/**\"]\n";
const DOORS: [&str; 6] = [
    "deletes_data",
    "production_writes",
    "money",
    "migrations",
    "credentials",
    "seen_by_others",
];

fn doors(but: &[(&str, &str)]) -> Value {
    let mut all: Value = DOORS.iter().map(|d| (d.to_string(), json!("no"))).collect();
    for (door, says) in but {
        all[door] = json!(says);
    }
    all
}

impl Risky {
    /// A high-risk lane that passes every check, in a repo with `profile`.
    fn passed(profile: &str) -> Risky {
        let lane = Risky::new();
        lane.base(profile);
        lane.orchestrated();
        lane.sql("UPDATE orchestrators SET session = 'orchestrator:1'");
        lane.measured();
        lane.checked("tests", json!({"result": "pass"}));
        lane.checked("smoke", json!({"result": "pass"}));
        let second = json!([{"reviewer": "codex", "ran": true, "risk": "high"}]);
        let review = json!({"complete": true, "findings": [], "lenses": [{"lens": "lean", "ran": true}],
            "extra": second, "round": 1, "stack": null});
        lane.checked("review", review);
        lane.checked("merge_verdict", json!({"decision": "yes"}));
        assert!(
            lane.run("owner", &["work", "ready", "1", "--clear"]).0,
            "ready by itself"
        );
        lane.says("handoff", json!([]));
        lane.targets(Some("main"));
        lane
    }

    /// [`Risky::passed`] with the high-risk review clean too.
    fn covered() -> Risky {
        let lane = Risky::passed(STANDING);
        lane.high_risk(doors(&[]), json!([]));
        lane
    }

    fn checked(&self, check: &str, fields: Value) {
        let mut p = json!({"check": check, "outcome": "ran", "head_sha": self.head});
        let fields = fields.as_object().unwrap().clone();
        p.as_object_mut().unwrap().extend(fields);
        self.harness(p);
    }

    fn high_risk(&self, one_way: Value, findings: Value) {
        let review = json!({"complete": true, "one_way": one_way, "findings": findings, "stack": null,
            "lenses": [{"lens": "high_risk", "ran": true}]});
        self.checked("high_risk_review", review);
    }

    /// The lane's ready handoff, or its stored words, with `steps`.
    fn says(&self, store: &str, steps: Value) {
        let brief = json!({"goal": "g", "merge_case": "m", "problem": "it waits for hours",
            "solution": "it merges by itself", "steps": steps});
        let body = json!({"summary": "s", "commit": self.head, "pull_request": "o/r#1",
            "status": "review", "ready": true, "changed_files": ["lib.rs"],
            "next_action": "needs you: review and merge o/r#1", "brief": brief});
        let file = self.dir.path().join("words.json");
        std::fs::write(&file, body.to_string()).unwrap();
        let (ok, out) = self.run("lane", &["work", store, "1", file.to_str().unwrap()]);
        assert!(ok, "{out}");
    }

    fn the_owners(&self, why: &str) {
        self.shell_refused(false, &ORCHESTRATOR, &MERGE, why);
        assert_eq!(self.count("payload_json->>'$.check' = 'standing_merge'"), 0);
    }

    fn rows(&self, command: &str) -> Value {
        let args: &[&str] = match command {
            "inbox" => &["inbox", "--json"],
            _ => &["brief", "--repo", "o/r", "--json"],
        };
        let (ok, out) = self.shell(false, &[], args);
        assert!(ok, "{out}");
        out
    }
}

/// (cases covered-merges, listed)
#[test]
fn a_high_risk_pr_that_passed_everything_merges_under_the_standing_approval() {
    let lane = Risky::covered();
    let merges = lane.merge_page()["merges"].clone();
    let why = merges["why"].as_str().unwrap();
    assert!(
        merges["by"] == "orchestrator" && why.contains("standing approval covers it"),
        "{merges}"
    );
    let judge = lane.rows("brief")["judge"].to_string();
    assert!(
        judge.contains("standing approval covers it: yours to merge"),
        "{judge}"
    );
    let (ok, out) = lane.shell(false, &ORCHESTRATOR, &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
    assert_eq!(lane.approvals(), 0);
    let recorded =
        "kind = 'pr.merged' AND actor_agent = 'orchestrator' AND payload_json->>'$.standing'
        = (SELECT id FROM events WHERE payload_json->>'$.check' = 'standing_merge')";
    assert_eq!(lane.count(recorded), 1);

    // The fake's merge is of a fixed day.
    lane.sql(
        "UPDATE events SET payload_json = json_set(payload_json, '$.merged_at',
           strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-13 days')) WHERE kind = 'pr.merged'",
    );
    let inbox = lane.rows("inbox");
    let rows = inbox["items"].as_array().expect("rows");
    let row = rows.iter().find(|r| r["group"] == "merged");
    let row = row.expect("listed");
    assert_eq!(
        (&row["pr"], &row["changes"], &row["reason"]),
        (
            &json!("o/r#1"),
            &json!("it merges by itself"),
            &json!("it waits for hours")
        )
    );
    let undo = format!("git revert {}", "e".repeat(40));
    assert!(row["undo"].as_str().unwrap().contains(&undo), "{row}");
    let brief = lane.rows("brief")["standing_merges"].clone();
    let line = brief[0].as_str().unwrap();
    for part in ["o/r#1", "it merges by itself", "it waits for hours", &undo] {
        assert!(line.contains(part), "{part}: {line}");
    }
    lane.sql(
        "UPDATE events SET payload_json = json_set(payload_json, '$.merged_at',
           strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-15 days')) WHERE kind = 'pr.merged'",
    );
    assert_eq!(lane.rows("brief")["standing_merges"], json!([]));
}

/// Nobody in the lane may correct such a line, so it settles nothing by staying open.
#[test]
fn a_line_out_of_date_in_a_file_agents_may_not_edit_leaves_the_standing_approval() {
    for (now, covered) in [(json!("it adds"), true), (Value::Null, false)] {
        let lane = Risky::passed(STANDING);
        let found = json!([{"finding_key": "k", "severity": "improvement", "title": "old",
            "body": "b", "path": "docs/spec.md", "line": 1, "out_of_date": now}]);
        lane.high_risk(doors(&[]), found);
        let by = lane.merge_page()["merges"]["by"].clone();
        assert_eq!(by == "orchestrator", covered, "{by}");
        if !covered {
            lane.the_owners("a review's finding is open: old");
            continue;
        }
        let gh = lane.dir.path().join("bin/gh");
        let was = std::fs::read_to_string(gh.with_extension("body")).unwrap();
        let down = format!("case \"$*\" in *PATCH*) exit 1;; esac\n{was}");
        common::program(&gh, down);
        lane.shell_refused(false, &ORCHESTRATOR, &MERGE, "is not in the PR text");
        let log = lane.dir.path().join("gh.log");
        let up = format!("case \"$*\" in *PATCH*) echo \"$*\" >> {log:?}; exit;; esac\n{was}");
        common::program(&gh, up);
        let (ok, out) = lane.shell(false, &ORCHESTRATOR, &MERGE);
        assert!(ok, "{out}");
        let log = std::fs::read_to_string(log).unwrap();
        let named = log.find("- `docs/spec.md:1`: old. Now: it adds");
        assert!(named.is_some() && named < log.find("pr merge"), "{log}");
    }
}

/// A PR stacked on another and then retargeted merges the layer below too, which nobody read.
#[test]
fn the_standing_approval_covers_no_pr_a_check_read_on_another_branch() {
    let lane = Risky::covered();
    lane.targets(Some("helper"));
    lane.git(&["update-ref", "refs/remotes/origin/helper", "main"]);
    lane.git(&["update-ref", "refs/remotes/origin/feat", "HEAD"]);
    lane.shell_refused(false, &ORCHESTRATOR, &MERGE, "its layer of a stack");
    lane.targets(Some("main"));
    lane.the_owners("its layer of a stack");

    // Retargeted with no check since.
    let lane = Risky::covered();
    let gh = lane.dir.path().join("bin/gh");
    let body = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    common::program(
        &gh,
        body.replace("\"base\":\"main\"", "\"base\":\"helper\""),
    );
    lane.the_owners("does not target the repo's default branch");

    for check in ["review", "high_risk_review"] {
        for stack in [
            "json_set(payload_json, '$.stack', '`helper`')",
            "json_remove(payload_json, '$.stack')",
        ] {
            let lane = Risky::covered();
            lane.sql(&format!(
                "UPDATE events SET payload_json = {stack} WHERE payload_json->>'$.check' = '{check}'"
            ));
            lane.the_owners("its layer of a stack");
        }
    }
}

/// (cases off-by-default, none-tier, medium-tier, path-door)
#[test]
fn the_profile_decides_what_the_standing_approval_covers() {
    let high = "[risk]\nhigh = [\"lib.rs\"]\n";
    for (profile, why, not) in [
        (high.to_string(), "is high risk", "standing approval"),
        (
            format!("{high}orchestrator = \"none\"\n[standing_merge]\none_way = []\n"),
            "leaves every merge to the owner",
            "standing approval",
        ),
        (
            "[standing_merge]\none_way = []\n".into(),
            "is medium risk",
            "standing approval",
        ),
        (
            format!("{high}[standing_merge]\none_way = [\"*.rs\"]\n"),
            "does not cover it: it changes \"lib.rs\"",
            "gate",
        ),
    ] {
        let lane = Risky::passed(&profile);
        lane.high_risk(doors(&[]), json!([]));
        lane.the_owners(why);
        let (_, err) = lane.shell(false, &ORCHESTRATOR, &MERGE);
        assert!(!err.to_string().contains(not), "{profile}: {err}");
        assert_eq!(lane.merge_page()["merges"]["by"], "owner", "{profile}");
    }
}

/// (cases review-door, no-door-answer, no-high-risk-review)
#[test]
fn the_high_risk_review_answers_for_every_one_way_door() {
    let none = "the high-risk review has not read";
    let lane = Risky::passed(STANDING);
    lane.the_owners(none);
    for (says, why) in [
        (json!(null), "did not say whether it deletes data"),
        (json!("unchanged"), ""),
        (doors(&[("money", "yes")]), "says it moves money"),
        (
            doors(&[("migrations", "not_sure")]),
            "is not sure whether it migrates",
        ),
        (
            json!({"deletes_data": "no"}),
            "did not say whether it writes to production",
        ),
    ] {
        let lane = Risky::passed(STANDING);
        lane.high_risk(says.clone(), json!([]));
        // A later part that is fine does not answer for the first.
        lane.high_risk(doors(&[]), json!([]));
        match why {
            "" => assert_eq!(lane.merge_page()["merges"]["by"], "orchestrator"),
            why => lane.the_owners(why),
        }
    }
    let mut lane = Risky::covered();
    lane.next_commit();
    lane.measured();
    let page = lane.merge_page()["merges"].clone();
    assert_eq!(page["by"], "owner", "{page}");
}

/// (cases finding-open-or-waived, forced-ready, mac-suite, step-before, question)
#[test]
fn each_condition_of_the_standing_approval_refuses_alone() {
    let found = |severity: &str| json!([{"finding_key": "k", "severity": severity, "title": "x", "body": "b", "path": "lib.rs"}]);
    let lane = Risky::passed(STANDING);
    lane.high_risk(doors(&[]), found("question"));
    lane.the_owners("a review's finding is open: x");

    let lane = Risky::covered();
    let sql = "INSERT INTO findings (lane_id, event_id, check_event_id, finding_key, severity, title, body, path, status, updated_at)
        SELECT 1, id, id, 'w', 'risk', 'left', 'b', 'lib.rs', 'waived', at FROM events
         WHERE payload_json->>'$.check' = 'review'";
    lane.sql(sql);
    lane.the_owners("a review's finding is waived: left");

    let lane = Risky::covered();
    lane.checked("smoke", json!({"result": "fail"}));
    assert!(lane.run("owner", &["work", "ready", "1", "--yes"]).0);
    lane.the_owners("its gate smoke_or_no_code has not passed");

    let lane = Risky::covered();
    let mac = json!([{"name": "mac suite", "why": "w", "needs": {"system": "macos", "tools": []}}]);
    lane.checked("tests", json!({"result": "pass", "not_run": mac}));
    lane.the_owners("mac suite");
    for check in ["tests", "smoke"] {
        let lane = Risky::covered();
        let tool = json!([{"name": "browser suite", "why": "w", "needs": {"system": "any", "tools": ["x"]}}]);
        lane.checked(check, json!({"result": "pass", "not_run": tool}));
        lane.the_owners("browser suite");
    }
    // CI passed on each merge of the base since the run that left a suite out, and a run on code
    // that was dropped since left out none.
    for (system, dropped) in [("any", "fail"), ("any", "pass"), ("macos", "pass")] {
        let lane = Risky::covered();
        lane.sql(&format!(
            r#"UPDATE events SET payload_json = json_set(payload_json, '$.head_sha', 'before',
                 '$.not_run', json('[{{"name": "a suite", "why": "w", "needs": {{"system": "{system}"}}}}]'))
               WHERE kind = 'check.finished' AND payload_json->>'$.check' = 'tests'"#
        ));
        lane.checked("tests", json!({"head_sha": "dropped", "result": dropped}));
        lane.checked(
            "tests",
            json!({"result": "pass", "ci": {"pr": "o/r#1", "jobs": ["t"]}}),
        );
        lane.the_owners("not run, a suite (tests)");
        // A run of all of them on the commit itself settles it.
        lane.checked("tests", json!({"result": "pass"}));
        assert_eq!(lane.merge_page()["merges"]["by"], "orchestrator");
    }

    let lane = Risky::covered();
    let step = |when: &str| json!([{"what": "look at it", "when": when, "deadline": null}]);
    lane.says("handoff", step("before"));
    lane.the_owners("a step comes before the merge: look at it");
    lane.says("handoff", step("after"));
    assert_eq!(lane.merge_page()["merges"]["by"], "orchestrator");
    // A lane cannot put off what the harness left to the owner by listing it as a step after.
    lane.checked(
        "cases",
        json!({"result": "pass", "cases": [], "to_owner": ["look at it"]}),
    );
    lane.the_owners("a step comes before the merge: look at it");

    let lane = Risky::covered();
    let ask = [
        "ask",
        "--work",
        "1",
        "Which one?",
        "--reason",
        "question.product",
    ];
    let (ok, asked) = lane.run(
        "lane",
        &[
            &ask[..],
            &[
                "--checked",
                "c",
                "--to",
                "owner",
                "--recommend",
                "a",
                "--blocks",
                "b",
            ],
        ]
        .concat(),
    );
    assert!(ok, "{asked}");
    lane.the_owners("a question is open: Which one?");
    let (ok, out) = lane.run(
        "owner",
        &["answer", &asked["event_id"].to_string(), "The first"],
    );
    assert!(ok, "{out}");
    lane.the_owners("its lane has not read the answer to Which one?");
}

#[test]
fn a_one_way_question_its_lane_closed_still_stops_the_standing_approval() {
    let lane = Risky::covered();
    let closed = |reason: &str| {
        let ask = ["ask", "--work", "1", "Drop it?", "--reason", reason];
        let rest = ["--checked=c", "--to=owner", "--recommend=a", "--blocks=b"];
        let (ok, asked) = lane.run("lane", &[&ask[..], &rest].concat());
        assert!(ok, "{asked}");
        let id = asked["event_id"].to_string();
        let (ok, out) = lane.run("lane", &["close", &id, "--why", "it settled"]);
        assert!(ok, "{out}");
        id
    };
    closed("question.product");
    assert_eq!(lane.merge_page()["merges"]["by"], "orchestrator");
    let id = closed("question.one_way");
    lane.the_owners("a question is open: Drop it?");
    assert!(lane.run("owner", &["answer", &id, "no"]).0);
    lane.the_owners("its lane has not read the answer to Drop it?");
}

/// (case overrule-mid-merge)
#[test]
fn an_overrule_while_ci_is_read_stops_a_standing_merge() {
    let lane = Risky::covered();
    let (db, gh) = (
        lane.dir.path().join("ledger.db"),
        lane.dir.path().join("bin/gh"),
    );
    let was = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    let overrule = format!(
        "case \"$*\" in *isMergeQueueEnabled*) {BIN:?} --db {db:?} attention record --work 1 --type asked \
         --by orchestrator --note instead --reason question.done_ambiguous --idempotency-key overruled:9 \
         --agent owner --session owner >/dev/null;; esac\n"
    );
    common::program(&gh, overrule + &was);
    lane.the_owners("the owner overruled a choice");
}

/// (cases waive-then-merge, waive-after-approval)
#[test]
fn a_finding_the_orchestrator_waives_is_the_owners_to_merge() {
    let raised = |lane: &Risky| {
        let risk = json!([{"finding_key": "k", "severity": "risk", "title": "x", "body": "b", "path": "lib.rs"}]);
        lane.high_risk(doors(&[]), risk);
        let check =
            "SELECT max(id) FROM events WHERE payload_json->>'$.check' = 'high_risk_review'";
        let db = rusqlite::Connection::open(lane.dir.path().join("ledger.db")).unwrap();
        let id: i64 = db.query_row(check, [], |r| r.get(0)).unwrap();
        let id = id.to_string();
        let waive = [
            "finding", "waive", &id, "k", "--kind", "accepted", "--reason", "r",
        ];
        let waive = [&waive[..], &["--by", "orchestrator"]].concat();
        let (ok, out) = lane.shell(false, &ORCHESTRATOR, &waive);
        assert!(ok, "{out}");
    };
    let lane = Risky::covered();
    raised(&lane);
    lane.the_owners("a review's finding is waived: x");

    let lane = Risky::covered();
    let (ok, out) = lane.shell(true, &[], &APPROVE);
    assert!(ok, "{out}");
    raised(&lane);
    lane.the_owners("a review's finding is waived: x");
    assert!(lane.shell(true, &[], &APPROVE).0, "of what they see now");
    let (ok, out) = lane.shell(false, &ORCHESTRATOR, &MERGE);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
}

/// (case tell-unread)
#[test]
fn a_standing_merge_waits_until_the_lane_read_what_it_was_told() {
    let lane = Risky::covered();
    let ledger = Ledger::open(&lane.dir.path().join("ledger.db")).unwrap();
    let who = Actor {
        agent: Some("orchestrator".into()),
        session: Some("orchestrator:1".into()),
    };
    let about = ("ready:1:x", "ready");
    let told = ledger.orchestrator_tell(&who, 1, about, "Use b.", Builds::Nothing);
    told.unwrap().unwrap();
    lane.the_owners("its lane has not read the answer to ready");
}

/// (case crash-before-record)
#[test]
fn a_standing_merge_another_command_records_is_listed_and_the_owners_is_not() {
    for (who, listed) in [("sweep", 1), ("owner", 0)] {
        let lane = Risky::covered();
        // GitHub merges, and the merge ends before it is recorded.
        let gh = lane.dir.path().join("bin/gh");
        let was = std::fs::read_to_string(gh.with_extension("body")).unwrap();
        let (view, merged) = (
            lane.dir.path().join("view.json"),
            lane.dir.path().join("merged.json"),
        );
        let dies =
            format!("case $2 in merge) cp {merged:?} {view:?}; kill -9 $PPID; exit 1;; esac\n");
        common::program(&gh, dies + &was);
        let out = Command::new(BIN)
            .args(["--db", lane.dir.path().join("ledger.db").to_str().unwrap()])
            .args(MERGE)
            .envs(ORCHESTRATOR)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    lane.dir.path().join("bin").display(),
                    common::path()
                ),
            )
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(lane.count("kind = 'pr.merged'"), 0, "{out:?}");
        common::program(&gh, &was);
        let mut pr: Value = serde_json::from_slice(&std::fs::read(&view).unwrap()).unwrap();
        (pr["headRefName"], pr["isCrossRepository"]) = (json!("feat"), json!(false));
        std::fs::write(&view, pr.to_string()).unwrap();
        let (ok, out) = lane.run(who, &["work", "merged", "1", "--pr", "o/r#1"]);
        assert!(ok, "{out}");
        let standing = "kind = 'pr.merged' AND payload_json->>'$.standing' IS NOT NULL";
        assert_eq!(lane.count(standing), listed, "{who}");
    }
}

/// (case none-tier)
#[test]
fn an_orchestrator_merges_on_the_owners_words_where_every_merge_is_theirs() {
    let lane = Risky::passed("[risk]\nhigh = [\"lib.rs\"]\norchestrator = \"none\"\n");
    let dir = lane.dir.path();
    let typed = json!({"type": "user", "uuid": "m0", "timestamp": "2099-01-01T00:01:00.000Z",
        "promptSource": "typed", "origin": {"kind": "human"}, "message": {"content": "merge it"}});
    std::fs::create_dir_all(dir.join("projects/p")).unwrap();
    std::fs::write(dir.join("projects/p/chat.jsonl"), typed.to_string()).unwrap();
    let started = "2099-01-01T00:00:00.000000Z start";
    std::fs::write(dir.join("herdr-server.log"), started).unwrap();
    let socket = dir.join("herdr.sock");
    let chat = [
        ("CLAUDE_CONFIG_DIR", dir.to_str().unwrap()),
        ("CLAUDE_CODE_SESSION_ID", "chat"),
        ("HERDR_SOCKET_PATH", socket.to_str().unwrap()),
    ];
    let envs = [&ORCHESTRATOR[..], &chat].concat();
    lane.shell_refused(false, &envs, &MERGE, "leaves every merge to the owner");
    let words = [&MERGE[..], &["--said", "merge it"]].concat();
    let (ok, out) = lane.shell(false, &envs, &words);
    assert!(ok && out["merge_sha"] == "e".repeat(40), "{out}");
    assert_eq!(
        lane.count("kind = 'pr.merged' AND actor_agent = 'owner'"),
        1
    );
}

#[test]
fn a_repos_yes_to_a_merge_holds_until_the_pr_is_out_of_the_merge_queue() {
    let lane = Risky::passed("[risk]\nhigh = [\"lib.rs\"]\norchestrator = \"none\"\n");
    let gh = lane.dir.path().join("bin/gh");
    let body = std::fs::read_to_string(gh.with_extension("body")).unwrap();
    let queue = |on: bool| {
        let pr = json!({"id": "PR_1", "isMergeQueueEnabled": on, "isInMergeQueue": false});
        let answers = "case \"$*\" in *enqueuePullRequest*) echo MQE_1; exit;;";
        let script = format!("{answers}\n*isMergeQueueEnabled*) echo '{pr}'; exit;; esac\n{body}");
        common::program(&gh, script);
    };
    let ledger = Ledger::open(&lane.dir.path().join("ledger.db")).unwrap();
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    let run = |args: &[&str]| {
        let (ok, out) = lane.shell(false, &ORCHESTRATOR, args);
        assert!(ok, "{args:?}: {out}");
        out
    };
    let ask = ["ask", "--repo=o/r", "--to=owner", "--reason=question.scope"];
    let rest = ["May I?", "--recommend=yes", "--checked=c", "--blocks=all"];
    let id = run(&[&ask[..], &rest, &["--"], &MERGE].concat())["event_id"].take();
    let id = id.as_i64().unwrap();
    let answered = ledger.question_answer(&owner, None, id, "yes", None, Some("terminal"));
    answered.unwrap().unwrap();
    let shown = || ledger.questions(None).unwrap().iter().any(|q| q.id == id);
    queue(true);
    for time in ["first", "after the queue dropped it"] {
        assert_eq!(run(&MERGE)["done_by"], "queued", "{time}");
        assert!(shown(), "{time}");
    }
    queue(false);
    assert_eq!(run(&MERGE)["merge_sha"], "e".repeat(40));
    assert!(!shown());
}

/// (case path-door)
#[test]
fn the_built_in_one_way_paths_need_no_word_of_the_profile() {
    let lane = Risky::passed("[standing_merge]\none_way = [\"own/**\"]\n");
    for (path, one_way) in [
        ("src/migrations.rs", false),
        ("own/a", true),
        ("db/migrations/2026/1.sql", true),
        (".github/workflows/ci.yml", true),
        (".chaperone/profile.toml", true),
        ("crates/chaperone-core/src/standing.rs", true),
        ("crates/chaperone-core/src/pipeline/eval.rs", true),
    ] {
        let file = lane.dir.path().join("wt").join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "a\n").unwrap();
        lane.git(&["add", "."]);
        lane.git(&["commit", "-qm", "door"]);
        let (ok, out) = lane.run("lane", &["check", "run", "diff", "--work", "1"]);
        let door = one_way.then_some(path);
        let standing = &out["payload"]["risk"]["standing"];
        assert!(ok && *standing == json!({"one_way": door}), "{path}: {out}");
        let high = &out["payload"]["risk"]["tier"] == "high";
        assert_eq!(high, one_way, "{path}: {out}");
        lane.git(&["reset", "-q", "--hard", "HEAD~1"]);
    }
}
