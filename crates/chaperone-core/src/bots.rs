//! The bots Chaperone ships (#841, docs/bots.md). A run of one is an ordinary lane whose task is the
//! text here.

use rusqlite::{Connection, OptionalExtension};
use serde_json::json;

use crate::checks::{Recorded, recorded};
use crate::ledger::{Actor, Checked, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal};
use crate::queue::{MERGED, TRIES};
use crate::work::{CreateInput, IS_HANDOFF, repo_slug_ok};

pub const SOURCE: &str = "bot";

#[derive(Debug)]
pub struct Bot {
    pub id: &'static str,
    pub title: &'static str,
    pub task: &'static str,
}

pub const BOTS: &[Bot] = &[Bot {
    id: "checks",
    title: "Turn a written rule into a check",
    task: include_str!("../../../pipelines/bots/checks.md"),
}];

pub fn named(id: &str) -> Result<&'static Bot, Refusal> {
    let bot = BOTS.iter().find(|b| b.id.eq_ignore_ascii_case(id));
    bot.ok_or_else(|| Refusal::NotFoundRef {
        entity: "bot",
        reference: id.into(),
    })
}

/// `bot/<id>-<yymmddhhmmssmmm>/<owner>/<repo>#1`, `at` in UTC. The owner's `spawn` takes it as an
/// issue's key, and names the lane by its first 40 characters after `bot/`: the time is among them
/// however long the repo's name is.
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
    /// Why it does not start any more.
    pub error: Option<String>,
}

impl Ledger {
    /// The repos where a run can start (level auto), as their owner writes them.
    pub fn bot_repos(&self) -> Result<Vec<String>, LedgerError> {
        let mut stmt = self.conn().prepare("SELECT repo FROM queue_repos")?;
        let repos = stmt.query_map([], |r| r.get(0))?;
        Ok(repos.collect::<rusqlite::Result<_>>()?)
    }

    /// Every run of a bot, newest first.
    pub fn bot_runs(&self) -> Result<Vec<BotRun>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT source_id, coalesce(repo_slug, ''), created_at AS at, status, pr_ref, {MERGED},
               (SELECT json_extract(payload_json, '$.handoff.summary') FROM events
                 WHERE lane_id = lanes.id AND {IS_HANDOFF} ORDER BY id DESC LIMIT 1), NULL
             FROM lanes WHERE source = 'bot' AND source_id NOT IN (SELECT key FROM queue_items)
             UNION ALL SELECT key, repo, added_at, 'queued', NULL, 0, NULL,
               iif(failed >= {TRIES}, error, NULL) FROM queue_items
             ORDER BY at DESC"
        ))?;
        let runs = stmt.query_map([], |r| {
            Ok(BotRun {
                key: r.get(0)?,
                repo: r.get(1)?,
                at: r.get(2)?,
                status: r.get(3)?,
                pr: r.get(4)?,
                merged: r.get(5)?,
                said: r.get(6)?,
                error: r.get(7)?,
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
