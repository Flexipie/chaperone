//! Headless agent runs for the checks the harness runs itself: one fresh
//! `claude -p` or `codex exec` session per question, answering in JSON
//! under a schema.
//!
//! The agent binary and the environment are the caller's arguments, never
//! read here, and the known variables of the session that started the run
//! are not passed on: a reviewer is no lane (the lane hooks stay quiet),
//! and it is not handed the socket, pane or history of the session it
//! reviews. The list is a speed bump, as every control on the same OS user
//! is; the sandbox settings are the next one.
//!
//! A session runs in a process group of its own ([`child::run_input`]), so
//! a Ctrl-C on chaperone does not reach it: it runs on to its own end.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::child::{self, Failed};

/// Variables of the starting session, by name and by prefix.
const SESSION_VARS: [&str; 14] = [
    "AI_AGENT",
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "TMUX",
    "TMUX_PANE",
];
const SESSION_PREFIXES: [&str; 5] = ["ATUIN_", "CHAPERONE_", "CODEX_", "DAISY_", "HERDR_"];
/// Kept of the prefixes above: how Codex logs in.
const SESSION_KEEP: [&str; 4] = [
    "CODEX_ACCESS_TOKEN",
    "CODEX_API_KEY",
    "CODEX_CA_CERTIFICATE",
    "CODEX_HOME",
];
/// An answer past this is refused, not cut: half a JSON object is none.
const OUT_BYTES: usize = 16 * 1024 * 1024;
/// Of a failed run's stderr, its end.
const ERR_CHARS: usize = 2000;
/// How long a binary missing at its spawn is waited for, once: an agent
/// CLI that updates itself is gone for a moment.
const RESPAWN_WAIT: Duration = Duration::from_secs(2);
/// Claude Code's sandbox, as its settings reference names the keys
/// (code.claude.com/docs/en/settings-reference, `sandbox`): a sandbox that
/// cannot start stops the session instead of running Bash without one,
/// and a sandboxed command still needs an allow rule, as `dontAsk` alone
/// would let the sandbox approve it.
const SANDBOX: &str = r#"{"sandbox":{"enabled":true,"failIfUnavailable":true,"autoAllowBashIfSandboxed":false,"allowUnsandboxedCommands":false,"network":{"strictAllowlist":true}}}"#;

/// The agent CLI a run starts: the path and version go in the event.
#[derive(Debug)]
pub struct Agent {
    pub bin: PathBuf,
    /// The first line of `<bin> --version`.
    pub version: String,
    /// Its `CHAPERONE_CLAUDE_ACCOUNTS` name, if one.
    pub account: Option<String>,
    /// What an error or event calls it: its path, or the account's name
    /// when the account is a program of the owner's.
    pub shown: String,
    /// The other accounts, in the order to try them once this one is used up;
    /// their `version` is empty.
    pub next: Vec<Agent>,
    env: Vec<(OsString, OsString)>,
}

/// One question. `tools` are the built-in tools the session may use (none
/// is a session that only reads its prompt), `dir` where it runs.
pub struct Ask<'a> {
    pub prompt: &'a str,
    pub schema: &'a Value,
    pub model: &'a str,
    /// `--effort`; none is the CLI's default.
    pub effort: Option<&'a str>,
    pub tools: &'a [&'a str],
    pub dir: &'a Path,
    /// The tokens the session may use: its uncached input, cache writes and
    /// output summed. Cache reads re-read the same context each turn, so
    /// they do not count.
    pub max_tokens: u64,
}

/// One question for Codex, which takes no tool list and no token cap: the
/// deadline is its only bound. With no `model`, Codex picks its default.
pub struct CodexAsk<'a> {
    pub prompt: &'a str,
    pub schema: &'a Value,
    pub model: Option<&'a str>,
    pub dir: &'a Path,
}

