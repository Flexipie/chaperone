//! Issue #577; docs/decisions/0577-the-owners-yes-in-chat.md.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chaperone_core::checks::{
    ATTEMPTS_WAIVER, RECHECK_WAIVER, ROUNDS_WAIVER, SECOND_REVIEW_WAIVER, SIZE_WAIVER,
};
use chaperone_core::ledger::{Actor, EventKind, Ledger, LedgerError, Refusal};
use chaperone_core::questions::{Answer, Question};
use chaperone_core::queue::{approves, approving};
use chaperone_core::risk::orchestrates;
use chaperone_core::said::Said;
use clap::parser::ValueSource;
use clap::{ArgMatches, Command, FromArgMatches, ValueEnum};
use serde_json::{Value, json};

use crate::checks::refuse;
use crate::cli::{
    self, ActorArgs, CheckCmd, Cli, Cmd, DecisionCmd, FindingCmd, OverturnKind, QueueCmd,
    WaiveKind, WorkCmd,
};
use crate::decision;
use crate::hook::sent_by_tool;
use crate::machines::{Machines, Remote, SAID_FLAG};
use crate::merge::{NAMELESS, from_another, in_agent_session};
use crate::output::{CliError, Outcome};
use crate::plans::Clock;
use crate::work::resolve_repo;

/// herdr's API methods that put text or keys into a pane.
const SENDS: &[&str] = &["agent.prompt", "agent.start", ".send_", "pane.input"];
/// The log names no pane. Text herdr sends shows in the transcript 0.3 to 1.1 s after its line.
const SENT_WITHIN: &str = "-3 seconds";

static SPOKEN: OnceLock<Said> = OnceLock::new();

/// Commands only the owner runs; [`open_to_agents`] says which an agent may run without words.
pub const OWNERS: &[&str] = &[
    "answer",
    "approve",
    "bots pause",
    "bots resume",
    "bots run",
    "check overturn",
    "check waive",
    "decision add",
    "decision replace",
    "decision withdraw",
    "finding answer",
    "finding dispute",
    "finding overturn",
    "finding waive",
    "merge",
    "overrule",
    "queue add",
    "queue direct",
    "queue full-send",
    "queue level",
    "queue limit",
    "queue pause",
    "queue resume",
    "step",
    "work go-on",
    "work merged",
    "work rate",
    "work ready",
];

const WHOSE: &[&str] = &["the owner", "has held", "only the lane"];

pub struct Asked {
    pub said: Option<String>,
    question: Option<i64>,
    checked: bool,
    who: ActorArgs,
    typed: String,
}

impl Asked {
    pub fn of(mut cmd: &Command, mut m: &ArgMatches) -> Asked {
        let mut typed = Vec::new();
        while let Some((name, sub)) = m.subcommand() {
            typed.push(name.to_string());
            cmd = cmd.find_subcommand(name).unwrap_or(cmd);
            m = sub;
        }
        for arg in cmd.get_arguments() {
            let id = arg.get_id().as_str();
            let given = m.value_source(id) == Some(ValueSource::CommandLine);
            if !given
                || [
                    "said",
                    "asked",
                    "said_stdin",
                    "agent",
                    "actor_agent",
                    "session",
                ]
                .contains(&id)
            {
                continue;
            }
            typed.extend(arg.get_long().map(|long| format!("--{long}")));
            if arg.get_action().takes_values() {
                let values = m.get_raw(id).into_iter().flatten();
                typed.extend(values.map(|v| v.to_string_lossy().into_owned()));
            }
        }
        let text = |id| m.try_get_one::<String>(id);
        // `queue add --agent` is the lane's.
        let agent = text("actor_agent").or_else(|_| text("agent"));
        let own = |found: Result<Option<&String>, _>| found.ok().flatten().cloned();
        Asked {
            typed: typed.join(" "),
            said: own(text("said")),
            question: m.try_get_one("asked").ok().flatten().copied(),
            checked: m.try_get_one("said_stdin").ok().flatten() == Some(&true),
            who: ActorArgs {
                agent: own(agent),
                session: own(text("session")),
            },
        }
    }

    /// The command ran: a repo's question it was asked in waits no more. A merge that only joined a
    /// merge queue may be dropped there, and is then tried again on the same yes.
    pub fn ran(&self, db: &Path, done: &Outcome) {
        let queued = matches!(done, Outcome::One(out) if out["done_by"] == "queued");
        if let (false, Some(id), Some(owner)) = (queued, self.question, owner())
            && let Ok(ledger) = Ledger::open(db)
        {
            // The command is done either way; at worst its orchestrator is asked to decide on it.
            let _ = ledger.repo_answer_used(&owner, id);
        }
    }

