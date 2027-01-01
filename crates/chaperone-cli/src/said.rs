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
use chaperone_core::questions::starts_with;
use chaperone_core::queue::approving;
use chaperone_core::risk::orchestrates;
use chaperone_core::said::{Back, Said, Spend, Terms, View, Yes};
use clap::parser::ValueSource;
use clap::{ArgMatches, Command, FromArgMatches, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::checks::refuse;
use crate::cli::{
    self, ActorArgs, CheckCmd, Cli, Cmd, DecisionCmd, FindingCmd, OverturnKind, QueueCmd,
    WaiveKind, WorkCmd, YesCmd,
};
use crate::decision;
use crate::hook::sent_by_tool;
use crate::inbox;
use crate::machines::{Machines, Remote};
use crate::merge::{NAMELESS, ON_YES, from_another, in_agent_session};
use crate::output::{CliError, ErrorBody, Outcome};
use crate::plans::Clock;
use crate::work::{one, resolve_repo};

/// herdr's API methods that put text or keys into a pane.
const SENDS: &[&str] = &["agent.prompt", "agent.start", ".send_", "pane.input"];
/// The log names no pane. Text herdr sends shows in the transcript 0.3 to 1.1 s after its line.
const SENT_WITHIN: &str = "-3 seconds";

static SPOKEN: OnceLock<Said> = OnceLock::new();
/// The yeses the command uses up.
static SPEND: OnceLock<Spend> = OnceLock::new();
/// The thing the owner's words are for, once they are stored.
static STORED: OnceLock<String> = OnceLock::new();
/// Why no yes of the owner's counts for the command.
static LAPSED: OnceLock<String> = OnceLock::new();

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

const THREADS: &str = ", over people's threads";
const WHOSE: &[&str] = &["the owner", "has held", "only the lane"];

pub struct Asked {
    pub said: Option<String>,
    who: ActorArgs,
    typed: String,
    /// The command as the machine that has the thing takes it.
    args: Vec<String>,
    /// It came from another machine, as this one has the thing.
    here: bool,
}

impl Asked {
    pub fn of(mut cmd: &Command, mut m: &ArgMatches) -> Asked {
        let (mut typed, mut args, mut rest) = (Vec::new(), Vec::new(), Vec::new());
        while let Some((name, sub)) = m.subcommand() {
            typed.push(name.to_string());
            args.push(name.to_string());
            cmd = cmd.find_subcommand(name).unwrap_or(cmd);
            m = sub;
        }
        for arg in cmd.get_arguments() {
            let id = arg.get_id().as_str();
            let given = m.value_source(id) == Some(ValueSource::CommandLine);
            if !given
                || [
                    "said",
                    "machine",
                    "agent",
                    "actor_agent",
                    "session",
                    "source_text_stdin",
                ]
                .contains(&id)
            {
                continue;
            }
            let long = arg.get_long().map(|long| format!("--{long}"));
            let mut values = Vec::new();
            if arg.get_action().takes_values() {
                let raw = m.get_raw(id).into_iter().flatten();
                values.extend(raw.map(|v| v.to_string_lossy().into_owned()));
            }
            if ["id", "pr"].contains(&id) {
                let bare = |v: &mut String| *v = v.rsplit(':').next().unwrap_or_default().into();
                values.iter_mut().for_each(bare);
            }
            match &long {
                Some(long) if values.is_empty() => args.push(long.clone()),
                Some(long) => args.extend(values.iter().map(|v| format!("{long}={v}"))),
                None => rest.extend(values.iter().cloned()),
            }
            // Whose words they are is no part of the thing, nor is a title only this machine could read.
            if !["by", "title"].contains(&id) {
                typed.extend(long.into_iter().chain(values));
            }
        }
        if !rest.is_empty() {
            args.push("--".into());
            args.append(&mut rest);
        }
        let text = |id| m.try_get_one::<String>(id);
        // `queue add --agent` is the lane's.
        let agent = text("actor_agent").or_else(|_| text("agent"));
        let own = |found: Result<Option<&String>, _>| found.ok().flatten().cloned();
        Asked {
            typed: typed.join(" "),
            args,
            here: false,
            said: own(text("said")),
            who: ActorArgs {
                agent: own(agent),
                session: own(text("session")),
            },
        }
    }

    pub fn yes(&self) -> bool {
        self.said.is_some()
    }
}

/// The command ended. When it `ran`, its yes is used, also when it wrote nothing with it; a merge
/// that only joined a merge queue may be dropped there, and is then tried again on the same yes.
/// Whoever asked for that yes is told either way.
pub fn ended(db: &Path, ran: Option<&Outcome>) {
    let queued = |out: &Outcome| matches!(out, Outcome::One(out) if out["done_by"] == "queued");
    if SPEND.get().is_none() {
        return;
    }
    let Ok(ledger) = Ledger::open(db) else {
        return;
    };
    if let (Some(spend), Some(owner)) = (SPEND.get(), owner())
        && ran.is_some_and(|out| !queued(out))
    {
        // The command is done either way; at worst its yes still shows.
        let _ = ledger.yes_use(&owner, spend);
    }
    if let Some(thing) = STORED.get() {
        let _ = tell(&ledger, thing, None);
        let _ = told_here(&ledger, thing);
    }
}

/// The session that runs the command needs no telling of the yes it runs on.
fn told_here(ledger: &Ledger, thing: &str) -> Result<(), CliError> {
    let me = through();
    for q in ledger.questions(None)? {
        if let Some(work) = q.work_id.filter(|_| q.act.as_deref() == Some(thing)) {
            let item = ledger.work_get(work, &ledger.now()?)??;
            if (&item.agent, &item.session) == (&me.agent, &me.session) {
                ledger.answers_read(&me, work, Some(q.id))?;
            }
        }
    }
    Ok(())
}

/// Tells the other sessions whose question about `thing` a yes given elsewhere answered; this one's
/// next hook tells it.
pub fn tell(ledger: &Ledger, thing: &str, but: Option<i64>) -> Result<(), CliError> {
    let me = through();
    for q in ledger.questions(None)? {
        let unread = q.answer.as_ref().is_some_and(|a| a.unread);
        if q.act.as_deref() != Some(thing) || !unread || but == Some(q.id) {
            continue;
        }
        let Some(work) = q.work_id else {
            Machines::load(&ledger.file().unwrap_or_default())?
                .wake(ledger, q.repo.as_deref().unwrap_or_default());
            continue;
        };
        let item = ledger.work_get(work, &ledger.now()?)??;
        if (&item.agent, &item.session) != (&me.agent, &me.session) {
            // One that is not told now is told by its next hook.
            let _ = inbox::tell(ledger, q.id, work);
        }
    }
    Ok(())
}

/// Who runs the command, also when it runs as the owner.
fn through() -> Actor {
    let var = |name| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    Actor {
        agent: var("DAISY_AGENT"),
        session: var("DAISY_SESSION"),
    }
}

#[derive(Deserialize, Serialize)]
struct Act {
    what: String,
    /// `what` with the arguments it leaves out: a yes to it is a yes to nothing else.
    thing: String,
    /// When the owner last said no to it, or took a yes to it back.
    no: Option<String>,
    /// When what is approved came to be: the message must be newer.
    since: Option<String>,
    /// When each decision there ended, and the message that ended it, which may also add one.
    ended: Vec<(String, Option<String>)>,
    /// Deletes data, changes production data or moves money.
    one_way: bool,
}

impl Act {
    fn new(what: String, since: Option<String>) -> Act {
        Act {
            thing: what.clone(),
            what,
            no: None,
            since,
            ended: Vec::new(),
            one_way: false,
        }
    }

    /// Adds what the ledger, which calls it `name`, knows of it, and returns what the owner said to it
    /// there so far.
    fn known(&mut self, ledger: &Ledger, name: &str) -> Result<Vec<Yes>, LedgerError> {
        let (no, one_way) = ledger.asked_about(name)?;
        self.no = self.no.take().max(no);
        self.one_way |= one_way;
        ledger.yeses(name)
    }

    /// Why `yes` does not count for it.
    fn lapsed(&self, yes: &Yes) -> Option<String> {
        let words = match (yes.said.question, yes.no) {
            (Some(id), _) => format!(
                "the owner's answer to question {id}, \"{}\"",
                yes.said.words
            ),
            _ => format!(
                "the owner's \"{}\", typed at {}",
                yes.said.words, yes.said.typed_at
            ),
        };
        if yes.act != self.thing {
            return Some(format!("{words}, was to something else: {}", yes.act));
        }
        if let Some(over) = &yes.over {
            return Some(format!("{words}, {over}"));
        }
        if yes.no {
            return Some(format!(
                "{words}, is no yes: only its yes option is, or an answer that starts with {}",
                approving()
            ));
        }
        let why = self.too_old(&yes.said.typed_at, yes.said.message.as_deref())?;
        Some(format!("{words}, was given {why}"))
    }

    /// The yes that lets it run, with every one it uses up, or why there is none.
    fn standing(&self, all: &[Yes]) -> Result<(Said, Vec<i64>), Option<String>> {
        let good: Vec<_> = all.iter().filter(|y| self.lapsed(y).is_none()).collect();
        let second = |y: &Yes| {
            let after = |first: &&Yes| y.asked_at.as_ref() > Some(&first.said.typed_at);
            y.whole || good.iter().any(after)
        };
        match good.iter().rfind(|y| !self.one_way || second(y)) {
            Some(yes) => {
                let act = self.what.clone();
                let said = Said { act, ..yes.said.clone() };
                let unused = good.iter().filter(|y| !y.used);
                Ok((said, unused.map(|y| y.id).collect()))
            }
            None if !good.is_empty() => Err(Some(
                "this one is one-way, so it takes a second yes: say what you are about to do, in a \
                 question asked after that answer"
                    .into(),
            )),
            None => {
                // What they said to this very thing says more than what they said to another.
                let (this, other): (Vec<_>, Vec<_>) =
                    all.iter().rev().partition(|y| y.act == self.thing);
                Err(this.into_iter().chain(other).find_map(|y| self.lapsed(y)))
            }
        }
    }

    fn too_old(&self, at: &str, message: Option<&str>) -> Option<&'static str> {
        if self.no.as_deref().is_some_and(|no| at <= no) {
            return Some("before they said no to it or took their yes back");
        }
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
        // A merge names its commit, which merges once: its yes is used when it is done.
        if let Some(spend) = SPEND.get().filter(|_| !merges(&said.act)) {
            ledger.spend(spend);
        }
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
         <this command>` and run it as it is once they said yes{}",
        lapsed()
    ))
}

pub fn lapsed() -> String {
    let why = LAPSED.get();
    why.map_or(String::new(), |why| {
        format!(". No yes counts for it now: {why}")
    })
}

fn merges(what: &str) -> bool {
    what.starts_with("the merge of ")
}

/// Whether an agent's session asks, which needs the owner's words for what is theirs.
pub fn by_agent(who: &ActorArgs) -> bool {
    in_agent_session() || orchestrates(&who.resolve(), None)
}

pub fn check(db: &Path, cmd: &Cmd, asked: &Asked) -> Result<(), CliError> {
    let Some(words) = &asked.said else {
        return unsaid(db, cmd, asked);
    };
    let ledger = Ledger::open(db)?;
    if let Some(machine) = unlinked(db, cmd)? {
        let act = Act::new(elsewhere(&format!("`{}`", asked.typed), &machine), None);
        let said = spoken(words, &act, Vec::new())?;
        ledger.yes_keep(&by_owner(), &act.thing, &said, (&machine, &asked.args))??;
        return Err(refuse(format!(
            "nothing ran: this machine cannot call {machine}, so the owner's yes is kept here. \
             {machine} takes it when it next reads this one, and an agent there then runs `{}`",
            asked.typed
        )));
    }
    let (act, all, there) = the_thing(&ledger, db, cmd, asked, true)?;
    let good: Vec<&Yes> = all.iter().filter(|y| act.lapsed(y).is_none()).collect();
    let yeses = good.iter().map(|y| y.said.typed_at.clone()).collect();
    let said = spoken(words, &act, yeses)?;
    let (name, mut ids) = match there {
        Some(there) => {
            there.hand(&ledger, &act, &said)?;
            (there.name(&act), there.ids)
        }
        None => {
            not_over(&ledger, cmd, &act, &said)?;
            (act.thing, good.iter().map(|y| y.id).collect())
        }
    };
    let id = ledger.yes_given(&by_owner(), &name, &said, &terms(act.one_way))??;
    ids.retain(|good| *good != id);
    ids.push(id);
    let _ = SPEND.set(Spend::new(ids, through()));
    let _ = STORED.set(name);
    let _ = SPOKEN.set(said);
    Ok(())
}

fn by_owner() -> Actor {
    Actor {
        agent: Some("owner".into()),
        session: Some("cli".into()),
    }
}

/// A command without words: it runs on a yes the owner gave elsewhere, or is the agent's own to run.
fn unsaid(db: &Path, cmd: &Cmd, asked: &Asked) -> Result<(), CliError> {
    let name = cmd.write_name();
    if matches!(cmd, Cmd::Queue { .. } | Cmd::Bots { .. }) && name.is_some_and(|n| n != "queue run")
    {
        asked.who.or_owner()?;
    }
    let name = name.filter(|n| OWNERS.contains(n));
    let merge = matches!(cmd, Cmd::Merge { .. } | Cmd::Approve { .. });
    let agents = by_agent(&asked.who);
    let on_yes = from_another() && std::env::var_os(ON_YES).is_some();
    // An orchestrator readies a lane up to its risk tier.
    let readies = matches!(cmd, Cmd::Work(WorkCmd::Ready { yes: true, .. }))
        && !orchestrates(&asked.who.resolve(), None);
    let kept = name.filter(|_| readies || !open_to_agents(cmd));
    // The owner's own merge in a terminal is not one on words, which needs green CI.
    let looks = match from_another() {
        true => on_yes,
        false => agents || !merge && machine_of(cmd).is_none(),
    };
    if name.is_some() && looks {
        look_up(db, cmd, asked, agents && (merge || kept.is_some()));
        if SPOKEN.get().is_some() {
            return Ok(());
        }
    }
    match (name, kept) {
        (Some(name), _) if on_yes => Err(refusal(name)),
        (_, Some(name)) if agents => {
            asked.who.or_owner()?;
            Err(refusal(name))
        }
        _ => Ok(()),
    }
}

/// One message lets a command run once, also as the answer to a question about it.
fn not_over(ledger: &Ledger, cmd: &Cmd, act: &Act, said: &Said) -> Result<(), CliError> {
    let asked = match cmd {
        // Once on its own: the same again replays, and another is refused.
        Cmd::Step { .. } => return Ok(()),
        Cmd::Answer { id, .. } => match ledger.asks_for(id.1)? {
            None => return Ok(()),
            asks => asks,
        },
        _ => None,
    };
    let of = asked.as_deref().unwrap_or(&act.thing);
    let over = ledger.message_over(of, said.message.as_deref())?;
    match over.filter(|(_, used)| !used || !merges(of)) {
        Some((over, _)) => Err(refuse(format!(
            "the owner's \"{}\" {over}: one yes runs it once. Not approved: {}",
            said.words, act.thing
        ))),
        None => Ok(()),
    }
}

/// Where the thing is, when that is another machine.
struct There {
    here: String,
    remote: Remote,
    args: Vec<String>,
    /// What the owner said to this very thing, as that machine knows it.
    knows: Vec<Said>,
    /// The yeses here that it does not know.
    missing: Vec<Yes>,
    /// The yeses in this machine's ledger that the command uses up.
    ids: Vec<i64>,
}

impl There {
    /// The thing's name in this machine's ledger.
    fn name(&self, act: &Act) -> String {
        elsewhere(&act.thing, self.remote.name())
    }

    /// Stores the yes in the ledger of the machine that has the thing, which has the last word on it.
    fn hand(&self, ledger: &Ledger, act: &Act, said: &Said) -> Result<(), CliError> {
        let machine = said.machine.clone().or(Some(self.here.clone()));
        let said = Said {
            machine,
            ..said.clone()
        };
        let known = self.knows.iter().any(|known| same(known, &said));
        let given = match self.missing.split_last() {
            // Words typed in a chat, which `spoken` compared with the yeses before them.
            _ if !known && said.question.is_none() => Given {
                to: self.remote.name().into(),
                act: Some(act.thing.clone()),
                said,
                terms: terms(act.one_way),
                earlier: Vec::new(),
            },
            // That machine finds by itself whether these are the two a one-way act takes.
            Some((last, earlier)) if !known || act.one_way => {
                Given::of((&self.here, self.remote.name()), last, earlier, &act.thing)
            }
            _ => return Ok(()),
        };
        tell_there(ledger, &self.remote, "take", &self.args, json!(given)).map(drop)
    }
}

fn elsewhere(thing: &str, machine: &str) -> String {
    format!("{thing}, on {machine}")
}

/// Whether both are one message, or one answer: ids are each machine's own.
fn same(a: &Said, b: &Said) -> bool {
    (&a.machine, &a.chat, &a.message, a.question) == (&b.machine, &b.chat, &b.message, b.question)
}

/// A yes on its way to the machine that has the thing.
#[derive(Clone, Deserialize, Serialize)]
struct Given {
    /// The machine that has the thing, as the sender calls it: it may not know that name itself.
    to: String,
    /// What it was given to, when this was compared with that machine before.
    act: Option<String>,
    said: Said,
    terms: Terms,
    /// Those before it that stand where it comes from: one that was not passed on then may be the
    /// first of a one-way act. The machine with the thing knows which were used.
    #[serde(default)]
    earlier: Vec<Given>,
}

impl Given {
    /// `here`: this machine, whose questions these answer.
    fn of((here, to): (&str, &str), yes: &Yes, earlier: &[Yes], thing: &str) -> Given {
        let earlier = earlier.iter().map(|y| Given::of((here, to), y, &[], thing));
        Given {
            to: to.into(),
            act: Some(thing.into()),
            said: yes.said.clone(),
            terms: Terms {
                asked_on: yes.said.question.map(|_| here.into()),
                asked_at: yes.asked_at.clone(),
                ..Terms::default()
            },
            earlier: earlier.collect(),
        }
    }
}

fn terms(whole: bool) -> Terms {
    Terms {
        whole,
        ..Terms::default()
    }
}

/// What a machine tells the one it talks to, before anything else: how things stand with it now.
#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Sync {
    machine: String,
    views: Vec<(String, View)>,
    backs: Vec<Back>,
}

impl Sync {
    /// For `machine`, as this one calls it.
    fn with(ledger: &Ledger, here: String, machine: &str) -> Result<Sync, LedgerError> {
        Ok(Sync {
            machine: here,
            views: ledger.yes_views(machine)?,
            backs: ledger.yes_backs(machine)?,
        })
    }

    fn heard(&self, ledger: &Ledger, db: &Path) -> Result<(), CliError> {
        for (act, view) in &self.views {
            ledger.yes_viewed(&by_owner(), &self.machine, act, view)??;
        }
        for back in &self.backs {
            if ledger.yes_is_back(&self.machine, back.id)? {
                continue;
            }
            let from =
                json!({"back": format!("{}:{}", self.machine, back.id), "typed_at": back.at});
            let of = parsed_here(&back.command);
            let done = of.and_then(|(cmd, asked)| {
                take_back(ledger, db, (&cmd, &asked), &back.why, (&by_owner(), from))
            });
            // What is no longer here needs no end.
            if let Err(e @ (CliError::Ledger(_) | CliError::Internal(_))) = done {
                return Err(e);
            }
        }
        Ok(())
    }
}

/// `yes <what>` there, with what it has to know of this machine first.
fn tell_there(
    ledger: &Ledger,
    remote: &Remote,
    what: &str,
    args: &[String],
    input: Value,
) -> Result<Value, CliError> {
    let here = Machines::load(&ledger.file().unwrap_or_default())?.machine;
    let sync = Sync::with(ledger, here, remote.name())?;
    remote.yes(what, args, &json!({"sync": sync, "input": input}))
}

/// One kept for a machine that could not be called.
#[derive(Deserialize)]
struct Kept {
    id: i64,
    command: Vec<String>,
    said: Said,
}

fn machine_of(cmd: &Cmd) -> Option<&str> {
    match cmd {
        Cmd::Queue { machine, .. }
        | Cmd::Bots { machine, .. }
        | Cmd::Merge { machine, .. }
        | Cmd::Approve { machine, .. } => machine.as_deref(),
        Cmd::Answer { id, .. } | Cmd::Overrule { id, .. } => id.0.as_deref(),
        Cmd::Decision(DecisionCmd::Replace { id, .. } | DecisionCmd::Withdraw { id, .. }) => {
            id.0.as_deref()
        }
        Cmd::Step { pr, .. } => pr.0.as_deref(),
        _ => None,
    }
}

/// The machine the command names when this one cannot call it. An answer is no yes to a thing: it
/// is not kept for one.
fn unlinked(db: &Path, cmd: &Cmd) -> Result<Option<String>, CliError> {
    let name = machine_of(cmd).filter(|_| !matches!(cmd, Cmd::Answer { .. }));
    let Some(name) = name else {
        return Ok(None);
    };
    let known = Machines::load(db)?.remote(Some(name)).is_ok();
    Ok((!known).then(|| name.into()))
}

fn there(db: &Path, cmd: &Cmd, args: &[String]) -> Result<Option<There>, CliError> {
    let to = |here: Machines, remote: Remote, args: Vec<String>| There {
        here: here.machine,
        remote,
        args,
        knows: Vec::new(),
        missing: Vec::new(),
        ids: Vec::new(),
    };
    if let Cmd::Decision(cmd) = cmd {
        let machines = Machines::load(db)?;
        let found = decision::there(&machines, cmd)?;
        let found = found.map(|(remote, args, _)| (remote.clone(), args));
        return Ok(found.map(|(remote, args)| to(machines, remote, args)));
    }
    let named = Machines::named(db, machine_of(cmd))?;
    Ok(named.map(|(here, remote)| to(here, remote, args.to_vec())))
}

type Thing = (Act, Vec<Yes>, Option<There>);

/// What the command is about, as the machine that has it says, and what the owner said to it there
/// and here. Other machines are asked what ended there only when there are `words`, or a yes, to
/// compare with it.
fn the_thing(
    ledger: &Ledger,
    db: &Path,
    cmd: &Cmd,
    asked: &Asked,
    words: bool,
) -> Result<Thing, CliError> {
    let mut there = match asked.here {
        true => None,
        false => there(db, cmd, &asked.args)?,
    };
    let (mut act, all) = match &mut there {
        None => {
            let mut act = act(ledger, cmd, &asked.typed)?;
            act.thing = shown(&act.what, &asked.typed);
            act.no = ledger.yes_withdrawn(&act.what)?;
            let all = act.known(ledger, &act.thing.clone())?;
            (act, all)
        }
        Some(there) => {
            let named = tell_there(ledger, &there.remote, "name", &there.args, Value::Null)?;
            let (mut act, mut all): (Act, Vec<Yes>) = read_as(named)?;
            for yes in &mut all {
                let machine = &mut yes.said.machine;
                machine.get_or_insert_with(|| there.remote.name().into());
                if yes.act == act.thing {
                    there.knows.push(yes.said.clone());
                }
            }
            let own = there.name(&act);
            let on = elsewhere("", there.remote.name());
            let mut mine = act.known(ledger, &own)?;
            // One to the same command on this machine is another thing.
            mine.retain(|yes| yes.act.ends_with(&on));
            for mut yes in mine {
                let machine = &mut yes.said.machine;
                machine.get_or_insert_with(|| there.here.clone());
                let known = there.knows.iter().any(|known| same(known, &yes.said));
                // A yes from there that it no longer knows is over: it is no first yes to one here.
                if !known && yes.copy {
                    continue;
                }
                if yes.act == own {
                    yes.act.clone_from(&act.thing);
                }
                let stands = act.lapsed(&yes).is_none();
                there.ids.extend(stands.then_some(yes.id));
                if !known {
                    there.missing.extend(stands.then(|| yes.clone()));
                    all.push(yes);
                }
            }
            all.sort_by(|a, b| a.said.typed_at.cmp(&b.said.typed_at));
            (act, all)
        }
    };
    if let Cmd::Decision(cmd) = cmd
        && (words || !all.is_empty())
    {
        act.ended = decision::ended(ledger, &Machines::load(db)?, cmd)?;
    }
    Ok((act, all, there))
}

fn read_as<T: serde::de::DeserializeOwned>(answer: Value) -> Result<T, CliError> {
    serde_json::from_value(answer)
        .map_err(|e| refuse(format!("another machine's answer about a yes: {e}")))
}

/// Finds the yes the owner gave to this, wherever they gave it; with `fetches`, also one a machine
/// kept for this one. What cannot be read is no yes, and the command then says what is wrong with it.
fn look_up(db: &Path, cmd: &Cmd, asked: &Asked, fetches: bool) {
    let mut unread = Vec::new();
    let mut found = || -> Result<_, CliError> {
        let ledger = Ledger::open(db)?;
        // Each is done once however often it is run: the same again replays.
        let replays = matches!(cmd, Cmd::Approve { .. })
            || from_another()
                && matches!(
                    cmd,
                    Cmd::Merge { .. } | Cmd::Answer { .. } | Cmd::Step { .. }
                );
        let stands = || -> Result<_, CliError> {
            let (act, mut all, there) = the_thing(&ledger, db, cmd, asked, false)?;
            for yes in all.iter_mut().filter(|y| y.used && replays) {
                yes.over = None;
            }
            Ok((act.standing(&all), act, there))
        };
        let mut first = stands()?;
        // One that came from another machine may have ended there since.
        let from_there = matches!(&first.0, Ok((said, _)) if said.machine.is_some());
        if (first.0.is_err() || from_there) && first.2.is_none() && fetches {
            unread = fetch(&ledger, db)?;
            first = stands()?;
        }
        let (Ok((said, _)), act, Some(there)) = &first else {
            return Ok(first);
        };
        there.hand(&ledger, act, said)?;
        Ok(first)
    };
    let why = match found() {
        Ok((Ok((mut said, ids)), act, there)) => {
            let me = through();
            if said.question.is_some() {
                (said.agent, said.session) = (me.agent.clone(), me.session.clone());
            }
            let (name, ids) = match there {
                Some(there) => (there.name(&act), there.ids),
                None => (act.thing, ids),
            };
            let _ = SPEND.set(Spend::new(ids, me));
            let _ = STORED.set(name);
            let _ = SPOKEN.set(said);
            return;
        }
        Ok((Err(why), ..)) => why,
        Err(e) => {
            let of_another = matches!(e, CliError::Passed(_)) || matches!(cmd, Cmd::Decision(_));
            of_another.then(|| ErrorBody::from_cli(&e).message)
        }
    };
    let why: Vec<String> = why.into_iter().chain(unread).collect();
    if !why.is_empty() {
        let _ = LAPSED.set(why.join("; "));
    }
}

/// Stores a yes another machine checked, unless the thing is another by now. Two machines' clocks: no
/// difference between them is allowed for (#682).
fn take(ledger: &Ledger, db: &Path, command: &[String], given: &Given) -> Result<String, CliError> {
    let (cmd, asked) = parsed_here(command)?;
    let (act, all, _) = the_thing(ledger, db, &cmd, &asked, true)?;
    let said = &given.said;
    let no = |why: String| {
        refuse(format!(
            "the owner's \"{}\" {why}, so nothing was done. Not approved: {}",
            said.words, act.thing
        ))
    };
    if said.machine.is_none() {
        return Err(no("names no machine it was typed on".into()));
    }
    if let Some(was) = given.act.as_ref().filter(|was| **was != act.thing) {
        return Err(no(format!("was to something else: {was}")));
    }
    if let Some(why) = act.too_old(&said.typed_at, said.message.as_deref()) {
        return Err(no(format!("was given {why}")));
    }
    not_over(ledger, &cmd, &act, said)?;
    // An answer given on this machine is in this ledger, which knows what became of it: what comes
    // back is a copy, and is never stored. A message is known by its id, wherever it was typed.
    let own = |given: &Given| {
        // One with no message was typed in a terminal or the UI, for a question of that machine.
        let typed = given
            .said
            .machine
            .as_ref()
            .filter(|_| given.said.message.is_none());
        let asked_on = given.terms.asked_on.as_ref().or(typed);
        given.said.question.is_some() && asked_on == Some(&given.to)
    };
    if own(given) {
        let it = |y: &&Yes| y.said.machine.is_none() && y.said.question == said.question;
        return match all.iter().find(it).filter(|y| act.lapsed(y).is_none()) {
            Some(_) => Ok(act.thing),
            None => Err(no(
                "was given on this machine, where it counts no more".into()
            )),
        };
    }
    for Given { said, terms, .. } in given.earlier.iter().filter(|g| !own(g)) {
        let late = act.too_old(&said.typed_at, said.message.as_deref());
        if late.is_none() && not_over(ledger, &cmd, &act, said).is_ok() {
            ledger.yes_given(&by_owner(), &act.thing, said, terms)??;
        }
    }
    ledger.yes_given(&by_owner(), &act.thing, said, &given.terms)??;
    Ok(act.thing)
}

/// What another machine's chaperone asks of this one.
pub fn link(ledger: &Ledger, db: &Path, cmd: YesCmd) -> Result<Outcome, CliError> {
    if !from_another() {
        return Err(refuse("only another machine's chaperone runs `yes`".into()));
    }
    let told = serde_json::from_reader(io::stdin()).map_err(|e| refuse(e.to_string()));
    let mut told: Value = told?;
    let sync: Sync = read_as(told["sync"].take())?;
    sync.heard(ledger, db)?;
    let input = told["input"].take();
    Ok(Outcome::One(match cmd {
        YesCmd::Name { command } => {
            let (cmd, asked) = parsed_here(&command)?;
            let (act, all, _) = the_thing(ledger, db, &cmd, &asked, false)?;
            json!((act, all))
        }
        YesCmd::Take { command } => {
            json!({ "act": take(ledger, db, &command, &read_as(input)?)? })
        }
        YesCmd::Kept { machine, after } => {
            let asked: Vec<(String, Vec<String>)> = read_as(input)?;
            let mut given = Vec::new();
            for (name, command) in asked {
                let now = parsed_here(&command)
                    .and_then(|(cmd, asked)| the_thing(ledger, db, &cmd, &asked, false));
                // One that can no longer be read answers nothing.
                let Ok((act, all, _)) = now else { continue };
                let stands = act.standing(&all).is_ok();
                let counts = |y: &Yes| y.used && !y.no || stands && act.lapsed(y).is_none();
                given.extend(all.into_iter().rfind(|y| y.act == name && counts(y)));
            }
            let here = Machines::load(db)?.machine;
            let sync = Sync::with(ledger, here, &machine)?;
            json!({ "kept": ledger.yes_kept(&machine, after)?, "given": given, "sync": sync })
        }
    }))
}

/// Where the thing a question is about is, when that is another machine.
#[derive(Clone, Deserialize, Serialize)]
struct Elsewhere {
    machine: String,
    command: Vec<String>,
    one_way: bool,
}

/// What the machine that has the thing has to know of an answer: a yes, and a no, which ends one there.
#[derive(Deserialize, Serialize)]
pub struct Onward {
    there: Elsewhere,
    given: Given,
    no: bool,
    sync: Sync,
}

pub fn onward(ledger: &Ledger, id: i64) -> Result<Option<Onward>, CliError> {
    let (Some(there), Some(own)) = (ledger.asks_elsewhere(id)?, ledger.asks_for(id)?) else {
        return Ok(None);
    };
    let there: Elsewhere = read_as(there)?;
    let mut act = Act::new(own.clone(), None);
    let all = act.known(ledger, &own)?;
    let stands = |y: &Yes| act.lapsed(y).is_none();
    let answer = all.iter().find(|y| y.id == id);
    let Some(answer) = answer.filter(|y| y.no || stands(y)) else {
        return Ok(None);
    };
    let before = |y: &&Yes| stands(y) && !y.copy && y.said.typed_at < answer.said.typed_at;
    let earlier: Vec<Yes> = all.iter().filter(before).cloned().collect();
    let on = elsewhere("", &there.machine);
    let thing = own.strip_suffix(&on).unwrap_or(&own);
    let here = Machines::load(&ledger.file().unwrap_or_default())?.machine;
    let given = Given::of((&here, &there.machine), answer, &earlier, thing);
    let no = answer.no;
    let sync = Sync::with(ledger, here, &there.machine)?;
    Ok(Some(Onward {
        there,
        given,
        no,
        sync,
    }))
}

/// `from`: the machine whose question it was, None for this one.
pub fn pass_on(ledger: &Ledger, from: Option<&str>, onward: &Onward) -> Result<(), CliError> {
    let db = ledger.file().unwrap_or_default();
    let (machines, command) = (Machines::load(&db)?, &onward.there.command);
    let mut given = onward.given.clone();
    let asked_on = from.unwrap_or(&machines.machine);
    let earlier = given
        .earlier
        .iter_mut()
        .map(|g| (&mut g.said, &mut g.terms));
    for (said, terms) in earlier.chain([(&mut given.said, &mut given.terms)]) {
        said.machine.get_or_insert_with(|| asked_on.into());
        terms.asked_on = said.question.map(|_| asked_on.into());
    }
    let sync = Sync {
        machine: asked_on.into(),
        ..onward.sync.clone()
    };
    let (what, input) = match onward.no {
        // The view says so.
        true => ("name", Value::Null),
        false => ("take", json!(given)),
    };
    match machines.remote(Some(&onward.there.machine))? {
        Some(remote) => {
            let told = json!({"sync": sync, "input": input});
            remote.yes(what, command, &told).map(drop)
        }
        None => {
            sync.heard(ledger, &db)?;
            if onward.no {
                return Ok(());
            }
            tell(ledger, &take(ledger, &db, command, &given)?, None)
        }
    }
}

/// Takes the yeses other machines kept for this one, and answers the questions here that are about a
/// thing there which the owner said yes to there. Returns why one was not taken or not read.
pub fn fetch(ledger: &Ledger, db: &Path) -> Result<Vec<String>, CliError> {
    let (machines, mut not) = (Machines::load(db)?, Vec::new());
    if std::env::var_os("DAISY_CLI_READONLY").is_some_and(|v| v == "1") {
        return Ok(not);
    }
    let mut open = ledger.questions(None)?;
    open.retain(|q| q.answer.is_none());
    let mut reads = Vec::new();
    for remote in machines.linked() {
        let on = elsewhere("", remote.name());
        let (mut asked, mut about) = (Vec::new(), Vec::new());
        for q in &open {
            let thing = q.act.as_ref().and_then(|act| act.strip_suffix(&on));
            if let Some((thing, there)) = thing.zip(ledger.asks_elsewhere(q.id)?) {
                about.push((thing, read_as::<Elsewhere>(there)?.command));
                asked.push((thing.to_string(), q.asked_at.clone()));
            }
        }
        let after = ledger.yes_fetched(remote.name())?.to_string();
        let args = [machines.machine.clone(), after];
        let sync = Sync::with(ledger, machines.machine.clone(), remote.name())?;
        let (there, about) = (remote.clone(), json!({"sync": sync, "input": about}));
        let read = std::thread::spawn(move || there.yes("kept", &args, &about));
        reads.push((remote, asked, read));
    }
    for (remote, asked, read) in reads {
        let stopped = |_| Err(refuse(format!("{}: the read stopped", remote.name())));
        let read = read.join().unwrap_or_else(stopped);
        let read = read.and_then(|mut read| {
            let sync = Sync {
                machine: remote.name().into(),
                ..read_as(read["sync"].take())?
            };
            sync.heard(ledger, db)?;
            Ok((
                read_as(read["kept"].take())?,
                read_as(read["given"].take())?,
            ))
        });
        let (kept, given): (Vec<Kept>, Vec<Yes>) = match read {
            Ok(read) => read,
            Err(e) => {
                not.push(ErrorBody::from_cli(&e).message);
                continue;
            }
        };
        let of_there = |mut said: Said| {
            said.machine.get_or_insert_with(|| remote.name().into());
            said
        };
        for k in kept {
            let given = Given {
                to: machines.machine.clone(),
                act: None,
                said: of_there(k.said),
                terms: Terms {
                    kept: Some(k.id),
                    ..Terms::default()
                },
                earlier: Vec::new(),
            };
            match take(ledger, db, &k.command, &given) {
                Ok(thing) => tell(ledger, &thing, None)?,
                // A machine it has to be compared with was not read: this and the later ones wait.
                Err(CliError::Passed(e)) if e.retryable => {
                    not.push(e.message);
                    break;
                }
                Err(e @ (CliError::Ledger(_) | CliError::Internal(_))) => return Err(e),
                // Stored all the same, so that it is fetched once, and refused where it is used.
                Err(_) => {
                    let named = parsed_here(&k.command).map(|(cmd, asked)| {
                        let typed = format!("`{}`", asked.typed);
                        let now = the_thing(ledger, db, &cmd, &asked, false);
                        now.map_or(typed, |(act, ..)| act.thing)
                    });
                    let name = named.unwrap_or_else(|_| format!("`{}`", k.command.join(" ")));
                    ledger.yes_lapsed(&by_owner(), &name, &given.said, &given.terms)??;
                }
            }
        }
        let copy = Terms {
            copy: true,
            ..Terms::default()
        };
        for yes in given {
            // An older yes is not to this question.
            let newer = |(act, at): &(String, String)| *act == yes.act && *at < yes.said.typed_at;
            if !asked.iter().any(newer) {
                continue;
            }
            let (name, said) = (elsewhere(&yes.act, remote.name()), of_there(yes.said));
            let id = ledger.yes_given(&by_owner(), &name, &said, &copy)??;
            if yes.used {
                ledger.yes_use(&by_owner(), &Spend::new(vec![id], through()))?;
            }
            tell(ledger, &name, None)?;
        }
    }
    Ok(not)
}

fn step_act(outcome: &str, pr: &str, step: &str) -> String {
    format!("`step {outcome} {pr} {}`", flat(step))
}

fn parsed(command: &[String]) -> Result<(Cmd, Asked), CliError> {
    let typed = command.iter().skip_while(|w| *w == "chaperone");
    let argv = std::iter::once("chaperone").chain(typed.map(String::as_str));
    let usage = |e: clap::Error| CliError::from_clap(&e);
    let m = cli::command().try_get_matches_from(argv).map_err(usage)?;
    let cmd = Cli::from_arg_matches(&m).map_err(usage)?.cmd;
    let owners = |c: &Cmd| c.write_name().is_some_and(|n| OWNERS.contains(&n));
    let cmd = cmd.filter(owners).ok_or_else(|| {
        refuse("the command after `--` is not one kept for the owner: it needs no yes".into())
    })?;
    Ok((cmd, Asked::of(&cli::command(), &m)))
}

/// A command another machine handed on, as this one has the thing: who keeps a decision is settled.
fn parsed_here(command: &[String]) -> Result<(Cmd, Asked), CliError> {
    let (cmd, asked) = parsed(command)?;
    Ok((
        cmd,
        Asked {
            here: true,
            ..asked
        },
    ))
}

/// What a question with `command` asks a yes to, which the owner reads beside it, and where that
/// is when on another machine. Refused when they said yes to it already.
pub fn asks_for(
    ledger: &Ledger,
    db: &Path,
    command: &[String],
    (options, reason): (&[String], &str),
) -> Result<(String, Option<Value>), CliError> {
    let (cmd, asked) = parsed(command)?;
    if !options.is_empty() && options.iter().filter(|o| starts_with(o, "yes")).count() != 1 {
        return Err(refuse(
            "with a command, exactly one --option starts with \"yes\": the one that lets it run"
                .into(),
        ));
    }
    let (mut act, all, there) = the_thing(ledger, db, &cmd, &asked, false)?;
    act.one_way |= reason == "question.one_way";
    match act.standing(&all) {
        Ok((said, _)) => Err(refuse(format!(
            "there is nothing to ask: the owner said yes to {} at {}, in {}: \"{}\". Run the command \
             as it is",
            act.thing,
            said.typed_at,
            place(&said),
            said.words
        ))),
        Err(_) => Ok(match there {
            Some(there) => {
                // Before the question is there: a yes typed on that machine has to know of it.
                if act.one_way {
                    one_way_there(ledger, db, &there, &act.thing)?;
                }
                let (name, machine) = (there.name(&act), there.remote.name().into());
                let (command, one_way) = (there.args, act.one_way);
                let there = Elsewhere {
                    machine,
                    command,
                    one_way,
                };
                (name, Some(json!(there)))
            }
            None => (act.thing, None),
        }),
    }
}

fn one_way_there(ledger: &Ledger, db: &Path, there: &There, thing: &str) -> Result<(), CliError> {
    let here = Machines::load(db)?.machine;
    let mut sync = Sync::with(ledger, here, there.remote.name())?;
    match sync.views.iter_mut().find(|(act, _)| act == thing) {
        Some((_, view)) => view.one_way = true,
        None => sync.views.push((
            thing.into(),
            View {
                one_way: true,
                ..View::default()
            },
        )),
    }
    let told = json!({"sync": sync, "input": null});
    there.remote.yes("name", &there.args, &told).map(drop)
}

fn place(said: &Said) -> String {
    match (&said.agent, said.question) {
        (Some(agent), None) => format!("{agent}'s chat"),
        (None, None) => "an agent's chat".into(),
        (_, Some(id)) => format!(
            "their answer to question {id}, from {}",
            said.from.as_deref().unwrap_or("a chat")
        ),
    }
}

pub fn withdraw(
    ledger: &Ledger,
    db: &Path,
    command: &[String],
    why: &str,
    actor: &ActorArgs,
) -> Result<Outcome, CliError> {
    let (cmd, asked) = parsed(command)?;
    let actor = actor.or_owner()?;
    if let Some(machine) = unlinked(db, &cmd)? {
        let act = elsewhere(&format!("`{}`", asked.typed), &machine);
        let more = json!({"for": machine, "command": asked.args});
        ledger.yes_withdraw(&actor, &act, (None, why), more)??;
        return Err(refuse(format!(
            "this machine cannot call {machine}: a yes kept here for it is not passed on any more. \
             If {machine} took it already, it learns this when it next reads this machine"
        )));
    }
    if let Some(there) = there(db, &cmd, &asked.args)? {
        let machine = there.remote.name();
        let done = there.remote.withdraw(why, &there.args);
        return match done {
            Err(CliError::Passed(mut e)) if e.retryable => {
                let act = elsewhere(&format!("`{}`", asked.typed), machine);
                let more = json!({"for": machine, "command": there.args});
                ledger.yes_withdraw(&actor, &act, (None, why), more)??;
                e.message += &format!(
                    ". It is stored here, and {machine} learns it when the two next talk: until then \
                     an agent there may still use the yes"
                );
                Err(CliError::Passed(e))
            }
            done => Ok(Outcome::One(done?)),
        };
    }
    take_back(ledger, db, (&cmd, &asked), why, (&actor, Value::Null))
}

fn take_back(
    ledger: &Ledger,
    db: &Path,
    (cmd, asked): (&Cmd, &Asked),
    why: &str,
    (actor, from): (&Actor, Value),
) -> Result<Outcome, CliError> {
    let (act, ..) = the_thing(ledger, db, cmd, asked, false)?;
    let work = match cmd {
        Cmd::Merge { work, .. } | Cmd::Approve { work, .. } => Some(*work),
        _ => None,
    };
    one(ledger.yes_withdraw(actor, &act.what, (work, why), from)??)
}

/// Whether a yes stands to `work ready <work> --yes`, whose own check then compares the rest.
pub fn readies(ledger: &Ledger, work: i64) -> bool {
    let ready = format!("`work ready {work} --yes`");
    let all = ledger.yeses(&ready).unwrap_or_default();
    all.iter()
        .any(|y| y.act.starts_with(&ready) && y.over.is_none() && !y.no)
}

/// What a yes allows, with the flags `what` leaves out: a waiver's kind, why a merge goes over threads.
fn shown(what: &str, typed: &str) -> String {
    // `merge` and `approve` of a commit are one thing, unless it goes over people's threads.
    match what.contains(typed) || merges(what) && !what.ends_with(THREADS) {
        true => what.into(),
        false => format!("{what}, by `{typed}`"),
    }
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
                "{why}. Once the owner said yes to it in this chat, run it with `--said \"<their words>\"`; \
                 a yes they gave elsewhere is found by itself{}",
                lapsed()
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
            act.thing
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
        from: None,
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
        one_way: reason.flatten() == Some("question.one_way"),
        ..Act::new(format!("the answer \"{text}\" to question {id}"), since)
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
            let closed = ledger.settled_questions()?;
            let asked = ledger
                .questions(None)?
                .into_iter()
                .chain(closed)
                .find(|q| q.id == id);
            if asked.is_none() && ledger.event_at(id)?.is_none() {
                let entity = "question";
                return Err(Refusal::NotFound { entity, id }.into());
            }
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
                    return Ok(Act::new(what, since));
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
    Ok(Act::new(what, since))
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
                ledger.level_ended(&repo)?,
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
        } => (head, THREADS),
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
