//! Issue #577; docs/decisions/0577-the-owners-yes-in-chat.md.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use chaperone_core::ledger::{Actor, Ledger, Refusal};
use chaperone_core::risk::orchestrates;
use chaperone_core::said::Said;
use chaperone_core::work::WorkItem;
use clap::ValueEnum;
use serde_json::Value;

use crate::checks::refuse;
use crate::cli::{ActorArgs, WaiveKind};
use crate::hook::sent_by_tool;
use crate::merge::in_agent_session;
use crate::output::CliError;
use crate::plans::Clock;

/// herdr's API methods that put text or keys into a pane.
const SENDS: &[&str] = &["agent.prompt", "agent.start", ".send_", "pane.input"];
/// The log names no pane. Text herdr sends shows in the transcript 0.3 to 1.1 s after its line.
const SENT_WITHIN: &str = "-3 seconds";

pub struct Act {
    pub what: String,
    /// When what is approved came to be: the message must be newer.
    pub since: Option<String>,
    /// Deletes data, changes production data or moves money.
    pub one_way: bool,
}

struct Message {
    id: String,
    /// None when the transcript does not say for sure.
    at: Option<String>,
    text: String,
}

pub fn owners(
    ledger: &Ledger,
    said: Option<&str>,
    remote: bool,
    actor: &Actor,
    act: &Act,
) -> Result<Option<Actor>, CliError> {
    match said {
        Some(_) if remote => Err(refuse(
            "--said is checked against this session's chat, which another machine cannot read: \
             run it in a session on that machine"
                .into(),
        )),
        Some(words) => spoken(ledger, words, act).map(Some),
        None if in_agent_session() || orchestrates(actor, None) => Err(refuse(format!(
            "{} is the owner's: once they said yes in this chat, run it with `--said \"<their \
             words>\"`",
            act.what
        ))),
        None => Ok(None),
    }
}

pub fn spoken(ledger: &Ledger, words: &str, act: &Act) -> Result<Actor, CliError> {
    let no = |why: String| {
        refuse(format!(
            "{why}. Not approved: {}. Ask the owner about it here, and pass what they type",
            act.what
        ))
    };
    let chat = std::env::var("CLAUDE_CODE_SESSION_ID").unwrap_or_default();
    let path = transcript(&chat).ok_or_else(|| {
        no("this session has no Claude Code transcript to find the owner's words in".into())
    })?;
    let (messages, spoke) = read(&path).map_err(|e| no(format!("{}: {e}", path.display())))?;
    let words = flat(words);
    let last = |from_tool| {
        let mut newest = messages.iter();
        newest.rposition(|m| sent(m) == from_tool && has(&flat(&m.text), &words))
    };
    let found = last(false)
        .or_else(|| last(true))
        .ok_or_else(|| no("no message the owner typed in this session has those words".into()))?;
    let newer = |m: &Message| {
        let at = typed_at(m)?;
        match act.since.as_ref().is_some_and(|since| at <= *since) {
            true => Err("the owner typed that before there was this to approve".to_string()),
            false => Ok(at),
        }
    };
    let typed_at = newer(&messages[found]).map_err(no)?;
    let asked_after = |first: String| spoke.iter().any(|at| first < *at && *at < typed_at);
    let mut before = messages[..found].iter().filter_map(|m| newer(m).ok());
    if act.one_way && !before.any(asked_after) {
        return Err(no(
            "this one deletes, changes production data or moves money, so it takes a second yes: \
             say what you are about to do and have the owner confirm it in a later message"
                .into(),
        ));
    }
    let through = ActorArgs::default().resolve();
    ledger.approve_with(Said {
        words,
        act: act.what.clone(),
        message: messages[found].id.clone(),
        typed_at,
        agent: through.agent,
        session: through.session,
        chat,
    });
    Ok(Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    })
}