    pub fn yes(&self) -> bool {
        self.said.is_some() || self.question.is_some() || self.checked
    }
}

struct Act {
    what: String,
    /// When what is approved came to be: the message must be newer.
    since: Option<String>,
    /// When each decision there ended, and the message that ended it, which may also add one.
    ended: Vec<(String, Option<String>)>,
    /// Deletes data, changes production data or moves money.
    one_way: bool,
}

impl Act {
    fn too_old(&self, at: &str, message: Option<&str>) -> Option<&'static str> {
        if self.since.as_deref().is_some_and(|since| at <= since) {
            return Some("before there was this to approve");
        }
        let after = |(ended, by): &(String, Option<String>)| {
            at <= ended.as_str() && (message.is_none() || message != by.as_deref())
        };
        (self.ended.iter().any(after))
            .then_some("before a decision there was replaced or withdrawn")
    }
}

struct Message {
    id: String,
    /// None when the transcript does not say for sure.
    at: Option<String>,
    text: String,
}

pub fn owner() -> Option<Actor> {
    SPOKEN.get().map(|_| Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    })
}

pub fn by(by: Option<&str>) -> Option<&str> {
    SPOKEN.get().map_or(by, |_| Some("owner"))
}

pub fn open(db: &Path) -> Result<Ledger, LedgerError> {
    let ledger = Ledger::open(db)?;
    if let Some(said) = SPOKEN.get() {
        ledger.approve_with(said.clone());
    }
    Ok(ledger)
}

/// The threads that were opened after the owner's words, or at a time GitHub did not give.
pub fn unseen(threads: &[(String, Option<String>)]) -> Vec<String> {
    let Some(said) = SPOKEN.get() else {
        return Vec::new();
    };
    let new = |at: &Option<String>| at.as_ref().is_none_or(|at| said.typed_at <= *at);
    let new = threads.iter().filter(|(_, at)| new(at));
    new.map(|(says, _)| says.clone()).collect()
}

pub fn refusal(what: &str) -> CliError {
    refuse(format!(
        "`{what}` is the owner's, and only the owner has an agent run it: once they said yes in \
         this chat, run it with `--said \"<their words>\"`, or ask them with `chaperone ask ... -- \
         <this command>` and run it with `--asked <question id>`"
    ))
}

/// Whether an agent's session asks, which needs the owner's words for what is theirs.
pub fn by_agent(who: &ActorArgs) -> bool {
    in_agent_session() || orchestrates(&who.resolve(), None)
}

pub fn check(db: &Path, cmd: &Cmd, asked: &Asked) -> Result<(), CliError> {
    if !asked.yes() {
        let name = cmd.write_name();
        if matches!(cmd, Cmd::Queue { .. } | Cmd::Bots { .. })
            && name.is_some_and(|n| n != "queue run")
        {
            asked.who.or_owner()?;
        }
        let name = name.filter(|n| OWNERS.contains(n));
        let kept = name.filter(|_| !open_to_agents(cmd));
        return match kept {
            Some(name) if by_agent(&asked.who) => {
                asked.who.or_owner()?;
                Err(refusal(name))
            }
            _ => Ok(()),
        };
    }
    if asked.checked {
        let said = sent_here(&Ledger::open(db)?, db, cmd, &asked.typed)?;
        let _ = SPOKEN.set(said);
        return Ok(());
    }
    if let Some(words) = &asked.said
        && let Some((act, machine)) = act_there(db, cmd)?
    {
        let mut said = spoken(words, &act, Vec::new())?;
        said.machine = Some(machine);
        let _ = SPOKEN.set(said);
        return Ok(());
    }
    here(db, cmd)?;
    let ledger = Ledger::open(db)?;
    let there = decided_there(db, cmd)?;
    let (mut act, machine) = match there {
        Some((act, machine)) => (act, Some(machine)),
        None => (act(&ledger, cmd, &asked.typed)?, None),
    };
    if let Cmd::Decision(cmd) = cmd {
        act.ended = decision::ended(&ledger, &Machines::load(db)?, cmd)?;
    }
    // Its act names the commit, so the same one again is the same use.
    let used = match cmd {
        Cmd::Merge { .. } | Cmd::Approve { .. } => None,
        _ => ledger.last_said(&act.what)?,
    };
    let asks = shown(&act.what, &asked.typed);
    let mine = ledger.asked_by(&ActorArgs::default().resolve())?;
    let mut said = match (&asked.said, asked.question) {
        (_, Some(id)) => answered(&mine, id, &act, &asks, used)?,
        (words, _) => {
            let yeses = mine.iter().filter_map(|q| yes(q, &act, &asks, &used).ok());
            let yeses = yeses.map(|a| a.at.clone()).collect();
            spoken(words.as_deref().unwrap_or_default(), &act, yeses)?
        }
    };
    said.machine = machine;
    let _ = SPOKEN.set(said);
    Ok(())
}