/// What a session left behind, answered or not: a failed run still cost.
#[derive(Debug, PartialEq)]
pub struct Run {
    /// The CLI's whole result, for the evidence store.
    pub raw: String,
    /// Claude's `modelUsage` (tokens per model), or the `usage`
    /// of Codex's turn (tokens only).
    pub model_usage: Value,
    pub session_id: Option<String>,
    /// The paths the session's tools named to read: Claude's `Read`
    /// `file_path` and `Grep` `path`, each word of a Codex command. Some
    /// are no file; the reader checks them against the checkout.
    pub read: BTreeSet<String>,
}

#[derive(Debug)]
pub struct Answer {
    /// The answer: Claude Code checks it against the schema, Codex hands
    /// the schema to the model.
    pub output: Value,
    pub run: Run,
}

/// Why a run gave no answer. Never "nothing found": the caller records
/// the check as not run.
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum RunError {
    #[error("could not start {0}")]
    Spawn(String),
    #[error("timed out")]
    TimedOut,
    #[error("{0}")]
    Io(String),
    /// The CLI's own result says it failed: `subtype` is its word
    /// (`error_max_turns`, or `success` on an API error; Codex's
    /// `turn.failed`), `message` what it gave as the reason. Or the harness
    /// stopped it past its tokens: `max_tokens`.
    #[error("the session failed ({subtype}): {message}")]
    Failed {
        subtype: String,
        message: String,
        run: Box<Run>,
    },
    /// The CLI's own failure says its account has nothing left: `said` is
    /// that line, `why` the whole error.
    #[error("{why}")]
    UsedUp {
        said: String,
        why: String,
        run: Box<Run>,
    },
    #[error("exit {code:?}: {stderr}")]
    Exit { code: Option<i32>, stderr: String },
    #[error("unreadable answer: {0}")]
    Output(String),
}

/// The fields read of the result line of `claude -p --output-format
/// stream-json`.
#[derive(Deserialize)]
struct ClaudeResult {
    #[serde(default)]
    is_error: bool,
    subtype: Option<String>,
    errors: Option<Vec<Value>>,
    result: Option<String>,
    structured_output: Option<Value>,
    #[serde(default, rename = "modelUsage")]
    model_usage: Value,
    session_id: Option<String>,
}

/// What a Claude session's stream said so far: its result line, its
/// session, and per API message its model and its input, cache read, cache
/// write and output tokens, the largest reported. An `assistant` line's
/// output is partial; the message's `message_delta` (with
/// `--include-partial-messages`, after the `message_start` that names it)
/// has the final count.
#[derive(Default)]
struct Stream {
    result: Option<String>,
    session_id: Option<String>,
    messages: BTreeMap<String, (String, [u64; 4])>,
    /// The message `message_start` began, which a `message_delta` counts to.
    current: Option<String>,
    /// The tokens used when they passed the cap.
    over: Option<u64>,
    read: BTreeSet<String>,
}

/// Claude's `modelUsage` keys, in [`Stream`]'s order.
const MODEL_USAGE: [&str; 4] = [
    "inputTokens",
    "cacheReadInputTokens",
    "cacheCreationInputTokens",
    "outputTokens",
];

impl Stream {
    /// Reads one line of the stream; false once its tokens, cache reads
    /// not counted, pass `cap`.
    fn line(&mut self, line: &[u8], cap: u64) -> bool {
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        match event["type"].as_str() {
            Some("result") => self.result = Some(String::from_utf8_lossy(line).into_owned()),
            Some("system") if self.session_id.is_none() => {
                self.session_id = event["session_id"].as_str().map(String::from);
            }
            Some("assistant") => {
                let content = event["message"]["content"].as_array().into_iter().flatten();
                let named = content.filter(|c| c["type"] == "tool_use").filter_map(|c| {
                    match c["name"].as_str() {
                        Some("Read") => c["input"]["file_path"].as_str(),
                        Some("Grep") => c["input"]["path"].as_str(),
                        _ => None,
                    }
                });
                self.read.extend(named.map(String::from));
                self.count(&event["message"], &event["message"]["usage"])
            }
            Some("stream_event") => match event["event"]["type"].as_str() {
                Some("message_start") => {
                    let message = &event["event"]["message"];
                    self.current = message["id"].as_str().map(String::from);
                    self.count(message, &message["usage"]);
                }
                Some("message_delta") => self.count(&Value::Null, &event["event"]["usage"]),
                _ => return true,
            },
            _ => return true,
        }
        let used = self
            .messages
            .values()
            .map(|(_, c)| c[0] + c[2] + c[3])
            .sum();
        if used > cap {
            self.over = Some(used);
            return false;
        }
        true
    }

