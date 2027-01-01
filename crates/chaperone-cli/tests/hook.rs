//! `hook` through the binary and the plugin's shim. The stop hook's test is
//! verify.rs's, on a lane verify made ready.

mod common;

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use chaperone_core::ledger::{Actor, Ledger};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_chaperone");

struct Lane {
    dir: tempfile::TempDir,
    db: PathBuf,
}

impl Lane {
    fn new() -> Lane {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ledger.db");
        let lane = Lane { dir, db };
        let bin = lane.dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let d = lane.dir.path().display();
        let claude = format!("echo x >> {d}/reads\ncat {d}/usage\n");
        common::program(bin.join("claude"), claude);
        lane.cli(&["migrate"]);
        lane.cli(&["work", "create", "--title", "t"]);
        lane.cli(&["work", "claim", "1"]);
        lane
    }

    /// A command as the lane's session, which must succeed; its `data`.
    fn cli(&self, args: &[&str]) -> Value {
        let out = Command::new(BIN)
            .arg("--db")
            .arg(&self.db)
            .args(args)
            .envs([("DAISY_AGENT", "lane"), ("DAISY_SESSION", "lane")])
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take()
    }

    fn sql(&self, sql: &str) {
        let db = rusqlite::Connection::open(&self.db).unwrap();
        db.execute_batch(sql).unwrap();
    }

    fn taken(&self) {
        let other = ["--agent", "other", "--session", "other"];
        self.cli(&[&["work", "claim", "1", "--takeover"][..], &other].concat());
    }

    /// Every event's kind and payload, oldest first: `work events` leaves
    /// out attention.
    fn events(&self) -> Vec<(String, Value)> {
        let db = rusqlite::Connection::open(&self.db).unwrap();
        let mut rows = db
            .prepare("SELECT kind, payload_json FROM events ORDER BY id")
            .unwrap();
        let rows = rows.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)));
        let rows = rows.unwrap().map(|r| r.unwrap());
        rows.map(|(k, p)| (k, serde_json::from_str(&p).unwrap()))
            .collect()
    }

    /// `hook <event>` in the lane's session, `work` its CHAPERONE_WORK;
    /// exits 0, and prints its stdout.
    fn hook(&self, work: Option<&str>, event: &str, input: Value) -> String {
        self.hook_env(work, event, input, &[])
    }

    fn hook_env(
        &self,
        work: Option<&str>,
        event: &str,
        input: Value,
        env: &[(&str, &str)],
    ) -> String {
        let mut cmd = Command::new(BIN);
        cmd.arg("--db").arg(&self.db).args(["hook", event]);
        cmd.envs([("DAISY_AGENT", "lane"), ("DAISY_SESSION", "lane")]);
        let bin = self.dir.path().join("bin");
        cmd.env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        );
        for var in ["CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG", "CLAUDE_CONFIG_DIR"] {
            cmd.env_remove(var);
        }
        cmd.envs(env.iter().copied());
        match work {
            Some(work) => cmd.env("CHAPERONE_WORK", work),
            None => cmd.env_remove("CHAPERONE_WORK"),
        };
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        feed(&mut child, input.to_string().as_bytes());
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{event}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn usage(&self, text: Option<&str>) {
        let _ = std::fs::remove_dir_all(self.dir.path().join("claude-usage"));
        self.usage_later(text);
    }

    fn usage_later(&self, text: Option<&str>) {
        let at = self.dir.path().join("usage");
        match text {
            Some(text) => std::fs::write(at, text).unwrap(),
            None => drop(std::fs::remove_file(at)),
        }
        let kept = std::fs::read_dir(self.dir.path().join("claude-usage"));
        for file in kept.into_iter().flatten().map(|f| f.unwrap().path()) {
            if file.extension().is_some_and(|e| e == "json") {
                let text = std::fs::read(&file).unwrap();
                let mut kept: Value = serde_json::from_slice(&text).unwrap();
                kept["tried_at"] = json!(0);
                std::fs::write(file, kept.to_string()).unwrap();
            }
        }
    }

    fn holds(&self) -> Vec<Value> {
        let held = self.events().into_iter();
        held.filter(|(k, _)| k == "session.held")
            .map(|(_, p)| p)
            .collect()
    }

    fn stops(&self, event: &str, input: Value, env: &[(&str, &str)]) -> String {
        let out = self.hook_env(Some("1"), event, input, env);
        let out: Value = serde_json::from_str(&out).unwrap_or_default();
        assert!(out["stopReason"].is_null() || out["continue"] == false);
        out["stopReason"].as_str().unwrap_or_default().into()
    }

    /// As the dotfiles' `lane-failure.py` does when a turn ends on an API error.
    fn block(&self, blocker: &str) {
        let at = self.cli(&["work", "get", "1"])["updated_at"].take();
        let next = ["--next-action", "tell the lane to continue"];
        let args = ["work", "update", "1", "--status", "blocked", "--blocker"];
        let at = ["--expected-updated-at", at.as_str().unwrap()];
        self.cli(&[&args[..], &[blocker], &next, &at].concat());
    }

    /// The lane's status, blocker and next action once `prompt` reached it.
    fn prompted(&self, prompt: &str) -> Value {
        assert_eq!(
            self.hook(Some("1"), "prompt", json!({"prompt": prompt})),
            ""
        );
        let item = self.cli(&["work", "get", "1"]);
        json!([item["status"], item["blocker"], item["next_action"]])
    }

    fn json(&self, event: &str, input: Value) -> Value {
        serde_json::from_str(&self.hook(Some("1"), event, input)).unwrap()
    }
}

/// Writes `input` to the child's stdin and closes it. A child with nothing
/// to do may exit unread, closing the pipe first: BrokenPipe is fine.
fn feed(child: &mut Child, input: &[u8]) {
    match child.stdin.take().unwrap().write_all(input) {
        Err(e) if e.kind() == ErrorKind::BrokenPipe => {}
        r => r.unwrap(),
    }
}

/// Unset, a cancelled lane and a lane on a retired pipeline (v19). The runner's children never see
/// the lane: `CHAPERONE_WORK` is among the variables chaperone-fake's
/// `an_answer_is_read_from_a_fresh_session` asserts a headless session
/// does not get.
#[test]
fn a_hook_outside_a_lane_does_nothing() {
    let lane = Lane::new();
    lane.cli(&["work", "create", "--title", "u"]);
    lane.cli(&["work", "cancel", "2"]);
    lane.cli(&["work", "create", "--title", "v"]);
    lane.cli(&["work", "claim", "3"]);
    common::restamp(&lane.db, 3, "v19");
    let before = lane.events();
    let input = json!({"error": "rate_limit", "tool_input": {"command": "gh pr create"}});
    for event in ["session-start", "pre-bash", "stop", "stop-failure"] {
        for work in [None, Some("2"), Some("3")] {
            assert_eq!(
                lane.hook(work, event, input.clone()),
                "",
                "{event} {work:?}"
            );
        }
    }
    assert_eq!(lane.events(), before);
}

#[test]
fn session_start_names_the_lane_and_what_is_missing() {
    let lane = Lane::new();
    let out = lane.json("session-start", json!({"source": "startup"}));
    let context = out["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    for want in [
        "work 1",
        "pipeline lean8",
        "smoke_or_no_code",
        "verify --work 1 --hand-off --smoke <script>",
    ] {
        assert!(context.contains(want), "{want}: {context}");
    }
    assert!(!context.contains("check run smoke"), "{context}");
}

#[test]
fn a_bots_lane_starts_with_the_task_chaperone_ships() {
    let lane = Lane::new();
    let run = lane.cli(&["bots", "run", "checks", "--repo", "o/r"]);
    let key = run["key"].as_str().unwrap();
    let create = ["work", "create", "--title", "t", "--source", "github"];
    lane.cli(&[&create[..], &["--source-id", key]].concat());
    lane.cli(&["work", "claim", "2"]);
    let out = lane.json("session-start", json!({"source": "startup"}));
    let context = out["hookSpecificOutput"]["additionalContext"].to_string();
    for want in ["work 2", "It has no issue", "one small PR brings one find"] {
        assert!(context.contains(want), "{want}: {context}");
    }
}

