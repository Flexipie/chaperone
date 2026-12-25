//! Reviewers from other command line tools, beside a lane's own review: what they find is
//! unconfirmed and blocks nothing, and one that does not answer is named and holds nothing up.
//! Each runs inside `bwrap`, under rules that leave it only reading; why a tool's own read-only
//! mode is not enough is in docs/decisions/0585-extra-reviewers.md.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::checks::NOTE_CHARS;
use crate::child::{self, Failed};
use crate::ledger::{Evidence, Finding};
use crate::review::{self, Facts};

/// How long the extra reviewers get once the main review has its answer.
pub const WAIT: Duration = Duration::from_secs(180);
const OUT_BYTES: usize = 16 * 1024 * 1024;
const REPO: &str = "/repo";

/// A tool Chaperone knows how to hold to reading. Paths are relative to the home folder.
struct Tool {
    name: &'static str,
    /// Its arguments, none with a space in it.
    args: &'static str,
    logins: &'static [&'static str],
    /// Written in the private home: the rules that leave it only reading.
    rules: &'static [(&'static str, &'static str)],
    input: fn(&str) -> String,
    /// Its answer's text and the tokens it reports, or why it has none.
    answer: fn(&str) -> Result<(String, Value), String>,
}

const TOOLS: [Tool; 2] = [
    Tool {
        name: "cursor-agent",
        args: "-p --mode ask --trust --output-format json",
        logins: &[".config/cursor/auth.json"],
        rules: &[(
            ".cursor/cli-config.json",
            r#"{"version":1,"permissions":{"allow":[],"deny":["Shell(**)","Shell(*)","Write(**)","WebFetch(*)","WebSearch(*)","Mcp(*:*)","Read(~/**)"]}}"#,
        )],
        input: |prompt| prompt.into(),
        answer: cursor_answer,
    },
    Tool {
        name: "agy",
        args: "--no-server --mode plan --sandbox --agent extra-reviewer --input-format stream-json \
               --output-format stream-json",
        logins: &[
            ".gemini/antigravity-cli/antigravity-oauth-token-unified",
            ".gemini/antigravity-cli/antigravity-oauth-token-unified-session",
        ],
        rules: &[
            (
                ".gemini/antigravity-cli/settings.json",
                r#"{"permissions":{"allow":["read_file(/repo)"],"deny":["command(*)","unsandboxed(*)","write_file(*)","read_url(*)","execute_url(*)","mcp(*)"]}}"#,
            ),
            (
                "review/.agents/agents/extra-reviewer.md",
                "---\nname: extra-reviewer\ndescription: Reviews a change, reading only.\n\
                 mainAgent: true\ntools: [read_file]\n---\nYou review code. You only read files.\n",
            ),
        ],
        input: |prompt| {
            let text = json!([{"type": "text", "text": prompt}]);
            json!({"event": "user", "message": {"role": "user", "content": text}}).to_string()
        },
        answer: agy_answer,
    },
];

/// The names a list of extra reviewers may hold.
pub fn names() -> [&'static str; 2] {
    TOOLS.each_ref().map(|t| t.name)
}

/// A listed tool as this machine has it.
pub struct Reviewer {
    pub name: String,
    pub bin: Option<PathBuf>,
    pub bwrap: Option<PathBuf>,
    pub home: PathBuf,
}

/// What an extra reviewer is told before the change.
const HEAD: &str = "# An extra review\n\nYou did not write the change below and owe its author \
nothing. Its commit is checked out read-only in `/repo`: every path below is relative to that \
folder. You can only read files, so run nothing and ask nothing. Look for what a user or \
production would meet: wrong results, lost data, crashes, holes, a goal not met. Leave out style, \
naming and missing tests.

