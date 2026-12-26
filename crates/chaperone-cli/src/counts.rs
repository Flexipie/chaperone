use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chaperone_core::ledger::{LedgerError, Refusal};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cleanup::beside;
use crate::cli;
use crate::machines::replace;
use crate::output::{CliError, ErrorBody};

const SLOW: Duration = Duration::from_secs(1);
const MAX_FAILED_ROWS: usize = 300;
const MAX_WORDS: usize = 12;
const MAX_WORD_CHARS: usize = 24;

#[derive(Default, Serialize, Deserialize)]
struct Day {
    failed: Vec<Failed>,
    slow: Vec<Slow>,
}

#[derive(Serialize, Deserialize)]
struct Failed {
    hour: u8,
    command: String,
    code: String,
    reason: String,
    count: u64,
}

#[derive(Serialize, Deserialize)]
struct Slow {
    hour: u8,
    command: String,
    count: u64,
    longest_ms: u64,
    total_ms: u64,
}

impl Slow {
    fn add(&mut self, other: &Slow) {
        self.count += other.count;
        self.longest_ms = self.longest_ms.max(other.longest_ms);
        self.total_ms += other.total_ms;
    }
}

/// Errors are dropped: the command's own answer must never change. No lock, so it holds no command
/// up: of two at once one count can be lost, the file stays whole (#619).
pub fn record(error: Option<&CliError>, took: Duration) {
    if error.is_some() || took >= SLOW {
        let _ = add(error, took);
    }
}

fn add(error: Option<&CliError>, took: Duration) -> Option<()> {
    let (command, db) = called()?;
    if !db.is_file() {
        return None;
    }
    let slow = took >= SLOW && !command.is_empty();
    if error.is_none() && !slow {
        return None;
    }
    let sql = "SELECT strftime('%Y-%m-%d', 'now'), strftime('%H', 'now') + 0,
        strftime('%Y-%m-%d', 'now', '-29 days')";
    let clock = rusqlite::Connection::open_in_memory().ok()?;
    let (today, hour, oldest): (String, u8, String) = clock
        .query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .ok()?;

    let dir = beside(&db, ".counts");
    let file = dir.join(format!("{today}.json"));
    let mut day = match std::fs::read(&file) {
        Ok(text) => serde_json::from_slice(&text).unwrap_or_default(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let _ = std::fs::create_dir(&dir);
            remove_before(&dir, &oldest);
            Day::default()
        }
        Err(_) => return None,
    };
    if let Some(error) = error {
        let code = ErrorBody::from_cli(error).code;
        day.fail(hour, &command, code, reason(error, &command));
    }
    if slow {
        day.slow(hour, &command, took.as_millis() as u64);
    }
    replace(&file, &json!(day)).ok()
}

/// The hours from `start` to `end` (UTC). Null means not known, never 0; `commands_note` says why.
pub fn between(db: &Path, start: &str, end: &str) -> Value {
    let not_known =
        |why: String| json!({"refused": null, "slow_commands": null, "commands_note": why});
    let dir = beside(db, ".counts");
    let names = std::fs::read_dir(&dir).into_iter().flatten().flatten();
    let names = names.filter_map(|e| {
        e.file_name()
            .to_str()?
            .strip_suffix(".json")
            .map(String::from)
    });
    let Some(oldest) = names
        .min()
        .filter(|oldest| format!("{oldest}T00").as_str() < &end[..13])
    else {
        return not_known("no command was counted by then".into());
    };
    let mut refused: BTreeMap<_, u64> = BTreeMap::new();
    let mut slow: BTreeMap<String, Slow> = BTreeMap::new();
    for date in BTreeSet::from([&start[..10], &end[..10]]) {
        let file = dir.join(format!("{date}.json"));
        let read = match std::fs::read(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            read => read.and_then(|text| Ok(serde_json::from_slice::<Day>(&text)?)),
        };
        let day = match read {
            Ok(day) => day,
            Err(e) => return not_known(format!("{} cannot be read: {e}", file.display())),
        };
        let within = |hour: u8| (&start[..13]..&end[..13]).contains(&&*format!("{date}T{hour:02}"));
        for f in day.failed.into_iter().filter(|f| within(f.hour)) {
            *refused.entry((f.command, f.reason, f.code)).or_default() += f.count;
        }
        for s in day.slow.into_iter().filter(|s| within(s.hour)) {
            match slow.get_mut(&s.command) {
                Some(sum) => sum.add(&s),
                None => drop(slow.insert(s.command.clone(), s)),
            }
        }
    }
    let mut refused: Vec<_> = refused.into_iter().collect();
    refused.sort_by_key(|(_, count)| Reverse(*count));
    let refused = refused.into_iter().map(|((command, reason, code), count)| {
        json!({"command": command, "reason": reason, "code": code, "count": count})
    });
    let mut slow: Vec<_> = slow.into_values().collect();
    slow.sort_by_key(|s| Reverse(s.longest_ms));
    let slow = slow.iter().map(|s| {
        json!({"command": s.command, "count": s.count, "longest_ms": s.longest_ms,
            "total_ms": s.total_ms})
    });
    let note =
        (oldest.as_str() > &start[..10]).then(|| format!("counted only since {oldest} (UTC)"));
    json!({"refused": refused.collect::<Vec<_>>(), "slow_commands": slow.collect::<Vec<_>>(),
        "commands_note": note})
}