/// An install that edits a prompt of the id edited in place moves its hash
/// (#244): a lane stamped before it still loads by id, and keeps the hash it ran.
#[test]
fn a_lane_stamped_with_an_older_hash_keeps_working() {
    let lane = Lane::new();
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    db.execute("UPDATE lanes SET pipeline_hash = 'older' WHERE id = 1", [])
        .unwrap();
    let out = lane.json("session-start", json!({"source": "startup"}));
    let context = out["hookSpecificOutput"]["additionalContext"].as_str();
    assert!(context.unwrap().contains("smoke_or_no_code"), "{out}");
    let limits = lane.cli(&["pipeline", "limits", "--work", "1"]);
    assert_eq!(limits["limits"]["code_lines"], 400);
    let renewed = lane.cli(&["work", "claim", "1"]);
    assert_eq!(renewed["pipeline_hash"], "older");
    let handoff = lane.dir.path().join("handoff.json");
    let ready = json!({"summary": "s", "status": "review", "ready": true, "commit": "abc1234",
        "brief": {"problem": "p", "solution": "s"}});
    std::fs::write(&handoff, ready.to_string()).unwrap();
    let out = Command::new(BIN)
        .arg("--db")
        .arg(&lane.db)
        .args(["work", "handoff", "1"])
        .arg(&handoff)
        .envs([("DAISY_AGENT", "lane"), ("DAISY_SESSION", "lane")])
        .output()
        .unwrap();
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        err["error"]["details"]["gate"], "no_uncounted_files",
        "{err}"
    );
}

#[test]
fn pre_bash_denies_what_the_binary_owns() {
    let lane = Lane::new();
    let bash = |command: &str| json!({"tool_input": {"command": command}});
    let (merge, ready) = ("chaperone merge", "override");
    // An empty reason: not denied.
    for (command, reason) in [
        ("cd wt && GH_DEBUG=1 gh pr merge 5 --squash", merge),
        ("chaperone work ready 1 --yes;", ready),
        ("chaperone work ready 1 --yes --said \"yes\"", ""),
        ("chaperone work ready 1 --yes --said=yes", ""),
        ("gh pr view \"$PR\" | grep merge", ""),
        ("echo gh pr create", ""),
        ("git commit -m \"no gh pr create here\"", ""),
        ("gh pr view 5", ""),
        ("git status", ""),
    ] {
        let out = lane.hook(Some("1"), "pre-bash", bash(command));
        if reason.is_empty() {
            assert_eq!(out, "", "{command}");
            continue;
        }
        let out = &serde_json::from_str::<Value>(&out).unwrap()["hookSpecificOutput"];
        assert_eq!(out["permissionDecision"], "deny", "{command}");
        let why = out["permissionDecisionReason"].as_str().unwrap();
        assert!(why.contains(reason), "{command}: {why}");
    }
}

fn assert_denied(denied: bool, commands: &[&str]) {
    let lane = Lane::new();
    for command in commands {
        let input = json!({"tool_input": {"command": command}});
        let out = lane.hook(Some("1"), "pre-bash", input);
        assert_eq!(out.contains("\"deny\""), denied, "{command}: {out}");
        assert!(!denied || out.contains("with the Write tool"), "{out}");
    }
}

/// The nine commands denied from 24 to 27 December, cut to what the rule reads.
#[test]
fn the_texts_that_were_denied_pass() {
    assert_denied(
        false,
        &[
            "S=/tmp/x\npython3 - <<'EOF'\nimport re\nnew='''starts `gh pr merge` or more'''\nEOF\n\
             cargo fmt --all -- --check && cargo test\nref=$(chaperone check list --work 7 | head -5)",
            "python3 - <<'E'\ned([('''    /// `gh pr merge` deletes the branch''')])\nE\ncargo fmt --all\n\
             sed -i 's/refused(a(&b))/refused(a)/' x.rs",
            "cat > /tmp/x/mk.py <<'E'\nm=\"\"\"/// Deny `gh pr merge` and `chaperone work ready --yes`\"\"\"\n\
             import subprocess\nE\npython3 /tmp/x/mk.py\ngrep -n 'a\\|b' x.rs | head -4",
            "python3 - <<'E'\nr('`gh pr merge` is denied')\nE\ngit add crates && git commit -q -F - <<'E'\n\
             the hook denies `gh pr merge`\nE\npython3 - \"$G/words.json\" <<'E'\nimport json\nE",
            "git commit -qam \"a merge starts over\" && git status --short\ncat > \"$G/words.json\" <<'EOF'\n\
             {\"summary\": \"`gh pr merge` is not called\"}\nEOF\nchaperone work words 1 \"$G/words.json\" | jq .ok",
            "cat > $G/plan.md <<'E'\n- blocked (`gh pr merge`), also in `bash -c` and `eval`\nE\n\
             chaperone check run plan --work 1 --file $G/plan.md",
            "python3 - <<'E'\ns=s.replace('Denies `gh pr merge`','if base(w) == \"xargs\"')\nE\n\
             cargo fmt --all; bash smoke-1.sh 2>&1 | grep -E 'WRONG|case'",
            "cat > $S/e5.py <<'E'\ns=\"\"\"(chaperone work ready 1 --yes)\"\"\"\nE\npython3 $S/e5.py && cargo fmt\n\
             python3 -I -c '\nimport json\nprint(1)' $S/rows.json",
            "python3 $S/e1.py && cat > $S/e2.py <<'E'\na='''\nchaperone work ready 1 --yes\nsource <(echo x)'''\nE\n\
             python3 $S/e2.py",
        ],
    );
}

#[test]
fn a_message_or_body_about_a_merge_passes() {
    assert_denied(
        false,
        &[
            "cat <<'E' > \"$G/plan.md\"\ngh pr merge 5\nE\nchaperone check run plan",
            "cat <<'E' >> notes.txt\ngh pr merge 5\nE",
            "git add . && git commit -m 'why\ngh pr merge 5\nmore'",
            "git commit -m \"why; gh pr merge 5\" && git status",
            "git commit -m \"$(cat <<'E'\nit's `gh pr merge` (gh pr merge)\nE\n)\"",
            "gh issue create --title t --body 'so (gh pr merge 5) is blocked'",
            "gh pr comment 5 --body=\"so \\`gh pr merge\\` is blocked\"",
            "git commit -m 'x\nchaperone work ready 1 --yes'",
        ],
    );
}

#[test]
fn a_text_that_may_be_run_is_no_exception() {
    assert_denied(
        true,
        &[
            "cat <<'E' | bash\ngh pr merge 5\nE",
            "bash <<'E'\ngh pr merge 5\nE",
            "ssh host bash <<'E'\ngh pr merge 5\nE",
            "cat <<E\n$(gh pr merge 5)\nE",
            "cat > s.txt <<'E'\ngh pr merge 5\nE\nbash s.txt",
            "cat > s.txt <<'E'\ngh pr merge 5\nE\nsource s.txt",
            "cat > s.txt <<'E'\ngh pr merge 5\nE\n. ./s.txt",
            "cat > s.sh <<'E'\ngh pr merge 5\nE\n./s.sh",
            "cat > t.py <<'E'\nimport os\nos.system(\"cd x && gh pr merge 5\")\nE\npython3 t.py",
            "python3 - <<'E'\nimport subprocess\nsubprocess.run('cd x; gh pr merge 5', shell=True)\nE",
            "python3 - <<'E'\nopen('a.sh','w').write('''\ngh pr merge 5\n''')\nE\nbash a.sh",
            "bash -c \"$(cat <<'E'\ngh pr merge 5\nE\n)\"",
            "cat <<'E' > s.sh\ngh pr merge 5\nE\nchaperone verify --work 1 --smoke s.sh",
            "cat <<'E' > s.sh\ngh pr merge 5\nE\ntrue",
            "cat <<'E' > script\ngh pr merge 5\nE",
            "cat <<'E' > a.md > s.sh\ngh pr merge 5\nE",
            "cat > s.txt <<'E'\ngh pr merge 5\nE\nchaperone verify --work 1 --smoke=s.txt",
            "python3 - <<'E' > s.sh\nprint(\"\"\"\ngh pr merge 5\"\"\")\nE\nchaperone check record --run s.sh",
            "git commit -m \"$(gh pr merge 5)\"",
            "git commit -m \"`gh pr merge 5`\"",
            "git commit -m 'x\ngh pr merge 5' && eval \"$(git log -1 --format=%B)\"",
            "git submodule foreach 'git fetch && gh pr merge 5'",
            "git commit -m 'text'\ngh pr merge 5",
            "cat > a.md <<'E'\ntext\nE\ngh pr merge 5",
            "cat > a.md <<'E'\ngh pr merge 5",
            "# it's\ngh pr merge 5 # '",
        ],
    );
}