    /// Counts `usage` to `message`'s id, else to the current message.
    fn count(&mut self, message: &Value, usage: &Value) {
        let Some(id) = message["id"]
            .as_str()
            .map(String::from)
            .or(self.current.clone())
        else {
            return;
        };
        let n = |k: &str| usage[k].as_u64().unwrap_or(0);
        let counts = [
            n("input_tokens"),
            n("cache_read_input_tokens"),
            n("cache_creation_input_tokens"),
            n("output_tokens"),
        ];
        let (model, kept) = self.messages.entry(id).or_default();
        if let Some(m) = message["model"].as_str() {
            *model = m.into();
        }
        for (k, n) in kept.iter_mut().zip(counts) {
            *k = (*k).max(n);
        }
    }

    /// The messages' counts per model, as a result's `modelUsage`: what a
    /// session stopped before its result used.
    fn model_usage(&self) -> Value {
        let mut out = Map::new();
        for (model, counts) in self.messages.values() {
            let row = out.entry(model.clone()).or_insert_with(|| json!({}));
            for (k, n) in MODEL_USAGE.iter().zip(counts) {
                row[*k] = json!(row[*k].as_u64().unwrap_or(0) + n);
            }
        }
        out.into()
    }

    fn run(self, raw: String) -> Run {
        Run {
            raw,
            model_usage: self.model_usage(),
            session_id: self.session_id,
            read: self.read,
        }
    }
}

/// The line of a failure that says the account has nothing left, as
/// code.claude.com/docs/en/errors words it under "Usage limits". A passing
/// 429 there reads `Request rejected (429)` or `not your usage limit`.
fn used_up(failure: &str) -> Option<&str> {
    let after = |line: &str, start: &str, ends: &[&str]| {
        line.split_once(start)
            .is_some_and(|(_, rest)| ends.iter().any(|end| rest.contains(end)))
    };
    failure.lines().map(str::trim).find(|line| {
        after(line, "You've hit your ", &["limit", "budget"])
            || after(line, "Credit balance ", &["too low"])
            || line.contains("spend limit reached")
            || line.contains("exceeds your group's budget")
    })
}

/// The events read of `codex exec --json`, one JSON object a line.
#[derive(Deserialize)]
struct CodexEvent {
    #[serde(rename = "type")]
    kind: String,
    thread_id: Option<String>,
    usage: Option<Value>,
    /// `{"message": ...}` on `turn.failed`; any other shape still fails.
    error: Option<Value>,
    /// On `item.completed`, a `command` when the item ran one.
    item: Option<Value>,
}

/// A new owner-only directory for one run's files, as the agent reads
/// the schema and writes its answer by path.
fn scratch() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(unique());
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

pub(crate) fn unique() -> String {
    static RUNS: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let n = RUNS.fetch_add(1, Ordering::Relaxed);
    format!("chaperone-run-{}-{nanos}-{n}", std::process::id())
}

/// A variable of the starting session, which a child the harness starts
/// must not inherit. Lossy, so a name that is not UTF-8 is still matched.
pub fn session_var(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    SESSION_VARS.contains(&&*name)
        || (SESSION_PREFIXES.iter().any(|p| name.starts_with(p)) && !SESSION_KEEP.contains(&&*name))
}