fn transcript(chat: &str) -> Option<PathBuf> {
    if chat.is_empty() || chat.contains('/') {
        return None;
    }
    let config = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty());
    let config = config.map_or_else(
        || Some(dirs::home_dir()?.join(".claude")),
        |d| Some(d.into()),
    );
    let projects = std::fs::read_dir(config?.join("projects")).ok()?;
    let mut files = projects
        .flatten()
        .map(|p| p.path().join(format!("{chat}.jsonl")));
    files.find(|f| f.is_file())
}

/// The messages, and when the agent wrote each of its texts. Claude Code marks what a person typed
/// with the origin `human`, and what herdr typed into the pane too: [`typed_at`] tells those apart.
fn read(path: &Path) -> io::Result<(Vec<Message>, Vec<String>)> {
    let (mut messages, mut spoke) = (Vec::new(), Vec::new());
    let mut queued = HashMap::<String, Vec<String>>::new();
    // Claude Code writes some of these rows without the text.
    let mut textless = Vec::new();
    for line in BufReader::new(File::open(path)?).split(b'\n') {
        let Ok(row) = serde_json::from_slice::<Value>(&line?) else {
            continue;
        };
        if row["isSidechain"] == true || row["isMeta"] == true {
            continue;
        }
        let at = row["timestamp"].as_str().map(String::from);
        let (from, text, at) = match row["type"].as_str() {
            Some("assistant") => {
                let wrote = !text(&row["message"]["content"]).is_empty();
                spoke.extend(at.filter(|_| wrote));
                continue;
            }
            Some("queue-operation") if row["operation"] == "enqueue" => {
                match row["content"].as_str() {
                    Some(text) => queued.entry(text.into()).or_default().extend(at),
                    None => textless.extend(at),
                }
                continue;
            }
            Some("user") => {
                let text = text(&row["message"]["content"]);
                let at = match row["promptSource"] == "queued" {
                    // One taken back leaves its time behind: of two, neither is sure.
                    true => {
                        let mut times = queued.remove(&text).unwrap_or_default();
                        times.append(&mut textless);
                        times.pop().filter(|_| times.is_empty())
                    }
                    false => at,
                };
                (&row, text, at)
            }
            Some("attachment") => {
                let sent = &row["attachment"];
                let at = sent["timestamp"].as_str().map(String::from);
                let text = text(&sent["prompt"]);
                queued.remove(&text);
                (sent, text, at)
            }
            _ => continue,
        };
        if from["origin"]["kind"] == "human" && !text.starts_with("<command-") {
            messages.push(Message {
                id: row["uuid"].as_str().unwrap_or_default().into(),
                at,
                text: unpasted(&text),
            });
        }
    }
    Ok((messages, spoke))
}

fn text(content: &Value) -> String {
    let blocks = content.as_array().into_iter().flatten();
    let blocks: Vec<_> = blocks.filter_map(|b| b["text"].as_str()).collect();
    content
        .as_str()
        .map_or_else(|| blocks.join("\n"), String::from)
}

fn unpasted(text: &str) -> String {
    let mut parts = text.split("<pasted_content");
    let mut typed = parts.next().unwrap_or_default().to_string();
    for part in parts {
        typed += part
            .split_once("</pasted_content>")
            .map_or("", |(_, after)| after);
    }
    typed
}