#[test]
fn a_long_command_is_answered_in_time() {
    for part in [
        "'' ",
        "\"$(",
        "`",
        "./a.b ",
        "cat <<'E'\n",
        "A=b;",
        "\\",
        "é'",
    ] {
        let long = part.repeat(100_000 / part.len());
        assert_denied(true, &[&format!("gh pr merge 5\n{long}")]);
    }
}

#[test]
fn a_merge_in_a_plain_form_is_denied() {
    assert_denied(
        true,
        &[
            "bash -c 'gh pr merge 5'",
            "bash -euo pipefail -c 'cd x\ngh pr merge 5'",
            "X=merge; bash -c \"gh pr $X 5\"",
            "bash -lc \"cd x; gh pr merge 5\"",
            "X=merge; gh pr $X 5",
            "export G=gh && \"$G\" pr merge 5",
            "X=view; X=merge; gh pr \"${X}\" 5",
            "gh api -X PUT repos/o/r/pulls/5/merge",
            "gh api \"repos/$R/pulls/$N/merge\" --method=put -f merge_method=squash",
            "gh api graphql -f query='mutation($i: ID!) { mergePullRequest(input: {}) { clientMutationId } }'",
            "gh api graphql -f query='mutation { enablePullRequestAutoMerge(input: {}) { clientMutationId } }'",
        ],
    );
    assert_denied(
        false,
        &[
            "X=view; gh pr $X 5",
            "gh api repos/o/r/pulls/5/merge",
            "gh api repos/o/r/pulls/5/comments -f body='a merge'",
            "gh api graphql -f query='mutation { resolveReviewThread(input: {}) { clientMutationId } }'",
            "bash -c 'gh pr view 5' && git merge main",
            "bash -lc 'cargo test -q'; grep -rn 'gh pr merge' docs",
            "bash -c 'grep -rn \"gh pr merge\" docs'",
        ],
    );
}

#[test]
fn claude_code_asks_the_hook_about_every_bash_command() {
    let hooks = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/hooks/hooks.json");
    let hooks: Value = serde_json::from_slice(&std::fs::read(hooks).unwrap()).unwrap();
    let on = &hooks["hooks"]["PreToolUse"][0];
    let hook = &on["hooks"][0];
    assert_eq!(on["matcher"], "Bash");
    assert!(hook["command"].as_str().unwrap().contains(" pre-bash "));
    assert_eq!(hook["if"], Value::Null, "an `if` misses `bash -c`");
}

#[test]
fn a_lane_that_ended_is_refused_a_merge_and_nothing_else_changes() {
    for status in ["done", "cancelled"] {
        let lane = Lane::new();
        let db = rusqlite::Connection::open(&lane.db).unwrap();
        let end = "UPDATE lanes SET status = ?1, agent = NULL, session = NULL WHERE id = 1";
        db.execute(end, [status]).unwrap();
        let bash = |command: &str| {
            let input = json!({"tool_input": {"command": command}});
            lane.hook(Some("1"), "pre-bash", input)
        };
        for merge in ["gh pr merge 0", "bash -c 'gh pr merge 0'"] {
            let out: Value = serde_json::from_str(&bash(merge)).unwrap();
            let out = &out["hookSpecificOutput"];
            assert_eq!(out["permissionDecision"], "deny", "{status}: {merge}");
        }
        assert_eq!(bash("gh pr view 0"), "", "{status}");
        let before = lane.events().len();
        for event in ["session-start", "stop", "stop-failure", "prompt"] {
            let input = json!({"prompt": "go on", "error": "server_error"});
            assert_eq!(lane.hook(Some("1"), event, input), "", "{status}: {event}");
        }
        assert_eq!(lane.events().len(), before, "{status}");
    }
}

#[test]
fn verify_asks_for_no_commit_and_for_the_lanes_words_until_they_are_stored() {
    let lane = Lane::new();
    let verify = json!({"tool_input": {"command": "chaperone verify --work 1 --smoke s.sh"}});
    let out = &lane.json("pre-bash", verify.clone())["hookSpecificOutput"];
    let ask = out["additionalContext"].as_str().unwrap();
    assert!(
        ask.starts_with("Commit nothing until verify ends. "),
        "{ask}"
    );
    assert!(ask.contains("chaperone work words 1 "), "{ask}");
    assert_eq!(out["permissionDecision"], Value::Null);

    let file = lane.dir.path().join("words.json");
    let words = json!({"summary": "s", "brief": {"goal": "g", "merge_case": "m",
        "problem": "p", "solution": "s"}});
    std::fs::write(&file, words.to_string()).unwrap();
    lane.cli(&["work", "words", "1", file.to_str().unwrap()]);
    let out = lane.json("pre-bash", verify);
    let context = &out["hookSpecificOutput"]["additionalContext"];
    assert_eq!(context, "Commit nothing until verify ends.");
}

#[test]
fn pre_bash_lets_the_lane_open_its_pr_but_not_merge_it() {
    let lane = Lane::new();
    let bash = |command: &str| json!({"tool_input": {"command": command}});
    for command in ["gh pr create --fill", "gh pr edit 5 --title x"] {
        assert_eq!(
            lane.hook(Some("1"), "pre-bash", bash(command)),
            "",
            "{command}"
        );
    }
    let out = lane.json("pre-bash", bash("gh pr merge 5 --squash"));
    assert_eq!(
        out["hookSpecificOutput"]["permissionDecision"], "deny",
        "{out}"
    );
}

#[test]
fn stop_failure_records_again_only_after_the_lane_moves() {
    let lane = Lane::new();
    let before = lane.events().len();
    let stopped = || lane.hook(Some("1"), "stop-failure", json!({"error": "rate_limit"}));
    assert_eq!(stopped(), "");
    assert_eq!(stopped(), "");
    lane.taken();
    assert_eq!(stopped(), "");
    let events = lane.events();
    let kinds: Vec<_> = events[before..].iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "attention.recorded",
            "lane.taken_over",
            "attention.recorded"
        ]
    );
    let payload = &events[before].1;
    let got = (&payload["type"], &payload["note"]);
    assert_eq!(got, (&json!("stopped"), &json!("rate_limit")));
}

/// A `rate_limit` stop leaves its Claude session id on the lane, once per
/// id, for a resume on another account; another kind, or a lane the session
/// no longer holds, gets none.
#[test]
fn a_rate_limit_stop_records_the_claude_session() {
    let lane = Lane::new();
    let before = lane.events().len();
    let stop = |error: &str, session: &str| {
        let input = json!({"error": error, "session_id": session});
        assert_eq!(lane.hook(Some("1"), "stop-failure", input), "");
    };
    stop("rate_limit", "s1");
    stop("rate_limit", "s1");
    stop("server_error", "s2");
    lane.taken();
    stop("rate_limit", "s3");
    let events = lane.events();
    let kinds: Vec<_> = events[before..].iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "lane.updated",
            "attention.recorded",
            "attention.recorded",
            "lane.taken_over",
            "attention.recorded"
        ]
    );
    assert_eq!(events[before].1["changed"]["cli_session_id"]["to"], "s1");
    assert_eq!(lane.cli(&["work", "get", "1"])["cli_session_id"], "s1");
}

