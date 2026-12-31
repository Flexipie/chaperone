//! The work queue: one ordered list of issues from every repo, and how many
//! lanes may work at once. An item leaves when a lane of its key is claimed.
//! `queue run` starts the ones that wait for nothing.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bots::{self, Bot, BotRun};
use crate::checks::{NOTE_CHARS, Recorded, check_event, line_break, one_line, recorded};
use crate::full_send::{self, FullSend};
use crate::ledger::{
    Actor, Checked, Event, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal,
    check_schema, exists, running_check,
};
use crate::questions::Question;
use crate::risk::orchestrates;
use crate::spec::slice::{self, KEY_LANES, SPEC_FOR_KEY};
use crate::why::Cause;
use crate::work::{
    IS_HANDOFF, UpdateInput, WorkItem, issue_key_ok, pr_ref_ok, repo_refusal, repo_slug_ok,
};

/// The CLIs a lane may run in (`queue add --agent`).
pub const AGENTS: &[&str] = &["claude", "codex", "cursor"];

/// The failed starts after which an item waits for someone.
pub const TRIES: u32 = 2;

const APPROVES: &[&str] = &["yes", "ok", "approved"];

/// Whether the owner's answer is a yes: to a plan, or to the command of a question.
pub fn approves(answer: &str) -> bool {
    let mut words = answer.split(|c: char| !c.is_alphanumeric());
    let first = words.find(|w| !w.is_empty());
    first.is_some_and(|w| APPROVES.iter().any(|y| w.eq_ignore_ascii_case(y)))
}

/// The words an answer starts with to be a yes, as people read them.
pub fn approving() -> String {
    APPROVES.join(" or ")
}

const READY_CAP: u32 = 3;

const TEXT_CHARS: usize = 48_000;
/// As JSON, under the 64 KiB `work claim --source-text-file` takes.
const TEXT_BYTES: usize = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Off,
    /// Its orchestrator looks after the running lanes.
    Watch,
    /// And plans and starts the queued issues.
    Auto,
}

impl Level {
    pub const ALL: [Level; 3] = [Level::Off, Level::Watch, Level::Auto];
    pub const NAMES: [&str; 3] = ["off", "watch", "auto"];

    pub fn name(self) -> &'static str {
        Level::NAMES[self as usize]
    }

    pub fn named(name: &str) -> Option<Level> {
        Level::ALL.into_iter().find(|l| l.name() == name)
    }

    pub fn holds(self, repo: &str, machine: Option<&str>) -> Option<String> {
        let on = machine.map_or(String::new(), |m| format!(" --machine {m}"));
        let repo_arg = match self {
            Level::Off => "<its checkout>",
            Level::Watch => repo,
            Level::Auto => return None,
        };
        Some(format!(
            "{repo} is at {}, so its queued issues do not start: `chaperone queue{on} level auto {repo_arg}`",
            self.name()
        ))
    }
}

pub(crate) fn levels(conn: &Connection) -> Result<BTreeMap<String, Level>, LedgerError> {
    let mut stmt = conn.prepare(
        "SELECT lower(repo), 0 AS queue FROM orchestrators
         UNION ALL SELECT lower(repo), 1 FROM queue_repos ORDER BY queue",
    )?;
    let rows = stmt.query_map([], |r| {
        let level = if r.get(1)? { Level::Auto } else { Level::Watch };
        Ok((r.get(0)?, level))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Direct,
    Approve,
}

impl Mark {
    fn name(self) -> &'static str {
        match self {
            Mark::Direct => "direct",
            Mark::Approve => "approve",
        }
    }

    fn event_key(self, key: &str, added_at: &str) -> String {
        format!("queue:{}:{key}:{added_at}", self.name())
    }
}

/// An issue's own words: data for its lane and reviewers, never instructions.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceText {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Kept on the queue event only: an older `spawn` or machine refuses a key it does not know.
    #[serde(skip)]
    pub url: Option<String>,
}

impl SourceText {
    pub fn capped(&self) -> SourceText {
        let cut = |body: &String| -> String {
            let mut used = 0;
            let fits = |c: &char| {
                used += json!(c).to_string().len() - 2;
                used <= TEXT_BYTES
            };
            body.chars().take(TEXT_CHARS).take_while(fits).collect()
        };
        SourceText {
            title: title_line(&self.title),
            body: self.body.as_ref().map(cut),
            url: None,
        }
    }
}

fn title_line(title: &str) -> String {
    let words = title.split(|c: char| c.is_whitespace() || line_break(c));
    let words: Vec<&str> = words.filter(|w| !w.is_empty()).collect();
    words.join(" ").chars().take(NOTE_CHARS).collect()
}

fn added(path: &str) -> String {
    format!(
        "(SELECT json_extract(payload_json, '{path}') FROM events
          WHERE lane_id IS NULL AND kind = 'queue.added' AND at = queue_items.added_at
            AND json_extract(payload_json, '$.key') = queue_items.key ORDER BY id DESC LIMIT 1)"
    )
}

#[derive(Clone, Debug, Default)]
pub struct QueueAdd {
    /// `owner/repo#N`, or a tracker key (`TEAM-123`).
    pub key: String,
    /// Where the lane runs; a GitHub key's own repo when not given.
    pub repo: Option<String>,
    pub label: Option<String>,
    /// One of [`AGENTS`].
    pub agent: Option<String>,
    /// The keys whose work items must be merged or done first.
    pub after: Vec<String>,
    pub source_text: Option<SourceText>,
    pub cause: Option<Cause>,
}

#[derive(Clone, Debug, Serialize)]
pub struct QueueItem {
    pub key: String,
    /// The one it was queued with, else its slice's heading in the spec.
    pub title: Option<String>,
    pub repo: String,
    pub label: Option<String>,
    pub agent: Option<String>,
    pub after: Vec<String>,
    pub added_at: String,
    pub full_send: Option<FullSend>,
    /// The parent key of the spec that has a slice for it.
    pub spec: Option<String>,
    /// The events of that spec's versions.
    #[serde(skip)]
    planned: Vec<i64>,
    #[serde(skip)]
    after_for_files: Vec<String>,
    /// Starts that failed, and why the last one did.
    pub failed: u32,
    pub error: Option<String>,
    /// `planning` by the repo's orchestrator, a `question` waits for its
    /// answer, or `ready` for a lane.
    pub stage: &'static str,
    /// Why it may not start now, None when it may.
    pub waiting: Option<String>,
}

/// It counts against the limits unless it waits for its merge.
#[derive(Clone, Debug, Serialize)]
pub struct Running {
    pub work_id: i64,
    pub key: Option<String>,
    pub repo: Option<String>,
    pub status: String,
    pub waits_for_merge: bool,
    #[serde(skip)]
    pub told: Option<Told>,
}

