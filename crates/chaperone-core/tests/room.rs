use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use chaperone_core::room::{Login, reset};
use chaperone_core::runner::Agent;
use serde_json::{Value, json};

struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    fn new() -> Setup {
        let s = Setup {
            dir: tempfile::tempdir().unwrap(),
        };
        let d = s.dir.path().display();
        let script = format!("#!/bin/sh\necho x >> {d}/log\ncat {d}/usage\n");
        std::fs::write(s.dir.path().join("claude"), script).unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(s.dir.path().join("claude"), mode).unwrap();
        s
    }

    fn usage(&self, used: Option<&str>, more: &str) {
        let at = self.dir.path().join("usage");
        match used {
            Some(used) => std::fs::write(
                at,
                format!(
                    "Current week (all models): {used}% used · resets Jan 11 at 7pm (UTC)\n{more}"
                ),
            )
            .unwrap(),
            None => drop(std::fs::remove_file(at)),
        }
    }

    fn why(&self, left: f64, model: Option<&str>) -> Option<String> {
        self.why_by(true, left, model)
    }

    fn why_by(&self, read: bool, left: f64, model: Option<&str>) -> Option<String> {
        let mut agent = Agent::new(
            self.dir.path().join("claude"),
            [("PATH".into(), "/usr/bin:/bin".into())],
        );
        agent.login = Some(Login {
            id: "a".into(),
            name: Some("own".into()),
            home: self.dir.path().into(),
            left: 2.0,
            read,
        });
        agent.no_room(left, model).map(|f| f.why)
    }

    fn reads(&self) -> usize {
        let log = std::fs::read_to_string(self.dir.path().join("log"));
        log.unwrap_or_default().lines().count()
    }

    fn file(&self) -> PathBuf {
        let files = std::fs::read_dir(self.dir.path().join("claude-usage")).unwrap();
        let mut files = files.map(|f| f.unwrap().path());
        files
            .find(|f| f.extension().is_some_and(|e| e == "json"))
            .unwrap()
    }

    fn later(&self, secs: i64) {
        let mut kept = self.kept();
        let back = |v: &mut Value| *v = json!(v.as_i64().unwrap() - secs);
        back(&mut kept["tried_at"]);
        for r in kept["readings"].as_array_mut().unwrap() {
            back(&mut r["since"]);
            back(&mut r["at"]);
        }
        std::fs::write(self.file(), kept.to_string()).unwrap();
    }

    fn kept(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.file()).unwrap()).unwrap()
    }
}

#[test]
fn a_login_is_full_at_the_limit_and_for_a_lane_before_it() {
    for (used, review, lane) in [
        ("94.9", false, false),
        ("95", false, true),
        ("97.9", false, true),
        ("98", true, true),
    ] {
        let s = Setup::new();
        s.usage(Some(used), "");
        assert_eq!(s.why(0.0, None).is_some(), review, "{used}");
        assert_eq!(s.why(5.0, None).is_some(), lane, "{used}");
    }
    let s = Setup::new();
    s.usage(Some("98"), "");
    let why = s.why(0.0, None).unwrap();
    assert!(why.starts_with("week at 98% used, resets at 20"), "{why}");
}

#[test]
fn the_week_of_a_model_counts_for_it_and_for_an_unknown_one() {
    let s = Setup::new();
    s.usage(Some("10"), "Current week (Opus): 100% used\n");
    for (model, full) in [
        (Some("claude-opus-5-6"), true),
        (Some("claude-sonnet-5-6"), false),
        (None, true),
    ] {
        assert_eq!(s.why(0.0, model).is_some(), full, "{model:?}");
    }
}