/// A stub herdr on PATH that appends its argv to herdr.log and exits
/// `$HERDR_EXIT`, and `stop-failure` on `error` with the resume waiting
/// `wait` seconds.
struct Resumes<'a> {
    lane: &'a Lane,
    path: String,
    log: PathBuf,
}

impl Resumes<'_> {
    fn new(lane: &Lane) -> Resumes<'_> {
        let bin = lane.dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log = lane.dir.path().join("herdr.log");
        let stub = format!(
            "echo \"$*\" >> {}\nexit ${{HERDR_EXIT:-0}}\n",
            log.display()
        );
        common::program(bin.join("herdr"), stub);
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        Resumes { lane, path, log }
    }

    fn stop(&self, error: &str, wait: &str, herdr_exit: &str) {
        let env = [
            ("PATH", self.path.as_str()),
            ("CHAPERONE_RESUME_WAIT", wait),
            ("HERDR_EXIT", herdr_exit),
        ];
        let input = json!({"error": error});
        assert_eq!(
            self.lane.hook_env(Some("1"), "stop-failure", input, &env),
            ""
        );
    }

    fn streak(&self) -> String {
        let ledger = Ledger::open(&self.lane.db).unwrap();
        let (after, nudges) = ledger.nudge_streak(1).unwrap();
        json!({"after": after, "nudges": nudges, "error": "server_error", "wait": 0}).to_string()
    }

    fn resume(&self, streak: &str) {
        let env = [("PATH", self.path.as_str()), ("CHAPERONE_RESUME", streak)];
        let said = self.lane.hook_env(Some("1"), "resume", json!({}), &env);
        assert_eq!(said, "");
    }

    /// herdr's calls once there are `n`, or after 10 s; for 0, after `secs`.
    fn prompts(&self, n: usize, secs: f64) -> Vec<String> {
        let read = || std::fs::read_to_string(&self.log).unwrap_or_default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        if n == 0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(secs));
        }
        while read().lines().count() < n && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        read().lines().map(String::from).collect()
    }

    fn nudges(&self) -> Vec<Value> {
        let events = self.lane.events().into_iter();
        let nudged = events.filter(|(k, p)| k == "attention.recorded" && p["type"] == "nudged");
        nudged.map(|(_, p)| json!([p["by"], p["note"]])).collect()
    }
}

/// A turn stopped on `server_error` (5xx, 529 overloaded, a network
/// failure) is prompted to carry on twice at most until the lane moves
/// (#415); every other kind only records `stopped`. A herdr that fails
/// leaves the nudge recorded and the hook silent.
#[test]
fn stop_failure_resumes_a_transient_error_twice_per_streak() {
    let lane = Lane::new();
    let r = Resumes::new(&lane);
    for error in [
        "rate_limit",
        "authentication_failed",
        "invalid_request",
        "unknown",
    ] {
        r.stop(error, "0", "0");
    }
    assert_eq!(r.prompts(0, 1.5), Vec::<String>::new());
    let prompt = |n| {
        format!(
            "agent prompt lane Chaperone (auto-resume {n}/2): your turn ended on server_error. \
             Carry on where you left off."
        )
    };
    r.stop("server_error", "0", "1");
    assert_eq!(r.prompts(1, 0.0), [prompt(1)]);
    r.stop("server_error", "0", "0");
    assert_eq!(r.prompts(2, 0.0), [prompt(1), prompt(2)]);
    r.stop("server_error", "0", "0");
    assert_eq!(r.prompts(0, 1.5).len(), 2);
    lane.cli(&["work", "claim", "1"]);
    r.stop("server_error", "0", "0");
    assert_eq!(r.prompts(3, 0.0), [prompt(1), prompt(2), prompt(1)]);
    let note = |n| {
        json!([
            "orchestrator",
            format!("auto-resume {n}/2 after server_error")
        ])
    };
    assert_eq!(r.nudges(), [note(1), note(2), note(1)]);
}

/// The resume prompts only a lane this session holds on a live lease, and
/// does nothing when the lane moved or closed during its wait.
#[test]
fn resume_does_nothing_once_the_lane_moved_or_left() {
    let lane = Lane::new();
    let r = Resumes::new(&lane);
    common::let_go(&lane.db, "lane", "1");
    r.stop("server_error", "0", "0");
    assert_eq!(r.prompts(0, 1.5), Vec::<String>::new());
    lane.cli(&["work", "claim", "1"]);
    assert_eq!(r.nudges(), Vec::<Value>::new());
    r.resume(&r.streak());
    assert_eq!(r.prompts(1, 0.0).len(), 1);
    for step in ["claim", "cancel"] {
        let before = r.streak();
        lane.cli(&["work", step, "1"]);
        r.resume(&before);
        assert_eq!(r.prompts(1, 0.0).len(), 1, "{step}");
        assert_eq!(r.nudges().len(), 1, "{step}");
    }
}

/// A prompt typed into the lane is attention `prompted`, by the
/// orchestrator when it says so, and `stats` counts it; a slash command
/// and a prompt chaperone's own tools or Claude Code sent are not. The same prompt twice
/// counts twice, and a long first line is cut to a note.
#[test]
fn prompt_records_what_was_typed_into_the_lane() {
    let lane = Lane::new();
    let before = lane.events().len();
    let long = "x".repeat(600);
    for prompt in [
        "/chaperone:lane o/r#1 --work 1",
        "Owner (chaperone-ui): yes. Carry on.",
        "Owner check (chaperone-ui), round 1, on abc: fix it.",
        "<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>",
        "Chaperone (auto-resume 1/2): your turn ended on server_error. Carry on.",
        "Orchestrator: take option A.\nThen go on.",
        "Decide this yourself.",
        "Decide this yourself.",
        "Run\tthis.",
        "Ownership is yours.",
        "/Users/me/x.rs:12 fails.",
        &long,
    ] {
        assert_eq!(
            lane.hook(Some("1"), "prompt", json!({"prompt": prompt})),
            ""
        );
    }
    let events = lane.events();
    let got: Vec<_> = events[before..]
        .iter()
        .map(|(k, p)| json!([k, p["type"], p["by"], p["note"]]))
        .collect();
    let row = |by, note| json!(["attention.recorded", "prompted", by, note]);
    let want = [
        row("orchestrator", "Orchestrator: take option A."),
        row("owner", "Decide this yourself."),
        row("owner", "Decide this yourself."),
        row("owner", "Run this."),
        row("owner", "Ownership is yours."),
        row("owner", "/Users/me/x.rs:12 fails."),
        row("owner", &long[..500]),
    ];
    assert_eq!(got, want);
    let out = Command::new(BIN)
        .arg("--db")
        .arg(&lane.db)
        .args(["stats", "--work", "1"])
        .output()
        .unwrap();
    let stats: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        stats["data"]["lanes"][0]["attention"],
        json!({"prompted": 7})
    );
}

/// A token at the cut is dropped whole: half of one would not be redacted.
#[test]
fn a_prompts_text_is_kept_up_to_a_word() {
    let lane = Lane::new();
    let token = format!("ghp_{}", "a".repeat(36));
    let long = format!("{}{token}", "word ".repeat(797));
    let body = |prompt: &str| {
        lane.hook(Some("1"), "prompt", json!({"prompt": prompt}));
        lane.events().pop().unwrap().1["body"].take()
    };
    assert_eq!(
        body(&format!("One.\nUse {token}\there.")),
        "One. Use [redacted:github_token] here."
    );
    assert_eq!(body(&long), "word ".repeat(797).trim_end());
}