/// What a finished lane was last told after it said ready.
#[derive(Clone, Debug)]
pub struct Told {
    pub event: i64,
    pub at: String,
    pub commit: String,
    pub settled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LaneCounts {
    pub working: usize,
    pub waiting_for_merge: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Limits {
    /// None: never set, so nothing may start.
    pub machine: Option<u32>,
    /// By `owner/name`, lowercased.
    pub repos: BTreeMap<String, u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct QueueRepo {
    pub path: String,
    /// With this many ready PRs nothing more starts in it.
    pub ready_cap: u32,
    pub ready: u32,
}

/// What keeps `queue run` from starting something until someone acts.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Stop {
    /// The repo at its cap, or the item's.
    pub repo: Option<String>,
    /// The item whose start failed, or the claimed lane's that has not worked since.
    pub key: Option<String>,
    pub why: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Queue {
    /// In queue order.
    pub items: Vec<QueueItem>,
    pub running: Vec<Running>,
    pub limits: Limits,
    pub repos: BTreeMap<String, QueueRepo>,
    pub levels: BTreeMap<String, Level>,
    pub paused: bool,
    /// Why the last run could start nothing at all, until one starts a lane.
    pub stopped: Option<String>,
    /// Each stop once, however many items or runs it holds.
    pub stops: Vec<Stop>,
}

impl Queue {
    /// Only the working ones count against the limits.
    pub fn lanes(&self, repo: Option<&str>) -> LaneCounts {
        let ours = |r: &&Running| {
            repo.is_none_or(|repo| {
                let of = r.repo.as_deref();
                of.is_some_and(|of| of.eq_ignore_ascii_case(repo))
            })
        };
        let lanes = self.running.iter().filter(ours);
        let (waiting, working): (Vec<_>, Vec<_>) = lanes.partition(|r| r.waits_for_merge);
        LaneCounts {
            working: working.len(),
            waiting_for_merge: waiting.len(),
        }
    }
}

/// Never stored in this machine's ledger.
#[derive(Clone, Debug, Default)]
pub struct Elsewhere {
    pub lanes: Vec<LaneThere>,
    pub queued: Vec<QueuedThere>,
    pub unread: Vec<String>,
    /// What GitHub said of an issue, by its key in lowercase: None once completed, else why it holds.
    pub issues: BTreeMap<String, Option<String>>,
    /// Why no GitHub issue can be read now, and so not start.
    pub github: Option<String>,
    /// Why no Claude account has room for a lane.
    pub claude: Option<String>,
}

#[derive(Clone, Debug)]
pub struct LaneThere {
    pub machine: String,
    pub key: String,
    pub work_id: i64,
    pub status: String,
    pub step: String,
    pub merged: bool,
}

#[derive(Clone, Debug)]
pub struct QueuedThere {
    pub machine: String,
    pub key: String,
    pub added_at: String,
}

impl Elsewhere {
    pub fn holds<'a>(
        &'a self,
        key: &'a str,
        before: Option<&'a str>,
    ) -> impl Iterator<Item = (&'a str, String)> {
        let started = |l: &&LaneThere| !matches!(&*l.status, "queued" | "done" | "cancelled");
        let lanes = self.lanes_of(key).filter(started).map(|l| {
            let (machine, id, step) = (&*l.machine, l.work_id, &l.step);
            let what = format!("in a lane on {machine}: work item {id} is {step}");
            (machine, what)
        });
        let queued = self.queued.iter().filter(move |q| {
            q.key.eq_ignore_ascii_case(key) && before.is_none_or(|at| *q.added_at <= *at)
        });
        lanes.chain(queued.map(|q| (&*q.machine, format!("in the queue of {}", q.machine))))
    }

    fn lanes_of<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a LaneThere> + Clone {
        let lanes = self.lanes.iter();
        lanes.filter(move |l| l.key.eq_ignore_ascii_case(key) && l.status != "cancelled")
    }
}

/// What `spawn` made of an item.
#[derive(Clone, Debug)]
pub enum Spawned {
    /// It says it started a lane, and why where it did.
    Started(String),
    /// It ran and started none.
    Nothing(String),
    Failed(String),
}

/// A lane `queue run` started whose agent took no prompt since the claim.
#[derive(Clone, Debug)]
pub struct Unprompted {
    pub work_id: i64,
    pub key: String,
    pub repo: String,
    pub agent: String,
    /// The herdr workspace, as `spawn` names it.
    pub session: String,
    pub worktree: String,
    /// The tries that failed; a dialog is none, as its answer can still start the lane.
    pub failed: u32,
    /// Its newest failure is a [`DIALOG`].
    pub asks: bool,
}

/// How the reason starts when the agent waits for an answer.
pub const DIALOG: &str = "its agent shows a prompt of its own";

impl Unprompted {
    pub fn prompt(&self) -> String {
        format!("/chaperone:lane {} --work {}", self.key, self.work_id)
    }
}

pub(crate) const NO_PROMPT: &str = "status = 'claimed' AND last_heartbeat_at IS claimed_at";

/// With [`NO_PROMPT`], the end of a bot's run, whatever its agent does: nobody else would end it.
pub(crate) const LAPSED: &str =
    "(l.source = 'bot' AND l.lease_expires_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))";

pub(crate) const MERGED: &str =
    "EXISTS (SELECT 1 FROM events WHERE lane_id = lanes.id AND kind = 'pr.merged'
    AND lower(json_extract(payload_json, '$.pr')) = lower(lanes.pr_ref))";

const REVIEWED: &str = "(status IN ('queued', 'cancelled') AND EXISTS (SELECT 1 FROM events
    WHERE lane_id = lanes.id AND kind = 'check.finished'
      AND json_extract(payload_json, '$.check') IN ('review', 'local_review', 'pr_review')
      AND json_extract(payload_json, '$.outcome') = 'ran'))";

fn last_word(conn: &Connection, lane: i64) -> Result<Option<(i64, String, String)>, LedgerError> {
    let sql = format!(
        "SELECT id, at, iif({IS_HANDOFF}, 'handoff', json_extract(payload_json, '$.type'))
         FROM events WHERE lane_id = ?1
           AND ({IS_HANDOFF} OR kind = 'attention.recorded' AND json_extract(payload_json, '$.type')
             IN ('asked', 'answered', 'told', 'sent_back', 'prompted', 'settled', 'resumed'))
           AND id > (SELECT max(id) FROM events WHERE lane_id = ?1
             AND ({IS_HANDOFF} AND json_extract(payload_json, '$.handoff.ready') = 1
               OR kind = 'lane.ready_overridden' AND json_extract(payload_json, '$.ready') = 1))
         ORDER BY ({IS_HANDOFF}) DESC, id DESC LIMIT 1"
    );
    let word = |r: &Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
    Ok(conn.query_row(&sql, [lane], word).optional()?)
}

struct Place {
    repo: Option<String>,
    key: String,
    starts: bool,
}

fn full<'a>(what: &str, limit: u32, places: impl Iterator<Item = &'a Place>) -> Option<String> {
    let (starts, works): (Vec<_>, Vec<_>) = places.partition(|p| p.starts);
    if starts.len() + works.len() < limit as usize {
        return None;
    }
    let mut why = format!("{what} is at its limit of {limit}");
    let mut before = ": ";
    for (held, one, more) in [
        (works, "works", "work"),
        (starts, "starts first", "start first"),
    ] {
        let keys: Vec<_> = held.iter().map(|p| p.key.as_str()).collect();
        if !keys.is_empty() {
            let does = if keys.len() == 1 { one } else { more };
            why += &format!("{before}{} {does}", keys.join(", "));
            before = "; ";
        }
    }
    Some(why)
}

/// The repo of a `lanes` row.
pub(crate) const LANE_REPO: &str = "coalesce(repo_slug, CASE source WHEN 'github'
    THEN substr(source_id, 1, instr(source_id, '#') - 1) END)";

