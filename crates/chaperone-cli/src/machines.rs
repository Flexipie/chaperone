//! The machines in `machines.toml`, beside the ledger (#492): this one, and
//! those whose own chaperone it runs over ssh.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chaperone_core::child::{self, Failed};
pub(crate) use chaperone_core::ledger::replace;
use chaperone_core::ledger::{Ledger, Refusal};
use chaperone_core::queue::SourceText;
use chaperone_core::said::Said;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::inbox::span;
use crate::merge::{FROM, LOCAL, SESSION_MARKERS, from_another};
use crate::orchestrate;
use crate::output::{CODES, CliError, ErrorBody};
use crate::worktree::system;

/// This machine's name without a machines.toml.
pub const UNNAMED: &str = "local";
pub const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// `answer` prompts the lane through herdr before it returns.
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// Longer than a `merge` that waits for a slot and then builds the PR with its base.
const MERGE_TIMEOUT: Duration = Duration::from_secs(2 * 3600);
/// Longer than herdr may take to open an orchestrator's session, or to close it once opened.
const START_TIMEOUT: Duration = Duration::from_secs(240);
const ANSWER_CAP: usize = 16 << 20;
const STDIN_FLAG: &str = "--source-text-stdin";
pub const SAID_FLAG: &str = "--said-stdin";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Machines {
    /// This machine's name.
    pub machine: String,
    #[serde(default)]
    remote: Vec<Remote>,
    /// The machines a repo may run on.
    #[serde(default)]
    repos: BTreeMap<String, Vec<String>>,
    /// The machine each suite of a repo is to run on, by the suite's name.
    #[serde(default)]
    checks: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(skip)]
    file: PathBuf,
    #[serde(skip)]
    db: PathBuf,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Remote {
    machine: String,
    /// The host as `ssh` takes it.
    ssh: String,
    #[serde(default)]
    terminal: Terminal,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Terminal {
    #[default]
    Ssh,
    Mosh,
}

/// A machine's rows and its `source_freshness` entry.
type Read = (Vec<Value>, Value);

type HandedOff = (Option<String>, Vec<(String, String)>);

/// What is kept of a machine's rows, by name, and the command that reads them.
pub type View<'a> = (&'a str, &'a [&'a str]);
pub const INBOX: View = ("inbox", &["inbox", "--json"]);
pub const LANES: View = ("lanes", &["lanes"]);
pub const QUEUE: View = ("queue", &["queue", "list"]);
pub const BOTS: View = ("bots", &["bots", "list"]);
pub const DAILY: View = ("daily", &["stats", "--daily", "--rows"]);
pub const ALL_LANES: View = ("lanes-all", &["lanes", "--all"]);
pub const DECISIONS: View = ("decisions", &["decision", "list", "--all"]);

/// The `machine` of a check that runs here.
pub fn ran_on(db: &Path) -> Result<Value, CliError> {
    let name = Machines::load(db)?.machine;
    Ok(json!({"name": name, "system": system()}))
}

/// Every other machine's rows, being read.
pub struct Asked(Vec<(String, JoinHandle<Read>)>);

impl Machines {
    pub fn load(db: &Path) -> Result<Machines, CliError> {
        let file = db.with_file_name("machines.toml");
        let text = match std::fs::read_to_string(&file) {
            Err(e) if e.kind() == ErrorKind::NotFound => format!("machine = '{UNNAMED}'"),
            read => read.map_err(|e| invalid(format!("{}: {e}", file.display())))?,
        };
        let refuse = |why: String| invalid(format!("{}: {why}", file.display()));
        let mut m: Machines = toml::from_str(&text).map_err(|e| refuse(e.to_string()))?;
        let mut names = vec![&m.machine];
        names.extend(m.remote.iter().map(|r| &r.machine));
        for (i, name) in names.iter().enumerate() {
            let ok = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
            if name.is_empty() || !name.chars().all(ok) || names[..i].contains(name) {
                return Err(refuse(format!(
                    "'{name}' is no machine name: letters, digits, '.', '_' and '-', each name once"
                )));
            }
        }
        if let Some(name) = m.repos.values().flatten().find(|n| !names.contains(n)) {
            return Err(refuse(format!("[repos] names no known machine '{name}'")));
        }
        if from_another() {
            m.remote.clear();
        }
        m.file = file;
        m.db = db.into();
        Ok(m)
    }

