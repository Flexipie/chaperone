mod common;

use chaperone_core::card::Card;
use chaperone_core::decide::Decide;
use chaperone_core::ledger::{EventKind, Evidence, Ledger, Mutation, Refusal};
use chaperone_core::queue::{QueueAdd, SourceText};
use chaperone_core::why::{self, Cause};
use chaperone_core::work::{
    Brief, ClaimInput, CreateInput, HandoffInput, Mark, MergePage, Point, Words,
};
use common::actor;
use serde_json::{Value, json};

const NOW: &str = "2027-01-01T05:30:00.000Z";

struct Lane {
    dir: tempfile::TempDir,
    ledger: Ledger,
    id: i64,
}

impl Lane {
    fn new(head: &str) -> Lane {
        Lane::of(head, None, None)
    }

    fn of(head: &str, text: Option<Value>, cause: Option<Cause>) -> Lane {
        let (dir, _, ledger) = common::ledger();
        if cause.is_some() {
            let add = QueueAdd {
                key: "o/r#7".into(),
                cause,
                ..QueueAdd::default()
            };
            let added = ledger.queue_add(&actor("bot"), &add, false);
            added.unwrap().unwrap();
        }
        let input = CreateInput {
            title: "t".into(),
            source: Some("github".into()),
            source_id: Some("o/r#7".into()),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        let created = ledger.work_create(&actor("1"), &input, None, false);
        let id = created.unwrap().unwrap().id;
        let claim = ClaimInput {
            source_text: text,
            ..ClaimInput::default()
        };
        let claimed = ledger.work_claim(&actor("1"), id, &claim, None, false);
        claimed.unwrap().unwrap();
        let handoff = HandoffInput {
            summary: "built".into(),
            commit: Some(head.into()),
            ..HandoffInput::default()
        };
        ledger
            .work_handoff(&actor("1"), id, &handoff, None, None, false)
            .unwrap()
            .unwrap();
        Lane { dir, ledger, id }
    }

    fn check(&self, check: &str, head: &str, fields: Value) {
        let mut p = json!({"check": check, "outcome": "ran", "head_sha": head,
            "producer": {"kind": "harness", "bin": "chaperone", "version": "0"}});
        let fields = fields.as_object().unwrap().clone();
        p.as_object_mut().unwrap().extend(fields);
        let event = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(self.id),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        };
        let at = self.ledger.now().unwrap();
        common::committed(self.ledger.apply(&actor("1"), None, &at, event).unwrap());
    }

    fn page(&self) -> MergePage {
        let store = Evidence::beside(&self.dir.path().join("ledger.db"));
        let story = self.ledger.lane_story(&self.id.to_string(), NOW, &store);
        story.unwrap().unwrap().merge_page.unwrap()
    }
}

fn rows<'a>(page: &'a MergePage, name: &str) -> &'a [Point] {
    &page.sections.iter().find(|s| s.name == name).unwrap().rows
}

fn says(page: &MergePage, name: &str, mark: Mark, text: &str) {
    let rows = rows(page, name);
    let found = rows.iter().any(|r| r.mark == mark && r.text.contains(text));
    assert!(found, "no {mark:?} {text:?} in {name}: {rows:?}");
}

#[test]
fn a_lane_with_nothing_recorded_says_so_in_every_part() {
    let page = Lane::new("abc1234").page();
    let names: Vec<_> = page.sections.iter().map(|s| &*s.name).collect();
    let order = [
        "In short",
        "Why this exists",
        "What changes",
        "Done when",
        "Review",
        "Findings",
        "Comments and docs",
        "Tests",
        "Required reviews",
        "CI",
        "Comments from people",
        "Other open PRs",
        "Deploy order",
        "Check by hand",
    ];
    assert_eq!(names, order);
    for name in &order[1..13] {
        let rows = rows(&page, name);
        assert!(rows.iter().any(|r| r.mark == Mark::Unchecked), "{name}");
        assert!(rows.iter().all(|r| r.mark != Mark::Ok), "{name}: {rows:?}");
    }
    assert_eq!(page.merges.by, "owner");
    assert!(page.merges.why.contains("no tier measured"));
}

#[test]
fn the_page_starts_with_the_newest_text_and_what_is_wrong_with_it() {
    let (first, head) = ("a".repeat(40), "b".repeat(40));
    let text = |changes: &str| {
        json!({"text": {"changes": changes, "risks": "r", "look_at": "l", "merge": "no",
            "why": "w"}})
    };
    let failed = json!({"outcome": "skipped", "reason": "no_answer", "error": "it was down"});
    let lane = Lane::new(&head);
    let first_row = |name: &str| rows(&lane.page(), name)[0].text.clone();
    assert!(first_row("What changes").starts_with("no plain-words text yet"));

    lane.check("explain", &head, failed.clone());
    let gone = "the plain-words text is not there: it was down; `chaperone explain 1`";
    says(&lane.page(), "What changes", Mark::Unchecked, gone);

    lane.check("explain", &first, text("old words"));
    let page = lane.page();
    assert_eq!(page.sections[2].name, "What changes");
    let about = "this text is about aaaaaaa, not bbbbbbb";
    assert!(rows(&page, "What changes")[0].text.starts_with(about));
    says(&page, "What changes", Mark::Note, "old words");

    lane.check("explain", &head, text("new words"));
    let said: Vec<_> = rows(&lane.page(), "What changes")
        .iter()
        .take(4)
        .map(|r| (r.mark, r.text.clone()))
        .collect();
    let want = [
        "new words",
        "could go wrong: r",
        "worth a second look: l",
        "merge it: no. w",
    ];
    assert_eq!(said, want.map(|t| (Mark::Note, t.to_string())));

    lane.check("explain", &head, failed);
    let page = lane.page();
    let again = "writing the plain-words text again failed: it was down";
    assert!(rows(&page, "What changes")[0].text.starts_with(again));
    says(&page, "What changes", Mark::Note, "new words");

    lane.check("explain", &head, text("new words"));
    let no_commit = HandoffInput {
        summary: "a question".into(),
        ..HandoffInput::default()
    };
    let handed = (lane.ledger).work_handoff(&actor("1"), 1, &no_commit, None, None, false);
    handed.unwrap().unwrap();
    let about = "this text is about bbbbbbb; the newest handoff names no commit";
    assert_eq!(first_row("What changes"), about);
}

