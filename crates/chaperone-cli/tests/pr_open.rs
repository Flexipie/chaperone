mod common;

use std::path::PathBuf;
use std::process::Command;

use chaperone_core::ledger::{Actor, Applied, EventKind, Ledger, Mutation};
use common::git_with as git;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

const BASE: &str = "api repos/{owner}/{repo}/pulls?state=open&head={owner}%3Afeat \
                    --jq .[0].base.ref // \"\"\n";
const EDIT: &str = "api repos/o/r/pulls/7 -X PATCH --silent --input -\n";

struct Lane {
    dir: tempfile::TempDir,
    db: PathBuf,
    wt: PathBuf,
}

impl Lane {
    fn patch(&self) -> Value {
        serde_json::from_str(&self.file("patch.json")).unwrap()
    }

    /// `chaperone <args>` as session `who`: the exit code, and `data` on
    /// success or `error` on a refusal.
    fn run(&self, who: &str, args: &[&str]) -> (i32, Value) {
        let path = common::path();
        let bin = self.dir.path().join("bin");
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&self.db)
            .args(args)
            .args(["--agent", who, "--session", who])
            .env("PATH", format!("{}:{path}", bin.display()))
            .env("CHAPERONE_SLOT_DIR", self.dir.path().join("slots"))
            .env_remove("CHAPERONE_SLOT")
            .env("CHAPERONE_DAISY_CLI", bin.join("daisy"))
            .output()
            .unwrap();
        if let Ok(sent) = std::fs::read(self.dir.path().join("patch.json"))
            && args.starts_with(&["pr", "open"])
        {
            let sent: Value = serde_json::from_slice(&sent).unwrap();
            std::fs::write(
                self.dir.path().join("body.md"),
                sent["body"].as_str().unwrap(),
            )
            .unwrap();
        }
        let ok = out.status.success();
        let v: Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr }).unwrap();
        (
            out.status.code().unwrap(),
            v[if ok { "data" } else { "error" }].clone(),
        )
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
    }

    /// Where `feat` is in the bare origin, empty when it has none.
    fn pushed(&self) -> String {
        let args = ["for-each-ref", "--format=%(objectname)", "refs/heads/feat"];
        git(&self.dir.path().join("origin.git"), &args, &[])
    }

    /// The lane's `pr.opened` events, as their head_sha.
    fn opened(&self) -> Vec<String> {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        let sql = "SELECT payload_json->>'head_sha' FROM events WHERE kind = 'pr.opened'";
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }
}

fn lane(create: &[&str], pr: &str) -> Lane {
    let dir = tempfile::tempdir().unwrap();
    let (db, wt, bin) = (
        dir.path().join("ledger.db"),
        dir.path().join("wt"),
        dir.path().join("bin"),
    );
    std::fs::create_dir_all(wt.join(".chaperone")).unwrap();
    std::fs::create_dir(&bin).unwrap();
    let (log, body) = (dir.path().join("gh.log"), dir.path().join("body.md"));
    let (opened, title) = (dir.path().join("opened"), dir.path().join("title"));
    let base = dir.path().join("base");
    let origin = dir.path().join("origin.git");
    let origin = origin.to_str().unwrap();
    let (offline, moves) = (dir.path().join("offline"), dir.path().join("moves"));
    let patch = dir.path().join("patch.json");
    let gh = bin.join("gh");
    common::program(
        &gh,
        format!(
            "echo \"$*\" >> {log:?}\ncase $2 in\n\
             graphql) [ -e {offline:?} ] && exit 1\n\
             b=$(echo \"$4\" | sed -n 's|.*refs/heads/\\([a-z]*\\).*|\\1|p'); b=${{b:-main}}\n\
             echo $b $(git -C {origin:?} rev-parse $b);;\n\
             list) \
             cat {opened:?} 2>/dev/null;;\n\
             repos/*/pulls\\?*) [ -e {moves:?} ] && git -C {wt:?} update-ref refs/remotes/origin/main feat\n\
             b=${{2##*%3A}}; f={base:?}; [ $b = feat ] || f=$f-$b\n\
             if [ -e $f ]; then cat $f; grep -qx fail $f && exit 1; elif [ $b = feat ]; then echo main; fi;;\n\
             repos/*/compare/*) [ -e {offline:?} ] && {{ echo no route >&2; exit 1; }}\n\
             c=$(echo ${{2##*/compare/}} | sed s/%23/#/); git -C {origin:?} merge-base --is-ancestor ${{c%%...*}} ${{c#*...}} \\\n\
             && echo identical || echo diverged;;\n\
             repos/*/pulls/7) cat > {patch:?};;\n\
             create) cat > {body:?}; echo https://github.com/o/r/pull/7 > {opened:?}; exit 1;;\n\
             edit) cat > {body:?};;\nuser) echo me;;\nview) cat {title:?};;\nesac\nexit 0\n"
        ),
    );
    git(
        dir.path(),
        &["init", "-q", "--bare", "-b", "main", origin],
        &[],
    );
    let profile = format!(
        "[tests]\ncommands = [[\"test\", \"!\", \"-e\", \"FAIL\"]]\n[assets]\nglobs = [\"*.png\"]\n{pr}"
    );
    let profile = (".chaperone/profile.toml", profile.as_bytes());
    let files: &[(&str, &[u8])] = &[("lib.rs", b"a\n"), profile];
    git(&wt, &["init", "-q", "-b", "main"], files);
    git(&wt, &["add", "."], &[]);
    git(&wt, &["commit", "-qm", "base"], &[]);
    git(&wt, &["remote", "add", "origin", origin], &[]);
    git(&wt, &["push", "-q", "origin", "main"], &[]);
    git(&wt, &["checkout", "-qb", "feat"], &[]);
    git(&wt, &["commit", "-qam", "feat"], &[("lib.rs", b"a\nb\n")]);
    let migrate = Command::new(BIN)
        .arg("--db")
        .arg(&db)
        .arg("migrate")
        .status();
    assert!(migrate.unwrap().success());
    let lane = Lane { dir, db, wt };
    let wt = lane.wt.to_str().unwrap();
    let claim = ["work", "claim", "1", "--worktree", wt, "--branch", "feat"];
    let create = [&["work", "create", "--title", "t"], create].concat();
    assert_eq!(lane.run("lane", &create).0, 0);
    assert_eq!(lane.run("lane", &claim).0, 0);
    lane
}

/// A passing lane's commit is pushed and its PR created; a PR created and
/// not recorded is found on the next run, which replays the checks, edits
/// its body of ledger facts and records it once on the head. A run after
/// that edits the PR the lane holds and records nothing.
#[test]
fn pr_open_creates_the_pr_from_ledger_facts() {
    let lane = lane(&[], "");
    let head = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    let open = ["pr", "open", "--work", "1"];
    let (code, err) = lane.run("lane", &open);
    assert_eq!((code, &err["code"]), (1, &json!("internal")), "{err}");
    assert_eq!(lane.pushed(), head);
    let list = "pr list --head feat --json url --jq .[0].url\n";
    let create = "pr create --base main --head feat --title t --body-file -\n";
    assert_eq!(lane.file("gh.log"), [list, create].concat());
    assert!(lane.opened().is_empty());

    let (code, out) = lane.run("lane", &open);
    assert_eq!(code, 0, "{out}");
    let steps = out["steps"].as_array().unwrap().iter();
    let steps: Vec<_> = steps.map(|s| (&s["check"], &s["replayed"])).collect();
    assert_eq!(steps, [(&json!("diff"), &json!(true))]);
    assert_eq!(
        (&out["pr"], &out["head"], &out["created"]),
        (&json!("o/r#7"), &json!(head), &json!(false))
    );
    let base = BASE;
    assert_eq!(
        lane.file("gh.log"),
        [list, create, base, list, EDIT].concat()
    );
    let body = "t\n\n- Risk: medium (\"lib.rs\" is not in [risk] low)\n\
         - How to revert: `git revert <the commit this PR merges as>`\n- Size: 1 code lines added, 0 removed, and 0 test lines in 1 files\n\
         - Comments and docs: not checked\n- Second review: none, as no whole review ran\n- Tests: left to CI\n\
         - Smoke: none\n- Tokens: none recorded\n\nMade by `chaperone pr open` from the ledger.\n";
    assert_eq!(lane.patch(), json!({ "body": body }));
    assert_eq!(lane.opened(), std::slice::from_ref(&head));

    assert_eq!(lane.run("lane", &open).0, 0);
    assert_eq!(
        lane.file("gh.log"),
        [list, create, base, list, EDIT, base, EDIT].concat()
    );
    assert_eq!(lane.opened(), [head]);
    assert_eq!(
        lane.run("lane", &[&open[..], &["--title", "new"]].concat())
            .0,
        0
    );
    assert_eq!(lane.patch(), json!({ "body": body, "title": "new" }));
}

#[test]
fn pr_open_says_which_model_gave_the_second_review() {
    let lane = lane(&[], "");
    let review = |extra: Value| {
        let p = json!({"check": "review", "producer": {"kind": "harness"}, "complete": true,
            "round": 1, "extra": extra});
        let conn = rusqlite::Connection::open(&lane.db).unwrap();
        let sql = "INSERT INTO events (lane_id, kind, payload_json, at) VALUES
            (1, 'check.finished', ?1, '2026-12-26T00:00:00.000Z')";
        conn.execute(sql, [p.to_string()]).unwrap();
        lane.run("lane", &["pr", "open", "--work", "1"]);
        lane.file("body.md")
    };
    let neon = json!({"reviewer": "agy", "model": "gemini-4-neon-high", "ran": true});
    let body = review(json!([neon]));
    let line = "\n- Second review: by gemini-4-neon-high (agy)\n";
    assert!(body.contains(line), "{body}");
    let body = review(json!([]));
    let line = "\n- Second review: none; no second reviewer is set up\n";
    assert!(body.contains(line), "{body}");
    let body = review(json!([
        {"reviewer": "agy", "ran": false, "skipped": "no answer in its last 3 runs"},
        {"reviewer": "cursor-agent", "ran": false, "error": "exit 1: the tool's words"},
    ]));
    let line = "\n- Second review: none; agy skipped, no answer in its last 3 runs; cursor-agent did not answer\n";
    assert!(body.contains(line), "{body}");
    assert!(!body.contains("the tool's words"), "{body}");
}

