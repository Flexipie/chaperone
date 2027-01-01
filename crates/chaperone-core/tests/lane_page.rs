//! The lane page's data (#111): `lane_page` (the newest handoff, gates
//! required vs passed), the lane's step, and `git::changed_files`, `head` and `commit_files`
//! on a temp repo.

mod common;

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::git::{changed_files, commit_files, git_bin, head};
use chaperone_core::ledger::{EventKind, Evidence, Ledger, Mutation};
use chaperone_core::pipeline::Phase;
use chaperone_core::stats::Cohort;
use chaperone_core::work::{
    Brief, ClaimInput, CreateInput, HandoffInput, UpdateInput, Words, now_line,
};
use common::actor;
use serde_json::{Value, json};

const OLD: &str = "2026-01-01T00:00:00.000Z";
const PRE: &str = "2025-12-31T00:00:00.000Z";

/// A claimed lane on `repo` holding PR `<repo>#<id>`, created at `created`
/// and claimed at `at` (None: now).
fn lane(ledger: &Ledger, repo: &str, created: Option<&str>, at: Option<&str>) -> i64 {
    let a = actor("1");
    let input = CreateInput {
        title: "t".into(),
        repo: Some(repo.into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let id = ledger
        .work_create(&a, &input, created, false)
        .unwrap()
        .unwrap()
        .id;
    let claim = ClaimInput {
        branch: Some(format!("b{id}")),
        ..ClaimInput::default()
    };
    let item = ledger
        .work_claim(&a, id, &claim, at, false)
        .unwrap()
        .unwrap();
    let update = UpdateInput {
        pr_ref: Some(format!("{repo}#{id}")),
        ..UpdateInput::default()
    };
    ledger
        .work_update(&a, id, &update, Some(&item.updated_at), None, false)
        .unwrap()
        .unwrap();
    id
}

#[test]
fn lane_page_reads_handoff_and_gates() {
    let (_dir, _, ledger) = common::ledger();
    let id = lane(&ledger, "o/r", Some(PRE), Some(OLD));
    ledger
        .work_claim(&actor("1"), id, &ClaimInput::default(), None, false)
        .unwrap()
        .unwrap();
    // Two handoffs: the page (and merge's done handoff) takes the newest.
    for (summary, commit) in [("first", "1234abc"), ("built", "abc1234")] {
        let handoff = HandoffInput {
            summary: summary.into(),
            commit: Some(commit.into()),
            ..HandoffInput::default()
        };
        ledger
            .work_handoff(&actor("1"), id, &handoff, None, None, false)
            .unwrap()
            .unwrap();
    }

    let page = ledger.lane_page(id).unwrap();
    let newest = page.handoff.unwrap().handoff;
    assert_eq!(newest.summary, "built");
    assert!(page.merged.is_none());

    let gates = page.gates.unwrap();
    assert_eq!(gates.to, Phase::Ready);
    assert_eq!(gates.head.as_deref(), Some("abc1234"));
    let passed: Vec<(&str, bool)> = gates
        .gates
        .iter()
        .map(|g| (g.gate.as_str(), g.passed))
        .collect();
    assert_eq!(
        passed,
        [
            ("stamp_ok", true),
            ("no_uncounted_files", false),
            ("review_complete", false),
            ("fixed_or_spent", false),
            ("no_open_risks", false),
            ("second_review", false),
            ("smoke_or_no_code", false),
            ("tests_or_no_code", false),
            ("yes_or_spent", false),
            ("verdict_on_head", false),
            ("pr_review_labelled", true),
            ("wording_settled", true),
            ("captures_or_no_ui", false),
        ]
    );

    // An unknown lane: no handoff, no gates (never "0 of 0 passed").
    let none = ledger.lane_page(99).unwrap();
    assert!(none.handoff.is_none() && none.gates.is_none());
}

/// One event `kind` with `payload` on lane `id`, as session `session`.
fn event(ledger: &Ledger, session: &str, id: i64, at: &str, kind: EventKind, payload: Value) {
    let event = Mutation::Event {
        kind,
        lane_id: Some(id),
        spec_id: None,
        payload: serde_json::from_value(payload).unwrap(),
    };
    common::committed(ledger.apply(&actor(session), None, at, event).unwrap());
}

/// The step, the review round and the last activity follow what was
/// recorded, whatever `next_action` says; an orchestrator's nudge is no
/// activity; a second PR after a merge starts over.
#[test]
fn the_step_is_what_the_ledger_recorded() {
    let (dir, path, ledger) = common::ledger();
    let id = lane(&ledger, "o/r", Some(PRE), Some(OLD));
    let store = Evidence::beside(&path);
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    let check = |minute: u32, fields: Value| {
        let mut p = json!({"check": "review", "outcome": "ran", "head_sha": "abc1234",
            "producer": harness, "complete": true, "findings": []});
        p.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let at = format!("2027-01-01T00:{minute:02}:00.000Z");
        event(&ledger, "1", id, &at, EventKind::CheckFinished, p);
    };
    let now = "2027-01-01T05:30:00.000Z";
    let step = || {
        let p = ledger.lane_story(&id.to_string(), now, &store);
        let p = p.unwrap().unwrap().progress;
        (&*p.step.leak(), p.review_round, p.last_activity_at)
    };
    let at = |minute: u32| format!("2027-01-01T00:{minute:02}:00.000Z");

    assert_eq!((step().0, step().1), ("claimed", None));
    check(1, json!({"check": "plan_check"}));
    event(
        &ledger,
        "2",
        id,
        &at(9),
        EventKind::AttentionRecorded,
        json!({"type": "nudged", "by": "orchestrator"}),
    );
    assert_eq!(step(), ("building", None, at(1)));
    check(2, json!({"check": "size_waiver"}));
    assert_eq!(step().0, "building");
    check(2, json!({"check": "fits"}));
    assert_eq!(step().0, "building");
    check(3, json!({"check": "smoke"}));
    assert_eq!(step(), ("checking", None, at(3)));
    check(4, json!({"complete": false}));
    assert_eq!(step().0, "checking");
    check(5, json!({}));
    check(6, json!({"carried_from": 1}));
    assert_eq!(step(), ("in review", Some(1), at(6)));
    check(7, json!({}));
    assert_eq!(step().1, Some(2));

    let sha = "a".repeat(40);
    let merged = json!({"pr": format!("O/r#{id}"), "merge_sha": sha, "head_sha": sha,
        "merged_at": at(8)});
    event(&ledger, "2", id, &at(8), EventKind::PrMerged, merged);
    assert_eq!(step(), ("merged", Some(2), at(7)));
    let second = json!({"changed": {"pr_ref":
        {"from": format!("o/r#{id}"), "to": "o/r#77"}}});
    event(&ledger, "1", id, &at(10), EventKind::LaneUpdated, second);
    assert_eq!(step(), ("claimed", None, at(10)));
    let row = ledger.lanes(now, false, Some("O/R")).unwrap().remove(0);
    assert_eq!(row.progress.step, "claimed");
    assert_eq!(row.progress.quiet_h, 5);
    drop(dir);
}

/// A takeover, a reopen and a second claim leave the start at the first claim, for the list, the
/// page and `stats`; the page has when each happened.
#[test]
fn a_lane_keeps_its_first_start() {
    let (_dir, path, ledger) = common::ledger();
    let id = lane(&ledger, "o/r", Some(PRE), Some(OLD));
    let at = |hour: u32| format!("2027-01-01T{hour:02}:00:00.000Z");
    let take = ClaimInput {
        takeover: true,
        ..ClaimInput::default()
    };
    let queued = UpdateInput {
        status: Some("queued".into()),
        ..UpdateInput::default()
    };
    let two = actor("2");
    let taken = ledger.work_claim(&two, id, &take, Some(&at(1)), false);
    taken.unwrap().unwrap();
    let done = UpdateInput {
        status: Some("cancelled".into()),
        ..UpdateInput::default()
    };
    for (update, hour) in [(&done, 2), (&queued, 3)] {
        let updated = ledger.work_update(&two, id, update, None, Some(&at(hour)), false);
        updated.unwrap().unwrap();
    }
    let again = ledger.work_claim(&actor("3"), id, &ClaimInput::default(), Some(&at(4)), false);
    assert_eq!(again.unwrap().unwrap().claimed_at, Some(at(4)));

    let row = ledger.lanes(&at(5), false, None).unwrap().remove(0);
    assert_eq!(row.started_at.as_deref(), Some(OLD));
    let story = ledger.lane_story(&id.to_string(), &at(5), &Evidence::beside(&path));
    let story = story.unwrap().unwrap();
    assert_eq!(story.started_at.as_deref(), Some(OLD));
    assert_eq!(
        (story.taken_over_at, story.reopened_at),
        (Some(at(1)), Some(at(3)))
    );
    let stats = ledger.stats(&Cohort::Work(vec![id]), false);
    assert_eq!(stats.unwrap().unwrap()["lanes"][0]["claimed_at"], OLD);
}

/// The owner's approval is of one PR at one commit.
#[test]
fn an_approval_lets_the_orchestrator_merge_that_commit_only() {
    let (_dir, _, ledger) = common::ledger();
    let id = lane(&ledger, "o/r", Some(PRE), Some(OLD));
    let (pr, sha) = (format!("o/r#{id}"), "a".repeat(40));
    let by = |pr: &str, head: &str| ledger.who_merges(id, Some(pr), head).unwrap().by;
    assert_eq!(by(&pr, &sha), "owner");
    let approval = json!({"pr": pr, "head_sha": sha});
    event(&ledger, "2", id, OLD, EventKind::MergeApproved, approval);
    assert_eq!(by(&pr, &sha), "orchestrator");
    assert_eq!(by(&pr, &"b".repeat(40)), "owner");
    assert_eq!(by("o/r#77", &sha), "owner");
}

fn rev_parse(dir: &Path, rev: &str) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", rev])
        .output()
        .unwrap();
    assert!(out.status.success(), "git rev-parse {rev}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// Committed, uncommitted and untracked files against the merge base,
/// each with its +/-; a binary or untracked file has no counts.
#[test]
fn changed_files_against_the_merge_base() {
    let dir = tempfile::tempdir().unwrap();
    let wt = dir.path();
    git(wt, &["init", "-q", "-b", "main"]);
    std::fs::write(wt.join("a.rs"), "1\n2\n3\n").unwrap();
    std::fs::write(wt.join("gone.md"), "x\n").unwrap();
    git(wt, &["add", "."]);
    git(wt, &["commit", "-qm", "base"]);
    let base = rev_parse(wt, "HEAD");
    std::fs::write(wt.join("a.rs"), "1\nnew\n3\n4\n").unwrap();
    git(wt, &["rm", "-q", "gone.md"]);
    git(wt, &["add", "."]);
    git(wt, &["commit", "-qm", "lane"]);
    std::fs::write(wt.join("a.rs"), "1\nnew\n3\n4\n5\n").unwrap();
    std::fs::write(wt.join("new.rs"), "a\nb").unwrap();
    std::fs::write(wt.join("blob.bin"), [0u8, 1, 2]).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let (got_base, files) = changed_files(
        &git_bin(deadline),
        wt,
        Some(base.as_str()),
        deadline,
        1 << 20,
    )
    .unwrap();
    assert_eq!(got_base, base);
    let rows: Vec<String> = files
        .iter()
        .map(|f| {
            let n = |c: Option<u64>| c.map_or("-".into(), |c| c.to_string());
            let tracked = if f.untracked { "untracked" } else { "tracked" };
            format!("{} +{} -{} {tracked}", f.path, n(f.added), n(f.removed))
        })
        .collect();
    assert_eq!(
        rows,
        [
            "a.rs +3 -1 tracked",
            "gone.md +0 -1 tracked",
            "blob.bin +- -- untracked",
            "new.rs +- -- untracked",
        ]
    );
}

/// `head` is the worktree's commit; `commit_files` counts that commit
/// against the merge base, without main's later commit, the uncommitted
/// line or the untracked file.
#[test]
fn commit_files_are_the_commits_own() {
    let dir = tempfile::tempdir().unwrap();
    let wt = dir.path();
    git(wt, &["init", "-q", "-b", "main"]);
    std::fs::write(wt.join("a.rs"), "1\n2\n3\n").unwrap();
    git(wt, &["add", "."]);
    git(wt, &["commit", "-qm", "base"]);
    git(wt, &["switch", "-qc", "lane"]);
    std::fs::write(wt.join("a.rs"), "1\nnew\n3\n4\n").unwrap();
    git(wt, &["commit", "-qam", "lane"]);
    let lane_head = rev_parse(wt, "HEAD");
    // Main moves on after the lane branched.
    git(wt, &["switch", "-q", "main"]);
    std::fs::write(wt.join("main.rs"), "m\n").unwrap();
    git(wt, &["add", "."]);
    git(wt, &["commit", "-qm", "main moves"]);
    let main = rev_parse(wt, "HEAD");
    git(wt, &["switch", "-q", "lane"]);
    std::fs::write(wt.join("a.rs"), "uncommitted\n").unwrap();
    std::fs::write(wt.join("new.rs"), "a\n").unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let bin = git_bin(deadline);
    let at = head(&bin, wt, deadline).unwrap();
    assert_eq!(at, lane_head);
    let (base, files) = commit_files(&bin, wt, Some(&main), &at, deadline, 1 << 20).unwrap();
    assert_eq!(base, main);
    let rows: Vec<_> = files
        .iter()
        .map(|f| (f.path.as_str(), f.added, f.removed, f.untracked))
        .collect();
    assert_eq!(rows, [("a.rs", Some(2), Some(1), false)]);

    // A repository with no commit has no head.
    let empty = tempfile::tempdir().unwrap();
    git(empty.path(), &["init", "-q", "-b", "main"]);
    let e = head(&bin, empty.path(), deadline).unwrap_err();
    assert!(e.starts_with("git rev-parse:"), "{e}");
}

#[test]
fn words_of_before_a_reopen_are_not_the_lanes() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open_and_migrate(&dir.path().join("l.db")).unwrap();
    let (a, id) = (actor("1"), lane(&ledger, "o/r", None, None));
    let say = |summary: &str| {
        let words = Words {
            summary: summary.into(),
            brief: Brief {
                goal: "g".into(),
                merge_case: "m".into(),
                problem: "p".into(),
                solution: "s".into(),
                ..Brief::default()
            },
            commit: None,
        };
        ledger.work_words(&a, id, &words, false).unwrap().unwrap();
    };
    let said = || ledger.lane_words(id).unwrap().map(|w| w.summary);
    say("old");
    assert_eq!(said().as_deref(), Some("old"));
    let cancelled = ledger.work_cancel(&a, id, None, None, None, false);
    cancelled.unwrap().unwrap();
    let reopen = UpdateInput {
        status: Some("queued".into()),
        ..UpdateInput::default()
    };
    let reopened = ledger.work_update(&a, id, &reopen, None, None, false);
    reopened.unwrap().unwrap();
    assert_eq!(said(), None);
    say("new");
    assert_eq!(said().as_deref(), Some("new"));
}

#[test]
fn a_rerun_of_a_lost_job_counts_on_its_head_and_leaves_updated_at() {
    let (_dir, _, ledger) = common::ledger();
    let id = lane(&ledger, "o/r", Some(PRE), Some(OLD));
    let updated = || {
        let item = ledger.work_get(id, &ledger.now().unwrap());
        item.unwrap().unwrap().updated_at
    };
    let at = updated();
    std::thread::sleep(Duration::from_millis(2));
    for from in [None, Some(1)] {
        let sent = ledger.rerun_lost(&actor("1"), id, "aaaaaaa", from, "mac");
        sent.unwrap().unwrap();
    }
    ledger.rebuild().unwrap();
    assert_eq!(updated(), at);
    assert_eq!(ledger.lost_reruns(id, "aaaaaaa").unwrap(), (2, 0));
    assert_eq!(ledger.lost_reruns(id, "bbbbbbb").unwrap(), (0, 0));
}

#[test]
fn what_a_lane_does_now_is_one_plain_line() {
    let (_dir, _, ledger) = common::ledger();
    let id = lane(&ledger, "o/r", Some(PRE), Some(OLD));
    let mut row = ledger.lanes(OLD, false, None).unwrap().remove(0);
    let mut asks = ledger.open_questions(None).unwrap();
    row.progress.idle_mins = 0;
    let steps = [
        ("queued", "waits in the queue for its turn"),
        ("claimed", "reads its issue and plans the change"),
        ("building", "builds the change"),
        ("checking", "tests the change"),
        ("in review", "goes through review, round 2"),
        ("waiting for CI", "waits for the checks on GitHub"),
        ("ready", "is handed off and waits for its merge"),
        ("merged", "is merged"),
        ("done", "is finished"),
        ("cancelled", "is cancelled"),
    ];
    row.progress.review_round = Some(2);
    for (step, want) in steps {
        row.progress.step = step.into();
        assert_eq!(now_line(&row.item, &row.progress, &asks), want);
    }
    row.progress.step = "building".into();
    row.progress.idle_mins = 45;
    let now = now_line(&row.item, &row.progress, &asks);
    assert_eq!(now, "builds the change; it recorded nothing for 45 minutes");
    row.progress.running_check = Some("verify".into());
    let now = now_line(&row.item, &row.progress, &asks);
    assert_eq!(now, "checks its change (`verify` is running)");
    row.progress.running_check = None;
    let asked = json!({"type": "asked", "by": "owner", "note": "Cut it?",
        "reason": "question.scope"});
    event(&ledger, "1", id, OLD, EventKind::AttentionRecorded, asked);
    asks = ledger.open_questions(None).unwrap();
    let now = now_line(&row.item, &row.progress, &asks);
    let want = format!(
        "builds the change; question {} waits for the owner",
        asks[0].id
    );
    assert_eq!(now, want);
    row.item.status = "blocked".into();
    row.item.blocker = Some("no\naccess".into());
    let now = now_line(&row.item, &row.progress, &[]);
    assert_eq!(now, "blocked: no access");
}