#[test]
fn a_review_counts_only_for_the_commit_it_read() {
    let (first, head) = ("a".repeat(40), "b".repeat(40));
    let lane = Lane::new(&head[..9]);
    let lenses = json!([{"lens": "lean", "ran": true}, {"lens": "security", "ran": true}]);
    let review = json!({"complete": true, "lenses": lenses, "findings": []});
    lane.check("review", &first, review.clone());
    lane.check(
        "diff",
        &first,
        json!({"required_reviews": ["security", "privacy"], "test_changes": 0}),
    );
    let mut carried = review;
    carried["carried_by"] = json!("after_review");
    carried["carried_from"] = json!(1);
    lane.check("review", &head, carried.clone());
    lane.check(
        "diff",
        &head,
        json!({"required_reviews": ["security", "privacy"]}),
    );
    let page = lane.page();
    assert_eq!(page.head.as_deref(), Some(&*head));
    says(
        &page,
        "Review",
        Mark::Unchecked,
        "read aaaaaaa; the commits after it were not",
    );
    says(
        &page,
        "Required reviews",
        Mark::Unchecked,
        "security: read aaaaaaa, not the commits",
    );
    says(&page, "Required reviews", Mark::Bad, "privacy: did not run");
    says(
        &page,
        "Tests",
        Mark::Unchecked,
        "but did not read this commit",
    );

    carried["carried_by"] = json!("patch_id");
    lane.check("review", &head, carried);
    let page = lane.page();
    says(&page, "Review", Mark::Ok, "the review read bbbbbbb");
    says(
        &page,
        "Required reviews",
        Mark::Ok,
        "security: read this commit",
    );
}

#[test]
fn a_page_opens_when_what_the_smoke_printed_is_gone() {
    let head = "a".repeat(40);
    let lane = Lane::new(&head);
    let cases = json!([{"id": "empty", "how": "run"}]);
    lane.check("plan_check", &head, json!({"cases": cases}));
    lane.check(
        "smoke",
        &head,
        json!({"result": "pass", "evidence_ref": "0".repeat(64)}),
    );
    let page = lane.page();
    says(
        &page,
        "Done when",
        Mark::Ok,
        "the smoke passed on this commit",
    );
    says(
        &page,
        "Done when",
        Mark::Bad,
        "what the smoke showed cannot be read",
    );
}

#[test]
fn a_size_past_the_cap_is_a_line_and_at_the_cap_none() {
    let head = "a".repeat(40);
    let lane = Lane::new(&head);
    lane.check("diff", &head, json!({"code_lines": 400}));
    let sized = |page: &MergePage| {
        let mut rows = rows(page, "What changes").iter();
        rows.any(|r| r.text.starts_with("size: "))
    };
    assert!(!sized(&lane.page()));
    lane.check("diff", &head, json!({"code_lines": 401}));
    let size = "size: 401 code lines added, over the cap of 400";
    says(&lane.page(), "What changes", Mark::Note, size);
}

#[test]
fn comments_and_docs_are_checked_only_as_far_as_the_check_read() {
    let (first, head) = ("a".repeat(40), "b".repeat(40));
    let lane = Lane::new(&head);
    lane.check("tidy", &first, json!({"items": [], "sessions": []}));
    let page = lane.page();
    let at = "checked at aaaaaaa, not the commits after it";
    says(&page, "Comments and docs", Mark::Unchecked, at);
    let marks = rows(&page, "Comments and docs").iter().map(|r| r.mark);
    assert!(marks.into_iter().all(|m| m != Mark::Ok));

    let cut = json!({"open": [], "diff_cut": true});
    lane.check("tidy", &head, cut);
    let page = lane.page();
    says(
        &page,
        "Comments and docs",
        Mark::Unchecked,
        "its end was not checked",
    );
    let kept = json!({"kind": "cut", "path": "a.rs", "line": 1, "end": 1, "text": "", "why": "w",
        "was": "// a", "kept": "a vendor rule"});
    let stood = json!({"open": [], "kept": [kept], "fixed": 2, "unread": ["a.rs:9"]});
    lane.check("tidy", &head, stood);
    let page = lane.page();
    for (mark, text) in [
        (Mark::Ok, "2 fixed"),
        (Mark::Note, "kept: cut a.rs:1: a vendor rule"),
        (Mark::Unchecked, "for you to read: a.rs:9"),
    ] {
        says(&page, "Comments and docs", mark, text);
    }
    lane.check("tidy", &head, json!({"open": []}));
    says(
        &lane.page(),
        "Comments and docs",
        Mark::Ok,
        "nothing to fix",
    );
}

#[test]
fn tests_left_to_ci_are_unchecked_until_ci_passed_them() {
    let (before, head) = ("a".repeat(40), "b".repeat(40));
    let lane = Lane::new(&head);
    lane.check("tests", &before, json!({"result": "fail"}));
    let left = json!({"tests_left_to_ci": {"from": before, "jobs": ["test"]}});
    lane.check("diff", &head, left);
    let no_run = "ran no tests on this commit";
    says(&lane.page(), "Tests", Mark::Unchecked, no_run);
    lane.check("tests", &before, json!({"result": "pass"}));
    says(&lane.page(), "Tests", Mark::Unchecked, "left to CI");
    let ci = json!({"result": "pass", "ci": {"pr": "o/r#7", "jobs": ["test"]}});
    lane.check("tests", &head, ci);
    says(&lane.page(), "Tests", Mark::Ok, "the tests passed in CI");
}