#[test]
fn pr_open_names_the_unreliable_tests() {
    let lane = lane(&[], "");
    let ran = |names: Value| {
        let p = json!({"check": "tests", "producer": {"kind": "harness"}, "outcome": "ran",
            "head_sha": "a".repeat(40), "result": "pass", "unreliable": names});
        let conn = rusqlite::Connection::open(&lane.db).unwrap();
        let sql = "INSERT INTO events (lane_id, kind, payload_json, at) VALUES
            (1, 'check.finished', ?1, '2026-12-26T00:00:00.000Z')";
        conn.execute(sql, [p.to_string()]).unwrap();
        lane.run("lane", &["pr", "open", "--work", "1"]);
        lane.file("body.md")
    };
    let body = ran(json!([]));
    assert!(!body.contains("Unreliable"), "{body}");
    let body = ran(json!(["it::flaky", "slow"]));
    let line = "\n- Tests: left to CI\n- Unreliable tests (failed, then passed when run once more by \
                themselves): `it::flaky` on aaaaaaa; `slow` on aaaaaaa\n";
    assert!(body.contains(line), "{body}");
}

#[test]
fn pr_open_names_the_smoke_that_was_not_run() {
    let lane = lane(&[], "");
    let p = json!({"check": "smoke", "producer": {"kind": "harness"}, "outcome": "ran",
        "head_sha": git(&lane.wt, &["rev-parse", "feat"], &[]), "result": "pass",
        "not_run": [{"name": "mac", "why": "needs macos, this machine is linux"}]});
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let sql = "INSERT INTO events (lane_id, kind, payload_json, at) VALUES
        (1, 'check.finished', ?1, '2026-12-26T00:00:00.000Z')";
    conn.execute(sql, [p.to_string()]).unwrap();
    lane.run("lane", &["pr", "open", "--work", "1"]);
    let body = lane.file("body.md");
    let line = "harness run pass; not run: mac needs macos, this machine is linux\n";
    assert!(body.contains(line), "{body}");

    git(&lane.wt, &["add", "."], &[("docs/n.md", b"x\n")]);
    git(&lane.wt, &["commit", "-qm", "docs"], &[]);
    lane.run("lane", &["pr", "open", "--work", "1"]);
    let body = lane.file("body.md");
    let line = "- Smoke: not run: mac needs macos, this machine is linux\n";
    assert!(body.contains(line), "{body}");
}

/// `lane` with `feat` rebuilt on a branch `lower`, pushed when `push`.
fn stacked(create: &[&str], push: &[&str]) -> Lane {
    let lane = lane(create, "");
    let wt = &lane.wt;
    git(
        wt,
        &["checkout", "-qb", "lower", "main"],
        &[("low.rs", b"x\ny\n")],
    );
    git(wt, &["add", "low.rs"], &[]);
    git(wt, &["commit", "-qm", "lower"], &[]);
    git(wt, &["checkout", "-qB", "feat"], &[]);
    git(wt, &["commit", "-qam", "feat"], &[("lib.rs", b"a\nb\n")]);
    if !push.is_empty() {
        git(wt, &[&["push", "-q", "origin"], push].concat(), &[]);
    }
    lane
}

/// Lane 1's `check run diff` after the fake gh's PR on `feat` is `base`:
/// its exit, `[base, files, code_lines]` and its output.
fn diff(lane: &Lane, base: &str) -> (i32, Value, Value) {
    std::fs::write(lane.dir.path().join("base"), base).unwrap();
    let (code, out) = lane.run("lane", &["check", "run", "diff", "--work", "1"]);
    let p = &out["payload"];
    (code, json!([p["base"], p["files"], p["code_lines"]]), out)
}

/// A stack's second layer: `feat` on `lower`, both on origin. With no open
/// PR on either it measures against main as before; with one on `lower`
/// only, or its own based on `lower`, its own commit only, and its own on
/// `main` main again. A failed gh call, or a base this clone has not
/// fetched, refuses.
#[test]
fn a_stacked_layer_diffs_against_its_prs_base() {
    let lane = stacked(&[], &["lower", "feat"]);
    let diff = |base: &str| diff(&lane, base);
    assert_eq!(diff("").1, json!(["origin/main", 2, 3]));
    let lower = lane.dir.path().join("base-lower");
    std::fs::write(&lower, "main\n").unwrap();
    let (code, got, out) = diff("");
    assert_eq!(code, 0, "{out}");
    assert_eq!(got, json!(["refs/remotes/origin/lower", 1, 1]));
    std::fs::write(&lower, "fail\n").unwrap();
    let (code, _, err) = diff("");
    assert_eq!((code, &err["code"]), (1, &json!("internal")), "{err}");
    let (code, got, out) = diff("lower\n");
    assert_eq!(code, 0, "{out}");
    assert_eq!(got, json!(["refs/remotes/origin/lower", 1, 1]));
    assert_eq!(diff("main\n").1, json!(["origin/main", 2, 3]));
    let (code, _, err) = diff("fail\n");
    assert_eq!((code, &err["code"]), (1, &json!("internal")), "{err}");
    let (code, _, err) = diff("gone\n");
    let says = err["message"].as_str().unwrap();
    assert!(code == 1 && says.contains("git fetch origin gone"), "{err}");
}

/// A layer with no PR, its ledger parent (the open item below it in its
/// lane) on `lower`: refused while `lower` is not on origin, then measured
/// against it; once the parent is cancelled, against main.
#[test]
fn a_layer_with_no_pr_diffs_against_its_ledger_parent() {
    let lane = stacked(&["--lane", "L", "--lane-pos", "2"], &[]);
    let create = [
        "work",
        "create",
        "--title",
        "p",
        "--lane",
        "L",
        "--lane-pos",
        "1",
    ];
    let (code, parent) = lane.run("lane", &create);
    assert_eq!(code, 0, "{parent}");
    let at = parent["updated_at"].as_str().unwrap();
    let update = [
        "work",
        "update",
        "2",
        "--branch",
        "lower",
        "--expected-updated-at",
        at,
    ];
    assert_eq!(lane.run("lane", &update).0, 0);
    let (code, _, err) = diff(&lane, "");
    let says = err["message"].as_str().unwrap();
    assert!(
        code == 1 && says.contains("git fetch origin lower"),
        "{err}"
    );
    git(&lane.wt, &["push", "-q", "origin", "lower"], &[]);
    let (code, got, out) = diff(&lane, "");
    assert_eq!(code, 0, "{out}");
    assert_eq!(got, json!(["refs/remotes/origin/lower", 1, 1]));
    let cancel = ["work", "cancel", "2", "--reason", "r"];
    let (code, out) = lane.run("lane", &cancel);
    assert_eq!(code, 0, "{out}");
    assert_eq!(diff(&lane, "").1, json!(["origin/main", 2, 3]));
}

/// A dirty worktree and a diff with a file git counts no lines of are each
/// refused before any push or gh call. A waiver's arguments are checked:
/// the lane's size waiver carries no lines, the owner's does.
#[test]
fn pr_open_refuses_what_cannot_pass() {
    let lane = lane(&[], "");
    common::restamp(&lane.db, 1, "lean7");
    let refused = |says: &str| {
        let (code, err) = lane.run("lane", &["pr", "open", "--work", "1"]);
        assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
        let message = err["message"].as_str().unwrap();
        assert!(message.contains(says), "{message}");
        assert_eq!((lane.file("gh.log") + &lane.pushed()), "");
    };
    std::fs::write(lane.wt.join("stray.rs"), "x\n").unwrap();
    refused("clean at the tip of the lane's branch");
    std::fs::remove_file(lane.wt.join("stray.rs")).unwrap();
    let waive = [
        "check", "waive", "size", "--work", "1", "--lines", "500", "--reason", "r",
    ];
    let (code, err) = lane.run("lane", &waive);
    assert_eq!(code, 1, "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("carries no lines"),
        "{err}"
    );
    let no_lines = ["check", "waive", "size", "--work", "1", "--reason", "r"];
    let review_lines = [
        "check", "waive", "review", "--work", "1", "--lines", "5", "--reason", "r",
    ];
    let two_lines = [&waive[..8], &["a\nb"]].concat();
    let no_rounds = ["check", "waive", "rounds", "--work", "1", "--reason", "r"];
    let review_rounds = [
        "check", "waive", "review", "--work", "1", "--rounds", "2", "--reason", "r",
    ];
    for (args, says) in [
        (&no_lines[..], "from anyone else, lines"),
        (&review_lines[..], "--lines goes with size only"),
        (&no_rounds[..], "check waive rounds needs --rounds"),
        (&review_rounds[..], "--rounds goes with rounds only"),
        (&two_lines[..], "one non-blank line"),
    ] {
        let message = lane.run("owner", args).1["message"].to_string();
        assert!(message.contains(says), "{message}");
    }
    assert_eq!(lane.run("owner", &waive).0, 0);
    git(&lane.wt, &["add", "blob"], &[("blob", b"\0\x01")]);
    git(&lane.wt, &["commit", "-qm", "blob"], &[]);
    refused("1 uncounted (binary) files");
}

/// The body lists the tests the commit removed or weakened, a file's kinds
/// together with the reason its trailer gives.
#[test]
fn pr_open_lists_the_test_changes() {
    let lane = lane(&[], "");
    let tests =
        "#[test]\nfn a() {\n    assert!(x());\n}\n\n#[test]\nfn b() {\n    assert!(y());\n}\n";
    let kept = "#[test]\n#[ignore]\nfn b() {\n    assert!(y());\n}\n";
    git(
        &lane.wt,
        &["checkout", "-q", "main"],
        &[("t.rs", tests.as_bytes())],
    );
    git(&lane.wt, &["add", "t.rs"], &[]);
    git(&lane.wt, &["commit", "-qm", "tests"], &[]);
    git(&lane.wt, &["push", "-q", "origin", "main"], &[]);
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    git(&lane.wt, &["merge", "-q", "--no-edit", "main"], &[]);
    let message = "less\n\nTest-change: t.rs a is gone, b is slow";
    let files: &[(&str, &[u8])] = &[("t.rs", kept.as_bytes())];
    git(&lane.wt, &["commit", "-qam", message], files);
    // The fake's first `pr create` opens #7 and fails.
    let (_, err) = lane.run("lane", &["pr", "open", "--work", "1"]);
    let line = "- Test changes: skip_added, test_removed `t.rs` (a is gone, b is slow)\n";
    let body = lane.file("body.md");
    assert!(body.contains(line), "{err} {body}");
}