pub fn passed_on() -> Option<&'static Said> {
    SPOKEN.get()
}

/// The act of a decision another machine keeps, as that one names it, and this machine's name. When
/// the words were used is that one's to say: its ledger has what was decided there.
fn decided_there(db: &Path, cmd: &Cmd) -> Result<Option<(Act, String)>, CliError> {
    let Cmd::Decision(cmd) = cmd else {
        return Ok(None);
    };
    let machines = Machines::load(db)?;
    let Some((_, args, _)) = decision::there(&machines, cmd)? else {
        return Ok(None);
    };
    let argv = std::iter::once("chaperone".into()).chain(args);
    let m = cli::command().try_get_matches_from(argv);
    let m = m.map_err(|e| CliError::from_clap(&e))?;
    let act = Act {
        what: format!("`{}`", Asked::of(&cli::command(), &m).typed),
        since: None,
        ended: Vec::new(),
        one_way: false,
    };
    Ok(Some((act, machines.machine)))
}

fn act_there(db: &Path, cmd: &Cmd) -> Result<Option<(Act, String)>, CliError> {
    let named = |machine: &Option<String>| Machines::named(db, machine.as_deref());
    Ok(match cmd {
        Cmd::Answer { id, text, .. } => match named(&id.0)? {
            Some((here, remote)) => Some((asked_there(&remote, id.1, text)?, here.machine)),
            None => None,
        },
        Cmd::Approve { work, machine, .. } | Cmd::Merge { work, machine, .. } => {
            match named(machine)? {
                Some((here, remote)) => Some((handed_there(&remote, cmd, *work)?, here.machine)),
                None => None,
            }
        }
        Cmd::Step {
            outcome, pr, step, ..
        } => named(&pr.0)?.map(|(here, _)| {
            let act = Act {
                what: step_act(outcome, &pr.1, step),
                since: None,
                ended: Vec::new(),
                one_way: false,
            };
            (act, here.machine)
        }),
        _ => None,
    })
}

fn step_act(outcome: &str, pr: &str, step: &str) -> String {
    format!("`step {outcome} {pr} {}`", flat(step))
}

fn handed_there(remote: &Remote, cmd: &Cmd, work: i64) -> Result<Act, CliError> {
    let (pr, handoffs) = remote.handed_off(work)?;
    let (what, since) = merge(cmd, work, pr, newest(handoffs))?;
    Ok(Act {
        what,
        since,
        ended: Vec::new(),
        one_way: false,
    })
}

fn asked_there(remote: &Remote, id: i64, text: &str) -> Result<Act, CliError> {
    let none = format!("that machine lists no question {id} that waits for an answer");
    let row = match remote.question(id)? {
        Some(row) => row,
        None => (remote.stored_answer(id))
            .map_err(|_| refuse(format!("{none}: it may already be answered")))?,
    };
    let Some(asked_at) = row["asked_at"].as_str() else {
        return Err(refuse(match row["answer"].as_str() {
            Some(first) => format!("question {id} there is already answered, {first}"),
            None => format!("{none}, and has stored none for it"),
        }));
    };
    Ok(answering(
        id,
        text,
        Some((asked_at.into(), row["reason"].as_str())),
    ))
}

fn sent_here(ledger: &Ledger, db: &Path, cmd: &Cmd, typed: &str) -> Result<Said, CliError> {
    let no = |why: String| refuse(format!("{SAID_FLAG}: {why}, so nothing was done"));
    if !from_another() {
        return Err(no("only another machine's chaperone passes it".into()));
    }
    let said: Said = serde_json::from_reader(io::stdin()).map_err(|e| no(e.to_string()))?;
    let mut act = act(ledger, cmd, typed)?;
    if said.machine.is_none() || said.act != act.what {
        return Err(no(format!("the words are not for {}", act.what)));
    }
    if let Cmd::Decision(cmd) = cmd {
        act.ended = decision::ended(ledger, &Machines::load(db)?, cmd)?;
    }
    // Two machines' clocks: no difference between them is allowed for (#682).
    if let Some(why) = act.too_old(&said.typed_at, said.message.as_deref()) {
        return Err(no(match cmd {
            Cmd::Answer { .. } => "the words are older than the question".into(),
            _ => format!("the owner typed that {why}"),
        }));
    }
    if let Cmd::Decision(_) = cmd {
        // By the message or the question: the other machine's clock may be ahead of this one's.
        let same = json!({"said.act": said.act, "said.machine": said.machine,
            "said.message": said.message, "said.question": said.question});
        if let Some(at) = ledger.last_at((EventKind::DecisionRecorded, None, same))? {
            return Err(no(format!(
                "the owner's yes was already used for this at {at}"
            )));
        }
    }
    Ok(said)
}

