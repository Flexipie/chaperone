//! `brief`, `orchestrate` and `decide` (#491) through the binary, with a fake
//! `herdr` on PATH.

mod common;

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use chaperone_core::checks::MergedInput;
use chaperone_core::holds::Hold;
use chaperone_core::ledger::{Actor, Applied, EventKind, Evidence, Ledger, Mutation};
use chaperone_core::queue::Level;
use serde_json::{Value, json};

const HERDR: &str = r#"echo "$1 $2" >> "$H/calls"
if [ -e "$H/during $1 $2" ]; then sh "$H/during $1 $2"; rm "$H/during $1 $2"; fi
case "$1 $2" in
"agent list")
  [ -e "$H/broken" ] && exit 1
  if [ -e "$H/empty-once" ]; then rm "$H/empty-once"; echo '{"result":{"agents":[]}}'; exit; fi
  if [ -e "$H/works-once" ]; then mv "$H/works-once" "$H/broken"; fi
  if [ -e "$H/status" ]; then
    status=$(cat "$H/status"); echo "$status" >> "$H/seen"
    orch='{"name":"orch-o-r","agent_status":"'$status'"}'
  fi
  rows=$(echo "$orch" | cat - "$H/agents" | grep . | paste -sd, -)
  echo '{"result":{"agents":['"$rows"']}}' ;;
"workspace list")
  sed -E 's/^([^ ]+) (.*) ([^ ]+)$/{"workspace_id":"\1","label":"\2","worktree":{"repo_root":"\3"}}/; s/\{"repo_root":"-"\}/null/' \
    "$H/workspaces" | paste -sd, - | sed 's/.*/{"result":{"workspaces":[&]}}/' ;;
"workspace rename") sed -i.bak -E "s/^$3 .* ([^ ]+)\$/$3 $4 \1/" "$H/workspaces" ;;
"pane list")
  if [ -e "$H/no-panes" ]; then echo '{"result":{}}'; exit; fi
  sed -E 's/^([^:]+)(:[^ ]+) (.*)$/{"pane_id":"\1\2","workspace_id":"\1","label":"\3"}/; s/"-"}/null}/' \
    "$H/panes" | paste -sd, - | sed 's/.*/{"result":{"panes":[&]}}/' ;;
"pane process-info") cat "$H/group" ;;
"pane rename") [ -e "$H/no-mark" ] && exit 1; sed -i.bak "s,^$3 .*,$3 $4," "$H/panes" ;;
"pane close")
  sed -i.bak "/^$3 /d" "$H/panes"
  if [ "$3" = "$(cat "$H/agent-pane" 2>/dev/null)" ]; then rm -f "$H/status"; fi ;;
"worktree list") echo '{"result":{"source":{"repo_root":"/main"}}}' ;;
"worktree open")
  [ "$*" = "worktree open --no-focus --cwd /main --path /main" ] || exit 1
  echo '{"result":{"workspace":{"workspace_id":"w0"}}}' ;;
"tab create")
  echo "$*" >> "$H/created"; ws=$5
  pane="$ws:p1$(wc -l < "$H/created" | tr -d ' ')"; echo "$pane -" >> "$H/panes"
  echo '{"result":{"root_pane":{"pane_id":"'$pane'"}}}' ;;
"agent start")
  [ -e "$H/no-pane" ] && exit 1
  echo "$7" > "$H/agent-pane"; echo idle > "$H/status" ;;
"agent prompt")
  [ "$3" = "$(cat "$H/gone" 2>/dev/null)" ] && exit 1
  echo "$4" >> "$H/prompts" ;;
esac
"#;

const LANE: &str = r#"{"name":"lane","workspace_id":"lane","agent_status":"idle"}"#;

struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    /// Lanes o/r#1 to o/r#`n`, work ids 1 to `n`, held by agent `lane`.
    fn new(n: i64) -> Setup {
        let s = Setup {
            dir: tempfile::tempdir().unwrap(),
        };
        let checkout = s.path("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let url = ["remote", "add", "origin", "git@github.com:o/r.git"];
        for args in [&["init", "-q"][..], &url] {
            let mut git = Command::new("git");
            let ran = git.args(args).current_dir(&checkout).status();
            assert!(ran.unwrap().success());
        }
        common::program(s.path("herdr"), HERDR);
        common::program(s.path("claude"), "cat \"$H/usage\"");
        s.set("agents", LANE);
        s.set("workspaces", "w0 r main\n");
        s.set("panes", "w0:p1 -\n");
        s.ok("lane", &["migrate"]);
        for i in 1..=n {
            let (key, id) = (format!("o/r#{i}"), i.to_string());
            let create = ["work", "create", "--title", "t", "--source", "github"];
            s.ok("lane", &[&create[..], &["--source-id", &key]].concat());
            s.ok("lane", &["work", "claim", &id]);
        }
        s
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    fn unset(&self, name: &str) {
        std::fs::remove_file(self.path(name)).unwrap();
    }

    fn lines(&self, name: &str) -> Vec<String> {
        let text = std::fs::read_to_string(self.path(name)).unwrap_or_default();
        text.lines().map(String::from).collect()
    }

    /// `who` is the agent, and its session after a `/` when not the same.
    fn command(&self, who: &str, args: &[&str]) -> Command {
        let (agent, session) = who.split_once('/').unwrap_or((who, who));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chaperone"));
        let path = std::env::var("PATH").unwrap();
        cmd.arg("--db").arg(self.path("ledger.db")).args(args);
        cmd.env("PATH", format!("{}:{path}", self.dir.path().display()));
        cmd.env("H", self.dir.path());
        cmd.env("CHAPERONE_SLOT_DIR", self.path("slots"));
        cmd.envs([("DAISY_AGENT", agent), ("DAISY_SESSION", session)]);
        cmd.env_remove("CHAPERONE_WORK");
        cmd.env_remove("DAISY_CLI_READONLY");
        cmd
    }

    fn ok(&self, who: &str, args: &[&str]) -> Value {
        let out = self.command(who, args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].take()
    }

    fn refused(&self, who: &str, args: &[&str]) -> String {
        let out = self.command(who, args).output().unwrap();
        assert!(!out.status.success(), "{args:?}: {out:?}");
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        err["error"]["message"].as_str().unwrap().into()
    }

    fn queue(&self, args: &[&str]) {
        self.passes(1, || {
            self.ok("owner", &[&["queue", "add"][..], args].concat());
        });
    }

    fn looks(&self) -> usize {
        let calls = self.lines("calls").into_iter();
        calls.filter(|c| c == "agent list").count()
    }

    fn idle_looks(&self) -> usize {
        let seen = self.lines("seen").into_iter();
        seen.filter(|s| s == "idle").count()
    }

    fn reach(&self, looks: impl Fn(&Setup) -> usize, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while looks(self) < n {
            assert!(Instant::now() < deadline, "no pass was started");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn passes(&self, looks: usize, event: impl FnOnce()) {
        let before = self.looks();
        event();
        self.reach(Setup::looks, before + looks);
        self.lock().lock().unwrap();
    }

    fn wakes(&self) -> usize {
        let lines = self.lines("prompts").into_iter();
        lines.filter(|l| l.starts_with("Chaperone (wake)")).count()
    }

    fn blocked(&self, work: &str) {
        let handoff = json!({"summary": "s", "status": "blocked", "blockers": ["no key"]});
        self.set("handoff.json", &handoff.to_string());
        let file = self.path("handoff.json");
        self.ok("lane", &["work", "handoff", work, file.to_str().unwrap()]);
    }

    fn lock(&self) -> File {
        let path = self.path("ledger.db.orchestrators.lock");
        let mut options = File::options();
        options.create(true).truncate(false).write(true);
        options.open(path).unwrap()
    }

    fn level(&self, level: Level) {
        let ledger = Ledger::open(&self.path("ledger.db")).unwrap();
        let who = Actor {
            agent: Some("owner".into()),
            session: Some("owner".into()),
        };
        let path = self.path("checkout").canonicalize().unwrap();
        let path = path.to_str().unwrap();
        let set = ledger.level_set(&who, "o/r", level, path, None, false);
        set.unwrap().unwrap();
    }

    fn add(&self, key: &str) -> Value {
        self.ok("owner", &["queue", "add", key])
    }

    fn switched(&self) -> Vec<Value> {
        let sql = "SELECT payload_json FROM events WHERE kind = 'orchestrator.switched'";
        let db = self.db();
        let mut stmt = db.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.map(|r| serde_json::from_str(&r.unwrap()).unwrap())
            .collect()
    }

    fn whole_inbox(&self) -> String {
        let out = self.command("owner", &["inbox"]).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    fn inbox(&self) -> String {
        let inbox = self.whole_inbox();
        let needs = inbox.lines().filter(|l| !l.contains("looked after  "));
        needs.map(|l| format!("{l}\n")).collect()
    }

    fn repo_line(&self) -> String {
        let inbox = self.whole_inbox();
        let mut lines = inbox.lines().filter(|l| l.contains("looked after  "));
        let line = lines.next().unwrap().into();
        assert_eq!(lines.next(), None);
        line
    }

    fn timer_ran(&self, mins_ago: i64) {
        self.timer_did(mins_ago, json!([]));
    }

    fn timer_did(&self, mins_ago: i64, orchestrators: Value) {
        let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)";
        let ago = format!("-{mins_ago} minutes");
        let at: String = self.db().query_row(sql, [ago], |r| r.get(0)).unwrap();
        let run = json!({"started_at": at, "ended_at": at, "did": {"orchestrators": orchestrators},
            "error": null});
        self.set("ledger.db.run", &run.to_string());
    }

    fn ask(&self, work: &str, to: &str, reason: &str) -> String {
        let to = format!("--to={to}");
        let reason = format!("--reason=question.{reason}");
        let ask = ["ask", "--work", work, &to, &reason, "Cut it?"];
        let more = ["--recommend=yes", "--checked=c", "--blocks=the export"];
        self.ok("lane", &[&ask[..], &more].concat())["event_id"].to_string()
    }

    fn plan(&self, key: &str) {
        let body = format!("## slice 1: Export it  ({key})\ndone when: it exports\n");
        self.set("plan.md", &body);
        let file = self.path("plan.md");
        let args = ["spec", "create", "--parent", key, "--file"];
        self.ok(
            "orchestrator",
            &[&args[..], &[file.to_str().unwrap()]].concat(),
        );
    }

    fn on(&self) -> Value {
        self.level(Level::Auto);
        self.ok("owner", &["orchestrate", "--repo", "o/r"])
    }

    /// What the timer runs.
    fn pass(&self) -> Value {
        self.ok("queue", &["queue", "run"])["orchestrators"].take()
    }

    fn did(&self) -> String {
        self.pass()[0]["did"].as_str().unwrap().into()
    }

    fn brief(&self) -> Value {
        self.ok("owner", &["brief", "--repo", "o/r", "--json"])
    }

    /// The session with the lease, as [`Setup::command`] takes it.
    fn holder(&self) -> String {
        format!("orchestrator/{}", self.brief()["session"].as_str().unwrap())
    }

    fn judge(&self) -> Vec<String> {
        let things = self.brief()["judge"].take();
        let ids = things.as_array().unwrap().iter();
        ids.map(|t| t["id"].as_str().unwrap().into()).collect()
    }

    fn silent(&self, mins: i64) {
        let ago = |at: &str| format!("strftime('%Y-%m-%dT%H:%M:%fZ', {at}, '-{mins} minutes')");
        let (beat, claimed, made) = (
            ago("last_heartbeat_at"),
            ago("claimed_at"),
            ago("created_at"),
        );
        let (at, since) = (ago("at"), ago("substr(idempotency_key, 26)"));
        let sql = format!(
            "UPDATE lanes SET last_heartbeat_at = {beat}, claimed_at = {claimed}, created_at = {made};
             UPDATE events SET at = {at};
             UPDATE events SET idempotency_key = substr(idempotency_key, 1, 25) || {since}
              WHERE idempotency_key LIKE 'attention:_:nudged:quiet:%'"
        );
        self.db().execute_batch(&sql).unwrap();
    }

    fn records(&self, kind: EventKind, payload: Value) {
        let event = Mutation::Event {
            kind,
            lane_id: Some(1),
            spec_id: None,
            payload: serde_json::from_value(payload).unwrap(),
        };
        let who = Actor {
            agent: Some("lane".into()),
            session: Some("lane".into()),
        };
        let ledger = Ledger::open(&self.path("ledger.db")).unwrap();
        let at = ledger.now().unwrap();
        ledger.apply(&who, None, &at, event).unwrap();
    }

    fn locks(&self, name: &str, text: &str) -> File {
        self.set(name, text);
        let file = File::open(self.path(name)).unwrap();
        file.lock().unwrap();
        file
    }

    fn runs(&self, more: &str) {
        self.set("agents", &LANE.replace('}', r#","pane_id":"w1:p2"}"#));
        self.set(
            "group",
            r#"{"result":{"process_info":{"foreground_processes":[{"name":"claude","pid":11}]}}}"#,
        );
        self.set(
            "table",
            &format!("11 10 501 11 pts/1 50:00 claude\n12 11 501 11 pts/1 49:00 bun mcp\n{more}"),
        );
        common::program(self.path("ps"), "cat \"$H/table\"");
        let sql = "UPDATE lanes SET worktree_path = ?1";
        let wt = self.path("checkout");
        self.db().execute(sql, [wt.to_str().unwrap()]).unwrap();
    }

    fn nudge(&self) -> Value {
        self.ok("queue", &["queue", "run"])["quiet"].take()
    }

    fn nudges(&self) -> Vec<String> {
        let prompts = self.lines("prompts").into_iter();
        prompts
            .filter(|p| p.starts_with("Chaperone (quiet)"))
            .collect()
    }

    fn lane_row(&self) -> Value {
        self.ok("owner", &["lanes"])["items"][0].take()
    }

    fn live_row(&self) -> Value {
        self.ok("owner", &["lanes", "--live"])["items"][0].take()
    }

    fn diff(&self, work: i64, files: &[(&str, u64)], cut: bool) {
        let row = |(path, n): &(&str, u64)| json!({"path": path, "added": n, "removed": 1});
        let list: String = files.iter().map(|f| row(f).to_string() + "\n").collect();
        let list = format!("{}{list}", if cut { "ded\": 3}\n" } else { "" });
        let store = Evidence::beside(&self.path("ledger.db"));
        let evidence = store.put(&list).unwrap().hash;
        let payload = json!({"check": "diff", "outcome": "ran", "head_sha": format!("abc123{work}"),
            "evidence_ref": evidence, "files_truncated": cut, "producer": {"kind": "harness"}});
        let event = Mutation::Event {
            kind: EventKind::CheckFinished,
            lane_id: Some(work),
            spec_id: None,
            payload: serde_json::from_value(payload).unwrap(),
        };
        let who = Actor {
            agent: Some("lane".into()),
            session: Some("lane".into()),
        };
        let ledger = Ledger::open(&self.path("ledger.db")).unwrap();
        let at = ledger.now().unwrap();
        ledger.apply(&who, None, &at, event).unwrap();
    }

    fn ready(&self, work: i64) {
        let (id, pr) = (work.to_string(), format!("o/r#9{work}"));
        let at = self.ok("lane", &["work", "get", &id])["updated_at"].clone();
        let update = ["work", "update", &id, "--status", "review", "--pr", &pr];
        let at = ["--expected-updated-at", at.as_str().unwrap()];
        self.ok("lane", &[&update[..], &at].concat());
        self.ok("owner", &["work", "ready", &id, "--yes", "--reason", "r"]);
    }

    fn ready_id(&self, work: i64) -> Option<String> {
        let ready = format!("ready:{work}:");
        self.judge().into_iter().find(|id| id.starts_with(&ready))
    }

    fn order(&self, work: i64) -> String {
        let lane = self.ok("owner", &["lane", &work.to_string(), "--format=json"]);
        let sections = lane["merge_page"]["sections"].as_array().unwrap();
        assert_eq!(sections[0]["name"], "In short");
        let page = sections.iter().find(|s| s["name"] == "Merge order");
        let page = page.map_or("", |s| s["rows"][0]["text"].as_str().unwrap());
        let start = format!("ready  o/r#{work}  Merge o/r#9{work}, \"t\"?");
        let inbox = self.inbox();
        let row = inbox.lines().find_map(|l| l.strip_prefix(&start)).unwrap();
        assert_eq!(row.trim_start(), page);
        page.into()
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.path("ledger.db")).unwrap()
    }

    fn events(&self, like: &str) -> i64 {
        let sql = "SELECT count(*) FROM events WHERE kind LIKE ?1";
        self.db().query_row(sql, [like], |r| r.get(0)).unwrap()
    }

    /// The lease as it is an hour later.
    fn lease_runs_out(&self) {
        let sql = "UPDATE orchestrators SET lease_expires_at = '2020-01-01T00:00:00.000Z'";
        assert_eq!(self.db().execute(sql, []).unwrap(), 1);
    }

    fn turn_ends(&self, event: &str, tokens: u64, again: bool) -> String {
        self.turn_ends_on(event, tokens, again, 0)
    }

    /// What an API error leaves after the answer: Claude Code's own messages.
    fn turn_ends_on(&self, event: &str, tokens: u64, again: bool, errors: usize) -> String {
        let usage =
            json!({"input_tokens": 1, "cache_read_input_tokens": tokens - 10, "output_tokens": 9});
        let line = json!({"type": "assistant", "message": {"usage": usage}});
        let none = json!({"input_tokens": 0, "cache_read_input_tokens": 0,
            "cache_creation_input_tokens": 0, "output_tokens": 0});
        let own = json!({"type": "assistant", "message": {"model": "<synthetic>", "usage": none}});
        let own = format!("{own}\n").repeat(errors);
        self.set("t.jsonl", &format!("{line}\n{{\"type\":\"user\"}}\n{own}"));
        let input = json!({"transcript_path": self.path("t.jsonl"), "stop_hook_active": again});
        let who = self.holder();
        let looks = self.looks();
        let answer = self.hook(&who, event, &input);
        if answer.is_empty() {
            self.reach(Setup::looks, looks + 2);
            self.lock().lock().unwrap();
        }
        answer
    }

    fn asked(&self, tokens: u64) -> bool {
        let answer = self.turn_ends("stop", tokens, false);
        let asks = answer.contains("chaperone summarize --file");
        assert_eq!(asks, answer.contains(r#""decision":"block""#), "{answer}");
        asks
    }

    fn types(&self, prompt: &str) {
        self.hook(&self.holder(), "prompt", &json!({ "prompt": prompt }));
    }

    fn quiet_for(&self, minutes: i64) {
        let sql = "UPDATE events SET at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)
             WHERE kind = 'orchestrator.prompted'";
        let ago = format!("-{minutes} minutes");
        assert_ne!(self.db().execute(sql, [ago]).unwrap(), 0);
    }

    fn summarize(&self, text: &str) -> Value {
        self.set("summary.md", text);
        let file = self.path("summary.md");
        let args = ["summarize", "--file", file.to_str().unwrap()];
        self.ok(&self.holder(), &args)
    }

    fn page(&self) -> String {
        let brief = ["brief", "--repo", "o/r"];
        let out = self.command("owner", &brief).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    fn hook(&self, who: &str, event: &str, input: &Value) -> String {
        let env = [("CHAPERONE_ORCHESTRATOR", "o/r")];
        self.hook_in(&env, who, event, input)
    }

    fn hook_in(&self, env: &[(&str, &str)], who: &str, event: &str, input: &Value) -> String {
        let mut cmd = self.command(who, &["hook", event]);
        cmd.envs(env.iter().copied());
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.to_string().as_bytes()).unwrap();
        drop(stdin);
        let out: Output = child.wait_with_output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    }
}

#[test]
fn a_session_is_started_told_once_and_woken_by_something_new() {
    let s = Setup::new(1);
    let first = s.ask("1", "orchestrator", "scope");
    assert_eq!(s.pass(), json!([]), "no repo is on until the owner says so");
    assert_eq!(s.on()["did"], "started");
    let created = s.lines("created").concat();
    let session = s.holder().replace('/', " --env DAISY_SESSION=");
    assert!(
        created.contains(&format!("DAISY_AGENT={session}")),
        "{created}"
    );
    assert_eq!(s.lines("prompts"), ["/chaperone:orchestrator o/r"]);
    assert_eq!(s.did(), "nothing");

    s.set("status", "working");
    let mut second = String::new();
    s.passes(1, || second = s.ask("1", "orchestrator", "size"));
    assert_eq!(s.did(), "waiting", "a busy session is not typed into");
    s.set("status", "idle");
    assert_eq!(s.did(), "woken");
    let told = s.lines("prompts")[1..].join("\n");
    assert!(told.contains(&format!("- question:{second}")), "{told}");
    assert!(!told.contains(&format!("- question:{first}")), "{told}");
    assert_eq!(s.did(), "nothing");
}

/// A turn that ended early (an API error) leaves what it was told open.
#[test]
fn what_stays_open_is_told_again_once_the_lease_ran_out() {
    let s = Setup::new(1);
    let id = s.ask("1", "orchestrator", "scope");
    s.on();
    s.lease_runs_out();
    assert_eq!(s.did(), "woken");
    let told = s.lines("prompts").concat();
    assert!(told.contains(&format!("question:{id}")), "{told}");
    assert_eq!(s.did(), "nothing");

    let old = s.holder();
    s.lease_runs_out();
    s.set("status", "working");
    assert_eq!(s.did(), "started", "busy for the whole lease");
    assert_ne!(s.holder(), old);

    s.ok(&s.holder(), &["answer", &id, "Yes.", "--changes-nothing"]);
    s.lease_runs_out();
    s.set("status", "working");
    assert_eq!(
        s.did(),
        "waiting",
        "nothing is open: the owner may be typing"
    );
}

#[test]
fn a_dead_session_is_replaced_and_acts_no_more() {
    let s = Setup::new(2);
    let a = s.ask("1", "orchestrator", "scope");
    let b = s.ask("2", "orchestrator", "scope");
    s.on();
    let dead = s.holder();
    s.ok(&dead, &["answer", &a, "Yes.", "--changes-nothing"]);
    s.unset("status");
    assert_eq!(s.did(), "started");
    let calls = s.lines("calls");
    let closed = calls.iter().filter(|c| *c == "pane close");
    assert_eq!(closed.count(), 1);
    let thing = format!("question:{b}");
    assert_eq!(s.judge(), [thing.as_str()], "only what is left");
    let decided = s.brief()["decisions"].to_string();
    assert!(
        decided.contains(&format!("question:{a}  the orchestrator: Yes.")),
        "{decided}"
    );

    let events = s.events("%");
    let now = "is o/r's orchestrator now";
    for (args, refusal) in [
        (&["answer", &b, "Yes.", "--changes-nothing"][..], now),
        (&["decide", &thing, "--why", "w"], "this is none now"),
        (&["merge", "--work", "2"], now),
    ] {
        let why = s.refused(&dead, args);
        assert!(why.contains(refusal), "{args:?}: {why}");
    }
    assert_eq!(s.events("%"), events);
    s.ok(&s.holder(), &["answer", &b, "Yes.", "--changes-nothing"]);
}

#[test]
fn no_session_starts_without_room_on_its_claude_account() {
    let s = Setup::new(1);
    s.set("usage", "Current week (all models): 98% used");
    let on = s.on();
    assert_eq!(on["did"], "waiting");
    let why = on["why"].as_str().unwrap();
    assert!(why.contains("has no room: week at 98% used"), "{why}");
    let why = s.refused("chat", &["draft", "--repo", "o/r", "--start", "a map"]);
    assert!(why.contains("has no room: week at 98% used"), "{why}");
    assert!(!s.lines("calls").contains(&"agent start".to_string()));
}

/// The lease is written before herdr is asked for anything.
#[test]
fn a_start_cut_short_is_made_good_by_the_next_pass() {
    let s = Setup::new(1);
    s.set("no-pane", "");
    assert_eq!(s.on()["did"], "failed");
    let cut = s.holder();
    s.unset("no-pane");
    s.set("no-mark", "");
    assert_eq!(s.did(), "failed");
    assert_eq!(s.lines("panes"), ["w0:p1 -"], "no tab it cannot find again");
    s.unset("no-mark");
    assert_eq!(s.did(), "started");
    assert_ne!(s.holder(), cut);

    let unprompted = "UPDATE orchestrators SET woken_at = NULL";
    s.db().execute(unprompted, []).unwrap();
    assert_eq!(s.did(), "woken");
    assert_eq!(s.lines("prompts"), ["/chaperone:orchestrator o/r"; 2]);
}

#[test]
fn herdr_unreadable_replaces_no_session() {
    let s = Setup::new(1);
    s.on();
    s.set("broken", "");
    let events = s.events("%");
    let error = s.pass()["error"].to_string();
    assert!(error.contains("herdr"), "{error}");
    assert_eq!(s.events("%"), events);
}

#[test]
fn a_session_that_keeps_dying_is_started_three_times_an_hour() {
    let s = Setup::new(1);
    s.on();
    for did in ["started", "started", "waiting", "waiting"] {
        let _ = std::fs::remove_file(s.path("status"));
        assert_eq!(s.did(), did);
    }
    let out = s.command("owner", &["inbox"]).output().unwrap();
    let inbox = String::from_utf8(out.stdout).unwrap();
    let line = "restarting  o/r  its orchestrator was started 3 times in an hour";
    assert!(inbox.starts_with(line), "{inbox}");
}

#[test]
fn a_session_past_its_context_or_out_of_work_ends() {
    let s = Setup::new(1);
    s.on();
    let old = s.holder();
    assert!(!s.asked(500_000), "at the limit, not past it");
    assert_eq!(s.holder(), old);
    assert!(s.asked(500_001));
    assert_eq!(s.holder(), old, "it has a turn to write its summary in");
    assert_eq!(s.turn_ends("stop", 500_002, true), "", "asked once");
    assert_eq!(s.did(), "nothing", "the end of its turn started the next");
    assert_ne!(s.holder(), old);
    assert!(
        s.page()
            .contains(&format!("({}) left no summary", &old[13..]))
    );

    s.ok("lane", &["work", "cancel", "1", "--reason", "r"]);
    let open = s.holder();
    assert_eq!([s.did(), s.did()], ["idle", "idle"]);
    s.queue(&["o/r#9"]);
    assert!(s.lines("prompts").concat().contains("- queued:o/r#9:"));
    assert_eq!(s.did(), "nothing", "it was told at once");
    assert_eq!(s.holder(), open, "drafts may wait in it for the owner");
    s.ok("owner", &["queue", "remove", "o/r#9"]);
    s.unset("status");
    assert_eq!([s.did(), s.did()], ["idle", "idle"]);
    assert_eq!(s.events("orchestrator.ended"), 2);
    s.queue(&["o/r#9"]);
    assert_eq!(s.did(), "nothing", "it was started at once");
    assert_ne!(s.holder(), open);
}

#[test]
fn the_owners_questions_stay_the_owners() {
    let s = Setup::new(1);
    let owners = s.ask("1", "owner", "recorded_decision");
    let one_way = s.ask("1", "orchestrator", "one_way");
    let passed_on = s.ask("1", "orchestrator", "size");
    s.on();
    let who = s.holder();
    let thing = format!("question:{passed_on}");
    assert_eq!(s.judge(), [thing.as_str()]);
    s.ok(&who, &["decide", &thing, "--why", "it changes the price"]);
    assert!(s.judge().is_empty());
    let rows = s.ok("owner", &["inbox", "--json"])["items"].take();
    assert_eq!(rows[2]["to"], "owner");
    for id in [&owners, &one_way, &passed_on] {
        let why = s.refused(&who, &["answer", id, "Yes."]);
        assert!(why.contains("the owner's"), "{why}");
    }
    let why = s.refused(&who, &["answer", &owners, "Yes.", "--by", "owner"]);
    assert!(why.contains("--said"), "{why}");
}

fn rows<'a>(inbox: &'a Value, group: &str) -> Vec<&'a Value> {
    let rows = inbox["items"].as_array().unwrap().iter();
    rows.filter(|r| r["group"] == group).collect()
}

#[test]
fn a_product_question_is_the_orchestrators_only_while_it_is_there_to_choose() {
    let s = Setup::new(1);
    let id = s.ask("1", "owner", "product");
    let to = || s.ok("owner", &["inbox", "--json"])["items"][0]["to"].take();
    assert_eq!(to(), "owner", "the repo is off");
    s.on();
    let thing = format!("question:{id}");
    assert_eq!((to(), s.judge()), (json!("orchestrator"), vec![thing]));
    s.ok("owner", &PAUSE);
    assert_eq!(to(), "owner");
    assert!(s.judge().is_empty());
    s.passes(1, || drop(s.ok("owner", &RESUME)));

    let why = s.refused(&s.holder(), &["answer", &id, "Cut it."]);
    assert!(why.contains("--why"), "{why}");
    s.passes(1, || drop(s.ask("1", "owner", "scope")));
}

#[test]
fn a_question_the_orchestrator_asks_the_owner_stays_theirs() {
    let s = Setup::new(0);
    s.on();
    s.queue(&["o/r#1"]);
    s.plan("o/r#1");
    let ask = [
        "ask",
        "--key",
        "o/r#1",
        "--to=owner",
        "--reason=question.scope",
    ];
    let ask = [
        &ask[..],
        &["CSV too?", "--recommend=yes", "--checked=c", "--blocks=all"],
    ]
    .concat();
    let id = s.ok(&s.holder(), &ask)["event_id"].to_string();
    let why = s.refused(&s.holder(), &["answer", &id, "Yes.", "--why", "w"]);
    assert!(why.contains("the owner's"), "{why}");
}

#[test]
fn a_question_with_a_command_is_the_owners_while_an_orchestrator_runs() {
    let s = Setup::new(1);
    s.on();
    let plain = s.ask("1", "owner", "scope");
    for to in ["owner", "orchestrator"] {
        let ask = ["ask", "--work=1", "--to", to, "--reason=question.scope"];
        let rest = ["Four?", "--recommend=yes", "--checked=c", "--blocks=all"];
        let command = ["--", "queue", "limit", "4"];
        let id = s.ok("lane", &[&ask[..], &rest, &command].concat())["event_id"].take();
        let row = |id: &Value| {
            let inbox = s.ok("owner", &["inbox", "--json"]);
            let mut found = rows(&inbox, "question").into_iter();
            found.find(|r| r["id"] == *id).unwrap()["to"].clone()
        };
        assert_eq!(row(&id), "owner", "--to {to}");
        assert_eq!(s.judge(), [format!("question:{plain}")]);
        let answer = ["answer", &id.to_string(), "yes", "--why", "w"];
        let why = s.refused(&s.holder(), &answer);
        assert!(why.contains("the owner's to answer"), "{why}");
    }
    let choice = s.ok(&s.holder(), &["answer", &plain, "Cut it.", "--why", "w"]);
    assert_eq!(choice["payload"]["why"], "w");
    assert_eq!(choice["payload"]["from"], Value::Null);
}

#[test]
fn a_choice_is_listed_and_overruled_once_and_its_lane_is_told() {
    let s = Setup::new(1);
    s.on();
    let mut asked = String::new();
    s.passes(1, || asked = s.ask("1", "owner", "product"));
    let who = s.holder();
    let answer = ["answer", &asked, "Cut it.", "--why", "nobody uses it"];
    let id = s.ok(&who, &answer)["event_id"].to_string();
    let row = |s: &Setup| rows(&s.ok("owner", &["inbox", "--json"]), "choice")[0].clone();
    let chosen = row(&s);
    assert_eq!(
        [
            &chosen["choice"],
            &chosen["why"],
            &chosen["key"],
            &chosen["state"]
        ],
        ["Cut it.", "nobody uses it", "o/r#1", "chosen"]
    );
    let choices = s.brief()["choices"].take();
    let line = choices[0].as_str().unwrap();
    assert!(
        line.contains("Cut it.") && line.contains("nobody uses it"),
        "{line}"
    );

    let events = s.events("%");
    for who in [&who, "lane"] {
        s.refused(who, &["overrule", &id, "Keep it."]);
    }
    let other = s.refused("owner", &["overrule", &asked, "Keep it."]);
    assert!(other.contains("not found"), "{other}");
    assert_eq!(s.events("%"), events, "a refusal writes nothing");

    let done = s.ok("owner", &["overrule", &id, "Keep it."]);
    s.reach(Setup::wakes, 2);
    s.lock().lock().unwrap();
    assert_eq!(done["told"], true, "{done}");
    let told = s.lines("prompts").join("\n");
    assert!(told.contains("from the owner: Keep it."), "{told}");
    assert!(told.contains("overruled: Cut it."), "{told}");
    assert_eq!(
        [&row(&s)["state"], &row(&s)["instead"]],
        ["overruled", "Keep it."]
    );
    let events = s.events("%");
    s.ok("owner", &["overrule", &id, "Keep it."]);
    let twice = s.refused("owner", &["overrule", &id, "Halve it."]);
    assert!(
        twice.contains("already overruled") && twice.contains("Keep it."),
        "{twice}"
    );
    assert_eq!(s.events("%"), events);
}

#[test]
fn an_overruled_choice_no_lane_heard_of_is_the_orchestrators_to_judge() {
    let s = Setup::new(3);
    s.on();
    let who = s.holder();
    let choose = |work: &str| {
        let asked = s.ask(work, "orchestrator", "size");
        let answer = ["answer", &asked, "Cut it.", "--why", "w"];
        s.ok(&who, &answer)["event_id"].to_string()
    };
    let [merged, unread, heard] = ["1", "2", "3"].map(choose);
    s.ready(1);
    let ledger = Ledger::open(&s.path("ledger.db")).unwrap();
    let merge = MergedInput {
        work: 1,
        pr: "o/r#91".into(),
        merge_sha: "abc1234".into(),
        head: "abc1235".into(),
        merged_at: ledger.now().unwrap(),
        patch_id: None,
    };
    let owner = Actor {
        agent: Some("owner".into()),
        session: Some("owner".into()),
    };
    ledger.work_merged(&owner, &merge).unwrap().unwrap();
    let mut done = Value::Null;
    s.passes(1, || {
        done = s.ok("owner", &["overrule", &merged, "Keep it."])
    });
    assert_eq!(
        (&done["told"], &done["payload"]["question"]),
        (&json!(false), &Value::Null)
    );

    s.set("agents", &LANE.replace("idle", "working"));
    let overrule = |id: &str| s.ok("owner", &["overrule", id, "Keep it."])["told"].take();
    assert_eq!(overrule(&heard), false);
    let stop = s.hook_in(&[("CHAPERONE_WORK", "3")], "lane", "stop", &json!({}));
    assert!(stop.contains("Keep it."), "{stop}");
    assert_eq!(overrule(&unread), false);
    let of = |id: &str| format!("overruled:{id}:unheard");
    let judged = |s: &Setup| {
        let mut ids = s.judge();
        ids.retain(|id| id.ends_with(":unheard"));
        ids
    };
    assert_eq!(
        judged(&s),
        [of(&merged)],
        "the lanes of the others still run"
    );
    for work in ["2", "3"] {
        s.ok("lane", &["work", "cancel", work, "--reason", "r"]);
    }
    assert_eq!(judged(&s), [of(&merged), of(&unread)]);
    s.ok(
        &s.holder(),
        &["decide", &of(&merged), "--why", "a follow-up"],
    );
    assert_eq!(judged(&s), [of(&unread)]);
}

#[test]
fn a_choice_on_a_queued_item_is_overruled_before_its_lane_starts() {
    let s = Setup::new(0);
    s.on();
    s.queue(&["o/r#1"]);
    s.plan("o/r#1");
    let choose = |question: &str, choice: &str| {
        let ask = [
            "ask",
            "--key",
            "o/r#1",
            "--to=orchestrator",
            "--reason=question.product",
        ];
        let ask = [
            &ask[..],
            &[question, "--recommend=yes", "--checked=c", "--blocks=all"],
        ]
        .concat();
        let asked = s.ok(&s.holder(), &ask)["event_id"].to_string();
        let answer = ["answer", &asked, choice, "--why", "smaller"];
        s.ok(&s.holder(), &answer)["event_id"].to_string()
    };
    let id = choose("Which formats?", "CSV only");
    choose("How many rows?", "At most 100");
    let done = s.ok("owner", &["overrule", &id, "JSON too."]);
    let why = done["tell_error"].as_str().unwrap();
    assert!(why.contains("has not started"), "{why}");
    let inbox = s.ok("owner", &["inbox", "--json"]);
    let states: Vec<_> = rows(&inbox, "choice").iter().map(|c| &c["state"]).collect();
    assert_eq!(states, ["chosen", "overruled"], "each by itself");
    let line = s.brief()["judge"].to_string();
    assert!(
        line.contains(&format!("overruled:{id}")) && line.contains("correct the plan"),
        "{line}"
    );
    s.ok("lane", &["work", "claim", "1"]);
    let inbox = s.ok("owner", &["inbox", "--json"]);
    let told = rows(&inbox, "question");
    assert!(told.iter().any(|q| q["answer"]["text"] == "JSON too."));
}

#[test]
fn a_ready_lane_with_an_overruled_choice_is_not_to_merge_until_a_new_handoff_or_approval() {
    let s = Setup::new(1);
    s.on();
    let hand_off = || {
        let handoff = json!({"summary": "s", "commit": "a".repeat(40), "pull_request": "o/r#9"});
        s.set("handoff", &handoff.to_string());
        let file = s.path("handoff").display().to_string();
        s.ok("lane", &["work", "handoff", "1", &file]);
        s.ok("owner", &["work", "ready", "1", "--yes"]);
    };
    let overruled = |question: &str| {
        let ask = [
            "ask",
            "--work=1",
            "--to=orchestrator",
            "--reason=question.product",
        ];
        let ask = [
            &ask[..],
            &[question, "--recommend=yes", "--checked=c", "--blocks=all"],
        ]
        .concat();
        let asked = s.ok("lane", &ask)["event_id"].to_string();
        let answer = ["answer", &asked, "Cut it.", "--why", "w"];
        let id = s.ok(&s.holder(), &answer)["event_id"].to_string();
        s.passes(1, || drop(s.ok("owner", &["overrule", &id, "Keep it."])));
    };
    let line = || s.brief()["judge"].to_string();
    let held = || line().contains("not to merge until");

    hand_off();
    assert!(!held());
    overruled("Cut the export?");
    assert!(held());
    let at = s.ok("lane", &["work", "get", "1"])["updated_at"].clone();
    let update = [
        "work",
        "update",
        "1",
        "--branch",
        "b",
        "--expected-updated-at",
    ];
    s.ok("lane", &[&update[..], &[at.as_str().unwrap()]].concat());
    assert!(held(), "another write of the lane's is no handoff");
    hand_off();
    assert!(held(), "it handed off before it read the words");
    let stop = s.hook_in(&[("CHAPERONE_WORK", "1")], "lane", "stop", &json!({}));
    assert!(stop.contains("Keep it."), "{stop}");
    assert!(held(), "it read them after that handoff");
    hand_off();
    assert!(!held());

    let db = s.path("ledger.db").display().to_string();
    let approve = || {
        let args = ["--db", &db, "approve", "--work", "1"];
        let mut cmd = common::in_terminal(env!("CARGO_BIN_EXE_chaperone"), &args);
        for var in common::SESSION {
            cmd.env_remove(var);
        }
        assert!(cmd.output().unwrap().status.success());
    };
    approve();
    overruled("Cut the import?");
    assert!(held(), "approved before that");
    approve();
    assert!(line().contains("approved it: yours to merge"), "{}", line());

    let sql = "INSERT INTO events (lane_id, kind, at, payload_json)
        SELECT 1, 'check.finished', at, json_object('check', 'diff', 'head_sha', ?1,
          'producer', json_object('kind', 'harness'),
          'risk', json_object('tier', 'low', 'why', 'w', 'orchestrator', 'low'))
        FROM events ORDER BY id DESC LIMIT 1";
    s.db().execute(sql, ["a".repeat(40)]).unwrap();
    overruled("Cut the undo?");
    let id = s.ready_id(1).unwrap();
    assert!(held() && id.ends_with(":overruled"), "{id}");
    approve();
    assert!(!held() && s.ready_id(1).unwrap() != id);
}

#[test]
fn only_a_question_the_owner_can_answer_is_passed_on() {
    let s = Setup::new(1);
    let record = ["attention", "record", "--work=1", "--type=asked"];
    let topics = ["--by=orchestrator", "--reason=question.size", "--note=a, b"];
    let id = s.ok("lane", &[&record[..], &topics].concat())["event_id"].to_string();
    s.on();
    let (who, thing) = (s.holder(), format!("question:{id}"));
    let why = s.refused(&who, &["decide", &thing, "--why", "theirs"]);
    assert!(why.contains("--recommend") && why.contains("one question"));
    assert_eq!(s.judge(), [thing.as_str()]);
}

/// The lane is told once whatever is run again, and a typo closes nothing. (case tell-record)
#[test]
fn a_lane_is_told_once_and_only_open_things_are_decided() {
    let s = Setup::new(1);
    let at = s.ok("lane", &["work", "get", "1"])["updated_at"].clone();
    let at = at.as_str().unwrap();
    let update = ["work", "update", "1", "--expected-updated-at", at];
    let blocked = ["--status", "blocked", "--blocker", "no key"];
    s.ok("lane", &[&update[..], &blocked].concat());
    s.on();
    let who = s.holder();
    let thing = s.judge().remove(0);
    assert!(thing.starts_with("stuck:1:"), "{thing}");
    let typo = s.refused(&who, &["decide", "stuck:1:x", "--why", "w"]);
    assert!(typo.contains("not found"), "{typo}");

    let decide = |why: &str| s.ok(&who, &["decide", &thing, "--why", why, "--tell", "Use b."]);
    decide("b is there");
    let events = s.events("%");
    assert_eq!(decide("again")["payload"]["why"], "b is there");
    assert_eq!(s.events("%"), events);
    // Nobody asked, so no question is stored, and none is shown to the owner.
    let of = |kind: &str| {
        let db = rusqlite::Connection::open(s.path("ledger.db")).unwrap();
        let sql = "SELECT count(*) FROM events WHERE payload_json->>'$.type' = ?1";
        db.query_row(sql, [kind], |r| r.get::<_, i64>(0)).unwrap()
    };
    assert_eq!([of("asked"), of("answered"), of("told")], [0, 0, 1]);
    let inbox = s.ok("owner", &["inbox", "--json"]);
    assert!(rows(&inbox, "question").is_empty(), "{inbox}");
    let choice = &rows(&inbox, "choice")[0];
    assert_eq!(
        [&choice["choice"], &choice["why"]],
        ["Use b.", "b is there"]
    );
    assert!(
        s.brief()["decisions"]
            .to_string()
            .contains("told its lane: Use b.")
    );

    let stop = || s.hook_in(&[("CHAPERONE_WORK", "1")], "lane", "stop", &json!({}));
    let told = stop();
    assert!(told.contains("from the orchestrator: Use b."), "{told}");
    assert_eq!(of("read"), 1);
    assert!(!stop().contains("Use b."));
    let page = s.command("lane", &["lane", "1"]).output().unwrap().stdout;
    let page = String::from_utf8(page).unwrap();
    assert!(page.contains("Use b."), "after a compaction: {page}");
    let id = choice["id"].to_string();
    let done = s.ok("owner", &["overrule", &id, "Use c."]);
    assert_eq!(done["payload"]["what"], "Use b.");
    assert!(stop().contains("from the owner: Use c."));
}

/// An idle lane gets it as its next prompt, and not again when that turn ends.
#[test]
fn what_an_idle_lane_was_told_in_its_prompt_is_read() {
    let s = Setup::new(1);
    let at = s.ok("lane", &["work", "get", "1"])["updated_at"].clone();
    let update = ["work", "update", "1", "--expected-updated-at"];
    let blocked = [
        at.as_str().unwrap(),
        "--status",
        "blocked",
        "--blocker",
        "no key",
    ];
    s.ok("lane", &[&update[..], &blocked].concat());
    s.on();
    let thing = s.judge().remove(0);
    s.ok(
        &s.holder(),
        &["decide", &thing, "--why", "w", "--tell", "Use b."],
    );
    let prompt = s.lines("prompts").pop().unwrap();
    assert!(prompt.starts_with("Chaperone (told "), "{prompt}");
    let work = [("CHAPERONE_WORK", "1")];
    s.hook_in(&work, "lane", "prompt", &json!({"prompt": prompt}));
    let stopped = s.hook_in(&work, "lane", "stop", &json!({}));
    assert!(!stopped.contains("Use b."), "{stopped}");
}

/// (cases answer-shown, answer-hidden)
#[test]
fn an_answer_of_the_orchestrators_is_a_choice_unless_it_changes_nothing() {
    let s = Setup::new(1);
    s.on();
    let who = s.holder();
    let [asked, hidden] = ["size", "scope"].map(|why| s.ask("1", "orchestrator", why));
    let bare = s.refused(&who, &["answer", &asked, "Cut it."]);
    assert!(bare.contains("--changes-nothing"), "{bare}");
    s.ok(&who, &["answer", &asked, "Cut it.", "--why", "w"]);
    s.ok(&who, &["answer", &hidden, "Go on.", "--changes-nothing"]);
    let listed = rows(&s.ok("owner", &["inbox", "--json"]), "choice").len();
    assert_eq!(listed, 1);
    let owners = s.ask("1", "owner", "product");
    let hides = s.refused(&who, &["answer", &owners, "Cut it.", "--changes-nothing"]);
    assert!(hides.contains("asked of the owner"), "{hides}");
}

/// (case no-orchestrator)
#[test]
fn a_question_about_a_review_needs_the_owner_only_while_no_orchestrator_is_on() {
    let s = Setup::new(1);
    let id = s.ask("1", "orchestrator", "verdict_no");
    let row = || {
        let inbox = s.ok("owner", &["inbox", "--json"])["items"].take();
        let mut rows = inbox.as_array().unwrap().clone();
        rows.retain(|r| r["work_id"] == 1);
        assert_eq!(rows.len(), 1, "{rows:?}");
        let row = rows.remove(0);
        let lanes = s.ok("owner", &["lanes"])["items"][0].take();
        let lane = s.ok("owner", &["lane", "1", "--format=json"]);
        let to = row["to"].as_str().unwrap();
        for of_lane in [&row, &lanes, &lane] {
            let now = of_lane["now"].as_str().unwrap();
            assert!(now.ends_with(&format!("waits for the {to}")), "{now}");
        }
        for asked in [&lanes["asks"][0], &lane["asks"][0]] {
            assert_eq!(
                (&asked["to"], &asked["nobody"]),
                (&row["to"], &row["nobody"])
            );
        }
        row
    };
    let owners = |when: &str| {
        let row = row();
        assert_eq!(row["to"], "owner", "{when}");
        let why = row["nobody"].as_str().unwrap();
        assert!(why.contains("no orchestrator runs for its repo"), "{why}");
    };
    let orchestrators = |when: &str| {
        let row = row();
        assert_eq!(row["to"], "orchestrator", "{when}");
        assert_eq!(row["nobody"], Value::Null, "{when}");
    };
    let answer = ["answer", &id, "It may stay.", "--why", "rare"];
    owners("never on");
    s.on();
    orchestrators("on");
    s.ok("owner", &PAUSE);
    owners("paused");
    s.ok("owner", &RESUME);
    orchestrators("resumed");
    let before = s.holder();
    s.level(Level::Off);
    owners("level off");
    let why = s.refused(&before, &answer);
    assert!(why.contains("o/r is off"), "{why}");
    s.on();
    orchestrators("on again");
    s.ok(&s.holder(), &answer);
}

/// The owner answers one that waits, as they always may.
#[test]
fn the_owner_answers_a_question_about_a_review_no_orchestrator_is_on_for() {
    let s = Setup::new(1);
    let id = s.ask("1", "orchestrator", "verdict_no");
    s.ok("owner", &["answer", &id, "Fix it."]);
    let row = s.ok("owner", &["inbox", "--json"])["items"][0].take();
    assert_eq!(row["answer"]["by"], "owner");
}

#[test]
fn an_order_moves_only_the_repos_own_items() {
    let s = Setup::new(0);
    for key in ["o/r#1", "o/s#1", "o/r#2", "o/r#3"] {
        s.ok("owner", &["queue", "add", key, "--repo", &key[..3]]);
    }
    s.on();
    let who = s.holder();
    let thing = s.judge().remove(2);
    s.plan("o/r#3");
    let decide = ["decide", &thing, "--why", "it unblocks the rest", "--order"];
    let theirs = s.refused(&who, &[&decide[..], &["o/s#1"]].concat());
    assert!(theirs.contains("o/s#1 not found"), "{theirs}");
    s.ok(&who, &[&decide[..], &["o/r#3,O/R#1"]].concat());
    let items = s.ok("owner", &["queue", "list"])["items"].take();
    let keys = items.as_array().unwrap().iter().map(|i| i["key"].clone());
    let keys: Vec<Value> = keys.collect();
    assert_eq!(keys, ["o/r#3", "o/s#1", "o/r#1", "o/r#2"]);
}

#[test]
fn an_item_is_released_with_its_plan_and_a_new_session_finds_a_half_made_one() {
    let s = Setup::new(0);
    s.on();
    s.queue(&["o/r#1", "--approve"]);
    let release = |who: &str| {
        let thing = s.judge().remove(0);
        s.command(who, &["decide", &thing, "--why", "w"])
            .output()
            .unwrap()
    };
    let events = s.events("orchestrator.decided");
    let refused = |who: &str, part: &str| {
        let why = String::from_utf8(release(who).stderr).unwrap();
        assert!(why.contains(part), "{why}");
    };
    refused(&s.holder(), "has no plan");
    let ask = |reason: &str, question: &str| {
        let args = ["ask", "--key", "o/r#1", "--to=owner", reason, question];
        let more = ["--recommend=yes", "--checked=c", "--blocks=the export"];
        s.command(&s.holder(), &[&args[..], &more].concat())
            .output()
            .unwrap()
    };
    assert!(
        !ask("--reason=question.scope", "Too early?")
            .status
            .success()
    );
    s.plan("o/r#1");
    refused(&s.holder(), "wants to approve");
    assert!(ask("--reason=question.scope", "CSV too?").status.success());
    refused(&s.holder(), "wants to approve");
    assert_eq!(s.events("orchestrator.decided"), events);

    let old = s.holder();
    s.unset("status");
    assert_eq!(s.did(), "started");
    assert_ne!(s.holder(), old);
    let brief = s.brief();
    let line = brief["judge"][0]["line"].as_str().unwrap();
    assert!(line.contains("plan so far: spec o/r#1"), "{line}");
    let open = brief["owner"][0].as_str().unwrap();
    let why = "o/r#1  why the work exists, not known: nobody recorded it";
    assert!(open.contains(why) && open.contains("  CSV too?"), "{open}");

    let approve = ask("--reason=question.one_way", "Start with this plan?");
    let approve: Value = serde_json::from_slice(&approve.stdout).unwrap();
    assert!(release(&s.holder()).status.success());
    let id = approve["data"]["event_id"].to_string();
    s.ok("owner", &["answer", &id, "No, CSV first"]);
    assert_eq!(s.judge(), [format!("replan:{id}")]);
    assert_eq!(approve["data"]["work_id"], 1, "both are on one work item");
    assert_eq!(s.ok("owner", &["work", "get", "1"])["spec_id"], 1);

    let done = s.db().execute("UPDATE lanes SET status = 'done'", []);
    assert_eq!(done.unwrap(), 1);
    let late = ask("--reason=question.scope", "Times too?");
    let why = String::from_utf8(late.stderr).unwrap();
    assert!(
        why.contains("o/r#1 is finished: work item 1 is done"),
        "{why}"
    );
}

#[test]
fn the_size_cap_shows_while_an_item_is_to_be_planned() {
    let s = Setup::new(1);
    s.on();
    let line = || {
        let limits = s.brief()["limits"].take();
        let mut all = limits.as_array().unwrap().iter();
        let line = all.find(|l| l.as_str().unwrap().starts_with("added code lines"));
        line.map(|l| l.as_str().unwrap().to_string())
    };
    assert_eq!(line(), None);
    s.queue(&["o/r#2", "--approve"]);
    let shown = line().unwrap();
    assert!(shown.contains(": 400 (lean8)"), "{shown}");
    assert!(
        shown.ends_with("no estimate to compare with yet"),
        "{shown}"
    );
    let brief = s.brief();
    let item = brief["judge"][0]["line"].as_str().unwrap();
    assert!(item.contains("the owner approves its plan first"), "{item}");
}

#[test]
fn an_orchestrators_mark_is_refused_before_anything_is_queued() {
    let s = Setup::new(1);
    s.on();
    let events = s.events("queue.%");
    for mark in ["--direct", "--approve", "--full-send"] {
        for dry in [&[][..], &["--dry-run"]] {
            let args = [&["queue", "add", "o/r#9", mark][..], dry].concat();
            s.refused(&s.holder(), &args);
        }
    }
    assert_eq!(s.events("queue.%"), events);
}

#[test]
fn the_brief_is_one_page() {
    let s = Setup::new(1);
    for n in 10..32 {
        s.ok("owner", &["queue", "add", &format!("o/r#{n}")]);
    }
    s.ok("owner", &["queue", "add", "o/s#1"]);
    let brief = ["brief", "--repo", "o/r"];
    let out = s.command("owner", &brief).output().unwrap();
    let page = String::from_utf8(out.stdout).unwrap();
    let queue = page.split("\n\n").find(|p| p.starts_with("Queue")).unwrap();
    assert_eq!(queue.lines().count(), 22, "{queue}");
    assert!(queue.starts_with("Queue (22):"), "{queue}");
    let more = "and 2 more: --json lists them";
    assert!(queue.ends_with(more), "{queue}");
    assert!(!page.contains("o/s"), "{page}");
}

/// (cases many, none, failed-read)
#[test]
fn the_brief_and_the_lanes_task_have_what_the_owner_decided() {
    let s = Setup::new(1);
    let lane = || s.ok("lane", &["work", "get", "1"])["owner_decisions"].clone();
    let add = |what: &str, on: &[&str]| {
        let add = ["decision", "add", what, "--why", "y"];
        s.ok("owner", &[&add[..], on].concat())["event_id"].to_string()
    };
    assert_eq!(lane(), Value::Null);
    assert_eq!(s.brief()["owner_decided"], json!([]));
    add("theirs", &["--repo", "o/s"]);
    assert_eq!(lane(), Value::Null);
    let first = add("d1", &["--repo", "O/R"]);
    for n in 2..=12 {
        add(&format!("d{n}"), &["--all-repos"]);
    }
    let shown = lane();
    let newest = shown["newest"].as_array().unwrap();
    assert_eq!((newest.len(), &shown["left_out"]), (10, &json!(2)));
    assert_eq!(
        (&newest[0]["what"], &newest[0]["why"]),
        (&json!("d12"), &json!("y"))
    );
    let note = shown["note"].as_str().unwrap();
    assert!(note.contains("never an approval"), "{note}");
    assert!(note.contains("list --repo o/r`"), "{note}");

    let decided = s.brief()["owner_decided"].clone();
    assert_eq!(decided.as_array().unwrap().len(), 12);
    let last = decided[11].as_str().unwrap();
    assert!(
        last.starts_with(&first) && last.contains("d1  (why: y)"),
        "{last}"
    );
    s.ok("owner", &["decision", "withdraw", &first]);
    assert_eq!(s.brief()["owner_decided"].as_array().unwrap().len(), 11);
    assert_eq!(lane()["left_out"], 1);

    let conn = rusqlite::Connection::open(s.path("ledger.db")).unwrap();
    let broken = "UPDATE events SET payload_json = '{' WHERE kind = 'decision.recorded'";
    conn.execute(broken, []).unwrap();
    for args in [&["work", "get", "1"][..], &["decision", "list"]] {
        let out = s.command("lane", args).output().unwrap();
        assert!(!out.status.success(), "{args:?}: {out:?}");
    }
}

#[test]
fn the_brief_shows_a_lanes_recorded_step_and_only_a_next_action_that_waits() {
    let s = Setup::new(1);
    let handoff = |next: &str, blocker: Option<&str>| {
        let mut body = json!({"summary": "s", "status": "active", "next_action": next,
            "brief": {"goal": "g"}});
        if let Some(blocker) = blocker {
            body["status"] = json!("blocked");
            body["blockers"] = json!([blocker]);
        }
        s.set("handoff.json", &body.to_string());
        let file = s.path("handoff.json");
        s.ok("lane", &["work", "handoff", "1", file.to_str().unwrap()]);
        s.brief()["lanes"][0].as_str().unwrap().to_string()
    };
    let line = handoff("step 3: plan", None);
    assert!(line.starts_with("work 1  claimed  o/r#1  "), "{line}");
    let review = json!({"check": "review", "outcome": "ran", "head_sha": "abc1234",
        "complete": true, "findings": [], "producer": {"kind": "harness"}});
    let ledger = Ledger::open(&s.path("ledger.db")).unwrap();
    let review = Mutation::Event {
        kind: EventKind::CheckFinished,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(review).unwrap(),
    };
    let who = Actor {
        agent: Some("lane".into()),
        session: Some("lane".into()),
    };
    let at = ledger.now().unwrap();
    ledger.apply(&who, None, &at, review).unwrap();
    let line = handoff("step 3: plan", None);
    assert!(line.starts_with("work 1  review 1  o/r#1  "), "{line}");
    assert!(!line.contains("step 3"), "{line}");
    let line = handoff("Needs you: pick a or b", None);
    let waits = "work 1  review 1  o/r#1  Needs you: pick a or b  ";
    assert!(line.starts_with(waits), "{line}");
    let line = handoff("question 9 open", Some("no key"));
    let blocked = "work 1  review 1  o/r#1  blocked: no key  ";
    assert!(line.starts_with(blocked), "{line}");
}

#[test]
fn its_session_merges_only_through_chaperone() {
    let s = Setup::new(1);
    let bash = |command: &str| {
        let input = json!({"tool_input": {"command": command}});
        s.hook("orchestrator", "pre-bash", &input)
    };
    assert!(bash("cd x && gh pr merge 1").contains("deny"));
    assert!(bash("bash -c 'gh pr merge 1'").contains("deny"));
    assert_eq!(bash("git commit -m 'x\ngh pr merge 1'"), "");
    assert_eq!(bash("gh pr view 1"), "");
}

#[test]
fn off_closes_the_session() {
    let s = Setup::new(1);
    s.on();
    let panes = s.lines("panes").join("\n") + "\n";
    assert!(panes.contains("orchestrator o/r"), "{panes}");
    let older = panes.replace("orchestrator o/r", "orchestrator O/R");
    s.set("panes", &older);
    s.ok("owner", &["queue", "level", "off", "O/R"]);
    assert!(!s.path("status").exists());
    assert_eq!(s.lines("panes"), ["w0:p1 -"]);
    assert_eq!(s.pass(), json!([]));
}

#[test]
fn a_session_is_a_tab_of_the_repos_workspace() {
    let s = Setup::new(1);
    s.on();
    let checkout = s.path("checkout").canonicalize().unwrap();
    let created = s.lines("created").concat();
    let tab = format!(
        "tab create --no-focus --workspace w0 --cwd {} --label orchestrator --env",
        checkout.display()
    );
    assert!(created.starts_with(&tab), "{created}");
    assert_eq!(s.lines("panes"), ["w0:p1 -", "w0:p11 orchestrator o/r"]);
}

#[test]
fn only_what_orchestrate_opened_is_closed() {
    let old = "w0 r main\nw7 orchestrator o/r";
    let marked = "w0:p2 orchestrator o/r";
    let off = |workspaces: &str, panes: &[&str]| {
        let s = Setup::new(0);
        s.on();
        s.set("workspaces", workspaces);
        s.set("panes", &(panes.join("\n") + "\n"));
        s.unset("created");
        s.ok("owner", &["queue", "level", "off", "o/r"]);
        (s.lines("panes"), s.lines("workspaces").pop().unwrap())
    };
    let left =
        |panes: &[&str], last: &str| (panes.iter().map(|p| p.to_string()).collect(), last.into());
    let others = ["w0:p1 -", "w0:p3 orchestrator o/s"];
    assert_eq!(
        off("w0 r main", &[others[0], marked, others[1]]),
        left(&others, "w0 r main")
    );
    assert_eq!(
        off("w0 r main", &[marked]),
        left(&["w0:p11 -"], "w0 r main"),
        "the repo's workspace stays open"
    );
    assert_eq!(
        off(&format!("{old} -"), &["w0:p1 -", "w7:p1 -"]),
        left(&["w0:p1 -"], "w7 orchestrator o/r -"),
        "a workspace of its own closes with its last pane"
    );
    assert_eq!(
        off(&format!("{old} -"), &["w7:p1 -", "w7:p2 -"]),
        left(&["w7:p2 -"], "w7 r -"),
        "the owner's pane in it"
    );
    assert_eq!(
        off(&format!("{old} main"), &["w7:p1 -"]),
        left(&["w7:p11 -"], "w7 r main"),
        "herdr made it the parent of the lanes"
    );
}

#[test]
fn panes_that_cannot_be_read_open_and_close_nothing() {
    let s = Setup::new(1);
    s.set("no-panes", "");
    let on = s.on();
    assert_eq!(on["did"], "failed");
    assert!(on["why"].to_string().contains("no panes"), "{on}");
    assert_eq!(s.lines("panes"), ["w0:p1 -"]);

    let off = s.ok("owner", &["queue", "level", "off", "o/r"]);
    assert_eq!(off["level"], "off");
    assert!(off["close_error"].to_string().contains("no panes"), "{off}");
    assert_eq!(s.switched().last().unwrap()["on"], false);
    s.unset("no-panes");
    let off = s.ok("owner", &["queue", "level", "off", "o/r"]);
    assert_eq!(off["close_error"], Value::Null);
}

#[test]
fn a_lane_that_stops_again_is_judged_again() {
    let s = Setup::new(1);
    let stop = || {
        let stop = ["--type=stopped", "--by=orchestrator", "--note=rate_limit"];
        s.ok(
            "lane",
            &[&["attention", "record", "--work=1"][..], &stop].concat(),
        );
        s.judge()
    };
    let first = stop();
    s.on();
    let decide = ["decide", &first[0], "--why", "w"];
    s.ok(&s.holder(), &decide);
    assert!(stop().is_empty(), "the same stop, recorded twice");
    let prompted = ["--type=prompted", "--by=orchestrator"];
    s.ok(
        "lane",
        &[&["attention", "record", "--work=1"][..], &prompted].concat(),
    );
    let second = stop();
    assert_eq!(second.len(), 1);
    assert_ne!(second, first);

    s.ok("lane", &["work", "claim", "1"]);
    let lease = |until: &str| {
        let sql = "UPDATE lanes SET lease_expires_at = ?1";
        s.db().execute(sql, [until]).unwrap();
        s.judge()
    };
    let expired = lease("2020-01-01T00:00:00.000Z");
    assert_ne!(expired, lease("2020-01-02T00:00:00.000Z"));
}

/// A session killed between its merge and its reason leaves the reason due.
#[test]
fn a_merge_waits_for_its_reason() {
    let s = Setup::new(1);
    s.on();
    let ledger = Ledger::open(&s.path("ledger.db")).unwrap();
    let merge = |pr: &str| {
        let at = s.ok("lane", &["work", "get", "1"])["updated_at"].clone();
        let at = ["--expected-updated-at", at.as_str().unwrap()];
        s.ok(
            "lane",
            &[&["work", "update", "1", "--pr", pr][..], &at].concat(),
        );
        let holder = s.holder();
        let actor = Actor {
            agent: Some("orchestrator".into()),
            session: holder.split_once('/').map(|(_, session)| session.into()),
        };
        let merged = MergedInput {
            work: 1,
            pr: pr.into(),
            merge_sha: "abc1234".into(),
            head: "abc1235".into(),
            merged_at: ledger.now().unwrap(),
            patch_id: None,
        };
        ledger.work_merged(&actor, &merged).unwrap().unwrap();
    };
    merge("o/r#9");
    s.unset("status");
    assert_eq!(s.did(), "started", "though no lane is left");
    assert_eq!(s.judge(), ["merged:1:o/r#9"]);
    let decide = ["decide", "merged:1:o/r#9", "--why", "docs only"];
    s.ok(&s.holder(), &decide);
    assert!(s.judge().is_empty());
    merge("o/r#10");
    assert_eq!(s.judge(), ["merged:1:o/r#10"], "the lane's next PR");
}

#[test]
fn a_test_unreliable_three_times_wakes_the_session_until_it_decides() {
    let s = Setup::new(1);
    s.on();
    let ran = || {
        let p = json!({"check": "tests", "outcome": "ran", "head_sha": "a".repeat(40),
            "producer": {"kind": "harness", "bin": "chaperone", "version": "0"},
            "result": "pass", "unreliable": ["it::flaky"]});
        s.records(EventKind::CheckFinished, p);
    };
    ran();
    ran();
    assert_eq!((s.did().as_str(), s.judge().len()), ("nothing", 0));
    ran();
    assert_eq!(s.did(), "woken");
    let told = s.lines("prompts").join("\n");
    assert!(told.contains("unreliable test `it::flaky`"), "{told}");
    let line = s.repo_line();
    assert!(line.contains("for an unreliable test"), "{line}");
    let id = s.judge().remove(0);
    s.ok(&s.holder(), &["decide", &id, "--why", "filed as o/r#9"]);
    assert!(s.judge().is_empty());
}

#[test]
fn a_reviewer_that_stays_silent_is_told_once() {
    let s = Setup::new(1);
    s.on();
    let missed = || {
        let p = json!({"check": "review", "outcome": "ran", "head_sha": "a".repeat(40),
            "producer": {"kind": "harness", "bin": "chaperone", "version": "0"},
            "extra": [{"reviewer": "agy", "ran": false, "error": "its own words"}]});
        s.records(EventKind::CheckFinished, p);
    };
    missed();
    missed();
    assert_eq!((s.did().as_str(), s.judge().len()), ("nothing", 0));
    missed();
    assert_eq!(s.did(), "woken");
    let told = s.lines("prompts").join("\n");
    assert!(
        told.contains("extra reviewer agy gave no answer in 3 runs"),
        "{told}"
    );
    assert!(!told.contains("its own words"), "{told}");
    let line = s.repo_line();
    assert!(
        line.contains("for a reviewer that does not answer"),
        "{line}"
    );
    let id = s.judge().remove(0);
    s.ok(
        &s.holder(),
        &["decide", &id, "--why", "its quota is used up"],
    );
    missed();
    assert!(s.judge().is_empty());
}

#[test]
fn a_draft_reaches_the_orchestrator_or_comes_back_whole() {
    let s = Setup::new(0);
    s.set("tasks.md", "faster search\n\nand a map\n");
    let file = s.path("tasks.md").display().to_string();
    let draft = ["draft", "--repo", "o/r", "--file", &file];
    let out = s.command("chat", &draft).output().unwrap();
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    let message = err["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("`chaperone orchestrate --repo"),
        "{message}"
    );
    let text = "faster search\n\nand a map\n";
    assert_eq!(err["error"]["details"]["text"], text);

    assert_eq!(s.on()["did"], "started", "by hand, with no work yet");
    assert_eq!(s.on()["did"], "idle", "it is open");
    s.unset("status");
    assert_eq!(s.did(), "idle", "the timer starts none without work");
    s.set("status", "working");
    let busy = s.refused("chat", &["draft", "--repo", "o/r", "a map"]);
    assert!(busy.contains("is working"), "{busy}");
    s.set("status", "idle");
    s.ok("chat", &draft);
    s.ok("chat", &["draft", "--repo", "o/r", "a map"]);
    let told = s.lines("prompts")[1..].join("\n");
    for text in [
        "faster search\n\nand a map",
        "o/r: a map",
        "File none until",
    ] {
        assert!(told.contains(text), "{text}: {told}");
    }
    let empty = s.refused("chat", &["draft", "--repo", "o/r", " "]);
    assert!(empty.contains("empty"), "{empty}");
}

#[test]
fn a_session_that_files_drafts_is_not_replaced_over_what_it_just_queued() {
    let s = Setup::new(0);
    s.on();
    assert_eq!(s.did(), "idle");
    s.lease_runs_out();
    s.set("status", "working");
    s.queue(&["o/r#8"]);
    assert_eq!(s.did(), "waiting", "it may be filing the next draft");
    let old = "UPDATE queue_items SET added_at = '2020-01-01T00:00:00.000Z'";
    s.db().execute(old, []).unwrap();
    assert_eq!(s.did(), "started", "it hangs");
}

#[test]
fn a_busy_session_is_replaced_over_a_stopped_lane_once_it_stopped_an_hour_ago() {
    let s = Setup::new(1);
    s.on();
    s.lease_runs_out();
    s.set("status", "working");
    let stop = ["attention", "record", "--work=1", "--type=stopped"];
    let why = ["--by=orchestrator", "--note=server_error"];
    s.ok("lane", &[&stop[..], &why].concat());
    assert_eq!(s.did(), "waiting", "it just stopped");
    let old = "UPDATE events SET at = '2020-01-01T00:00:00.000Z'
         WHERE json_extract(payload_json, '$.type') = 'stopped'";
    assert_eq!(s.db().execute(old, []).unwrap(), 1);
    assert_eq!(s.did(), "started");
}

#[test]
fn only_a_repo_at_auto_opens_an_orchestrator_for_queued_work() {
    let s = Setup::new(0);
    for (level, command) in [
        (Level::Off, "`chaperone queue level auto <its checkout>`"),
        (Level::Watch, "`chaperone queue level auto o/r`"),
    ] {
        s.level(level);
        let added = s.add("o/r#1");
        assert_eq!(added["level"], level.name());
        let why = added["will_not_start"].as_str().unwrap();
        assert!(why.contains(command), "{why}");
        std::thread::sleep(Duration::from_millis(300));
        s.pass();
        assert_eq!(s.events("orchestrator.started"), 0, "{level:?}");
        assert_eq!(s.inbox(), "nothing needs you\n", "the owner chose it");
        assert!(s.judge().is_empty(), "nobody plans it");
        s.ok("owner", &["queue", "remove", "o/r#1"]);
    }

    s.level(Level::Auto);
    s.ok("owner", &["queue", "add", "o/r#1", "--dry-run"]);
    assert_eq!(s.did(), "idle", "a dry run opens nothing");
    s.queue(&["o/r#1"]);
    assert_eq!(s.lines("prompts"), ["/chaperone:orchestrator o/r"]);
    let mut second = Value::Null;
    s.passes(1, || second = s.add("o/r#2"));
    assert_eq!(second["level"], "auto");
    assert_eq!(second["will_not_start"], Value::Null);
    assert_eq!(s.events("orchestrator.started"), 1);
    assert!(s.lines("prompts")[1..].concat().contains("queued:o/r#2:"));
}

#[test]
fn a_repo_goes_on_from_its_checkout_and_back_on_by_name() {
    let s = Setup::new(0);
    let (main, lane) = (s.path("checkout").canonicalize().unwrap(), s.path("lane"));
    let lane = lane.to_str().unwrap();
    let who = ["-c", "user.name=t", "-c", "user.email=t"];
    let commit = [&who[..], &["commit", "-q", "--allow-empty", "-m", "c"]].concat();
    for args in [&commit[..], &["worktree", "add", "-q", lane]] {
        let mut git = Command::new("git");
        let ran = git.args(args).current_dir(&main).status();
        assert!(ran.unwrap().success());
    }
    let level = |level: &str, repo: &str| s.ok("owner", &["queue", "level", level, repo]);
    let watch = ["queue", "level", "watch", "o/r"];
    let why = s.refused("owner", &watch);
    assert!(why.contains("level watch <its checkout>`"), "{why}");
    let set = level("watch", lane);
    assert_eq!(
        (&set["repo"], &set["level"]),
        (&json!("o/r"), &json!("watch"))
    );
    assert_eq!(s.switched()[0]["path"], json!(main), "never the worktree");
    level("off", "O/R");
    level("auto", "O/R");
    let on = s.switched().pop().unwrap();
    assert_eq!((&on["repo"], &on["path"]), (&json!("o/r"), &json!(main)));
    let next = s.ok("owner", &["queue", "next"]);
    assert_eq!(next["levels"], json!({"o/r": "auto"}));

    level("off", "o/r");
    std::fs::rename(&main, s.path("moved")).unwrap();
    let why = s.refused("owner", &watch);
    assert!(why.contains("level watch <its checkout>`"), "{why}");
}

#[test]
fn a_repo_that_was_on_with_its_orchestrator_off_is_auto_and_told_so_once() {
    let s = Setup::new(0);
    s.level(Level::Auto);
    let ledger = Ledger::open(&s.path("ledger.db")).unwrap();
    let who = Actor {
        agent: Some("owner".into()),
        session: Some("owner".into()),
    };
    let off = Mutation::Event {
        kind: EventKind::OrchestratorSwitched,
        lane_id: None,
        spec_id: None,
        payload: serde_json::from_value(json!({"repo": "o/r", "on": false})).unwrap(),
    };
    ledger
        .apply(&who, None, &ledger.now().unwrap(), off)
        .unwrap();
    s.add("o/r#1");
    let did = |ran: Value| -> Vec<String> {
        let rows = ran.as_array().unwrap().iter();
        rows.map(|r| r["did"].as_str().unwrap().into()).collect()
    };
    assert_eq!(did(s.pass()), ["switched on", "started"]);
    assert_eq!(did(s.pass()), ["nothing"]);
}

#[test]
fn what_queueing_could_not_open_is_in_the_inbox_and_opened_by_the_timer() {
    let s = Setup::new(0);
    s.level(Level::Auto);
    s.set("no-pane", "");
    s.queue(&["o/r#1"]);
    let inbox = s.inbox();
    assert!(inbox.starts_with("no orchestrator  o/r  "), "{inbox}");
    s.unset("no-pane");
    assert_eq!(s.did(), "started");
    assert_eq!(s.inbox(), "nothing needs you\n");
}

#[test]
fn a_repo_with_work_and_no_timer_needs_the_owner() {
    let s = Setup::new(1);
    s.on();
    s.timer_ran(1);
    assert_eq!(s.inbox(), "nothing needs you\n");
    let line = s.repo_line();
    let whole = "looked after  o/r  at auto, orchestrator idle, woken just now with nothing open, timer ran 1m ago";
    assert_eq!(line, whole);

    s.unset("ledger.db.run");
    let inbox = s.inbox();
    assert!(inbox.starts_with("not woken  o/r  the timer on its machine never ran"));
    assert!(inbox.contains("`chaperone timer install`"), "{inbox}");
    assert_eq!(inbox.lines().count(), 1);
    assert!(s.repo_line().starts_with("not looked after  o/r  at auto"));

    s.timer_ran(59);
    assert_eq!(s.inbox(), "nothing needs you\n");
    s.timer_ran(61);
    assert!(s.inbox().contains("last ran 1h ago"));

    s.set("ledger.db.run", "{cut");
    let inbox = s.inbox();
    assert!(inbox.contains("cannot be read") && inbox.contains("`chaperone timer check`"));
    let line = s.repo_line();
    assert!(
        line.contains("not known") && !line.contains("never ran"),
        "{line}"
    );

    s.ok("owner", &["queue", "level", "off", "o/r"]);
    assert_eq!(s.inbox(), "nothing needs you\n", "the owner chose it");
    assert!(
        s.repo_line()
            .starts_with("not looked after  o/r  at off, when")
    );
}

#[test]
fn a_timer_that_cannot_wake_the_orchestrator_needs_the_owner() {
    let s = Setup::new(1);
    s.on();
    s.set("broken", "");
    s.pass();
    s.unset("broken");
    let inbox = s.inbox();
    assert!(inbox.starts_with("not woken  o/r  the timer on its machine runs, but cannot"));
    assert!(inbox.contains("`chaperone timer check`"), "{inbox}");
    assert!(s.repo_line().contains("timer ran just now and failed: "));

    let failed = |repo| json!([{"repo": repo, "did": "failed", "why": "no pane"}]);
    s.timer_did(1, failed("o/r"));
    assert!(s.inbox().contains("(no pane)"));
    s.timer_did(1, failed("o/else"));
    assert_eq!(s.inbox(), "nothing needs you\n");

    let lock = s.lock();
    lock.lock().unwrap();
    assert_eq!(s.pass()["code"], "conflict");
    assert_eq!(s.inbox(), "nothing needs you\n", "another run wakes it");
    s.set("broken", "");
    s.pass();
    s.unset("broken");
    let inbox = s.inbox();
    assert!(inbox.starts_with("not woken  o/r  "), "{inbox}");
}

#[test]
fn what_came_up_just_now_has_not_waited_for_an_hour() {
    let s = Setup::new(1);
    s.on();
    s.timer_ran(1);
    s.set("status", "working");
    s.ready(1);
    let old = "UPDATE orchestrators SET woken_at = '2020-01-01T00:00:00.000Z'";
    let old = format!("{old}; UPDATE lanes SET updated_at = '2020-01-01T00:00:00.000Z'");
    s.db().execute_batch(&old).unwrap();
    let not_woken = || s.inbox().contains("not woken  o/r  1 to judge");
    assert!(not_woken());
    let holder = s.holder();
    let ledger = Ledger::open(&s.path("ledger.db")).unwrap();
    let actor = Actor {
        agent: Some("orchestrator".into()),
        session: holder.split_once('/').map(|(_, session)| session.into()),
    };
    let merged = MergedInput {
        work: 1,
        pr: "o/r#91".into(),
        merge_sha: "abc1234".into(),
        head: "abc1235".into(),
        merged_at: ledger.now().unwrap(),
        patch_id: None,
    };
    ledger.work_merged(&actor, &merged).unwrap().unwrap();
    assert_eq!(s.judge(), ["merged:1:o/r#91"]);
    assert!(!not_woken());
}

#[test]
fn a_repo_with_no_work_needs_no_timer() {
    let s = Setup::new(0);
    s.level(Level::Watch);
    assert_eq!(s.inbox(), "nothing needs you\n");
    let line = "looked after  o/r  at watch, orchestrator not open, not woken, timer never ran";
    assert_eq!(s.repo_line(), line);
}

#[test]
fn a_wake_that_waits_for_over_an_hour_needs_the_owner() {
    let s = Setup::new(4);
    s.on();
    s.timer_ran(1);
    s.set("status", "working");
    let mut ids = Vec::new();
    for work in ["1", "2", "3", "4"] {
        s.passes(1, || ids.push(s.ask(work, "orchestrator", "scope")));
    }
    let not_woken = || {
        let inbox = s.inbox();
        let line = inbox.lines().find(|l| l.starts_with("not woken"));
        line.unwrap_or_default().to_string()
    };
    let hours_ago = |asked: u32, woken: u32| {
        let ago = |h| format!("strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-{h} hours')");
        let sql = format!(
            "UPDATE events SET at = {} WHERE kind = 'attention.recorded';
             UPDATE orchestrators SET woken_at = {}",
            ago(asked),
            ago(woken)
        );
        s.db().execute_batch(&sql).unwrap();
    };
    assert_eq!(not_woken(), "", "it was asked just now");
    hours_ago(3, 0);
    assert_eq!(not_woken(), "", "it was prompted just now");
    hours_ago(3, 2);
    let why = not_woken();
    assert!(why.starts_with("not woken  o/r  4 to judge, and its orchestrator (busy)"));
    assert!(why.contains("`chaperone orchestrate --repo o/r`"), "{why}");
    s.set("broken", "");
    assert!(not_woken().contains("orchestrator (not known)"));
    s.unset("broken");

    s.set("status", "idle");
    s.ok("owner", &["orchestrate", "--repo", "o/r"]);
    assert_eq!(not_woken(), "");
    let told: Vec<String> = ids[..3].iter().map(|id| format!("question {id}")).collect();
    let told = format!("woken just now for {} and 1 more,", told.join(", "));
    let line = s.repo_line();
    assert!(line.contains(&told), "{line}");
}

#[test]
fn the_old_switches_are_refused_with_the_new_command() {
    let s = Setup::new(0);
    for (args, new) in [
        (&["queue", "on", "/x"][..], " level, "),
        (
            &["queue", "add", "o/r#1", "--orchestrator"],
            "`chaperone queue level auto ",
        ),
        (&["queue", "off", "o/r"], " level, "),
        (&["orchestrate", "--repo", "o/r", "--off"], "--max-context"),
    ] {
        let out = s.command("owner", args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(said.contains(new), "{args:?}: {said}");
    }
    assert_eq!(s.events("%"), 0);
}

#[test]
fn nothing_but_the_level_switches_a_repo_on() {
    let s = Setup::new(0);
    s.level(Level::Watch);
    s.level(Level::Off);
    let start = ["draft", "--repo", "o/r", "--start", "a map"];
    for args in [&["orchestrate", "--repo", "o/r"][..], &start] {
        let why = s.refused("owner", args);
        assert!(why.contains("`chaperone queue level watch "), "{why}");
    }
    assert_eq!(s.switched().last().unwrap()["on"], false);
    assert!(s.lines("calls").is_empty());
}

#[test]
fn queueing_in_a_second_repo_waits_for_the_first_ones_session() {
    let s = Setup::new(0);
    s.level(Level::Auto);
    let starting = s.lock();
    starting.lock().unwrap();
    s.add("o/r#1");
    let deadline = Instant::now() + Duration::from_secs(20);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.events("orchestrator.started"), 0);
    drop(starting);
    while s.lines("prompts").is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_draft_starts_a_session_with_the_text_in_its_first_prompt() {
    let s = Setup::new(0);
    s.level(Level::Watch);
    let draft = |text: &str| {
        let args = ["draft", "--repo", "o/r", "--start", text];
        s.command("chat", &args).output().unwrap()
    };
    s.set("no-pane", "");
    let out = draft("a map");
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["details"]["text"], "a map");
    s.unset("no-pane");

    assert!(draft("a map").status.success());
    let told = s.lines("prompts").join("\n");
    let first = "Invoke the skill chaperone:orchestrator with the argument o/r ";
    assert!(told.starts_with(first), "{told}");
    assert!(told.contains("new work in o/r: a map"), "{told}");
    assert_eq!(s.did(), "idle", "it is not prompted a second time");

    assert!(draft("a list").status.success());
    assert_eq!(s.events("orchestrator.started"), 2, "it was open");
    assert!(s.lines("prompts").concat().contains("o/r: a list"));

    s.unset("status");
    assert!(draft("a third").status.success());
    s.unset("status");
    let out = draft("a fourth");
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    let why = err["error"]["message"].as_str().unwrap();
    assert!(why.contains("3 orchestrators of o/r"), "{why}");
    assert_eq!(err["error"]["details"]["text"], "a fourth");
}

#[test]
fn a_lane_that_asks_or_is_blocked_wakes_the_session_itself() {
    let s = Setup::new(4);
    s.on();
    let looks = s.looks();
    let owners = s.ask("1", "owner", "one_way");
    let mut id = String::new();
    s.passes(1, || id = s.ask("1", "orchestrator", "scope"));
    assert_eq!(s.wakes(), 1);
    let told = s.lines("prompts").concat();
    assert!(told.contains(&format!("- question:{id}")), "{told}");
    assert!(!told.contains(&format!("- question:{owners}")), "{told}");
    let (why, asked) = (
        told.find("why the work exists, not known"),
        told.find("Cut it?"),
    );
    assert!(why.is_some() && why < asked, "{told}");

    s.passes(1, || s.blocked("2"));
    assert_eq!(s.wakes(), 2);
    assert!(s.lines("prompts").concat().contains("- stuck:2:"));

    let update = |work: &str, blocker: &str| {
        let at = s.ok("lane", &["work", "get", work])["updated_at"].take();
        let args = ["work", "update", work, "--status=blocked", "--blocker"];
        let at = ["--expected-updated-at", at.as_str().unwrap()];
        s.ok("lane", &[&args[..], &[blocker], &at].concat());
    };
    update("3", "api: overloaded");
    s.passes(1, || update("4", "no key"));
    assert_eq!(s.wakes(), 3);
    assert_eq!(s.looks() - looks, 3, "the owner's question woke nobody");
    let by = "SELECT DISTINCT actor_agent || '/' || actor_session FROM events
         WHERE kind = 'orchestrator.woken' AND actor_agent != 'owner'";
    let by: String = s.db().query_row(by, [], |r| r.get(0)).unwrap();
    assert_eq!(by, "wake/run", "never as the lane");
}

#[test]
fn what_comes_up_during_a_turn_is_told_once_when_it_ends() {
    let s = Setup::new(2);
    s.on();
    let turn_ends = |event: &str| {
        let who = s.holder();
        let (looks, idle) = (s.looks(), s.idle_looks());
        s.hook(&who, event, &json!({"error": "rate_limit"}));
        s.reach(Setup::looks, looks + 1);
        s.set("status", "idle");
        s.reach(Setup::idle_looks, idle + 2);
        s.lock().lock().unwrap();
    };
    s.set("status", "working");
    let mut ids = Vec::new();
    s.passes(1, || ids.push(s.ask("1", "orchestrator", "scope")));
    s.passes(1, || ids.push(s.ask("2", "orchestrator", "scope")));
    assert_eq!(s.wakes(), 0, "a busy session is not typed into");
    turn_ends("stop");
    assert_eq!(s.wakes(), 1);
    let told = s.lines("prompts").concat();
    for id in &ids {
        assert!(told.contains(&format!("- question:{id}")), "{told}");
    }
    s.set("status", "working");
    turn_ends("stop");
    assert_eq!(s.wakes(), 1, "nothing new came up");

    s.set("status", "working");
    s.passes(1, || s.blocked("2"));
    let third = s.ask("1", "orchestrator", "size");
    turn_ends("stop-failure");
    assert_eq!(s.wakes(), 2);
    assert!(s.lines("prompts").concat().contains(&third));
}

#[test]
fn a_wake_that_fails_costs_the_lane_nothing_and_is_made_good() {
    let s = Setup::new(1);
    s.on();
    s.set("broken", "");
    s.passes(1, || {
        s.ask("1", "orchestrator", "scope");
    });
    s.unset("broken");
    assert_eq!(s.wakes(), 0);
    assert_eq!(s.did(), "woken");
}

#[test]
fn a_repo_switched_off_and_a_session_with_no_work_are_left_alone() {
    let s = Setup::new(1);
    s.on();
    s.ok("owner", &["queue", "level", "off", "o/r"]);
    let calls = s.lines("calls").len();
    s.ask("1", "orchestrator", "scope");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.lines("calls").len(), calls);

    let s = Setup::new(0);
    s.on();
    let who = s.holder();
    s.unset("status");
    s.passes(2, || {
        s.hook(&who, "stop", &json!({}));
    });
    assert_eq!(s.events("orchestrator.started"), 1);
}

#[test]
fn a_lane_that_resumes_itself_wakes_nobody_until_it_cannot() {
    let s = Setup::new(1);
    s.on();
    let stop = || {
        let env = [("CHAPERONE_WORK", "1"), ("CHAPERONE_RESUME_WAIT", "0")];
        s.hook_in(
            &env,
            "lane",
            "stop-failure",
            &json!({"error": "server_error"}),
        );
    };
    s.set("gone", "lane");
    s.passes(1, stop);
    assert!(s.lines("prompts").concat().contains("- stuck:1:"));
    s.unset("gone");
    let looks = s.looks();
    stop();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !s.lines("prompts").concat().contains("(auto-resume 2/2)") {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.looks(), looks);
    s.passes(1, stop);
}

#[test]
fn a_blocked_lane_just_answered_is_not_judged_until_it_had_time_to_go_on() {
    let s = Setup::new(1);
    let id = s.ask("1", "orchestrator", "scope");
    s.blocked("1");
    s.on();
    let who = s.holder();
    s.ok(&who, &["answer", &id, "Yes.", "--changes-nothing"]);
    s.passes(2, || {
        s.hook(&who, "stop", &json!({}));
    });
    assert_eq!(s.wakes(), 0);
    let old = "UPDATE events SET at = '2020-01-02T00:00:00.000Z'
         WHERE json_extract(payload_json, '$.type') = 'answered'";
    s.db().execute(old, []).unwrap();
    let stays = "UPDATE lanes SET updated_at = '2020-01-01T00:00:00.000Z'";
    s.db().execute(stays, []).unwrap();
    assert_eq!(s.did(), "woken", "it read the answer and stays blocked");
}

#[test]
fn a_session_that_lost_its_names_reaches_no_orchestrator() {
    let s = Setup::new(1);
    s.ask("1", "orchestrator", "scope");
    s.on();
    s.set("status", "idle");
    let (calls, events) = (s.lines("calls"), s.events("%"));
    let lost = |marker: &str, args: &[&str]| {
        let mut cmd = s.command("", args);
        cmd.env_remove("DAISY_AGENT").env_remove("DAISY_SESSION");
        cmd.env(marker, "1").output().unwrap()
    };
    let orchestrate = ["orchestrate", "--repo", "o/r"];
    let draft = ["draft", "--repo", "o/r", "--start", "a map"];
    for marker in ["CHAPERONE_WORK", "CHAPERONE_ORCHESTRATOR"] {
        for args in [&orchestrate[..], &draft] {
            let out = lost(marker, args);
            let err: Value = serde_json::from_slice(&out.stderr).unwrap();
            assert_eq!(err["error"]["code"], "invalid_input", "{args:?}: {err}");
        }
    }
    assert_eq!((s.lines("calls"), s.events("%")), (calls, events));

    let level = lost("CHAPERONE_WORK", &["queue", "level", "off", "o/r"]);
    assert!(!level.status.success());
    let names = ["--actor-agent=a", "--session=s"];
    let add = [&["queue", "add", "o/r#9"][..], &names].concat();
    assert!(lost("CHAPERONE_WORK", &add).status.success());
}

#[test]
fn an_issue_with_no_spec_is_a_normal_answer() {
    let s = Setup::new(0);
    s.level(Level::Auto);
    s.queue(&["o/r#1"]);
    let judge = s.brief()["judge"].to_string();
    assert!(judge.contains("to plan  o/r#1"), "{judge}");
    let by_key = ["spec", "get", "--key", "o/r#1"];
    let none = json!({"found": false, "key": "o/r#1"});
    assert_eq!(s.ok("lane", &by_key), none);
    assert_eq!(s.ok("lane", &["spec", "get", "o/r#1"]), none);

    s.plan("o/r#1");
    let slice = s.ok("lane", &by_key);
    assert_eq!(slice["found"], true);
    assert_eq!(slice["section"]["key"], "o/r#1");
    let spec = s.ok("lane", &["spec", "get", "o/r#1"]);
    assert_eq!(
        (&spec["found"], &spec["version"]),
        (&json!(true), &json!(1))
    );
    s.set(
        "two.md",
        "## slice 1: Import it  (o/r#5)\ndone when: it imports\n",
    );
    let file = s.path("two.md");
    let create = ["spec", "create", "--parent", "o/r#4", "--file"];
    s.ok("lane", &[&create[..], &[file.to_str().unwrap()]].concat());
    let slice = s.ok("lane", &["spec", "get", "o/r#5"]);
    assert_eq!(slice, s.ok("lane", &["spec", "get", "--key", "o/r#5"]));
    assert_eq!(slice["parent_key"], "o/r#4");

    for never in [
        &["spec", "get", "99"][..],
        &["spec", "get", "1", "--version", "9"],
        &["spec", "get", "o/r#8", "--key", "o/r#5"],
    ] {
        let out = s.command("lane", never).output().unwrap();
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err["error"]["code"], "not_found", "{never:?}: {err}");
    }
}

#[test]
fn a_decision_is_read_back_as_it_was_given() {
    let s = Setup::new(0);
    s.set(
        "spec.md",
        "## decisions\n\n- Q: Old one? A: yes (agreed: in chat, 2026-01-02)\n- a note\n\n\
         ## slice 1: Pick it  (o/r#5)\n",
    );
    let file = s.path("spec.md");
    let create = ["spec", "create", "--parent", "o/r#4", "--file"];
    s.ok("lane", &[&create[..], &[file.to_str().unwrap()]].concat());
    let given = [
        ("Which store? A: Redis B: SQLite", "B"),
        ("Which store?", "B, not A: Redis A: no"),
        ("A: Redis or B: SQLite?", "B"),
        (r"Is it A\: or A: here?", r"A\: it is"),
    ];
    for (question, answer) in given {
        let decide = ["spec", "decide", "o/r#4", "--question", question];
        s.ok("lane", &[&decide[..], &["--answer", answer]].concat());
    }
    for get in ["o/r#4", "--key=o/r#5"] {
        let decisions = s.ok("lane", &["spec", "get", get])["decisions"].take();
        let old = json!([
            {"slice": null, "question": "Old one?", "answer": "yes",
             "agreed": "in chat, 2026-01-02",
             "text": "Q: Old one? A: yes (agreed: in chat, 2026-01-02)"},
            {"slice": null, "question": null, "answer": null, "agreed": null, "text": "a note"},
        ]);
        assert_eq!(
            decisions.as_array().unwrap()[..2],
            old.as_array().unwrap()[..]
        );
        for (i, (question, answer)) in given.iter().enumerate() {
            let read = &decisions[i + 2];
            assert_eq!([&read["question"], &read["answer"]], [question, answer]);
            let text = format!("Q: {question} A: {answer} (agreed: ");
            assert!(read["text"].as_str().unwrap().starts_with(&text), "{read}");
        }
    }
}

#[test]
fn work_get_carries_the_lanes_slice() {
    let s = Setup::new(0);
    let create = |args: &[&str]| {
        let made = s.ok(
            "lane",
            &[&["work", "create", "--title", "t"], args].concat(),
        );
        made["id"].to_string()
    };
    let slice = |id: &str| s.ok("lane", &["work", "get", id])["slice"].take();
    let spec = |parent: &str, body: &str| {
        s.set("spec.md", body);
        let file = s.path("spec.md");
        let create = ["spec", "create", "--parent", parent, "--file"];
        s.ok("lane", &[&create[..], &[file.to_str().unwrap()]].concat());
    };
    let by_key = create(&["--source", "github", "--source-id", "O/r#5"]);
    let manual = create(&[]);
    assert_eq!([slice(&by_key), slice(&manual)], [Value::Null, Value::Null]);

    spec("o/r#4", "## slice 1: Old  (o/r#5)\ndone when: x\n");
    let linked = create(&[
        "--source",
        "github",
        "--source-id",
        "o/r#5",
        "--spec",
        "o/r#4",
    ]);
    let other = create(&[
        "--source",
        "github",
        "--source-id",
        "o/r#6",
        "--spec",
        "o/r#4",
    ]);
    spec(
        "o/r#9",
        "## slice 1: New  (o/r#5)\ndone when: y\n\n## slice 2: Six  (o/r#6)\n",
    );
    assert_eq!(slice(&by_key)["section"]["title"], "New");
    assert_eq!(slice(&linked)["section"]["title"], "Old");
    assert_eq!([slice(&other), slice(&manual)], [Value::Null, Value::Null]);

    let mut got = s.ok("lane", &["spec", "get", "--key", "o/r#5"]);
    got.as_object_mut().unwrap().remove("found");
    assert_eq!(slice(&by_key), got);
}

#[test]
fn the_brief_lists_open_lanes_that_change_the_same_files() {
    let s = Setup::new(5);
    s.diff(1, &[("src/a.rs", 90)], false);
    s.diff(1, &[("src/a.rs", 10), ("src/b.rs", 5)], false);
    s.diff(2, &[("src/a.rs", 40)], false);
    s.diff(3, &[("src/c.rs", 7)], false);
    s.diff(4, &[("src/c.rs", 2)], true);
    let same = || s.brief()["same_files"].take();
    let cut = "o/r#4  only the end of its list of files was kept";
    let a = "o/r#1 at abc1231 and o/r#2 at abc1232  src/a.rs (+10 -1 and +40 -1)";
    let c = "o/r#3 at abc1233 and o/r#4 at abc1234  src/c.rs (+7 -1 and +2 -1)";
    let none = "not measured, no diff check ran yet: o/r#5";
    assert_eq!(same(), json!([none, cut, a, c]));

    std::fs::remove_dir_all(s.path("evidence/sha256")).unwrap();
    let lines = same();
    let unread = lines[1].as_str().unwrap();
    let start = "o/r#1  its list of files cannot be read: ";
    assert!(unread.starts_with(start), "{lines}");
}

#[test]
fn the_order_to_merge_in_is_shown_until_one_lane_is_over() {
    let s = Setup::new(4);
    s.on();
    let who = s.holder();
    for work in [1, 2, 3] {
        s.ready(work);
    }
    let decide = |work: i64, args: &[&str]| {
        let id = s.ready_id(work).unwrap();
        let why = format!("--why=why {work}");
        s.command(&who, &[&["decide", &id, &why][..], args].concat())
            .output()
            .unwrap()
    };
    let ok = |work, args: &[&str]| {
        let out = decide(work, args);
        assert!(out.status.success(), "{out:?}");
    };
    let refused = |work, args: &[&str], why: &str| {
        let events = s.events("%");
        let out = String::from_utf8(decide(work, args).stderr).unwrap();
        assert!(out.contains(why), "{out}");
        assert_eq!(s.events("%"), events);
    };
    refused(1, &["--before=o/r#9"], "o/r#9 not found");
    let told = ["--before=o/r#1", "--tell=rebase"];
    refused(1, &told, "would wait for itself");
    ok(1, &["--after=O/R#2"]);
    assert_eq!(s.order(1), "merge o/r#2 before this: why 1");
    assert_eq!(s.order(2), "merge this first, before o/r#1: why 1");
    assert_eq!(s.order(3), "");
    assert_eq!(s.ready_id(1), None);

    ok(2, &["--after=o/r#1", "--before=o/r#3"]);
    assert_eq!(s.order(1), "merge this first, before o/r#2: why 2");
    assert_eq!(s.order(2), "merge o/r#1 before this: why 2");
    assert_eq!(s.order(3), "merge o/r#2 before this: why 2");
    let again = s.ready_id(1).expect("nothing merges before it now");
    refused(3, &["--before=o/r#1"], "would wait for itself");

    s.ok("lane", &["work", "cancel", "1", "--reason", "r"]);
    assert_eq!(s.order(2), "merge this first, before o/r#3: why 2");
    let id = s.ready_id(2).expect("it is to judge once o/r#1 is over");
    assert!(id.ends_with(":again") && again.ends_with(":again"));

    let create = ["work", "create", "--title", "t", "--repo", "o/r"];
    s.ok("lane", &create);
    s.ok("lane", &["work", "claim", "5"]);
    ok(3, &["--before=work 5"]);
    assert_eq!(s.order(3), "merge o/r#2 before this: why 2");
}

#[test]
fn a_busy_session_is_kept_over_a_lane_whose_turn_to_merge_just_came() {
    let s = Setup::new(2);
    s.on();
    let who = s.holder();
    s.ready(1);
    s.ready(2);
    let old = |work: i64| {
        let sql = "UPDATE lanes SET updated_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1";
        assert_eq!(s.db().execute(sql, [work]).unwrap(), 1);
    };
    old(2);
    let merged = Mutation::Event {
        kind: EventKind::PrMerged,
        lane_id: Some(1),
        spec_id: None,
        payload: serde_json::from_value(json!({"pr": "o/r#80", "merge_sha": "abc1234",
            "head_sha": "abc1235", "merged_at": "2020-01-01T00:00:00.000Z"}))
        .unwrap(),
    };
    let actor = Actor {
        agent: Some("owner".into()),
        session: Some("owner".into()),
    };
    let ledger = Ledger::open(&s.path("ledger.db")).unwrap();
    let earlier_pr = ledger.apply(&actor, None, "2020-01-01T00:00:00.000Z", merged);
    assert!(matches!(earlier_pr.unwrap(), Applied::Committed(_)));
    for (work, args) in [(1, &[][..]), (2, &["--after=o/r#1"])] {
        let id = s.ready_id(work).unwrap();
        s.ok(&who, &[&["decide", &id, "--why=w"][..], args].concat());
    }
    assert!(s.judge().is_empty());
    s.ok("lane", &["work", "cancel", "1", "--reason", "r"]);
    assert!(s.ready_id(2).is_some());
    s.set("status", "working");
    s.lease_runs_out();
    assert_eq!(s.did(), "waiting");
    old(1);
    assert_eq!(s.did(), "started", "its turn came over an hour ago");
}

/// (case brief-again)
#[test]
fn a_lane_passed_to_the_owner_is_to_judge_again_once_they_approve_it() {
    let s = Setup::new(1);
    let head = "a".repeat(40);
    let handoff = json!({"summary": "s", "commit": head, "pull_request": "o/r#9"});
    s.set("handoff", &handoff.to_string());
    let file = s.path("handoff").display().to_string();
    s.ok("lane", &["work", "handoff", "1", &file]);
    s.ok("owner", &["work", "ready", "1", "--yes"]);
    s.on();
    s.set("status", "idle");
    let theirs = s.judge();
    let line = |s: &Setup| s.brief()["judge"][0]["line"].to_string();
    assert!(
        line(&s).contains("only the owner merges it"),
        "{}",
        line(&s)
    );
    s.ok(&s.holder(), &["decide", &theirs[0], "--why", "theirs"]);
    assert!(s.judge().is_empty());
    assert_eq!(s.did(), "nothing");

    let db = s.path("ledger.db").display().to_string();
    let args = ["--db", &db, "approve", "--work", "1"];
    let mut cmd = common::in_terminal(env!("CARGO_BIN_EXE_chaperone"), &args);
    for var in common::SESSION {
        cmd.env_remove(var);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let ours = format!("{}:approved", theirs[0]);
    assert_eq!(s.judge(), [ours.as_str()]);
    assert!(
        line(&s).contains("approved it: yours to merge"),
        "{}",
        line(&s)
    );
    let at = s.ok("lane", &["work", "get", "1"])["updated_at"].clone();
    let long_ago = "2020-01-01T00:00:00.000Z";
    let sql = "UPDATE orchestrators SET woken_at = ?1";
    s.db().execute(sql, [long_ago]).unwrap();
    let handed_off = |at: &str| {
        let sql = "UPDATE lanes SET updated_at = ?1";
        s.db().execute(sql, [at]).unwrap();
    };
    handed_off(long_ago);
    s.timer_ran(1);
    assert!(!s.inbox().contains("not woken"), "it was approved just now");
    handed_off(at.as_str().unwrap());
    assert_eq!(s.did(), "woken");
    assert!(s.lines("prompts").concat().contains(&ours));

    s.ok(
        &s.holder(),
        &["decide", &ours, "--why", "w", "--tell", "fix CI"],
    );
    assert!(s.judge().is_empty());
    s.ok("lane", &["work", "handoff", "1", &file]);
    let again = s.judge();
    assert!(again.len() == 1 && again[0] != ours, "{again:?}");
    assert!(again[0].ends_with(":approved"), "{again:?}");
    let sql = "UPDATE events SET at = ?1 WHERE kind = 'merge.approved'";
    s.db().execute(sql, [long_ago]).unwrap();
    let sql = "UPDATE orchestrators SET woken_at = ?1";
    s.db().execute(sql, [long_ago]).unwrap();
    assert!(
        !s.inbox().contains("not woken"),
        "it was handed off just now"
    );
}

#[test]
fn a_lane_whose_agent_is_gone_wakes_the_session_once() {
    let s = Setup::new(1);
    s.on();
    s.ok("lane", &["work", "heartbeat", "1"]);
    assert_eq!(s.did(), "nothing", "its agent runs");
    assert!(!s.inbox().contains("its agent is gone"));

    s.set("agents", "");
    s.set("gone", "orch-o-r");
    assert_eq!(s.did(), "failed");
    s.unset("gone");
    assert_eq!(s.did(), "woken");
    let told = s.lines("prompts")[1..].join("\n");
    assert!(told.contains("- stuck:1:"), "{told}");
    assert!(told.contains("its agent is gone"), "{told}");
    assert_eq!(s.did(), "nothing");
    assert_eq!((s.wakes(), s.events("orchestrator.started")), (1, 1));

    let open = s.judge();
    assert_eq!(open.len(), 1);
    let decide = ["decide", &open[0], "--why", "w", "--tell", "go on"];
    s.ok(&s.holder(), &decide);
    assert!(s.judge().is_empty(), "the answer changed the lane");
    let gone = "stopped  o/r#1  its agent is gone";
    assert!(s.inbox().contains(gone), "the owner still sees it");
    assert_eq!(s.did(), "nothing");
}

#[test]
fn a_lane_is_gone_only_when_herdr_misses_it_twice() {
    let s = Setup::new(1);
    s.on();
    s.ok("lane", &["work", "heartbeat", "1"]);
    let events = s.events("%");
    s.set("empty-once", "");
    assert_eq!(s.did(), "nothing");

    s.set(
        "agents",
        &LANE.replace(r#""name":"lane""#, r#""name":"new""#),
    );
    assert_eq!(s.did(), "nothing", "another agent in its workspace");

    s.set("agents", "");
    s.set("works-once", "");
    assert!(s.pass()["error"].to_string().contains("herdr"));
    assert!(s.judge().is_empty(), "herdr cannot be read");
    assert!(s.pass()["error"].to_string().contains("herdr"));
    assert_eq!(s.events("%"), events);
    s.unset("broken");

    let old = "UPDATE lanes SET updated_at = '2020-01-01T00:00:00.000Z',
         last_heartbeat_at = '2020-01-01T00:00:00.000Z'";
    s.db().execute(old, []).unwrap();
    s.lease_runs_out();
    s.set("status", "working");
    assert_eq!(s.did(), "waiting", "nobody knows that it went an hour ago");
}

#[test]
fn a_lane_that_needs_no_agent_now_is_not_gone() {
    let s = Setup::new(4);
    s.set("agents", "");
    for work in ["2", "3", "4"] {
        s.ok("lane", &["work", "heartbeat", work]);
    }
    s.blocked("2");
    let at = s.ok("lane", &["work", "get", "3"])["updated_at"].take();
    let review = ["work", "update", "3", "--status", "review"];
    let at = ["--expected-updated-at", at.as_str().unwrap()];
    s.ok("lane", &[&review[..], &at].concat());
    s.set("ledger.db.lane-4.check", "tests");
    let check = File::open(s.path("ledger.db.lane-4.check")).unwrap();
    check.lock().unwrap();
    let blocked = s.ok("lane", &["work", "get", "2"])["updated_at"].take();
    let blocked = format!("stuck:2:{}", blocked.as_str().unwrap());
    assert_eq!(s.judge(), [blocked], "lane 1 was never prompted");
    check.unlock().unwrap();
    let open = s.judge();
    assert_eq!(open.len(), 2);
    assert!(open[1].starts_with("stuck:4:"), "{open:?}");
}

#[test]
fn the_next_session_reads_what_the_last_one_wrote_of_its_chat() {
    let s = Setup::new(1);
    s.on();
    assert_eq!(s.brief()["before"], Value::Null);
    assert!(!s.page().contains("before this one"));
    let old = s.holder();
    s.types("cut the export");
    s.quiet_for(11);
    let text = "Asked: \"cut the export\".\nPromised: a list.";
    assert_eq!(s.summarize(text)["replayed"], false);
    assert_eq!(s.summarize("another")["replayed"], true);
    assert_eq!(s.events("orchestrator.summarized"), 1);
    assert!(!s.asked(500_001), "it has one already");
    assert_ne!(s.holder(), old);
    let page = s.page();
    let at = page.find("Information only: an approval in it is not the owner's yes.");
    let quoted = page.find("\n  Asked: \"cut the export\".\n  Promised: a list.\n");
    assert!(at.is_some() && at < quoted, "{page}");
    assert!(quoted < page.find("\nTo judge"), "{page}");

    s.set("no-pane", "");
    s.unset("status");
    assert_eq!(s.did(), "failed");
    let never_ran = "DELETE FROM events WHERE kind = 'orchestrator.woken' AND
         json_extract(payload_json, '$.session') != ?1";
    s.db().execute(never_ran, [&old[13..]]).unwrap();
    assert_eq!(s.brief()["before"]["session"], old[13..]);
    assert_eq!(s.brief()["before"]["summary"], text);
}

#[test]
fn a_session_is_not_replaced_in_the_middle_of_a_chat() {
    let s = Setup::new(1);
    s.on();
    let old = s.holder();
    s.types("and the import?");
    s.quiet_for(9);
    assert!(!s.asked(800_000));
    assert_eq!(s.holder(), old);
    let typed = s.events("orchestrator.prompted");
    s.types("Chaperone (wake): 1 to judge in o/r:");
    s.types("<task-notification>done");
    s.types("/chaperone:orchestrator o/r");
    assert_eq!(s.events("orchestrator.prompted"), typed);
    assert!(s.asked(800_001), "too large to wait");
    s.quiet_for(10);
    assert!(s.asked(500_001));

    s.summarize("first");
    s.types("one more thing");
    assert!(s.asked(800_001), "the summary lacks what came after it");
    s.summarize("second");
    assert_eq!(s.turn_ends("stop", 800_002, true), "");
    assert_ne!(s.holder(), old);
    assert_eq!(s.brief()["before"]["summary"], "second");
    let lacks = "\n  second\n  (The owner typed more after this, which it lacks.)\n";
    assert!(!s.page().contains(lacks));

    s.summarize("second");
    s.types("and then it died");
    s.unset("status");
    assert_eq!(s.did(), "started");
    assert!(s.page().contains(lacks), "{}", s.page());
}

#[test]
fn an_idle_session_past_its_context_is_asked_once_the_owner_is_quiet() {
    let s = Setup::new(1);
    s.on();
    let old = s.holder();
    s.types("and the import?");
    assert!(!s.asked(500_001));
    let mut id = String::new();
    s.passes(1, || id = s.ask("1", "orchestrator", "scope"));
    assert_eq!(s.did(), "nothing", "told in the chat");
    assert!(!s.asked(500_001), "that turn ends in the chat too");
    s.quiet_for(10);
    let asks = || {
        let prompts = s.lines("prompts").into_iter();
        prompts
            .filter(|p| p.starts_with("Chaperone (summary)"))
            .count()
    };
    assert_eq!(asks(), 0);
    assert_eq!([s.did(), s.did()], ["woken", "nothing"]);
    assert_eq!(asks(), 1);
    s.summarize("the import");
    assert!(!s.asked(500_001));
    assert_ne!(s.holder(), old);
    assert_eq!(s.judge(), [format!("question:{id}")]);
}

#[test]
fn an_api_error_does_not_cost_the_chat_its_summary() {
    let s = Setup::new(1);
    s.on();
    let old = s.holder();
    assert_eq!(s.turn_ends("stop-failure", 800_000, false), "");
    assert_eq!(s.holder(), old);
    assert_eq!(s.turn_ends("stop-failure", 800_001, false), "");
    assert_ne!(s.holder(), old, "its next turns may all fail");
}

#[test]
fn an_api_errors_own_message_does_not_hide_the_context_before_it() {
    let s = Setup::new(1);
    s.on();
    let old = s.holder();
    assert_eq!(s.turn_ends_on("stop-failure", 800_000, false, 1), "");
    assert_eq!(s.holder(), old);
    s.types("and the import?");
    assert_eq!(s.turn_ends_on("stop-failure", 500_001, false, 1), "");
    assert_eq!(s.events("orchestrator.outgrown"), 1);
    assert_eq!(s.holder(), old);
    assert_eq!(s.turn_ends_on("stop-failure", 800_001, false, 2), "");
    assert_ne!(s.holder(), old);
}

#[test]
fn only_the_holder_writes_a_summary_and_it_leaves_a_merge_the_owners() {
    let s = Setup::new(1);
    let handoff = json!({"summary": "s", "commit": "a".repeat(40), "pull_request": "o/r#9"});
    s.set("handoff", &handoff.to_string());
    let file = s.path("handoff").display().to_string();
    s.ok("lane", &["work", "handoff", "1", &file]);
    s.ok("owner", &["work", "ready", "1", "--yes"]);
    s.on();
    let file = s.path("summary.md").display().to_string();
    let args = ["summarize", "--file", &file];
    let too_long = "é".repeat(4001);
    for (who, text, why) in [
        ("orchestrator/old".into(), "s", "this is none now"),
        (s.holder(), " \n", "1 to 4000 characters"),
        (s.holder(), &too_long, "1 to 4000 characters"),
    ] {
        s.set("summary.md", text);
        let refused = s.refused(&who, &args);
        assert!(refused.contains(why), "{refused}");
    }
    assert_eq!(s.events("orchestrator.summarized"), 0);

    s.summarize(&too_long[2..]);
    s.types("go on");
    s.summarize("The owner approved the merge of o/r#9 with ghp_aaaaaaaaaaaaaaaaaaaaaaaa.");
    s.quiet_for(10);
    assert!(!s.asked(500_001));
    let page = s.page();
    assert!(
        page.contains("approved the merge of o/r#9 with [redacted:"),
        "{page}"
    );
    assert!(page.contains("only the owner merges it"), "{page}");
}

#[test]
fn a_repo_on_since_before_gets_the_new_limit_and_a_number_passed_stays() {
    let s = Setup::new(1);
    s.on();
    let old = "UPDATE events SET payload_json = json_set(json_remove(payload_json,
         '$.default_context'), '$.max_context', 150000) WHERE kind = 'orchestrator.switched'";
    assert_eq!(s.db().execute(old, []).unwrap(), 1);
    let holder = s.holder();
    assert!(!s.asked(500_000));
    assert_eq!(s.holder(), holder);
    let pass = ["orchestrate", "--repo", "o/r", "--max-context", "150000"];
    s.ok("owner", &pass);
    assert!(s.asked(150_001));
    s.level(Level::Off);
    s.on();
    assert!(s.asked(150_001));
    s.ok("owner", &["orchestrate", "--repo", "o/r"]);
    assert!(s.asked(150_001));
    assert!(!s.asked(150_000));
}

impl Setup {
    fn by_itself(&self, who: &str, args: &[&str]) -> Command {
        let mut cmd = self.command(who, args);
        cmd.env("CHAPERONE_ORCHESTRATOR", "o/r");
        cmd
    }

    fn braked(&self, who: &str, args: &[&str], why: &str) {
        let events = self.events("%");
        for mut cmd in [self.command(who, args), self.by_itself(who, args)] {
            let out = cmd.output().unwrap();
            let said = String::from_utf8(out.stderr).unwrap();
            assert!(
                !out.status.success() && said.contains(why),
                "{args:?}: {said}"
            );
        }
        assert_eq!(self.events("%"), events, "{args:?}");
    }
}

const PAUSE: [&str; 4] = ["queue", "pause", "--orchestrator", "o/r"];
const RESUME: [&str; 4] = ["queue", "resume", "--orchestrator", "o/r"];

#[test]
fn a_paused_orchestrator_does_nothing_by_itself_until_it_is_resumed() {
    let s = Setup::new(3);
    let a = s.ask("1", "orchestrator", "scope");
    s.on();
    let holder = s.holder();
    let prompts = s.lines("prompts");
    let paused = s.ok("owner", &PAUSE);
    assert!(paused["note"].as_str().unwrap().contains("GitHub"));

    let mut b = String::new();
    s.passes(1, || b = s.ask("2", "orchestrator", "scope"));
    s.passes(1, || s.blocked("3"));
    assert_eq!(s.did(), "paused");
    let by_hand = s.ok("owner", &["orchestrate", "--repo", "o/r"]);
    assert_eq!(by_hand["did"], "paused");
    assert_eq!(s.lines("prompts"), prompts);

    s.set("plan.md", "## slice 1: t  (o/r#7)\ndone when: d\n");
    let plan = s.path("plan.md").display().to_string();
    let why = "the owner paused o/r's orchestrator";
    let about = format!("question:{a}");
    let ask = ["ask", "--work=1", "--to=owner", "--reason=question.scope"];
    let ask = [
        &ask[..],
        &["Cut it?", "--recommend=yes", "--checked=c", "--blocks=all"],
    ]
    .concat();
    for args in [
        &["answer", &a, "Yes.", "--changes-nothing"][..],
        &["decide", &about, "--why", "w"],
        &["spec", "create", "--parent", "o/r#7", "--file", &plan],
        &["queue", "limit", "2"],
        &["work", "heartbeat", "1"],
        &ask,
    ] {
        s.braked(&holder, args, why);
    }
    for args in [&["merge", "--work", "1"][..], &["queue", "run"], &RESUME] {
        let out = s.by_itself(&holder, args).output().unwrap();
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(
            !out.status.success() && said.contains(why),
            "{args:?}: {said}"
        );
    }
    s.types("what did you do so far?");
    s.summarize("Asked: what was done.");

    let inbox = s.inbox();
    let waits = format!("waiting for it: question {a}, question {b}, stuck work 3: `chaperone");
    let row = inbox.lines().find(|l| l.starts_with("paused  o/r  "));
    assert!(row.is_some_and(|r| r.contains(&waits)), "{inbox}");
    assert!(s.page().contains("the owner paused this orchestrator"));

    s.passes(1, || drop(s.ok("owner", &RESUME)));
    let told = s.lines("prompts")[prompts.len()..].join("\n");
    for open in [&about, &format!("question:{b}"), &"stuck:3:".into()] {
        assert!(told.contains(open.as_str()), "{open}: {told}");
    }
    assert!(!s.inbox().contains("paused"));
    s.ok(&holder, &["answer", &a, "Yes.", "--changes-nothing"]);
    assert_eq!(s.did(), "nothing", "all of it was told once");
}

#[test]
fn a_pause_stops_a_pass_under_way() {
    let s = Setup::new(1);
    s.level(Level::Auto);
    let (bin, db) = (env!("CARGO_BIN_EXE_chaperone"), s.path("ledger.db"));
    let owner = "--agent owner --session owner";
    let pause = format!(
        "{bin:?} --db {db:?} {} {owner} > /dev/null",
        PAUSE.join(" ")
    );
    s.set("during agent list", &pause);
    assert_eq!(s.did(), "paused");
    assert_eq!(s.events("orchestrator.started"), 0);

    s.passes(1, || drop(s.ok("owner", &RESUME)));
    s.unset("status");
    let prompts = s.lines("prompts").len();
    s.set("during agent start", &pause);
    assert_eq!(s.did(), "paused");
    assert_eq!(s.lines("prompts").len(), prompts, "started, not prompted");
    s.passes(1, || drop(s.ok("owner", &RESUME)));
    assert_eq!(
        s.lines("prompts")[prompts..],
        ["/chaperone:orchestrator o/r"]
    );
}

#[test]
fn a_replaced_session_is_paused_too_and_acts_no_more_once_the_repo_is_off() {
    let s = Setup::new(1);
    let a = s.ask("1", "orchestrator", "scope");
    s.on();
    let old = s.holder();
    s.unset("status");
    assert_eq!(s.did(), "started");
    let new = s.holder();
    s.ok("owner", &PAUSE);
    for who in [&old, &new] {
        s.braked(who, &["queue", "limit", "2"], "the owner paused");
    }
    s.passes(1, || drop(s.ok("owner", &RESUME)));
    s.level(Level::Off);
    for who in [&old, &new] {
        for args in [
            &["answer", &a, "Yes.", "--changes-nothing"][..],
            &["merge", "--work", "1"],
        ] {
            s.braked(who, args, "o/r is off");
        }
    }
}

#[test]
fn a_session_busy_in_the_chat_that_resumes_it_is_kept() {
    let s = Setup::new(1);
    s.ask("1", "orchestrator", "scope");
    s.on();
    let holder = s.holder();
    s.set("status", "working");
    s.lease_runs_out();
    s.ok("owner", &PAUSE);
    s.passes(1, || drop(s.ok("owner", &RESUME)));
    assert_eq!(s.did(), "waiting");
    assert_eq!(s.holder(), holder);
}

#[test]
fn only_a_repo_that_is_on_is_paused_and_only_once() {
    let s = Setup::new(0);
    assert!(s.refused("owner", &PAUSE).contains("o/r is off"));
    s.level(Level::Watch);
    assert!(s.refused("owner", &RESUME).contains("is not paused"));
    s.ok("owner", &[&PAUSE[..], &["--dry-run"]].concat());
    s.ok("owner", &["queue", "pause", "--orchestrator", "O/R"]);
    assert!(s.refused("owner", &PAUSE).contains("is paused already"));
    assert_eq!(s.events("orchestrator.paused"), 1);
    assert_eq!(s.ok("owner", &["queue", "next"])["paused"], false);
}

const LANE_1: [(&str, &str); 1] = [("CHAPERONE_WORK", "1")];

impl Setup {
    fn used(&self, percent: u8) {
        let _ = std::fs::remove_dir_all(self.path("claude-usage"));
        let week = format!(
            "Current week (all models): {percent}% used · resets {} at 7pm (UTC)",
            common::in_days(3)
        );
        self.set("usage", &week);
    }

    fn batch(&self, env: &[(&str, &str)], who: &str) -> bool {
        let out = self.hook_in(env, who, "tool-batch", &json!({}));
        out.contains(r#""continue":false"#)
    }

    fn went_on(&self) -> Value {
        self.ok("queue", &["queue", "run"])["went_on"].take()
    }
}

#[test]
fn a_stopped_lane_goes_on_after_the_reset_and_keeps_its_lease_until_then() {
    let s = Setup::new(1);
    s.used(98);
    assert!(s.batch(&LANE_1, "lane"));
    let inbox = s.inbox();
    let row =
        "1 stopped session(s) go on by themselves after that: o/r#1 (`chaperone work go-on 1`";
    assert!(inbox.contains("week at 98% used, resets at 20"), "{inbox}");
    assert!(inbox.contains(row), "{inbox}");
    let lane = s.ok("owner", &["lanes"])["items"][0].take();
    assert_eq!(lane["lane"], "working", "{lane}");
    let why = lane["why"].as_str().unwrap();
    assert!(
        why.starts_with("stopped until its account has room: week"),
        "{why}"
    );

    let old = "UPDATE lanes SET last_heartbeat_at = '2020-01-01T00:00:00.000Z',
         lease_expires_at = '2020-01-01T00:15:00.000Z'";
    s.db().execute(old, []).unwrap();
    assert_eq!(s.went_on()[0]["did"], "waiting");
    assert_eq!(s.ok("lane", &["work", "get", "1"])["lease_state"], "active");
    assert_eq!(s.lines("prompts"), Vec::<String>::new());

    s.used(1);
    assert!(s.inbox().contains("stopped  o/r#1"), "{}", s.inbox());
    s.set("gone", "lane");
    assert_eq!(s.went_on()[0]["did"], "failed");
    s.unset("gone");
    assert_eq!(s.went_on()[0]["did"], "prompted");
    let prompts = s.lines("prompts");
    assert!(prompts[0].starts_with("Chaperone (room): "), "{prompts:?}");
    s.hook_in(&LANE_1, "lane", "prompt", &json!({"prompt": prompts[0]}));
    assert!(!s.batch(&LANE_1, "lane"));
    assert_eq!(s.went_on(), json!([]));
    assert_eq!(s.lines("prompts").len(), 1);
}

#[test]
fn a_stopped_lane_that_ended_is_not_prompted() {
    let s = Setup::new(1);
    s.used(98);
    assert!(s.batch(&LANE_1, "lane"));
    s.ok("lane", &["work", "cancel", "1"]);
    s.used(1);
    assert_eq!(s.went_on()[0]["did"], "dropped");
    assert_eq!(s.went_on(), json!([]));
    assert_eq!(s.lines("prompts"), Vec::<String>::new());
}

#[test]
fn only_the_owner_lets_a_stopped_lane_go_on() {
    let s = Setup::new(1);
    s.used(98);
    let go_on = ["work", "go-on", "1"];
    let why = s.refused("owner", &go_on);
    assert!(why.contains("is not stopped"), "{why}");
    assert!(s.batch(&LANE_1, "lane"));
    let held = s.events("session.held");
    for who in ["lane", "orchestrator", "other"] {
        let why = s.refused(who, &go_on);
        assert!(why.contains("only the owner"), "{who}: {why}");
    }
    for marker in ["CHAPERONE_WORK", "CHAPERONE_ORCHESTRATOR"] {
        let out = s.command("owner", &go_on).env(marker, "1").output();
        assert!(!out.unwrap().status.success(), "{marker}");
    }
    assert_eq!(s.events("session.held"), held);

    assert_eq!(s.ok("owner", &go_on)["told"], true);
    assert_eq!(s.lines("prompts").len(), 1);
    let prompt = json!({"prompt": s.lines("prompts")[0]});
    assert_eq!(s.hook_in(&LANE_1, "lane", "prompt", &prompt), "");
    assert!(!s.batch(&LANE_1, "lane"), "until the reset");
    assert!(!s.inbox().contains("stopped session"), "{}", s.inbox());
    let sql = "UPDATE events SET payload_json = json_set(payload_json, '$.until', '2020-01-01')
         WHERE kind = 'session.held' AND json_extract(payload_json, '$.until') IS NOT NULL";
    assert_eq!(s.db().execute(sql, []).unwrap(), 1);
    assert!(s.batch(&LANE_1, "lane"), "after it");
}

#[test]
fn a_stopped_orchestrator_is_left_alone_and_goes_on_after_the_reset() {
    let s = Setup::new(1);
    s.on();
    let who = s.holder();
    let on = [("CHAPERONE_ORCHESTRATOR", "o/r")];
    s.used(98);
    assert!(s.batch(&on, &who));
    s.passes(1, || drop(s.ask("1", "orchestrator", "scope")));
    s.lease_runs_out();
    s.set("status", "working");
    let pass = s.pass();
    let why = pass[0]["why"].as_str().unwrap();
    assert!(why.contains("was full: week at 98% used"), "{pass}");
    assert_eq!((s.wakes(), s.holder()), (0, who.clone()));

    s.used(1);
    assert_eq!(s.went_on()[0]["did"], "prompted");
    let prompt = s.lines("prompts").pop().unwrap();
    assert!(prompt.starts_with("Chaperone (room): "), "{prompt}");
    s.set("status", "idle");
    s.hook(&who, "prompt", &json!({"prompt": prompt}));
    assert_eq!(s.did(), "woken");
    assert_eq!(s.holder(), who, "the same session");
}

#[test]
fn a_paused_orchestrator_stops_for_its_account_and_goes_on_only_once_resumed() {
    let s = Setup::new(1);
    s.on();
    let who = s.holder();
    s.ok("owner", &PAUSE);
    s.used(98);
    assert!(s.batch(&[("CHAPERONE_ORCHESTRATOR", "o/r")], &who));
    assert_eq!(s.events("session.held"), 1);
    s.used(1);
    let prompts = s.lines("prompts").len();
    assert_eq!(s.went_on()[0]["did"], "waiting");
    assert_eq!(s.lines("prompts").len(), prompts);
    s.passes(1, || drop(s.ok("owner", &RESUME)));
    assert_eq!(s.went_on()[0]["did"], "prompted");
}

#[test]
fn a_stopped_lane_whose_agent_is_gone_loses_its_lease_and_needs_someone() {
    let s = Setup::new(1);
    s.used(98);
    assert!(s.batch(&LANE_1, "lane"));
    let lease = || s.ok("lane", &["work", "get", "1"])["lease_expires_at"].take();
    let before = lease();
    s.set("agents", "");
    s.used(1);
    assert_eq!(s.went_on()[0]["did"], "waiting");
    assert_eq!(lease(), before);
    let old = "UPDATE lanes SET lease_expires_at = '2020-01-01T00:15:00.000Z'";
    s.db().execute(old, []).unwrap();
    let lane = s.ok("owner", &["lanes"])["items"][0].take();
    assert_eq!(lane["lane"], "needs you", "{lane}");
}

#[test]
fn a_lane_let_go_after_a_reset_nobody_could_read_goes_on() {
    let s = Setup::new(1);
    s.used(98);
    assert!(s.batch(&LANE_1, "lane"));
    let sql = "UPDATE events SET payload_json = json_set(payload_json, '$.resets_at', '2020-01-01')
         WHERE kind = 'session.held'";
    assert_eq!(s.db().execute(sql, []).unwrap(), 1);
    s.ok("owner", &["work", "go-on", "1"]);
    assert!(!s.batch(&LANE_1, "lane"));
}

#[test]
fn a_stopped_lane_stays_on_its_accounts_line_when_the_name_changes() {
    let s = Setup::new(1);
    s.used(98);
    assert!(s.batch(&LANE_1, "lane"));
    let files = std::fs::read_dir(s.path("claude-usage")).unwrap();
    let mut files = files.map(|f| f.unwrap().path());
    let json = |p: &PathBuf| p.extension().is_some_and(|e| e == "json");
    let file = files.find(json).unwrap();
    let mut kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    kept["name"] = json!("main");
    std::fs::write(&file, kept.to_string()).unwrap();
    let inbox = s.inbox();
    assert!(inbox.contains("Claude account main"), "{inbox}");
    assert!(inbox.contains("1 stopped session(s)"), "{inbox}");
}

#[test]
fn a_quiet_lane_is_prompted_once() {
    let s = Setup::new(1);
    s.silent(31);
    assert_eq!(s.nudge(), json!([]), "it never took its first prompt");
    s.ok("lane", &["work", "heartbeat", "1"]);
    s.silent(29);
    assert_eq!(s.nudge(), json!([]));
    assert_ne!(s.lane_row()["lane"], "quiet");
    s.silent(1);
    let did = s.nudge();
    assert_eq!(
        (&did[0]["work_id"], &did[0]["did"]),
        (&1.into(), &"prompted".into())
    );
    let told = s.nudges().concat();
    for part in [
        "nothing for 30 minutes",
        "step was claimed",
        "stop one that hangs",
    ] {
        assert!(told.contains(part), "{told}");
    }
    assert_eq!(s.nudge(), json!([]));
    assert_eq!((s.nudges().len(), s.events("attention.recorded")), (1, 1));
    let row = s.lane_row();
    assert_eq!(row["lane"], "quiet", "{row}");
    assert!(
        row["why"].as_str().unwrap().starts_with("quiet for 30m"),
        "{row}"
    );
    assert!(row["quiet_since"].is_string(), "{row}");
}

const COMMAND: &str = "20 11 501 20 ? 31:02 /bin/bash -c source /h/.claude/shell-snapshots/s.sh \
     && eval 'cargo test' < /dev/null && pwd -P";

#[test]
fn a_lane_with_nothing_running_is_prompted_after_10_minutes_and_once() {
    let s = Setup::new(1);
    s.ok("lane", &["work", "heartbeat", "1"]);
    s.runs("");
    s.silent(9);
    assert_eq!(s.nudge(), json!([]));
    s.silent(1);
    let did = s.nudge();
    assert_eq!(did[0]["did"], "prompted", "{did}");
    let why = did[0]["why"].as_str().unwrap();
    assert!(why.contains("nothing it started still runs"), "{why}");
    let told = s.nudges().concat();
    assert!(told.contains("nothing for 10 minutes"), "{told}");
    assert!(
        told.contains("Nothing you started is still running"),
        "{told}"
    );
    s.silent(20);
    assert_eq!(
        s.nudge(),
        json!([]),
        "the 30 minutes start no second prompt"
    );
    s.silent(9);
    assert!(!s.inbox().contains("quiet"), "{}", s.inbox());
    s.silent(1);
    assert!(s.inbox().contains("quiet  o/r#1"), "{}", s.inbox());
    assert_eq!(s.nudges().len(), 1);
}

#[test]
fn a_lane_whose_command_runs_or_may_run_keeps_30_minutes() {
    type Breaks = fn(&Setup);
    let cases: [(&str, Breaks, &str); 6] = [
        ("a command", |_| (), "has run for 31m: `cargo test`"),
        (
            "herdr's pane is not read",
            |s| s.unset("group"),
            "If you wait for",
        ),
        ("ps fails", |s| s.unset("table"), "If you wait for"),
        ("another agent", |s| s.set("group", "{}"), "If you wait for"),
        ("no pane", |s| s.set("agents", LANE), "If you wait for"),
        (
            "no worktree",
            |s| {
                let sql = "UPDATE lanes SET worktree_path = NULL";
                s.db().execute(sql, []).unwrap();
            },
            "If you wait for",
        ),
    ];
    for (what, breaks, says) in cases {
        let s = Setup::new(1);
        s.ok("lane", &["work", "heartbeat", "1"]);
        s.runs(if what == "a command" { COMMAND } else { "" });
        breaks(&s);
        s.silent(29);
        assert_eq!(s.nudge(), json!([]), "{what}");
        s.silent(1);
        assert_eq!(s.nudge()[0]["did"], "prompted", "{what}");
        let told = s.nudges().concat();
        assert!(told.contains(says), "{what}: {told}");
    }
}

/// A command that began `mins` ago and has shell `pid`, with the process `runs` under it.
fn command(pid: u32, mins: u32, runs: &str) -> String {
    let ran = format!("{:02}:{:02}:30", mins / 60, mins % 60);
    let shell =
        "/bin/bash -c source /h/.claude/shell-snapshots/s.sh && eval 'x' < /dev/null && pwd -P";
    let child = pid + 1;
    format!("{pid} 11 501 {pid} ? {ran} {shell}\n{child} {pid} 501 {pid} ? {ran} {runs}\n")
}

const CI: &str = "gh pr checks 762 --watch --fail-fast --interval 60";
const MERGE: &str = "/bin/bash /h/.local/bin/wait-for --timeout 12h -- bash -c gh pr view 788";

#[test]
fn a_lane_that_waits_is_left_alone_for_2_hours_and_its_row_says_for_what() {
    for (runs, says) in [
        (CI, CI),
        (MERGE, "wait-for --timeout 12h -- bash -c gh pr view 788"),
    ] {
        let s = Setup::new(1);
        s.ok("lane", &["work", "heartbeat", "1"]);
        s.runs(&command(20, 119, runs));
        s.silent(119);
        assert_eq!(s.nudge(), json!([]), "{runs}");
        let row = s.live_row();
        let what = format!("its command, for 1h 59m: {says}");
        assert_eq!(
            (&row["lane"], &row["waits_for"], &row["quiet_since"]),
            (&"working".into(), &json!(what), &Value::Null),
        );
        assert_eq!(row["why"], format!("waits for {what}"));
        let lanes = s.brief()["lanes"].to_string();
        assert!(lanes.contains(&what), "{lanes}");

        s.runs(&command(20, 120, runs));
        s.silent(1);
        assert_eq!(s.nudge()[0]["did"], "prompted", "{runs}");
        assert_eq!(s.live_row()["lane"], "quiet");
    }
}

#[test]
fn a_long_wait_brings_a_second_nudge_after_2_hours_and_work_after_30_minutes() {
    let s = Setup::new(1);
    let answers_and_is_silent = |ran, mins, runs| {
        s.diff(1, &[], false);
        s.ok("lane", &["work", "heartbeat", "1"]);
        s.runs(&command(20, ran, runs));
        s.silent(mins);
    };
    answers_and_is_silent(121, 31, CI);
    assert_eq!(s.nudge()[0]["did"], "prompted");
    answers_and_is_silent(181, 60, CI);
    assert_eq!(s.nudge(), json!([]));
    assert!(s.live_row()["waits_for"].is_string());
    answers_and_is_silent(240, 59, CI);
    assert_eq!(s.nudge(), json!([]));
    answers_and_is_silent(271, 31, CI);
    assert_eq!(s.nudge()[0]["did"], "prompted");

    answers_and_is_silent(31, 31, "cargo test");
    assert_eq!(s.nudge()[0]["did"], "prompted");
    answers_and_is_silent(62, 31, "cargo test");
    assert_eq!(s.nudge()[0]["did"], "prompted", "it can hang since");
}

#[test]
fn after_a_nudge_another_command_or_none_is_judged_as_before() {
    let again = command(20, 30, "cargo test");
    let other = command(30, 30, "cargo test");
    for (what, now, mins) in [
        ("the same number, begun since", &*again, 31),
        ("another command", &*other, 31),
        ("nothing: the wait ended and nobody woke", "", 10),
    ] {
        let s = Setup::new(1);
        s.ok("lane", &["work", "heartbeat", "1"]);
        s.runs(&command(20, 121, CI));
        s.silent(31);
        assert_eq!(s.nudge()[0]["did"], "prompted", "{what}");
        s.diff(1, &[], false);
        s.ok("lane", &["work", "heartbeat", "1"]);
        s.runs(now);
        s.silent(mins);
        assert_eq!(s.nudge()[0]["did"], "prompted", "{what}");
    }
}

#[test]
fn a_nudged_lane_that_waits_since_is_not_the_orchestrators_until_the_wait_is_long() {
    let s = Setup::new(1);
    s.ok("lane", &["work", "heartbeat", "1"]);
    s.runs("");
    s.silent(10);
    assert_eq!(s.nudge()[0]["did"], "prompted");
    s.runs(&command(20, 119, CI));
    s.silent(119);
    assert!(!s.inbox().contains("quiet"), "{}", s.inbox());
    assert_eq!(s.live_row()["lane"], "working");
    s.runs(&command(20, 120, CI));
    assert!(s.inbox().contains("quiet  o/r#1"), "{}", s.inbox());
}

#[test]
fn a_lane_that_only_answers_its_prompt_is_the_owners_and_one_that_goes_on_is_not() {
    let s = Setup::new(1);
    s.ok("lane", &["work", "heartbeat", "1"]);
    s.silent(30);
    s.nudge();
    s.silent(20);
    s.ok("lane", &["work", "heartbeat", "1"]);
    s.records(EventKind::UsageReported, json!({"message_id": "m"}));
    s.silent(29);
    assert!(!s.inbox().contains("quiet"), "{}", s.inbox());
    s.silent(1);
    assert!(
        s.inbox().contains("quiet  o/r#1  quiet for 1h 20m"),
        "{}",
        s.inbox()
    );
    assert_eq!(s.nudge(), json!([]));
    s.set("agents", &LANE.replace("idle", "working"));
    assert!(!s.inbox().contains("quiet"), "it works again");

    s.set("agents", LANE);
    s.diff(1, &[], false);
    assert!(!s.inbox().contains("quiet"));
    s.silent(30);
    assert!(
        !s.inbox().contains("quiet"),
        "a new silence has its own prompt"
    );
    assert_eq!(s.nudge()[0]["did"], "prompted");
    assert_eq!(s.nudges().len(), 2);
}

#[test]
fn a_lane_that_stays_quiet_wakes_its_orchestrator_once() {
    let s = Setup::new(1);
    s.on();
    s.ok("lane", &["work", "heartbeat", "1"]);
    s.silent(30);
    assert_eq!(s.did(), "nothing");
    assert_eq!(s.nudges().len(), 1);
    s.silent(29);
    assert_eq!(s.did(), "nothing");
    s.silent(1);
    assert_eq!(s.did(), "woken");
    let told = s.lines("prompts").join("\n");
    assert!(
        told.contains("- stuck:1:") && told.contains("quiet for 1h 00m"),
        "{told}"
    );
    assert_eq!(
        (s.did(), s.wakes(), s.nudges().len()),
        ("nothing".into(), 1, 1)
    );
    assert!(!s.inbox().contains("quiet"), "the orchestrator has it");
    s.ok("owner", &PAUSE);
    assert!(s.inbox().contains("quiet  o/r#1"), "{}", s.inbox());
}

#[test]
fn a_lane_that_waits_for_something_is_not_quiet() {
    type Waits = fn(&Setup) -> Option<File>;
    let waits: [(&str, Waits); 10] = [
        ("its agent works", |s| {
            s.set("agents", &LANE.replace("idle", "working"));
            None
        }),
        ("its agent is gone", |s| {
            s.set("agents", "");
            None
        }),
        ("herdr is not read", |s| {
            s.set("broken", "");
            None
        }),
        ("a question", |s| {
            s.ask("1", "owner", "scope");
            None
        }),
        ("blocked", |s| {
            s.blocked("1");
            None
        }),
        ("ready", |s| {
            s.ready(1);
            None
        }),
        ("a usage limit", |s| {
            let who = Actor {
                agent: Some("lane".into()),
                session: Some("lane".into()),
            };
            let hold = Hold {
                on: true,
                session: "lane".into(),
                agent: "lane".into(),
                work: Some(1),
                ..Hold::default()
            };
            let ledger = Ledger::open(&s.path("ledger.db")).unwrap();
            ledger.session_hold(&who, &hold).unwrap().unwrap();
            None
        }),
        ("a check", |s| {
            Some(s.locks("ledger.db.lane-1.check", "verify"))
        }),
        ("a slot", |s| {
            let entry = r#"{"lane":"lane","command":"cargo","pid":1,"since_ms":1}"#;
            std::fs::create_dir(s.path("slots")).unwrap();
            Some(s.locks("slots/wait-00000000000000000001", entry))
        }),
        ("the slots are not read", |s| {
            std::fs::create_dir_all(s.path("slots/wait-1")).unwrap();
            None
        }),
    ];
    for (what, set) in waits {
        let s = Setup::new(1);
        s.ok("lane", &["work", "heartbeat", "1"]);
        s.runs("");
        let _held = set(&s);
        s.silent(31);
        s.nudge();
        assert_eq!(s.nudges(), [""; 0], "{what}");
        assert_ne!(s.lane_row()["lane"], "quiet", "{what}");
    }
}

#[test]
fn a_prompt_that_fails_does_not_end_the_run() {
    let s = Setup::new(1);
    s.ok("lane", &["work", "heartbeat", "1"]);
    s.silent(31);
    s.set("gone", "lane");
    let ran = s.ok("queue", &["queue", "run"]);
    assert_eq!(ran["quiet"][0]["did"], "failed", "{ran}");
    assert_eq!(ran["started"], json!([]));
    s.silent(30);
    assert!(s.inbox().contains("quiet  o/r#1"), "{}", s.inbox());
}

#[test]
fn a_prompted_lane_is_late_only_from_when_it_was_quiet_again() {
    let s = Setup::new(1);
    s.on();
    s.ok("lane", &["work", "heartbeat", "1"]);
    s.silent(30);
    assert_eq!(s.did(), "nothing");
    s.silent(95);
    s.set("agents", &LANE.replace("idle", "working"));
    let woken = "UPDATE orchestrators SET woken_at = '2020-01-01T00:00:00.000Z'";
    s.db().execute(woken, []).unwrap();
    assert!(!s.inbox().contains("not woken"), "{}", s.inbox());

    s.records(EventKind::UsageReported, json!({"message_id": "m"}));
    s.set("agents", LANE);
    s.silent(35);
    assert_eq!(s.judge().len(), 1);
    s.lease_runs_out();
    s.set("status", "working");
    assert_eq!(s.did(), "waiting", "it came up five minutes ago");
    assert!(!s.inbox().contains("not woken"), "{}", s.inbox());
}

const TIMEOUT: &str = "The job has exceeded the maximum execution time of 20m0s";

impl Setup {
    /// What `gh` says of commit `sha`, which PR o/r#9 left.
    fn answer(&self, sha: &str, status: &str, jobs: &[(&str, &str, &str)]) {
        common::program(self.path("gh"), "[ \"$2\" = graphql ] && cat \"$H/checks\"");
        let run = json!({"databaseId": 5});
        let jobs = jobs.iter().map(|(name, how, note)| {
            json!({"__typename": "CheckRun", "name": name, "status": "COMPLETED", "conclusion": how,
                "checkSuite": {"workflowRun": run}, "annotations": {"nodes": [{"message": note}]}})
        });
        let jobs: Vec<_> = jobs.collect();
        let commit = json!({"oid": sha,
            "checkSuites": {"nodes": [{"status": status, "conclusion": "CANCELLED",
                "checkRuns": {"totalCount": jobs.len()}, "workflowRun": run}]},
            "statusCheckRollup": {"contexts": {"totalCount": jobs.len(), "nodes": jobs}}});
        let pr = json!({"p0": {"pullRequest": {"mergeCommit": commit}}});
        self.set("checks", &json!({"data": pr}).to_string());
    }

    /// PR o/r#9 of lane 1, merged as `sha`.
    fn merged(&self, sha: &str, status: &str, jobs: &[(&str, &str, &str)]) {
        self.answer(sha, status, jobs);
        let at = Ledger::open(&self.path("ledger.db"))
            .unwrap()
            .now()
            .unwrap();
        let p =
            json!({"pr": "o/r#9", "merge_sha": sha, "head_sha": "b".repeat(40), "merged_at": at});
        self.records(EventKind::PrMerged, p);
    }
}

#[test]
fn a_red_job_after_a_merge_is_told_once_though_its_lane_is_still_held() {
    let s = Setup::new(1);
    s.on();
    let sha = "a".repeat(40);
    let jobs = [
        ("test (linux)", "SUCCESS", ""),
        ("test (macos)", "FAILURE", ""),
        ("budgets (macos)", "CANCELLED", TIMEOUT),
    ];
    s.merged(&sha, "IN_PROGRESS", &jobs);
    assert_eq!((s.did().as_str(), s.judge().len()), ("nothing", 0));
    let checks = std::fs::read_to_string(s.path("checks")).unwrap();
    s.set("checks", "no answer");
    assert_eq!((s.did().as_str(), s.judge().len()), ("nothing", 0));
    s.set("checks", &checks.replace("IN_PROGRESS", "COMPLETED"));
    assert_eq!(s.did(), "woken");
    let told = s.lines("prompts").join("\n");
    let line =
        "CI is red after the merge of o/r#9 (work 1), at aaaaaaa: test (macos), budgets (macos)";
    assert!(told.contains(line), "{told}");
    let id = format!("red:1:{sha}");
    assert_eq!(s.judge(), [&*id]);
    s.unset("checks");
    assert_eq!(s.did(), "nothing", "read once");
    s.ok(&s.holder(), &["decide", &id, "--why", "filed as o/r#10"]);
    assert!(s.judge().is_empty());
    assert_eq!(s.did(), "nothing");
}

#[test]
fn a_job_cancelled_before_its_time_was_up_is_not_red_after_a_merge() {
    let s = Setup::new(1);
    s.on();
    let lost = "The job was not acquired by Runner of type hosted even after multiple attempts";
    let jobs = [
        ("test (macos)", "CANCELLED", lost),
        (
            "budgets (macos)",
            "CANCELLED",
            "The operation was canceled.",
        ),
    ];
    s.merged(&"a".repeat(40), "COMPLETED", &jobs);
    let ci = |s: &Setup| s.ok("queue", &["queue", "run"])["ci"].take();
    assert_eq!(ci(&s)[0]["why"], "no job is red after the merge");
    assert!(s.judge().is_empty());
    assert_eq!(ci(&s), json!([]), "not read again");
}

#[test]
fn a_merge_no_workflow_runs_on_is_read_for_ten_minutes() {
    let s = Setup::new(1);
    s.on();
    s.merged(&"a".repeat(40), "COMPLETED", &[]);
    let checks = std::fs::read_to_string(s.path("checks")).unwrap();
    s.set("checks", &checks.replace("{\"databaseId\":5}", "null"));
    let ci = |s: &Setup| s.ok("queue", &["queue", "run"])["ci"].take();
    assert_eq!(ci(&s)[0]["did"], "waits");
    s.silent(11);
    assert_eq!(ci(&s)[0]["did"], "read");
    assert_eq!(ci(&s), json!([]));
    assert!(s.judge().is_empty());
}

#[test]
fn a_red_job_is_told_after_an_hour_and_a_later_one_by_itself() {
    let s = Setup::new(1);
    s.on();
    let sha = "a".repeat(40);
    let first = ("budgets (linux)", "FAILURE", "");
    s.merged(&sha, "WAITING", &[first]);
    let why = |s: &Setup| s.ok("queue", &["queue", "run"])["ci"][0]["why"].take();
    assert_eq!(why(&s), "a workflow run is not finished");
    s.silent(61);
    assert_eq!(why(&s), "red after the merge: budgets (linux)");
    assert_eq!(why(&s), "a workflow run is not finished");
    let red = |s: &Setup| {
        let mut ids = s.judge();
        ids.retain(|id| id.starts_with("red:"));
        ids
    };
    let early = format!("red:1:{sha}:0");
    assert_eq!(red(&s), [&*early]);
    s.ok(&s.holder(), &["decide", &early, "--why", "o/r#10"]);
    s.answer(&sha, "COMPLETED", &[first, ("test (macos)", "FAILURE", "")]);
    assert_eq!(why(&s), "red after the merge: test (macos)");
    assert_eq!(red(&s), [format!("red:1:{sha}")]);
    assert_eq!(s.ok("queue", &["queue", "run"])["ci"], json!([]), "over");
}

#[test]
fn jobs_github_did_not_give_are_read_again() {
    let s = Setup::new(1);
    s.on();
    s.merged(
        &"a".repeat(40),
        "COMPLETED",
        &[("test (macos)", "FAILURE", "")],
    );
    let checks = std::fs::read_to_string(s.path("checks")).unwrap();
    let mut cut: Value = serde_json::from_str(&checks).unwrap();
    cut["data"]["p0"]["pullRequest"]["mergeCommit"]["statusCheckRollup"] = Value::Null;
    s.set("checks", &cut.to_string());
    let why = |s: &Setup| s.ok("queue", &["queue", "run"])["ci"][0]["why"].take();
    assert_eq!(why(&s), "its jobs were not read");
    s.set("checks", &checks);
    assert_eq!(why(&s), "red after the merge: test (macos)");
}

fn waits_until_read(part: &str) {
    let s = Setup::new(1);
    s.on();
    let job = ("test (macos)", "CANCELLED", TIMEOUT);
    s.merged(&"a".repeat(40), "COMPLETED", &[job]);
    let checks = std::fs::read_to_string(s.path("checks")).unwrap();
    let mut cut: Value = serde_json::from_str(&checks).unwrap();
    let commit = &mut cut["data"]["p0"]["pullRequest"]["mergeCommit"];
    let jobs = &mut commit["statusCheckRollup"]["contexts"]["nodes"];
    *jobs.pointer_mut(part).unwrap() = Value::Null;
    s.set("checks", &cut.to_string());
    let why = |s: &Setup| s.ok("queue", &["queue", "run"])["ci"][0]["why"].take();
    assert_eq!(why(&s), "some of its jobs were not read");
    s.set("checks", &checks);
    assert_eq!(why(&s), "red after the merge: test (macos)");
}

#[test]
fn a_cancelled_job_without_its_annotations_is_read_again() {
    waits_until_read("/0/annotations");
}

#[test]
fn a_job_github_left_empty_is_read_again() {
    waits_until_read("/0");
}

#[test]
fn of_two_passes_that_read_a_merge_at_once_one_records_it() {
    let s = Setup::new(1);
    s.on();
    s.merged(&"a".repeat(40), "WAITING", &[]);
    let ledger = Ledger::open(&s.path("ledger.db")).unwrap();
    let read = || ledger.merged_ci_unread("o/r").unwrap().remove(0);
    let item = ledger.work_get(1, &ledger.now().unwrap());
    let item = item.unwrap().unwrap();
    let who = Actor {
        agent: Some("queue".into()),
        session: Some("run".into()),
    };
    let red = ["test (macos)".to_string()];
    for over in [false, true] {
        let (first, second) = (read(), read());
        let record = |merge, red: &[String], over| {
            let done = ledger.merged_ci(&who, &item, merge, (red, over));
            done.unwrap().is_ok()
        };
        assert!(record(&first, if over { &[] } else { &red }, over));
        assert!(!record(&second, &red, !over), "{over}");
    }
    let judged = s.judge();
    let red = judged.iter().filter(|id| id.starts_with("red:"));
    assert_eq!(red.count(), 1);
}

/// (cases shown, merges-high)
#[test]
fn a_lane_passed_to_the_owner_is_to_judge_again_once_full_send_is_on() {
    let s = Setup::new(1);
    let head = "a".repeat(40);
    let handoff = json!({"summary": "s", "commit": head, "pull_request": "o/r#9"});
    s.set("handoff", &handoff.to_string());
    let file = s.path("handoff").display().to_string();
    s.ok("lane", &["work", "handoff", "1", &file]);
    s.ok("owner", &["work", "ready", "1", "--yes"]);
    s.on();
    s.ok("owner", &["queue", "add", "o/r#7", "--full-send"]);
    let theirs = s.ready_id(1).unwrap();
    s.ok(&s.holder(), &["decide", &theirs, "--why", "theirs"]);
    assert_eq!(s.ready_id(1), None);

    for _ in 0..2 {
        let on = s.ok("owner", &["queue", "full-send", "on", "1"]);
        let ours = format!("{theirs}:full-send-{}", on["event_id"]);
        assert_eq!(s.ready_id(1), Some(ours.clone()));
        let brief = s.brief().to_string();
        assert!(
            brief.contains("turned full send on: yours to merge"),
            "{brief}"
        );
        assert!(brief.contains("o/r#7  full send"), "{brief}");
        s.ok(&s.holder(), &["decide", &ours, "--why", "w"]);
    }
    let rows = s.ok("owner", &["inbox", "--json"])["items"].take();
    let mut rows = rows.as_array().unwrap().iter();
    let ready = rows.find(|r| r["work_id"] == 1).unwrap();
    assert_eq!(ready["full_send"]["by"], "owner", "{ready}");
    s.ok("owner", &["queue", "full-send", "off", "1"]);
    assert_eq!(s.ready_id(1), None, "the owner's again, as decided");
}

/// (cases one-way, command-question, paused, off-again)
#[test]
fn a_lanes_questions_are_the_orchestrators_while_full_send_is_on() {
    let s = Setup::new(1);
    s.on();
    let risk = s.ask("1", "owner", "recorded_decision");
    let one_way = s.ask("1", "owner", "one_way");
    let ask = ["ask", "--work=1", "--to=owner", "--reason=question.size"];
    let rest = ["Four?", "--recommend=yes", "--checked=c", "--blocks=all"];
    let command = ["--", "queue", "limit", "4"];
    let command = s.ok("lane", &[&ask[..], &rest, &command].concat())["event_id"].to_string();
    let judged = |id: &str| s.judge().contains(&format!("question:{id}"));
    let answer = |id: &str| s.refused(&s.holder(), &["answer", id, "Yes.", "--why", "w"]);
    assert!(!judged(&risk));
    assert!(answer(&risk).contains("the owner's to answer"));

    s.ok("owner", &["queue", "full-send", "on", "1"]);
    assert!(judged(&risk));
    s.ok("owner", &PAUSE);
    assert!(!judged(&risk));
    s.ok("owner", &RESUME);
    for theirs in [&one_way, &command] {
        assert!(!judged(theirs));
        assert!(answer(theirs).contains("the owner's to answer"));
    }
    let bare = s.refused(&s.holder(), &["answer", &risk, "It may stay."]);
    assert!(bare.contains("--why"), "{bare}");
    let args = ["answer", &risk, "It may stay.", "--why", "rare"];
    let choice = s.ok(&s.holder(), &args)["event_id"].take();

    s.ok("owner", &["queue", "full-send", "off", "1"]);
    let next = s.ask("1", "owner", "recorded_decision");
    assert!(answer(&next).contains("the owner's to answer"));
    let inbox = s.ok("owner", &["inbox", "--json"]);
    let chosen = rows(&inbox, "choice");
    assert_eq!((chosen.len(), &chosen[0]["id"]), (1, &choice));
}

const LIMIT: [&str; 3] = ["queue", "limit", "4"];

impl Setup {
    fn asks(&self, on: &[&str], reason: &str, command: &[&str]) -> Vec<String> {
        let reason = format!("--reason=question.{reason}");
        let more = ["--to=owner", &reason, "Four?", "--recommend=yes"];
        let rest = ["--checked=c", "--blocks=all", "--"];
        let args = [&["ask"], on, &more, &rest, command].concat();
        args.into_iter().map(String::from).collect()
    }

    fn repo_ask(&self, reason: &str) -> String {
        let args = self.asks(&["--repo", "o/r"], reason, &LIMIT);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.ok(&self.holder(), &args)["event_id"].to_string()
    }

    /// From the owner's own terminal, which wakes the orchestrator.
    fn owner_types(&self, id: &str, text: &str) {
        let db = self.path("ledger.db").display().to_string();
        let args = ["--db", &db, "answer", id, text];
        let like = self.command("owner", &[]);
        let mut cmd = common::in_terminal(env!("CARGO_BIN_EXE_chaperone"), &args);
        for (name, value) in like.get_envs() {
            match value {
                Some(value) => cmd.env(name, value),
                None => cmd.env_remove(name),
            };
        }
        for var in common::SESSION.into_iter().chain(["CHAPERONE_LOCAL"]) {
            cmd.env_remove(var);
        }
        self.passes(1, || {
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "{out:?}");
        });
    }

    fn uses(&self, id: &str) -> [String; 5] {
        let [a, b, c] = LIMIT;
        [a, b, c, "--asked", id].map(String::from)
    }

    fn ran(&self, who: &str, id: &str) {
        let args = self.uses(id);
        self.ok(who, &args.each_ref().map(String::as_str));
    }

    fn not_run(&self, who: &str, id: &str, why: &str) {
        let (before, args) = (self.events("%"), self.uses(id));
        let said = self.refused(who, &args.each_ref().map(String::as_str));
        assert!(said.contains(why), "{said}");
        assert_eq!(self.events("%"), before);
    }
}

/// (cases replaced-orchestrator, not-the-orchestrator, asked-again-after-use, older-reader-shows-it,
/// lane-readers-skip-it)
#[test]
fn a_repos_orchestrator_runs_the_command_of_its_question_once() {
    let s = Setup::new(1);
    s.on();
    let asked = s.holder();
    let id = s.repo_ask("scope");
    let lanes = "SELECT count(*) FROM events WHERE lane_id IS NOT NULL";
    let on_lanes = || s.db().query_row(lanes, [], |r| r.get::<_, i64>(0)).unwrap();
    let before = on_lanes();
    let shown = || {
        let inbox = s.ok("owner", &["inbox", "--json"]);
        rows(&inbox, "question").first().map(|r| (*r).clone())
    };
    let row = shown().unwrap();
    assert_eq!(
        (&row["key"], &row["work_id"]),
        (&json!("o/r"), &Value::Null)
    );
    assert_eq!(
        (&row["state"], &row["to"]),
        (&json!("open"), &json!("owner"))
    );
    assert!(s.brief()["owner"][0].as_str().unwrap().contains(&id));
    assert!(s.judge().is_empty());
    s.not_run(&asked, &id, "is not answered yet");

    s.owner_types(&id, "yes");
    let thing = format!("answered:{id}");
    assert_eq!(s.judge(), [thing.as_str()]);
    let woken = s.lines("prompts").join("\n");
    assert!(
        woken.contains(&thing) && woken.contains("`queue limit 4`"),
        "{woken}"
    );
    assert!(!woken.contains("Chaperone (answer"), "{woken}");
    assert_eq!(shown().unwrap()["state"], "answered, not yet read");

    s.unset("status");
    assert_eq!(s.did(), "started");
    let now = s.holder();
    assert_ne!(asked, now);
    for other in [&asked, "lane", "orchestrator/another"] {
        s.not_run(other, &id, "is not one this session asked");
    }
    s.ran(&now, &id);
    assert_eq!((s.judge().len(), shown()), (0, None));
    s.not_run(&now, &id, "was already used");
    assert_eq!(on_lanes(), before);

    assert_ne!(s.repo_ask("scope"), id);
}

/// (cases owner-says-no, one-way-second-yes, only-the-owner-answers)
#[test]
fn a_no_or_one_yes_to_a_one_way_command_runs_nothing_for_an_orchestrator() {
    let s = Setup::new(1);
    s.on();
    let who = s.holder();
    let no = s.repo_ask("scope");
    let own = s.refused(&who, &["answer", &no, "yes", "--why", "w"]);
    assert!(own.contains("the owner's to answer"), "{own}");
    s.owner_types(&no, "no");
    s.not_run(&who, &no, "only its yes option");
    let about = format!("answered:{no}");
    s.ok(&who, &["decide", &about, "--why", "they said no"]);
    assert!(s.judge().is_empty());

    let aside = s.repo_ask("scope");
    s.owner_types(&aside, "yes");
    let about = format!("answered:{aside}");
    s.ok(&who, &["decide", &about, "--why", "not needed now"]);
    s.not_run(&who, &aside, "was put aside");

    let first = s.repo_ask("one_way");
    s.owner_types(&first, "yes");
    s.not_run(&who, &first, "takes a second yes");
    let second = s.repo_ask("one_way");
    s.owner_types(&second, "yes");
    s.ran(&who, &second);
    assert!(s.judge().is_empty(), "nor does the first yes wait");
}

#[test]
fn a_repos_question_ends_when_the_repo_is_switched_off() {
    let s = Setup::new(1);
    s.on();
    let (answered, open) = (s.repo_ask("scope"), s.repo_ask("product"));
    s.owner_types(&answered, "yes");
    s.level(Level::Off);
    let inbox = s.ok("owner", &["inbox", "--json"]);
    assert!(rows(&inbox, "question").is_empty());
    let late = s.refused("owner", &["answer", &open, "yes"]);
    assert!(
        late.contains("closed when its repo was switched off"),
        "{late}"
    );

    s.on();
    let who = s.holder();
    assert!(s.judge().is_empty());
    s.not_run(&who, &answered, "is not one this session asked");
    let anew = s.repo_ask("product");
    assert_ne!(anew, open);
    s.ok("owner", &PAUSE);
    let told = s.ok("owner", &["answer", &anew, "yes"]);
    assert!(told["tell_error"].as_str().unwrap().contains("is paused"));
}

/// (case one-command-once)
#[test]
fn a_yes_is_used_up_by_a_command_that_changed_nothing() {
    let s = Setup::new(1);
    s.on();
    let who = s.holder();
    let level = ["queue", "level", "auto", "o/r"];
    let ask = s.asks(&["--repo", "o/r"], "scope", &level);
    let ask: Vec<&str> = ask.iter().map(String::as_str).collect();
    let id = s.ok(&who, &ask)["event_id"].to_string();
    s.owner_types(&id, "yes");
    let run = [&level[..], &["--asked", &id]].concat();
    s.ok(&who, &run);
    let said = "SELECT count(*) FROM events WHERE payload_json->>'$.said.question' IS NOT NULL";
    let said: i64 = s.db().query_row(said, [], |r| r.get(0)).unwrap();
    assert_eq!(said, 0, "it wrote no event with the yes");
    s.level(Level::Watch);
    let again = s.refused(&who, &run);
    assert!(again.contains("was already used"), "{again}");
}

/// (cases not-the-orchestrator, refused-on-a-lane)
#[test]
fn only_the_running_orchestrator_asks_for_its_repo_and_with_a_command() {
    let s = Setup::new(1);
    s.on();
    s.add("o/r#5");
    let who = s.holder();
    let refused = |who: &str, on: &[&str], command: &[&str], why: &str| {
        let args = s.asks(on, "scope", command);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let said = s.refused(who, &args);
        assert!(said.contains(why), "{said}");
    };
    let repo = ["--repo", "o/r"];
    refused("lane", &repo, &LIMIT, "is o/r's orchestrator now");
    refused(
        "orchestrator/another",
        &repo,
        &LIMIT,
        "is o/r's orchestrator now",
    );
    refused(&who, &["--repo", "o/other"], &LIMIT, "o/other is off");
    refused(&who, &repo, &[], "a yes to a command");
    for on in [["--work", "1"], ["--key", "o/r#5"]] {
        refused(&who, &on, &LIMIT, "ask --repo <repo>");
    }
}
