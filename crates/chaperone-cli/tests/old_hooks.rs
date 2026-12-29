//! Which open sessions `inbox` and `doctor` name after an `install` (#859). Each hook is run as
//! Claude Code does: the command of the hooks.json its session read.

mod common;

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

struct Machine(tempfile::TempDir);

impl Machine {
    fn new() -> Machine {
        let m = Machine(tempfile::tempdir().unwrap());
        let bin = m.path("bin");
        std::fs::create_dir(&bin).unwrap();
        let (chaperone, db) = (env!("CARGO_BIN_EXE_chaperone"), m.path("ledger.db"));
        common::program(
            bin.join("chaperone"),
            format!("exec {chaperone:?} --db {db:?} \"$@\"\n"),
        );
        let ps = format!("[ \"$*\" = '-o tty= -p 7' ] && cat {:?}\n", m.path("tty"));
        common::program(bin.join("ps"), ps);
        common::program(bin.join("claude"), "exit 0\n");
        common::program(bin.join("gh"), "exit 0\n");
        let herdr = format!("exec cat {:?}\n", m.path("herdr.json"));
        common::program(bin.join("herdr"), herdr);
        m.run("owner", &["migrate"]);
        for work in ["1", "2"] {
            let agent = format!("lane-{work}");
            m.run(&agent, &["work", "create", "--title", "t"]);
            let session = format!("w{work}");
            let wt = m.path(&agent);
            std::fs::create_dir(&wt).unwrap();
            let at = ["--worktree", wt.to_str().unwrap(), "--branch", &agent];
            let claim = ["work", "claim", work, "--session", &session];
            let claimed = m.run(&agent, &[&claim[..], &at].concat());
            assert_eq!(claimed["ok"], true, "{claimed}");
        }
        let agent = |name: &str, at: &str| {
            json!({"name": name, "workspace_id": at, "agent_status": "idle",
                "agent_session": {"value": format!("id-{name}")}})
        };
        m.run("lane-3", &["work", "create", "--title", "t"]);
        m.run("lane-3", &["work", "claim", "3", "--session", "w4"]);
        let mut codex = agent("lane-3", "w4");
        codex["agent"] = json!("codex");
        let agents = [
            agent("lane-1", "w1"),
            agent("lane-2", "w2"),
            agent("orch-o-r", "w3"),
            agent("mine", "w1"),
            agent("mine-too", "w9"),
            codex,
        ];
        m.lists(&agents);
        m
    }

    fn lists(&self, agents: &[Value]) {
        let list = json!({"result": {"agents": agents}});
        std::fs::write(self.path("herdr.json"), list.to_string()).unwrap();
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env("PATH", common::bare_path(&self.path("bin")));
        cmd.env("HOME", self.0.path()).env_remove("XDG_DATA_HOME");
        cmd.env_remove("CLAUDE_CONFIG_DIR");
        cmd.env_remove("DAISY_CLI_READONLY");
        cmd
    }

    fn run(&self, agent: &str, args: &[&str]) -> Value {
        let mut cmd = self.command(self.path("bin/chaperone").to_str().unwrap());
        cmd.envs([("DAISY_AGENT", agent), ("DAISY_SESSION", "s")]);
        let out = cmd.args(args).output().unwrap();
        let body = if out.status.success() {
            out.stdout
        } else {
            out.stderr
        };
        serde_json::from_slice(&body).unwrap()
    }

    fn install(&self) -> PathBuf {
        let dir = self.run("owner", &["install"])["data"]["dir"].take();
        PathBuf::from(dir.as_str().unwrap()).join("chaperone")
    }

    /// Runs `event` of the `hooks` a session read, with the names that session has.
    fn hook(&self, hooks: &Value, plugin: &PathBuf, event: &str, session: &[(&str, &str)]) {
        self.hook_on("pts/1", hooks, plugin, event, session);
    }