#[test]
fn pr_open_counts_added_lines_and_refuses_no_size() {
    let lane = lane(&[], "");
    common::restamp(&lane.db, 1, "lean7");
    let old = "x\n".repeat(400);
    git(
        &lane.wt,
        &["checkout", "-q", "main"],
        &[("old.rs", old.as_bytes())],
    );
    git(&lane.wt, &["add", "old.rs"], &[]);
    git(&lane.wt, &["commit", "-qm", "old"], &[]);
    git(&lane.wt, &["push", "-q", "origin", "main"], &[]);
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    git(&lane.wt, &["merge", "-q", "--no-edit", "main"], &[]);
    git(&lane.wt, &["rm", "-q", "old.rs"], &[]);
    let new = "y\n".repeat(50);
    git(&lane.wt, &["add", "new.rs"], &[("new.rs", new.as_bytes())]);
    git(&lane.wt, &["commit", "-qm", "cleanup"], &[]);
    let open = ["pr", "open", "--work", "1"];
    let (code, err) = lane.run("lane", &open);
    // The fake's first `pr create` opens #7 and fails.
    assert_eq!((code, &err["code"]), (1, &json!("internal")), "{err}");
    let size = "- Size: 51 code lines added, 400 removed, and 0 test lines in 3 files\n\
                - Comments and docs: not checked\n- Second review: none, as no whole review ran\n\
                - Tests: left to CI\n";
    assert!(
        lane.file("body.md").contains(size),
        "{}",
        lane.file("body.md")
    );

    let big = "z\n".repeat(401);
    let files: &[(&str, &[u8])] = &[("big.rs", big.as_bytes()), ("logo.png", b"\0\x01")];
    git(&lane.wt, &["add", "big.rs", "logo.png"], files);
    git(&lane.wt, &["commit", "-qm", "big"], &[]);
    let (code, out) = lane.run("lane", &open);
    assert_eq!(code, 0, "{out}");
    let steps = out["steps"].as_array().unwrap();
    assert!(steps.iter().all(|s| s["check"] == "diff"), "{out}");
    let size = "- Size: 452 code lines added, 400 removed, and 0 test lines in 5 files, \
                1 of them assets, over the cap of 400: no reason recorded\n";
    assert!(
        lane.file("body.md").contains(size),
        "{}",
        lane.file("body.md")
    );
    // The lane records its own size reason, which the owner can overturn.
    let reason = [
        "check",
        "waive",
        "size",
        "--work",
        "1",
        "--reason",
        "one migration",
    ];
    assert_eq!(lane.run("lane", &reason).0, 0);
    assert_eq!(lane.run("lane", &open).0, 0);
    let body = lane.file("body.md");
    assert!(
        body.contains("assets, over the cap of 400: one migration\n"),
        "{body}"
    );
    let listed = "- size reason by the lane: one migration (`chaperone check overturn size \
                  --work 1 --reason <why>` reopens it)\n";
    assert!(body.contains(listed), "{body}");
    let accept = [
        &reason[..5],
        &["--lines", "500", "--reason", "#1 asks for both"],
    ]
    .concat();
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    let lease = "INSERT INTO orchestrators (repo, path, max_context, session)
         SELECT coalesce(repo_slug, 'o/r'), '/', 1000, 'orchestrator' FROM lanes;
         UPDATE lanes SET repo_slug = coalesce(repo_slug, 'o/r')";
    conn.execute_batch(lease).unwrap();
    assert_eq!(lane.run("orchestrator", &accept).0, 0);
    assert_eq!(lane.run("lane", &open).0, 0);
    let body = lane.file("body.md");
    let listed = "- size of 500 lines accepted by orchestrator: #1 asks for both\n";
    assert!(body.contains(listed), "{body}");
    let overturn = [
        "check", "overturn", "size", "--work", "1", "--reason", "split it",
    ];
    assert!(
        lane.run("lane", &overturn).1["message"]
            .to_string()
            .contains("has held lane 1")
    );
    assert_eq!(lane.run("owner", &overturn).0, 0);
    let again = lane.run("lane", &reason).1["message"].to_string();
    assert!(again.contains("the owner overturned"), "{again}");
    assert_eq!(lane.run("lane", &open).0, 0);
    let body = lane.file("body.md");
    assert!(
        body.contains("over the cap of 400: no reason recorded\n"),
        "{body}"
    );
    assert!(!body.contains("size reason by the lane"), "{body}");
    git(&lane.wt, &["add", "blob"], &[("blob", b"\0\x01")]);
    git(&lane.wt, &["commit", "-qm", "blob"], &[]);
    let (code, err) = lane.run("lane", &open);
    assert_eq!(code, 1, "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("1 uncounted (binary) files"),
        "{err}"
    );
}

#[test]
fn pr_open_lists_the_findings_that_do_not_block() {
    let lane = lane(&[], "");
    let head = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    let ledger = Ledger::open(&lane.db).unwrap();
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    let rounds = [
        (
            "abc1234",
            json!([
                ["risk", "r", "lib.rs", 1],
                ["nit", "n", null, null],
                ["improvement", "i", "lib.rs", 2]
            ]),
        ),
        (
            &*head,
            json!([
                ["improvement", "i", "lib.rs", 2],
                ["question", "q", null, null],
                ["risk", "r2", null, null],
                ["nit", "w", null, null],
                ["nit", "f", null, null]
            ]),
        ),
    ];
    let mut covering = String::new();
    let mut first = String::new();
    for (sha, found) in rounds {
        let found = found.as_array().unwrap().iter().map(|f| {
            json!({"finding_key": f[1], "severity": f[0], "title": f[1], "body": "b",
                   "path": f[2], "line": f[3]})
        });
        let p = json!({"check": "review", "outcome": "ran", "head_sha": sha, "complete": true,
                       "producer": harness, "findings": found.collect::<Vec<_>>()});
        let m = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(1),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        };
        let actor = Actor {
            agent: Some("h".into()),
            session: Some("h".into()),
        };
        let at = "2026-11-27T00:00:00.000Z";
        let Applied::Committed(e) = ledger.apply(&actor, None, at, m).unwrap() else {
            panic!("not committed");
        };
        first = std::mem::replace(&mut covering, e.id.to_string());
    }
    // A Codex message: no cache write reported.
    let p = json!({"source": "parent", "message_id": "m1", "session_id": "s1",
                   "uncached_input": 5, "cache_read": 7, "cache_write": null, "output": 3,
                   "input_total": 12, "output_total": 3});
    let m = Mutation::Event {
        kind: EventKind::UsageReported,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(p).unwrap(),
    };
    let actor = Actor {
        agent: Some("lane".into()),
        session: Some("lane".into()),
    };
    let at = "2026-11-27T00:00:00.000Z";
    ledger.apply(&actor, Some("usage:1:m1"), at, m).unwrap();
    let waive = "--reason r --kind disproved --ref t.rs:1 --by owner".split(' ');
    let waive: Vec<_> = ["finding", "waive", &covering, "w"]
        .into_iter()
        .chain(waive)
        .collect();
    assert_eq!(lane.run("owner", &waive).0, 0);
    let waive: Vec<_> = waive
        .iter()
        .map(|a| if *a == "w" { "r2" } else { a })
        .collect();
    assert_eq!(lane.run("owner", &waive).0, 0);
    let at = "2026-11-27T00:00:01.000Z";
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("owner".into()),
    };
    for (event, key, why) in [(&covering, "i", None), (&first, "n", Some("real"))] {
        let p = json!({"check_event_id": event.parse::<i64>().unwrap(), "finding_key": key,
                       "status": "verified", "reason": why});
        let m = Mutation::Event {
            kind: EventKind::FindingUpdated,
            lane_id: Some(1),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        };
        let applied = ledger.apply(&owner, None, at, m).unwrap();
        assert!(matches!(applied, Applied::Committed(_)), "{applied:?}");
    }
    let defer = [
        "finding",
        "waive",
        &first,
        "r",
        "--kind",
        "deferred",
        "--ref",
        "#999",
        "--reason",
        "outside this slice",
        "--by",
        "owner",
    ];
    assert_eq!(lane.run("fresh", &defer).0, 0);
    let label = [
        "finding",
        "label",
        &covering,
        "q",
        "--outcome",
        "did_not_matter",
        "--reason",
        "only a wording choice",
    ];
    assert_eq!(lane.run("lane", &label).0, 0);
    // A nit fixed in the lane names a commit on its branch (#418).
    git(&lane.wt, &["checkout", "-qb", "other"], &[]);
    git(&lane.wt, &["commit", "-qam", "x"], &[("lib.rs", b"x\n")]);
    let foreign = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    let fixed = |commit: Option<&str>| {
        let args = ["finding", "label", &covering, "f", "--outcome", "fixed"];
        let commit = commit.map(|c| ["--commit", c]);
        let args = [&args[..], commit.as_ref().map_or(&[][..], |c| &c[..])].concat();
        lane.run("lane", &[&args[..], &["--reason", "renamed it"]].concat())
    };
    for (commit, said) in [
        (None, "names its commit"),
        (Some(&foreign[..]), "is not on lane 1's branch"),
        (Some("deadbeef"), "is not on lane 1's branch"),
        (Some("HEAD"), "is not 7 to 40 lowercase hex digits"),
    ] {
        let (code, err) = fixed(commit);
        assert_eq!(code, 1, "{commit:?}: {err}");
        assert!(err["message"].as_str().unwrap().contains(said), "{err}");
    }
    let (code, got) = fixed(Some(&head[..7]));
    assert_eq!((code, &got["payload"]["head_sha"]), (0, &json!(head)));
    assert_eq!(lane.run("lane", &["pr", "open", "--work", "1"]).0, 1);
    let open = format!(
        "- Smoke: none\n- Tokens: 5 fresh input, unknown cache write, 7 cache read, \
         3 output, in 1 sessions\n\nOpen findings, not blocking:\n\
         - nit: n: no outcome given (verified: real)\n\
         - improvement: i `lib.rs:2`: no outcome given\n\
         - question: q: did not matter: only a wording choice\n\
         - nit: f: fixed in {}: renamed it\n\nRisks left by decision:\n\
         - risk: r: deferred #999, decided by fresh: outside this slice \
         (`chaperone finding overturn {first} r --reason <why>` reopens it)\n\
         - risk: r2: disproved t.rs:1, decided by owner: r \
         (`chaperone finding overturn {covering} r2 --reason <why>` reopens it)\n\nMade by",
        &head[..7]
    );
    let open = open.as_str();
    let body = lane.file("body.md");
    assert!(body.contains(open), "{body}");
}

