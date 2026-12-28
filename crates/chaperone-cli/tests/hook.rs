//! `hook` through the binary and the plugin's shim. The stop hook's test is
//! verify.rs's, on a lane verify made ready.

mod common;

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use chaperone_core::ledger::Ledger;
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
    let ready = json!({"summary": "s", "status": "review", "ready": true, "commit": "abc1234"});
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
        assert!(!denied || out.contains("write a text to a file"), "{out}");
    }
}

#[test]
fn a_text_about_a_merge_is_no_merge() {
    assert_denied(
        false,
        &[
            "git commit -m 'why\ngh pr merge 5\nmore'",
            "git commit -m \"why; gh pr merge 5\" && git status",
            "git commit -F - <<'E'\ngh pr merge 5\nE",
            "git commit -m \"$(cat <<'E'\nit's `gh pr merge` (gh pr merge)\nE\n)\"",
            "gh issue create --title t --body 'so (gh pr merge 5) is blocked'",
            "gh pr comment 5 --body-file - <<-E\n\tgh pr merge 5\n\tE",
            "grep -rn 'x\\|gh pr merge' crates | head",
            "echo gh pr merge",
            "grep -rn 'gh pr merge' crates 2>/dev/null | head; bash scripts/t.sh 2>/dev/null",
            "grep -rn 'gh pr merge' crates 2>&1 | head; bash scripts/t.sh 2>&1",
            "python3 - <<'E'\ns = '''`gh pr merge` is not executed in a filesystem'''\nE",
            "echo $(date) # gh pr merge 5",
            "# gh pr merge 5\ngit status # ; gh pr merge 5",
            "git commit -m 'x\nchaperone work ready 1 --yes'",
            "chaperone lanes; git commit -m 'x\nchaperone work ready 1 --yes'",
            "cat > s.sh <<'E'\necho 'then; gh pr merge 5'\nE\nbash s.sh",
            "echo 'open",
            "x=$((1 << 2))\ngit commit -m 'why\ngh pr merge 5'",
            "echo ${X:-'}'}\ngit commit -m 'why\ngh pr merge 5'",
            "\"$BIN/check\" && which bash && git commit -m 'denies `gh pr merge`'",
            "cat > \"$G/p.md\" <<'E'\nblocks `gh pr merge`\nE\ntimeout 60 cargo run --file \"$G/p.md\"",
        ],
    );
}

/// What the old split denied of the lanes' commands from 24 to 27 December, less their texts.
#[test]
fn the_texts_that_were_denied_pass() {
    assert_denied(
        false,
        &[
            "S=/tmp/x\npython3 - <<'EOF'\nimport re\np='d.md'; s=open(p).read()\nnew='''that starts \
             `gh pr merge` or `chaperone work ready` with `--yes`\n'''\nopen(p,'w').write(s)\nEOF\n\
             cargo fmt --all -- --check && cargo test 2>&1 | grep -v PASS | tail -15",
            "python3 - <<'E'\ned('github.rs',[('''    }\n''','''    }\n    /// `gh pr merge` deletes \
             the branch by REST: gh names the URL.\n''')])\nE\ncargo fmt",
            "cat > /tmp/x/mk.py <<'E'\nm=[(C+\"cli.rs\",\n\"\"\"    /// Deny `gh pr merge` and `chaperone \
             work ready --yes`\n\"\"\")]\nE\npython3 /tmp/x/mk.py",
            "cat > \"$G/words.json\" <<'EOF'\n{\"summary\": \"the second is refused, `gh pr merge` is \
             not called\"}\nEOF\nchaperone work words 1 \"$G/words.json\"",
            "cat > $G/plan.md <<'E'\n- a command is blocked (`gh pr merge`), also in `bash -c`\nE\n\
             chaperone check run plan --work 1 --file $G/plan.md",
        ],
    );
}

