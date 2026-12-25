//! `chaperone plans`: what is left on every account the owner listed, read
//! from what each tool prints (cli-contract.md, `plans`).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::child;
use chaperone_core::ledger::{Ledger, LedgerError, Refusal};
use chaperone_core::usage::PlanTokens;
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::output::{CliError, Outcome};

const TOOL_TIMEOUT: Duration = Duration::from_secs(30);
/// Another machine's `plans` waits [`TOOL_TIMEOUT`] for its own tools.
const MACHINE_TIMEOUT: Duration = Duration::from_secs(45);
const TOKEN_DAYS: u32 = 7;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    machine: String,
    #[serde(default)]
    account: Vec<Account>,
    #[serde(default)]
    team_command: Vec<String>,
    #[serde(default)]
    remote: Vec<Remote>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Account {
    tool: Tool,
    name: String,
    #[serde(default)]
    shared: bool,
    config_dir: Option<PathBuf>,
    team_user: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remote {
    machine: String,
    command: Vec<String>,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Tool {
    Claude,
    Codex,
    Cursor,
    Google,
}

impl Tool {
    /// Its names: in a row, in the team command's answer, in the ledger.
    fn names(self) -> [&'static str; 3] {
        match self {
            Tool::Claude => ["claude"; 3],
            Tool::Codex => ["codex"; 3],
            Tool::Cursor => ["cursor"; 3],
            Tool::Google => ["google", "gemini", "agy"],
        }
    }
}

/// An account's windows, or why they could not be read.
type Reading = Result<Vec<Value>, String>;

pub fn run(
    ledger: &Ledger,
    db: &Path,
    as_json: bool,
    max_age: u32,
    local: bool,
) -> Result<Outcome, CliError> {
    let mut config = config(&db.with_file_name("plans.toml"))?;
    let unasked = match local {
        true => std::mem::take(&mut config.remote),
        false => Vec::new(),
    };
    let kept = db.with_file_name("plans-last.json");
    let last: Vec<Value> = std::fs::read(&kept)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let clock = Clock::new(ledger.now()?)?;
    let recent = |r: &&Value| max_age > 0 && clock.age(r).is_some_and(|a| a <= max_age.into());
    let earlier = |tool: &str, name: &str| {
        let same = |r: &&Value| {
            r["machine"] == config.machine.as_str() && r["tool"] == tool && r["name"] == name
        };
        last.iter().find(same)
    };
    let of = |r: &Remote| {
        let same = |row: &&Value| row["machine"] == r.machine.as_str();
        last.iter().filter(same).cloned().collect::<Vec<Value>>()
    };

    let (readings, remotes) = std::thread::scope(|s| {
        let is_due = |a: &&Account| earlier(a.tool.names()[0], &a.name).filter(recent).is_none();
        let team = (config.account.iter().filter(is_due))
            .any(|a| a.team_user.is_some())
            .then(|| s.spawn(|| team(&config.team_command)));
        let own: Vec<_> = (config.account.iter())
            .map(|a| (is_due(&a) && a.team_user.is_none()).then(|| s.spawn(|| own(a, &clock.now))))
            .collect();
        let remotes: Vec<_> = (config.remote.iter())
            .map(|r| (!of(r).iter().any(|r| recent(&r))).then(|| s.spawn(|| remote(r))))
            .collect();
        let team = team.map(|t| joined(t.join()));
        let readings: Vec<Option<Reading>> = (config.account.iter().zip(own))
            .map(|(a, own)| match (own, &a.team_user) {
                (Some(own), _) => Some(joined(own.join())),
                (None, Some(user)) if is_due(&a) => Some(match team.as_ref()? {
                    Ok(rows) => team_reading(rows, user, a.tool, &clock),
                    Err(e) => Err(e.clone()),
                }),
                _ => None,
            })
            .collect();
        let remotes: Vec<_> = (remotes.into_iter())
            .map(|r| r.map(|r| joined(r.join())))
            .collect();
        (readings, remotes)
    });

    let clock = Clock::new(ledger.now()?)?;
    let spent = ledger.usage_by_plan(&clock.shift(&format!("-{TOKEN_DAYS} days"))?)?;
    let mut rows = Vec::new();
    for (a, reading) in config.account.iter().zip(readings) {
        let tool = a.tool.names()[0];
        let mut row = row(&config.machine, Some(tool), Some(&a.name));
        row["shared"] = json!(a.shared);
        row["lane_tokens"] = json!(
            spent
                .iter()
                .find(|t| spent_on(t, a, &config.account))
                .map(tokens)
        );
        match (reading, earlier(tool, &a.name)) {
            (Some(Ok(windows)), _) => {
                row["windows"] = json!(windows);
                row["read_at"] = json!(clock.now);
            }
            (other, old) => {
                if let Some(old) = old {
                    row["windows"] = old["windows"].clone();
                    row["read_at"] = old["read_at"].clone();
                }
                row["error"] = json!(other.and_then(Result::err));
            }
        }
        rows.push(row);
    }
    for t in &spent {
        if !config
            .account
            .iter()
            .any(|a| spent_on(t, a, &config.account))
        {
            let mut row = row(&config.machine, Some(&t.cli), None);
            row["lane_tokens"] = tokens(t);
            row["error"] = json!(match &t.account {
                Some(name) => format!("lanes ran on {name}, which plans.toml does not list"),
                None => "these lanes named no account listed here".into(),
            });
            rows.push(row);
        }
    }
    for (r, answer) in config.remote.iter().zip(remotes) {
        match answer {
            Some(Ok(answer)) => rows.extend(answer),
            None => rows.extend(of(r)),
            Some(Err(error)) => {
                let mut old = of(r);
                if old.is_empty() {
                    old.push(row(&r.machine, None, None));
                }
                for row in &mut old {
                    row["error"] = json!(error);
                }
                rows.extend(old);
            }
        }
    }
    let unasked: Vec<Value> = unasked.iter().flat_map(of).collect();
    let read = rows.iter().filter(|r| !r["tool"].is_null());
    let known: Vec<&Value> = read.chain(&unasked).collect();
    if let Err(e) = keep(&kept, &json!(known)) {
        eprintln!("chaperone: {} not written: {e}", kept.display());
    }
    for row in &mut rows {
        row["age_secs"] = json!(clock.age(row));
    }
    if as_json {
        return crate::work::items(rows);
    }
    Ok(Outcome::Lines(table(&rows, &clock)))
}

fn config(path: &Path) -> Result<Config, CliError> {
    let refuse = |why: String| {
        let at = path.display();
        CliError::from(Refusal::InvalidInput(format!(
            "{at}: {why}; it lists the accounts `chaperone plans` reads (docs/cli-contract.md)"
        )))
    };
    let text = std::fs::read_to_string(path).map_err(|e| refuse(e.to_string()))?;
    let config: Config = toml::from_str(&text).map_err(|e| refuse(e.to_string()))?;
    if config.team_command.is_empty() && config.account.iter().any(|a| a.team_user.is_some()) {
        return Err(refuse("team_user needs a team_command".into()));
    }
    if config.remote.iter().any(|r| r.command.is_empty()) {
        return Err(refuse("a remote needs a command".into()));
    }
    Ok(config)
}

fn keep(path: &Path, rows: &Value) -> std::io::Result<()> {
    let tmp = path.with_extension(std::process::id().to_string());
    std::fs::write(&tmp, rows.to_string())?;
    std::fs::rename(tmp, path)
}

fn joined<T>(read: std::thread::Result<Result<T, String>>) -> Result<T, String> {
    read.unwrap_or_else(|_| Err("the read stopped".into()))
}

/// A row with nothing read; no `name` for what is no listed account.
fn row(machine: &str, tool: Option<&str>, name: Option<&str>) -> Value {
    json!({
        "machine": machine, "tool": tool, "name": name, "shared": false,
        "windows": [], "read_at": null, "error": null, "lane_tokens": null,
    })
}

/// Whether `t` was spent on `a`. The ledger names an account only for
/// Claude: another CLI's tokens are on this machine's only account of it.
fn spent_on(t: &PlanTokens, a: &Account, all: &[Account]) -> bool {
    t.cli == a.tool.names()[2]
        && match a.tool {
            Tool::Claude => t.account.as_ref() == Some(&a.name),
            _ => all.iter().filter(|o| o.tool == a.tool).count() == 1,
        }
}

fn tokens(t: &PlanTokens) -> Value {
    let mut tokens = t.tokens.clone();
    tokens.insert("days".into(), json!(TOKEN_DAYS));
    tokens.into()
}

fn window(name: &str, left: f64, resets_at: Option<String>, one_model: bool) -> Value {
    let left = (left * 10.0).round() / 10.0;
    json!({"name": name, "left_percent": left, "resets_at": resets_at, "one_model": one_model})
}

fn own(a: &Account, now: &str) -> Reading {
    let clock = Clock::new(now.into()).map_err(|e| e.to_string())?;
    match a.tool {
        Tool::Claude => claude(a.config_dir.as_deref(), &clock),
        Tool::Codex => codex(&clock),
        Tool::Google => google(),
        Tool::Cursor => Err("the Cursor CLI has no command that prints what is left".into()),
    }
}

fn claude(config_dir: Option<&Path>, clock: &Clock) -> Reading {
    let mut cmd = Command::new("claude");
    cmd.args(["-p", "--no-session-persistence", "--setting-sources", ""])
        .args(["--strict-mcp-config", "/usage"])
        .current_dir(std::env::temp_dir())
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("TZ", "UTC");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("ANTHROPIC_") {
            cmd.env_remove(key);
        }
    }
    if let Some(dir) = config_dir {
        if !dir.is_dir() {
            return Err(format!("{} is not a folder", dir.display()));
        }
        cmd.env("CLAUDE_CONFIG_DIR", dir);
    }
    let text = child::output("claude /usage", &mut cmd, TOOL_TIMEOUT, "")?;
    let mut windows = Vec::new();
    for line in text.lines().filter_map(|l| l.strip_prefix("Current ")) {
        let Some((name, rest)) = line.split_once(": ") else {
            continue;
        };
        let used = rest.split_once("% used").and_then(|(n, _)| n.parse().ok());
        let Some(used) = used else { continue };
        let used: f64 = used;
        let resets = rest.split_once("resets ").map_or("", |(_, r)| r);
        let resets = resets.split(" (").next().unwrap_or_default();
        let (name, one_model) = match name {
            "session" => ("5 h", false),
            "week (all models)" => ("week", false),
            other => (other, true),
        };
        windows.push(window(
            name,
            100.0 - used,
            clock.reset(resets, "+0 days"),
            one_model,
        ));
    }
    if !windows.iter().any(|w| w["name"] == "week") {
        return Err("claude /usage named no week limit; is this account signed in?".into());
    }
    Ok(windows)
}

/// `codex app-server` stops when its stdin closes, so the shell holds it
/// open until the answer.
fn codex(clock: &Clock) -> Reading {
    const ASK: &str = r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"chaperone","version":"0"}}}
{"method":"initialized"}
{"id":2,"method":"account/rateLimits/read"}
"#;
    let script = format!(
        "command -v codex >/dev/null || {{ echo 'codex is not installed' >&2; exit 127; }}
         {{ cat; sleep {}; }} | codex app-server",
        TOOL_TIMEOUT.as_secs()
    );
    let mut cmd = Command::new("sh");
    cmd.args(["-c", &script]).current_dir(std::env::temp_dir());
    let (tx, rx) = std::sync::mpsc::channel();
    let watch = Box::new(move |line: &[u8]| {
        let v: Value = serde_json::from_slice(line).unwrap_or_default();
        v["id"] != 2 || tx.send(v).is_err()
    });
    let until = Instant::now() + TOOL_TIMEOUT;
    let done = child::run_watched(&mut cmd, Some(ASK.as_bytes()), until, watch, 1 << 20);
    let Ok(answer) = rx.try_recv() else {
        return Err(match done {
            Ok(done) => String::from_utf8_lossy(&done.err).trim().to_string(),
            Err(child::Failed::TimedOut) => {
                format!("codex app-server: no answer in {}s", TOOL_TIMEOUT.as_secs())
            }
            Err(child::Failed::Spawn(e) | child::Failed::Wait(e)) => format!("codex: {e}"),
        });
    };
    let limits = &answer["result"]["rateLimits"];
    let mut windows = Vec::new();
    for w in [&limits["primary"], &limits["secondary"]] {
        let Some(used) = w["usedPercent"].as_f64() else {
            continue;
        };
        let name = match w["windowDurationMins"].as_i64() {
            Some(300) => "5 h".to_string(),
            Some(10080) => "week".into(),
            Some(43200) => "month".into(),
            Some(mins) => format!("{} h", mins / 60),
            None => "limit".into(),
        };
        let resets = w["resetsAt"].as_i64().and_then(|at| clock.epoch(at));
        windows.push(window(&name, 100.0 - used, resets, false));
    }
    if windows.is_empty() {
        let why = answer["error"]["message"].as_str();
        return Err(format!(
            "codex: {}",
            why.unwrap_or("no limit in its answer")
        ));
    }
    Ok(windows)
}