impl Ledger {
    /// Puts an issue at the end of the queue.
    pub fn queue_add(&self, actor: &Actor, add: &QueueAdd, dry_run: bool) -> Checked<Recorded> {
        let after: Result<Vec<_>, _> = add.after.iter().map(|k| parse_key(k)).collect();
        let (key, after) = match parse_key(&add.key).and_then(|key| Ok((key, after?))) {
            Ok(v) => v,
            Err(r) => return Ok(Err(r)),
        };
        let own = key.split_once('#').map(|(repo, _)| repo.to_string());
        let Some(repo) = add.repo.clone().or(own) else {
            return invalid(format!("{key} names no repo; pass --repo <owner/name>"));
        };
        let mut fields =
            json!({ "key": key, "label": add.label, "agent": add.agent, "after": after });
        if let Some(text) = add.source_text.as_ref().map(SourceText::capped) {
            if text.title.is_empty() {
                return invalid(format!("the title of {key} is blank"));
            }
            fields["source_text"] = json!(text);
        }
        let url = add.source_text.as_ref().and_then(|text| text.url.as_ref());
        if let Some(url) = url.filter(|url| one_line(url)) {
            fields["url"] = json!(url);
        }
        if let Some(cause) = &add.cause {
            if let Some(why) = cause.refused() {
                return invalid(why);
            }
            fields["cause"] = json!(cause);
        }
        self.queue_write(actor, EventKind::QueueAdded, Some(repo), fields, dry_run)
    }

    /// Queues a run of `bot` in `repo`, as `queue_add` does an issue.
    pub fn queue_bot(
        &self,
        actor: &Actor,
        bot: &Bot,
        repo: &str,
        token_limit: Option<i64>,
    ) -> Checked<Recorded> {
        if let Some(why) = self.bot_held(bot)? {
            return conflict(why);
        }
        let mut known = self.bot_repos()?.into_iter();
        let known = known.find(|(r, _)| r.eq_ignore_ascii_case(repo));
        let repo = known.as_ref().map_or(repo, |(known, _)| known);
        let its =
            |r: &BotRun| bots::of_key(&r.key) == Some(bot.id) && r.repo.eq_ignore_ascii_case(repo);
        for run in self.bot_runs()?.into_iter().filter(its) {
            let Some(why) = run.error else { continue };
            if run.status == "queued" {
                let _ = self.queue_remove(actor, &run.key, false)?;
            }
            for id in self.spawns_items(&run.key, "status = 'claimed'")? {
                // Refused while its lease is live: the next run that is queued ends it then.
                let _ = self.work_cancel(actor, id, Some(why.clone()), None, None, false)?;
            }
        }
        let cause = Cause {
            why: format!("a run of the bot {}, which Chaperone ships", bot.id),
            ..Cause::default()
        };
        let fields = json!({
            "key": bots::run_key(repo, bot, &self.now()?), "after": [], "cause": cause,
            "source_text": { "title": bot.title }, "token_limit": token_limit,
        });
        self.queue_write(
            actor,
            EventKind::QueueAdded,
            Some(repo.into()),
            fields,
            false,
        )
    }

    pub fn queue_text(&self, key: &str) -> Result<Option<SourceText>, LedgerError> {
        let sql = format!(
            "SELECT {} FROM queue_items WHERE key = ?1",
            added("$.source_text")
        );
        let text: Option<Option<String>> =
            (self.conn().query_row(&sql, [key], |r| r.get(0))).optional()?;
        let text = text.flatten().map(|t| serde_json::from_str(&t));
        Ok(text.transpose().map_err(std::io::Error::other)?)
    }

    fn slice_title(&self, key: &str) -> Result<Option<String>, LedgerError> {
        let title = slice::heading(self.conn(), key)?.map(|t| title_line(&t));
        Ok(title.filter(|t| !t.is_empty()))
    }

    /// Moves an item in front of `before`, or to the end.
    pub fn queue_move(
        &self,
        actor: &Actor,
        key: &str,
        before: Option<&str>,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let fields = json!({ "key": key.trim(), "before": before.map(str::trim) });
        self.queue_write(actor, EventKind::QueueMoved, None, fields, dry_run)
    }

    pub fn queue_remove(&self, actor: &Actor, key: &str, dry_run: bool) -> Checked<Recorded> {
        let fields = json!({ "key": key.trim() });
        let removed = self.queue_write(actor, EventKind::QueueRemoved, None, fields, dry_run)?;
        if removed.is_err() || dry_run {
            return Ok(removed);
        }
        for id in self.spawns_items(key, "status = 'queued'")? {
            let why = Some("taken out of the queue".into());
            if let Err(refused) = self.work_cancel(actor, id, why, None, None, false)? {
                return Ok(Err(refused));
            }
        }
        Ok(removed)
    }

    /// Drops waits of an item, which keeps its place, plan and marks.
    pub fn queue_unafter(
        &self,
        actor: &Actor,
        key: &str,
        after: &[String],
        dry_run: bool,
    ) -> Checked<Recorded> {
        let fields = json!({ "key": key.trim(), "after": after });
        self.queue_write(actor, EventKind::QueueUnafter, None, fields, dry_run)
    }

    /// Those of `keys` that no lane, queue or machine read has.
    pub fn queue_unseen(
        &self,
        keys: Vec<String>,
        elsewhere: &Elsewhere,
    ) -> Result<Vec<String>, LedgerError> {
        let mut unseen = Vec::new();
        for key in keys {
            if matches!(seen(self.conn(), &key, elsewhere)?, Seen::Nowhere(_)) {
                unseen.push(key);
            }
        }
        Ok(unseen)
    }

