//! `--said`: the owner's yes, found in what they typed in this agent
//! session's chat (#577, docs/decisions/0577-the-owners-yes-in-chat.md).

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

const YES: &[&str] = &[
    "yes",
    "y",
    "yep",
    "yeah",
    "ok",
    "okay",
    "sure",
    "go",
    "approve",
    "approved",
    "confirm",
    "confirmed",
    "lgtm",
];
/// A no, or a condition nothing here can check.
const NOT_YES: &[&str] = &[
    "no", "not", "never", "dont", "wait", "stop", "hold", "cancel", "but", "if", "unless", "until",
    "after", "before", "when", "once", "first", "later", "instead", "except",
];
const BARE_YES_WORDS: usize = 10;
/// herdr's API methods that put text or keys into a pane.
const SENDS: &[&str] = &["agent.prompt", "agent.start", ".send_", "pane.input"];
/// Text herdr sends shows in the transcript about a second later.
const SENT_WITHIN: &str = "-10 seconds";

/// The one thing the owner's words must approve.
#[derive(Default)]
pub struct Act {
    pub what: String,
    /// Any one of these names it.
    pub names: Vec<String>,
    /// All of these say what is done to it.
    pub must: Vec<String>,
    /// A merge's commit, and when it was handed off.
    pub commit: Option<(String, String)>,
    pub answer: Option<String>,
    /// It needs a second yes, to what the agent said it is about to do.
    pub twice: bool,
}

struct Message {
    id: String,
    /// When it was typed; none when the transcript does not say.
    at: Option<String>,
    text: String,
    /// The last question in the agent's text before it.
    asked: String,
}

/// The owner, by their words. With none, refused from an agent's session
/// and `None` elsewhere.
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

/// Finds `words` in the chat, and has every later write of `ledger` keep them.
pub fn spoken(ledger: &Ledger, words: &str, act: &Act) -> Result<Actor, CliError> {
    let no = |why: String| {
        refuse(format!(
            "{why}. Not approved: {}. Ask the owner in one line that a yes answers, naming exactly \
             that",
            act.what
        ))
    };
    let chat = std::env::var("CLAUDE_CODE_SESSION_ID").unwrap_or_default();
    let path = transcript(&chat).ok_or_else(|| {
        no("this session has no Claude Code transcript to find the owner's words in".into())
    })?;
    let messages = read(&path).map_err(|e| no(format!("{}: {e}", path.display())))?;
    let found = messages.iter().rposition(|m| has(&m.text, words));
    let found = found
        .filter(|_| !words.trim().is_empty())
        .ok_or_else(|| no("no message the owner typed in this session has those words".into()))?;
    let check = |m: &Message| -> Result<(bool, String), String> {
        let typed_at = typed_at(m)?;
        Ok((approves(m, act)?, typed_at))
    };
    let (named, typed_at) = check(&messages[found]).map_err(no)?;
    if act.twice && (named || !messages[..found].iter().any(|m| check(m).is_ok())) {
        return Err(no(
            "this one deletes, changes production data or moves money, so it takes a second yes: \
             say what you are about to do and have the owner confirm it in a later message"
                .into(),
        ));
    }
    let through = ActorArgs::default().resolve();
    ledger.approve_with(Said {
        words: words.into(),
        act: act.what.clone(),
        message: messages[found].id.clone(),
        typed_at,
        named,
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

/// Claude Code marks what a person typed with the origin `human`, and what
/// herdr typed into the pane too: [`typed_at`] tells those apart.
fn read(path: &Path) -> io::Result<Vec<Message>> {
    let (mut messages, mut asked, mut queued) = (Vec::new(), String::new(), HashMap::new());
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
                let said = text(&row["message"]["content"]);
                if !said.is_empty() {
                    let question = said.lines().rev().find(|l| l.contains('?'));
                    asked = question.unwrap_or_default().into();
                }
                continue;
            }
            Some("queue-operation") if row["operation"] == "enqueue" => {
                queued.extend(row["content"].as_str().map(|c| (c.to_string(), at)));
                continue;
            }
            Some("user") => {
                let text = text(&row["message"]["content"]);
                let at = match row["promptSource"] == "queued" {
                    true => queued.get(&text).cloned().flatten(),
                    false => at,
                };
                (&row, text, at)
            }
            Some("attachment") => {
                let queued = &row["attachment"];
                let at = queued["timestamp"].as_str().map(String::from);
                (queued, text(&queued["prompt"]), at)
            }
            _ => continue,
        };
        if from["origin"]["kind"] == "human" && !text.starts_with("<command-") {
            messages.push(Message {
                id: row["uuid"].as_str().unwrap_or_default().into(),
                at,
                text: unpasted(&text),
                asked: asked.clone(),
            });
        }
    }
    Ok(messages)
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

/// When the owner typed `m`, or why it may be someone else's.
fn typed_at(m: &Message) -> Result<String, String> {
    let unsure = |why: &str| format!("chaperone cannot tell who typed that message: {why}");
    if sent_by_tool(m.text.trim_start()) {
        return Err("chaperone or an orchestrator put that message there, not the owner".into());
    }
    let at =
        m.at.clone()
            .ok_or_else(|| unsure("its time is not known"))?;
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
        true => Err(unsure("herdr sent text to a pane in the 10 s before it")),
        false => Ok(at),
    }
}