    /// `tty` is what `ps` says of the session's Claude Code.
    fn hook_on(
        &self,
        tty: &str,
        hooks: &Value,
        plugin: &PathBuf,
        event: &str,
        session: &[(&str, &str)],
    ) {
        std::fs::write(self.path("tty"), tty).unwrap();
        let command = hooks["hooks"][event][0]["hooks"][0]["command"].as_str();
        let mut cmd = self.command("sh");
        cmd.args(["-c", command.unwrap()]);
        cmd.env("CLAUDE_PLUGIN_ROOT", plugin);
        cmd.env("CLAUDE_PID", "7");
        cmd.envs(session.iter().copied()).stdin(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        serde_json::to_writer(child.stdin.take().unwrap(), &json!({})).unwrap();
        assert!(child.wait().unwrap().success());
    }

    /// The keys of `inbox`'s rows of old sessions, each with how to resume it.
    fn named(&self) -> Vec<String> {
        let rows = self.run("owner", &["inbox", "--json"])["data"]["items"].take();
        let rows = rows.as_array().unwrap().iter();
        let old = rows.filter(|r| r["state"] == "old hooks");
        let text = |r: &Value| {
            let why = r["why"].as_str().unwrap();
            let resume = why.split('`').nth(3).unwrap();
            format!("{}: {resume}", r["key"].as_str().unwrap())
        };
        let mut named: Vec<String> = old.map(text).collect();
        named.sort();
        named
    }

    fn doctor(&self) -> Vec<String> {
        let out = self.run("owner", &["doctor"]);
        let found = out["error"]["details"]["findings"].as_array().cloned();
        let hooks = found.into_iter().flatten().filter(|f| f["kind"] == "hooks");
        hooks
            .map(|f| f["message"].as_str().unwrap().into())
            .collect()
    }
}

const ONE: [(&str, &str); 3] = [
    ("CHAPERONE_WORK", "1"),
    ("DAISY_AGENT", "lane-1"),
    ("DAISY_SESSION", "w1"),
];
const TWO: [(&str, &str); 3] = [
    ("CHAPERONE_WORK", "2"),
    ("DAISY_AGENT", "lane-2"),
    ("DAISY_SESSION", "w2"),
];

#[test]
fn an_open_session_is_named_until_it_runs_on_the_installed_hooks() {
    let m = Machine::new();
    let (one, two) = (
        "work 1 (lane-1): claude --resume id-lane-1",
        "work 2 (lane-2): claude --resume id-lane-2",
    );
    assert!(m.named().is_empty(), "no plugin is installed");
    assert!(m.doctor().is_empty(), "no plugin is installed");

    let plugin = m.install();
    let text = std::fs::read_to_string(plugin.join("hooks/hooks.json")).unwrap();
    let new: Value = serde_json::from_str(&text).unwrap();
    let sha = text.split("session-start ").nth(1).unwrap()[..64].to_string();
    let before: Value = serde_json::from_str(&text.replace(&format!(" {sha}"), "")).unwrap();
    let other: Value = serde_json::from_str(&text.replace(&sha, &"0".repeat(64))).unwrap();
    assert_eq!(m.named(), [one, two], "neither has called a hook");
    assert_eq!(m.doctor().len(), 2);

    m.hook(&new, &plugin, "SessionStart", &ONE);
    assert_eq!(m.named(), [two]);
    assert!(m.doctor()[0].starts_with("work 2 (lane-2): "));
    m.hook_on("?", &before, &plugin, "PreToolUse", &ONE);
    assert_eq!(
        m.named(),
        [two],
        "a `claude -p` it started is no word of its own"
    );
    m.hook(&before, &plugin, "PreToolUse", &ONE);
    for none in ["?", "??", ""] {
        m.hook_on(none, &new, &plugin, "PreToolUse", &ONE);
        assert_eq!(m.named(), [one, two], "nor does one hide it: {none:?}");
    }
    m.hook(&other, &plugin, "SessionStart", &ONE);
    assert_eq!(
        m.named(),
        [one, two],
        "a compaction starts it on the same hooks"
    );

    m.hook(&new, &plugin, "SessionStart", &ONE);
    let db = rusqlite::Connection::open(m.path("ledger.db")).unwrap();
    let end = "UPDATE lanes SET status = 'done', agent = NULL, session = NULL WHERE id = 2";
    db.execute(end, []).unwrap();
    assert_eq!(m.named(), [two], "its lane is done, its session open");
    m.hook(&new, &plugin, "PreToolUse", &TWO);
    assert!(m.named().is_empty());
    assert!(m.doctor().is_empty());

    let hooks = plugin.join("hooks/hooks.json");
    std::fs::write(&hooks, before.to_string()).unwrap();
    m.hook(&before, &plugin, "PreToolUse", &ONE);
    assert!(m.named().is_empty(), "an older chaperone installed it");
    std::fs::write(&hooks, &text).unwrap();
    assert_eq!(m.named(), [one]);

    std::fs::remove_file(m.path("herdr.json")).unwrap();
    assert!(m.doctor()[0].contains("is not known"));
}

/// herdr can lose an agent's name, and a pane can move to another workspace.
#[test]
fn a_lanes_session_is_found_by_its_name_or_its_workspace() {
    let m = Machine::new();
    let plugin = m.install();
    let hooks = std::fs::read(plugin.join("hooks/hooks.json")).unwrap();
    let hooks = serde_json::from_slice(&hooks).unwrap();
    let one = "work 1 (lane-1): claude --resume id";
    let (wt, elsewhere) = (m.path("lane-1"), m.path("bin"));
    let session = |name: Value, at: &str| json!({"name": name, "workspace_id": at, "cwd": wt, "agent_session": {"value": "id"}});
    let ours = [
        session(Value::Null, "w1"),
        session(json!("renamed"), "w1"),
        session(json!("lane-1"), "w9"),
        // The name says more than the workspace.
        session(json!("lane-1"), "w2"),
    ];
    for agent in &ours {
        m.lists(std::slice::from_ref(agent));
        assert_eq!(m.named(), [one], "{agent}");
    }
    for name in [Value::Null, json!("mine")] {
        m.lists(&[session(name.clone(), "w9")]);
        assert!(m.named().is_empty(), "not ours: {name}");
        let mut reused = session(name.clone(), "w1");
        reused["cwd"] = json!(elsewhere);
        m.lists(&[reused]);
        assert!(m.named().is_empty(), "a workspace id given again: {name}");
        m.lists(&[session(name.clone(), "w1"), session(json!("lane-1"), "w1")]);
        assert_eq!(
            m.named(),
            [one],
            "a second chat in the lane's folder: {name}"
        );
    }
    m.hook(&hooks, &plugin, "SessionStart", &ONE);
    for agent in &ours {
        m.lists(std::slice::from_ref(agent));
        assert!(m.named().is_empty(), "{agent}");
    }
}

#[test]
fn an_orchestrators_session_is_named_too() {
    let m = Machine::new();
    let repo = m.path("repo");
    let git = |args: &[&str]| {
        let done = Command::new("git").arg("-C").arg(&repo).args(args).status();
        assert!(done.unwrap().success());
    };
    std::fs::create_dir(&repo).unwrap();
    git(&["init", "-q"]);
    git(&["remote", "add", "origin", "git@github.com:o/r.git"]);
    let on = m.run(
        "owner",
        &["queue", "level", "watch", repo.to_str().unwrap()],
    );
    assert_eq!(on["ok"], true, "{on}");
    let plugin = m.install();
    let orchestrator = "orchestrator orch-o-r: claude --resume id-orch-o-r";
    assert!(m.named().contains(&orchestrator.into()), "{:?}", m.named());
    let hooks = std::fs::read(plugin.join("hooks/hooks.json")).unwrap();
    let hooks = serde_json::from_slice(&hooks).unwrap();
    let session = [
        ("CHAPERONE_ORCHESTRATOR", "o/r"),
        ("DAISY_AGENT", "orchestrator"),
        ("DAISY_SESSION", "s"),
    ];
    m.hook(&hooks, &plugin, "PreToolUse", &session);
    assert!(!m.named().contains(&orchestrator.into()));
}