#[test]
fn a_suite_the_machine_could_not_run_is_unchecked() {
    let (before, head) = ("a".repeat(40), "b".repeat(40));
    let lane = Lane::new(&head);
    let passed = "the tests passed; no code changed since";
    let named = |page: &MergePage| {
        let rows = rows(page, "Tests").iter();
        rows.filter(|r| r.text.starts_with("not run")).count()
    };
    let carried = json!({"tests_carried_from": before});
    lane.check("diff", &head, carried);
    lane.check("tests", &before, json!({"result": "pass"}));
    says(&lane.page(), "Tests", Mark::Ok, passed);
    assert_eq!(named(&lane.page()), 0);

    let not_run = json!([{"name": "mac", "why": "needs macos, this machine is linux"}]);
    let part = json!({"result": "pass", "not_run": not_run});
    lane.check("tests", &before, part.clone());
    let row = "not run, mac (tests): needs macos, this machine is linux";
    says(&lane.page(), "Tests", Mark::Unchecked, row);
    lane.check("tests", &head, part);
    says(&lane.page(), "Tests", Mark::Unchecked, row);
    says(
        &lane.page(),
        "Tests",
        Mark::Ok,
        "this machine can run passed",
    );
    assert_eq!(named(&lane.page()), 1);
    let claim = json!({"producer": {"kind": "session"}, "run": {"argv": ["bash"], "exit": 0},
        "evidence_files": [{"path": "o", "sha256": ""}]});
    lane.check("smoke", &head, claim);
    let rows_of = |page: &MergePage| -> Vec<Point> {
        page.sections.iter().flat_map(|s| s.rows.clone()).collect()
    };
    let own = |rows: &[Point]| rows.iter().any(|r| r.text.contains("own smoke passed"));
    assert!(own(&rows_of(&lane.page())));
    let none = json!({"outcome": "skipped", "reason": "machine", "not_run": not_run});
    lane.check("smoke", &head, none);
    let page = lane.page();
    says(&page, "Tests", Mark::Unchecked, "not run, mac (smoke)");
    let rows = rows_of(&page);
    assert!(!own(&rows), "{rows:?}");
    let unchecked =
        |r: &Point| r.mark == Mark::Unchecked && r.text == "no smoke ran on this commit";
    assert!(rows.iter().any(unchecked), "{rows:?}");
}

#[test]
fn unreliable_tests_of_every_commit_are_named() {
    let (first, head) = ("a".repeat(40), "b".repeat(40));
    let lane = Lane::new(&head);
    lane.check("tests", &head, json!({"result": "pass", "unreliable": []}));
    let named = |page: &MergePage| {
        let rows = rows(page, "Tests").iter();
        rows.filter(|r| r.text.contains("unreliable")).count()
    };
    assert_eq!(named(&lane.page()), 0);
    let flaky = json!({"result": "pass", "unreliable": ["it::flaky"]});
    lane.check("tests", &first, flaky);
    let page = lane.page();
    says(&page, "Tests", Mark::Note, "itself: `it::flaky` on aaaaaaa");
    says(&page, "Tests", Mark::Ok, "the tests passed on this commit");
}

#[test]
fn a_check_recorded_on_a_short_sha_hides_nothing_on_the_whole_one() {
    let head = "a".repeat(40);
    let lane = Lane::new(&head[..7]);
    let verdict = json!({"decision": "yes", "why": "w", "proven": [], "not_proven": []});
    lane.check("merge_verdict", &head, verdict);
    lane.check("smoke", &head[..7], json!({}));
    let page = lane.page();
    assert_eq!(page.head.as_deref(), Some(&*head));
    says(&page, "Review", Mark::Ok, "merge: yes");
}

#[test]
fn a_cost_review_is_ok_only_for_the_commit_it_read() {
    let (first, head) = ("a".repeat(40), "b".repeat(40));
    let lane = Lane::new(&head);
    let part = "Required reviews";
    let costs = |page: &MergePage| {
        let all = rows(page, part).iter();
        all.filter(|r| r.text.contains("Convex cost")).count()
    };
    assert_eq!(costs(&lane.page()), 0);

    let row = json!({"function": "m:list", "path": "convex/m.ts", "line": 1, "before": "b",
        "after": "a", "result": "same", "numbers": "estimate"});
    let lens = json!({"lens": "convex", "ran": true,
        "cost": {"documents": [], "compared": [row]}});
    let review = |complete: bool| json!({"complete": complete, "lenses": [lens], "findings": []});
    lane.check("review", &first, review(true));
    let page = lane.page();
    let after = "no worse than before, 1 compared, the numbers are an estimate, at aaaaaaa; \
        the newest review is of another commit";
    says(&page, part, Mark::Unchecked, after);

    let carry = |lines: u64| {
        json!({"complete": true, "carried_from": 1, "carried_by": "after_review",
            "code_lines_after_review": lines, "lenses": [lens]})
    };
    lane.check("review", &head, carry(9));
    let page = lane.page();
    let code = "; some of the code was not read for cost";
    says(&page, part, Mark::Unchecked, code);
    let recheck = |complete: bool, findings: Value| json!({"complete": complete, "rechecked_from": 1, "lenses": [], "findings": findings});
    lane.check("review", &head, recheck(true, json!([])));
    says(&lane.page(), part, Mark::Unchecked, code);
    let mut since = review(true);
    since["reviewed_since"] = json!(head);
    lane.check("review", &head, since);
    says(&lane.page(), part, Mark::Unchecked, code);

    lane.check("review", &head, review(true));
    says(&lane.page(), part, Mark::Ok, "no worse than before");
    lane.check("review", &"c".repeat(40), recheck(true, json!([])));
    let page = lane.page();
    says(&page, part, Mark::Unchecked, "is of another commit");
    lane.check("review", &head, review(true));
    lane.check("review", &head, recheck(true, json!([])));
    says(&lane.page(), part, Mark::Ok, "its fix was rechecked");
    let worse = json!([{"finding_key": "recheck-1", "severity": "risk", "title": "t",
        "body": "b", "path": "convex/m.ts", "line": 1, "lens": "recheck"}]);
    lane.check("review", &head, recheck(true, worse));
    let page = lane.page();
    says(&page, part, Mark::Unchecked, "raised 1 that still block");
    lane.check("review", &head, recheck(false, json!([])));
    let page = lane.page();
    let failed = "the recheck of its fix did not complete";
    says(&page, part, Mark::Unchecked, failed);
    lane.check("review", &head, review(false));
    let page = lane.page();
    says(&page, part, Mark::Unchecked, "not settled");
    assert_eq!(costs(&page), 1);

    let lane = Lane::new(&head);
    let skipped = json!([{"lens": "convex", "ran": false, "skipped": "not needed"}]);
    let skipped = json!({"complete": true, "lenses": skipped, "findings": []});
    lane.check("review", &head, skipped);
    says(&lane.page(), part, Mark::Note, "Convex cost: not needed");
    lane.check("review", &head, json!({"complete": true, "lenses": []}));
    says(&lane.page(), part, Mark::Unchecked, code);
}