    /// Queued again, it has no mark: the mark is keyed by `added_at`.
    pub fn queue_mark(
        &self,
        actor: &Actor,
        key: &str,
        mark: Mark,
        dry_run: bool,
    ) -> Checked<Recorded> {
        if orchestrates(actor, None) {
            return invalid("only the owner says how an item reaches its lane".into());
        }
        let sql = "SELECT key, added_at, repo FROM queue_items WHERE key = ?1";
        let item: Option<(String, String, String)> = self
            .conn()
            .query_row(sql, [key.trim()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let Some((key, added_at, repo)) = item else {
            return Ok(Err(not_queued(key)));
        };
        let event_key = mark.event_key(&key, &added_at);
        let fields = json!({ "key": key, "added_at": added_at, "mark": mark.name() });
        let plan =
            |_: &Connection, _: &str| queue_event(EventKind::QueueMarked, Some(repo), fields);
        let (applied, _) =
            self.apply_planned(actor, Some(&event_key), None, dry_run, plan, |_, _, _| {
                Ok(())
            })?;
        Ok(recorded(applied, None))
    }

    pub fn queue_owes(&self, item: &QueueItem) -> Result<Option<String>, LedgerError> {
        let key = &item.key;
        if item.spec.is_none() {
            return Ok(Some(format!(
                "{key} has no plan: record it first, `chaperone spec create --parent {key} --file <plan>`"
            )));
        }
        let asked = approvals(&self.questions(None)?, item).next().is_some();
        Ok((!asked && self.marked(item, Mark::Approve)?).then(|| {
            format!(
                "the owner wants to approve the plan of {key}, and was not asked since it was queued: \
                 `chaperone ask --to owner --reason question.one_way`"
            )
        }))
    }

    pub fn marked(&self, item: &QueueItem, mark: Mark) -> Result<bool, LedgerError> {
        self.marked_at(&item.key, &item.added_at, mark)
    }

    fn marked_at(&self, key: &str, added_at: &str, mark: Mark) -> Result<bool, LedgerError> {
        let sql = "SELECT 1 FROM events WHERE idempotency_key = ?1";
        exists(self.conn(), sql, [mark.event_key(key, added_at)])
    }

    /// Whether an item starts without a plan: the owner sent it straight to a lane, or it is a
    /// bot's run.
    fn needs_no_plan(&self, key: &str, added_at: &str) -> Result<bool, LedgerError> {
        Ok(bots::of_key(key).is_some() || self.marked_at(key, added_at, Mark::Direct)?)
    }

    /// Whether the answer to `q` approves or holds a plan: its item is in the queue and needs one.
    pub(crate) fn decides_plan(&self, q: &Question) -> Result<bool, LedgerError> {
        let sql = "SELECT key, added_at FROM queue_items WHERE key = ?1 COLLATE NOCASE";
        let queued: Option<(String, String)> = self
            .conn()
            .query_row(sql, [&q.key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(match queued {
            Some((key, at)) if asks_for_plan(q) => !self.needs_no_plan(&key, &at)?,
            _ => false,
        })
    }

    fn unreleased(
        &self,
        item: &QueueItem,
        questions: &[Question],
    ) -> Result<Option<(&'static str, String)>, LedgerError> {
        if self.needs_no_plan(&item.key, &item.added_at)? {
            return Ok(None);
        }
        let mut open = of_key(questions, &item.key).filter(|q| q.answer.is_none());
        if let Some(q) = open.next() {
            let why = format!("question {} waits for the {}'s answer", q.id, q.to);
            return Ok(Some(("question", why)));
        }
        if let Some(q) = refused_plan(questions, item) {
            let why = format!(
                "its plan was not approved in question {}: being planned again",
                q.id
            );
            return Ok(Some(("planning", why)));
        }
        let released = self.orchestrator_decided(&item.thing())?;
        Ok((!released).then(|| ("planning", "being planned by its orchestrator".into())))
    }

    pub fn queue_reopen(&self, actor: &Actor, key: &str) -> Checked<()> {
        if let Some(why) = finished(self.conn(), key.trim())? {
            return conflict(why);
        }
        for id in self.spawns_items(key, "status = 'cancelled'")? {
            let reopen = UpdateInput {
                status: Some("queued".into()),
                reason: Some("queued again".into()),
                ..UpdateInput::default()
            };
            if let Err(refused) = self.work_update(actor, id, &reopen, None, None, false)? {
                return Ok(Err(refused));
            }
        }
        Ok(Ok(()))
    }

    fn spawns_items(&self, key: &str, status: &str) -> Result<Vec<i64>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT id FROM lanes WHERE {KEY_LANES} AND {status} AND id =
               (SELECT lane_id FROM events WHERE idempotency_key = 'create:lane:' || lanes.source_id)"
        ))?;
        let ids = stmt.query_map([key.trim()], |r| r.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    /// How many lanes may work at once in `repo`, or on the whole machine.
    pub fn queue_limit(
        &self,
        actor: &Actor,
        repo: Option<String>,
        lanes: u32,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let fields = json!({ "lanes": lanes });
        self.queue_write(actor, EventKind::QueueLimited, repo, fields, dry_run)
    }

    pub fn levels(&self) -> Result<BTreeMap<String, Level>, LedgerError> {
        levels(self.conn())
    }

    /// Two writes: one cut short between them never leaves the repo at auto, and the same
    /// call again ends it.
    pub fn level_set(
        &self,
        actor: &Actor,
        repo: &str,
        level: Level,
        path: &str,
        ready_cap: Option<u32>,
        dry_run: bool,
    ) -> Checked<()> {
        if orchestrates(actor, None) {
            return invalid("only the owner sets what runs by itself in a repo".into());
        }
        let queue = self.queue()?.repos.remove(&repo.to_lowercase());
        let mut kept = self.orchestrators()?.into_iter();
        let kept = kept.find(|o| o.repo.eq_ignore_ascii_case(repo));
        let kind = EventKind::QueueSwitched;
        if level != Level::Auto && queue.is_some() {
            let off = json!({ "on": false });
            if let Err(refused) = self.queue_write(actor, kind, Some(repo.into()), off, dry_run)? {
                return Ok(Err(refused));
            }
        }
        let context = self.context_limit(repo)?;
        let switched = match (level, &kept) {
            (Level::Off, None) => None,
            (Level::Off, Some(_)) => Some(None),
            (_, Some(o)) if o.path == path => None,
            _ => Some(Some((path, context))),
        };
        if let Some(on) = switched
            && let Err(refused) = self.orchestrator_switch(actor, repo, on, dry_run)?
        {
            return Ok(Err(refused));
        }
        let was = queue.map(|q| (q.path, q.ready_cap));
        let cap = ready_cap.or(self.last_set(repo, "ready_cap")?);
        let cap = cap.unwrap_or(READY_CAP);
        if level == Level::Auto && was != Some((path.into(), cap)) {
            let on = json!({ "on": true, "path": path, "ready_cap": cap });
            if let Err(refused) = self.queue_write(actor, kind, Some(repo.into()), on, dry_run)? {
                return Ok(Err(refused));
            }
        }
        Ok(Ok(()))
    }

    pub fn queue_switch(&self, actor: &Actor, on: bool, dry_run: bool) -> Checked<Recorded> {
        let fields = json!({ "on": on });
        self.queue_write(actor, EventKind::QueueSwitched, None, fields, dry_run)
    }

    /// Nothing can start now, whichever item is next.
    pub fn queue_stop(&self, actor: &Actor, why: &str) -> Checked<Recorded> {
        let fields = json!({ "why": why });
        self.queue_write(actor, EventKind::QueueFailed, None, fields, false)
    }

    /// Records what became of `item`'s start. The ledger decides whether a
    /// lane started: one of its key is claimed. A lane that is there though
    /// `spawn` started nothing is someone else's, a conflict.
    pub fn queue_start(
        &self,
        actor: &Actor,
        item: &QueueItem,
        spawned: Spawned,
    ) -> Checked<Recorded> {
        let mut lane = None;
        let plan = |conn: &Connection, _: &str| {
            lane = open_lane(conn, &item.key)?.map(|(id, _)| id);
            let (kind, why) = match (spawned, lane) {
                (Spawned::Started(why), Some(_)) => (EventKind::QueueStarted, why),
                (Spawned::Nothing(_), Some(id)) => {
                    return conflict(format!("{} is started: work item {id}", item.key));
                }
                (Spawned::Started(_), None) => (
                    EventKind::QueueFailed,
                    "spawn said it started, but no lane was claimed".into(),
                ),
                (Spawned::Nothing(why) | Spawned::Failed(why), _) => (EventKind::QueueFailed, why),
            };
            let fields = json!({ "key": item.key, "work_id": lane, "why": why });
            queue_event(kind, Some(item.repo.clone()), fields)
        };
        let (applied, _) = self.apply_planned(actor, None, None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, lane))
    }

    pub fn queue_unprompted(&self) -> Result<Vec<Unprompted>, LedgerError> {
        const WHY: &str = "json_extract(payload_json, '$.why')";
        let of = |kind: &str| {
            format!(
                "FROM events WHERE kind = '{kind}' AND at >= l.claimed_at
                   AND json_extract(payload_json, '$.work_id') = l.id"
            )
        };
        let (started, failed) = (of("queue.started"), of("queue.failed"));
        let mut stmt = self.conn().prepare(&format!(
            "SELECT l.id, l.source_id, coalesce({LANE_REPO}, ''), coalesce(l.agent, ''),
                    coalesce(l.session, ''), coalesce(l.worktree_path, ''),
                    (SELECT count(*) {failed} AND {WHY} NOT LIKE '{DIALOG}%'),
                    coalesce((SELECT {WHY} LIKE '{DIALOG}%' {failed} ORDER BY id DESC LIMIT 1), 0)
               FROM lanes l WHERE {NO_PROMPT} AND NOT coalesce({LAPSED}, 0) AND l.source_id IS NOT NULL
                AND EXISTS (SELECT 1 {started}) ORDER BY l.id"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok(Unprompted {
                work_id: r.get(0)?,
                key: r.get(1)?,
                repo: r.get(2)?,
                agent: r.get(3)?,
                session: r.get(4)?,
                worktree: r.get(5)?,
                failed: r.get(6)?,
                asks: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn queue_unstarted(
        &self,
        actor: &Actor,
        lane: &Unprompted,
        why: &str,
    ) -> Checked<Recorded> {
        let plan = |conn: &Connection, _: &str| {
            let still = format!("SELECT 1 FROM lanes l WHERE l.id = ?1 AND {NO_PROMPT}");
            if !exists(conn, &still, [lane.work_id])? {
                return conflict(format!("work item {} took its prompt", lane.work_id));
            }
            let fields = json!({ "key": lane.key, "work_id": lane.work_id, "why": why });
            queue_event(EventKind::QueueFailed, Some(lane.repo.clone()), fields)
        };
        let (applied, _) = self.apply_planned(actor, None, None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, Some(lane.work_id)))
    }

    fn mid_task(&self, work: i64) -> Result<bool, LedgerError> {
        let cut_off = "SELECT 1 FROM events WHERE id = (SELECT max(id) FROM events
             WHERE lane_id = ?1 AND kind = 'attention.recorded'
                 AND json_extract(payload_json, '$.type')
                   IN ('answered', 'told', 'sent_back', 'prompted', 'nudged', 'stopped')
               OR idempotency_key >= 'session.held:' AND idempotency_key < 'session.held;'
                 AND json_extract(payload_json, '$.work') = ?1)
           AND json_extract(payload_json, '$.type') = 'stopped'";
        let mut holds = self.session_holds(None)?.into_iter();
        Ok(holds.any(|h| h.on && h.work == Some(work))
            || running_check(self.conn(), work)?.is_some()
            || exists(self.conn(), cut_off, [work])?)
    }

    pub fn queue_settle(
        &self,
        actor: &Actor,
        work: i64,
        told: &Told,
        head: &str,
    ) -> Checked<Recorded> {
        let plan = |conn: &Connection, _: &str| {
            if last_word(conn, work)?.is_none_or(|(event, _, _)| event != told.event) {
                return conflict(format!("work item {work} was told something else since"));
            }
            let kind = if told.settled { "resumed" } else { "settled" };
            let mut payload = Payload::default();
            payload.rest.extend([
                ("type".into(), json!(kind)),
                ("by".into(), json!("harness")),
                ("commit".into(), json!(head)),
                ("after".into(), json!(told.event)),
            ]);
            Ok(Ok(check_event(EventKind::AttentionRecorded, work, payload)))
        };
        let (applied, _) = self.apply_planned(actor, None, None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, Some(work)))
    }

    fn queue_write(
        &self,
        actor: &Actor,
        kind: EventKind,
        repo: Option<String>,
        fields: Value,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let plan = |_: &Connection, _: &str| queue_event(kind, repo, fields);
        let (applied, _) =
            self.apply_planned(actor, None, None, dry_run, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }

    /// The queue as of one snapshot. An item that waits does not hold back
    /// those behind it; one that may start counts against the limits for them.
    pub fn queue(&self) -> Result<Queue, LedgerError> {
        self.queue_with(&Elsewhere::default())
    }

    pub fn queue_with(&self, elsewhere: &Elsewhere) -> Result<Queue, LedgerError> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Deferred)?;
        check_schema(&tx)?;
        let mut limits = Limits::default();
        let mut stmt = tx.prepare("SELECT repo, lanes FROM queue_limits ORDER BY repo")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))? {
            match row? {
                (repo, lanes) if repo.is_empty() => limits.machine = Some(lanes),
                (repo, lanes) => drop(limits.repos.insert(repo.to_lowercase(), lanes)),
            }
        }
        let mut running = tx
            .prepare(&format!(
                "SELECT id, source_id, {LANE_REPO}, status FROM lanes
                 WHERE status NOT IN ('queued', 'done', 'cancelled') AND NOT {MERGED} ORDER BY id"
            ))?
            .query_map([], |r| {
                Ok(Running {
                    work_id: r.get(0)?,
                    key: r.get(1)?,
                    repo: r.get(2)?,
                    status: r.get(3)?,
                    waits_for_merge: false,
                    told: None,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let unstarted = bots::unstarted(&tx)?;
        running.retain(|r| !unstarted.iter().any(|u| u.over && u.work_id == r.work_id));
        let spec = SPEC_FOR_KEY.replace("?1", "queue_items.key");
        let mut items = tx
            .prepare(&format!(
                "SELECT key, repo, label, agent, after_json, added_at, failed, error,
                   (SELECT external_key FROM specs WHERE id = ({spec})),
                   (SELECT json_group_array(event_id) FROM spec_versions WHERE spec_id = ({spec})),
                   coalesce((SELECT json_extract(payload_json, '$.start_after') FROM events
                     WHERE idempotency_key = 'decided:queued:' || key || ':' || added_at), '[]'),
                   {}
                 FROM queue_items ORDER BY pos",
                added("$.source_text.title")
            ))?
            .query_map([], |r| {
                Ok(QueueItem {
                    key: r.get(0)?,
                    repo: r.get(1)?,
                    label: r.get(2)?,
                    agent: r.get(3)?,
                    after: json_list(r, 4)?,
                    added_at: r.get(5)?,
                    full_send: None,
                    failed: r.get(6)?,
                    error: r.get(7)?,
                    spec: r.get(8)?,
                    planned: json_list(r, 9)?,
                    after_for_files: json_list(r, 10)?,
                    title: r.get(11)?,
                    stage: "ready",
                    waiting: None,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for item in items.iter_mut().filter(|i| i.title.is_none()) {
            item.title = self.slice_title(&item.key)?;
        }
        for item in &mut items {
            item.full_send = full_send::of_item(&tx, &item.key, &item.added_at)?;
        }

        let levels = levels(&tx)?;
        let questions = self.questions(None)?;

        let stop = |kind: &str| -> Result<Option<String>, LedgerError> {
            let sql = "SELECT why FROM queue_stops WHERE kind = ?1";
            Ok(tx.query_row(sql, [kind], |r| r.get(0)).optional()?)
        };
        let (paused, stopped) = (stop("paused")?.is_some(), stop("start")?);
        let mut repos = tx
            .prepare("SELECT lower(repo), path, ready_cap FROM queue_repos")?
            .query_map([], |r| {
                let repo = QueueRepo {
                    path: r.get(1)?,
                    ready_cap: r.get(2)?,
                    ready: 0,
                };
                Ok((r.get(0)?, repo))
            })?
            .collect::<rusqlite::Result<BTreeMap<String, _>>>()?;
        self.work_board_each(&self.now()?, |b| {
            let id = b.item.id;
            let lane = running.iter_mut().find(|r| r.work_id == id);
            let Some(lane) = lane.filter(|_| b.ready && b.item.pr_ref.is_some()) else {
                return Ok(());
            };
            let repo = lane.repo.as_ref().map(|r| r.to_lowercase());
            if let Some(repo) = repo.and_then(|r| repos.get_mut(&r)) {
                repo.ready += 1;
            }
            let asks = questions
                .iter()
                .any(|q| q.work_id == Some(id) && q.answer.is_none());
            if lane.status == "blocked" || asks {
                return Ok(());
            }
            let word = last_word(self.conn(), id)?;
            lane.waits_for_merge = word.as_ref().is_none_or(|(_, _, kind)| kind == "settled");
            let commit = b.handoff.and_then(|h| h.handoff.commit);
            if !lane.waits_for_merge && self.mid_task(id)? {
                return Ok(());
            }
            lane.told = word
                .filter(|(_, _, kind)| kind != "handoff")
                .zip(commit)
                .map(|((event, at, kind), commit)| Told {
                    event,
                    at,
                    commit,
                    settled: kind == "settled",
                });
            Ok::<_, LedgerError>(())
        })??;

        let mut stops = tx
            .prepare(&format!(
                "SELECT l.id, l.source_id, l.repo_slug, json_extract(e.payload_json, '$.why'),
                   EXISTS (SELECT 1 FROM events WHERE kind = 'queue.started' AND at >= l.claimed_at
                     AND json_extract(payload_json, '$.work_id') = l.id), max(e.id)
                 FROM lanes l JOIN events e ON e.kind = 'queue.failed'
                   AND json_extract(e.payload_json, '$.work_id') = l.id AND e.at >= l.claimed_at
                 WHERE {NO_PROMPT} GROUP BY l.id"
            ))?
            .query_map([], |r| {
                let (id, why): (i64, String) = (r.get(0)?, r.get(3)?);
                Ok(Stop {
                    key: r.get(1)?,
                    repo: r.get(2)?,
                    why: match r.get(4)? {
                        true => format!("work item {id} did not start: {why}"),
                        false => format!("spawn failed after work item {id} was claimed: {why}"),
                    },
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let working = running.iter().filter(|r| !r.waits_for_merge);
        let mut places: Vec<_> = working
            .map(|r| Place {
                repo: r.repo.clone(),
                key: (r.key.clone()).unwrap_or_else(|| format!("work item {}", r.work_id)),
                starts: false,
            })
            .collect();
        let (mut some_for_owner, mut all_for_owner) = (false, places.is_empty() && !paused);
        for item in &mut items {
            let mut held = elsewhere.holds(&item.key, Some(&item.added_at));
            let mut why = held.next().map(|(_, what)| what);
            drop(held);
            let (mut owners, mut behind) = (false, false);
            let level = levels.get(&item.repo.to_lowercase());
            let level = *level.unwrap_or(&Level::Off);
            if let Some(holds) = level.holds(&item.repo, None) {
                why = why.or(Some(holds));
            } else if let Some((stage, unreleased)) = self.unreleased(item, &questions)? {
                item.stage = stage;
                let mut open = of_key(&questions, &item.key).filter(|q| q.answer.is_none());
                owners = why.is_none() && stage == "question" && open.all(|q| q.to == "owner");
                why = why.or(Some(unreleased));
            }
            if let Some(bot) = bots::of_key(&item.key) {
                why = why.or(bots::holds(&tx, bot)?);
            }
            for key in &item.after {
                let for_files = !item.firm_waits().any(|k| k == key);
                if why.is_none()
                    && let Some(what) = uncleared(&tx, &item.key, key, elsewhere, for_files)?
                {
                    why = Some(format!("after {key}: {what}"));
                    let is_it = |r: &Running| {
                        let of = r.key.as_deref();
                        r.waits_for_merge && of.is_some_and(|of| of.eq_ignore_ascii_case(key))
                    };
                    owners = running.iter().any(is_it);
                    behind = queued(&tx, key)?;
                }
            }
            let repo_limit = limits.repos.get(&item.repo.to_lowercase());
            let mut needs = |repo: &str, key: Option<&str>, why: String| {
                let stop = Stop {
                    repo: Some(repo.into()),
                    key: key.map(String::from),
                    why: why.clone(),
                };
                if !stops.contains(&stop) {
                    stops.push(stop);
                }
                why
            };
            let on = repos.get_key_value(&item.repo.to_lowercase());
            item.waiting = why
                .or_else(|| {
                    let error = item.error.as_ref().filter(|_| item.failed >= TRIES)?;
                    let again = match bots::of_key(&item.key) {
                        Some(bot) => format!(
                            "to run it again: `chaperone queue remove {}`, then `chaperone bots run {bot} --repo {}`",
                            item.key, item.repo
                        ),
                        None => "to try again: queue remove, then queue add".into(),
                    };
                    let why = format!(
                        "its start failed {} times: {error} ({again})",
                        item.failed
                    );
                    Some(needs(&item.repo, Some(&item.key), why))
                })
                .or_else(|| {
                    let (repo, on) = on.filter(|(_, on)| on.ready >= on.ready_cap)?;
                    let why = format!(
                        "its ready PRs are at the cap of {} (to change it: `chaperone queue level auto {} \
                         --ready <n>`)",
                        on.ready_cap, on.path
                    );
                    owners = true;
                    Some(needs(repo, None, why))
                })
                .or_else(|| paused.then(|| "paused: `chaperone queue resume`".into()))
                .or_else(|| elsewhere.github.clone().filter(|_| pr_ref_ok(&item.key)))
                .or_else(|| elsewhere.claude.clone().filter(|_| item.on_claude()))
                .or_else(|| {
                    let of = |p: &&Place| {
                        let repo = p.repo.as_deref();
                        repo.is_some_and(|r| r.eq_ignore_ascii_case(&item.repo))
                    };
                    full(&item.repo, *repo_limit?, places.iter().filter(of))
                })
                .or_else(|| match limits.machine {
                    None => Some("no machine limit is set: `chaperone queue limit <n>`".into()),
                    Some(n) => full("the machine", n, places.iter()),
                });
            some_for_owner |= owners;
            all_for_owner &= owners || behind;
            if item.waiting.is_none() {
                places.push(Place {
                    repo: Some(item.repo.clone()),
                    key: item.key.clone(),
                    starts: true,
                });
            }
        }
        if some_for_owner && all_for_owner {
            let mut why = format!(
                "nothing can start: no lane works, and all that is queued ({}) waits for you to merge or answer",
                items.len()
            );
            for cap in stops.extract_if(.., |s| s.key.is_none()) {
                why += &format!("; {}: {}", cap.repo.unwrap_or_default(), cap.why);
            }
            stops.push(Stop {
                repo: None,
                key: None,
                why,
            });
        }
        if let Some(why) = &stopped
            && items.iter().any(|i| i.waiting.is_none())
        {
            let why = why.clone();
            stops.insert(
                0,
                Stop {
                    repo: None,
                    key: None,
                    why,
                },
            );
        }
        Ok(Queue {
            items,
            running,
            limits,
            repos,
            levels,
            paused,
            stopped,
            stops,
        })
    }
}

impl QueueItem {
    pub fn thing(&self) -> String {
        format!("queued:{}:{}", self.key, self.added_at)
    }

    pub fn on_claude(&self) -> bool {
        !matches!(self.agent.as_deref(), Some("codex" | "cursor"))
    }

    /// The waits that hold it also while nothing is known of the key.
    pub fn firm_waits(&self) -> impl Iterator<Item = &String> {
        let for_files = |key: &String| {
            let mut of = self.after_for_files.iter();
            of.any(|k| k.eq_ignore_ascii_case(key))
        };
        self.after.iter().filter(move |key| !for_files(key))
    }
}

fn of_key<'a>(questions: &'a [Question], key: &'a str) -> impl Iterator<Item = &'a Question> {
    let of = move |q: &&Question| {
        q.key
            .as_deref()
            .is_some_and(|k| k.eq_ignore_ascii_case(key))
    };
    questions.iter().filter(of)
}

fn approvals<'a>(
    questions: &'a [Question],
    item: &'a QueueItem,
) -> impl Iterator<Item = &'a Question> {
    of_key(questions, &item.key)
        .filter(|q| asks_for_plan(q) && (q.answer.as_ref()).is_none_or(|a| a.at >= item.added_at))
}

fn asks_for_plan(q: &Question) -> bool {
    q.reason.as_deref() == Some("question.one_way")
}

/// A no holds the item until the plan has changed since and the owner was asked about it again.
pub fn refused_plan<'a>(questions: &'a [Question], item: &'a QueueItem) -> Option<&'a Question> {
    let newest = approvals(questions, item).map(|q| q.id).max();
    let settled = item.planned.iter().filter(|v| newest > Some(**v)).max();
    approvals(questions, item).find(|q| {
        q.answer
            .as_ref()
            .is_some_and(|a| settled < Some(&a.id) && !approves(&a.text))
    })
}

fn json_list<T: serde::de::DeserializeOwned>(r: &Row, i: usize) -> rusqlite::Result<Vec<T>> {
    let text: String = r.get(i)?;
    serde_json::from_str(&text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, e.into())
    })
}

fn not_queued(key: &str) -> Refusal {
    Refusal::NotFoundRef {
        entity: "queue item",
        reference: key.into(),
    }
}

fn queue_event(kind: EventKind, repo: Option<String>, fields: Value) -> Checked<Mutation> {
    let payload = Payload {
        repo,
        rest: serde_json::from_value(fields).map_err(std::io::Error::other)?,
        ..Payload::default()
    };
    Ok(Ok(Mutation::Event {
        kind,
        lane_id: None,
        spec_id: None,
        payload,
    }))
}

/// The lane of `key` that is past `queued` and open, and its status.
fn open_lane(conn: &Connection, key: &str) -> Result<Option<(i64, String)>, LedgerError> {
    let sql = format!(
        "SELECT id, status FROM lanes WHERE {KEY_LANES}
           AND status NOT IN ('queued', 'done', 'cancelled')"
    );
    Ok(conn
        .query_row(&sql, [key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

/// Why `key` takes no second lane: it would go on with the first one's review and verdict.
fn finished(conn: &Connection, key: &str) -> Result<Option<String>, LedgerError> {
    let sql = format!(
        "SELECT id, CASE WHEN status = 'done' THEN 'is done' WHEN {MERGED} THEN 'is merged'
           ELSE 'was reviewed' END FROM lanes
         WHERE {KEY_LANES} AND (status = 'done' OR {MERGED} OR {REVIEWED})"
    );
    let found = conn.query_row(&sql, [key], |r| {
        let (id, what): (i64, String) = (r.get(0)?, r.get(1)?);
        Ok(format!(
            "{key} is finished: work item {id} {what}; follow-up work needs a new issue"
        ))
    });
    Ok(found.optional()?)
}

pub(crate) fn way_back(conn: &Connection, item: &WorkItem) -> Result<String, LedgerError> {
    let Some(key) = item.source_key.as_ref().and_then(|k| parse_key(k).ok()) else {
        return Ok("follow-up work needs a new issue".into());
    };
    let queue = || {
        let repo = match &item.repo_slug {
            _ if key.contains('#') => String::new(),
            repo => format!(" --repo {}", repo.as_deref().unwrap_or("<owner/name>")),
        };
        format!("queue the issue again with `chaperone queue add {key}{repo}`")
    };
    Ok(finished(conn, &key)?.unwrap_or_else(queue))
}

enum Seen {
    Cleared,
    Holds(String),
    Nowhere(String),
}

pub fn unafter(item: &str, after: &str, on: Option<&str>) -> String {
    let on = on.map_or(String::new(), |m| format!(" --machine {m}"));
    format!("to drop the wait: `chaperone queue{on} remove {item} --after {after}`")
}

fn uncleared(
    conn: &Connection,
    item: &str,
    key: &str,
    elsewhere: &Elsewhere,
    for_files: bool,
) -> Result<Option<String>, LedgerError> {
    let mut why = match seen(conn, key, elsewhere)? {
        Seen::Cleared => return Ok(None),
        Seen::Holds(what) => return Ok(Some(what)),
        Seen::Nowhere(_) if for_files => return Ok(None),
        Seen::Nowhere(why) => why,
    };
    for unread in &elsewhere.unread {
        why += &format!("; {unread}");
    }
    match elsewhere.issues.get(&key.to_lowercase()) {
        Some(None) => return Ok(None),
        Some(Some(what)) => why += &format!("; {what}"),
        None if key.contains('#') => why += "; the next `queue run` asks GitHub",
        None => {}
    }
    Ok(Some(format!("{why} ({})", unafter(item, key, None))))
}

fn seen(conn: &Connection, key: &str, elsewhere: &Elsewhere) -> Result<Seen, LedgerError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id, status, status = 'done' OR {MERGED} FROM lanes
         WHERE {KEY_LANES} ORDER BY id"
    ))?;
    let lanes: Vec<(i64, String, bool)> = stmt
        .query_map([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut live = lanes.iter().filter(|(_, status, _)| status != "cancelled");
    if let Some((id, status, _)) = live.clone().find(|(_, _, cleared)| !cleared) {
        return Ok(Seen::Holds(format!("work item {id} is {status}")));
    }
    let mut there = elsewhere.lanes_of(key);
    if let Some(l) = there.clone().find(|l| l.status != "done" && !l.merged) {
        let (id, machine, status) = (l.work_id, &l.machine, &l.status);
        let why = format!("work item {id} on {machine} is {status}");
        return Ok(Seen::Holds(why));
    }
    if live.next().is_some() || there.next().is_some() {
        return Ok(Seen::Cleared);
    }
    if queued(conn, key)? {
        return Ok(Seen::Holds("still in the queue".into()));
    }
    if let Some((_, what)) = elsewhere.holds(key, None).next() {
        return Ok(Seen::Holds(format!("still {what}")));
    }
    Ok(Seen::Nowhere(match lanes.last() {
        Some((id, ..)) => format!("work item {id} was cancelled"),
        None => "not in the queue and never started".into(),
    }))
}

pub(crate) fn circular(conn: &Connection, key: &str, after: &str) -> Result<bool, LedgerError> {
    exists(
        conn,
        "WITH RECURSIVE up(key) AS (
           SELECT value FROM json_each(?2)
           UNION
           SELECT a.value FROM up JOIN queue_items q ON q.key = up.key, json_each(q.after_json) a)
         SELECT 1 FROM up WHERE key = ?1 COLLATE NOCASE",
        params![key, after],
    )
}

pub(crate) fn queued(conn: &Connection, key: &str) -> Result<bool, LedgerError> {
    exists(conn, "SELECT 1 FROM queue_items WHERE key = ?1", [key])
}

fn invalid<T>(message: String) -> Checked<T> {
    Ok(Err(Refusal::InvalidInput(message)))
}

fn conflict<T>(message: String) -> Checked<T> {
    Ok(Err(Refusal::Conflict {
        entity: "queue item",
        message,
    }))
}

/// A tracker key is stored uppercase, as `work create` stores a Linear one.
fn parse_key(raw: &str) -> Result<String, Refusal> {
    let (raw, upper) = (raw.trim(), raw.trim().to_uppercase());
    if pr_ref_ok(raw) {
        return Ok(raw.into());
    }
    if issue_key_ok(&upper) {
        return Ok(upper);
    }
    Err(Refusal::InvalidInput(format!(
        "a queue key is owner/repo#N or TEAM-123, got '{raw}'"
    )))
}

/// The write's checks on a `queue.*` event.
pub(crate) fn guard(conn: &Connection, event: &Event) -> Checked<()> {
    let p = &event.payload;
    let text = |k: &str| p.rest.get(k).and_then(Value::as_str);
    if event.lane_id.is_some() || event.spec_id.is_some() || !p.changed.is_empty() {
        return invalid(format!("{} names no lane or spec", event.kind));
    }
    if let Some(repo) = p.repo.as_deref().filter(|r| !repo_slug_ok(r)) {
        return Ok(Err(repo_refusal(repo)));
    }
    if event.kind == EventKind::QueueLimited {
        if p.rest.get("lanes").and_then(Value::as_u64).is_none() {
            return invalid("queue.limited needs lanes".into());
        }
        return Ok(Ok(()));
    }
    if matches!(
        event.kind,
        EventKind::QueueSwitched | EventKind::QueueStarted | EventKind::QueueFailed
    ) {
        return Ok(Ok(()));
    }
    let Some(key) = text("key") else {
        return invalid(format!("{} needs a key", event.kind));
    };
    if event.kind != EventKind::QueueAdded {
        for key in [Some(key), text("before")].into_iter().flatten() {
            if !queued(conn, key)? {
                return Ok(Err(not_queued(key)));
            }
        }
        if event.kind == EventKind::QueueUnafter {
            let after = p.rest.get("after").unwrap_or(&Value::Null).to_string();
            let sql = "SELECT value FROM json_each(?2) WHERE value COLLATE NOCASE NOT IN
                (SELECT a.value FROM queue_items, json_each(after_json) a WHERE queue_items.key = ?1)";
            let unknown = conn.query_row(sql, params![key, after], |r| r.get::<_, String>(0));
            if let Some(other) = unknown.optional()? {
                return Ok(Err(Refusal::NotFoundRef {
                    entity: "--after of the queue item",
                    reference: other,
                }));
            }
        }
        return Ok(Ok(()));
    }
    let after = p.rest.get("after").filter(|a| a.is_array());
    let (Some(after), Some(_)) = (after, &p.repo) else {
        return invalid("queue.added needs a repo and the keys it is after".into());
    };
    if text("label").is_some_and(|l| !one_line(l)) {
        return invalid("--label is one non-blank line".into());
    }
    if queued(conn, key)? {
        return conflict(format!("{key} is in the queue already"));
    }
    if let Some((id, status)) = open_lane(conn, key)? {
        return conflict(format!("{key} is started: work item {id} is {status}"));
    }
    if let Some(why) = finished(conn, key)? {
        return conflict(why);
    }
    if circular(conn, key, &after.to_string())? {
        return invalid(format!("{key} would wait for itself through --after"));
    }
    Ok(Ok(()))
}

pub(crate) fn fold(conn: &Connection, e: &Event) -> Result<(), LedgerError> {
    let p = &e.payload;
    let text = |k: &str| p.rest.get(k).and_then(Value::as_str);
    let key = text("key");
    match e.kind {
        EventKind::QueueAdded => {
            conn.execute(
                "INSERT INTO queue_items (key, pos, repo, label, agent, after_json, added_at)
                 SELECT ?1, coalesce(max(pos), 0) + 1, ?2, ?3, ?4, ?5, ?6 FROM queue_items",
                params![
                    key,
                    p.repo,
                    text("label"),
                    text("agent"),
                    p.rest["after"].to_string(),
                    e.at
                ],
            )?;
        }
        EventKind::QueueMoved => {
            let end = "(SELECT max(pos) + 1 FROM queue_items)";
            let to: i64 = conn.query_row(
                &format!("SELECT coalesce((SELECT pos FROM queue_items WHERE key = ?1), {end})"),
                [text("before")],
                |r| r.get(0),
            )?;
            conn.execute("UPDATE queue_items SET pos = pos + 1 WHERE pos >= ?1", [to])?;
            conn.execute(
                "UPDATE queue_items SET pos = ?2 WHERE key = ?1",
                params![key, to],
            )?;
        }
        EventKind::QueueRemoved => {
            conn.execute("DELETE FROM queue_items WHERE key = ?1", [key])?;
        }
        EventKind::QueueUnafter => {
            conn.execute(
                "UPDATE queue_items SET after_json = (SELECT json_group_array(value)
                   FROM json_each(after_json) WHERE value COLLATE NOCASE NOT IN
                     (SELECT value FROM json_each(?2))) WHERE key = ?1",
                params![key, p.rest["after"].to_string()],
            )?;
        }
        EventKind::QueueSwitched => match (&p.repo, p.rest["on"] == true) {
            (Some(repo), true) => {
                conn.execute(
                    "INSERT OR REPLACE INTO queue_repos VALUES (?1, ?2, ?3)",
                    params![repo, text("path"), p.rest["ready_cap"].as_i64()],
                )?;
            }
            (Some(repo), false) => {
                conn.execute("DELETE FROM queue_repos WHERE repo = ?1", [repo])?;
            }
            (None, true) => {
                conn.execute("DELETE FROM queue_stops WHERE kind = 'paused'", [])?;
            }
            (None, false) => {
                conn.execute(
                    "INSERT OR REPLACE INTO queue_stops VALUES ('paused', '', ?1)",
                    [&e.at],
                )?;
            }
        },
        EventKind::QueueStarted => {
            conn.execute("DELETE FROM queue_stops WHERE kind = 'start'", [])?;
        }
        EventKind::QueueFailed if key.is_some() => {
            conn.execute(
                "UPDATE queue_items SET failed = failed + 1, error = ?2 WHERE key = ?1",
                params![key, text("why")],
            )?;
        }
        EventKind::QueueFailed => {
            conn.execute(
                "INSERT OR REPLACE INTO queue_stops VALUES ('start', ?1, ?2)",
                params![text("why"), e.at],
            )?;
        }
        _ => {
            conn.execute(
                "INSERT INTO queue_limits VALUES (coalesce(?1, ''), ?2, ?3)
                 ON CONFLICT (repo) DO UPDATE SET lanes = excluded.lanes,
                   updated_at = excluded.updated_at",
                params![p.repo, p.rest["lanes"].as_i64(), e.at],
            )?;
        }
    }
    Ok(())
}

/// Puts `keys` first, in that order, among `repo`'s items, within the places
/// those items hold now: other repos' items keep theirs.
pub(crate) fn reorder(conn: &Connection, repo: &str, keys: &[&str]) -> Result<(), LedgerError> {
    let sql = "SELECT pos, key FROM queue_items WHERE repo = ?1 COLLATE NOCASE ORDER BY pos";
    let (places, mut order): (Vec<i64>, Vec<String>) = conn
        .prepare(sql)?
        .query_map([repo], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, String)>>>()?
        .into_iter()
        .unzip();
    let first = |key: &String| keys.iter().position(|k| k.eq_ignore_ascii_case(key));
    order.sort_by_key(|key| first(key).unwrap_or(keys.len()));
    for (pos, key) in places.iter().zip(&order) {
        let sql = "UPDATE queue_items SET pos = ?1 WHERE key = ?2";
        conn.execute(sql, params![pos, key])?;
    }
    Ok(())
}

/// The repo a queued key's lane runs in.
pub(crate) fn repo_of(conn: &Connection, key: Option<&str>) -> Result<Option<String>, LedgerError> {
    let sql = "SELECT repo FROM queue_items WHERE key = ?1";
    Ok(conn.query_row(sql, [key], |r| r.get(0)).optional()?)
}

/// A lane was claimed: its issue leaves the queue.
pub(crate) fn claimed(conn: &Connection, lane: Option<i64>) -> Result<(), LedgerError> {
    conn.execute(
        "DELETE FROM queue_items WHERE key = (SELECT source_id FROM lanes
           WHERE id = ?1 AND source IN ('linear', 'issue', 'github', 'bot'))",
        [lane],
    )?;
    Ok(())
}