/// Daisy's PR review in the body (#349): none of it before one is recorded,
/// then its job, head and score and each finding with the lane's outcome,
/// and after a record of none, why.
#[test]
fn pr_open_shows_the_daisy_review() {
    let lane = lane(&[], "");
    let head = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    let open = ["pr", "open", "--work", "1"];
    lane.run("lane", &open);
    assert_eq!(lane.run("lane", &open).0, 0);
    assert!(!lane.file("body.md").contains("aisy review"));
    let view = json!({"ok": true, "data": {"job_id": 4, "source": "pr", "status": "posted",
        "done": true, "pr_ref": "o/r#7", "head_sha": head, "score": 6, "findings": [
            {"id": "f1", "severity": "blocker", "title": "b", "path": "lib.rs", "line": 2},
            {"id": "f2", "severity": "nit", "title": "n"}]}});
    let daisy = lane.dir.path().join("bin/daisy");
    common::program(&daisy, format!("echo '{view}'\n"));
    let (code, got) = lane.run("lane", &["reviews", "record", "--work", "1", "--job", "4"]);
    assert_eq!(code, 0, "{got}");
    let found = Ledger::open(&lane.db).unwrap().lane_findings(1).unwrap();
    let event = found[0].check_event_id.to_string();
    let label = [
        "finding",
        "label",
        &event,
        "f1",
        "--outcome",
        "fixed",
        "--reason",
        "fixed in abc1234",
    ];
    assert_eq!(lane.run("lane", &label).0, 0);
    assert_eq!(lane.run("lane", &open).0, 0);
    let shown = format!(
        "\nDaisy review: job 4 on {head}, score 6\n- blocker: b `lib.rs:2`: fixed: fixed in \
         abc1234\n- nit: n: no outcome given\n"
    );
    let body = lane.file("body.md");
    assert!(body.contains(&shown), "{body}");
    // A lane with no worktree has no head to record it on.
    assert_eq!(lane.run("lane", &["work", "create", "--title", "u"]).0, 0);
    let (code, err) = lane.run("lane", &["reviews", "record", "--work", "2", "--none", "x"]);
    assert_eq!(code, 1);
    assert!(
        err["message"].as_str().unwrap().contains("no worktree"),
        "{err}"
    );
    let none = [
        "reviews",
        "record",
        "--work",
        "1",
        "--none",
        "re-review not done in 20 min",
    ];
    assert_eq!(lane.run("lane", &none).0, 0);
    assert_eq!(lane.run("lane", &open).0, 0);
    let body = lane.file("body.md");
    let why = format!("{shown}\nNo daisy review of the head: re-review not done in 20 min\n");
    assert!(body.contains(&why), "{body}");
    // A newer review that gave no score: it is shown, and no reason is newer.
    let view = json!({"ok": true, "data": {"job_id": 5, "source": "pr", "status": "posted",
        "done": true, "pr_ref": "o/r#7", "head_sha": head, "findings": []}});
    common::program(&daisy, format!("echo '{view}'"));
    let (code, got) = lane.run("lane", &["reviews", "record", "--work", "1", "--job", "5"]);
    assert_eq!(code, 0, "{got}");
    assert_eq!(lane.run("lane", &open).0, 0);
    let body = lane.file("body.md");
    let unscored = format!("\nDaisy review: job 5 on {head}, score unknown\n\nMade by");
    assert!(body.contains(&unscored), "{body}");
}

/// A GitHub lane's body closes its issue: by its full key before the PR
/// exists, as `#N` once the PR is in the issue's repo, and always by its
/// full key from a PR in another repo.
#[test]
fn pr_open_closes_a_github_lanes_issue() {
    let open = ["pr", "open", "--work", "1"];
    for (issue, created, edited) in [
        ("o/r#5", "Closes o/r#5", "Closes #5"),
        ("x/y#5", "Closes x/y#5", "Closes x/y#5"),
    ] {
        let lane = lane(&["--source", "github", "--source-id", issue], "");
        let closes = |line: &str| format!("Tracker: {issue}\n\n{line}\n\n- Risk");
        assert_eq!(lane.run("lane", &open).0, 1);
        assert!(lane.file("body.md").contains(&closes(created)));
        assert_eq!(lane.run("lane", &open).0, 0);
        assert!(lane.file("body.md").contains(&closes(edited)));
    }
}

#[test]
fn a_bots_pr_neither_links_nor_closes_an_issue() {
    let lane = lane(&["--source", "github", "--source-id", "o/r#5"], "");
    let key = "bot/checks-261229112739354/o/r#1";
    let sql = "UPDATE lanes SET source = 'bot', source_id = ?1";
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    db.execute(sql, [key]).unwrap();
    lane.run("lane", &["pr", "open", "--work", "1"]);
    let body = lane.file("body.md");
    assert!(body.contains(&format!("Tracker: `{key}`\n")), "{body}");
    assert!(!body.contains("Closes"), "{body}");
}

/// Each `owner:` finding a recheck ruled fixed, and each item the newest
/// harness `cases` on the head left for the owner, is listed under "Check by
/// hand"; one the recheck left open is not.
#[test]
fn pr_open_lists_the_cases_to_check_by_hand() {
    let lane = lane(&[], "");
    let head = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    let cases = json!([{"id": "e", "how": "test", "shown": "test"},
        {"id": "s", "how": "hand", "why": "a screen", "shown": "hand"},
        {"id": "g", "how": "run", "shown": "missing"}]);
    let p = json!({"check": "cases", "outcome": "ran", "head_sha": head, "cases": cases,
        "to_owner": ["s (hand: a screen)", "g (run): no case line in the smoke"],
        "producer": {"kind": "harness", "bin": "chaperone", "version": "0"}});
    let m = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(p).unwrap(),
    };
    let actor = Actor {
        agent: Some("h".into()),
        session: Some("h".into()),
    };
    let ledger = Ledger::open(&lane.db).unwrap();
    ledger
        .apply(&actor, None, "2026-11-27T00:00:00.000Z", m)
        .unwrap();
    let why = "Reviewed at abc, which said no; commits after it are not rechecked. w";
    let p = json!({"check": "merge_verdict", "outcome": "ran", "head_sha": head,
        "decision": "yes", "after_review": true, "why": why,
        "producer": {"kind": "harness", "bin": "chaperone", "version": "0"}});
    let m = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(p).unwrap(),
    };
    ledger
        .apply(&actor, None, "2026-11-27T00:00:01.000Z", m)
        .unwrap();
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    let apply = |kind, p: Value| {
        let m = Mutation::Event {
            kind,
            lane_id: Some(1),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        };
        let at = "2026-11-27T00:00:02.000Z";
        let Applied::Committed(e) = ledger.apply(&actor, None, at, m).unwrap() else {
            panic!("not committed");
        };
        e.id
    };
    let found = ["owner: drops a table", "owner: drops a column"].map(|t| {
        json!({"finding_key": t, "severity": "risk", "title": t, "body": "b", "path": "lib.rs"})
    });
    let review = apply(
        EventKind::CheckFinished,
        json!({"check": "review", "outcome": "ran", "head_sha": "abc1234", "complete": true,
            "producer": harness, "findings": found}),
    );
    let rulings = [("table", "fixed"), ("column", "open")].map(|(t, verdict)| {
        json!({"key": format!("{review}/owner: drops a {t}"), "verdict": verdict, "why": "lib.rs:2"})
    });
    apply(
        EventKind::CheckFinished,
        json!({"check": "review", "outcome": "ran", "head_sha": head, "complete": true,
            "producer": harness, "rechecked_from": review,
            "verifier": {"lens": "recheck", "rulings": rulings}}),
    );
    apply(
        EventKind::FindingUpdated,
        json!({"check_event_id": review, "finding_key": "owner: drops a table",
            "status": "fixed", "head_sha": head, "producer": harness}),
    );
    lane.run("lane", &["pr", "open", "--work", "1"]);
    let body = lane.file("body.md");
    let hand = "\nCheck by hand:\n- before the merge, no deadline: s (hand: a screen)\n\
        - before the merge, no deadline: g (run): no case line in the smoke\n\
        - before the merge, no deadline: owner: drops a table: the recheck says the fix answers it: lib.rs:2; the owner confirms\n";
    assert!(body.contains(hand), "{body}");
    assert!(body.contains(&format!("- Verdict: {why}\n")), "{body}");
}

const RULES: &str = "[pr]\nflow = \"pr\"\ntitle = \"{type}({key}): {text}\"\n\
    types = [\"feat\", \"fix\"]\nhead = [\"linear: [{key}](https://l/{key})\"]\n\
    assignee = \"@me\"\nreviewers = [\"ana\", \"Me\"]\n";

/// With the base profile's `[pr]` rules, a missing or off-template title is
/// refused before any gh call or push; the create sets the assignee and no
/// reviewer (the ready handoff asks them), and so does the first recorded
/// edit of a PR the create left unrecorded. A later edit keeps the PR's own
/// title when it fits and sets no assignee again; the head line leads every body.
#[test]
fn pr_open_follows_the_base_profiles_pr_rules() {
    let lane = lane(&["--source", "linear", "--source-id", "CORE-12"], RULES);
    let open = ["pr", "open", "--work", "1"];
    let run = |args: &[&str]| lane.run("lane", &[&open[..], args].concat());
    let refused = |args: &[&str], says: &str| {
        let (code, err) = run(args);
        assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
        assert!(err["message"].as_str().unwrap().contains(says), "{err}");
    };
    refused(&[], "passes a --title that fits");
    for off in [
        "chore(CORE-12): Do it",
        "feat(CORE-1): Do it",
        "feat(CORE-12): ",
        "feat(CORE-12):  Do it",
        "feat(CORE-12): Do it ",
    ] {
        refused(&["--title", off], "does not fit");
    }
    assert_eq!(lane.file("gh.log") + &lane.pushed(), "");

    let title = "feat(CORE-12): Do it";
    let (code, err) = run(&["--title", title]);
    assert_eq!((code, &err["code"]), (1, &json!("internal")), "{err}");
    let list = "pr list --head feat --json url --jq .[0].url\n";
    let create =
        format!("pr create --base main --head feat --title {title} --assignee @me --body-file -\n");
    assert_eq!(lane.file("gh.log"), [list, &create].concat());
    assert_eq!(run(&["--title", title]).0, 0);
    let recovered =
        format!("pr edit 7 --repo o/r --title {title} --add-assignee @me --body-file -\n");
    std::fs::write(lane.dir.path().join("title"), format!("{title}\n")).unwrap();
    assert_eq!(run(&[]).0, 0);
    let view = "pr view 7 --repo o/r --json title --jq .title\n";
    let log = [list, &create, BASE, list, &recovered, view, BASE, EDIT].concat();
    assert_eq!(lane.file("gh.log"), log);
    let led = "linear: [CORE-12](https://l/CORE-12)\n\nt\n\nTracker: CORE-12\n\n- Risk";
    assert!(
        lane.file("body.md").starts_with(led),
        "{}",
        lane.file("body.md")
    );

    std::fs::write(lane.dir.path().join("title"), "Do it\n").unwrap();
    refused(&[], "does not fit");
    assert_eq!(lane.file("gh.log"), log + view);
}