/// Whether `m` approves `act` by naming it itself (`true`) or by a yes to a
/// question that does; else why not.
fn approves(m: &Message, act: &Act) -> Result<bool, String> {
    let names = |text: &str| {
        act.names.iter().filter(|n| has(text, n)).any(|n| {
            // Without the name: the 3 of `work 3` is no limit of 3.
            let rest = flat(text).replace(&flat(n), " ");
            act.must.iter().all(|w| has(&rest, w))
        })
    };
    if let Some(answer) = &act.answer {
        if names(&m.text) && has(&m.text, answer) {
            return Ok(true);
        }
        if names(&m.asked) && flat(&m.text) == flat(answer) {
            return Ok(false);
        }
    }
    let typed = words(&m.text);
    if let Some(no) = typed
        .iter()
        .find(|w| NOT_YES.contains(&&***w) || w.ends_with("n't"))
    {
        return Err(format!(
            "the owner's message has \"{no}\" in it, so it is no plain yes"
        ));
    }
    if m.text.contains('?') {
        return Err("the owner's message is a question".into());
    }
    let shas = |text: &str| -> Vec<String> {
        let sha = |w: &String| {
            (7..=40).contains(&w.len())
                && w.chars().all(|c| c.is_ascii_hexdigit())
                && w.contains(|c: char| c.is_ascii_digit())
        };
        words(text).into_iter().filter(sha).collect()
    };
    let at_commit = |text: &str| {
        act.commit.as_ref().is_none_or(|(sha, _)| {
            let named = shas(text);
            !named.is_empty() && named.iter().all(|s| sha.starts_with(s.as_str()))
        })
    };
    let handed = act.commit.as_ref().map(|(_, at)| at);
    let since = shas(&m.text).is_empty() && handed < m.at.as_ref();
    if act.answer.is_none() && names(&m.text) && (at_commit(&m.text) || since) {
        return Ok(true);
    }
    // What a yes names beside the question is another thing.
    let asked = words(&m.asked);
    let other = |w: &String| w.contains(|c: char| c.is_ascii_digit() || c == '/');
    let bare = typed.len() <= BARE_YES_WORDS
        && typed
            .iter()
            .any(|w| YES.contains(&w.as_str()) || act.must.contains(w))
        && typed.iter().all(|w| !other(w) || asked.contains(w));
    let proposed = act.answer.as_ref().is_none_or(|a| has(&m.asked, a));
    if bare && names(&m.asked) && at_commit(&m.asked) && proposed {
        return Ok(false);
    }
    Err("the owner's message neither names that nor is a yes to a question that does".into())
}

fn flat(text: &str) -> String {
    let words: Vec<_> = text.split_whitespace().collect();
    words.join(" ").replace('’', "'").to_lowercase()
}

fn words(text: &str) -> Vec<String> {
    let text = flat(text);
    let words = text.split([' ', ',', ';', '!', '(', ')']);
    let words = words.map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()));
    words.filter(|w| !w.is_empty()).map(String::from).collect()
}

/// Whether `text` has `part` whole: `o/r#1` is in neither `o/r#12` nor `my-o/r#1`.
fn has(text: &str, part: &str) -> bool {
    let (text, part) = (flat(text), flat(part));
    let inside = |c: char| c.is_alphanumeric() || "-_/#".contains(c);
    text.match_indices(&part).any(|(at, _)| {
        let mut after = text[at + part.len()..].chars();
        let joined = match after.next() {
            Some('.') => after.next().is_some_and(inside),
            next => next.is_some_and(inside),
        };
        let before = text[..at].chars().next_back();
        !joined && !before.is_some_and(|c| inside(c) || c == '.')
    })
}

/// What a person calls lane `item`.
pub fn lane_names(item: &WorkItem) -> Vec<String> {
    let ids = [format!("work {}", item.id), format!("lane {}", item.id)];
    let keys = [item.source_key.clone(), item.pr_ref.clone()];
    keys.into_iter().flatten().chain(ids).collect()
}

/// The merge of lane `work` at `head`, else at the commit it handed off.
pub fn merge(ledger: &Ledger, work: i64, head: Option<&str>) -> Result<Act, CliError> {
    let item = ledger.work_get(work, &ledger.now()?)??;
    let handed = ledger.work_handoffs(work)?.into_iter();
    let handed = handed.filter_map(|h| Some((h.handoff.commit?, h.created_at)));
    // Handed off again, a commit keeps its first time.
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
        names: lane_names(&item),
        must: vec!["merge".into()],
        commit: Some((sha, at)),
        ..Act::default()
    })
}

/// The answer to question `id`.
pub fn answer(ledger: &Ledger, id: i64, text: &str) -> Result<Act, CliError> {
    let asked = ledger.questions(None)?.into_iter().find(|q| q.id == id);
    let one_way = asked.is_some_and(|q| q.reason.as_deref() == Some("question.one_way"));
    let no = words(text).first().is_some_and(|w| w == "no");
    Ok(Act {
        what: format!("the answer \"{text}\" to question {id}"),
        names: vec![format!("question {id}")],
        answer: Some(text.into()),
        twice: one_way && !no,
        ..Act::default()
    })
}

/// `check waive <kind>` of lane `item`, with its `--lines` or `--rounds`.
pub fn waiver(item: &WorkItem, kind: WaiveKind, limit: Option<i64>) -> Act {
    let kind = kind.to_possible_value();
    let kind = kind.as_ref().map_or("check", |k| k.get_name());
    let limit = limit.map(|n| n.to_string());
    let shown = limit
        .as_deref()
        .map_or(String::new(), |n| format!(" at {n}"));
    Act {
        what: format!("`check waive {kind}`{shown} on work {}", item.id),
        names: lane_names(item),
        must: [Some(kind.to_string()), limit]
            .into_iter()
            .flatten()
            .collect(),
        ..Act::default()
    }
}
