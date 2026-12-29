//! What the owner decided: where it holds, and what the write refuses.

mod common;

use chaperone_core::decisions::{DECISION_CHARS, Holds, OwnerDecision};
use chaperone_core::ledger::{Actor, Ledger, Refusal};
use common::{actor, assert_consistent};

fn owner() -> Actor {
    Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    }
}

fn record(ledger: &Ledger, what: &str, holds: Holds) -> Result<i64, Refusal> {
    let written = ledger.decision_record(&owner(), what, "why", holds);
    written.unwrap().map(|r| r.event_id)
}

fn whats(all: &[OwnerDecision]) -> Vec<&str> {
    all.iter().map(|d| d.what.as_str()).collect()
}

/// (cases scope, kept, over)
#[test]
fn a_decision_holds_for_its_repo_until_it_is_replaced_or_withdrawn() {
    let (_dir, path, ledger) = common::ledger();
    let ours = record(&ledger, "ours", Holds::Repo("o/r")).unwrap();
    record(&ledger, "theirs", Holds::Repo("o/s")).unwrap();
    let every = record(&ledger, "every", Holds::Everywhere).unwrap();
    let holding = |repo| ledger.owner_decisions(repo, false).unwrap();
    assert_eq!(whats(&holding(Some("O/R"))), ["every", "ours"]);
    let lane = common::committed(
        ledger
            .apply(
                &actor("a"),
                None,
                &ledger.now().unwrap(),
                common::create_lane("k"),
            )
            .unwrap(),
    );
    let lane = ledger.lane_decisions(lane.lane_id.unwrap()).unwrap();
    assert_eq!(whats(&lane), ["every"], "a lane with no repo");
    assert_eq!(whats(&holding(None)), ["every", "theirs", "ours"]);

    let new = record(&ledger, "ours now", Holds::InPlaceOf(ours)).unwrap();
    let withdrawn = ledger.decision_withdraw(&owner(), every).unwrap().unwrap();
    assert_eq!(whats(&holding(Some("o/r"))), ["ours now"]);
    assert_eq!(whats(&holding(Some("o/s"))), ["theirs"]);
    let all = ledger.owner_decisions(Some("o/r"), true).unwrap();
    assert_eq!(whats(&all), ["ours now", "every", "ours"]);
    assert_eq!(all[1].withdrawn_at.as_ref(), Some(&withdrawn.at));
    assert_eq!(all[2].replaced_by, Some(new));

    let events = || common::count(&common::read_only(&path), "SELECT count(*) FROM events");
    let before = events();
    for id in [ours, every, withdrawn.event_id, 999] {
        let replaced = record(&ledger, "again", Holds::InPlaceOf(id));
        let withdrawn = ledger.decision_withdraw(&owner(), id).unwrap();
        assert!(replaced.is_err() && withdrawn.is_err(), "{id}");
    }
    assert_eq!(events(), before);
    assert_consistent(&path);
}

/// (case edge)
#[test]
fn a_decision_is_the_owners_and_one_short_line() {
    let (_dir, _path, ledger) = common::ledger();
    let id = record(&ledger, &"é".repeat(DECISION_CHARS), Holds::Everywhere).unwrap();
    for what in ["é".repeat(DECISION_CHARS + 1), " ".into(), "a\nb".into()] {
        assert!(record(&ledger, &what, Holds::Everywhere).is_err(), "{what}");
        let why = ledger.decision_record(&owner(), "w", &what, Holds::Everywhere);
        assert!(why.unwrap().is_err(), "{what}");
    }
    let lane = actor("lane");
    let planted = ledger.decision_record(&lane, "w", "y", Holds::Everywhere);
    assert!(planted.unwrap().is_err());
    assert!(ledger.decision_withdraw(&lane, id).unwrap().is_err());
    assert_eq!(ledger.owner_decisions(None, true).unwrap().len(), 1);

    let secret = format!("use ghp_{}", "a1".repeat(18));
    record(&ledger, &secret, Holds::Everywhere).unwrap();
    let newest = ledger.owner_decisions(None, false).unwrap().remove(0);
    assert_eq!(newest.what, "use [redacted:github_token]");
}
