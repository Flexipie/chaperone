//! `plans` (#493) through the binary, with fake tools first on `PATH`: each
//! logs a line, then runs `<name>.sh`.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

const CLAUDE: &str = "cat <<'E'
Current session: 9% used · 2h 15m of 5h · resets Jan 11 at 7:50pm (UTC)
Current week (all models): 2.5% used · resets Jan 12 at 12am (UTC)
Current week (Fable): 40% used · resets Jan 12 at 12am (UTC)
E";

struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    fn new(config: &str) -> Setup {
        let s = Setup {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::write(s.path("plans.toml"), config).unwrap();
        for name in ["claude", "codex", "agy", "team", "server"] {
            let d = s.dir.path().display();
            let script = format!("#!/bin/sh\necho x >> {d}/{name}.log\n. {d}/{name}.sh\n");
            std::fs::write(s.path(name), script).unwrap();
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(s.path(name), mode).unwrap();
            s.tool(name, "echo broken >&2; exit 1");
        }
        assert!(s.run(&["migrate"]).status.success());
        s
    }

    fn path(&self, f: &str) -> PathBuf {
        self.dir.path().join(f)
    }

    fn tool(&self, name: &str, script: &str) {
        std::fs::write(self.path(&format!("{name}.sh")), script).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        let path = std::env::var("PATH").unwrap();
        Command::new(BIN)
            .arg("--db")
            .arg(self.path("ledger.db"))
            .args(args)
            .env("PATH", format!("{}:{path}", self.dir.path().display()))
            .output()
            .unwrap()
    }

    fn rows(&self, args: &[&str]) -> Vec<Value> {
        let out = self.run(&[&["plans", "--json"], args].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["data"]["items"].as_array().unwrap().clone()
    }

    fn calls(&self, name: &str) -> usize {
        let log = std::fs::read_to_string(self.path(&format!("{name}.log")));
        log.unwrap_or_default().lines().count()
    }

    /// Sets when every kept reading was read.
    fn read_at(&self, at: &str) {
        let kept = self.path("plans-last.json");
        let mut rows: Value = serde_json::from_slice(&std::fs::read(&kept).unwrap()).unwrap();
        for row in rows.as_array_mut().unwrap() {
            row["read_at"] = json!(at);
        }
        std::fs::write(kept, rows.to_string()).unwrap();
    }
}

const WORK: &str = "machine = 'mac'\n[[account]]\ntool = 'claude'\nname = 'work'\n";

fn lefts(row: &Value) -> Vec<(&str, f64, bool)> {
    let windows = row["windows"].as_array().unwrap().iter();
    windows
        .map(|w| {
            let name = w["name"].as_str().unwrap();
            let one_model = w["one_model"].as_bool().unwrap();
            (name, w["left_percent"].as_f64().unwrap(), one_model)
        })
        .collect()
}

#[test]
fn each_tools_answer_is_read() {
    let s = Setup::new(&format!(
        "{WORK}[[account]]\ntool = 'codex'\nname = 'own'\n[[account]]\ntool = 'google'\nname = 'own'\n"
    ));
    s.tool("claude", CLAUDE);
    s.tool(
        "codex",
        r#"while read -r l; do case "$l" in *rateLimits*) echo '{"id":2,"result":{"rateLimits":{
"primary":{"usedPercent":33,"windowDurationMins":10080,"resetsAt":1800373569},"secondary":null}}}' | tr -d '\n'; echo;; esac; done"#,
    );
    s.tool(
        "agy",
        r#"echo '{"command":{"data":{"groups":[{"name":"Gemini Models","buckets":[
{"window":"5h","remaining_fraction":0.9,"reset_time":"2027-01-01T17:44:22Z"}]}]}}}'"#,
    );
    let rows = s.rows(&[]);
    assert_eq!(
        lefts(&rows[0]),
        [
            ("5 h", 91.0, false),
            ("week", 97.5, false),
            ("week (Fable)", 60.0, true)
        ]
    );
    assert_eq!(lefts(&rows[1]), [("week", 67.0, false)]);
    assert_eq!(rows[1]["windows"][0]["resets_at"], "2027-01-19T15:46:09Z");
    assert_eq!(lefts(&rows[2]), [("5 h", 90.0, false)]);
    assert!(
        rows.iter()
            .all(|r| r["error"].is_null() && r["age_secs"] == 0)
    );
}