Answer with one JSON object and nothing else: {\"findings\": [{\"severity\": \"blocker\" | \
\"risk\" | \"question\", \"title\": \"one line\", \"body\": \"how it fails, with the input that \
reaches it\", \"path\": \"relative to /repo\", \"line\": 12}]}. `line` is null when there is no \
single line. An empty list is a fine answer.\n\n";

fn prompt(facts: &Facts) -> String {
    format!(
        "{HEAD}## What the change is for\n\n{}\n{}{}\n{}",
        review::fenced("", &facts.goal),
        review::change(facts).0,
        review::notes(facts),
        review::TRAILER
    )
}

/// `main`'s result, and a row for each of `reviewers`, run beside it and stopped `wait` after it.
pub fn beside<T>(
    reviewers: &[Reviewer],
    dir: &Path,
    facts: &Facts,
    store: &Evidence,
    wait: Duration,
    main: impl FnOnce() -> T,
) -> (T, Vec<Value>) {
    if reviewers.is_empty() {
        return (main(), Vec::new());
    }
    let (prompt, end) = (prompt(facts), OnceLock::new());
    std::thread::scope(|s| {
        let (prompt, end) = (&prompt, &end);
        let started: Vec<_> = reviewers
            .iter()
            .map(|r| s.spawn(move || r.row(dir, prompt, store, end, wait)))
            .collect();
        let done = main();
        let _ = end.set(Instant::now() + wait);
        let rows = started.into_iter().zip(reviewers).map(|(t, r)| {
            let lost = |_| json!({"reviewer": r.name, "ran": false, "error": "it panicked"});
            t.join().unwrap_or_else(lost)
        });
        (done, rows.collect())
    })
}

impl Reviewer {
    fn row(
        &self,
        dir: &Path,
        prompt: &str,
        store: &Evidence,
        end: &OnceLock<Instant>,
        wait: Duration,
    ) -> Value {
        let started = Instant::now();
        let mut row = json!({"reviewer": self.name, "usage": null, "findings": []});
        let said = self.ask(dir, prompt, end, wait).and_then(|(tool, out)| {
            row["answer_ref"] = json!(store.put(&out).ok().map(|kept| kept.hash));
            let (text, usage) = (tool.answer)(&out)?;
            row["usage"] = usage;
            self.findings(&text)
        });
        row["ran"] = json!(said.is_ok());
        row["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
        match said {
            Ok(found) => row["findings"] = json!(found),
            Err(why) => row["error"] = json!(review::cut(&why, NOTE_CHARS)),
        }
        row
    }

    fn ask(
        &self,
        dir: &Path,
        prompt: &str,
        end: &OnceLock<Instant>,
        wait: Duration,
    ) -> Result<(&'static Tool, String), String> {
        let tool = TOOLS.iter().find(|t| t.name == self.name);
        let tool = tool.ok_or("not a tool Chaperone knows")?;
        let mut cmd = self.boxed(tool, dir)?;
        let input = (tool.input)(prompt);
        let deadline = || *end.get().unwrap_or(&(Instant::now() + wait));
        let done = child::run_until(&mut cmd, Some(input.as_bytes()), &deadline, OUT_BYTES);
        let done = done.map_err(|e| match e {
            Failed::Spawn(e) => format!("not run: bwrap did not start: {e}"),
            Failed::TimedOut => {
                format!("no answer {} s after the main review", wait.as_secs())
            }
            Failed::Wait(e) => e.to_string(),
        })?;
        let out = String::from_utf8_lossy(&done.out).into_owned();
        if done.cut {
            return Err(format!("its answer is past {OUT_BYTES} bytes"));
        }
        if !done.status.success() {
            let said = (tool.answer)(&out).err().unwrap_or_default();
            let err = String::from_utf8_lossy(&done.err);
            return Err(format!("{}: {said} {}", done.status, err.trim()));
        }
        Ok((tool, out))
    }

    /// `tool` inside `bwrap`, or why this machine cannot hold it to reading.
    fn boxed(&self, tool: &Tool, dir: &Path) -> Result<Command, String> {
        let bin = self.bin.as_ref();
        let bin = bin.ok_or_else(|| format!("not run: no {} on PATH", self.name))?;
        let bwrap = self.bwrap.as_ref();
        let bwrap = bwrap.ok_or("not run: this machine has no bwrap to hold it to reading")?;
        let mut cmd = Command::new(bwrap);
        cmd.env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .args(["--unshare-all", "--share-net"])
            .args(["--die-with-parent", "--new-session"])
            .args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"])
            .arg("--tmpfs")
            .arg(&self.home);
        for root in ["usr", "etc", "opt", "bin", "sbin", "lib", "lib64"] {
            let root = Path::new("/").join(root);
            if let Ok(to) = root.read_link() {
                cmd.arg("--symlink").arg(to).arg(root);
            } else if root.is_dir() {
                cmd.arg("--ro-bind").arg(&root).arg(root);
            }
        }
        let mut show = |from: &Path, to: &Path| {
            cmd.arg("--ro-bind").arg(from).arg(to);
        };
        // Where `/etc/resolv.conf` leads, often under `/run`.
        if let Ok(dns) = Path::new("/etc/resolv.conf").canonicalize()
            && !dns.starts_with("/etc")
        {
            show(&dns, &dns);
        }
        show(dir, Path::new(REPO));
        for login in tool.logins {
            let from = self.home.join(login);
            if !from.is_file() {
                return Err(format!("not run: no login at ~/{login}"));
            }
            show(&from, &self.home.join(".login").join(login));
        }
        let real = bin.canonicalize().map_err(|e| format!("not run: {e}"))?;
        let linked = real != *bin;
        // A linked program is one file of an install that needs the rest.
        let install = real.parent().filter(|_| linked).unwrap_or(&real);
        let shown = |p: &Path| ["/usr", "/opt", "/bin"].iter().any(|d| p.starts_with(d));
        if !shown(install) {
            show(install, install);
        }
        if linked && !shown(bin) {
            cmd.arg("--symlink").arg(&real).arg(bin);
        }
        // Started in an empty folder: both tools run the hooks of the folder they start in.
        let script = "umask 077; cp -R .login/. . && mkdir review || exit 1
            while [ \"$1\" != -- ]; do
                mkdir -p \"${1%/*}\" && printf %s \"$2\" > \"$1\" || exit 1; shift 2
            done
            shift; cd review && exec \"$@\"";
        cmd.arg("--chdir").arg(&self.home);
        cmd.args(["/bin/sh", "-c", script, "sh"]);
        for (path, text) in tool.rules {
            cmd.args([path, text]);
        }
        cmd.arg("--").arg(bin).args(tool.args.split(' '));
        Ok(cmd)
    }

    /// The findings in `text`, which may have words around its JSON object.
    fn findings(&self, text: &str) -> Result<Vec<Finding>, String> {
        let mut objects = text.match_indices('{').filter_map(|(at, _)| {
            let mut values = serde_json::Deserializer::from_str(&text[at..]).into_iter::<Value>();
            values.next()?.ok().filter(|v| v["findings"].is_array())
        });
        let answer = objects
            .next_back()
            .ok_or("its answer has no findings JSON")?;
        let mut found = review::findings(&self.name, answer)?;
        for f in &mut found {
            *f = review::stored(f);
            f.rest.remove("lens");
            f.rest.insert("found_by".into(), json!(self.name));
            f.rest.insert("status".into(), json!("unconfirmed"));
            let path = f.path.take().unwrap_or_default();
            let path = path.strip_prefix(REPO).unwrap_or(&path);
            f.path = Some(path.trim_start_matches('/').into());
        }
        Ok(found)
    }
}

fn cursor_answer(out: &str) -> Result<(String, Value), String> {
    let said: Value = serde_json::from_str(out.trim()).map_err(|_| "no result in its output")?;
    let text = said["result"].as_str().unwrap_or_default().to_string();
    match said["is_error"] == false {
        true => Ok((text, said["usage"].clone())),
        false => Err(text),
    }
}

fn agy_answer(out: &str) -> Result<(String, Value), String> {
    let events = out.lines().filter_map(|l| serde_json::from_str(l).ok());
    let events: Vec<Value> = events.collect();
    let last = |event: &str| events.iter().rfind(|e| e["event"] == event);
    let result = &last("result").ok_or("no result in its output")?["result"];
    if result["status"] != "SUCCESS" {
        return Err(result["error"].as_str().unwrap_or("it failed").to_string());
    }
    if last("init").is_none_or(|e| e["init"]["agent"] != "extra-reviewer") {
        return Err("it did not run as the agent that only reads".into());
    }
    let text = result["response"].as_str().unwrap_or_default();
    Ok((text.to_string(), result["usage"].clone()))
}
