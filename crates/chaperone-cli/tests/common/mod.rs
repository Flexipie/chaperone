//! Shared by the CLI's integration tests.

mod program;

use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

#[allow(unused_imports)]
pub use program::{boxed_program, program};

/// Restamps lane `id` in the ledger at `db` with `pipeline`, as a lane
/// claimed while it was the default.
/// A retired pipeline this binary no longer carries gets a made-up hash.
#[allow(dead_code)]
pub fn restamp(db: &Path, id: i64, pipeline: &str) {
    let doc = chaperone_core::pipeline::by_id(pipeline);
    rusqlite::Connection::open(db)
        .unwrap()
        .execute(
            "UPDATE lanes SET pipeline_id = ?1, pipeline_hash = ?2 WHERE id = ?3",
            rusqlite::params![pipeline, doc.map_or("retired", |d| &d.hash), id],
        )
        .unwrap();
}

#[allow(dead_code)]
pub fn let_go(db: &Path, who: &str, id: &str) {
    let run = |args: &[&str]| -> serde_json::Value {
        let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
            .arg("--db")
            .arg(db)
            .args(args)
            .args(["--agent", who, "--session", who])
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let at = run(&["work", "cancel", id])["data"]["updated_at"].take();
    let at = at.as_str().unwrap();
    let reopen = ["work", "update", id, "--status", "queued"];
    let item = run(&[&reopen[..], &["--expected-updated-at", at]].concat());
    assert_eq!(item["data"]["session"], serde_json::Value::Null);
}

#[allow(dead_code)]
pub fn unstamp(db: &Path, id: i64) {
    let db = rusqlite::Connection::open(db).unwrap();
    db.execute("UPDATE lanes SET pipeline_id = NULL WHERE id = ?1", [id])
        .unwrap();
}

/// The caller's `PATH` with the real git's directory first: macOS's
/// `/usr/bin/git` is an xcrun shim that triples the cost of a call (#469).
/// Unchanged where `xcrun` names no git.
#[allow(dead_code)]
pub fn path() -> &'static str {
    static PATH: LazyLock<String> = LazyLock::new(|| {
        let path = std::env::var("PATH").unwrap();
        let found = Command::new("xcrun").args(["-f", "git"]).output();
        let git = found.ok().filter(|out| out.status.success());
        let git = git.map(|out| String::from_utf8(out.stdout).unwrap());
        match git
            .as_deref()
            .and_then(|git| Path::new(git.trim()).parent())
        {
            Some(dir) => format!("{}:{path}", dir.display()),
            None => path,
        }
    });
    &PATH
}

#[allow(dead_code)]
pub fn git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.env("PATH", path()).arg("-C").arg(dir);
    cmd.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
    let out = cmd.args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[allow(dead_code)]
pub fn git_with(dir: &Path, args: &[&str], files: &[(&str, &[u8])]) -> String {
    for (path, bytes) in files {
        std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        std::fs::write(dir.join(path), bytes).unwrap();
    }
    git(dir, args)
}

#[allow(dead_code)]
pub fn gh_views(views: &Path) -> String {
    let views = views.display();
    format!(
        r#"[ "$2" = graphql ] || exec cat {views}-$3.json
out= bad=0
for a in $(echo "$4" | sed -n 's/^\(p[0-9]*\):.*pullRequest(number: \([0-9]*\)).*/\1:\2/p'); do
v=$(cat {views}-${{a#*:}}.json 2>/dev/null) || {{ v=null bad=1; }}
out="$out,\"${{a%%:*}}\":{{\"pullRequest\":$v}}"
done
echo "{{\"data\":{{${{out#,}}}}}}"
[ $bad = 0 ] || {{ echo "gh: Could not resolve to a PullRequest" >&2; exit 1; }}"#
    )
}

/// The tools in `.cargo/no-network` fail on purpose, so no test reaches the network through them (#623).
#[allow(dead_code)]
pub fn bare_path(bin: &Path) -> String {
    let fail = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.cargo/no-network");
    format!("{}:{fail}:/usr/bin:/bin", bin.display())
}

/// `.cargo/test-runner` unsets these before a test starts (#685).
#[allow(dead_code)]
pub const SESSION: [&str; 4] = [
    "DAISY_AGENT",
    "DAISY_SESSION",
    "CHAPERONE_WORK",
    "CHAPERONE_ORCHESTRATOR",
];

/// `bin args` with a terminal on its input, which `script` makes. What it
/// prints, errors too, is this command's stdout.
#[allow(dead_code)]
pub fn in_terminal(bin: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new("script");
    if cfg!(target_os = "macos") {
        cmd.args(["-q", "/dev/null", bin]).args(args);
    } else {
        let words = [&[bin], args].concat();
        let words: Vec<_> = words.iter().map(|w| format!("'{w}'")).collect();
        cmd.args(["-qec", &words.join(" "), "/dev/null"]);
    }
    cmd.stdin(std::process::Stdio::null());
    cmd
}

#[allow(dead_code)]
pub fn typed_after_a_question(db: &Path) -> i64 {
    use chaperone_core::checks::{AskInput, AttentionInput};
    use chaperone_core::ledger::{Actor, Ledger};
    let ledger = Ledger::open(db).unwrap();
    let actor = Actor {
        agent: Some("lane".into()),
        session: Some("lane".into()),
    };
    let record = |input| ledger.attention_record(&actor, &input);
    let asked = AttentionInput {
        work: 1,
        kind: "asked".into(),
        by: "owner".into(),
        reason: Some("question.scope".into()),
        note: Some("Cut it?".into()),
        ask: Some(AskInput {
            recommendation: "yes".into(),
            options: Vec::new(),
            blocks: "all".into(),
            link: None,
        }),
        ..AttentionInput::default()
    };
    let id = record(asked).unwrap().unwrap().event_id;
    let typed = AttentionInput {
        work: 1,
        kind: "prompted".into(),
        by: "owner".into(),
        body: Some("Yes.".into()),
        ..AttentionInput::default()
    };
    record(typed).unwrap().unwrap();
    id
}

/// As `/usage` writes a day: `Dec 29`.
#[allow(dead_code)]
pub fn in_days(days: u8) -> String {
    let sql = "SELECT substr('JanFebMarAprMayJunJulAugSepOctNovDec', 3 * strftime('%m', at) - 2, 3)
        || ' ' || strftime('%d', at) FROM (SELECT datetime('now', '+' || ?1 || ' days') AS at)";
    let sqlite = rusqlite::Connection::open_in_memory().unwrap();
    sqlite.query_row(sql, [days], |r| r.get(0)).unwrap()
}