fn google() -> Reading {
    let args = ["usage", "--json"];
    let text = child::cli("agy", OsStr::new("agy"), &args, TOOL_TIMEOUT, "")?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("agy usage: {e}"))?;
    let groups = v["command"]["data"]["groups"].as_array();
    let gemini = groups.and_then(|g| g.iter().find(|g| g["name"] == "Gemini Models"));
    let windows: Vec<Value> = (gemini.and_then(|g| g["buckets"].as_array()))
        .into_iter()
        .flatten()
        .filter_map(|b| {
            let name = match b["window"].as_str()? {
                "weekly" => "week",
                "5h" => "5 h",
                other => other,
            };
            let left = 100.0 * b["remaining_fraction"].as_f64()?;
            let resets = b["reset_time"].as_str().map(String::from);
            Some(window(name, left, resets, false))
        })
        .collect();
    if windows.is_empty() {
        return Err("agy usage named no Gemini limit".into());
    }
    Ok(windows)
}

fn team(command: &[String]) -> Result<Vec<Value>, String> {
    let args: Vec<&str> = command[1..].iter().map(String::as_str).collect();
    let text = child::cli(
        &command[0],
        OsStr::new(&command[0]),
        &args,
        TOOL_TIMEOUT,
        "",
    )?;
    serde_json::from_str(&text).map_err(|e| format!("the team command: {e}"))
}

