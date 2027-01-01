//! The bots Chaperone ships (#841, docs/bots.md). A run of one is an ordinary lane whose task is the
//! text here.

use rusqlite::{Connection, OptionalExtension};
use serde_json::json;

use crate::checks::{Recorded, recorded};
use crate::ledger::{Actor, Checked, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal};
use crate::queue::{DIALOG, LAPSED, MERGED, NO_PROMPT, TRIES};
use crate::usage::FRESH;
use crate::work::{CreateInput, IS_HANDOFF, WorkItem, repo_slug_ok};

pub const SOURCE: &str = "bot";

/// How the reason of a run that was stopped for it starts; what went wrong follows.
pub const UNCOUNTED: &str = "its tokens could not be counted: ";

/// How the reason of a run whose agent never took its prompt starts; why follows.
const UNSTARTED: &str = "it did not start: ";

#[derive(Debug)]
pub struct Bot {
    pub id: &'static str,
    pub title: &'static str,
    pub task: &'static str,
    /// It reads what was recorded for every repo, on every machine: the numbers of each are sent to where it runs,
    /// and what a run posts is checked for the others' names.
    pub reads_every_repo: bool,
}

pub const BOTS: &[Bot] = &[
    Bot {
        id: "checks",
        title: "Turn a written rule into a check",
        task: include_str!("../../../pipelines/bots/checks.md"),
        reads_every_repo: false,
    },
    Bot {
        id: "changes",
        title: "Fix one thing a change to Chaperone made worse",
        task: include_str!("../../../pipelines/bots/changes.md"),
        reads_every_repo: true,
    },
];

pub fn named(id: &str) -> Result<&'static Bot, Refusal> {
    let bot = BOTS.iter().find(|b| b.id.eq_ignore_ascii_case(id));
    bot.ok_or_else(|| Refusal::NotFoundRef {
        entity: "bot",
        reference: id.into(),
    })
}

/// `bot/<id>-<yymmddhhmmssmmm>/<owner>/<repo>#1`, `at` in UTC. The owner's `spawn` takes it as an
/// issue's key, and names the lane by what is after `bot/`: two times give two names
/// however long the repo's is.
pub fn run_key(repo: &str, bot: &Bot, at: &str) -> String {
    let digits: String = at.chars().filter(char::is_ascii_digit).collect();
    format!("{SOURCE}/{}-{}/{repo}#1", bot.id, &digits[2..17])
}

/// The bot's id in the key of a run, in any case: `spawn` uppercases a key for some trackers.
pub fn of_key(key: &str) -> Option<&str> {
    let (source, rest) = key.trim().strip_suffix("#1")?.split_once('/')?;
    let (run, repo) = rest.split_once('/')?;
    let (id, at) = run.rsplit_once('-')?;
    let timed = at.len() == 15 && at.chars().all(|c| c.is_ascii_digit());
    (source.eq_ignore_ascii_case(SOURCE) && timed && repo_slug_ok(repo) && !id.is_empty())
        .then_some(id)
}

/// Whether `item` is a run of a bot that reads every repo.
pub fn reads_every_repo(item: &WorkItem) -> bool {
    let id = item.source_id.as_deref().and_then(of_key);
    let bot = id.filter(|_| item.source == SOURCE).map(named);
    bot.is_some_and(|bot| bot.is_ok_and(|bot| bot.reads_every_repo))
}

/// What a create under a run's key makes, whatever its caller says the work is.
pub(crate) fn create(conn: &Connection, input: &CreateInput) -> Checked<Option<CreateInput>> {
    let Some((key, id)) = (input.source_id.as_deref()).and_then(|k| Some((k.trim(), of_key(k)?)))
    else {
        return Ok(Ok(None));
    };
    let sql = "SELECT key, repo FROM queue_items WHERE key = ?1 COLLATE NOCASE
         UNION ALL SELECT source_id, repo_slug FROM lanes
           WHERE source = 'bot' AND source_id = ?1 COLLATE NOCASE LIMIT 1";
    let run = conn.query_row(sql, [key], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)));
    let Some((key, repo)) = run.optional()? else {
        return Ok(Err(Refusal::InvalidInput(format!(
            "{key} is no run of a bot: only `chaperone bots run` starts one"
        ))));
    };
    Ok(named(id).map(|bot| {
        Some(CreateInput {
            title: bot.title.into(),
            source: Some(SOURCE.into()),
            idempotency_key: Some(format!("lane:{key}")),
            source_id: Some(key),
            repo,
            ..input.clone()
        })
    }))
}