fn called() -> Option<(String, PathBuf)> {
    let parsed = cli::command().ignore_errors(true).try_get_matches().ok()?;
    let mut names = Vec::new();
    let mut at = &parsed;
    while let Some((name, sub)) = at.subcommand() {
        names.push(name);
        at = sub;
    }
    let db = parsed.get_one::<PathBuf>("db").cloned();
    let db = db.or_else(db_past_an_error);
    Some((names.join(" "), db.or_else(|| crate::default_db().ok())?))
}

fn db_past_an_error() -> Option<PathBuf> {
    let mut args = std::env::args_os().skip(1).take_while(|arg| arg != "--");
    while let Some(arg) = args.next() {
        if arg == "--db" {
            return args.next().map(PathBuf::from);
        }
        if let Some(path) = arg.to_str().and_then(|arg| arg.strip_prefix("--db=")) {
            return Some(path.into());
        }
    }
    None
}

fn remove_before(dir: &Path, oldest: &str) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().as_ref() < oldest {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

impl Day {
    fn fail(&mut self, hour: u8, command: &str, code: &str, mut reason: String) {
        let same = |f: &Failed, reason: &str| {
            f.hour == hour && f.command == command && f.code == code && f.reason == reason
        };
        if self.failed.len() >= MAX_FAILED_ROWS && !self.failed.iter().any(|f| same(f, &reason)) {
            reason = "other".into();
        }
        match self.failed.iter_mut().find(|f| same(f, &reason)) {
            Some(row) => row.count += 1,
            None => self.failed.push(Failed {
                hour,
                command: command.into(),
                code: code.into(),
                reason,
                count: 1,
            }),
        }
    }

    fn slow(&mut self, hour: u8, command: &str, ms: u64) {
        let new = Slow {
            hour,
            command: command.into(),
            count: 1,
            longest_ms: ms,
            total_ms: ms,
        };
        let same = |s: &&mut Slow| s.hour == hour && s.command == command;
        match self.slow.iter_mut().find(same) {
            Some(row) => row.add(&new),
            None => self.slow.push(new),
        }
    }
}

/// Never holds an argument or a quoted text: `_` stands for each (#619).
fn reason(error: &CliError, command: &str) -> String {
    match error {
        CliError::Usage { kind, .. } => kind.clone(),
        CliError::ReadOnly(_) => "read-only".into(),
        CliError::Drift(_) => "findings".into(),
        CliError::Refused(refusal) => match refusal {
            Refusal::GateDenied { gate, .. } => format!("gate {gate}"),
            Refusal::NotFound { entity, .. } | Refusal::NotFoundRef { entity, .. } => {
                format!("{entity} not found")
            }
            Refusal::LeaseHeld { .. } => "lease held".into(),
            Refusal::PipelineUnknown { .. } => "pipeline unknown".into(),
            Refusal::InvalidInput(message) | Refusal::Conflict { message, .. } => {
                fixed_words(message, &typed_values(command))
            }
        },
        CliError::Ledger(error) => match error {
            LedgerError::Missing(_) => "no ledger".into(),
            LedgerError::NotALedger(_) => "not a ledger".into(),
            LedgerError::SchemaMismatch { found, supported } if found > supported => {
                "newer ledger".into()
            }
            LedgerError::SchemaMismatch { .. } => "older ledger".into(),
            LedgerError::Sqlite(e) => match e.sqlite_error_code() {
                Some(code) => format!("sqlite {code:?}"),
                None => "sqlite".into(),
            },
            LedgerError::Io(e) => format!("io {:?}", e.kind()),
        },
        CliError::Internal(message) | CliError::Passed(ErrorBody { message, .. }) => {
            fixed_words(message, &typed_values(command))
        }
    }
}

fn typed_values(command: &str) -> Vec<String> {
    let value = |arg: String| match arg.split_once('=') {
        Some((option, value)) if option.starts_with('-') => Some(value.to_string()),
        _ if arg.starts_with('-') && !arg.contains(char::is_whitespace) => None,
        _ => Some(arg),
    };
    std::env::args_os()
        .skip(1)
        .filter_map(|arg| value(arg.to_string_lossy().trim().to_string()))
        .filter(|arg| !arg.is_empty() && !command.split(' ').any(|name| name == arg))
        .collect()
}

fn fixed_words(message: &str, typed: &[String]) -> String {
    let mut text = message.to_string();
    for value in typed.iter().filter(|v| v.contains(char::is_whitespace)) {
        text = text.replace(value.as_str(), "_");
    }
    let mut words: Vec<&str> = Vec::new();
    let mut quote = None;
    for word in text.lines().next().unwrap_or_default().split_whitespace() {
        let bare = word.trim_matches(|c| "()[],.;:".contains(c));
        let mut rest = bare;
        if quote.is_none() {
            quote = bare.chars().next().filter(|c| "'\"`".contains(*c));
            rest = &bare[quote.map_or(0, char::len_utf8)..];
        }
        let quoted = quote.is_some();
        if quote.is_some_and(|q| rest.ends_with(q)) {
            quote = None;
        }
        let fixed = !quoted && is_plain(bare) && !typed.iter().any(|v| v == bare);
        match fixed {
            true => words.push(bare),
            false if words.last() != Some(&"_") => words.push("_"),
            false => {}
        }
        if words.len() == MAX_WORDS || (quote.is_none() && word.ends_with(':')) {
            break;
        }
    }
    words.join(" ")
}

fn is_plain(word: &str) -> bool {
    let lower = |c: char| c.is_ascii_lowercase() || "-_'".contains(c);
    word.len() <= MAX_WORD_CHARS
        && (word.chars().all(lower) || word.chars().all(|c| c.is_ascii_uppercase()))
}