#[test]
fn a_merge_is_denied_wherever_the_shell_would_run_it() {
    assert_denied(
        true,
        &[
            "git status && gh pr merge 5",
            "if true; then gh pr merge 5; fi",
            "f() { gh pr merge 5; }; f",
            "gh pr -R o/r merge 5",
            "gh pr \\\n  merge 5",
            "/usr/bin/gh pr 'merge' 5 2>&1",
            "timeout 60 gh pr merge 5",
            "echo 5 | xargs gh pr merge",
            "chaperone slot run -- gh pr merge 5",
            "cat <<'E'\ntext\nE\ngh pr merge 5",
            "x=$((1<<2))\ngh pr merge 5",
            "echo \"$(case a in a) gh pr merge 5;; esac)\"",
            "echo \"${X:-$(gh pr merge 5)}\"",
            "echo \"`gh pr merge 5`\"",
            "cat <<E\n$(gh pr merge 5)\nE",
            "bash -c 'gh pr merge 5'",
            "bash -euo pipefail -c 'cd x\ngh pr merge 5'",
            "eval \"gh pr merge 5\"",
            "trap 'gh pr merge 5' EXIT",
            "ssh -p 22 host 'cd x && gh pr merge 5'",
            "ssh host bash <<'E'\ngh pr merge 5\nE",
            "docker exec -i c bash <<'E'\ngh pr merge 5\nE",
            "bash <<< 'gh pr merge 5'",
            "echo 'gh pr merge 5' | sh",
            "bash <(echo 'gh pr merge 5')",
            "source <(echo 'gh pr merge 5')",
            "cat > /dev/shm/s.sh <<'E'\ngh pr merge 5\nE\nbash /dev/shm/s.sh",
            "bash -c $'echo \\u{2713}; gh pr merge 5'",
            "echo $'done\\c'; gh pr merge 5 # it's approved",
            "echo x > {a} '}'; gh pr merge 5",
            "perl -e '$c=\"gh pr merge 5\"; system $c'",
            "python3 -c 'from os import system as s; s(\"gh pr merge 5\")'",
            "IFS=merge; gh pr \"$IFS\" 5",
            "''{gh,pr,merge,5}",
            "bash -c '{{gh,pr},merge,5}'",
            "gh {pr,{merge,5}}",
            "$'\\547\\550' pr $'merge\\x00xx' 5",
            "bash -c $'gh\\cIpr\\440merge\\cI5'",
            "echo $(date)#1; gh pr merge 5",
            "cat > m.txt <<'E'\ngh pr merge 5\nE\nbash m.txt",
            "chaperone --format json slot run -- bash -c 'gh pr merge 5'",
            "cat > s.sh <<'E'\ngh pr merge 5\nE\nbash -c 'bash<s.sh'",
            "bash -c 'gh${IFS}pr${IFS}merge${IFS}5'",
            "bash -c '{gh,pr,merge,5}'",
            "bash -c $'gh\\x20pr\\x20merge\\x205'",
            "echo ${X:-$'\\'}'}; gh pr merge 5 # '",
            "python3 -c 'import os; os.system(\"gh pr merge 5\")'",
            "make \"bash x\"; bash -c \"bash <<< 'X=merge; gh pr \\$X 5'\"",
            "echo 'gh pr merge 5' > a.sh; cp a.sh b.sh; timeout 9 ./b.sh",
            "cat > s.sh <<'E'\ngh pr merge 5\nE\nchmod +x s.sh && ./s.sh",
            "ruby -e '`gh pr merge 5`'",
            "echo 'open\ngh pr merge 5",
            "bash -c 'chaperone work ready 1 --yes'",
            "flock /tmp/l -c 'cd x && gh pr merge 5'",
            "fish -c 'cd x; gh pr merge 5'",
            "env -S 'gh pr merge 5'",
            "bash --rcfile /dev/null -c 'gh pr merge 5'",
            "node -e 'require(\"child_process\").exec(\"gh pr merge 5\")'",
            "cat <<'E' | bash\nif gh pr checks 5; then gh pr merge 5; fi\nE",
            "cat <<'E' | ssh host bash -s\ntimeout 60 gh pr 'merge' 5\nE",
            "cat <<'E' | bash -euo pipefail\ngh api -X PUT \"repos/o/r/pulls/5/merge\"\nE",
            "printf 'cd x\\ngh pr %s 5\\n' merge | sh",
            "x=$((1 << true))\ngh pr merge 5\ntrue",
            "echo ${X:-'}'} ; gh pr merge 5 ; echo \\'",
            "gh pr $'\\x6derge' 5",
            "echo $X#; gh pr merge 5",
            "cat <<$X\n$X\ngh pr merge 5",
            "echo gh pr merge 5 > s.sh && bash s.sh",
            "echo 'gh pr merge 5' | tee s.sh && bash s.sh",
            "CMD=\"gh pr merge 5\"; CMD=\"$CMD --squash\"; $CMD",
            "cat > t.py <<'E'\nimport os\nos.system(\"cd x && gh pr merge 5\")\nE\npython3 t.py",
            "cat <<'E' | python3 -\nimport os\nos.system(\"cd x && gh pr merge 5\")\nE",
            "git submodule foreach 'git fetch && gh pr merge 5'",
            "git rebase -x 'cargo test && gh pr merge 5' main",
            "git -c alias.m='!cd x; gh pr merge 5' m",
            "git bisect run bash -c 'gh pr merge 5'",
            "perl -e 'print qx(gh pr merge 5)'",
            "ruby -e 'puts %x(gh pr merge 5)'",
            "php -r 'passthru(\"cd x && gh pr merge 5\");'",
            "set -- 5 6; for n do gh pr merge \"$n\"; done",
            "{ true\necho 'gh pr merge 5'\n} | bash",
            "echo \"$(echo 'gh pr merge 5')\" > s.sh; bash s.sh",
            "printf -v C 'gh pr merge 5'; $C",
            "echo pr merge > f; gh $(cat f)",
            "P=pr; gh $P merge 5",
            "cat > a.sh <<'A'\ncat > b.sh <<'B'\ngh pr merge 5\nB\nA\nbash a.sh; bash b.sh",
            "gh pr -R \"$OWNER/$REPO\" merge 5",
            "gh pr -R \"$(cat repo name)\" merge 5",
            "echo merge 5 | xargs gh pr",
            "gh api -f base=main -f head=x -- \"repos/o/r/$X\"",
            "echo merge 5 | xargs echo gh pr | sh",
            "echo merge 5 | xargs -n 2 timeout 9 gh pr",
            "echo repos/o/r/pulls/5/$X | xargs gh api -X PUT",
            "perl -e 'system(q{echo merge 5 | xargs gh pr})'",
            "ruby -e '`echo merge 5 | xargs gh pr`'",
            "echo merge 5 | xargs gh pr -R o/r | tail -1",
            "echo merge | xargs -I{} gh pr {} 5",
            "echo '-X PUT repos/o/r/pulls/5/merge' | xargs gh api",
            "bash -c $'gh\\40pr\\40merge\\0405'",
            "IFS=_; X=gh_pr_merge_5; $X",
            "gh api -H 'Accept: application/json' -X PUT \"repos/o/r/pulls/5/$X\"",
            "gh api --jq '.a | .b' graphql -F query=@q.graphql",
            "sort -o s.sh <<'E'\ngh pr merge 5\nE\nbash s.sh",
            "git log -1 --format='gh pr merge 5' --output=s.sh; bash s.sh",
            "python3 -c 'if 1: import pty; pty.spawn([\"sh\", \"-c\", \"gh pr merge 5\"])'",
            "cat > .git/hooks/pre-commit <<'E'\ngh pr merge 5\nE\ngit commit -m x",
            "Y=--yes; chaperone work ready 1 $Y",
            "cat > s.sh <<'E'\ngh pr merge 5\nE\nchaperone verify --work 1 --smoke s.sh",
        ],
    );
}