/// Why the run of bot `id` does not start, None when it may.
pub(crate) fn holds(conn: &Connection, id: &str) -> Result<Option<String>, LedgerError> {
    if named(id).is_err() {
        return Ok(Some(format!("this chaperone ships no bot {id}")));
    }
    let sql = "SELECT json_extract(payload_json, '$.act') = 'pause' FROM events
         WHERE kind = 'bot.asked' AND json_extract(payload_json, '$.bot') = ?1 COLLATE NOCASE ORDER BY id DESC LIMIT 1";
    let paused = conn.query_row(sql, [id], |r| r.get(0)).optional()?;
    Ok((paused == Some(true)).then(|| {
        let id = id.to_lowercase();
        format!("the bot {id} is paused: `chaperone bots resume {id}`")
    }))
}

/// A run that is a lane whose agent took no prompt, and whose start failed or whose lease is over.
pub(crate) struct Unstarted {
    pub work_id: i64,
    key: String,
    why: String,
    /// Nothing prompts its agent any more.
    pub over: bool,
}

pub(crate) fn unstarted(conn: &Connection) -> Result<Vec<Unstarted>, LedgerError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT l.id, l.source_id,
           coalesce(json_extract(e.payload_json, '$.why'), 'its agent took no prompt before its lease was over'),
           coalesce({LAPSED}, 0) OR sum(json_extract(e.payload_json, '$.why') NOT LIKE '{DIALOG}%') >= {TRIES} OR NOT EXISTS (SELECT 1 FROM events WHERE kind = 'queue.started'
             AND at >= l.claimed_at AND json_extract(payload_json, '$.work_id') = l.id), max(e.id)
         FROM lanes l LEFT JOIN events e ON e.kind = 'queue.failed'
           AND json_extract(e.payload_json, '$.work_id') = l.id AND e.at >= l.claimed_at
         WHERE l.source = 'bot' AND {NO_PROMPT} AND (e.id IS NOT NULL OR {LAPSED}) GROUP BY l.id"
    ))?;
    let runs = stmt.query_map([], |r| {
        Ok(Unstarted {
            work_id: r.get(0)?,
            key: r.get(1)?,
            why: r.get(2)?,
            over: r.get(3)?,
        })
    })?;
    Ok(runs.collect::<rusqlite::Result<_>>()?)
}

/// One run of a bot, queued or a lane.
#[derive(Debug)]
pub struct BotRun {
    pub key: String,
    pub repo: String,
    pub at: String,
    pub status: String,
    pub pr: Option<String>,
    pub merged: bool,
    /// What its newest handoff says.
    pub said: Option<String>,
    /// Why it does not start any more, or did not.
    pub error: Option<String>,
    /// Why it has not started yet, though it still may.
    pub late: Option<String>,
    /// The new tokens of its lane, None when none are recorded.
    pub tokens: Option<i64>,
    /// None: it was queued without one.
    pub token_limit: Option<i64>,
    /// The reason of its cancel, when Chaperone gave it: [`UNCOUNTED`] or that it did not start.
    pub why_cancelled: Option<String>,
}

/// What an open run with a limit has used of it.
pub struct BotUse {
    pub tokens: i64,
    pub limit: i64,
    /// Its session's own are in it, not only those of Chaperone's reviews.
    pub own: bool,
}

/// A run as it was queued, still there or not.
struct Asked {
    key: String,
    repo: String,
    at: String,
    token_limit: Option<i64>,
}

impl Ledger {
    /// The repos where a run can start (level auto), as their owner writes them, and their checkouts.
    pub fn bot_repos(&self) -> Result<Vec<(String, String)>, LedgerError> {
        let mut stmt = self.conn().prepare("SELECT repo, path FROM queue_repos")?;
        let repos = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(repos.collect::<rusqlite::Result<_>>()?)
    }

    fn bot_asks(&self) -> Result<Vec<Asked>, LedgerError> {
        let mut stmt = self.conn().prepare(
            "SELECT json_extract(payload_json, '$.key') AS key, json_extract(payload_json, '$.repo'),
               at, json_extract(payload_json, '$.token_limit')
             FROM events WHERE lane_id IS NULL AND kind = 'queue.added' AND key GLOB 'bot/*'
             ORDER BY id",
        )?;
        let asks = stmt.query_map([], |r| {
            Ok(Asked {
                key: r.get(0)?,
                repo: r.get(1)?,
                at: r.get(2)?,
                token_limit: r.get(3)?,
            })
        })?;
        Ok(asks.collect::<rusqlite::Result<_>>()?)
    }