/// Any prompt that reaches a lane stopped on an API error lifts the block
/// (#504), the auto-resume's too, and the inbox lists it again only when the
/// next turn fails.
#[test]
fn a_prompt_lifts_an_api_block() {
    let lane = Lane::new();
    let inbox = || lane.cli(&["inbox", "--json"])["items"].clone();
    let resume = "Chaperone (auto-resume 1/2): your turn ended on server_error. Carry on.";
    lane.block("api: overloaded");
    assert_eq!(lane.prompted("go on"), json!(["active", null, null]));
    let handoff = lane.dir.path().join("handoff.json");
    let next = json!({"summary": "s", "status": "active", "next_action": "step 4"});
    std::fs::write(&handoff, next.to_string()).unwrap();
    lane.cli(&["work", "handoff", "1", handoff.to_str().unwrap()]);
    for prompt in ["go on", resume, "<task-notification>"] {
        lane.hook(Some("1"), "stop-failure", json!({"error": "server_error"}));
        lane.block("api: overloaded");
        assert_eq!(inbox()[0]["why"], "api: overloaded", "{prompt}");
        assert_eq!(lane.prompted(prompt), json!(["active", null, "step 4"]));
        assert_eq!(inbox(), json!([]), "{prompt}");
    }
}

/// Another blocker, or a lane another session holds now, keeps its block; a
/// lane in review loses a left-over one and stays in review.
#[test]
fn a_prompt_lifts_no_other_block() {
    let stays = |b: &str| json!(["blocked", b, "tell the lane to continue"]);
    for blocker in ["paused by owner", "apis are down"] {
        let lane = Lane::new();
        lane.block(blocker);
        assert_eq!(lane.prompted("go on"), stays(blocker));
    }
    let lane = Lane::new();
    lane.block("api: auth");
    let at = lane.cli(&["work", "get", "1"])["updated_at"].take();
    let review = ["work", "update", "1", "--status", "review"];
    let at = ["--expected-updated-at", at.as_str().unwrap()];
    lane.cli(&[&review[..], &at].concat());
    let left = json!(["review", null, "tell the lane to continue"]);
    assert_eq!(lane.prompted("go on"), left);

    let lane = Lane::new();
    lane.block("api: auth");
    lane.taken();
    assert_eq!(lane.prompted("go on"), stays("api: auth"));
}

/// The block, written while the resume waits, and its lift are no move of
/// the lane: the resume still prompts, and two stay the cap.
#[test]
fn an_api_block_and_its_lift_keep_the_resume_streak() {
    let lane = Lane::new();
    let r = Resumes::new(&lane);
    for n in 1..=2 {
        r.stop("server_error", "1", "0");
        lane.block("api: overloaded");
        assert_eq!(r.prompts(n, 0.0).len(), n);
        lane.prompted("Chaperone (auto-resume): carry on.");
    }
    r.stop("server_error", "1", "0");
    lane.block("api: overloaded");
    assert_eq!(r.prompts(0, 2.5).len(), 2);
}

/// Silent unless the lane is set and `chaperone` answers with exit 0; its
/// stdin passes through and its stderr never shows.
#[test]
fn the_shim_is_silent_unless_chaperone_answers() {
    let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/hooks/chaperone-hook.sh");
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("chaperone");
    common::program(&fake, "cat\necho err >&2\nexit $FAKE_EXIT\n");
    let with = format!("{}:/usr/bin:/bin", dir.path().display());
    for (work, path, exit, want) in [
        (None, with.as_str(), "0", ""),
        (Some("1"), "/usr/bin:/bin", "0", ""),
        (Some("1"), &with, "1", ""),
        (Some("1"), &with, "0", "in\n"),
    ] {
        let mut cmd = Command::new(&shim);
        cmd.arg("stop").env("PATH", path).env("FAKE_EXIT", exit);
        match work {
            Some(work) => cmd.env("CHAPERONE_WORK", work),
            None => cmd.env_remove("CHAPERONE_WORK"),
        };
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        feed(&mut child, b"in");
        let out = child.wait_with_output().unwrap();
        let got = (out.status.code(), &*String::from_utf8_lossy(&out.stdout));
        assert_eq!(
            (got, out.stderr.len()),
            ((Some(0), want), 0),
            "{work:?} {path} {exit}"
        );
    }
}

/// `stop` records the lane session's tokens from its transcript, once, on
/// the item it claimed last: `CHAPERONE_WORK` still names the first, now
/// cancelled (#387).
#[test]
fn stop_reports_the_lanes_usage() {
    let lane = Lane::new();
    let wt = lane.dir.path().join("wt");
    let project = lane.dir.path().join("projects/p");
    std::fs::create_dir_all(&project).unwrap();
    let cwd = wt.to_str().unwrap();
    lane.cli(&["work", "create", "--title", "u"]);
    lane.cli(&["work", "claim", "2", "--worktree", cwd]);
    lane.cli(&["work", "cancel", "1"]);
    let usage = json!({"input_tokens": 5, "cache_read_input_tokens": 7,
        "cache_creation_input_tokens": 1, "output_tokens": 2});
    let lines = [
        json!({"type": "user", "cwd": cwd}),
        json!({"type": "assistant", "message": {"id": "m1", "model": "claude-x",
            "usage": usage, "stop_reason": "end_turn"}}),
    ];
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(project.join("s1.jsonl"), text).unwrap();
    let input = json!({"transcript_path": project.join("s1.jsonl")});
    for _ in 0..2 {
        assert_eq!(lane.hook(Some("1"), "stop", input.clone()), "");
    }
    let usage: Vec<Value> = lane
        .events()
        .into_iter()
        .filter(|(k, _)| k == "usage.reported")
        .map(|(_, p)| p)
        .collect();
    assert_eq!(usage.len(), 1);
    assert_eq!(
        (&usage[0]["source"], &usage[0]["input_total"]),
        (&json!("parent"), &json!(13))
    );
}