/// `go` once more after [`RESPAWN_WAIT`] when its spawn found no binary,
/// so nothing had started.
fn respawn<T>(mut go: impl FnMut() -> Result<T, Failed>) -> Result<T, Failed> {
    match go() {
        Err(Failed::Spawn(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            std::thread::sleep(RESPAWN_WAIT);
            go()
        }
        done => done,
    }
}

/// `schema` with each of its properties required: Codex refuses one with an
/// optional property.
fn strict(schema: &Value) -> Value {
    let mut strict = schema.clone();
    if let Some(properties) = schema["properties"].as_object() {
        strict["required"] = properties.keys().cloned().collect();
    }
    strict
}

/// The end of a failed run's stderr.
fn tail(err: &[u8]) -> String {
    let err = String::from_utf8_lossy(err);
    let from = err.chars().count().saturating_sub(ERR_CHARS);
    err.chars().skip(from).collect()
}

impl Agent {
    /// The CLI at `bin`, started from `env` less the session's variables,
    /// not asked anything yet.
    pub fn new(bin: PathBuf, env: impl IntoIterator<Item = (OsString, OsString)>) -> Agent {
        let env = env
            .into_iter()
            .filter(|(name, _)| !session_var(name))
            .collect();
        Agent {
            shown: bin.display().to_string(),
            bin,
            version: String::new(),
            account: None,
            next: Vec::new(),
            env,
        }
    }

    /// [`Agent::new`] with its version asked, so a missing binary fails here.
    pub fn probe(
        bin: PathBuf,
        env: impl IntoIterator<Item = (OsString, OsString)>,
        deadline: Instant,
    ) -> Result<Agent, RunError> {
        let mut agent = Agent::new(bin, env);
        agent.version = agent.ask_version(deadline)?;
        Ok(agent)
    }

    pub fn ask_version(&self, deadline: Instant) -> Result<String, RunError> {
        let done = self.run(
            self.command(Path::new(".")).arg("--version"),
            None,
            deadline,
        )?;
        let out = String::from_utf8_lossy(&done.out);
        let version = out.lines().next().unwrap_or_default().trim().to_string();
        if !done.status.success() || version.is_empty() {
            return Err(RunError::Exit {
                code: done.status.code(),
                stderr: tail(&done.err),
            });
        }
        Ok(version)
    }

    fn command(&self, dir: &Path) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.current_dir(dir)
            .env_clear()
            .envs(self.env.iter().cloned());
        cmd
    }

    /// Runs to the end; an exit that is not 0 is the caller's to read.
    fn run(
        &self,
        cmd: &mut Command,
        input: Option<&[u8]>,
        deadline: Instant,
    ) -> Result<child::Done, RunError> {
        match respawn(|| child::run_input(cmd, input, deadline, OUT_BYTES)) {
            Ok(done) if done.cut => Err(RunError::Output(format!("past {OUT_BYTES} bytes"))),
            Ok(done) => Ok(done),
            Err(e) => Err(self.failed(e)),
        }
    }

    fn failed(&self, e: Failed) -> RunError {
        match e {
            Failed::TimedOut => RunError::TimedOut,
            Failed::Spawn(e) => RunError::Spawn(format!("{}: {e}", self.shown)),
            Failed::Wait(e) => RunError::Io(e.to_string()),
        }
    }

    /// One fresh Claude Code session answering `ask`, the prompt on stdin.
    /// It loads the user's settings only, no project settings, no
    /// `CLAUDE.md` (`--safe-mode`; it keeps auth and permissions), no MCP
    /// server, skill or slash command (a prompt that starts with `/` gets
    /// no answer) and no stored session,
    /// and asks nobody for permission: what `tools` and the settings do
    /// not allow is denied. Its Bash runs in Claude Code's sandbox or the
    /// session does not start, with no unsandboxed retry and no host
    /// outside the allowlist; the allowlist, the allow rules and the
    /// writable paths (the directory, a temp directory) are the user
    /// settings', as lists merge and cannot be emptied here. A CLI too old
    /// for a sandbox key drops it without a word in `-p` mode, and nothing
    /// here checks the version yet. Its tokens are counted from each
    /// message's usage as it streams (output as far as reported), and past
    /// `max_tokens`, cache reads not counted, the session is stopped.
    pub fn claude(&self, ask: &Ask<'_>, deadline: Instant) -> Result<Answer, RunError> {
        let mut cmd = self.command(ask.dir);
        cmd.args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--json-schema",
        ])
        .arg(ask.schema.to_string())
        .args(["--model", ask.model, "--tools", &ask.tools.join(",")])
        .args(["--permission-mode", "dontAsk", "--setting-sources", "user"])
        .args(["--settings", SANDBOX])
        .args(["--strict-mcp-config", "--disable-slash-commands"])
        .args(["--no-session-persistence", "--safe-mode"]);
        if let Some(effort) = ask.effort {
            cmd.args(["--effort", effort]);
        }
        let stream = Arc::new(Mutex::new(Stream::default()));
        let cap = ask.max_tokens;
        let watch = || -> child::Watch {
            let seen = Arc::clone(&stream);
            Box::new(move |line| {
                let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
                seen.line(line, cap)
            })
        };
        let prompt = Some(ask.prompt.as_bytes());
        let done = respawn(|| child::run_watched(&mut cmd, prompt, deadline, watch(), OUT_BYTES));
        let done = done.map_err(|e| self.failed(e))?;
        if done.cut {
            return Err(RunError::Output(format!("a line past {OUT_BYTES} bytes")));
        }
        let mut stream =
            std::mem::take(&mut *stream.lock().unwrap_or_else(PoisonError::into_inner));
        if let Some(used) = stream.over {
            return Err(RunError::Failed {
                subtype: "max_tokens".into(),
                message: format!("used {used} tokens, past its cap of {cap}"),
                run: Box::new(stream.run(String::new())),
            });
        }
        let raw = stream.result.take().unwrap_or_default();
        // A failure (the turns, the API) exits 1 and its
        // result still says why, and its tokens.
        let Ok(result) = serde_json::from_str::<ClaudeResult>(&raw) else {
            if done.status.success() {
                return Err(RunError::Output("not the CLI's JSON result".into()));
            }
            let stderr = tail(&done.err);
            let said = used_up(&stderr).map(String::from);
            let code = done.status.code();
            let exit = RunError::Exit { code, stderr };
            return Err(match said {
                Some(said) => RunError::UsedUp {
                    said,
                    why: exit.to_string(),
                    run: Box::new(stream.run(String::from_utf8_lossy(&done.err).into())),
                },
                None => exit,
            });
        };
        let mut run = stream.run(raw);
        let streamed = std::mem::replace(&mut run.model_usage, result.model_usage);
        run.session_id = result.session_id;
        let subtype = result.subtype.unwrap_or_default();
        if result.is_error || subtype != "success" || !done.status.success() {
            let errors: Vec<String> = result
                .errors
                .unwrap_or_default()
                .iter()
                .map(|e| e.as_str().map_or_else(|| e.to_string(), String::from))
                .collect();
            let message = match (errors.is_empty(), result.result) {
                (false, _) => errors.join("; "),
                (true, Some(said)) => said,
                (true, None) => tail(&done.err),
            };
            // Without `is_error` the text may be the model's answer.
            let said = used_up(&message).filter(|_| result.is_error);
            if let Some(said) = said.map(String::from) {
                if run.model_usage.as_object().is_none_or(Map::is_empty) {
                    run.model_usage = streamed;
                }
                return Err(RunError::UsedUp {
                    said,
                    why: format!("the session failed ({subtype}): {message}"),
                    run: Box::new(run),
                });
            }
            return Err(RunError::Failed {
                subtype,
                message,
                run: Box::new(run),
            });
        }
        let output = result
            .structured_output
            .ok_or_else(|| RunError::Output("no structured_output".into()))?;
        Ok(Answer { output, run })
    }

    /// One fresh Codex session answering `ask`, the prompt on stdin, in
    /// Codex's read-only sandbox and stored nowhere. It loads neither the
    /// user's `config.toml` (its MCP servers run outside the sandbox), any
    /// `.rules` file, nor the `AGENTS.md` of the directory it runs in (the
    /// commit under review would steer its own reviewer); the login still
    /// comes from `CODEX_HOME`. It reports no cache writes.
    pub fn codex(&self, ask: &CodexAsk<'_>, deadline: Instant) -> Result<Answer, RunError> {
        let dir = scratch().map_err(|e| RunError::Io(e.to_string()))?;
        let answer = self.codex_in(&dir, ask, deadline);
        let _ = std::fs::remove_dir_all(&dir);
        answer
    }

    fn codex_in(
        &self,
        dir: &Path,
        ask: &CodexAsk<'_>,
        deadline: Instant,
    ) -> Result<Answer, RunError> {
        let (schema, last) = (dir.join("schema.json"), dir.join("last.json"));
        let strict = strict(ask.schema).to_string();
        std::fs::write(&schema, strict).map_err(|e| RunError::Io(e.to_string()))?;
        let mut cmd = self.command(ask.dir);
        cmd.args(["exec", "--json", "--ephemeral", "--ignore-user-config"])
            .args(["--ignore-rules", "-s", "read-only"])
            .args(["-c", "project_doc_max_bytes=0"]);
        if let Some(model) = ask.model {
            cmd.args(["-m", model]);
        }
        cmd.arg("--output-schema")
            .arg(&schema)
            .arg("-o")
            .arg(&last)
            .arg("-");
        let done = self.run(&mut cmd, Some(ask.prompt.as_bytes()), deadline)?;
        let raw = String::from_utf8_lossy(&done.out).into_owned();
        let (mut session_id, mut model_usage, mut failed) = (None, Value::Null, None);
        let mut read = BTreeSet::new();
        for event in raw
            .lines()
            .filter_map(|l| serde_json::from_str::<CodexEvent>(l).ok())
        {
            match event.kind.as_str() {
                "thread.started" => session_id = event.thread_id,
                "turn.completed" => model_usage = event.usage.unwrap_or_default(),
                "item.completed" => {
                    let command = event.item.as_ref().and_then(|i| i["command"].as_str());
                    let words = command.into_iter().flat_map(|c| {
                        c.split(|ch: char| ch.is_whitespace() || "'\"`;|&()<>".contains(ch))
                    });
                    read.extend(words.filter(|w| !w.is_empty()).map(String::from));
                }
                "turn.failed" => {
                    let said = event.error.as_ref().and_then(|e| e["message"].as_str());
                    failed = Some(said.unwrap_or("no message").to_string());
                }
                _ => {}
            }
        }
        let run = Run {
            raw,
            model_usage,
            session_id,
            read,
        };
        if let Some(message) = failed {
            return Err(RunError::Failed {
                subtype: "turn.failed".into(),
                message,
                run: Box::new(run),
            });
        }
        if !done.status.success() {
            return Err(RunError::Exit {
                code: done.status.code(),
                stderr: tail(&done.err),
            });
        }
        // Missing, empty, cut or not JSON: the session left no answer.
        let mut text = String::new();
        std::fs::File::open(&last)
            .and_then(|f| f.take(OUT_BYTES as u64 + 1).read_to_string(&mut text))
            .map_err(|e| RunError::Output(format!("no last message: {e}")))?;
        if text.len() > OUT_BYTES {
            return Err(RunError::Output(format!("past {OUT_BYTES} bytes")));
        }
        let output = serde_json::from_str(&text)
            .map_err(|e| RunError::Output(format!("the last message is not JSON: {e}")))?;
        Ok(Answer { output, run })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_is_given_no_optional_property() {
        let properties = serde_json::json!({"a": {}, "b": {}});
        let schema = serde_json::json!({"required": ["a"], "properties": properties});
        assert_eq!(strict(&schema)["required"], serde_json::json!(["a", "b"]));
    }
}
