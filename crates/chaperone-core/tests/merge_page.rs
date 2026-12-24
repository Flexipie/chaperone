//! The page read before a merge (#519): each part is there whatever the ledger holds, and
//! what was not checked is said.

mod common;

use chaperone_core::ledger::{EventKind, Evidence, Ledger, Mutation};
use chaperone_core::work::{ClaimInput, CreateInput, HandoffInput, Mark, MergePage, Point};
use common::actor;
use serde_json::{Value, json};

const NOW: &str = "2027-01-01T05:30:00.000Z";

struct Lane {
    dir: tempfile::TempDir,
    ledger: Ledger,
    id: i64,
}

impl Lane {
    /// A claimed lane that handed off `head`.
    fn new(head: &str) -> Lane {
        let (dir, _, ledger) = common::ledger();
        let input = CreateInput {
            title: "t".into(),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        let created = ledger.work_create(&actor("1"), &input, None, false);
        let id = created.unwrap().unwrap().id;
        ledger
            .work_claim(&actor("1"), id, &ClaimInput::default(), None, false)
            .unwrap()
            .unwrap();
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
        "What changes",
        "Done when",
        "Review",
        "Findings",
        "Comments and docs",
        "Tests",
        "Required reviews",
        "CI",
        "Comments from people",
        "Check by hand",
    ];
    assert_eq!(names, order);
    for name in &order[..9] {
        let rows = rows(&page, name);
        assert!(rows.iter().any(|r| r.mark == Mark::Unchecked), "{name}");
        assert!(rows.iter().all(|r| r.mark != Mark::Ok), "{name}: {rows:?}");
    }
    assert_eq!(page.merges.by, "owner");
    assert!(page.merges.why.contains("no tier measured"));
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

    // The same change on a new commit is a change it read.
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