/// Case failed-keeps-last, then case never-read.
#[test]
fn a_failed_read_keeps_the_last_reading_and_says_why() {
    let s = Setup::new(WORK);
    let never = &s.rows(&[])[0];
    assert_eq!(
        (&never["windows"], &never["read_at"]),
        (&json!([]), &Value::Null)
    );
    assert_eq!(never["error"], "claude /usage: broken");

    s.tool("claude", CLAUDE);
    let good = s.rows(&[]).remove(0);
    s.read_at("2026-01-01T00:00:00.000Z");
    s.tool("claude", "echo broken >&2; exit 1");
    let stale = s.rows(&[]).remove(0);
    assert_eq!(stale["windows"], good["windows"]);
    assert_eq!(stale["read_at"], "2026-01-01T00:00:00.000Z");
    assert!(stale["age_secs"].as_i64().unwrap() > 86400);
    let text = String::from_utf8(s.run(&["plans"]).stdout).unwrap();
    assert!(
        text.contains("ago, cannot be read: claude /usage: broken"),
        "{text}"
    );
}

/// Case no-week-line.
#[test]
fn a_claude_answer_without_its_week_limit_is_an_error() {
    let s = Setup::new(WORK);
    s.tool("claude", "echo 'Current session: 0% used'");
    let row = &s.rows(&[])[0];
    assert_eq!(row["windows"], json!([]));
    assert!(row["error"].as_str().unwrap().contains("no week limit"));
}

/// Case remote-never-read, then a remote that answered once.
#[test]
fn an_unreachable_machine_keeps_its_last_rows() {
    let s = Setup::new(
        "machine = 'mac'\n[[remote]]\nmachine = 'server'\ncommand = ['server', 'plans']\n",
    );
    let never = s.rows(&[]);
    assert_eq!(never.len(), 1);
    assert_eq!(
        (&never[0]["machine"], &never[0]["name"]),
        (&json!("server"), &Value::Null)
    );
    assert_eq!(never[0]["error"], "server: broken");

    s.tool(
        "server",
        r#"echo '{"data":{"items":[{"machine":"x","tool":"codex","name":"spare","shared":true,
"windows":[],"read_at":"2026-01-01T00:00:00.000Z","error":null,"lane_tokens":null}]}}'"#,
    );
    let good = s.rows(&[]);
    assert_eq!(
        (&good[0]["machine"], &good[0]["error"]),
        (&json!("server"), &Value::Null)
    );
    s.tool(
        "server",
        "echo '{\"error\":{\"message\":\"no plans here\"}}' >&2; exit 2",
    );
    let stale = s.rows(&[]);
    assert_eq!((stale.len(), &stale[0]["name"]), (1, &json!("spare")));
    assert_eq!(stale[0]["error"], "server: no plans here");
}

/// A machine that names this one back is asked for its own accounts only.
#[test]
fn two_machines_that_name_each_other_stop() {
    let list = |machine: &str, other: &str| {
        format!(
            "{}[[remote]]\nmachine = '{other}'\ncommand = ['{other}', 'plans', '--json']\n",
            WORK.replace("'mac'", &format!("'{machine}'"))
        )
    };
    let (s, server) = (
        Setup::new(&list("mac", "server")),
        Setup::new(&list("server", "mac")),
    );
    s.tool("claude", CLAUDE);
    let db = server.path("ledger.db");
    s.tool(
        "server",
        &format!("exec '{BIN}' --db '{}' \"$@\"", db.display()),
    );
    let rows = s.rows(&[]);
    let machines: Vec<&Value> = rows.iter().map(|r| &r["machine"]).collect();
    assert_eq!(machines, ["mac", "server"]);
    assert_eq!(rows[1]["error"], Value::Null);
    assert_eq!(s.calls("server"), 1);

    assert_eq!(s.rows(&["--local"]).len(), 1);
    s.tool("server", "echo broken >&2; exit 1");
    let stale = &s.rows(&[])[1];
    assert_eq!(
        (&stale["name"], &stale["error"]),
        (&json!("work"), &json!("server: broken"))
    );
    assert_eq!(lefts(stale), lefts(&rows[1]));
}