/// A done lane's stop names the first queued item on its lane key, by
/// `lane_pos`, once, with no spec on either (#393); a cancelled lane, a lane with no key or none
/// queued on it stay silent.
#[test]
fn stop_on_a_done_lane_names_its_next_queued_item() {
    let lane = Lane::new();
    let sql = |s: &str| {
        let db = rusqlite::Connection::open(&lane.db).unwrap();
        db.execute_batch(s).unwrap();
    };
    for (id, key, pos) in [
        ("o/r#3", "L", "3"),
        ("o/r#9", "M", "1"),
        ("o/r#2", "L", "2"),
    ] {
        lane.cli(&[
            "work",
            "create",
            "--title",
            "u",
            "--source",
            "github",
            "--source-id",
            id,
            "--lane",
            key,
            "--lane-pos",
            pos,
        ]);
    }
    lane.cli(&["work", "create", "--title", "v"]);
    let stop = |active: bool| lane.hook(Some("1"), "stop", json!({"stop_hook_active": active}));
    sql("UPDATE lanes SET status = 'done' WHERE id = 1");
    assert_eq!(stop(false), "");
    // The lane key alone, set through the CLI with no spec, as spawn sets it.
    sql("UPDATE lanes SET status = 'claimed' WHERE id = 1");
    let at = lane.cli(&["work", "get", "1"])["updated_at"].clone();
    let args = ["--lane", "L", "--lane-pos", "1", "--expected-updated-at"];
    let item = lane.cli(&[&["work", "update", "1"][..], &args, &[at.as_str().unwrap()]].concat());
    assert_eq!(
        (&item["lane_key"], &item["spec_id"]),
        (&json!("L"), &Value::Null)
    );
    sql("UPDATE lanes SET status = 'done' WHERE id = 1");
    let out: Value = serde_json::from_str(&stop(false)).unwrap();
    assert_eq!(out["decision"], "block");
    let reason = out["reason"].as_str().unwrap();
    assert!(reason.contains("`o/r#2 --work 4`"), "{reason}");
    assert_eq!(stop(true), "");
    sql("UPDATE lanes SET status = 'cancelled' WHERE id = 1");
    assert_eq!(stop(false), "");
    sql("UPDATE lanes SET status = 'done' WHERE id = 1;
         UPDATE lanes SET status = 'claimed' WHERE id IN (2, 4)");
    assert_eq!(stop(false), "");
}

#[test]
fn stop_blocks_a_lane_that_needs_someone_and_asked_nothing() {
    let lane = Lane::new();
    let stop = |handoff: Value| {
        let file = lane.dir.path().join("handoff.json");
        std::fs::write(&file, handoff.to_string()).unwrap();
        lane.cli(&["work", "handoff", "1", file.to_str().unwrap()]);
        lane.hook(Some("1"), "stop", json!({"stop_hook_active": false}))
    };
    let needs = json!({"summary": "s", "status": "active", "next_action": "needs you: a key"});
    let mute = json!({"summary": "s", "status": "blocked"});
    let ci = json!({"summary": "s", "status": "blocked", "blockers": ["CI on o/r#5"]});
    let works = json!({"summary": "s", "status": "active", "next_action": "step 4"});
    for (handoff, sent_back) in [(&needs, true), (&mute, true), (&ci, false), (&works, false)] {
        let out = stop(handoff.clone());
        assert_eq!(out.contains("\"block\""), sent_back, "{handoff}: {out}");
        assert_eq!(out.contains("chaperone ask --work 1 "), sent_back, "{out}");
    }
    let update = |next: &str| {
        let at = lane.cli(&["work", "get", "1"])["updated_at"].take();
        let args = ["work", "update", "1", "--next-action", next];
        let at = ["--expected-updated-at", at.as_str().unwrap()];
        lane.cli(&[&args[..], &at].concat());
        lane.hook(Some("1"), "stop", json!({}))
    };
    assert!(update("needs you: a key").contains("chaperone ask"));
    assert_eq!(update("step 5"), "");
    stop(needs.clone());
    let again = json!({"stop_hook_active": true});
    assert_eq!(lane.hook(Some("1"), "stop", again), "");

    let ask = ["ask", "--work=1", "--to=owner", "--reason=question.scope"];
    let rest = ["Which key?", "--recommend=a", "--checked=c", "--blocks=all"];
    let id = lane.cli(&[&ask[..], &rest].concat())["event_id"].to_string();
    assert_eq!(stop(needs.clone()), "");
    let owner = ["--agent=owner", "--session=cli"];
    lane.cli(&[&["answer", &id, "Key a."][..], &owner].concat());
    let answered = lane.hook(Some("1"), "stop", json!({}));
    assert!(answered.contains("Key a."), "{answered}");
    assert!(!answered.contains("chaperone ask"), "{answered}");
    assert!(
        stop(needs).contains("chaperone ask"),
        "a new stop, a new question"
    );
}

const FULL: &str = "Current week (all models): 98% used";

#[test]
fn a_batch_on_a_full_login_stops_the_session_and_holds_it_once() {
    let lane = Lane::new();
    let batch = || lane.stops("tool-batch", json!({"model": "claude-opus-5-6"}), &[]);
    lane.usage(Some("Current week (all models): 97% used"));
    assert_eq!(batch(), "");
    assert_eq!(lane.holds(), Vec::<Value>::new());
    let item = lane.cli(&["work", "get", "1"]);

    lane.usage(Some(FULL));
    for _ in 0..2 {
        let why = batch();
        assert!(why.contains("no room, week at 98% used"), "{why}");
        assert!(why.contains("chaperone work go-on 1"), "{why}");
    }
    let holds = lane.holds();
    assert_eq!(holds.len(), 1);
    let hold = |k: &str| holds[0][k].clone();
    assert_eq!(
        (hold("on"), hold("agent"), hold("work")),
        (json!(true), json!("lane"), json!(1))
    );
    let kept = lane.cli(&["work", "get", "1"]);
    for field in ["status", "session", "lease_expires_at"] {
        assert_eq!(kept[field], item[field], "{field}");
    }
}

#[test]
fn which_limit_stops_which_session() {
    let model = "Current week (all models): 10% used\nCurrent week (Opus): 99% used";
    let credits = "You are currently using your overages to power your Claude Code usage\n\
         Current week (all models): 40% used";
    let subscription = "You are currently using your subscription to power your Claude Code usage\n\
         Current week (all models): 40% used";
    let spare = [("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG", "1")];
    let key = [("ANTHROPIC_API_KEY", "k")];
    let opus = json!({"model": "claude-opus-5-6"});
    for (usage, input, env, want) in [
        (Some(model), &opus, &[][..], "Opus"),
        (Some(model), &json!({"model": "claude-haiku-5-5"}), &[], ""),
        (Some(model), &json!({}), &[], ""),
        (Some(credits), &opus, &[], "paid usage credits in use"),
        (Some(subscription), &opus, &[], ""),
        (Some(FULL), &opus, &spare, ""),
        (Some(FULL), &opus, &key, ""),
        (None, &opus, &[], ""),
    ] {
        let lane = Lane::new();
        lane.usage(usage);
        let why = lane.stops("tool-batch", input.clone(), env);
        assert_eq!(why.is_empty(), want.is_empty(), "{usage:?} {input} {why}");
        assert!(why.contains(want), "{usage:?} {input} {why}");
    }
    let lane = Lane::new();
    lane.usage(Some("Current week (all models): 91% used"));
    assert_eq!(lane.stops("tool-batch", json!({}), &[]), "");
    lane.usage_later(None);
    let why = lane.stops("tool-batch", json!({}), &[]);
    assert!(why.contains("cannot be read now"), "{why}");
}

#[test]
fn the_owners_own_chat_is_not_stopped_and_reads_nothing() {
    let lane = Lane::new();
    lane.usage(Some(FULL));
    for event in ["tool-batch", "prompt", "stop"] {
        assert_eq!(lane.hook(None, event, json!({"prompt": "hi"})), "");
    }
    assert!(!lane.dir.path().join("reads").exists());
}

#[test]
fn a_subagent_is_stopped_and_its_session_not_held_for_it() {
    let lane = Lane::new();
    lane.usage(Some(FULL));
    let why = lane.stops("tool-batch", json!({"agent_id": "a1"}), &[]);
    assert!(why.contains("98% used"), "{why}");
    assert_eq!(lane.holds(), Vec::<Value>::new());
}

/// Claude Code keeps a prompt it stopped in the chat, so an answer in it is read.
#[test]
fn a_prompt_is_stopped_while_full_and_ends_the_hold_once_there_is_room() {
    let lane = Lane::new();
    let id = common::typed_after_a_question(&lane.db);
    let owner = ["--agent", "owner", "--session", "o"];
    lane.cli(&[&["answer", &id.to_string(), "Yes."][..], &owner].concat());
    let opus = "Current week (all models): 10% used\nCurrent week (Opus): 99% used";
    lane.usage(Some(opus));
    let said = |m: &str| json!({"type": "assistant", "message": {"model": m}}).to_string();
    let transcript = lane.dir.path().join("t.jsonl");
    let lines = [said("claude-opus-5-6"), said("<synthetic>")].join("\n");
    std::fs::write(&transcript, lines).unwrap();
    let text = format!("Chaperone (answer {id}): Yes.");
    let prompt = json!({"prompt": text, "transcript_path": transcript});
    let why = lane.stops("prompt", prompt.clone(), &[]);
    assert!(why.contains("Opus"), "an idle session's model: {why}");
    let read = |(k, p): &(String, Value)| k == "attention.recorded" && p["type"] == "read";
    assert_eq!(lane.events().iter().filter(|e| read(e)).count(), 1);
    assert_eq!(lane.holds().len(), 1);

    lane.usage(Some("Current week (Opus): 1% used"));
    assert_eq!(lane.stops("prompt", prompt.clone(), &[]), "");
    assert_eq!(lane.stops("prompt", prompt, &[]), "");
    let holds = lane.holds();
    assert_eq!((holds.len(), &holds[1]["on"]), (2, &json!(false)));
}

#[test]
fn a_stop_that_would_send_a_full_session_on_ends_it_with_that_reason() {
    let lane = Lane::new();
    lane.usage(Some(FULL));
    assert_eq!(lane.stops("stop", json!({}), &[]), "");
    assert_eq!(lane.holds(), Vec::<Value>::new(), "it waits for nothing");
    let at = lane.cli(&["work", "get", "1"])["updated_at"].take();
    let at = ["--expected-updated-at", at.as_str().unwrap()];
    let needs = ["work", "update", "1", "--next-action", "needs you: a key"];
    lane.cli(&[&needs[..], &at].concat());
    let why = lane.stops("stop", json!({}), &[]);
    assert!(
        why.contains("When it goes on: This lane needs someone"),
        "{why}"
    );
    assert_eq!(lane.holds().len(), 1);
}

#[test]
fn a_rate_limit_stop_of_a_full_login_is_held() {
    let lane = Lane::new();
    lane.usage(Some("Current week (all models): 40% used"));
    lane.hook(Some("1"), "stop-failure", json!({"error": "rate_limit"}));
    assert_eq!(lane.holds().len(), 0, "a passing 429");
    lane.usage(Some("Current week (all models): 100% used"));
    lane.hook(Some("1"), "stop-failure", json!({"error": "rate_limit"}));
    assert_eq!(lane.holds().len(), 1);
}

#[test]
fn a_prompt_after_a_model_switch_is_not_stopped_for_the_old_model() {
    let lane = Lane::new();
    lane.usage(Some(
        "Current week (all models): 10% used\nCurrent week (Opus): 99% used",
    ));
    let transcript = lane.dir.path().join("t.jsonl");
    let answer = json!({"type": "assistant", "message": {"model": "claude-opus-5-6"}});
    let switch = "<command-name>/model</command-name><command-args>sonnet</command-args>";
    let switch = json!({"type": "user", "message": {"content": switch}});
    let prompt = json!({"prompt": "go on", "transcript_path": transcript});
    for (lines, stops) in [
        (vec![&answer], true),
        (vec![&answer, &switch], false),
        (vec![&answer, &switch, &answer], true),
    ] {
        let lines: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&transcript, &lines).unwrap();
        let why = lane.stops("prompt", prompt.clone(), &[]);
        assert_eq!(!why.is_empty(), stops, "{lines}{why}");
    }
}