    pub fn named(db: &Path, name: Option<&str>) -> Result<Option<(Machines, Remote)>, CliError> {
        let Some(name) = name else {
            return Ok(None);
        };
        let machines = Machines::load(db)?;
        let remote = machines.remote(Some(name))?.cloned();
        Ok(remote.map(|r| (machines, r)))
    }

    pub fn others(&self) -> impl Iterator<Item = &str> {
        self.remote.iter().map(|r| r.machine.as_str())
    }

    /// The machine called `name`, None for this one.
    pub fn remote(&self, name: Option<&str>) -> Result<Option<&Remote>, CliError> {
        let Some(name) = name.filter(|n| *n != self.machine) else {
            return Ok(None);
        };
        let found = self.remote.iter().find(|r| r.machine == name);
        let file = self.file.display();
        found
            .map(Some)
            .ok_or_else(|| invalid(format!("no machine '{name}' in {file}")))
    }

    /// Refuses `repo` on a machine it does not name; a repo `[repos]` leaves
    /// out runs on this one alone.
    pub fn may_run(&self, repo: &str, on: Option<&str>) -> Result<(), CliError> {
        let on = on.unwrap_or(&self.machine);
        let named = self
            .repos
            .iter()
            .find(|(r, _)| r.eq_ignore_ascii_case(repo));
        let default = vec![self.machine.clone()];
        let may = named.map_or(&default, |(_, machines)| machines);
        if may.iter().any(|m| m == on) {
            return Ok(());
        }
        Err(invalid(format!(
            "{repo} may not run on {on}, only on: {}. [repos] in {} names a repo's machines",
            may.join(", "),
            self.file.display()
        )))
    }

    /// Whether the owner names this machine for `repo`: one left out of `[repos]` is not.
    pub fn names_here(&self, repo: &str) -> bool {
        let mut repos = self.repos.iter();
        let named = repos.find(|(r, _)| r.eq_ignore_ascii_case(repo));
        named.is_some_and(|(_, on)| on.contains(&self.machine))
    }

    /// The other machine that keeps the decisions for `repo` (None: for every repo), None when this
    /// one does.
    pub fn keeper(&self, repo: Option<&str>) -> Option<&Remote> {
        let Some(repo) = repo else {
            return self.remote.first();
        };
        let mut repos = self.repos.iter();
        let (_, on) = repos.find(|(r, _)| r.eq_ignore_ascii_case(repo))?;
        self.remote.iter().find(|r| on.contains(&r.machine))
    }

    /// The machine the owner wants suite `name` of `repo` on.
    pub fn fixed(&self, repo: &str, name: &str) -> Option<&str> {
        let mut repos = self.checks.iter();
        let (_, suites) = repos.find(|(r, _)| r.eq_ignore_ascii_case(repo))?;
        suites.get(name).map(String::as_str)
    }

    /// Every other machine's rows of `view`: read now when `live`, else those
    /// of the last reading, while a process left behind takes the next.
    pub fn ask(&self, view: View, live: bool) -> Asked {
        if !live {
            return self.last(view, self.refresh(view).err());
        }
        let ask = |r: &Remote| {
            let (remote, kept) = (r.clone(), self.kept(r, view.0));
            let args: Vec<String> = view.1.iter().map(|a| a.to_string()).collect();
            let read = std::thread::spawn(move || remote.rows(&args, &kept));
            (r.machine.clone(), read)
        };
        Asked(self.remote.iter().map(ask).collect())
    }

