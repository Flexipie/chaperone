//! Reads token usage out of agent transcripts: R11's normalized fields per
//! provider message, plus the ids that place it. Counts, ids, model names
//! and a subagent's type and description leave this module; message text
//! never does.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use serde_json::{Map, Value, json};

/// One provider message's usage. `fields` is the event's payload apart
/// from `source`; `at` is the timestamp of its first transcript line.
pub(crate) struct Usage {
    pub message_id: String,
    pub at: Option<String>,
    pub source: &'static str,
    pub fields: Map<String, Value>,
}

#[derive(Default)]
pub(crate) struct Scan {
    pub usage: Vec<Usage>,
    /// Messages still being written (no stop yet): a later scan records them.
    pub pending: usize,
}

/// Claude Code sessions in `project`, a folder of `<config>/projects`, whose
/// first `cwd` is `worktree` or a folder under it (lane-stats' rule), each
/// with its subagents. A missing folder has no sessions.
pub(crate) fn claude_project(project: &Path, worktree: &str, scan: &mut Scan) -> io::Result<()> {
    for file in dir(project)?.into_iter().flatten() {
        let path = file?.path();
        let Some(session) = jsonl_stem(&path, "") else {
            continue;
        };
        let cwd = |d: &Value| str_at(d, "cwd").map(|c| under(c, worktree));
        if !first(&path, b"\"cwd\"", cwd)?.unwrap_or(false) {
            continue;
        }
        let base = json!({"cli": "claude", "session_id": session});
        claude_file(&path, "parent", base, scan)?;
        let subagents = project.join(&session).join("subagents");
        for sub in dir(&subagents)?.into_iter().flatten() {
            let sub = sub?.path();
            let Some(agent) = jsonl_stem(&sub, "agent-") else {
                continue;
            };
            let meta = std::fs::read(sub.with_extension("meta.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .unwrap_or(Value::Null);
            let base = json!({
                "cli": "claude",
                "session_id": session,
                "agent_id": agent,
                "agent_type": meta.get("agentType"),
                "description": meta.get("description"),
            });
            claude_file(&sub, "subagent", base, scan)?;
        }
    }
    Ok(())
}

/// Claude Code writes `<synthetic>` messages itself, as after an API error.
fn answered(d: &Value) -> bool {
    let model = d["message"]["model"].as_str();
    d["type"] == "assistant" && !model.is_some_and(|m| m.starts_with('<'))
}

/// The tokens in the context after the newest answer in the Claude session
/// whose transcript is at `path`; None before its first.
pub fn context(path: &Path) -> io::Result<Option<u64>> {
    let mut tokens = None;
    lines(path, |line| {
        let usage = parse(line, b"\"usage\"").filter(answered);
        let usage = usage.map(|d| d["message"]["usage"].clone());
        if let Some(Value::Object(usage)) = usage {
            let counts = [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
                "output_tokens",
            ];
            let counts = counts.iter().filter_map(|k| usage.get(*k)?.as_u64());
            tokens = Some(counts.sum());
        }
        true
    })?;
    Ok(tokens)
}

/// `None` after a `/model` with no answer since: which model it chose is not read.
pub fn last_model(path: &Path) -> io::Result<Option<String>> {
    let mut model = None;
    lines(path, |line| {
        if parse(line, b"<command-name>/model<").is_some_and(|d| d["type"] != "assistant") {
            model = None;
        }
        let said = parse(line, b"\"model\"").filter(answered);
        let said = said.and_then(|d| d["message"]["model"].as_str().map(String::from));
        model = said.or(model.take());
        true
    })?;
    Ok(model)
}

/// How long a transcript goes unwritten before its last message counts
/// without a stop.
const IDLE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// One Claude transcript. A response is written as one line per content
/// block, and the earlier lines can carry partial usage, so the last line
/// of each message id counts (lane-stats). A message is final once a line
/// of it has a `stop_reason`, a later message has begun, or the file has
/// been idle for [`IDLE`].
fn claude_file(path: &Path, source: &'static str, base: Value, scan: &mut Scan) -> io::Result<()> {
    #[derive(Default)]
    struct Msg {
        usage: Option<Value>,
        model: Option<Value>,
        stopped: bool,
        at: Option<String>,
    }
    let mut order: Vec<String> = Vec::new();
    let mut msgs: HashMap<String, Msg> = HashMap::new();
    lines(path, |line| {
        let Some(d) = parse(line, b"\"assistant\"") else {
            return true;
        };
        if d.get("type").and_then(Value::as_str) != Some("assistant") {
            return true;
        }
        let m = d.get("message").unwrap_or(&Value::Null);
        let Some(id) = str_at(m, "id").or_else(|| str_at(&d, "uuid")) else {
            return true;
        };
        let msg = msgs.entry(id.to_string()).or_insert_with(|| {
            order.push(id.to_string());
            Msg {
                at: str_at(&d, "timestamp").map(String::from),
                ..Msg::default()
            }
        });
        msg.usage = m.get("usage").filter(|u| u.is_object()).cloned();
        msg.model = m.get("model").cloned();
        msg.stopped |= m.get("stop_reason").is_some_and(|s| !s.is_null());
        true
    })?;
    // A transcript idle past IDLE is done, so its last message stays as it
    // is (an interrupt or a killed subagent never writes a stop).
    let idle = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|e| e > IDLE));
    for (i, id) in order.iter().enumerate() {
        let msg = &msgs[id];
        if !msg.stopped && !idle && i + 1 == order.len() {
            scan.pending += 1;
            continue;
        }
        let u = msg.usage.as_ref();
        let n = |k: &str| u.and_then(|u| u.get(k)).and_then(Value::as_u64);
        let mut fields = claude_tokens([
            n("input_tokens"),
            n("cache_read_input_tokens"),
            n("cache_creation_input_tokens"),
            n("output_tokens"),
        ]);
        fields["model"] = json!(msg.model);
        fields["raw"] = json!(u.map(counts));
        push(scan, &base, id, msg.at.clone(), source, fields);
    }
    Ok(())
}