/// #842: a lane can do all its work in one turn, so a batch of tool calls stops it too.
#[test]
fn a_bots_run_past_its_token_limit_is_stopped() {
    for event in ["tool-batch", "stop"] {
        past_its_limit(event);
    }
}

/// Lane 2, a run of a bot with a limit of 10 tokens, in the folder `wt`.
fn run_of_a_bot() -> Lane {
    run_of("checks")
}

fn run_of(bot: &str) -> Lane {
    let lane = Lane::new();
    let wt = lane.dir.path().join("wt");
    let run = lane.cli(&["bots", "run", bot, "--repo", "o/r"]);
    let key = run["key"].as_str().unwrap();
    let limit = "UPDATE events SET payload_json = json_set(payload_json, '$.token_limit', 10)
        WHERE kind = 'queue.added'";
    lane.sql(limit);
    let create = ["work", "create", "--title", "t", "--source-id", key];
    lane.cli(&create);
    lane.cli(&["work", "claim", "2", "--worktree", wt.to_str().unwrap()]);
    lane.cli(&["work", "cancel", "1"]);
    std::fs::create_dir_all(lane.dir.path().join("projects/p")).unwrap();
    lane
}

/// A transcript of the run with 20 new tokens, as the hook's input.
fn past(lane: &Lane) -> Value {
    let transcript = lane.dir.path().join("projects/p/s1.jsonl");
    let usage = json!({"input_tokens": 10, "output_tokens": 10});
    let said = json!({"id": "m", "model": "claude-x", "usage": usage, "stop_reason": "end_turn"});
    let text = format!(
        "{}\n{}\n",
        json!({"type": "user", "cwd": lane.dir.path().join("wt")}),
        json!({"type": "assistant", "message": said})
    );
    std::fs::write(&transcript, text).unwrap();
    json!({"transcript_path": transcript})
}

#[test]
fn a_bots_run_that_became_ready_during_the_count_is_not_stopped() {
    for event in ["tool-batch", "stop"] {
        let lane = run_of_a_bot();
        lane.sql(
            "CREATE TRIGGER ready AFTER INSERT ON events WHEN NEW.kind = 'usage.reported'
             BEGIN UPDATE lanes SET status = 'review' WHERE id = 2; END",
        );
        assert_eq!(lane.hook(Some("2"), event, past(&lane)), "", "{event}");
        assert_eq!(lane.cli(&["work", "get", "2"])["status"], "review");
        let used = &lane.cli(&["bots", "list"])["items"][0]["runs"][0]["tokens"];
        assert_eq!(used, 20, "it was counted, and past its limit");
    }
}