#[test]
fn a_failed_read_is_no_room_past_90_at_the_last_good_one() {
    let s = Setup::new();
    s.usage(None, "");
    assert_eq!(s.why(0.0, None), None, "never read");
    for (used, full) in [("50", false), ("90", false), ("91", true)] {
        let s = Setup::new();
        s.usage(Some(used), "");
        assert_eq!(s.why(0.0, None), None, "{used}");
        s.usage(None, "");
        s.later(301);
        let why = s.why(0.0, None);
        assert_eq!(why.is_some(), full, "{used}: {why:?}");
        assert!(why.is_none_or(|w| w.contains("cannot be read now: claude /usage")));
        s.usage(Some("1"), "");
        s.later(31);
        assert_eq!(s.why(0.0, None), None, "{used}: read again");
    }
}

#[test]
fn a_reading_is_shared_and_ages_faster_near_the_limit() {
    for (used, fresh) in [("79", 290), ("80", 50), ("91", 20), ("95", 5)] {
        let s = Setup::new();
        s.usage(Some(used), "");
        std::thread::scope(|t| {
            for _ in 0..4 {
                t.spawn(|| s.why(0.0, None));
            }
        });
        s.later(fresh);
        s.why(0.0, None);
        assert_eq!(s.reads(), 1, "{used}");
        s.later(11);
        s.why(0.0, None);
        assert_eq!(s.reads(), 2, "{used}");
    }
}

#[test]
fn the_last_reading_alone_is_not_full_past_its_reset() {
    let s = Setup::new();
    s.usage(Some("98"), "");
    s.why(0.0, None);
    for (resets_at, error, full) in [
        ("2999-01-01T00:00:00Z", Value::Null, true),
        ("2026-01-01T00:00:00Z", Value::Null, false),
        ("2026-01-01T00:00:00Z", json!("broken"), true),
    ] {
        let mut kept = s.kept();
        kept["readings"][0]["windows"][0]["resets_at"] = json!(resets_at);
        kept["error"] = error;
        std::fs::write(s.file(), kept.to_string()).unwrap();
        let why = s.why_by(false, 0.0, None);
        assert_eq!(why.is_some(), full, "{kept}");
    }
    assert_eq!(s.reads(), 1);
}

#[test]
fn a_slow_read_counts_from_its_end() {
    let s = Setup::new();
    let slow = "#!/bin/sh\nsleep 2; echo broken >&2; exit 1\n";
    std::fs::write(s.dir.path().join("claude"), slow).unwrap();
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    s.why(0.0, None);
    let tried = s.kept()["tried_at"].as_u64().unwrap();
    assert!(tried >= start.as_secs() + 2, "{tried}");
}

#[test]
fn equal_readings_are_one_entry_and_old_ones_go() {
    let s = Setup::new();
    let entries = || s.kept()["readings"].as_array().unwrap().len();
    for (used, entry) in [("10", 1), ("10", 1), ("11", 2)] {
        s.usage(Some(used), "");
        s.why(0.0, None);
        assert_eq!(entries(), entry, "{used}");
        s.later(301);
    }
    let first = &s.kept()["readings"][0];
    assert!(first["at"].as_i64().unwrap() - first["since"].as_i64().unwrap() >= 301);
    s.later(15 * 86400);
    s.usage(Some("12"), "");
    s.why(0.0, None);
    assert_eq!(entries(), 1);
}

#[test]
fn a_reset_without_a_year_is_the_next_one() {
    let at = |now: &str, text: &str| reset(now, text, "+0 days");
    let december = "2026-12-23T17:00:00.000Z";
    for (text, want) in [
        ("Dec 29, 9:50pm", Some("2026-12-29T21:50:00Z")),
        ("Dec 30 at 12am", Some("2026-12-30T00:00:00Z")),
        ("Dec 23 at 12:05pm", Some("2026-12-23T12:05:00Z")),
        ("Jan 11", Some("2027-01-11T00:00:00Z")),
        ("", None),
        ("soon", None),
    ] {
        assert_eq!(at(december, text).as_deref(), want, "{text}");
    }
    let new_year = at("2027-01-01T00:10:00.000Z", "Dec 31 at 11:50pm");
    assert_eq!(new_year.as_deref(), Some("2026-12-31T23:50:00Z"));
}