fn here(db: &Path, cmd: &Cmd) -> Result<(), CliError> {
    let machine = match cmd {
        Cmd::Queue { machine, .. }
        | Cmd::Bots { machine, .. }
        | Cmd::Merge { machine, .. }
        | Cmd::Approve { machine, .. } => machine.as_deref(),
        Cmd::Answer { id, .. } | Cmd::Overrule { id, .. } => id.0.as_deref(),
        Cmd::Step { pr, .. } => pr.0.as_deref(),
        _ => None,
    };
    if machine.is_some() && !matches!(Machines::named(db, machine), Ok(None)) {
        let instead = match cmd {
            Cmd::Merge { .. } | Cmd::Approve { .. } | Cmd::Step { .. } => {
                "ask them in this chat, and pass what they type with `--said \"<their words>\"`"
            }
            _ => "run it in a session on that machine",
        };
        return Err(refuse(format!(
            "the owner's yes is in this session's chat or this machine's ledger, which another \
             machine cannot read: {instead}"
        )));
    }
    Ok(())
}

/// The owner reads it beside the lane's question.
pub fn asks_for(
    ledger: &Ledger,
    db: &Path,
    command: &[String],
    options: &[String],
) -> Result<String, CliError> {
    let typed = command.iter().skip_while(|w| *w == "chaperone");
    let argv = std::iter::once("chaperone").chain(typed.map(String::as_str));
    let usage = |e: clap::Error| CliError::from_clap(&e);
    let m = cli::command().try_get_matches_from(argv).map_err(usage)?;
    let cmd = Cli::from_arg_matches(&m).map_err(usage)?.cmd;
    let owners = |c: &Cmd| c.write_name().is_some_and(|n| OWNERS.contains(&n));
    let cmd = cmd.filter(owners).ok_or_else(|| {
        refuse("the command after `--` is not one kept for the owner: it needs no yes".into())
    })?;
    if !options.is_empty() && options.iter().filter(|o| says_yes(o)).count() != 1 {
        return Err(refuse(
            "with a command, exactly one --option starts with \"yes\": the one that lets it run"
                .into(),
        ));
    }
    here(db, &cmd)?;
    let typed = Asked::of(&cli::command(), &m).typed;
    let act = match decided_there(db, &cmd)? {
        Some((act, _)) => act,
        None => act(ledger, &cmd, &typed)?,
    };
    Ok(shown(&act.what, &typed))
}

/// What a yes allows, with the flags `what` leaves out: a waiver's kind, why a merge goes over threads.
fn shown(what: &str, typed: &str) -> String {
    match what.contains(typed) {
        true => what.into(),
        false => format!("{what}, by `{typed}`"),
    }
}

pub fn says_yes(option: &str) -> bool {
    starts_with(option, "yes")
}

pub fn starts_with(text: &str, word: &str) -> bool {
    let mut words = text.split(|c: char| !c.is_alphanumeric());
    let first = words.find(|w| !w.is_empty());
    first.is_some_and(|w| w.eq_ignore_ascii_case(word))
}

fn yes<'a>(
    q: &'a Question,
    act: &Act,
    asks: &str,
    used: &Option<String>,
) -> Result<&'a Answer, String> {
    let id = q.id;
    match &q.act {
        None => return Err(format!("question {id} was asked without a command")),
        Some(other) if other != asks => {
            return Err(format!("question {id} asked for something else: {other}"));
        }
        _ => {}
    }
    let answer = q.answer.as_ref();
    let answer = answer.ok_or_else(|| format!("question {id} is not answered yet"))?;
    if !answer.owners {
        return Err(format!(
            "chaperone cannot tell that the owner answered question {id}: it counts from the UI or \
             their own terminal, and what they typed in this chat goes with --said"
        ));
    }
    let text = |t: &str| flat(t).to_lowercase();
    let mut options = q.options.iter();
    let picked = options.find(|o| text(o) == text(&answer.text));
    if picked.is_some_and(|o| !says_yes(o)) || !approves(&answer.text) {
        return Err(format!(
            "the owner answered question {id} with \"{}\": only its yes option, or an answer that \
             starts with {}, lets the command run",
            answer.text,
            approving()
        ));
    }
    let older = |than: &Option<String>| than.as_ref().is_some_and(|at| answer.at <= *at);
    if let Some(over) = &q.over {
        return Err(format!("the answer to question {id} {over}"));
    }
    if older(used) {
        return Err(format!("the answer to question {id} was already used"));
    }
    if let Some(why) = act.too_old(&answer.at, None) {
        return Err(format!("the owner answered question {id} {why}"));
    }
    Ok(answer)
}