#[test]
fn a_bots_run_whose_tokens_cannot_be_counted_is_stopped_at_the_end_of_its_turn() {
    let broken = |lane: &Lane| {
        let input = past(lane);
        lane.sql("UPDATE lanes SET worktree_path = 'wt' WHERE id = 2");
        input
    };
    let none = |lane: &Lane| json!({"transcript_path": lane.dir.path().join("projects/p/s.jsonl")});
    let no_usage = |lane: &Lane| {
        let input = past(lane);
        let transcript = input["transcript_path"].as_str().unwrap();
        let text = std::fs::read_to_string(transcript).unwrap();
        std::fs::write(transcript, text.replace(r#""usage":"#, r#""none":"#)).unwrap();
        input
    };
    let cases = [
        (
            &broken as &dyn Fn(&Lane) -> Value,
            "usage needs an absolute folder",
        ),
        (&none, "no transcript of its worktree has any"),
        (&no_usage, "no transcript of its worktree has any"),
    ];
    for (input, why) in cases {
        let lane = run_of_a_bot();
        let input = input(&lane);
        lane.sql(
            r#"INSERT INTO events (at, lane_id, kind, idempotency_key, payload_json)
               SELECT max(at), 2, 'usage.reported', 'usage:2:review',
               '{"source": "harness", "uncached_input": 1, "output": 1}' FROM events"#,
        );
        let hook = |event: &str| lane.hook(Some("2"), event, input.clone());
        let status = |to: &str| lane.sql(&format!("UPDATE lanes SET status = '{to}' WHERE id = 2"));
        assert_eq!(hook("tool-batch"), "", "the next batch counts again");
        status("review");
        assert_eq!(hook("stop"), "", "a ready run waits for its merge");
        status("active");
        let session = Actor {
            agent: Some("lane".into()),
            session: Some("lane".into()),
        };
        let ci = |head: Option<&str>, why: Option<&str>| {
            let ledger = Ledger::open(&lane.db).unwrap();
            let wait = ledger.wait_for_ci(&session, 2, head, None, why);
            wait.unwrap().unwrap();
        };
        ci(Some("abc1234"), None);
        assert_eq!(hook("stop"), "", "it waits for its CI");
        ci(None, Some("CI is red"));
        let out: Value = serde_json::from_str(&hook("stop")).unwrap();
        assert_eq!(out["continue"], false);
        let said = out["stopReason"].as_str().unwrap();
        assert!(
            said.contains("could not be counted") && said.contains(why),
            "{said}"
        );
        assert_eq!(lane.cli(&["work", "get", "2"])["status"], "cancelled");
        let run = lane.cli(&["bots", "list"])["items"][0]["runs"][0].take();
        assert!(run["result"].as_str().unwrap().contains(why), "{run}");
    }
}

#[test]
fn one_message_with_counts_keeps_a_bots_run_going() {
    let lane = run_of_a_bot();
    lane.sql(
        "UPDATE events SET payload_json = json_set(payload_json, '$.token_limit', 20)
         WHERE kind = 'queue.added'",
    );
    let input = past(&lane);
    let transcript = input["transcript_path"].as_str().unwrap();
    let text = std::fs::read_to_string(transcript).unwrap();
    let without = text.replace(r#""usage":"#, r#""none":"#);
    let without = without.replace(r#""id":"m""#, r#""id":"n""#);
    std::fs::write(transcript, text + &without).unwrap();
    assert_eq!(lane.hook(Some("2"), "stop", input), "");
    assert_eq!(lane.cli(&["work", "get", "2"])["status"], "claimed");
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    let both = "SELECT count(*) FROM events WHERE lane_id = 2 AND kind = 'usage.reported'";
    let both: i64 = db.query_row(both, [], |r| r.get(0)).unwrap();
    assert_eq!(both, 2, "the one without is recorded too");
}

/// Holds the ledger's write lock past the hook's wait.
#[test]
fn a_slow_count_stops_only_a_bots_run_that_was_never_counted() {
    let slow = |lane: &Lane, input: Value| {
        let db = rusqlite::Connection::open(&lane.db).unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let let_go = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(7));
            db.execute_batch("COMMIT").unwrap();
        });
        let out = lane.hook(Some("2"), "stop", input);
        let_go.join().unwrap();
        (out, lane.cli(&["work", "get", "2"])["status"].take())
    };
    let counted = || {
        let lane = run_of_a_bot();
        lane.sql(
            "UPDATE events SET payload_json = json_set(payload_json, '$.token_limit', 20)
             WHERE kind = 'queue.added'",
        );
        let input = past(&lane);
        assert_eq!(lane.hook(Some("2"), "stop", input.clone()), "");
        let transcript = input["transcript_path"].as_str().unwrap();
        let text = std::fs::read_to_string(transcript).unwrap();
        let more = text.replace(r#""id":"m""#, r#""id":"n""#);
        std::fs::write(transcript, text + &more).unwrap();
        let (out, status) = slow(&lane, input);
        assert_eq!(
            (&*out, status),
            ("", json!("claimed")),
            "the next turn counts again"
        );
    };
    let never = || {
        let lane = run_of_a_bot();
        let (out, status) = slow(&lane, past(&lane));
        assert!(out.contains("the count took too long"), "{out}");
        assert_eq!(status, "cancelled");
    };
    std::thread::scope(|s| {
        s.spawn(counted);
        s.spawn(never);
    });
}

fn past_its_limit(event: &str) {
    let lane = run_of_a_bot();
    let project = lane.dir.path().join("projects/p");
    let cwd = lane.dir.path().join("wt");
    let db = rusqlite::Connection::open(&lane.db).unwrap();
    let turn = |n: u32| {
        let usage = json!({"input_tokens": 5, "cache_read_input_tokens": 700, "output_tokens": 5});
        let mut text = format!("{}\n", json!({"type": "user", "cwd": cwd}));
        for id in 0..n {
            let said = json!({"id": format!("m{id}"), "model": "claude-x", "usage": usage,
                "stop_reason": "end_turn"});
            text += &format!("{}\n", json!({"type": "assistant", "message": said}));
        }
        std::fs::write(project.join("s1.jsonl"), text).unwrap();
        lane.hook(
            Some("2"),
            event,
            json!({"transcript_path": project.join("s1.jsonl")}),
        )
    };
    let status = || lane.cli(&["work", "get", "2"])["status"].take();
    assert_eq!(
        turn(1),
        "",
        "at its limit, and what the cache gave is not new"
    );
    db.execute("UPDATE lanes SET status = 'review' WHERE id = 2", [])
        .unwrap();
    assert_eq!(turn(2), "", "a ready run waits for its merge");
    assert_eq!(status(), "review");
    db.execute("UPDATE lanes SET status = 'active' WHERE id = 2", [])
        .unwrap();
    let session = Actor {
        agent: Some("lane".into()),
        session: Some("lane".into()),
    };
    let ci = |head: Option<&str>, why: Option<&str>| {
        let ledger = Ledger::open(&lane.db).unwrap();
        let wait = ledger.wait_for_ci(&session, 2, head, None, why);
        wait.unwrap().unwrap();
    };
    ci(Some("abc1234"), None);
    assert_eq!(turn(2), "", "its verify passed, and it waits for its CI");
    assert_eq!(status(), "active");
    ci(None, Some("CI is red"));
    let of_subagent = json!({"transcript_path": project.join("s1.jsonl"), "agent_id": "a1"});
    let out = lane.hook(Some("2"), "tool-batch", of_subagent);
    assert!(out.contains("20 new tokens of 10"), "{out}");
    assert_eq!(
        status(),
        "cancelled",
        "one in the background has no session to end it"
    );
    let next = lane.hook(Some("2"), "tool-batch", json!({}));
    assert!(next.contains("is cancelled"), "{next}");
    db.execute(
        "UPDATE lanes SET status = 'active', agent = 'lane', session = 'lane' WHERE id = 2",
        [],
    )
    .unwrap();
    lane.usage(Some(FULL));
    let out: Value = serde_json::from_str(&turn(2)).unwrap();
    assert!(lane.holds().is_empty(), "its account cannot send it on");
    let prompt = |text: &str| lane.hook(Some("2"), "prompt", json!({"prompt": text}));
    assert!(prompt("<task-notification>x").contains("is cancelled"));
    assert!(lane.holds().is_empty(), "a blocked prompt sends nothing");
    lane.usage(Some("Current week (all models): 1% used"));
    let batch = |input: Value| lane.hook(Some("2"), "tool-batch", input);
    assert!(
        batch(json!({})).contains("is cancelled"),
        "the run's own turn"
    );
    assert_eq!(prompt("what did you find?"), "", "the owner may still ask");
    assert_eq!(batch(json!({})), "", "and get an answer");
    assert_eq!(out["continue"], false);
    assert!(
        out["stopReason"]
            .to_string()
            .contains("20 new tokens of 10"),
        "{out}"
    );
    assert_eq!(status(), "cancelled");
    let run = lane.cli(&["bots", "list"])["items"][0]["runs"][0].take();
    assert_eq!(run["result"], "stopped past its token limit");
    assert_eq!((&run["ok"], &run["tokens"]), (&json!(false), &json!(20)));
}

#[test]
fn a_run_that_reads_every_repo_posts_only_by_what_checks_its_text() {
    let denied = |lane: &Lane, command: &str| {
        let input = json!({"tool_input": {"command": command}});
        lane.hook(Some("2"), "pre-bash", input)
            .contains("bots propose")
    };
    let (changes, checks) = (run_of("changes"), run_of_a_bot());
    for command in [
        "git push origin HEAD",
        "git -C wt push",
        "cd wt && gh issue create --title t --body b",
        "gh pr comment 5 --body-file f",
        "gh api repos/o/r/issues -f title=t",
        "gh api -XPOST repos/o/r/issues --input f",
        "bash -c 'gh gist create f'",
        "timeout 120 git push origin HEAD",
        "until git push; do sleep 5; done",
        "if ! git push; then echo no; fi",
        "for i in 1 2; do gh issue create --title t --body-file f && break; done",
        "env GH_PAGER= gh pr comment 5 --body-file f",
        "/usr/bin/gh issue create --title t --body-file f",
        "{ git push; }",
        "git -c 'a.b=c;d' push",
        "gh -R o/r issue create --title t --body-file f",
        "gh api repos/o/r/issues \\\n  -f title=t",
        "gh api 'repos/o/r/issues?a=1&b=2' -iXPOST",
        "cat > x.sh <<'EOF'\ngit push\nEOF\nbash x.sh",
    ] {
        assert!(denied(&changes, command), "{command}");
        assert!(!denied(&checks, command), "{command}");
    }
    for command in [
        "gh pr view 5 --comments",
        "gh issue list -R o/r",
        "gh api repos/o/r/pulls/5",
        "git log --oneline",
        "timeout 60 gh pr checks 5 --watch",
        "git stash push",
        "command -v gh",
        "git commit -m 'gh issue create is denied'",
        "chaperone bots propose --title t --file f",
    ] {
        assert!(!denied(&changes, command), "{command}");
    }
}
