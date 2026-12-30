mod common;

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

struct Setup {
    dir: tempfile::TempDir,
}

fn removed(at: &str) -> Value {
    json!({"state": "OPEN", "mergeQueueEntry": null, "timelineItems":
        {"nodes": [{"createdAt": at, "reason": "failed_checks"}]}})
}

fn queued(position: i64, state: &str) -> Value {
    json!({"state": "OPEN", "mergeQueueEntry": {"position": position, "state": state},
        "timelineItems": {"nodes": [{}]}})
}

const LATER: &str = "2099-01-01T00:00:00Z";

impl Setup {
    fn new() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let s = Setup { dir };
        let d = s.dir.path().display();
        let gh = format!(
            "echo call >> {d}/calls\ncase \"$4\" in *'mergeQueue {{'*)\n\
             at=$(echo \"$4\" | sed -n 's/.*after: \"*\\([a-z0-9]*\\)\"*).*/\\1/p')\n\
             cat {d}/queue-$at.json || {{ echo 'gh: HTTP 502' >&2; exit 1; }}; exit;; esac\n{}",
            common::gh_views(&s.path("view"))
        );
        common::program(s.path("gh"), gh);
        common::program(s.path("herdr"), "exit 1");
        s.ok(&["migrate"]);
        s.ok(&["work", "create", "--title=t", "--repo=o/r"]);
        s.ok(&["work", "claim", "1"]);
        s.hand_off();
        s.ok(&["work", "ready", "1", "--yes"]);
        s
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn text(&self, args: &[&str]) -> String {
        let who = if args.contains(&"ready") {
            "owner"
        } else {
            "lane"
        };
        let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
            .arg("--db")
            .arg(self.path("ledger.db"))
            .args(args)
            .envs([("DAISY_AGENT", who), ("DAISY_SESSION", who)])
            .env("PATH", common::bare_path(self.dir.path()))
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn ok(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.text(args)).unwrap()
    }

    fn hand_off(&self) {
        let handoff = json!({"summary": "s", "status": "review", "pull_request": "o/r#9",
            "commit": "a".repeat(40), "next_action": "needs you: review and merge o/r#9"});
        std::fs::write(self.path("handoff"), handoff.to_string()).unwrap();
        let file = self.path("handoff").display().to_string();
        self.ok(&["work", "handoff", "1", &file]);
    }

    fn pr(&self, view: Option<Value>) {
        let _ = std::fs::remove_file(self.path("ledger.db.github-read"));
        let _ = std::fs::remove_file(self.path("view-9.json"));
        if let Some(view) = view {
            std::fs::write(self.path("view-9.json"), view.to_string()).unwrap();
        }
    }

    fn inbox(&self) -> Vec<[String; 3]> {
        let mut rows = self.ok(&["inbox", "--json"])["data"]["items"].take();
        let rows = rows.as_array_mut().unwrap();
        rows.retain(|r| r["group"] != "repo");
        let text = |r: &Value, k: &str| r[k].as_str().unwrap().to_string();
        let row = |r: &Value| ["group", "state", "why"].map(|k| text(r, k));
        rows.iter().map(row).collect()
    }

    fn live(&self) -> [Value; 2] {
        let mut rows = self.ok(&["lanes", "--live"])["data"]["items"].take();
        ["lane", "why"].map(|k| rows[0][k].take())
    }

    fn queue(&self, cursor: &str, queue: Value) {
        let page = json!({"data": {"p": {"mergeQueue": queue}}});
        std::fs::write(self.path(&format!("queue-{cursor}.json")), page.to_string()).unwrap();
    }

    fn calls(&self) -> usize {
        let calls = std::fs::read_to_string(self.path("calls")).unwrap_or_default();
        calls.lines().count()
    }
}

fn entry(position: i64, own: bool) -> Value {
    json!({"position": position, "state": "QUEUED", "enqueuedAt": "2026-01-01T00:00:00Z",
        "pullRequest": {"number": position + 7, "title": "a\nb", "viewerDidAuthor": own,
            "author": {"login": "ann"}}})
}

fn page(entries: Vec<Value>, total: usize, next: Option<&str>) -> Value {
    json!({"entries": {"totalCount": total, "nodes": entries,
        "pageInfo": {"hasNextPage": next.is_some(), "endCursor": next}}})
}