/// A `[pr]` rule that cannot be kept refuses before any gh call or push: a
/// title or head on a lane with no tracker key, an unknown key, and a title
/// template with no `{text}`, a second `{type}`, another brace, or `{type}`
/// and no `types`. A template with no `{type}` needs no `types`.
#[test]
fn pr_open_refuses_a_broken_pr_rule() {
    let key = ["--source", "linear", "--source-id", "CORE-12"];
    for (create, pr, says) in [
        (&[][..], "head = [\"x\"]", "need a tracker key"),
        (&key[..], "reviewer = [\"ana\"]", "unknown field"),
        (&key[..], "title = \"{key}\"", "needs one {text}"),
        (
            &key[..],
            "title = \"{type}{type} {text}\"\ntypes = [\"a\"]",
            "needs one {text}",
        ),
        (&key[..], "title = \"{kind} {text}\"", "needs one {text}"),
        (&key[..], "title = \"{type}: {text}\"", "needs one {text}"),
    ] {
        let lane = lane(create, &format!("[pr]\n{pr}\n"));
        let (code, err) = lane.run("lane", &["pr", "open", "--work", "1", "--title", "x"]);
        assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
        assert!(
            err["message"].as_str().unwrap().contains(says),
            "{pr}: {err}"
        );
        assert_eq!(lane.file("gh.log") + &lane.pushed(), "");
    }
    let lane = lane(&key, "[pr]\ntitle = \"{key}: {text}\"\n");
    let (code, err) = lane.run(
        "lane",
        &["pr", "open", "--work", "1", "--title", "CORE-12: Do it"],
    );
    assert_eq!((code, &err["code"]), (1, &json!("internal")), "{err}");
    assert!(
        lane.file("gh.log")
            .contains("--title CORE-12: Do it --body-file -")
    );
}

/// The newest handoff's open questions are listed in the body.
#[test]
fn pr_open_lists_the_open_questions() {
    let lane = lane(&[], "");
    let handoff = lane.dir.path().join("handoff.json");
    let questions = json!({"summary": "s", "status": "active",
        "open_questions": ["v7 ok? (blocks: escapes)", "scan only? (blocks: reverts)"]});
    std::fs::write(&handoff, questions.to_string()).unwrap();
    let (code, out) = lane.run("lane", &["work", "handoff", "1", handoff.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let open = ["pr", "open", "--work", "1"];
    lane.run("lane", &open);
    let asked = common::typed_after_a_question(&lane.db);
    let (code, out) = lane.run("lane", &open);
    assert_eq!(code, 0, "{out}");
    let unclosed = out["unclosed_questions"][0].as_str().unwrap();
    assert!(unclosed.contains(&format!("--answers {asked} ")), "{out}");
    let body = lane.file("body.md");
    let listed = "t\n\nOpen questions at merge:\n- v7 ok? (blocks: escapes)\n- scan only? (blocks: reverts)\n\n";
    assert!(body.starts_with(listed), "{body}");
}

#[test]
fn pr_open_shows_the_words_the_lane_stored() {
    let lane = lane(&[], "");
    let file = lane.dir.path().join("words.json");
    let words = |who: &str, words: Value| {
        std::fs::write(&file, words.to_string()).unwrap();
        lane.run(who, &["work", "words", "1", file.to_str().unwrap()])
    };
    let said = |summary: &str| {
        json!({"summary": summary, "brief": {"goal": "the goal", "merge_case": "small",
            "decisions": ["chose a", "chose b"], "check_by_hand": ["the look"],
            "problem": "it is slow", "solution": "it is fast",
            "steps": [{"what": "tell ann", "when": "after", "deadline": "2027-01-05"}]}})
    };
    assert_eq!(words("lane", said("first")).0, 0);
    let (code, out) = words("lane", said("second"));
    let head = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    assert_eq!((code, &out["commit"]), (0, &json!(head)), "{out}");
    for (field, why) in [
        ("goal", "goal is empty"),
        ("merge_case", "merge_case is empty"),
        ("problem", "problem is empty"),
        ("solution", "solution is empty"),
    ] {
        let mut bad = said("third");
        bad["brief"][field] = json!(" ");
        let (code, err) = words("lane", bad);
        assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
        assert!(err["message"].as_str().unwrap().contains(why), "{err}");
    }
    assert_eq!(words("other", said("third")).0, 4);

    let open = ["pr", "open", "--work", "1"];
    lane.run("lane", &open);
    let body = lane.file("body.md");
    let start = "the goal\n\nsecond\n\nDecisions:\n- chose a\n- chose b\n\n- Risk: ";
    assert!(body.starts_with(start), "{body}");
    let hand = "\nCheck by hand:\n- before the merge, no deadline: the look\n\
        - after the merge, by 2027-01-05: tell ann\n";
    assert!(body.contains(hand), "{body}");

    git(
        &lane.wt,
        &["commit", "-qam", "more"],
        &[("lib.rs", b"a\nb\nc\n")],
    );
    assert_eq!(lane.run("lane", &open).0, 0);
    let at = format!(
        "- chose b\n\nThe lane wrote this at {}, before the head.\n\n",
        &head[..7]
    );
    let body = lane.file("body.md");
    assert!(body.contains(&at), "{body}");
}

#[test]
fn pr_open_lists_what_was_fixed_and_what_was_kept() {
    let lane = lane(&[], "");
    let head = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    let kept = json!({"kind": "cut", "path": "lib.rs", "line": 1, "end": 1, "text": "",
        "why": "w", "was": "// a", "kept": "a vendor rule"});
    let p = json!({"check": "tidy", "outcome": "skipped", "head_sha": head,
        "open": [], "kept": [kept], "fixed": 2, "docs_unread": true,
        "producer": {"kind": "harness", "bin": "chaperone", "version": "0"}});
    let m = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(p).unwrap(),
    };
    let actor = Actor {
        agent: Some("h".into()),
        session: Some("h".into()),
    };
    let ledger = Ledger::open(&lane.db).unwrap();
    ledger
        .apply(&actor, None, "2026-12-23T00:00:00.000Z", m)
        .unwrap();
    let open = ["pr", "open", "--work", "1"];
    lane.run("lane", &open);
    assert_eq!(lane.run("lane", &open).0, 0);
    let body = lane.file("body.md");
    let line = "\n- Comments and docs: 2 fixed; kept: cut lib.rs:1: a vendor rule; what the last \
                commits made false in the docs was not checked\n";
    assert!(body.contains(line), "{body}");
}

#[test]
fn pr_open_says_nothing_of_passes_the_pipeline_does_not_have() {
    for (id, said) in [("lean8", true), ("lean9", false)] {
        let lane = lane(&[], "");
        common::restamp(&lane.db, 1, id);
        let open = ["pr", "open", "--work", "1"];
        lane.run("lane", &open);
        assert_eq!(lane.run("lane", &open).0, 0);
        let body = lane.file("body.md");
        let line = "- Comments and docs: not checked\n";
        assert_eq!(body.contains(line), said, "{id}: {body}");
        assert_eq!(body.contains("Comments and docs"), said, "{id}: {body}");
    }
}

#[test]
fn pr_open_lists_the_findings_still_blocking_and_a_no() {
    let lane = lane(&[], "");
    let head = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    let ledger = Ledger::open(&lane.db).unwrap();
    let harness = json!({"kind": "harness", "bin": "chaperone", "version": "0"});
    let found = json!([{"finding_key": "r", "severity": "risk", "title": "r", "body": "b",
                        "path": "lib.rs", "line": 1}]);
    let actor = Actor {
        agent: Some("h".into()),
        session: Some("h".into()),
    };
    for p in [
        json!({"check": "review", "outcome": "ran", "head_sha": head, "complete": true,
               "producer": harness, "findings": found}),
        json!({"check": "merge_verdict", "outcome": "ran", "head_sha": head,
               "decision": "no", "why": "lib.rs:1 drops a row", "producer": harness}),
    ] {
        let m = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(1),
            spec_id: None,
            payload: serde_json::from_value(p).unwrap(),
        };
        ledger
            .apply(&actor, None, "2026-12-02T00:00:00.000Z", m)
            .unwrap();
    }
    let open = ["pr", "open", "--work", "1"];
    lane.run("lane", &open);
    assert_eq!(lane.run("lane", &open).0, 0);
    let body = lane.file("body.md");
    let listed = "\nBlocking findings still open:\n- risk: r `lib.rs:1`: no outcome given\n";
    assert!(body.contains(listed), "{body}");
    assert!(
        body.contains("- Verdict: no: lib.rs:1 drops a row\n"),
        "{body}"
    );
}