#[test]
fn a_variable_is_read_where_the_command_sets_it() {
    assert_denied(
        true,
        &[
            "X=merge; gh pr $X 5",
            "export G=gh && \"$G\" pr merge 5",
            "C='gh pr merge 5'; $C",
            "X=view; X=merge; gh pr $X 5",
            "bash -c 'gh pr \"$1\" 5' _ merge",
            "gh pr $X 5",
            "f() { gh \"${@}\"; }; f pr merge 5",
            "X=(pr merge); gh \"${X[@]}\" 5",
            "X=view; f() { gh pr $X 5; }; X=merge; f",
            "X=view; eval X=merge; gh pr $X 5",
            "bash -c 'gh pr $X 5'; X=view",
            "f() { gh \"$@\"; }; f pr merge 5",
        ],
    );
    assert_denied(
        false,
        &[
            "X=view; gh pr $X 5",
            "gh pr view $X",
            "git ls-files | xargs grep -n 'gh api'",
            "grep -rl merge crates | xargs grep -n gh",
            "grep -rl merge crates | xargs -r grep -n 'gh pr merge' | head",
            "gh pr -R \"$OWNER/$REPO\" checks 5 && git merge origin/main",
            "gh pr list --json number | jq -r '.[].number' | xargs -n1 gh pr view",
            "gh api -X PUT \"repos/$R/issues/$N/labels\" -f \"labels[]=$L\"",
            "gh pr -R \"$R\" view 5",
            "f() { gh \"$@\"; }; f pr view 5",
        ],
    );
}

