mod common;

use chaperone_core::holds::Hold;
use common::{actor, assert_consistent};

#[test]
fn the_newest_hold_of_each_session_stands() {
    let (_dir, path, ledger) = common::ledger();
    let who = actor("a");
    let held = |session: &str, on: bool| {
        let hold = Hold {
            on,
            session: session.into(),
            ..Hold::default()
        };
        ledger.session_hold(&who, &hold).unwrap().unwrap();
        // Its key has the time in it, to the millisecond.
        std::thread::sleep(std::time::Duration::from_millis(2));
    };
    held("w1", true);
    held("w10", true);
    held("orchestrator:2026-12-25T00:00:00.000Z", true);
    held("w1", false);
    let on = |session: Option<&str>| -> Vec<(String, bool)> {
        let holds = ledger.session_holds(session).unwrap();
        holds.into_iter().map(|h| (h.session, h.on)).collect()
    };
    let orchestrator = "orchestrator:2026-12-25T00:00:00.000Z".to_string();
    assert_eq!(
        on(None),
        [
            ("w10".into(), true),
            (orchestrator, true),
            ("w1".into(), false)
        ]
    );
    assert_eq!(on(Some("w1")), [("w1".into(), false)]);
    assert_eq!(on(Some("w")), []);
    assert_consistent(&path);
}