/// R11's token fields of Anthropic's input, cache read, cache write and
/// output counts.
pub(crate) fn claude_tokens([input, read, write, output]: [Option<u64>; 4]) -> Value {
    let input_total = input.zip(read).zip(write).map(|((i, r), w)| i + r + w);
    // Anthropic counts thinking inside output_tokens and reports no
    // separate reasoning number.
    json!({
        "uncached_input": input,
        "cache_read": read,
        "cache_write": write,
        "output": output,
        "reasoning": null,
        "input_includes_cache": false,
        "output_includes_reasoning": true,
        "input_total": input_total,
        "output_total": output,
    })
}

/// R11's token fields of a Codex usage object.
pub(crate) fn codex_tokens(u: &Value) -> Value {
    let n = |k: &str| u.get(k).and_then(Value::as_u64);
    // Codex's input_tokens already holds cached_input_tokens.
    let uncached = n("input_tokens")
        .zip(n("cached_input_tokens"))
        .and_then(|(i, c)| i.checked_sub(c));
    json!({
        "uncached_input": uncached,
        "cache_read": n("cached_input_tokens"),
        "cache_write": n("cache_write_input_tokens"),
        "output": n("output_tokens"),
        "reasoning": n("reasoning_output_tokens"),
        "input_includes_cache": true,
        "output_includes_reasoning": true,
        "input_total": n("input_tokens"),
        "output_total": n("output_tokens"),
    })
}

fn push(
    scan: &mut Scan,
    base: &Value,
    id: &str,
    at: Option<String>,
    source: &'static str,
    fields: Value,
) {
    let mut f = base.as_object().cloned().unwrap_or_default();
    f.insert("origin".into(), json!("transcript"));
    f.insert("message_id".into(), json!(id));
    f.extend(fields.as_object().cloned().unwrap_or_default());
    scan.usage.push(Usage {
        message_id: id.into(),
        at,
        source,
        fields: f,
    });
}

/// R13's allowlist for `raw`: the usage object's counts, and objects of
/// counts (Claude's `cache_creation`, `server_tool_use`). Strings are
/// dropped, so no text rides along, and so is `costUSD`: cost is tokens.
pub(crate) fn counts(u: &Value) -> Value {
    match u {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, v)| *k != "costUSD" && (v.is_number() || v.is_object()))
                .map(|(k, v)| (k.clone(), counts(v)))
                .collect(),
        ),
        v if v.is_number() => v.clone(),
        _ => Value::Null,
    }
}

/// `cwd` is the worktree or a folder under it.
fn under(cwd: &str, worktree: &str) -> bool {
    cwd.strip_prefix(worktree)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn str_at<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// The entries of `d`, or None when it does not exist.
fn dir(d: &Path) -> io::Result<Option<std::fs::ReadDir>> {
    match std::fs::read_dir(d) {
        Ok(r) => Ok(Some(r)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(named(d, e)),
    }
}

/// `e` with the path it is about, so a failed report says which file.
fn named(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// The name of a `<prefix><name>.jsonl` file.
fn jsonl_stem(path: &Path, prefix: &str) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    Some(
        name.strip_suffix(".jsonl")?
            .strip_prefix(prefix)?
            .to_string(),
    )
}

/// A line as JSON when it holds `needle`; a malformed line is skipped, as
/// lane-stats does.
fn parse(line: &[u8], needle: &[u8]) -> Option<Value> {
    line.windows(needle.len())
        .any(|w| w == needle)
        .then(|| serde_json::from_slice(line).ok())
        .flatten()
}

/// The first `read` that answers, over the lines holding `needle`.
fn first<T>(
    path: &Path,
    needle: &[u8],
    read: impl Fn(&Value) -> Option<T>,
) -> io::Result<Option<T>> {
    let mut out = None;
    lines(path, |line| {
        out = parse(line, needle).and_then(|d| read(&d));
        out.is_none()
    })?;
    Ok(out)
}

/// Each complete line of `path` as bytes, until `each` says stop. A last
/// line without its newline is still being written and is left for the
/// next scan. A file gone since it was listed has no lines; any other
/// failure is the caller's.
fn lines(path: &Path, mut each: impl FnMut(&[u8]) -> bool) -> io::Result<()> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(named(path, e)),
    };
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let read = reader
            .read_until(b'\n', &mut buf)
            .map_err(|e| named(path, e))?;
        if read == 0 || buf.last() != Some(&b'\n') {
            return Ok(());
        }
        if !each(&buf) {
            return Ok(());
        }
    }
}