    pub fn ask_unkept(
        &self,
        args: &[String],
        limit: Duration,
    ) -> Vec<(String, JoinHandle<Result<Value, CliError>>)> {
        let read = |r: &Remote| {
            let (remote, args) = (r.clone(), args.to_vec());
            let read = std::thread::spawn(move || remote.call(&args, limit, ""));
            (r.machine.clone(), read)
        };
        self.remote.iter().map(read).collect()
    }

    /// Every other machine's rows of `view` as last read. `unread` is why no
    /// new reading was started.
    pub fn last(&self, view: View, unread: Option<std::io::Error>) -> Asked {
        let read = |r: &Remote| {
            let mut last = stored(&self.kept(r, view.0));
            if let Some(e) = &unread {
                last["error"] = json!(format!("no new reading was started: {e}"));
            }
            (r.machine.clone(), std::thread::spawn(move || shown(last)))
        };
        Asked(self.remote.iter().map(read).collect())
    }

    /// The owner's file `name` beside machines.toml and the ledger.
    pub fn beside(&self, name: &str) -> PathBuf {
        self.file.with_file_name(name)
    }

    /// Changes with each reading kept.
    pub fn version(&self) -> Option<SystemTime> {
        let dir = std::fs::metadata(self.file.with_file_name("machines-last"));
        dir.and_then(|d| d.modified()).ok()
    }

    pub fn wake(&self, ledger: &Ledger, repo: &str) {
        orchestrate::wake_soon(ledger, &self.db, repo, false);
    }

    /// Starts [`Machines::reread`] in a process of its own, which outlives
    /// this one.
    pub fn refresh(&self, (view, args): View) -> std::io::Result<()> {
        self.leave(&[&["reread-machines", view, "--"], args].concat())
    }

    /// Starts `chaperone <args>` in a process of its own, when there is another machine.
    pub fn leave(&self, args: &[&str]) -> std::io::Result<()> {
        if self.remote.is_empty() {
            return Ok(());
        }
        Command::new(std::env::current_exe()?)
            .arg("--db")
            .arg(&self.db)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map(drop)
    }

    /// Reads and keeps `view` of each machine no other process is rereading,
    /// so calls while one hangs do not pile up.
    pub fn reread(&self, view: &str, args: &[String]) {
        std::thread::scope(|s| {
            for r in &self.remote {
                let kept = self.kept(r, view);
                s.spawn(move || {
                    let _ = make_dir(&kept);
                    let lock = std::fs::File::create(kept.with_extension("lock"));
                    if lock.as_ref().is_ok_and(|l| l.try_lock().is_ok()) {
                        r.rows(args, &kept);
                    }
                });
            }
        });
    }

    fn kept(&self, r: &Remote, view: &str) -> PathBuf {
        let dir = self.file.with_file_name("machines-last");
        dir.join(format!("{}-{view}.json", r.machine))
    }

    /// Names this machine on its own `rows` and adds the others'. Returns what
    /// [`Asked::join`] does.
    pub fn add(&self, rows: &mut Vec<Value>, others: Asked) -> Option<Value> {
        self.mark_own(rows);
        let (others, read) = others.join();
        rows.extend(others);
        read
    }

    pub fn mark_own(&self, rows: &mut [Value]) {
        mark(rows, &self.machine, None);
    }
}

pub fn unread(fresh: &Value) -> Option<String> {
    let last = fresh["age_secs"].as_u64();
    let last = last.map(|secs| format!("last read {} ago", span(secs)));
    match (fresh["error"].as_str(), last) {
        _ if fresh["status"] == "fresh" => None,
        (Some(why), last) => Some(format!("{why}; {}", last.unwrap_or("never read".into()))),
        (None, None) => Some("never read".into()),
        (None, Some(_)) => None,
    }
}

