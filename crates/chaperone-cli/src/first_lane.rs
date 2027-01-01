//! What cannot be read is a finding, never a pass.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use chaperone_core::child;
use chaperone_core::ledger::Ledger;
use serde_json::{Value, json};

use crate::checks::{executable, none_here};
use crate::lanes::herdr_agents;
use crate::old_hooks;
use crate::output::{CliError, Outcome};
use crate::plugin::installed_hooks;
use crate::worktree::{Error, commands_in, declares};

const TIMEOUT: Duration = Duration::from_secs(30);

pub fn run(ledger: &Ledger, db: &Path) -> Result<Outcome, CliError> {
    let on = ledger
        .orchestrators()?
        .into_iter()
        .map(|o| (o.repo, o.path));
    let queue = ledger.queue()?.repos.into_iter().map(|(r, q)| (r, q.path));
    let repos: BTreeMap<String, String> = on
        .chain(queue)
        .map(|(r, path)| (r.to_lowercase(), path))
        .collect();
    let mut findings = Vec::new();
    let mut add = |file: Option<&Path>, kind: &str, message: String| {
        findings.push(json!({ "file": file, "line": null, "kind": kind, "message": message }));
    };
    if !repos.is_empty() {
        for (cli, fix) in [("gh", "gh auth login"), ("claude", "claude auth login")] {
            let status = child::cli(cli, OsStr::new(cli), &["auth", "status"], TIMEOUT, "");
            if let Err(e) = status {
                add(
                    None,
                    "login",
                    format!("{cli} is not logged in (`{fix}`): {e}"),
                );
            }
        }
    }
    if installed_hooks().is_some() {
        match herdr_agents() {
            Ok((agents, _)) => {
                let agents = agents.as_array().map_or(&[][..], Vec::as_slice);
                for row in old_hooks::rows(ledger, db, agents)? {
                    let text = |k: &str| row[k].as_str().unwrap_or_default();
                    add(None, "hooks", format!("{}: {}", text("key"), text("why")));
                }
            }
            Err(e) => {
                let why = format!("which open sessions run on older hooks is not known: {e}");
                add(None, "hooks", why);
            }
        }
    }
    let trusted = claude_projects();
    for (repo, path) in &repos {
        let dir = Path::new(path);
        if !dir.is_dir() {
            add(Some(dir), "checkout", format!("{repo}: no checkout here"));
            continue;
        }
        let trust =
            |p: &Value, d: &Path| p[&*d.to_string_lossy()]["hasTrustDialogAccepted"] == true;
        match &trusted {
            // Claude Code takes the trust of a folder above too.
            Ok(p) if dir.ancestors().any(|d| trust(p, d)) => {}
            Ok(_) => {
                let why = format!(
                    "{repo}: Claude Code does not trust this folder: run `claude` in it once"
                );
                add(Some(dir), "trust", why);
            }
            Err(e) => add(Some(dir), "trust", format!("{repo}: {e}")),
        }
        match tools(dir) {
            Ok(missing) => {
                for why in missing {
                    add(Some(dir), "tool", format!("{repo}: {why}"));
                }
            }
            Err(Error::Invalid(e) | Error::Internal(e)) => {
                add(Some(dir), "profile", format!("{repo}: {e}"));
            }
        }
    }
    if findings.is_empty() {
        return Ok(Outcome::One(json!({ "repos": repos })));
    }
    Err(CliError::Drift(findings))
}

fn claude_projects() -> Result<Value, String> {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let file = dir
        .or_else(dirs::home_dir)
        .unwrap_or_default()
        .join(".claude.json");
    let bad = |e: String| format!("{}: {e}", file.display());
    let text = std::fs::read(&file).map_err(|e| bad(e.to_string()))?;
    let mut state: Value = serde_json::from_slice(&text).map_err(|e| bad(e.to_string()))?;
    Ok(state["projects"].take())
}

fn tools(dir: &Path) -> Result<Vec<String>, Error> {
    let (git, deadline) = (Path::new("git"), Instant::now() + TIMEOUT);
    let (mut commands, mut stops) = (Vec::new(), BTreeSet::new());
    for table in ["tests", "smoke"] {
        if table == "tests" || declares(git, dir, table, deadline)? {
            let tests = commands_in(git, dir, table, deadline)?.tests;
            let (suites, not_run) = tests.suites_here();
            if tests.commands.is_empty() && suites.is_empty() {
                stops.insert(none_here(table, &json!(not_run)));
            }
            commands.extend(suites);
            commands.extend(tests.commands.into_iter().chain(tests.changed));
        }
    }
    let missing = commands.iter().filter_map(|c| lacks(dir, c));
    stops.extend(missing);
    Ok(stops.into_iter().collect())
}

fn lacks(dir: &Path, argv: &[String]) -> Option<String> {
    if !executable(dir, &argv[0]) {
        return Some(format!("{} is not on PATH", argv[0]));
    }
    let words = &argv[usize::from(argv[0] == "env")..];
    let at = words.iter().position(|w| !w.contains('='))?;
    let (tool, args) = (&words[at], &words[at + 1..]);
    if tool.starts_with('-') {
        return None;
    }
    if !executable(dir, tool) {
        return Some(format!("{tool} is not on PATH"));
    }
    let mut args = args.iter();
    let sub = loop {
        match args.next()?.as_str() {
            "--color" | "--config" | "--explain" | "-C" | "-Z" => _ = args.next(),
            option if option.starts_with(['+', '-']) => {}
            sub => break sub,
        }
    };
    if tool != "cargo" {
        return None;
    }
    // The checkout's own toolchain, never installed by asking.
    let mut list = Command::new("cargo");
    list.arg("--list")
        .current_dir(dir)
        .env("RUSTUP_AUTO_INSTALL", "0");
    match child::output("cargo --list", &mut list, TIMEOUT, "") {
        Ok(known)
            if known
                .lines()
                .any(|l| l.split_whitespace().next() == Some(sub)) =>
        {
            None
        }
        Ok(_) => Some(format!("cargo has no `{sub}`")),
        Err(e) => Some(e),
    }
}