/// Case teammates-hidden.
#[test]
fn a_team_account_shows_only_when_listed() {
    let s = Setup::new(
        "machine = 'mac'\nteam_command = ['team', 'left']\n[[account]]\ntool = 'google'\n\
         name = 'spare'\nshared = true\nteam_user = 'spare'\n[[account]]\ntool = 'codex'\n\
         name = 'me'\nteam_user = 'me'\n",
    );
    s.tool(
        "team",
        r#"echo '[{"user":"mate","tool":"gemini","left":{"Ok":[{"name":"week","percent":5,"resets":"","one_model":false}]}},
{"user":"spare","tool":"gemini","left":{"Ok":[{"name":"week","percent":12.0,"resets":"","one_model":false}]}},
{"user":"me","tool":"codex","left":null}]'"#,
    );
    let rows = s.rows(&[]);
    assert_eq!(lefts(&rows[0]), [("week", 12.0, false)]);
    assert_eq!(rows[0]["shared"], true);
    assert_eq!(rows[1]["error"], "the team command has no reading for me");
    assert_eq!(rows.len(), 2);
    assert!(!json!(rows).to_string().contains("mate"));
    assert_eq!(s.calls("team"), 1);
}

/// Case max-age.
#[test]
fn a_recent_reading_is_used_within_max_age() {
    let s = Setup::new(WORK);
    s.tool("claude", CLAUDE);
    s.rows(&[]);
    s.rows(&["--max-age", "600"]);
    assert_eq!(s.calls("claude"), 1);
    s.read_at("2026-01-01T00:00:00.000Z");
    s.rows(&["--max-age", "600"]);
    assert_eq!(s.calls("claude"), 2);
}

/// Case no-list.
#[test]
fn a_missing_or_unknown_list_is_refused() {
    let s = Setup::new("machine = 'mac'\n[[account]]\ntool = 'llama'\nname = 'x'\n");
    let refused = |why: &str| {
        let out = s.run(&["plans"]);
        let v: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(v["error"]["code"], "invalid_input");
        let message = v["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("plans.toml") && message.contains(why),
            "{message}"
        );
    };
    refused("llama");
    std::fs::remove_file(s.path("plans.toml")).unwrap();
    refused("No such file");
}

/// A lane's reading (`claude-usage/`) counts as this account's when it is the newer one.
#[test]
fn a_newer_reading_by_a_lane_is_used_without_asking_claude() {
    let s = Setup::new(&format!("{WORK}config_dir = '/nowhere/claude'\n"));
    std::fs::create_dir(s.path("claude-usage")).unwrap();
    // The start of `printf /nowhere/claude | sha256sum`.
    let file = s.path("claude-usage/8c29d86930ea6d72.json");
    let lane_read = |secs_ago: u64, left: u32| {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let window =
            json!({"name": "week", "left_percent": left, "resets_at": null, "one_model": false});
        let at = now - secs_ago;
        let kept = json!({"login": "/nowhere/claude", "name": null, "tried_at": at, "error": null,
            "readings": [{"since": at, "at": at, "windows": [window]}]});
        std::fs::write(&file, kept.to_string()).unwrap();
    };
    lane_read(60, 30);
    assert_eq!(
        lefts(&s.rows(&["--max-age", "300"])[0]),
        [("week", 30.0, false)]
    );
    lane_read(200, 70);
    assert_eq!(
        lefts(&s.rows(&["--max-age", "300"])[0]),
        [("week", 30.0, false)]
    );
    assert_eq!(s.calls("claude"), 0);
}