#[test]
fn a_lane_in_the_queue_says_its_position_and_one_thrown_out_the_reason() {
    let s = Setup::new();
    let ready = ["ready", "ready", "o/r#9"];
    s.pr(Some(queued(2, "AWAITING_CHECKS")));
    let why = "position 2 in the merge queue, checks running";
    assert_eq!(s.inbox(), [["ready", "merging", why]]);
    assert_eq!(s.live(), ["merging", why]);

    s.pr(Some(removed(LATER)));
    let why = "thrown out of the merge queue: failed checks";
    assert_eq!(s.inbox(), [["blocked", "needs you", why]]);
    assert_eq!(s.live(), ["needs you", why]);

    s.pr(Some(queued(1, "MERGEABLE")));
    let why = "position 1 in the merge queue, about to merge";
    assert_eq!(s.inbox(), [["ready", "merging", why]]);

    let mut merged = removed(LATER);
    merged["state"] = json!("MERGED");
    s.pr(Some(merged));
    assert_eq!(s.inbox(), [ready]);

    s.pr(Some(removed("2020-01-01T00:00:00Z")));
    assert_eq!(s.inbox(), [ready], "handed off again since");
}

#[test]
fn a_failed_read_leaves_the_lane_ready_and_is_said() {
    let s = Setup::new();
    s.pr(None);
    let rows = s.inbox();
    assert_eq!(rows[0], ["ready", "ready", "o/r#9"]);
    assert_eq!(rows[1][..2], ["queue", "not read"]);
    assert!(rows[1][2].contains("Could not resolve"), "{rows:?}");
    let shown = s.text(&["lanes", "--merge-queue"]);
    assert!(shown.starts_with("not read  o/r  "), "{shown}");
    assert!(shown.contains("HTTP 502"), "{shown}");
}

#[test]
fn a_thrown_out_lane_that_is_not_ready_is_shown_too() {
    let s = Setup::new();
    s.ok(&["work", "ready", "1", "--no", "--reason", "r"]);
    s.pr(Some(removed(LATER)));
    let rows = s.inbox();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0][2].starts_with("thrown out"), "{rows:?}");
}

#[test]
fn a_queued_lane_that_is_not_ready_waits_for_the_queue_and_not_for_the_owner() {
    let s = Setup::new();
    s.ok(&["work", "ready", "1", "--no", "--reason", "r"]);
    s.pr(Some(queued(2, "QUEUED")));
    let why = "position 2 in the merge queue, waiting";
    assert_eq!(s.inbox(), [["ready", "merging", why]]);
    let row = s.ok(&["inbox", "--json"])["data"]["items"][0].take();
    assert!(row["card"]["problem"].is_string(), "{row}");
}

#[test]
fn the_queue_of_a_repo_is_shown_in_order_and_read_once() {
    let s = Setup::new();
    s.queue(
        "null",
        page(vec![entry(1, false), entry(2, false)], 3, Some("c1")),
    );
    s.queue("c1", page(vec![entry(3, true)], 3, None));
    let shown = s.text(&["lanes", "--merge-queue"]);
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(lines[0], "o/r  3 in the merge queue");
    assert!(
        lines[1].starts_with("  1  #8  a b  ann  waiting  "),
        "{shown}"
    );
    assert!(
        lines[2].starts_with("* 2  #9  a b  ann  waiting  "),
        "its lane: {shown}"
    );
    assert!(
        lines[3].starts_with("* 3  #10  a b  ann  waiting  "),
        "{shown}"
    );
    assert_eq!(lines.len(), 4, "{shown}");
    assert_eq!(s.calls(), 2);

    let json = s.ok(&["lanes", "--merge-queue", "--repo=O/R", "--format=json"]);
    assert_eq!(s.calls(), 2, "shared");
    let own = json["data"]["items"].as_array().unwrap().iter();
    let own: Vec<_> = own
        .map(|r| json!([r["number"], r["own"], r["work_id"]]))
        .collect();
    assert_eq!(
        json!(own),
        json!([[8, false, null], [9, true, 1], [10, true, null]])
    );
}

#[test]
fn a_queue_past_the_last_page_read_says_what_is_cut() {
    let s = Setup::new();
    for cursor in ["null", "c1"] {
        s.queue(cursor, page(vec![entry(1, false)], 600, Some("c1")));
    }
    let shown = s.text(&["lanes", "--merge-queue"]);
    assert!(
        shown.ends_with("only the first 5 of 600 were read\n"),
        "{shown}"
    );
    assert_eq!(s.calls(), 5);
}

#[test]
fn a_repo_without_a_merge_queue_shows_nothing_and_an_empty_one_is_said() {
    let s = Setup::new();
    s.queue("null", Value::Null);
    let shown = s.text(&["lanes", "--merge-queue"]);
    assert_eq!(shown, "no merge queue in these repos\n");
    s.pr(None);
    s.queue("null", page(vec![], 0, None));
    let shown = s.text(&["lanes", "--merge-queue"]);
    assert_eq!(shown, "o/r  0 in the merge queue\n");
}
