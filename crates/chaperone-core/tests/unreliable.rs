//! A test recorded as unreliable three times in seven days, until someone decides on it.

mod common;

use chaperone_core::ledger::Ledger;
use chaperone_core::work::CreateInput;
use common::actor;
use rusqlite::{Connection, params};
use serde_json::json;

const DAY: i64 = 24 * 60 * 60 * 1000;

struct Setup {
    _dir: tempfile::TempDir,
    ledger: Ledger,
    db: Connection,
    now: String,
}

impl Setup {
    /// Work ids 1 and 2 are lanes of o/r, 3 is one of o/other.
    fn new() -> Setup {
        let (dir, path, ledger) = common::ledger();
        for key in ["o/r#1", "O/r#2", "o/other#1"] {
            let input = CreateInput {
                title: "t".into(),
                kind: "code".into(),
                pr_flow: "pr".into(),
                source: Some("github".into()),
                source_id: Some(key.into()),
                ..CreateInput::default()
            };
            let made = ledger.work_create(&actor("1"), &input, None, false);
            made.unwrap().unwrap();
        }
        let now = ledger.now().unwrap();
        let db = Connection::open(path).unwrap();
        db.execute("DELETE FROM events", []).unwrap();
        Setup {
            _dir: dir,
            ledger,
            db,
            now,
        }
    }

    fn event(&self, work: Option<i64>, kind: &str, payload: serde_json::Value, ago: i64) -> i64 {
        let sql = "INSERT INTO events (lane_id, kind, payload_json, at)
             VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ', ?4, ?5))";
        let ago = format!("-{}.{:03} seconds", ago / 1000, ago % 1000);
        let row = params![work, kind, payload.to_string(), self.now, ago];
        self.db.execute(sql, row).unwrap();
        self.db.last_insert_rowid()
    }

    fn by(&self, producer: &str, work: i64, ago: i64, names: &[&str]) -> i64 {
        let p = json!({"check": "tests", "outcome": "ran", "head_sha": "a".repeat(40),
            "producer": {"kind": producer}, "result": "pass", "unreliable": names});
        self.event(Some(work), "check.finished", p, ago)
    }

    fn ran(&self, work: i64, ago: i64, names: &[&str]) -> i64 {
        self.by("harness", work, ago, names)
    }

    fn decided(&self, about: &str, ago: i64) {
        let p = json!({"repo": "o/r", "about": about, "why": "w"});
        self.event(None, "orchestrator.decided", p, ago);
    }

    fn open(&self) -> Vec<String> {
        let open = self.ledger.repeatedly_unreliable("o/r").unwrap();
        open.into_iter().map(|t| t.id).collect()
    }
}

#[test]
fn the_third_record_in_seven_days_opens_one_thing() {
    let s = Setup::new();
    s.ran(1, 6 * DAY, &["slow", "x::flaky"]);
    s.ran(2, 5 * DAY, &["x::flaky"]);
    s.ran(3, 4 * DAY, &["x::flaky"]);
    s.by("session", 1, 4 * DAY, &["x::flaky"]);
    assert!(
        s.open().is_empty(),
        "two of this repo's lanes, by the harness"
    );
    let third = s.ran(1, 3 * DAY, &["a", "x::flaky"]);
    let found = s.ledger.repeatedly_unreliable("o/r").unwrap();
    let id = format!("unreliable:{third}:1");
    assert_eq!((found.len(), &found[0].id), (1, &id));
    assert_eq!(found[0].name, "x::flaky");
    assert_eq!(
        found[0].seen,
        "o/r#1 at aaaaaaa, O/r#2 at aaaaaaa, o/r#1 at aaaaaaa"
    );
    s.ran(2, 2 * DAY, &["x::flaky"]);
    assert_eq!(s.open(), [id], "a fourth is the same thing");
}

#[test]
fn seven_days_are_counted_to_the_millisecond() {
    for (over, opens) in [(0, true), (1, false)] {
        let s = Setup::new();
        s.ran(1, 8 * DAY + over, &["flaky"]);
        s.ran(1, 4 * DAY, &["flaky"]);
        s.ran(1, DAY, &["flaky"]);
        assert_eq!(!s.open().is_empty(), opens, "{over} ms over");
    }
}

#[test]
fn a_decided_test_opens_again_only_after_three_more() {
    let s = Setup::new();
    s.ran(1, 13 * DAY, &["flaky"]);
    s.ran(1, 12 * DAY, &["flaky", "other"]);
    s.ran(1, 11 * DAY, &["flaky"]);
    s.ran(1, 10 * DAY, &["flaky"]);
    s.decided(&s.open()[0], 9 * DAY);
    s.ran(1, 4 * DAY, &["flaky"]);
    s.ran(1, 3 * DAY, &["flaky"]);
    assert!(s.open().is_empty());
    let third = s.ran(1, 2 * DAY, &["flaky"]);
    assert_eq!(s.open(), [format!("unreliable:{third}:0")]);
}

#[test]
fn a_decision_holds_once_the_record_it_names_is_past_the_window() {
    let s = Setup::new();
    s.ran(1, 17 * DAY, &["flaky"]);
    s.ran(1, 16 * DAY, &["flaky"]);
    let third = s.ran(1, 15 * DAY, &["flaky"]);
    for ago in [13, 12, 11] {
        s.ran(1, ago * DAY, &["flaky"]);
    }
    assert_eq!(s.open().len(), 1);
    s.decided(&format!("unreliable:{third}:0"), 2 * DAY);
    assert!(s.open().is_empty());
}

#[test]
fn a_lanes_tests_are_named_on_one_short_line() {
    let s = Setup::new();
    assert!(s.ledger.unreliable_tests(1).unwrap().is_empty());
    s.by("session", 1, DAY, &["forged"]);
    s.ran(1, DAY, &[]);
    assert!(s.ledger.unreliable_tests(1).unwrap().is_empty());
    s.ran(1, DAY, &["a`b\nc\u{1b}[31m"]);
    s.ran(1, DAY, &["a`b\nc\u{1b}[31m", &"y".repeat(5000)]);
    let long = format!("`{}` on aaaaaaa", "y".repeat(200));
    let named = s.ledger.unreliable_tests(1).unwrap();
    assert_eq!(named, ["`a'b c [31m` on aaaaaaa", &long]);
    let many: Vec<String> = (0..30).map(|n| format!("t{n:02}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    s.ran(2, DAY, &many);
    let named = s.ledger.unreliable_tests(2).unwrap();
    assert_eq!((named.len(), &*named[20]), (21, "and 10 more"));
}