/// Lane 257's over-cap path (#388): rounds after the PR opened went on past
/// the rechecks, uncounted. Each new head `pr open` pushes after the first
/// is a round, but not one pushed `--ci-fix` or that only merges main with no
/// other edit (#365),
/// and from the cap on the lane is told to hand off ready.
#[test]
fn pr_open_counts_rounds_since_the_pr_opened_against_the_rechecks() {
    let lane = lane(&[], "");
    let open = ["pr", "open", "--work", "1"];
    lane.run("lane", &open);
    let rounds = |n: usize, extra: &[&str]| {
        if n > 0 {
            let line = format!("a\nb\n{n}\n");
            git(
                &lane.wt,
                &["commit", "-qam", "fix"],
                &[("lib.rs", line.as_bytes())],
            );
        }
        let (code, out) = lane.run("lane", &[&open[..], extra].concat());
        assert_eq!(code, 0, "{out}");
        out["pr_rounds"].clone()
    };
    let ready = "; at the cap: hand off ready with what is open listed";
    assert_eq!(rounds(0, &[]), json!("rounds since pr open 0 of 2"));
    assert_eq!(rounds(1, &[]), json!("rounds since pr open 1 of 2"));
    assert_eq!(rounds(0, &[]), json!("rounds since pr open 1 of 2"));
    let ci = ["--ci-fix"];
    assert_eq!(rounds(2, &ci), json!("rounds since pr open 1 of 2"));
    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    git(&lane.wt, &["add", "main.rs"], &[("main.rs", b"m\n")]);
    git(&lane.wt, &["commit", "-qm", "m"], &[]);
    git(&lane.wt, &["push", "-q", "origin", "main"], &[]);
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    git(&lane.wt, &["merge", "-q", "--no-edit", "main"], &[]);
    assert_eq!(rounds(0, &[]), json!("rounds since pr open 1 of 2"));
    assert_eq!(rounds(0, &[]), json!("rounds since pr open 1 of 2"));
    assert_eq!(
        rounds(3, &[]),
        json!(format!("rounds since pr open 2 of 2{ready}"))
    );
    assert_eq!(
        rounds(4, &[]),
        json!(format!("rounds since pr open 3 of 2{ready}"))
    );
    // An edit beside a conflict of the merge, whatever hunks the lane's config joins.
    git(&lane.wt, &["config", "diff.interHunkContext", "99"], &[]);
    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    let main: &[(&str, &[u8])] = &[("lib.rs", b"a\nMAIN\n")];
    git(&lane.wt, &["commit", "-qam", "m"], main);
    git(&lane.wt, &["push", "-q", "origin", "main"], &[]);
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    let mut merge = Command::new("git");
    merge.arg("-C").arg(&lane.wt);
    merge.args(["-c", "user.name=t", "-c", "user.email=t@t", "merge", "main"]);
    let out = String::from_utf8(merge.output().unwrap().stdout).unwrap();
    assert!(out.contains("CONFLICT"), "{out}");
    let resolved: &[(&str, &[u8])] = &[("lib.rs", b"EDIT\na\nMAIN\n")];
    git(&lane.wt, &["commit", "-qam", "merge"], resolved);
    assert_eq!(
        rounds(0, &[]),
        json!(format!("rounds since pr open 4 of 2{ready}"))
    );
}

/// `args` refused as `invalid_input` with each of
/// `says` in the message and no event appended.
fn refused(lane: &Lane, args: &[&str], says: &[&str]) {
    let events = || -> i64 {
        let conn = rusqlite::Connection::open(&lane.db).unwrap();
        let sql = "SELECT count(*) FROM events";
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    };
    let before = events();
    let (code, err) = lane.run("lane", args);
    let message = err["message"].as_str().unwrap_or_default();
    assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
    assert!(says.iter().all(|s| message.contains(s)), "{args:?}: {err}");
    assert_eq!(events(), before, "{args:?}");
}

fn forge(lane: &Lane, base: &str, to: &str) {
    let full = format!("refs/remotes/origin/{base}");
    git(&lane.wt, &["update-ref", &full, to], &[]);
}

/// Leaves the lane's clone an `origin` no fetch reaches.
fn unfetchable(lane: &Lane) {
    let args = ["remote", "set-url", "origin", "/nowhere"];
    git(&lane.wt, &args, &[]);
}

/// A base ref moved to the lane's own head is fetched back and the diff and
/// profile are the real base's; when the fetch cannot repair it, or the ref
/// is deleted, every check and the smoke skip refuse. Restored, they pass.
#[test]
fn a_forged_base_ref_is_fetched_back_or_refused() {
    let lane = lane(&["--repo", "o/r"], "");
    let (main, head) = (
        git(&lane.wt, &["rev-parse", "main"], &[]),
        git(&lane.wt, &["rev-parse", "feat"], &[]),
    );
    let run = |check: &str| lane.run("lane", &["check", "run", check, "--work", "1"]);
    forge(&lane, "main", &head);
    let (code, out) = run("diff");
    assert_eq!(code, 0, "{out}");
    let p = &out["payload"];
    assert_eq!(
        (&p["files"], &p["code_lines"], &p["profile_base"]["commit"]),
        (&json!(1), &json!(1), &json!(main))
    );

    unfetchable(&lane);
    forge(&lane, "main", &head);
    let shas = [&*main, &*head, "origin/main"];
    for check in ["diff", "tests", "review", "verdict"] {
        refused(&lane, &["check", "run", check, "--work", "1"], &shas);
    }
    let skip = [
        "check",
        "record",
        "--work",
        "1",
        "--check",
        "smoke",
        "--head",
        &head,
        "--outcome",
        "skipped",
        "--reason",
        "small_change",
        "--note",
        "n",
    ];
    refused(&lane, &skip, &shas);
    git(
        &lane.wt,
        &["update-ref", "-d", "refs/remotes/origin/main"],
        &[],
    );
    let diff = ["check", "run", "diff", "--work", "1"];
    refused(&lane, &diff, &["base ref is missing", &main]);

    forge(&lane, "main", &main);
    for check in ["diff", "tests"] {
        let (code, out) = run(check);
        assert_eq!(code, 0, "{out}");
    }
}

#[test]
fn a_base_ref_moved_mid_run_changes_nothing() {
    let lane = lane(&["--repo", "o/r"], "");
    git(&lane.wt, &["push", "-q", "origin", "feat"], &[]);
    let main = git(&lane.wt, &["rev-parse", "main"], &[]);
    std::fs::write(lane.dir.path().join("moves"), "").unwrap();
    let (code, got, out) = diff(&lane, "main\n");
    assert_eq!(code, 0, "{out}");
    let moved = git(&lane.wt, &["rev-parse", "refs/remotes/origin/main"], &[]);
    assert_ne!(moved, main);
    assert_eq!(got, json!(["origin/main", 1, 1]));
    assert_eq!(out["payload"]["profile_base"]["commit"], json!(main));
}

/// Neither a graft in the lane's clone that makes the lane's head the
/// base's parent, so their merge base, nor a replace ref that gives the
/// base the lane's tree empties the diff.
#[test]
fn a_faked_history_does_not_change_the_diff() {
    let lane = lane(&["--repo", "o/r"], "");
    let rev = |r: &str| git(&lane.wt, &["rev-parse", r], &[]);
    let (main, head) = (rev("main"), rev("feat"));
    let grafts = lane.wt.join(".git/info/grafts");
    std::fs::write(&grafts, format!("{main} {head}\n{head}\n")).unwrap();
    assert_eq!(git(&lane.wt, &["merge-base", "main", "feat"], &[]), head);
    let (code, got, out) = diff(&lane, "");
    assert_eq!((code, got), (0, json!(["origin/main", 1, 1])), "{out}");

    std::fs::remove_file(&grafts).unwrap();
    git(&lane.wt, &["commit", "-q", "--amend", "-m", "again"], &[]);
    let fake = git(&lane.wt, &["commit-tree", "-m", "fake", "feat^{tree}"], &[]);
    git(&lane.wt, &["replace", &main, &fake], &[]);
    assert_eq!(git(&lane.wt, &["diff", "main", "feat"], &[]), "");
    let (code, got, out) = diff(&lane, "");
    assert_eq!((code, got), (0, json!(["origin/main", 1, 1])), "{out}");
}

/// The ref of the layer below is compared too: moved to the lane's head it
/// is fetched back, or refused when it cannot be.
#[test]
fn a_forged_layer_ref_is_fetched_back_or_refused() {
    let lane = stacked(&["--repo", "o/r"], &["lower", "feat"]);
    forge(&lane, "lower", "feat");
    let (code, got, out) = diff(&lane, "lower\n");
    assert_eq!(code, 0, "{out}");
    assert_eq!(got, json!(["refs/remotes/origin/lower", 1, 1]));
    assert!(
        lane.file("gh.log")
            .contains("api repos/o/r/pulls?state=open&head=o%3Afeat ")
    );
    unfetchable(&lane);
    forge(&lane, "lower", "feat");
    let real = git(&lane.wt, &["rev-parse", "lower"], &[]);
    let args = ["check", "run", "diff", "--work", "1"];
    refused(&lane, &args, &["origin/lower", &real]);
}

/// A forge that does not answer is asked three times, then the check
/// refuses rather than trust the clone's ref.
#[test]
fn an_unreachable_forge_refuses() {
    let lane = lane(&["--repo", "o/r"], "");
    std::fs::write(lane.dir.path().join("offline"), "").unwrap();
    let args = ["check", "run", "diff", "--work", "1"];
    refused(&lane, &args, &["o/r", "run again"]);
    assert_eq!(lane.file("gh.log").matches("api graphql").count(), 3);
}