    /// When `bot` is to run next in `repo`: `days` after its last run was queued, now when it never was.
    pub fn bot_next(&self, bot: &Bot, repo: &str, days: u16) -> Result<String, LedgerError> {
        let of = |a: &Asked| of_key(&a.key) == Some(bot.id) && a.repo.eq_ignore_ascii_case(repo);
        let Some(last) = self.bot_asks()?.into_iter().rfind(of) else {
            return self.now();
        };
        let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, ?2)";
        let by = format!("+{days} days");
        Ok(self.conn().query_row(sql, [last.at, by], |r| r.get(0))?)
    }

    /// Whether someone typed into the session of the cancelled lane `work` since its cancel: its turn is
    /// theirs then, no longer the run's.
    pub fn prompted_since_cancel(&self, work: i64) -> Result<bool, LedgerError> {
        let sql = "SELECT EXISTS (SELECT 1 FROM events WHERE lane_id = ?1
             AND kind = 'attention.recorded' AND json_extract(payload_json, '$.type') = 'prompted'
             AND id > (SELECT max(id) FROM events WHERE lane_id = ?1 AND kind = 'lane.cancelled'))";
        Ok(self.conn().query_row(sql, [work], |r| r.get(0))?)
    }

    /// None: the open lane `item`, a run of a bot, has no limit.
    pub fn bot_used(&self, item: &WorkItem) -> Result<Option<BotUse>, LedgerError> {
        let key = item.source_id.as_deref();
        let asked = self.bot_asks()?.into_iter().rfind(|a| Some(&*a.key) == key);
        let Some(limit) = asked.and_then(|a| a.token_limit) else {
            return Ok(None);
        };
        let used = self.usage_open()?.remove(&item.id);
        let own = "SELECT EXISTS (SELECT 1 FROM events WHERE lane_id = ?1
             AND kind = 'usage.reported' AND payload_json->>'source' != 'harness'
             AND payload_json->>'output' IS NOT NULL)";
        Ok(Some(BotUse {
            tokens: used.and_then(|u| u.tokens[0]).unwrap_or(0),
            limit,
            own: self.conn().query_row(own, [item.id], |r| r.get(0))?,
        }))
    }

    /// Every run of a bot, newest first.
    pub fn bot_runs(&self) -> Result<Vec<BotRun>, LedgerError> {
        let asks = self.bot_asks()?;
        let limit = |key: &str| asks.iter().rfind(|a| a.key == key)?.token_limit;
        let unstarted = unstarted(self.conn())?;
        let failed = |key: &str, over: bool| {
            let run = unstarted.iter().find(|u| u.key == key && u.over == over)?;
            Some(run.why.clone())
        };
        let mut stmt = self.conn().prepare(&format!(
            "SELECT source_id, coalesce(repo_slug, ''), created_at AS at, status, pr_ref, {MERGED},
               (SELECT json_extract(payload_json, '$.handoff.summary') FROM events
                 WHERE lane_id = lanes.id AND {IS_HANDOFF} ORDER BY id DESC LIMIT 1), NULL,
               (SELECT sum(coalesce({FRESH}, 0) + coalesce(payload_json->>'cache_write', 0)
                   + coalesce(payload_json->>'output', 0)) FROM events
                 WHERE lane_id = lanes.id AND kind = 'usage.reported'),
               (SELECT payload_json->>'reason' FROM events
                 WHERE lane_id = lanes.id AND kind = 'lane.cancelled' ORDER BY id DESC LIMIT 1)
             FROM lanes WHERE source = 'bot' AND source_id NOT IN (SELECT key FROM queue_items)
             UNION ALL SELECT key, repo, added_at, 'queued', NULL, 0, NULL,
               iif(failed >= {TRIES}, error, NULL), NULL, NULL FROM queue_items
             ORDER BY at DESC"
        ))?;
        let runs = stmt.query_map([], |r| {
            let key: String = r.get(0)?;
            let reason: Option<String> = r.get(9)?;
            let ours = |why: &String| [UNCOUNTED, UNSTARTED].iter().any(|o| why.starts_with(o));
            Ok(BotRun {
                token_limit: limit(&key),
                error: r
                    .get::<_, Option<_>>(7)?
                    .or_else(|| Some(format!("{UNSTARTED}{}", failed(&key, true)?))),
                late: failed(&key, false).map(|why| format!("it has not started yet: {why}")),
                key,
                repo: r.get(1)?,
                at: r.get(2)?,
                status: r.get(3)?,
                pr: r.get(4)?,
                merged: r.get(5)?,
                said: r.get(6)?,
                tokens: r.get(8)?,
                why_cancelled: reason.filter(ours),
            })
        })?;
        let mut runs = runs.collect::<rusqlite::Result<Vec<_>>>()?;
        runs.retain(|r| of_key(&r.key).is_some());
        Ok(runs)
    }

    pub fn bot_held(&self, bot: &Bot) -> Result<Option<String>, LedgerError> {
        holds(self.conn(), bot.id)
    }

    /// `pause` or `resume`; the newest stands.
    pub fn bot_asked(&self, actor: &Actor, bot: &Bot, act: &str) -> Checked<Recorded> {
        let event = Mutation::Event {
            kind: EventKind::BotAsked,
            lane_id: None,
            spec_id: None,
            payload: Payload {
                rest: serde_json::from_value(json!({ "bot": bot.id, "act": act }))
                    .map_err(std::io::Error::other)?,
                ..Payload::default()
            },
        };
        let plan = |_: &_, _: &str| Ok(Ok(event));
        let (applied, _) = self.apply_planned(actor, None, None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }
}
