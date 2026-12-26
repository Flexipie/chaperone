//! Switches off the user's own tool servers, plugins and skills for a lane's Claude sessions.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chaperone_core::git::{self, Failure};
use chaperone_graph::{ClaudeTools, claude_tools};
use serde_json::{Map, Value, json};

use crate::output::{CliError, ErrorBody};
use crate::plans::lane_claude;

const FILE: &str = ".claude/settings.local.json";
const OURS: &str = "chaperone-lane-settings.json";
const TIMEOUT: Duration = Duration::from_secs(5);
/// The marketplace name Claude Code gives the claude.ai account's plugins.
const SYNCED: &str = "@synced";

pub fn write(db: &Path, wt: &Path, repo: Option<&str>) -> Result<(), String> {
    settle(db, wt, repo)
        .map_err(|why| format!("{FILE} not written, so the lane loads all your tools: {why}"))
}

fn settle(db: &Path, wt: &Path, repo: Option<&str>) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    let call = |args: &[&str]| match git::git(Path::new("git"), wt, args, deadline, 64 * 1024) {
        Ok((out, _)) => Ok(String::from_utf8_lossy(&out).into_owned()),
        Err(Failure::Other(e)) => Err(e),
        Err(_) => Err(format!("git {} gave no answer", args[0])),
    };
    let paths = call(&[
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-dir",
        "--git-common-dir",
        "--git-path",
        "info/exclude",
    ])?;
    let paths: Vec<_> = paths.lines().map(Path::new).collect();
    let [root, git_dir, common, exclude] = paths[..] else {
        return Err("git rev-parse did not name the worktree".into());
    };
    if git_dir == common {
        return Err(
            "it is not a linked worktree, and your own sessions there would read it".into(),
        );
    }
    let file = root.join(FILE);
    if [root.join(".claude"), file.clone()]
        .iter()
        .any(|p| p.is_symlink())
    {
        return Err("it is behind a symlink".into());
    }
    if !call(&["ls-files", "--", &file.to_string_lossy()])?.is_empty() {
        return Err("git tracks it".into());
    }
    let said = |e: CliError| ErrorBody::from_cli(&e).message;
    let mut keep = claude_tools(Path::new("git"), root, deadline).map_err(|e| said(e.into()))?;
    let (owners, dirs) = lane_claude(db, repo).map_err(said)?;
    keep.add(owners);
    let mut settings = object(&file)?;
    let ours = git_dir.join(OURS);
    drop_keys(&mut settings, &object(&ours)?, |now, put| now == put);
    let mut lean = lean(root, &keep, &dirs)?;
    drop_keys(&mut lean, &settings, |_, _| true);
    fill(&mut settings, lean.clone());
    let failed = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(root.join(".claude")).map_err(failed)?;
    ignore(exclude).map_err(failed)?;
    save(&file, &settings).map_err(failed)?;
    save(&ours, &lean).map_err(failed)
}

fn lean(root: &Path, keep: &ClaudeTools, dirs: &[PathBuf]) -> Result<Map<String, Value>, String> {
    let repo = object(&root.join(".claude/settings.json"))?;
    let servers = object(&root.join(".mcp.json"))?;
    let servers = servers.get("mcpServers").and_then(Value::as_object);
    let servers = servers.into_iter().flat_map(Map::keys);
    let mut allowed = Vec::new();
    for name in servers.chain(&keep.mcp_servers) {
        // code.claude.com/docs/en/managed-mcp: an allowed `serverName` has no other character.
        if !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        {
            return Err(format!("Claude Code cannot allow a server named {name:?}"));
        }
        allowed.push(json!({ "serverName": name }));
    }

    let (mut skills, mut plugins) = (Map::new(), Map::new());
    for dir in dirs {
        let user = object(&dir.join("settings.json"))?;
        for name in enabled(&user) {
            if !name.starts_with("chaperone@")
                && !keep.plugins.contains(name)
                && !enabled(&repo).any(|n| n == name)
            {
                plugins.insert(name.clone(), json!(false));
            }
        }
        let own = dir.join("skills");
        let mut names = folders(&own)?;
        names.retain(|n| n != "synced");
        for account in folders(&own.join("synced"))? {
            let synced = folders(&own.join("synced").join(account))?;
            names.extend(synced.iter().map(|n| format!("anthropic-skills:{n}")));
        }
        for name in names {
            let ships = root.join(".claude/skills").join(&name).is_dir();
            if !ships && !keep.skills.contains(&name) {
                skills.insert(name, json!("off"));
            }
        }
    }
    let mut lean = Map::from_iter([
        ("allowedMcpServers".into(), json!(allowed)),
        // Claude Code can keep no claude.ai connector, nor a plugin's own server, by name (#641).
        ("disableClaudeAiConnectors".into(), json!(true)),
        ("disableBundledSkills".into(), json!(!keep.bundled_skills)),
        ("skillOverrides".into(), Value::Object(skills)),
        ("enabledPlugins".into(), Value::Object(plugins)),
    ]);
    if !keep.plugins.iter().any(|p| p.ends_with(SYNCED)) {
        lean.insert("syncClaudeAiPlugins".into(), json!(false));
    }
    Ok(lean)
}

fn save(file: &Path, settings: &Map<String, Value>) -> std::io::Result<()> {
    let new = file.with_extension(std::process::id().to_string());
    std::fs::write(&new, serde_json::to_vec_pretty(settings)?)?;
    std::fs::rename(new, file)
}

fn drop_keys(
    map: &mut Map<String, Value>,
    by: &Map<String, Value>,
    hit: fn(&Value, &Value) -> bool,
) {
    map.retain(|key, value| match (value, by.get(key)) {
        (Value::Object(value), Some(Value::Object(by))) => {
            value.retain(|k, v| !by.get(k).is_some_and(|b| hit(v, b)));
            true
        }
        (value, Some(by)) => !hit(value, by),
        (_, None) => true,
    });
}

fn fill(into: &mut Map<String, Value>, from: Map<String, Value>) {
    for (key, new) in from {
        match (into.get_mut(&key), new) {
            (Some(Value::Object(old)), Value::Object(new)) => old.extend(new),
            (_, new) => {
                into.insert(key, new);
            }
        }
    }
}

fn enabled(settings: &Map<String, Value>) -> impl Iterator<Item = &String> {
    let plugins = settings.get("enabledPlugins").and_then(Value::as_object);
    let plugins = plugins.into_iter().flatten();
    plugins
        .filter(|(_, on)| **on == json!(true))
        .map(|(n, _)| n)
}

fn object(file: &Path) -> Result<Map<String, Value>, String> {
    let bad = |e: String| format!("{}: {e}", file.display());
    match std::fs::read(file) {
        Ok(text) => serde_json::from_slice(&text).map_err(|e| bad(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(bad(e.to_string())),
    }
}

fn folders(dir: &Path) -> Result<Vec<String>, String> {
    let bad = |e: std::io::Error| format!("{}: {e}", dir.display());
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(bad)?,
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(bad)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() && !name.starts_with('.') {
            names.push(name);
        }
    }
    Ok(names)
}

fn ignore(exclude: &Path) -> std::io::Result<()> {
    let line = format!("/{FILE}");
    let text = match std::fs::read_to_string(exclude) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        text => text?,
    };
    if text.lines().any(|l| l == line) {
        return Ok(());
    }
    if let Some(dir) = exclude.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let gap = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(exclude)?;
    file.write_all(format!("{gap}{line}\n").as_bytes())
}