#[test]
fn the_size_past_the_cap_is_a_line_with_no_reason_asked() {
    let lane = lane(&[], "");
    let size = |lines: usize| {
        let big = "z\n".repeat(lines);
        git(&lane.wt, &["add", "big.rs"], &[("big.rs", big.as_bytes())]);
        git(&lane.wt, &["commit", "-qm", "big"], &[]);
        lane.run("lane", &["pr", "open", "--work", "1"]);
        let body = lane.file("body.md");
        let line = body.lines().find(|l| l.starts_with("- Size: "));
        line.unwrap().to_string()
    };
    let at = size(399);
    assert!(
        at.ends_with("400 code lines added, 0 removed, and 0 test lines in 2 files"),
        "{at}"
    );
    let past = size(400);
    assert!(past.ends_with("in 2 files, over the cap of 400"), "{past}");
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nmade up";
const MP4: &[u8] = b"\0\0\0\x20ftypisommade up";

/// `verify` as far as the captures decide: why it stopped at the diff, None when it went on.
fn at_diff(lane: &Lane) -> Option<String> {
    let (code, out) = lane.run("lane", &["verify", "--work", "1"]);
    assert_eq!(code, 0, "{out}");
    let stopped = &out["stopped"];
    (stopped["check"] == "diff").then(|| stopped["why"].as_str().unwrap().into())
}

fn ui_lane(pr: &str) -> Lane {
    let lane = lane(&["--repo", "o/r"], pr);
    // `lean8` starts a session before it measures the diff.
    let sql = "UPDATE lanes SET pipeline_id = 'lean9'";
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    assert_eq!(conn.execute(sql, []).unwrap(), 1);
    for (key, value) in [("user.name", "t"), ("user.email", "t@t")] {
        git(&lane.wt, &["config", key, value], &[]);
    }
    std::fs::create_dir(lane.wt.join("ui")).unwrap();
    git(&lane.wt, &["add", "."], &[("ui/home.html", b"a\n")]);
    git(&lane.wt, &["commit", "-qm", "ui"], &[]);
    std::fs::write(lane.dir.path().join("a.png"), PNG).unwrap();
    std::fs::write(lane.dir.path().join("a.mp4"), MP4).unwrap();
    std::fs::write(lane.dir.path().join("key.png"), "a private key").unwrap();
    lane
}

fn capture(lane: &Lane, screens: Value) -> (i32, Value) {
    let file = lane.dir.path().join("screens.json");
    std::fs::write(&file, json!({ "screens": screens }).to_string()).unwrap();
    lane.run("lane", &["work", "captures", "1", file.to_str().unwrap()])
}

fn capture_tip(lane: &Lane) -> String {
    let args = [
        "for-each-ref",
        "--format=%(objectname)",
        "refs/heads/captures/feat",
    ];
    git(&lane.dir.path().join("origin.git"), &args, &[])
}

const UI: &str = "[ui]\npaths = [\"ui/**\"]\n";

#[test]
fn a_ui_change_needs_captures_that_still_show_it() {
    let lane = ui_lane(UI);
    let path = |name: &str| lane.dir.path().join(name).display().to_string();
    let (png, mp4) = (path("a.png"), path("a.mp4"));
    let why = at_diff(&lane).unwrap();
    assert!(why.contains("no captures and no reason"), "{why}");

    for (screen, says) in [
        (
            json!({"label": "Home", "after": png}),
            "a changed screen has",
        ),
        (
            json!({"label": "Home", "after": png, "before": png, "new": true}),
            "a changed screen has",
        ),
        (
            json!({"label": "Home", "after": mp4, "new": true}),
            "a video needs `moves`",
        ),
        (
            json!({"label": "Home", "after": path("key.png"), "new": true}),
            "neither a png",
        ),
        (
            json!({"label": " ", "after": png, "new": true}),
            "a label must be",
        ),
    ] {
        let (code, err) = capture(&lane, json!([screen]));
        assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
        assert!(err["message"].as_str().unwrap().contains(says), "{err}");
    }
    assert_eq!(capture_tip(&lane), "");

    let shot = json!([{"label": "Home", "before": png, "after": png}]);
    let (code, out) = capture(&lane, shot.clone());
    assert_eq!(code, 0, "{out}");
    let first = capture_tip(&lane);
    assert_eq!(out["captures"]["commit"], json!(first));
    let origin = lane.dir.path().join("origin.git");
    let held = git(&origin, &["ls-tree", "-r", "--name-only", &first], &[]);
    assert_eq!(
        held,
        "1-before.png\n1-after.png"
            .split('\n')
            .rev()
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert_eq!(lane.pushed(), "", "only the captures are pushed");
    assert_eq!(at_diff(&lane), None);

    // No UI file of the lane's own: another file, then a merge of a base that changed the UI.
    git(
        &lane.wt,
        &["commit", "-qam", "code"],
        &[("lib.rs", b"a\nb\nc\n")],
    );
    assert_eq!(at_diff(&lane), None);
    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    std::fs::create_dir_all(lane.wt.join("ui")).unwrap();
    git(&lane.wt, &["add", "."], &[("ui/other.html", b"b\n")]);
    git(&lane.wt, &["commit", "-qm", "base ui"], &[]);
    git(&lane.wt, &["push", "-q", "origin", "main"], &[]);
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    git(&lane.wt, &["merge", "-q", "--no-edit", "main"], &[]);
    assert_eq!(at_diff(&lane), None);

    git(
        &lane.wt,
        &["commit", "-qam", "ui again"],
        &[("ui/home.html", b"c\n")],
    );
    let why = at_diff(&lane).unwrap();
    assert!(why.contains("out of date"), "{why}");
    assert_eq!(capture(&lane, shot).0, 0);
    let origin_args = ["merge-base", "--is-ancestor", &first, &capture_tip(&lane)];
    git(&origin, &origin_args, &[]);
    assert_eq!(at_diff(&lane), None);

    git(
        &origin,
        &["update-ref", "refs/heads/captures/feat", "main"],
        &[],
    );
    let why = at_diff(&lane).unwrap();
    assert!(why.contains("are gone"), "{why}");

    let none = ["work", "captures", "1", "--none", "only a comment changed"];
    assert_eq!(lane.run("lane", &none).0, 0);
    assert_eq!(at_diff(&lane), None);
}

#[test]
fn pr_open_and_the_merge_page_show_the_captures() {
    let lane = ui_lane(UI);
    let head = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    let [png, mp4] = ["a.png", "a.mp4"].map(|n| lane.dir.path().join(n).display().to_string());
    let screens = json!([{"label": "Home", "before": png, "after": png},
        {"label": "Menu", "after": mp4, "new": true, "moves": "it slides in"}]);
    let (code, out) = capture(&lane, screens);
    assert_eq!(code, 0, "{out}");
    let commit = capture_tip(&lane);
    let url = |file: &str| format!("https://github.com/o/r/blob/{commit}/{file}");
    let picture = |side: &str| {
        let url = url(&format!("1-{side}.png"));
        format!("- Home, {side}: [picture]({url})\n\n  ![]({url}?raw=true)\n")
    };
    let section = format!(
        "\nCaptures of {}:\n{}{}- Menu, after (it slides in): [video]({})\n",
        &head[..7],
        picture("before"),
        picture("after"),
        url("2-after.mp4")
    );
    let open = ["pr", "open", "--work", "1"];
    for _ in 0..3 {
        lane.run("lane", &open);
        let body = lane.file("body.md");
        assert!(body.contains(&section), "{body}");
    }

    let handoff = lane.dir.path().join("handoff.json");
    let said = json!({"summary": "s", "status": "active", "commit": head});
    std::fs::write(&handoff, said.to_string()).unwrap();
    let handed = lane.run("lane", &["work", "handoff", "1", handoff.to_str().unwrap()]);
    assert_eq!(handed.0, 0, "{}", handed.1);
    let page = || {
        let path = format!(
            "{}:{}",
            lane.dir.path().join("bin").display(),
            common::path()
        );
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&lane.db)
            .args(["lane", "1", "--merge", "--format=json"])
            .env("PATH", path)
            .output()
            .unwrap();
        let page: Value = serde_json::from_slice(&out.stdout).unwrap();
        let captures = page["data"]["card"]["captures"].clone();
        (captures, page["data"]["sections"][0]["rows"].to_string())
    };
    let (captures, rows) = page();
    assert_eq!(
        (&captures["gone"], &captures["commit"]),
        (&json!(false), &json!(commit))
    );
    assert_eq!(captures["files"][2]["kind"], "video");
    assert!(rows.contains(&url("2-after.mp4")), "{rows}");

    std::fs::write(lane.dir.path().join("offline"), "").unwrap();
    let (captures, rows) = page();
    assert_eq!(captures["gone"], Value::Null);
    assert!(
        rows.contains("not checked that their branch still has them"),
        "{rows}"
    );
    std::fs::remove_file(lane.dir.path().join("offline")).unwrap();

    let origin = lane.dir.path().join("origin.git");
    git(
        &origin,
        &["update-ref", "refs/heads/captures/feat", "main"],
        &[],
    );
    let (captures, rows) = page();
    assert_eq!(captures["gone"], true);
    assert!(
        rows.contains("are gone") && !rows.contains("2-after.mp4"),
        "{rows}"
    );
}

#[test]
fn a_repo_that_names_no_ui_asks_for_no_captures() {
    let lane = ui_lane("");
    assert_eq!(at_diff(&lane), None);
    let (code, err) = lane.run("lane", &["work", "captures", "1", "--none", "why"]);
    assert_eq!((code, &err["code"]), (1, &json!("invalid_input")), "{err}");
}

#[test]
fn captures_of_a_dropped_commit_do_not_stand_and_a_reason_keeps_the_others() {
    let lane = ui_lane(UI);
    let png = lane.dir.path().join("a.png").display().to_string();
    let shot = json!([{"label": "Home", "before": png, "after": png}]);
    assert_eq!(capture(&lane, shot.clone()).0, 0);
    let none = ["work", "captures", "1", "--none", "only a comment changed"];
    let (_, out) = lane.run("lane", &none);
    assert_eq!(out["captures"]["files"], json!([]));
    assert_eq!(capture(&lane, shot.clone()).0, 0);
    let first = capture_tip(&lane);
    let ui = |text: &[u8]| {
        git(
            &lane.wt,
            &["commit", "-qam", "ui"],
            &[("ui/home.html", text)],
        );
    };

    ui(b"b\n");
    let (code, out) = lane.run("lane", &none);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["captures"]["commit"], json!(first));
    assert_eq!(at_diff(&lane), None);
    lane.run("lane", &["pr", "open", "--work", "1"]);
    let body = lane.file("body.md");
    assert!(
        body.contains("only a comment changed:\n- Home, before"),
        "{body}"
    );

    ui(b"c\n");
    assert_eq!(capture(&lane, shot).0, 0);
    git(&lane.wt, &["reset", "-q", "--hard", "HEAD~2"], &[]);
    git(&lane.wt, &["commit", "-qam", "code"], &[("lib.rs", b"z\n")]);
    let why = at_diff(&lane).unwrap();
    assert!(why.contains("another UI"), "{why}");
    let (_, out) = lane.run("lane", &none);
    assert_eq!(out["captures"]["files"], json!([]));
}

#[test]
fn captures_are_pushed_from_anywhere_for_a_branch_of_any_name() {
    let lane = ui_lane(UI);
    git(&lane.wt, &["branch", "-qm", "feat", "fix#1"], &[]);
    let conn = rusqlite::Connection::open(&lane.db).unwrap();
    conn.execute("UPDATE lanes SET branch = 'fix#1'", [])
        .unwrap();
    let png = lane.dir.path().join("a.png");
    let screens = json!({"screens": [{"label": "Home", "after": png, "new": true}]});
    std::fs::write(lane.dir.path().join("screens.json"), screens.to_string()).unwrap();
    let path = format!(
        "{}:{}",
        lane.dir.path().join("bin").display(),
        common::path()
    );
    let out = Command::new(BIN)
        .current_dir(lane.dir.path())
        .args(["--db", "ledger.db", "work", "captures", "1", "screens.json"])
        .args(["--agent", "lane", "--session", "lane"])
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(&lane.wt, &["status", "--porcelain"], &[]), "");
    assert_eq!(at_diff(&lane), None);
}