impl Asked {
    /// The rows, each with its `machine` and, when they are not from now,
    /// their `age_secs`; and each machine's `source_freshness` entry, None
    /// when there is no other machine.
    pub fn join(self) -> (Vec<Value>, Option<Value>) {
        let (mut rows, mut freshness) = (Vec::new(), json!({}));
        for (name, read) in self.0 {
            let (mut found, fresh) = read.join().unwrap_or_else(|_| {
                let error = "the read stopped";
                (Vec::new(), json!({ "status": "error", "error": error }))
            });
            mark(&mut found, &name, fresh["age_secs"].as_u64());
            for row in &mut found {
                if let Some(why) = row["waiting"].as_str() {
                    let there =
                        format!("to drop the wait: `chaperone queue --machine {name} remove ");
                    row["waiting"] =
                        json!(why.replace("to drop the wait: `chaperone queue remove ", &there));
                }
            }
            rows.append(&mut found);
            freshness[name] = fresh;
        }
        let any = freshness.as_object().is_some_and(|f| !f.is_empty());
        (rows, any.then_some(freshness))
    }
}

fn mark(rows: &mut [Value], machine: &str, age_secs: Option<u64>) {
    for row in rows {
        row["machine"] = json!(machine);
        row["age_secs"] = json!(age_secs);
    }
}

impl Remote {
    /// Runs a write there: its `data`, or its own refusal.
    pub fn write(&self, args: &[String]) -> Result<Value, CliError> {
        self.call(args, WRITE_TIMEOUT, "")
    }

    pub fn answer(
        &self,
        args: &[String],
        from: Option<&str>,
        said: Option<&Said>,
    ) -> Result<Value, CliError> {
        let unknown = format!(
            ". The {} may be stored there: run the same again, that is safe",
            args[0]
        );
        let Some(said) = said else {
            return self.call_fed(args, from, None, WRITE_TIMEOUT, &unknown);
        };
        let mut args = args.to_vec();
        args.insert(1, SAID_FLAG.into());
        let input = json!(said).to_string();
        let answered = self.call_fed(&args, from, Some(input.as_bytes()), WRITE_TIMEOUT, &unknown);
        answered
            .map_err(|e| self.too_old(e, SAID_FLAG, "the owner's words, and nothing was answered"))
    }

    pub fn name(&self) -> &str {
        &self.machine
    }

    /// `args` start with `decision` and its subcommand.
    pub fn decision(&self, args: &[String], said: Option<&Said>) -> Result<Value, CliError> {
        let unknown = ". The decision may not be stored: `chaperone decision list --live` shows \
                       whether it is, look there before you run it again";
        let mut args = args.to_vec();
        if said.is_some() {
            args.insert(2, SAID_FLAG.into());
        }
        let input = said.map(|said| json!(said).to_string());
        let input = input.as_deref().map(str::as_bytes);
        let mut stored = self
            .call_fed(&args, None, input, WRITE_TIMEOUT, unknown)
            // This one parsed the same command, so any usage error is the other's age.
            .map_err(|e| self.too_old(e, "", "this, and nothing was stored"))?;
        stored["machine"] = json!(self.machine);
        Ok(stored)
    }

    pub fn question(&self, id: i64) -> Result<Option<Value>, CliError> {
        let args: Vec<String> = INBOX.1.iter().map(|a| a.to_string()).collect();
        let mut data = self.call(&args, READ_TIMEOUT, "")?;
        let Value::Array(rows) = data["items"].take() else {
            return Ok(None);
        };
        let asked = |r: &Value| r["group"] == "question" && r["id"] == id;
        Ok(rows.into_iter().find(asked))
    }

    pub fn stored_answer(&self, id: i64) -> Result<Value, CliError> {
        let args = ["inbox".into(), format!("--question={id}")];
        self.call(&args, READ_TIMEOUT, "")
    }

    fn too_old(&self, e: CliError, flag: &str, what: &str) -> CliError {
        match e {
            CliError::Passed(mut e) if e.code == "usage" && e.message.contains(flag) => {
                e.message = format!(
                    "{0}: its chaperone is too old to take {what}: update chaperone on {0}",
                    self.machine
                );
                CliError::Passed(e)
            }
            e => e,
        }
    }