fn answered(
    mine: &[Question],
    id: i64,
    act: &Act,
    asks: &str,
    used: Option<String>,
) -> Result<Said, CliError> {
    let no = |why: String| {
        refuse(format!(
            "{why}. Not approved: {}. Ask the owner with `chaperone ask ... -- <this command>`, \
             and pass that question's id once they answered",
            asks
        ))
    };
    let q = mine.iter().find(|q| q.id == id).ok_or_else(|| {
        no(format!(
            "question {id} is not one this session asked on an open lane it holds, or an \
             orchestrator asked of the repo it is the orchestrator of"
        ))
    })?;
    let answer = yes(q, act, asks, &used).map_err(no)?;
    let mut others = mine.iter().filter_map(|q| yes(q, act, asks, &used).ok());
    let one_way = act.one_way || q.reason.as_deref() == Some("question.one_way");
    if one_way && !others.any(|first| first.at < q.asked_at) {
        return Err(no(
            "this one is one-way, so it takes a second yes: say what you are about to do, in a \
             question asked after that answer"
                .into(),
        ));
    }
    let through = ActorArgs::default().resolve();
    Ok(Said {
        words: answer.text.clone(),
        act: act.what.clone(),
        message: None,
        question: Some(id),
        typed_at: answer.at.clone(),
        agent: through.agent,
        session: through.session,
        chat: None,
        machine: None,
    })
}

pub fn hint(e: CliError, name: Option<&str>, asked: &Asked) -> CliError {
    let owners = name.is_some_and(|n| OWNERS.contains(&n));
    let whose = |why: &str| WHOSE.iter().any(|w| why.contains(w)) && !why.contains("--said");
    match e {
        CliError::Refused(Refusal::InvalidInput(why)) if why == NAMELESS => {
            let words = match name {
                Some("answer") => {
                    ". The owner's words go with `chaperone answer <machine>:<id> \"<answer>\" \
                     --said \"<their words>\"`, run where they typed them"
                }
                Some("queue add" | "queue pause" | "queue resume") => "",
                _ if owners => {
                    ". What the owner typed in this session's chat goes with `--said \"<their words>\"`"
                }
                _ => "",
            };
            refuse(format!("`{}` {why}{words}", name.unwrap_or("chaperone")))
        }
        CliError::Refused(Refusal::InvalidInput(why))
            if owners && !asked.yes() && in_agent_session() && whose(&why) =>
        {
            refuse(format!(
                "{why}. Once the owner said yes to it in this chat, run it with `--said \"<their words>\"`, \
                 or to the question you asked for it, with `--asked <question id>`"
            ))
        }
        e => e,
    }
}

/// One of [`OWNERS`] that is not here is kept from an agent without words.
fn open_to_agents(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::Answer { .. }
        | Cmd::Approve { .. }
        | Cmd::Merge { .. }
        | Cmd::Check(CheckCmd::Overturn { .. })
        | Cmd::Work(WorkCmd::Merged { .. } | WorkCmd::Rate { .. } | WorkCmd::Ready { .. }) => true,
        Cmd::Check(CheckCmd::Waive { kind, .. }) => !matches!(kind, WaiveKind::SecondReview),
        Cmd::Finding(FindingCmd::Waive(w)) => {
            w.by.as_deref() != Some("owner") || !in_agent_session()
        }
        Cmd::Finding(FindingCmd::Answer(_) | FindingCmd::Dispute(_) | FindingCmd::Overturn(_)) => {
            true
        }
        Cmd::Queue { cmd, .. } => match cmd {
            QueueCmd::Add {
                direct,
                approve,
                full_send,
                ..
            } => !direct && !approve && !full_send,
            QueueCmd::FullSend { state, .. } => !state,
            QueueCmd::Pause { orchestrator, .. } | QueueCmd::Resume { orchestrator, .. } => {
                orchestrator.is_none()
            }
            QueueCmd::Limit { .. } => true,
            _ => false,
        },
        _ => false,
    }
}