#[test]
fn a_merge_by_gh_api_is_denied() {
    assert_denied(
        true,
        &[
            "gh api -X PUT repos/o/r/pulls/5/merge",
            "gh api \"repos/$R/pulls/$N/merge\" --method=put -f merge_method=squash",
            "gh api -XPUT \"repos/o/r/pulls/5/$X\"",
            "gh api repos/o/r/merges -f base=main -f head=x",
            "gh api graphql -f query='mutation { mergePullRequest(input: {}) { clientMutationId } }'",
            "gh api graphql -f query='mutation { enablePullRequestAutoMerge(input: {}) { clientMutationId } }'",
            "gh api graphql -F query=@q.graphql",
            "gh api -X PUT -- repos/o/r/pulls/5/merge",
            "gh api -iX PUT repos/o/r/pulls/5/merge",
            "gh api graphql -f=query='mutation { mergePullRequest(input: {}) { clientMutationId } }'",
            "gh api graphql -f query=\" $Q\"",
            "gh api graphql -f query=\"mutation { $Q }\"",
            "gh \"$A\" -X PUT repos/o/r/pulls/5/merge",
            "gh api graphql -f query=\"$Q\"",
            "gh api graphql --input - <<'E'\n{\"query\": \"mutation { mergePullRequest }\"}\nE",
        ],
    );
    assert_denied(
        false,
        &[
            "gh api repos/o/r/pulls/5/merge",
            "gh api repos/o/r/pulls/5/comments -f body='gh pr merge is blocked'",
            "gh api -X PATCH \"repos/$R/pulls/$N\" -f title=x",
            "gh api graphql -f query=\"mutation { resolveReviewThread(input: {threadId: \\\"$T\\\"}) { clientMutationId } }\"",
            "gh api graphql -F id=\"$T\" -f query='mutation { resolveReviewThread(input: {}) { clientMutationId } }'",
            "Q='{ viewer { login } }'; gh api graphql -f query=\"$Q\"",
        ],
    );
}

#[test]
fn a_command_that_nests_without_end_is_still_read() {
    let deep = format!(": {}true{}; gh pr merge 5", "$(".repeat(42), ")".repeat(42));
    assert_denied(true, &[&deep]);
    let lane = Lane::new();
    for open in ["$(", "`", "\"${", "(", "<<a ", "bash -c '", "\"$("] {
        let command = format!("gh pr merge 5\n{}", open.repeat(100_000));
        let out = lane.hook(
            Some("1"),
            "pre-bash",
            json!({"tool_input": {"command": command}}),
        );
        assert!(out.contains("\"deny\""), "{open}: {out}");
    }
}

#[test]
fn a_command_past_the_work_limit_is_denied_when_it_names_gh() {
    let env = format!("env {}", "-u A ".repeat(400));
    for run in [
        "gh pr merge 5",
        "gh api repos/o/r/merges -f head=x",
        "chaperone work ready 1 --yes",
    ] {
        assert_denied(
            true,
            &[&format!("{env}{run}"), &format!("{env}true; {run}")],
        );
    }
    assert_denied(false, &[&format!("{env}true")]);
}

#[test]
fn claude_code_asks_the_hook_about_every_bash_command() {
    let hooks = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/hooks/hooks.json");
    let hooks: Value = serde_json::from_slice(&std::fs::read(hooks).unwrap()).unwrap();
    let [on] = &hooks["hooks"]["PreToolUse"].as_array().unwrap()[..] else {
        panic!("{hooks}");
    };
    assert_eq!(on["matcher"], "Bash");
    let hook = &on["hooks"][0];
    assert!(hook["command"].as_str().unwrap().ends_with(" pre-bash"));
    assert_eq!(hook["if"], Value::Null, "an `if` misses `bash -c`");
}

#[test]
fn verify_asks_for_the_lanes_words_until_they_are_stored() {
    let lane = Lane::new();
    let verify = json!({"tool_input": {"command": "chaperone verify --work 1 --smoke s.sh"}});
    let out = &lane.json("pre-bash", verify.clone())["hookSpecificOutput"];
    let ask = out["additionalContext"].as_str().unwrap();
    assert!(ask.contains("chaperone work words 1 "), "{ask}");
    assert_eq!(out["permissionDecision"], Value::Null);

    let file = lane.dir.path().join("words.json");
    let words = json!({"summary": "s", "brief": {"goal": "g", "merge_case": "m"}});
    std::fs::write(&file, words.to_string()).unwrap();
    lane.cli(&["work", "words", "1", file.to_str().unwrap()]);
    assert_eq!(lane.hook(Some("1"), "pre-bash", verify), "");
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
    let rest = ["Which key?", "--recommend=a", "--blocks=all"];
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