fn team_reading(rows: &[Value], user: &str, tool: Tool, clock: &Clock) -> Reading {
    let left = (rows.iter())
        .find(|r| r["user"] == user && r["tool"] == tool.names()[1])
        .map(|r| &r["left"])
        .ok_or_else(|| format!("the team command does not list {user}"))?;
    let windows: Vec<Value> = (left["Ok"].as_array().into_iter().flatten())
        .filter_map(|w| {
            let resets = clock.reset(w["resets"].as_str().unwrap_or_default(), "utc");
            let one_model = w["one_model"] == true;
            Some(window(
                w["name"].as_str()?,
                w["percent"].as_f64()?,
                resets,
                one_model,
            ))
        })
        .collect();
    match (windows.is_empty(), &left["Err"]) {
        (false, _) => Ok(windows),
        (true, Value::Null) => Err(format!("the team command has no reading for {user}")),
        (true, why) => Err(format!("the team command: {why}")),
    }
}

/// Another machine's own rows, under the name this machine gives it:
/// `--local`, so two machines that name each other do not call in a circle.
fn remote(r: &Remote) -> Result<Vec<Value>, String> {
    let name = &r.machine;
    let mut cmd = Command::new(&r.command[0]);
    cmd.args(&r.command[1..])
        .arg("--local")
        .current_dir(std::env::temp_dir());
    let text = child::output(name, &mut cmd, MACHINE_TIMEOUT, "").map_err(|e| {
        let said = e
            .find('{')
            .and_then(|at| serde_json::from_str(&e[at..]).ok());
        let said = said.and_then(|v: Value| Some(v["error"]["message"].as_str()?.to_string()));
        said.map_or(e, |said| format!("{name}: {said}"))
    })?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{name}: {e}"))?;
    let rows = v["data"]["items"].as_array();
    let rows = rows.ok_or_else(|| format!("{name}: no rows in its answer"))?;
    Ok(rows
        .iter()
        .filter(|row| row.is_object())
        .cloned()
        .map(|mut row| {
            row["machine"] = json!(name);
            row
        })
        .collect())
}