const WHY: &str = "Why this exists";

#[test]
fn the_page_says_why_the_work_exists_and_who_said_so() {
    let head = "a".repeat(40);
    let issue = |body: &str| {
        let text = json!({"title": "t", "body": body, "author": "ann", "created_at": "2026-12-01T10:00:00Z"});
        Lane::of(&head, Some(text), None).page()
    };
    let cause = Cause {
        why: format!("Ann lost a draft. ghp_{}", "a".repeat(30)),
        when: Some("Tuesday".into()),
        link: Some("https://chat/1".into()),
    };
    let text = json!({"title": "t", "body": "Something else."});
    let page = Lane::of(&head, Some(text), Some(cause)).page();
    let said: Vec<_> = rows(&page, WHY).iter().map(|r| &*r.text).collect();
    assert_eq!(said[0], "Ann lost a draft. [redacted:github_token]");
    assert_eq!(said[1], "when: Tuesday");
    let by = actor("bot").agent.unwrap();
    assert!(said[2].starts_with(&format!("written by {by} when it was queued, 20")));
    assert_eq!(said[3], "source: https://chat/1");
    says(&page, WHY, Mark::Unchecked, "only assumed");

    let page = issue(
        "<!-- a template -->\n\n# Problem\n\nDrafts get\nlost.\n\nMore.\n\n## Done when\n\n- x",
    );
    let said: Vec<_> = rows(&page, WHY).iter().map(|r| &*r.text).collect();
    assert_eq!(said[0], "Drafts get lost.");
    assert_eq!(
        said[1],
        "from the issue, in its own words, by ann, 2026-12-01"
    );
    assert_eq!(said[2], "source: https://github.com/o/r/issues/7");
    says(&page, WHY, Mark::Unchecked, "only assumed");

    for nothing in [
        "",
        "Part 1 of 2 of o/r#1\n\n**Done when:** x\n\nlater",
        "Part 1 of 2 of o/r#1\n\nDone-when: x",
        "## Done-when\n\n- x",
        "<!-- a template\n\nsay why -->\n\ndone when: x",
        "<!-- never closed\n\nsay why",
        "done when: x",
    ] {
        let page = issue(nothing);
        let [only] = rows(&page, WHY) else {
            panic!("{nothing}: {page:?}");
        };
        assert_eq!(only.mark, Mark::Unchecked);
        assert!(only.text.starts_with("not known: nobody recorded it"));
    }
    for (body, want) in [
        (
            "Text with `<!--` is cut. It must\nstay.\n\nMore.",
            "Text with `<!--` is cut. It must stay.",
        ),
        (
            "```\n<!-- shown\n```\nis lost.",
            "``` <!-- shown ``` is lost.",
        ),
        (
            "<!-- a --> <!-- b\n\ndone when: c --> Drafts get lost.",
            "Drafts get lost.",
        ),
    ] {
        assert_eq!(rows(&issue(body), WHY)[0].text, want);
    }
    let long = &rows(&issue(&"é ".repeat(600)), WHY)[0].text.clone();
    assert!(
        long.chars().count() <= 500 && long.ends_with(" ..."),
        "{long}"
    );
    let unread = Lane::of(&head, Some(json!({"error": "gh is down"})), None).page();
    says(
        &unread,
        WHY,
        Mark::Unchecked,
        "could not be read: gh is down",
    );
}

#[test]
fn a_cause_is_checked_only_when_the_same_smoke_failed_before_and_passes_now() {
    let (base, head) = ("b".repeat(40), "a".repeat(40));
    let text = json!({"title": "t", "body": "Drafts get lost."});
    let ran = |result: &str, argv: &str| json!({"result": result, "commands": [{"argv": [argv]}]});
    let script = |exit: i64, script: &str| {
        json!({"producer": {"kind": "session"}, "evidence_files": [{"sha256": "0"}],
            "run": {"exit": exit, "script": script}})
    };
    let assumed = |lane: &Lane| says(&lane.page(), WHY, Mark::Unchecked, "only assumed");
    let checked = |lane: &Lane| {
        let said = "checked: the same smoke failed on bbbbbbb, before";
        says(&lane.page(), WHY, Mark::Ok, said);
    };
    let lane = Lane::of(&head, Some(text.clone()), None);
    lane.check("diff", &head, json!({"smoke_failed_before": base}));
    lane.check("smoke", &base, ran("fail", "smoke"));
    assumed(&lane);
    lane.check("smoke", &head, ran("fail", "smoke"));
    assumed(&lane);
    lane.check("smoke", &head, ran("pass", "another"));
    assumed(&lane);
    lane.check("smoke", &head, ran("pass", "smoke"));
    checked(&lane);
    lane.check("smoke", &base, script(1, "s1"));
    assumed(&lane);
    lane.check("diff", &head, json!({}));
    assumed(&lane);

    let lane = Lane::of(&head, Some(text), None);
    let earlier = "c".repeat(40);
    lane.check("smoke", &base, script(1, "s1"));
    lane.check("smoke", &earlier, script(0, "s2"));
    let carried = json!({"smoke_failed_before": base, "smoke_carried_from": earlier});
    lane.check("diff", &head, carried);
    assumed(&lane);
    lane.check("smoke", &earlier, script(0, "s1"));
    checked(&lane);
    lane.check("smoke", &base, script(0, "s1"));
    assumed(&lane);

    lane.check("smoke", &base, script(1, "s1"));
    lane.check("smoke", &head, ran("pass", "the profile's"));
    lane.check("smoke", &head, script(1, "s1"));
    assumed(&lane);
}