fn spoken(words: &str, act: &Act, yeses: Vec<String>) -> Result<Said, CliError> {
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
        match act.too_old(&at, Some(&m.id)) {
            Some(why) => Err(format!("the owner typed that {why}")),
            None => Ok(at),
        }
    };
    let typed_at = newer(&messages[found]).map_err(no)?;
    let asked_after = |first: String| spoke.iter().any(|at| first < *at && *at < typed_at);
    let before = messages[..found].iter().filter_map(|m| newer(m).ok());
    let mut before = before.chain(yeses);
    if act.one_way && !before.any(asked_after) {
        return Err(no(
            "this one deletes, changes production data or moves money, so it takes a second yes: \
             say what you are about to do and have the owner confirm it in a later message"
                .into(),
        ));
    }
    let through = ActorArgs::default().resolve();
    Ok(Said {
        words,
        act: act.what.clone(),
        message: Some(messages[found].id.clone()),
        question: None,
        typed_at,
        agent: through.agent,
        session: through.session,
        chat: Some(chat),
        machine: None,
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

fn answering(id: i64, text: &str, asked: Option<(String, Option<&str>)>) -> Act {
    let (since, reason) = asked.unzip();
    Act {
        what: format!("the answer \"{text}\" to question {id}"),
        since,
        ended: Vec::new(),
        one_way: reason.flatten() == Some("question.one_way"),
    }
}

fn act(ledger: &Ledger, cmd: &Cmd, typed: &str) -> Result<Act, CliError> {
    let as_typed = || {
        let what = format!("`{typed}`");
        let last = ledger.last_said(&what)?;
        Ok::<_, CliError>((what, last))
    };
    let (what, since) = match cmd {
        Cmd::Approve { work, .. } | Cmd::Merge { work, .. } => {
            let item = ledger.work_get(*work, &ledger.now()?)??;
            let (what, at) = merge(cmd, *work, item.pr_ref, handed(ledger, *work)?)?;
            let ended = ledger.approval_ended(*work)?;
            let ended = ended.map(|id| ledger.event_at(id)).transpose()?.flatten();
            (what, at.max(ended))
        }
        Cmd::Answer { id, text, .. } => {
            let id = id.1;
            let asked = ledger.questions(None)?.into_iter().find(|q| q.id == id);
            let asked = asked.as_ref();
            let asked = asked.map(|q| (q.asked_at.clone(), q.reason.as_deref()));
            return Ok(answering(id, text, asked));
        }
        Cmd::Overrule { id, instead, .. } => (
            format!("\"{instead}\" instead of choice {}", id.1),
            Some(ledger.choice(id.1)??.chosen_at),
        ),
        Cmd::Check(CheckCmd::Waive {
            kind,
            work,
            lines,
            rounds,
            ..
        }) => {
            let what = format!("`check waive {}` on work {work}", name(kind));
            // One yes is one recheck, or one raise of a limit.
            let since = match ledger.last_said(&what)? {
                Some(at) => at,
                None => created(ledger, *work)?,
            };
            let check = match kind {
                WaiveKind::Size => SIZE_WAIVER.0,
                WaiveKind::Rounds => ROUNDS_WAIVER.0,
                WaiveKind::Review => ATTEMPTS_WAIVER.0,
                WaiveKind::Recheck => RECHECK_WAIVER.0,
                WaiveKind::SecondReview => SECOND_REVIEW_WAIVER.0,
            };
            let fields = json!({"check": check, "reason": "overturned"});
            let overturned = ledger.last_at((EventKind::CheckFinished, Some(*work), fields))?;
            let limit = lines.or(*rounds).map(|n| format!(" at {n}"));
            (
                what + &limit.unwrap_or_default(),
                overturned.max(Some(since)),
            )
        }
        Cmd::Check(CheckCmd::Overturn { kind, work, .. }) => {
            let check = match kind {
                OverturnKind::Size => SIZE_WAIVER.0,
            };
            let waived = (
                EventKind::CheckFinished,
                Some(*work),
                json!({"check": check}),
            );
            (
                format!("`check overturn {}` on work {work}", name(kind)),
                ledger.last_at(waived)?,
            )
        }
        Cmd::Finding(cmd) => {
            let (to, f) = match cmd {
                FindingCmd::Dispute(f) => ("dispute", f),
                FindingCmd::Answer(f) => ("answer", f),
                FindingCmd::Overturn(f) => ("overturn", f),
                FindingCmd::Waive(w) => ("waive", &w.finding),
                FindingCmd::Label(_) | FindingCmd::List { .. } => {
                    let (what, since) = as_typed()?;
                    return Ok(Act {
                        what,
                        since,
                        ended: Vec::new(),
                        one_way: false,
                    });
                }
            };
            let lane = ledger.finding_lane(f.event, &f.key)?;
            let lane = lane.ok_or_else(|| Refusal::NotFoundRef {
                entity: "finding",
                reference: format!("{}/{}", f.event, f.key),
            })?;
            let what = format!("`finding {to} {} {}` on work {lane}", f.event, f.key);
            let moved = json!({"check_event_id": f.event, "finding_key": f.key});
            let last = ledger.last_at((EventKind::FindingUpdated, None, moved))?;
            (what, last.max(ledger.event_at(f.event)?))
        }
        Cmd::Work(WorkCmd::GoOn { id, .. }) => {
            let held = (EventKind::SessionHeld, None, json!({"work": id}));
            (format!("`work go-on {id}`"), ledger.last_at(held)?)
        }
        Cmd::Work(WorkCmd::Ready { id, yes, no, .. }) => {
            let flag = match (yes, no) {
                (true, _) => "--yes",
                (_, true) => "--no",
                _ => "--clear",
            };
            let (commit, at) = match handed(ledger, *id)? {
                Some((commit, at)) => (commit, at),
                None => ("no commit".into(), created(ledger, *id)?),
            };
            let what = format!("`work ready {id} {flag}` at {commit}");
            let set = (EventKind::LaneReadyOverridden, Some(*id), json!({}));
            (what, ledger.last_at(set)?.max(Some(at)))
        }
        Cmd::Work(WorkCmd::Rate { id, rating, .. }) => {
            let item = ledger.work_get(*id, &ledger.now()?)??;
            let pr = item.pr_ref.unwrap_or_default();
            let merged = (EventKind::PrMerged, Some(*id), json!({"pr": pr}));
            let rated = (
                EventKind::AttentionRecorded,
                Some(*id),
                json!({"type": "rated"}),
            );
            let since = ledger.last_at(merged)?.max(ledger.last_at(rated)?);
            (format!("`work rate {id} {rating}`"), since)
        }
        Cmd::Step {
            outcome, pr, step, ..
        } => {
            let merged_at = ledger.step_merged_at(&pr.1, step)?;
            (step_act(outcome, &pr.1, step), merged_at)
        }
        Cmd::Work(WorkCmd::Merged { id, pr, .. }) => {
            let since = created(ledger, *id)?;
            (format!("`work merged {id} --pr {pr}`"), Some(since))
        }
        Cmd::Decision(DecisionCmd::Replace { id, .. } | DecisionCmd::Withdraw { id, .. }) => {
            (as_typed()?.0, ledger.event_at(id.1)?)
        }
        Cmd::Queue { cmd, .. } => match queued(ledger, cmd)? {
            Some(act) => act,
            None => as_typed()?,
        },
        _ => as_typed()?,
    };
    Ok(Act {
        what,
        since,
        ended: Vec::new(),
        one_way: false,
    })
}

type Queued = Option<(String, Option<String>)>;

fn queued(ledger: &Ledger, cmd: &QueueCmd) -> Result<Queued, CliError> {
    Ok(Some(match cmd {
        QueueCmd::Add {
            key,
            direct,
            approve,
            full_send,
            ..
        } if *direct || *approve || *full_send => {
            let flags = [
                (direct, " --direct"),
                (approve, " --approve"),
                (full_send, " --full-send"),
            ];
            let given: String = (flags.iter().filter(|(on, _)| **on))
                .map(|(_, flag)| *flag)
                .collect();
            let since = match full_send {
                true => switched(ledger, key)?,
                false => None,
            };
            (format!("`queue add {key}{given}`"), since)
        }
        QueueCmd::Add { .. } => {
            return Err(refuse(
                "--said goes with --direct, --approve or --full-send".into(),
            ));
        }
        QueueCmd::Direct { key, .. } => {
            let mut items = ledger.queue()?.items.into_iter();
            let item = items.find(|i| i.key.eq_ignore_ascii_case(key));
            (format!("`queue direct {key}`"), item.map(|i| i.added_at))
        }
        QueueCmd::FullSend { state, lane, .. } => {
            let state = if *state { "on" } else { "off" };
            let target = ledger.full_send_target(lane)??;
            let since = switched(ledger, &target.key)?.max(Some(target.since));
            (format!("`queue full-send {state} {}`", target.key), since)
        }
        QueueCmd::Level {
            level, repo, ready, ..
        } => {
            let repo = resolve_repo(repo.clone())?;
            let ready = ready.map_or(String::new(), |n| format!(" --ready {n}"));
            (
                format!("`queue level {} {repo}{ready}`", level.name()),
                None,
            )
        }
        QueueCmd::Limit { lanes, repo, .. } => {
            let repo = repo.clone().map(resolve_repo).transpose()?;
            let on = repo
                .as_ref()
                .map_or(String::new(), |r| format!(" --repo {r}"));
            let repo = repo.unwrap_or_default();
            let set = (EventKind::QueueLimited, None, json!({"repo": repo}));
            (format!("`queue limit {lanes}{on}`"), ledger.last_at(set)?)
        }
        QueueCmd::Pause { orchestrator, .. } | QueueCmd::Resume { orchestrator, .. } => {
            let Some(repo) = orchestrator else {
                return Err(refuse("--said goes with --orchestrator".into()));
            };
            let repo = resolve_repo(repo.clone())?;
            let mut all = ledger.orchestrators()?.into_iter();
            let on = all.find(|o| o.repo.eq_ignore_ascii_case(&repo));
            let word = match cmd {
                QueueCmd::Pause { .. } => "pause",
                _ => "resume",
            };
            (
                format!("`queue {word} --orchestrator {repo}`"),
                on.and_then(|o| o.paused_at.or(o.resumed_at)),
            )
        }
        _ => return Ok(None),
    }))
}

/// When full send was last turned on or off for `key`: a yes from before it is used.
fn switched(ledger: &Ledger, key: &str) -> Result<Option<String>, LedgerError> {
    let of = json!({ "key": key.trim() });
    ledger.last_at((EventKind::FullSendSwitched, None, of))
}

fn name(kind: &impl ValueEnum) -> String {
    let value = kind.to_possible_value();
    value.map_or("check".into(), |v| v.get_name().to_string())
}

fn created(ledger: &Ledger, work: i64) -> Result<String, CliError> {
    Ok(ledger.work_get(work, &ledger.now()?)??.created_at)
}

/// The commit the lane last handed off, and when it first did.
fn handed(ledger: &Ledger, work: i64) -> Result<Option<(String, String)>, CliError> {
    let handed = ledger.work_handoffs(work)?.into_iter();
    Ok(newest(
        handed.filter_map(|h| Some((h.handoff.commit?, h.created_at))),
    ))
}

fn newest(handed: impl IntoIterator<Item = (String, String)>) -> Option<(String, String)> {
    let handed = handed.into_iter();
    handed.reduce(|was, now| if was.0 == now.0 { was } else { now })
}

fn merge(
    cmd: &Cmd,
    work: i64,
    pr: Option<String>,
    handed: Option<(String, String)>,
) -> Result<(String, Option<String>), CliError> {
    let (commit, at) = handed.ok_or_else(|| {
        Refusal::InvalidInput(format!(
            "work item {work} has no commit handed off to approve"
        ))
    })?;
    let (head, over) = match cmd {
        Cmd::Merge {
            head,
            despite_threads: Some(_),
            ..
        } => (head, ", over people's threads"),
        Cmd::Merge { head, .. } | Cmd::Approve { head, .. } => (head, ""),
        _ => (&None, ""),
    };
    let sha = head.as_ref().unwrap_or(&commit);
    let pr = pr.unwrap_or_default();
    Ok((
        format!("the merge of {pr} (work {work}) at {sha}{over}"),
        Some(at),
    ))
}

#[cfg(test)]
mod tests {
    use clap::Arg;

    use super::*;

    #[test]
    fn a_command_nothing_else_here_names_is_kept_and_takes_words() {
        let foo = Command::new("foo")
            .args([
                Arg::new("id"),
                Arg::new("why").long("why"),
                Arg::new("said").long("said"),
            ])
            .arg(
                Arg::new("hard")
                    .long("hard")
                    .action(clap::ArgAction::SetTrue),
            );
        let cli = Command::new("chaperone").subcommand(Command::new("work").subcommand(foo));
        let typed = [
            "chaperone",
            "work",
            "foo",
            "3",
            "--why",
            "x y",
            "--hard",
            "--said",
            "yes",
        ];
        let asked = Asked::of(&cli, &cli.clone().try_get_matches_from(typed).unwrap());
        assert_eq!(asked.typed, "work foo 3 --why x y --hard");
        assert_eq!(asked.said.as_deref(), Some("yes"));

        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open_and_migrate(&dir.path().join("ledger.db")).unwrap();
        for new in [
            Cmd::Migrate,
            Cmd::Queue {
                machine: None,
                cmd: QueueCmd::List { live: false },
            },
        ] {
            assert!(!open_to_agents(&new));
            let act = act(&ledger, &new, &asked.typed).unwrap();
            assert_eq!(act.what, "`work foo 3 --why x y --hard`");
        }
    }
}