    /// The text goes on stdin: any user of that machine can read a process's arguments.
    pub fn queue_add(&self, args: &[String], text: Option<&SourceText>) -> Result<Value, CliError> {
        let old = |e| {
            self.too_old(
                e,
                "'--reason'",
                "why the work exists, and nothing was queued",
            )
        };
        let Some(text) = text else {
            return self.full_send(args).map_err(old);
        };
        let mut args = args.to_vec();
        let at = args.iter().position(|a| a == "add").map_or(0, |at| at + 1);
        args.insert(at, STDIN_FLAG.into());
        let input = json!(text.capped()).to_string();
        let added = self.call_fed(&args, None, Some(input.as_bytes()), WRITE_TIMEOUT, "");
        added.map_err(|e| {
            let what = "the issue's title and text, and nothing was queued";
            old(self.too_old(self.no_full_send(e), STDIN_FLAG, what))
        })
    }

    /// [`Remote::write`] of what can name full send, as a command or a flag.
    pub fn full_send(&self, args: &[String]) -> Result<Value, CliError> {
        self.write(args).map_err(|e| self.no_full_send(e))
    }

    fn no_full_send(&self, e: CliError) -> CliError {
        self.too_old(e, "full-send", "full send, and nothing was changed")
    }

    pub fn bot(&self, args: &[String]) -> Result<Value, CliError> {
        let unknown = ". Whether it was done there is not known: `chaperone bots list --live` \
                       shows the bot as it is";
        self.call(args, WRITE_TIMEOUT, unknown)
    }

    /// Whether a bot that reads every repo is on there. A chaperone that knows none says nothing of it.
    pub fn reads_every_repo(&self) -> Result<bool, CliError> {
        let args: Vec<String> = BOTS.1.iter().map(|a| a.to_string()).collect();
        let rows = self.call(&args, READ_TIMEOUT, "")?;
        let mut rows = rows["items"].as_array().into_iter().flatten();
        Ok(rows.any(|r| r["reads_every_repo"] == true && !r["every_days"].is_null()))
    }

    pub fn take_numbers(&self, numbers: &Value) -> Result<Value, CliError> {
        let (args, input) = (["bots", "take"].map(String::from), numbers.to_string());
        self.call_fed(&args, None, Some(input.as_bytes()), WRITE_TIMEOUT, "")
    }

    pub fn level(&self, args: &[String]) -> Result<Value, CliError> {
        let unknown = ". Whether the level was set is not known. Set it again: that is safe";
        self.call(args, START_TIMEOUT, unknown)
    }

    pub fn lane(&self, lane: &str) -> Result<Value, CliError> {
        let args = ["lane", "--format=json", "--", lane].map(String::from);
        self.call(&args, READ_TIMEOUT, "")
    }

    pub fn merge(&self, args: &[String], said: Option<&Said>) -> Result<Value, CliError> {
        let unknown = ". Whether it merged is not known. Run the same merge again: that is safe, \
                       a PR already merged is only recorded";
        self.owners(args, said, MERGE_TIMEOUT, unknown)
    }

    pub fn approve(&self, args: &[String], said: Option<&Said>) -> Result<Value, CliError> {
        let unknown = ". Whether it is approved is not known. Run the same again: that is safe";
        self.owners(args, said, WRITE_TIMEOUT, unknown)
    }

    fn owners(
        &self,
        args: &[String],
        said: Option<&Said>,
        limit: Duration,
        unknown: &str,
    ) -> Result<Value, CliError> {
        let Some(said) = said else {
            return self.call(args, limit, unknown);
        };
        let args = [args, &[SAID_FLAG.into()]].concat();
        let input = json!(said).to_string();
        let done = self.call_fed(&args, None, Some(input.as_bytes()), limit, unknown);
        done.map_err(|e| self.too_old(e, SAID_FLAG, "the owner's words, and nothing was done"))
    }