/// SQLite's date functions around one `now` (RFC 3339 UTC).
pub(crate) struct Clock {
    now: String,
    sql: Connection,
}

impl Clock {
    pub(crate) fn new(now: String) -> Result<Clock, LedgerError> {
        let sql = Connection::open_in_memory()?;
        Ok(Clock { now, sql })
    }

    pub(crate) fn shift(&self, by: &str) -> Result<String, LedgerError> {
        let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, ?2)";
        Ok(self.sql.query_row(sql, [&self.now, by], |r| r.get(0))?)
    }

    fn epoch(&self, at: i64) -> Option<String> {
        let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', ?1, 'unixepoch')";
        self.sql.query_row(sql, [at], |r| r.get(0)).ok()
    }

    /// Seconds from `now` to `at`, negative when it has passed.
    fn until(&self, at: &str) -> Option<i64> {
        let sql = "SELECT CAST(round((julianday(?1) - julianday(?2)) * 86400) AS INTEGER)";
        (self
            .sql
            .query_row(sql, [at, self.now.as_str()], |r| r.get(0)))
        .ok()
    }

    fn age(&self, row: &Value) -> Option<i64> {
        Some((-self.until(row["read_at"].as_str()?)?).max(0))
    }

    /// `Dec 29, 9:50pm`, `Dec 30 at 4pm` or `Jan 11` as RFC 3339: the first
    /// such time not over a day past, since the tools leave out the year.
    /// `zone` is the SQLite modifier that takes the text's zone to UTC.
    fn reset(&self, text: &str, zone: &str) -> Option<String> {
        let text = text.replace(',', "").replace(" at ", " ");
        let mut words = text.split_whitespace();
        let month = "JanFebMarAprMayJunJulAugSepOctNovDec".find(words.next()?)? / 3 + 1;
        let day: u32 = words.next()?.parse().ok()?;
        let (hour, minute) = match words.next() {
            None => (0, 0),
            Some(time) => {
                let (clock, pm) = match time.strip_suffix("pm") {
                    Some(clock) => (clock, 12),
                    None => (time.strip_suffix("am")?, 0),
                };
                let (h, m) = clock.split_once(':').unwrap_or((clock, "0"));
                (h.parse::<u32>().ok()? % 12 + pm, m.parse::<u32>().ok()?)
            }
        };
        let rest = format!("-{month:02}-{day:02} {hour:02}:{minute:02}");
        let sql = "SELECT at FROM (
               SELECT strftime('%Y-%m-%dT%H:%M:%SZ', (strftime('%Y', ?1) + n) || ?2, ?3) AS at
               FROM (SELECT -1 AS n UNION ALL SELECT 0 UNION ALL SELECT 1))
             WHERE at > strftime('%Y-%m-%dT%H:%M:%SZ', ?1, '-1 day') ORDER BY at LIMIT 1";
        (self
            .sql
            .query_row(sql, params![self.now, rest, zone], |r| r.get(0)))
        .ok()
    }
}