fn typed_at(m: &Message) -> Result<String, String> {
    let unsure = |why: &str| format!("chaperone cannot tell who typed that message: {why}");
    if sent(m) {
        return Err("chaperone or an orchestrator put that message there, not the owner".into());
    }
    let at =
        m.at.clone()
            .ok_or_else(|| unsure("when it was typed is not sure, have them type it again"))?;
    let Some(socket) = std::env::var_os("HERDR_SOCKET_PATH") else {
        return match in_agent_session() {
            true => Err(unsure("HERDR_SOCKET_PATH is not set")),
            false => Ok(at),
        };
    };
    let log = Path::new(&socket).with_file_name("herdr-server.log");
    let text = std::fs::read(&log).map_err(|e| unsure(&format!("{}: {e}", log.display())))?;
    let text = String::from_utf8_lossy(&text);
    let since = Clock::new(at.clone()).and_then(|c| c.shift(SENT_WITHIN));
    let since = since.map_err(|e| unsure(&e.to_string()))?;
    // To the millisecond: herdr's are longer.
    let ms = |t: &str| t.get(..23).unwrap_or_default().to_string();
    let (since, until) = (ms(&since), ms(&at));
    if text.lines().next().is_none_or(|l| ms(l) > since) {
        return Err(unsure("herdr's log begins after it"));
    }
    let mut sends = text
        .lines()
        .filter(|l| l.contains("api.request.start") && SENDS.iter().any(|s| l.contains(s)));
    match sends.any(|l| (&since..=&until).contains(&&ms(l))) {
        true => Err(unsure(
            "herdr sent text to a pane in the 3 s before it, have them type it again",
        )),
        false => Ok(at),
    }
}

fn sent(m: &Message) -> bool {
    sent_by_tool(m.text.trim_start())
}

/// Whole words: "ok" is not in "looks".
fn has(text: &str, words: &str) -> bool {
    let inside = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    !words.is_empty()
        && text.match_indices(words).any(|(at, _)| {
            let after = &text[at + words.len()..];
            !inside(text[..at].chars().next_back()) && !inside(after.chars().next())
        })
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn merge(ledger: &Ledger, work: i64, head: Option<&str>) -> Result<Act, CliError> {
    let item = ledger.work_get(work, &ledger.now()?)??;
    let handed = ledger.work_handoffs(work)?.into_iter();
    let handed = handed.filter_map(|h| Some((h.handoff.commit?, h.created_at)));
    let handed = handed.reduce(|was, now| if was.0 == now.0 { was } else { now });
    let (commit, at) = handed.ok_or_else(|| {
        Refusal::InvalidInput(format!(
            "work item {work} has no commit handed off to approve"
        ))
    })?;
    let sha = head.unwrap_or(&commit).to_string();
    let pr = item.pr_ref.clone().unwrap_or_default();
    Ok(Act {
        what: format!("the merge of {pr} (work {work}) at {sha}"),
        since: Some(at),
        one_way: false,
    })
}

pub fn answer(ledger: &Ledger, id: i64, text: &str) -> Result<Act, CliError> {
    let asked = ledger.questions(None)?.into_iter().find(|q| q.id == id);
    let reason = asked.as_ref().and_then(|q| q.reason.as_deref());
    Ok(Act {
        what: format!("the answer \"{text}\" to question {id}"),
        one_way: reason == Some("question.one_way"),
        since: asked.map(|q| q.asked_at),
    })
}

pub fn overrule(
    ledger: &Ledger,
    (machine, id): &(Option<String>, i64),
    instead: &str,
) -> Result<Act, CliError> {
    let since = match machine {
        Some(_) => None,
        None => Some(ledger.choice(*id)??.chosen_at),
    };
    Ok(Act {
        what: format!("\"{instead}\" instead of choice {id}"),
        since,
        one_way: false,
    })
}

pub fn waiver(
    ledger: &Ledger,
    item: &WorkItem,
    kind: WaiveKind,
    limit: Option<i64>,
) -> Result<Act, CliError> {
    let kind = kind.to_possible_value();
    let kind = kind.as_ref().map_or("check", |k| k.get_name());
    let what = format!("`check waive {kind}` on work {}", item.id);
    // One yes is one recheck, or one raise of a limit.
    let last = ledger.last_said(&what)?;
    Ok(Act {
        since: last.or_else(|| Some(item.created_at.clone())),
        what: limit.map_or(what.clone(), |n| format!("{what} at {n}")),
        one_way: false,
    })
}