    /// The PR of item `work` there, and each commit it handed off with the time, oldest first.
    pub fn handed_off(&self, work: i64) -> Result<HandedOff, CliError> {
        let read = |what: &str| {
            let args = ["work".into(), what.into(), work.to_string()];
            self.call(&args, READ_TIMEOUT, "")
        };
        let pr = read("get")?["pr_ref"].as_str().map(String::from);
        let rows = read("handoffs")?["items"].take();
        let Value::Array(rows) = rows else {
            return Err(invalid(format!(
                "{}: no handoffs in its answer",
                self.machine
            )));
        };
        let commit = |row: &Value| {
            let text = |v: &Value| v.as_str().map(String::from);
            Some((text(&row["handoff"]["commit"])?, text(&row["created_at"])?))
        };
        Ok((pr, rows.iter().filter_map(commit).collect()))
    }

    /// `suite offer` or `suite record` there, with `input` on stdin. Either is safe to run again.
    pub fn suite(&self, command: &str, input: &Value) -> Result<Value, CliError> {
        let (args, input) = (["suite".into(), command.into()], input.to_string());
        self.call_fed(&args, None, Some(input.as_bytes()), WRITE_TIMEOUT, "")
    }

    pub fn tell(&self, repo: &str, text: &str, start: bool) -> Result<Value, CliError> {
        let (start, limit) = match start {
            true => (&["--start"][..], START_TIMEOUT),
            false => (&[][..], WRITE_TIMEOUT),
        };
        let args = [&["draft", "--repo", repo], start, &["--", text]].concat();
        let args: Vec<String> = args.into_iter().map(String::from).collect();
        let unknown = ". Whether its orchestrator got the text is not known: look there first";
        self.call(&args, limit, unknown)
    }

    pub fn herdr(&self, pane: Option<&str>, workspace: &str) -> Command {
        let (what, id) = pane.map_or(("workspace", workspace), |pane| ("agent", pane));
        let there = format!("herdr {what} focus {} >/dev/null && herdr", quote(id));
        let mut cmd;
        match self.terminal {
            Terminal::Ssh => {
                cmd = Command::new("ssh");
                cmd.args(["-t", "-o", "ConnectTimeout=5", "--", &self.ssh, &there]);
            }
            Terminal::Mosh => {
                cmd = Command::new("mosh");
                // mosh hides how the command ended and clears what it printed.
                let hold = "{ echo 'Enter goes back'; read -r _; }";
                let there = format!("{there} || {hold}");
                cmd.args(["--", &self.ssh, "sh", "-c", &there]);
            }
        }
        cmd
    }

    fn rows(&self, args: &[String], kept: &Path) -> Read {
        let at = now();
        let read = self.call(args, READ_TIMEOUT, "");
        let read = read.map_err(|e| ErrorBody::from_cli(&e).message);
        let error = match read.map(|mut data| data["items"].take()) {
            Ok(Value::Array(rows)) => {
                let kept = keep(kept, &json!({ "at": at, "rows": rows })).err();
                let kept = kept.map(|e| format!("these rows were not kept: {e}"));
                return (rows, json!({ "status": "fresh", "error": kept }));
            }
            Ok(_) => format!("{}: no rows in its answer", self.machine),
            Err(e) => e,
        };
        let mut last = stored(kept);
        last["error"] = json!(error);
        let _ = keep(kept, &last);
        shown(last)
    }

    fn call(&self, args: &[String], limit: Duration, unknown: &str) -> Result<Value, CliError> {
        self.call_fed(args, None, None, limit, unknown)
    }