#[test]
fn a_linear_issue_has_the_link_it_was_queued_with_else_its_key() {
    let url = "https://linear.app/acme/issue/CORE-9/drafts";
    for (stored, source) in [(Some(url), url), (None, "CORE-9")] {
        let (_dir, _, ledger) = common::ledger();
        let add = QueueAdd {
            key: "CORE-9".into(),
            repo: Some("o/r".into()),
            source_text: Some(SourceText {
                title: "t".into(),
                body: None,
                url: stored.map(String::from),
            }),
            ..QueueAdd::default()
        };
        let added = ledger.queue_add(&actor("1"), &add, false);
        added.unwrap().unwrap();
        let input = CreateInput {
            title: "t".into(),
            source: Some("linear".into()),
            source_id: Some("CORE-9".into()),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        let item = ledger.work_create(&actor("1"), &input, None, false);
        let claim = ClaimInput {
            source_text: Some(json!({"title": "t", "body": "Drafts get lost."})),
            ..ClaimInput::default()
        };
        let id = item.unwrap().unwrap().id;
        let item = ledger.work_claim(&actor("1"), id, &claim, None, false);
        let goal = chaperone_core::review::goal(&ledger, &item.unwrap().unwrap()).unwrap();
        assert!(goal.contains(&format!("source: {source})")), "{goal}");
    }
}

#[test]
fn a_question_has_the_cause_in_one_line_with_its_mark() {
    let line = |lane: &Lane| {
        let item = lane.ledger.work_get(lane.id, NOW).unwrap().unwrap();
        why::line(&lane.ledger, &item).unwrap()
    };
    let head = "a".repeat(40);
    let cause = |why: String| {
        let cause = Cause {
            why,
            ..Cause::default()
        };
        line(&Lane::of(&head, None, Some(cause)))
    };
    let fits = "é".repeat(200);
    assert_eq!(cause(fits.clone()), format!("stored: \"{fits}\""));
    let cut = format!("stored: \"{} ...\"", "é".repeat(196));
    assert_eq!(cause("é".repeat(201)), cut);
    assert_eq!(cause("é".repeat(500)), cut);

    let issue = |text: Value| line(&Lane::of(&head, Some(text), None));
    let said = issue(json!({"title": "t", "body": "Drafts get\nlost.\n\nMore."}));
    assert_eq!(said, "from the issue: \"Drafts get lost.\"");
    let unread = issue(json!({"error": "gh is down\r\ntry again"}));
    let why =
        "not known: nobody recorded it, and the issue could not be read: gh is down try again";
    assert_eq!(unread, why);
    let silent = issue(json!({"title": "t", "body": "done when: x"}));
    assert!(silent.ends_with("no issue text says it before its done-when"));
    let never_read = line(&Lane::new(&head));
    assert!(never_read.starts_with("not known: nobody recorded it, and no issue text is stored"));
}

#[test]
fn a_queued_item_has_its_cause_from_the_text_it_was_queued_with() {
    let (_dir, _, ledger) = common::ledger();
    let add = QueueAdd {
        key: "CORE-9".into(),
        repo: Some("o/r".into()),
        source_text: Some(SourceText {
            title: "t".into(),
            body: Some("Drafts get lost.".into()),
            url: None,
        }),
        ..QueueAdd::default()
    };
    ledger.queue_add(&actor("1"), &add, false).unwrap().unwrap();
    let input = CreateInput {
        title: "t".into(),
        source: Some("linear".into()),
        source_id: Some("CORE-9".into()),
        kind: "code".into(),
        pr_flow: "pr".into(),
        ..CreateInput::default()
    };
    let item = ledger.work_create(&actor("1"), &input, None, false);
    let said = why::line(&ledger, &item.unwrap().unwrap()).unwrap();
    assert_eq!(said, "from the issue: \"Drafts get lost.\"");
}

fn decide(lane: &Lane) -> Decide {
    let item = lane.ledger.work_get(lane.id, NOW).unwrap().unwrap();
    Decide::merge(&lane.ledger, &item).unwrap()
}

#[test]
fn a_pr_to_merge_says_what_was_checked_and_what_a_yes_does() {
    let head = "a".repeat(40);
    let lane = Lane::new(&head);
    let handoff = HandoffInput {
        summary: "built".into(),
        commit: Some(head.clone()),
        pull_request: Some("o/r#9".into()),
        brief: Some(Brief {
            check_by_hand: vec!["look at the menu".into()],
            ..Brief::default()
        }),
        ..HandoffInput::default()
    };
    let to = lane
        .ledger
        .work_handoff(&actor("1"), lane.id, &handoff, None, None, false);
    to.unwrap().unwrap();

    let none = decide(&lane);
    assert_eq!(none.asks, "Merge o/r#9, \"t\"?");
    for said in [
        "no review read this change",
        "no smoke ran",
        "ran no tests",
        "CI is not read",
    ] {
        assert!(none.checked.contains(said), "{said}: {}", none.checked);
    }
    assert!(none.advice.starts_with("not known: "), "{}", none.advice);
    assert!(none.yes.starts_with("merges nothing"), "{}", none.yes);

    let older = "b".repeat(40);
    lane.check(
        "merge_verdict",
        &older,
        json!({"decision": "yes", "why": "it was fine"}),
    );
    let moved = decide(&lane);
    assert_eq!((&moved.advice, &moved.yes), (&none.advice, &none.yes));

    lane.check(
        "merge_verdict",
        &head,
        json!({"decision": "no", "why": "it loses rows"}),
    );
    let no = decide(&lane);
    assert_eq!(no.advice, "do not merge it: it loses rows");
    assert_eq!(no.yes, none.yes);

    lane.check(
        "review",
        &head,
        json!({"complete": true, "lenses": [], "findings": []}),
    );
    lane.check("smoke", &head, json!({"result": "pass", "commands": []}));
    lane.check("tests", &head, json!({"result": "pass", "commands": []}));
    lane.check(
        "merge_verdict",
        &head,
        json!({"decision": "yes", "why": "word ".repeat(99)}),
    );
    lane.check("diff", &head, json!({"required_reviews": ["cost"]}));
    let unread = decide(&lane).yes;
    assert!(unread.starts_with("merges nothing") && unread.contains("cost: did not run"));

    lane.check("diff", &head, json!({"required_reviews": []}));
    let yes = decide(&lane);
    assert!(
        yes.checked.contains("the review read aaaaaaa"),
        "{}",
        yes.checked
    );
    assert!(yes.checked.contains("the smoke passed") && yes.checked.contains("the tests passed"));
    assert!(yes.advice.starts_with("merge it: word") && yes.advice.ends_with(" ..."));
    assert!(yes.advice.chars().count() < 220);
    assert!(yes.yes.starts_with("merges it at aaaaaaa"), "{}", yes.yes);
    assert_eq!(
        yes.by_hand,
        ["before the merge, no deadline: look at the menu"]
    );

    let text = json!({"changes": "c", "risks": "r", "look_at": "l", "merge": "yes",
        "why": "Nothing is lost."});
    lane.check("explain", &head, json!({ "text": text }));
    assert_eq!(decide(&lane).advice, "merge it: Nothing is lost.");
}

#[test]
fn a_pr_to_merge_names_each_suite_that_did_not_pass() {
    let head = "a".repeat(40);
    let lane = Lane::new(&head);
    let suite = |name: &str, system: &str| json!({"name": name, "why": format!("needs {system}"), "needs": {"system": system}});
    let part = |suites: Value| json!({"result": "pass", "not_run": suites});
    lane.check(
        "tests",
        &head,
        part(json!([suite("full", "macos"), suite("gpu", "linux")])),
    );
    lane.check("smoke", &head, part(json!([suite("phone", "linux")])));
    let checked = || decide(&lane).checked;
    for said in [
        "full waits for a Mac to run it on aaaaaaa",
        "not run, gpu (tests): needs linux",
        "not run, phone (smoke): needs linux",
    ] {
        assert!(checked().contains(said), "{said}: {}", checked());
    }
    let mac = |result: &str| json!({"result": result, "suites": ["full"], "only_suites": true, "machine": {"name": "m"}});
    lane.check("tests", &head, mac("fail"));
    assert!(
        checked().contains("full failed on m at aaaaaaa"),
        "{}",
        checked()
    );
    lane.check("tests", &head, mac("pass"));
    assert!(!checked().contains("full"), "{}", checked());
}

fn brief(fields: Value) -> Brief {
    serde_json::from_value(fields).unwrap()
}

impl Lane {
    fn words(&self, fields: Value) -> Result<(), Refusal> {
        let mut brief = brief(fields);
        (brief.goal, brief.merge_case) = ("g".into(), "m".into());
        let words = Words {
            summary: "s".into(),
            brief,
            ..Words::default()
        };
        let stored = self
            .ledger
            .work_words(&actor("1"), self.id, &words, false)
            .unwrap();
        stored.map(drop)
    }

    /// As an older chaperone stored it: nothing asked for a problem or a solution.
    fn ready(&self, head: &str, fields: Value) {
        let handoff = HandoffInput {
            summary: "s".into(),
            status: Some("review".into()),
            commit: Some(head.into()),
            brief: Some(brief(fields)),
            ..HandoffInput::default()
        };
        let handed = self
            .ledger
            .work_handoff(&actor("1"), self.id, &handoff, None, None, false);
        let sql = "UPDATE events SET payload_json = json_set(payload_json, '$.handoff.ready', json('true'))
                    WHERE id = ?1";
        let db = rusqlite::Connection::open(self.dir.path().join("ledger.db")).unwrap();
        assert_eq!(db.execute(sql, [handed.unwrap().unwrap().id]).unwrap(), 1);
    }

    fn status(&self) -> String {
        self.ledger.work_get(self.id, NOW).unwrap().unwrap().status
    }

    fn card(&self, head: &str) -> Card {
        Card::of(&self.ledger, self.id, Some(head)).unwrap()
    }
}

const NOT_SAID: &str = "not known: the lane does not say it";

#[test]
fn the_card_is_the_same_everywhere_and_an_empty_part_says_so() {
    let head = "a".repeat(40);
    let lane = Lane::new(&head);
    let words = json!({"problem": "Ann waits", "solution": "she does not",
        "effects": {"money": "none"}, "check_by_hand": ["look"],
        "steps": [{"what": "tell ann", "when": "after", "deadline": "2028-02-29"},
            {"what": "back it up", "when": "before"}]});
    lane.words(words).unwrap();
    let card = lane.card(&head);
    assert_eq!(
        json!(card),
        json!({"problem": "Ann waits", "solution": "she does not", "choices": [],
            "goal": "g", "from": {"problem": "lane", "goal": "lane"},
            "captures": null, "effects": {"users": NOT_SAID, "data": NOT_SAID, "money": "none",
                "backend_cost": NOT_SAID, "could_go_wrong": NOT_SAID},
            "steps": [{"what": "back it up", "when": "before", "deadline": null},
                {"what": "look", "when": "before", "deadline": null},
                {"what": "tell ann", "when": "after", "deadline": "2028-02-29"}]})
    );
    let steps = [
        "before the merge, no deadline: back it up",
        "before the merge, no deadline: look",
        "after the merge, by 2028-02-29: tell ann",
    ];
    assert_eq!(decide(&lane).by_hand, steps);
    // (case old-card)
    let mut older = json!(card);
    for newer in ["choices", "captures"] {
        older.as_object_mut().unwrap().remove(newer);
    }
    assert_eq!(serde_json::from_value::<Card>(older).unwrap(), card);
    let page = lane.page();
    for step in steps {
        says(&page, "Check by hand", Mark::Unchecked, step);
    }
    says(&page, "In short", Mark::Note, "problem: Ann waits");
    says(
        &page,
        "In short",
        Mark::Note,
        &format!("backend cost: {NOT_SAID}"),
    );
    assert_eq!(page.card, Some(card));
}

#[test]
fn new_words_win_over_the_ready_handoff_of_an_older_head() {
    let (old, new) = ("a".repeat(40), "b".repeat(40));
    let lane = Lane::new(&old);
    lane.ready(
        &old,
        json!({"problem": "first", "solution": "s", "check_by_hand": ["old step"]}),
    );
    lane.words(json!({"problem": "second", "solution": "s", "check_by_hand": ["new step"]}))
        .unwrap();
    let old = lane.card(&old);
    assert_eq!((&*old.problem, &*old.steps[0].what), ("first", "old step"));
    let new = lane.card(&new);
    assert_eq!((&*new.problem, &*new.steps[0].what), ("second", "new step"));
    assert_eq!(new.steps.len(), 1);
}

#[test]
fn a_lane_ready_before_the_card_stays_ready_and_its_card_says_what_is_missing() {
    let head = "a".repeat(40);
    let lane = Lane::new(&head);
    lane.ready(&head, json!({"goal": "g", "check_by_hand": ["look"]}));
    assert_eq!(lane.status(), "review");
    let handoff = HandoffInput {
        summary: "again".into(),
        status: Some("review".into()),
        ready: Some(true),
        commit: Some(head.clone()),
        brief: Some(brief(json!({"solution": "s"}))),
        ..HandoffInput::default()
    };
    let again = lane
        .ledger
        .work_handoff(&actor("1"), lane.id, &handoff, None, None, false);
    let Err(Refusal::InvalidInput(why)) = again.unwrap() else {
        panic!("a handoff without a problem was taken");
    };
    let said = "the brief has no `problem`, which";
    assert!(
        why.contains(said) && why.contains("`chaperone work words 1 <file>`"),
        "{why}"
    );
    assert_eq!(lane.status(), "review");
    let card = lane.card(&head);
    assert_eq!((&*card.problem, &*card.solution), (NOT_SAID, NOT_SAID));
    assert_eq!(card.steps[0].what, "look");
}

#[test]
fn a_secret_in_the_card_is_not_stored() {
    let lane = Lane::new(&"a".repeat(40));
    let secret = format!("ghp_{}", "a1".repeat(18));
    let said = format!("it leaked {secret}");
    let effects = json!({"users": said, "data": said, "money": said, "backend_cost": said,
        "could_go_wrong": said});
    let step = json!({"what": said, "when": "after"});
    lane.words(json!({"problem": said, "solution": said, "effects": effects, "steps": [step]}))
        .unwrap();
    let words = json!(lane.ledger.lane_words(lane.id).unwrap()).to_string();
    assert!(!words.contains(&secret), "{words}");
    assert_eq!(words.matches("[redacted:github_token]").count(), 8);
}

#[test]
fn a_steps_deadline_is_a_real_date() {
    let lane = Lane::new(&"a".repeat(40));
    let on = |day: &str| {
        let step = json!({"what": "w", "when": "after", "deadline": day});
        lane.words(json!({"problem": "p", "solution": "s", "steps": [step]}))
    };
    for day in ["2027-12-31", "2028-02-29", "2000-02-29"] {
        on(day).unwrap();
    }
    for day in [
        "2027-02-29",
        "2100-02-29",
        "2027-04-31",
        "2027-13-01",
        "2027-00-10",
        "2027-01-00",
        "2027-1-5",
        "+027-01-05",
        "tomorrow",
        "",
        "2027-01-0é",
    ] {
        let Err(Refusal::InvalidInput(why)) = on(day) else {
            panic!("{day} was taken");
        };
        assert!(why.contains("steps[0].deadline is not a date"), "{why}");
    }
}

#[test]
fn a_chaperone_from_before_the_card_reads_a_handoff_that_has_one() {
    #[derive(serde::Deserialize)]
    struct Older {
        goal: String,
        check_by_hand: Vec<String>,
    }
    let now = brief(
        json!({"goal": "g", "check_by_hand": ["look"], "problem": "p",
        "solution": "s", "effects": {"users": "u"}, "steps": [{"what": "w", "when": "after"}]}),
    );
    let older: Older = serde_json::from_value(json!(now)).unwrap();
    assert_eq!((&*older.goal, &*older.check_by_hand[0]), ("g", "look"));
    let old = json!(brief(json!({"goal": "g"})));
    assert!(old.get("problem").is_none() && old.get("steps").is_none());
}

#[test]
fn a_handoff_keeps_the_stored_steps_of_the_kind_it_does_not_give() {
    let dated = |what: &str| json!([{"what": what, "when": "after", "deadline": "2027-01-05"}]);
    let merged = |own: Value| {
        let words =
            json!({"brief": {"check_by_hand": ["stored look"], "steps": dated("tell ann")}});
        let words: Words = serde_json::from_value(words).unwrap();
        let mut handoff = HandoffInput {
            brief: Some(brief(own)),
            ..HandoffInput::default()
        };
        handoff.or_words(words);
        let brief = json!(handoff.brief);
        (brief["check_by_hand"].clone(), brief["steps"].clone())
    };
    assert_eq!(
        merged(json!({"check_by_hand": ["own look"]})),
        (json!(["own look"]), dated("tell ann"))
    );
    assert_eq!(
        merged(json!({"steps": dated("tell bo")})),
        (json!(["stored look"]), dated("tell bo"))
    );
}

fn words(lane: &Lane, words: Value) {
    let words: Words = serde_json::from_value(words).unwrap();
    let stored = lane.ledger.work_words(&actor("1"), lane.id, &words, false);
    stored.unwrap().unwrap();
}

fn from(card: &Card) -> (Option<&str>, Option<&str>) {
    (card.from.problem.as_deref(), card.from.goal.as_deref())
}

#[test]
fn from_its_start_the_card_has_the_problem_and_the_goal_and_who_says_them() {
    let body =
        "## Problem\n\nAnn waits.\n\nMore.\n\n## Goal\n\nNobody\nwaits.\n\n## Done when\n\n- x";
    let lane = Lane::of("abc1234", Some(json!({"title": "T", "body": body})), None);
    let card = || Card::of(&lane.ledger, lane.id, None).unwrap();
    let start = card();
    assert_eq!(
        (&*start.problem, &*start.goal),
        ("Ann waits.", "Nobody waits.")
    );
    assert_eq!(from(&start), (Some("issue"), Some("issue")));
    assert_eq!(
        (&*start.solution, &*start.effects.users),
        (NOT_SAID, NOT_SAID)
    );
    says(
        &lane.page(),
        "In short",
        Mark::Note,
        "problem, from the issue: Ann waits.",
    );

    let spec = |goal: &str| {
        format!(
            "# P\n\n## slice 1: s  (o/r#7)\n\n{goal}done when: it is {}\n",
            "x".repeat(600)
        )
    };
    let (ledger, a) = (&lane.ledger, actor("1"));
    let made = ledger.spec_create(
        &a,
        "o/r#7",
        Some("t"),
        &spec("Goal: planned\n\n"),
        None,
        false,
    );
    made.unwrap().unwrap();
    assert_eq!((&*card().goal, from(&card()).1), ("planned", Some("plan")));

    // (case corrected)
    words(
        &lane,
        json!({"brief": {"problem": "p1", "goal": "g1", "solution": "s1"}}),
    );
    assert_eq!(from(&card()), (Some("lane"), Some("lane")));
    words(
        &lane,
        json!({"brief": {"solution": "s2", "effects": {"users": "Ann"}}}),
    );
    let part = card();
    assert_eq!((&*part.solution, &*part.effects.users), ("s2", "Ann"));
    assert_eq!((&*part.problem, &*part.goal), ("Ann waits.", "planned"));
}

#[test]
fn a_goal_is_what_done_means_when_no_goal_is_stated_and_is_cut() {
    let body = format!("CAUSE\n\ndone when: {}", "é".repeat(600));
    let lane = Lane::of("abc1234", Some(json!({"title": "T", "body": body})), None);
    let card = Card::of(&lane.ledger, lane.id, None).unwrap();
    assert_eq!(card.goal, "é".repeat(496) + " ...");
    let cause = Cause {
        why: "Ben asked".into(),
        ..Cause::default()
    };
    let queued = Lane::of("abc1234", None, Some(cause));
    let card = Card::of(&queued.ledger, queued.id, None).unwrap();
    assert_eq!(
        (&*card.problem, from(&card).0),
        ("Ben asked", Some("queue"))
    );
    let none = Lane::new("abc1234");
    let card = Card::of(&none.ledger, none.id, None).unwrap();
    assert_eq!((&*card.problem, &*card.goal), (NOT_SAID, NOT_SAID));
    assert_eq!(from(&card), (None, None));
}

#[test]
fn a_part_of_the_words_is_stored_and_the_rest_is_still_asked_for() {
    let lane = Lane::new("abc1234");
    let lacks = || lane.ledger.lane_words(lane.id).unwrap().unwrap().lacks(1);
    words(&lane, json!({"brief": {"solution": "s"}}));
    assert!(
        lacks()
            .unwrap()
            .contains("the brief has no `problem`, which")
    );
    words(
        &lane,
        json!({"brief": {"problem": "p", "solution": "s", "goal": "g"}}),
    );
    let why = lacks().unwrap();
    assert!(why.contains("no `summary` and no `merge_case`"), "{why}");
    let whole = json!({"problem": "p", "solution": "s", "goal": "g", "merge_case": "m"});
    words(&lane, json!({"summary": "s", "brief": whole}));
    assert_eq!(lacks(), None);
    let empty = lane
        .ledger
        .work_words(&actor("1"), lane.id, &Words::default(), false);
    assert!(matches!(empty.unwrap(), Err(Refusal::InvalidInput(_))));
}

#[test]
fn a_goal_with_letters_that_change_length_in_lower_case_is_read_whole() {
    for goal in [
        "\u{1e9e}",
        "\u{212a}",
        "\u{130}stanbul",
        "\u{130}\u{130}\u{130}\u{130}\u{130}\u{130}",
    ] {
        let text = json!({"title": "T", "body": format!("Goal:{goal}")});
        let lane = Lane::of("abc1234", Some(text), None);
        let card = Card::of(&lane.ledger, lane.id, None).unwrap();
        assert_eq!(card.goal, goal);
    }
}