#[test]
fn captures_go_by_the_profile_github_has() {
    let lane = ui_lane("");
    git(&lane.wt, &["checkout", "-q", "main"], &[]);
    let profile = format!("[tests]\ncommands = [[\"true\"]]\n{UI}");
    let file = (".chaperone/profile.toml", profile.as_bytes());
    git(&lane.wt, &["commit", "-qam", "name the ui"], &[file]);
    git(&lane.wt, &["push", "-q", "origin", "main"], &[]);
    git(
        &lane.wt,
        &["update-ref", "refs/remotes/origin/main", "main~1"],
        &[],
    );
    git(&lane.wt, &["checkout", "-q", "feat"], &[]);
    let (code, out) = lane.run("lane", &["work", "captures", "1", "--none", "why"]);
    assert_eq!(code, 0, "{out}");
}

/// A run of the bot that reads every repo, beside a lane of the private repo `acme/secret-app`, whose
/// checkout has a commit by Ada Byron and one by `t`, who also commits here.
fn run_beside_a_private_repo() -> Lane {
    let lane = lane(&["--repo", "o/r"], "");
    let theirs = lane.dir.path().join("theirs");
    std::fs::create_dir(&theirs).unwrap();
    git(&theirs, &["init", "-q"], &[]);
    let empty = ["commit", "-q", "--allow-empty", "-m", "x"];
    git(&theirs, &empty, &[]);
    let by = "--author=Ada Byron <7+adab@users.noreply.github.com>";
    git(&theirs, &[&empty[..], &[by]].concat(), &[]);
    let ledger = Ledger::open(&lane.db).unwrap();
    let who = Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    };
    for (repo, at) in [("o/r", &lane.wt), ("Acme/secret-app", &theirs)] {
        let auto = chaperone_core::queue::Level::Auto;
        let set = ledger.level_set(&who, repo, auto, at.to_str().unwrap(), None, false);
        set.unwrap().unwrap();
    }
    let other = ["work", "create", "--title", "u", "--source", "linear"];
    let other = [
        &other[..],
        &["--source-id", "SEC-12", "--repo", "Acme/secret-app"],
    ]
    .concat();
    assert_eq!(lane.run("other", &other).0, 0);
    let no_repo = ["work", "create", "--title", "v", "--source", "linear"];
    let no_repo = [&no_repo[..], &["--source-id", "NOR-7"]].concat();
    assert_eq!(lane.run("other", &no_repo).0, 0);
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    let sql = "UPDATE lanes SET source = 'bot', source_id = 'bot/changes-261229112739354/o/r#1' WHERE id = 1";
    db.execute(sql, []).unwrap();
    lane
}

#[test]
fn a_run_that_reads_every_repo_pushes_no_private_name() {
    let lane = run_beside_a_private_repo();
    let open = ["pr", "open", "--work", "1"];
    let titled = |title: &str| lane.run("lane", &[&open[..], &["--title", title]].concat());
    for (title, word) in [
        ("slower in ACME/Secret-App", "acme/secret-app"),
        ("slower at acme's", "acme"),
        ("slower in secret-app", "secret-app"),
        ("as sec-3400 showed", "sec-3400"),
        ("Ada Byron asked", "ada byron"),
        ("adab asked", "adab"),
        ("as in nor-7", "nor-7"),
        ("asked by **Ada  Byron**", "ada byron"),
    ] {
        let (code, err) = titled(title);
        let why = err["message"].as_str().unwrap();
        assert!(
            code == 1 && why.contains(&format!("{word:?}")),
            "{title}: {why}"
        );
    }
    let said = [
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "faster\n\n- for SEC-12",
    ];
    git(&lane.wt, &said, &[]);
    assert!(titled("t").1["message"].to_string().contains("sec-12"));
    git(&lane.wt, &["reset", "-q", "--hard", "HEAD~1"], &[]);
    // Taken out again, but both commits are pushed.
    for text in ["see secret-app\n", "a\nb\n"] {
        git(
            &lane.wt,
            &["commit", "-qam", "x"],
            &[("lib.rs", text.as_bytes())],
        );
    }
    assert!(titled("t").1["message"].to_string().contains("secret-app"));
    git(&lane.wt, &["reset", "-q", "--hard", "HEAD~2"], &[]);
    let wrapped = [
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "x\n\nas Ada\nByron said",
    ];
    git(&lane.wt, &wrapped, &[]);
    assert!(titled("t").1["message"].to_string().contains("ada byron"));
    git(&lane.wt, &["reset", "-q", "--hard", "HEAD~1"], &[]);
    let comment = b"// as Ada\n// Byron said\n";
    git(&lane.wt, &["commit", "-qam", "x"], &[("lib.rs", comment)]);
    assert!(titled("t").1["message"].to_string().contains("ada byron"));
    git(&lane.wt, &["reset", "-q", "--hard", "HEAD~1"], &[]);
    // At the start of a line, where a colour the owner's git always gives would stand before it.
    git(&lane.wt, &["config", "color.ui", "always"], &[]);
    let text = ("lib.rs", &b"secret-app\n"[..]);
    git(&lane.wt, &["commit", "-qam", "x"], &[text]);
    assert!(titled("t").1["message"].to_string().contains("secret-app"));
    git(&lane.wt, &["config", "--unset", "color.ui"], &[]);
    git(&lane.wt, &["reset", "-q", "--hard", "HEAD~1"], &[]);
    // Typed in a merge, and taken out by the next commit.
    let tip = git(&lane.wt, &["rev-parse", "HEAD"], &[]);
    git(&lane.wt, &["checkout", "-q", "-b", "side", "HEAD~1"], &[]);
    git(
        &lane.wt,
        &["commit", "-q", "--allow-empty", "-m", "side"],
        &[],
    );
    git(&lane.wt, &["checkout", "-q", "-"], &[]);
    git(
        &lane.wt,
        &["merge", "-q", "--no-ff", "--no-commit", "side"],
        &[],
    );
    for text in ["see secret-app\n", "a\nb\n"] {
        let change = [("lib.rs", text.as_bytes())];
        git(&lane.wt, &["commit", "-qam", "x"], &change);
    }
    assert!(titled("t").1["message"].to_string().contains("secret-app"));
    git(&lane.wt, &["reset", "-q", "--hard", tip.trim()], &[]);
    assert_eq!(lane.pushed(), "", "nothing left the machine");
    assert!(!lane.file("gh.log").contains("create"));

    titled("sector 12 of o/r, by t: a section-3 thing, secret-apps");
    assert_ne!(lane.pushed(), "", "none of these is private");
}

#[test]
fn names_that_cannot_be_read_stop_the_push_of_a_run_that_reads_every_repo() {
    let lane = run_beside_a_private_repo();
    let open = ["pr", "open", "--work", "1"];
    let file = lane.db.with_file_name("machines.toml");
    let text = "machine = 'here'\n[[remote]]\nmachine = 'there'\nssh = 'host'\n";
    std::fs::write(&file, text).unwrap();
    let why = lane.run("lane", &open).1["message"].to_string();
    assert!(why.contains("those of there were never read"), "{why}");
    std::fs::remove_file(&file).unwrap();

    let last = lane.db.with_file_name("machines-last");
    std::fs::create_dir(&last).unwrap();
    let last = last.join("mac-numbers.json");
    std::fs::write(&last, "{").unwrap();
    let why = lane.run("lane", &open).1["message"].to_string();
    assert!(why.contains("those of mac"), "{why}");
    let sent = |names: Value| {
        let kept = json!({"at": 1, "numbers": names}).to_string();
        std::fs::write(&last, kept).unwrap();
    };
    sent(json!({"lanes": []}));
    let why = lane.run("lane", &open).1["message"].to_string();
    assert!(why.contains("those of mac"), "no names came: {why}");
    sent(json!({"names": {"b/hidden": {"keys": [], "authors": [], "people": null}}}));
    let why = lane.run("lane", &open).1["message"].to_string();
    assert!(why.contains("who commits to b/hidden"), "{why}");
    sent(json!({"names": {"o/.dotfiles": {"keys": [], "authors": [], "people": []}}}));
    let why = lane.run(
        "lane",
        &[&open[..], &["--title", "as in .dotfiles"]].concat(),
    );
    assert!(
        why.1["message"].to_string().contains(".dotfiles"),
        "{why:?}"
    );
    // Of a repo read here the other machine need not have read them.
    sent(
        json!({"names": {"b/hidden": {"keys": [], "authors": [], "people": []},
        "acme/secret-app": {"keys": [], "authors": ["grace-h"], "people": null}}}),
    );
    let why = lane.run("lane", &[&open[..], &["--title", "grace-h asked"]].concat());
    assert!(why.1["message"].to_string().contains("grace-h"), "{why:?}");
    let why = lane.run("lane", &[&open[..], &["--title", "as in hidden"]].concat());
    assert!(why.1["message"].to_string().contains("hidden"), "{why:?}");
    std::fs::remove_file(&last).unwrap();

    std::fs::remove_dir_all(lane.dir.path().join("theirs")).unwrap();
    assert_eq!(lane.run("lane", &open).0, 1);
    assert_eq!(lane.pushed(), "", "the authors there were not read");

    let db = rusqlite::Connection::open(&lane.db).unwrap();
    let sql = "UPDATE lanes SET source_id = 'bot/checks-261229112739354/o/r#1' WHERE id = 1";
    db.execute(sql, []).unwrap();
    lane.run("lane", &[&open[..], &["--title", "SEC-12"]].concat());
    assert_ne!(lane.pushed(), "", "another bot's run is not checked");
}

#[test]
fn a_run_that_reads_every_repo_pushes_no_picture() {
    let lane = ui_lane(UI);
    let png = lane.dir.path().join("a.png");
    let shot = json!([{"label": "Home", "after": png, "new": true}]);
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    let run_of = |bot: &str| {
        let sql =
            "UPDATE lanes SET source = 'bot', source_id = 'bot/' || ?1 || '-261229112739354/o/r#1'";
        db.execute(sql, [bot]).unwrap();
    };
    run_of("changes");
    let (code, err) = capture(&lane, shot.clone());
    let why = err["message"].as_str().unwrap();
    assert!(code == 1 && why.contains("what a picture shows"), "{err}");
    assert_eq!(capture_tip(&lane), "");
    run_of("checks");
    assert_eq!(capture(&lane, shot).0, 0);
}