    fn call_fed(
        &self,
        args: &[String],
        from: Option<&str>,
        input: Option<&[u8]>,
        limit: Duration,
        unknown: &str,
    ) -> Result<Value, CliError> {
        let name = &self.machine;
        let silent = |why: String, unknown: &str| {
            CliError::Passed(ErrorBody {
                code: "runtime_unavailable",
                message: format!("{name} did not answer: {why}{unknown}"),
                retryable: true,
                details: Some(json!({ "machine": name })),
            })
        };
        let lost = |why: String| silent(why, unknown);
        let quoted: Vec<String> = args.iter().map(|a| quote(a)).collect();
        let mut env = format!("{LOCAL}=1");
        if let Some(from) = from {
            env += &format!(" {FROM}={}", quote(from));
        }
        // The markers too, or a lane with no names would be the owner there.
        let names = ["DAISY_AGENT", "DAISY_SESSION"];
        for var in names.into_iter().chain(SESSION_MARKERS) {
            if let Ok(who) = std::env::var(var) {
                env += &format!(" {var}={}", quote(&who));
            }
        }
        let mut cmd = Command::new("ssh");
        cmd.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=5"])
            .args(["-o", "ServerAliveInterval=30", "--"])
            .arg(&self.ssh)
            .arg(format!("env {env} chaperone {}", quoted.join(" ")));
        let out = child::run_fed(&mut cmd, input, Instant::now() + limit, ANSWER_CAP);
        let out = out.map_err(|e| match e {
            Failed::Spawn(e) => silent(format!("ssh did not start: {e}"), ""),
            Failed::TimedOut => lost(format!(
                "nothing in {}s, the link or {name} is too slow",
                limit.as_secs()
            )),
            Failed::Wait(e) => lost(e.to_string()),
        })?;
        if out.cut {
            return Err(lost(format!("its answer is past {ANSWER_CAP} bytes")));
        }
        if out.status.success() {
            let answer: Option<Value> = serde_json::from_slice(&out.out).ok();
            let data = answer.filter(|a| a["ok"] == true);
            let data = data.map(|mut a| a["data"].take());
            return data.ok_or_else(|| lost("it printed no chaperone answer".into()));
        }
        // ssh's own warnings come before the envelope.
        let err = String::from_utf8_lossy(&out.err);
        let envelope = err.find('{').map_or("", |at| &err[at..]);
        let envelope: Value = serde_json::from_str(envelope).unwrap_or_default();
        let error = &envelope["error"];
        let Some(message) = error["message"].as_str() else {
            let last = err.trim().lines().last().unwrap_or("ssh failed");
            return Err(lost(last.to_string()));
        };
        let code = CODES.iter().find(|c| error["code"] == **c);
        Err(CliError::Passed(ErrorBody {
            code: code.copied().unwrap_or("internal"),
            message: format!("{name}: {message}"),
            retryable: error["retryable"] == true,
            details: Some(error["details"].clone()).filter(|d| !d.is_null()),
        }))
    }
}

/// Less what goes on stdin: the issue's title and text ([`Remote::queue_add`]) and the owner's words.
pub fn argv() -> Vec<String> {
    let (mut args, mut words) = (Vec::new(), std::env::args().skip(1));
    while let Some(word) = words.next() {
        match word.split_once('=').map_or(&*word, |(flag, _)| flag) {
            "--db" | "--machine" | "--format" | "--title" | "--said" => {
                drop((!word.contains('=')).then(|| words.next()))
            }
            STDIN_FLAG => {}
            _ => args.push(word),
        }
    }
    args
}

fn invalid(why: String) -> CliError {
    Refusal::InvalidInput(why).into()
}

/// One word for the shell ssh hands the command to.
pub(crate) fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The last reading: `at`, `rows`, and the `error` of a later one that failed.
fn stored(kept: &Path) -> Value {
    let text = std::fs::read(kept).unwrap_or_default();
    let last: Option<Value> = serde_json::from_slice(&text).ok();
    last.filter(Value::is_object).unwrap_or_default()
}

fn shown(mut last: Value) -> Read {
    let age = last["at"].as_u64().map(|at| now().saturating_sub(at));
    let rows = match last["rows"].take() {
        Value::Array(rows) => rows,
        _ => Vec::new(),
    };
    let error = last["error"].take();
    let status = if error.is_null() { "kept" } else { "error" };
    let fresh = json!({ "status": status, "error": error, "age_secs": age });
    (rows, fresh)
}

/// The folder of `kept`, never the ledger's own.
pub(crate) fn make_dir(kept: &Path) -> std::io::Result<()> {
    match std::fs::create_dir(kept.with_file_name("")) {
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        made => made,
    }
}

pub(crate) fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs()
}

pub(crate) fn keep(path: &Path, rows: &Value) -> std::io::Result<()> {
    make_dir(path)?;
    replace(path, rows)
}