fn span(secs: i64) -> String {
    match secs {
        ..60 => "under 1m".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h{:02}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d{}h", secs / 86400, secs % 86400 / 3600),
    }
}

fn count(n: &Value) -> String {
    match n.as_f64() {
        None => "?".into(),
        Some(n) if n >= 1e6 => format!("{:.1}M", n / 1e6),
        Some(n) => format!("{:.0}k", n / 1e3),
    }
}

fn table(rows: &[Value], clock: &Clock) -> Vec<String> {
    let cells: Vec<[String; 5]> = rows.iter().map(|r| cells(r, clock)).collect();
    let width = |i: usize| cells.iter().map(|c| c[i].chars().count()).max();
    let widths: Vec<usize> = (0..5).map(|i| width(i).unwrap_or(0)).collect();
    let line = |c: &[String; 5]| {
        let padded = c.iter().zip(&widths).map(|(c, w)| format!("{c:<w$}"));
        padded.collect::<Vec<_>>().join("  ").trim_end().to_string()
    };
    cells.iter().map(line).collect()
}

fn cells(row: &Value, clock: &Clock) -> [String; 5] {
    let text = |k: &str| row[k].as_str().unwrap_or_default().to_string();
    let mut account = format!(
        "{} {}",
        text("tool"),
        row["name"].as_str().unwrap_or("(none named)")
    );
    if row["shared"] == true {
        account += " (shared)";
    }
    let windows = row["windows"].as_array().map_or(&[][..], Vec::as_slice);
    let left: Vec<String> = (windows.iter())
        .map(|w| {
            let resets = w["resets_at"].as_str().and_then(|at| clock.until(at));
            let resets = match resets {
                None => "reset time unknown".into(),
                Some(secs) if secs <= 0 => "has reset since".into(),
                Some(secs) => format!("resets in {}", span(secs)),
            };
            let name = w["name"].as_str().unwrap_or("?");
            format!(
                "{name} {:.0}% left, {resets}",
                w["left_percent"].as_f64().unwrap_or(0.0)
            )
        })
        .collect();
    let left = match left.is_empty() {
        true => "not known".into(),
        false => left.join("; "),
    };
    let mut read = match clock.age(row) {
        None => "never read".into(),
        Some(secs) if secs < 60 && row["error"].is_null() => "read now".into(),
        Some(secs) => format!("read {} ago", span(secs)),
    };
    if let Some(e) = row["error"].as_str() {
        let why: Vec<&str> = e.split_whitespace().collect();
        read += &format!(", cannot be read: {}", why.join(" "));
    }
    let t = &row["lane_tokens"];
    let tokens = match t.is_object() {
        false => "no lane tokens recorded".into(),
        true => format!(
            "lanes in {}d: {} in, {} cached, {} out",
            t["days"],
            count(&json!(
                t["uncached_input"].as_f64().unwrap_or(0.0)
                    + t["cache_write"].as_f64().unwrap_or(0.0)
            )),
            count(&t["cache_read"]),
            count(&t["output"]),
        ),
    };
    [text("machine"), account, left, tokens, read]
}

#[cfg(test)]
mod tests {
    use super::Clock;

    #[test]
    fn a_reset_without_a_year_is_the_next_one() {
        let at = |now: &str, text: &str| {
            let clock = Clock::new(now.into()).unwrap();
            clock.reset(text, "+0 days")
        };
        let december = "2026-12-23T17:00:00.000Z";
        for (text, want) in [
            ("Dec 29, 9:50pm", Some("2026-12-29T21:50:00Z")),
            ("Dec 30 at 12am", Some("2026-12-30T00:00:00Z")),
            ("Dec 23 at 12:05pm", Some("2026-12-23T12:05:00Z")),
            ("Jan 11", Some("2027-01-11T00:00:00Z")),
            ("", None),
            ("soon", None),
        ] {
            assert_eq!(at(december, text).as_deref(), want, "{text}");
        }
        let new_year = at("2027-01-01T00:10:00.000Z", "Dec 31 at 11:50pm");
        assert_eq!(new_year.as_deref(), Some("2026-12-31T23:50:00Z"));
    }
}
