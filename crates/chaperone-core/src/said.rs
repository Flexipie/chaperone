//! Issue #577; docs/events.md.

use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checks::one_line;
use crate::ledger::{Actor, Applied, Checked, EventKind, Ledger, LedgerError, Mutation, Refusal};
use crate::questions::{ASIDE, PUT_ASIDE, USED, attention};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Said {
    pub words: String,
    pub act: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<i64>,
    pub typed_at: String,
    pub agent: Option<String>,
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// `terminal` or `ui`, where they answered the question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// None when the words were checked on this machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

/// What the owner said to one thing, `act`: their answer to a question with a command, or what they
/// typed in an agent's chat.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Yes {
    pub id: i64,
    pub act: String,
    pub said: Said,
    /// When its question was asked; None for words typed in a chat.
    pub asked_at: Option<String>,
    /// Typed as the second yes to a one-way act: it needs no other.
    pub whole: bool,
    /// The machine that has the thing gave it, and this is what was read of it there.
    pub copy: bool,
    /// The other machine whose question it answers, wherever the answer was typed.
    pub asked_on: Option<String>,
    /// A no of the owner's.
    pub no: bool,
    /// A command ran on it.
    pub used: bool,
    /// Why it cannot be used, whatever the thing is now.
    pub over: Option<String>,
}

/// What a stored yes has beside its words.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Terms {
    /// It is the second of a one-way act.
    pub whole: bool,
    /// Read from the machine that has the thing, where it was given.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub copy: bool,
    /// The machine whose question it answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked_on: Option<String>,
    /// When that question was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked_at: Option<String>,
    /// Its id on the machine that kept it for this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<i64>,
}

/// What a machine now knows of its own questions about a thing on another: the newest takes the place
/// of the one before, so that no end of a yes has to be told by itself.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct View {
    /// The questions whose yes still stands.
    pub stands: Vec<i64>,
    /// When the owner last answered no.
    pub no: Option<String>,
    pub one_way: bool,
}

/// A yes taken back on a machine that could not tell the one with the thing.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Back {
    pub id: i64,
    pub command: Vec<String>,
    pub why: String,
    pub at: String,
}

/// The yeses the command that runs uses up, with the first event it writes or, when it wrote none,
/// once it succeeded.
#[derive(Debug)]
pub struct Spend {
    pub ids: Vec<i64>,
    pub through: Actor,
    done: AtomicBool,
}

impl Spend {
    pub fn new(ids: Vec<i64>, through: Actor) -> Spend {
        let done = AtomicBool::new(false);
        Spend { ids, through, done }
    }

    /// A check the command takes before it acts is not the thing done.
    pub(crate) fn is_due(&self, mutation: &Mutation) -> bool {
        let acts = match mutation {
            Mutation::Event { kind, payload, .. } => {
                let check = payload.check.as_deref().unwrap_or_default();
                *kind != EventKind::CheckFinished || check.ends_with("_waiver")
            }
            Mutation::Heartbeat { .. } => false,
        };
        acts && !self.done.load(Ordering::Relaxed)
    }

    pub(crate) fn done(&self) {
        self.done.store(true, Ordering::Relaxed);
    }

    pub(crate) fn used(&self, id: i64) -> Mutation {
        let fields = [
            ("type", json!("used")),
            ("by", json!("owner")),
            ("answers", json!(id)),
            ("agent", json!(self.through.agent)),
            ("session", json!(self.through.session)),
        ];
        attention(None, None, fields)
    }
}

pub(crate) fn used_key(id: i64) -> String {
    format!("yes_used:{id}")
}

pub(crate) fn already_used(id: i64, at: &str) -> Refusal {
    Refusal::Conflict {
        entity: "yes",
        message: format!("the owner's yes {id} was already used, at {at}: one yes runs it once"),
    }
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

/// What stays the same when the thing changes: the PR of a merge, else the command's name.
fn about(act: &str) -> String {
    match act.split_once(" at ") {
        Some((of, _)) if act.starts_with("the merge of ") => of.into(),
        _ => act.split(' ').take(2).collect::<Vec<_>>().join(" "),
    }
}

/// Messages that let a command run no more, each with why.
type Over = Vec<(String, String)>;

impl Ledger {
    /// Every later write of this handle is approved by `said`, which the caller has checked.
    pub fn approve_with(&self, said: Said) {
        self.said.replace(Some(said));
    }

    pub fn spend(&self, spend: &'static Spend) {
        self.spend.set(Some(spend));
    }

    /// The command succeeded: its yeses are used, also when it wrote nothing.
    pub fn yes_use(&self, actor: &Actor, spend: &Spend) -> Result<(), LedgerError> {
        for id in &spend.ids {
            let plan = |_: &Connection, _: &str| Ok(Ok(spend.used(*id)));
            let key = used_key(*id);
            self.apply_planned(actor, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        }
        Ok(())
    }

    /// When what runs by itself in `repo` was last turned down: a yes to a level from before is over.
    pub fn level_ended(&self, repo: &str) -> Result<Option<String>, LedgerError> {
        let off = json!({"repo": repo, "on": false});
        let queue = self.last_at((EventKind::QueueSwitched, None, off.clone()))?;
        Ok(queue.max(self.last_at((EventKind::OrchestratorSwitched, None, off))?))
    }

    /// Why the owner's `message` lets `act` run no more, and whether it did run.
    pub fn message_over(
        &self,
        act: &str,
        message: Option<&str>,
    ) -> Result<Option<(String, bool)>, LedgerError> {
        let (_, over) = self.yeses_and_over(act)?;
        let mut over = over
            .into_iter()
            .filter(|(m, _)| Some(m.as_str()) == message);
        Ok(over
            .next()
            .map(|(_, why)| (why.clone(), why.starts_with(USED))))
    }

    /// Stores the yes to `act` the owner typed in a chat, which the caller has checked, and answers
    /// the open questions about it.
    pub fn yes_given(&self, actor: &Actor, act: &str, said: &Said, terms: &Terms) -> Checked<i64> {
        let id = match self.yes_store(actor, act, said, json!(terms))? {
            Ok(id) => id,
            Err(refused) => return Ok(Err(refused)),
        };
        self.yes_answers(actor, id, act, &said.words)?;
        Ok(Ok(id))
    }

    /// Stores the yes another machine kept for this one which does not count now:
    /// what it is for says why, once that is run.
    pub fn yes_lapsed(&self, actor: &Actor, act: &str, said: &Said, terms: &Terms) -> Checked<i64> {
        self.yes_store(actor, act, said, json!(terms))
    }

    /// Keeps the yes to `command` for `machine`, which has the thing and cannot be called from here.
    pub fn yes_keep(
        &self,
        actor: &Actor,
        act: &str,
        said: &Said,
        (machine, command): (&str, &[String]),
    ) -> Checked<i64> {
        let more = json!({"for": machine, "command": command});
        self.yes_store(actor, act, said, more)
    }

    /// The yeses kept for `machine` after the one with the id `after`: each `id`, `command` and `said`.
    pub fn yes_kept(&self, machine: &str, after: i64) -> Result<Vec<Value>, LedgerError> {
        let sql =
            "SELECT id, payload_json FROM events WHERE id > ?2 AND payload_json->>'$.for' = ?1
             AND kind = 'attention.recorded' AND payload_json->>'$.type' = 'yes' ORDER BY id";
        let mut stmt = self.conn().prepare(sql)?;
        let mut rows = stmt.query(params![machine, after])?;
        let mut kept = Vec::new();
        while let Some(r) = rows.next()? {
            let text: String = r.get(1)?;
            let p: Value = serde_json::from_str(&text).map_err(std::io::Error::other)?;
            let back = self.yes_withdrawn(p["act"].as_str().unwrap_or_default())?;
            if back.as_deref() < p["said"]["typed_at"].as_str() {
                let id: i64 = r.get(0)?;
                kept.push(json!({"id": id, "command": p["command"], "said": p["said"]}));
            }
        }
        Ok(kept)
    }

    /// The newest yes `machine` kept for this one that is stored here, by its id there.
    pub fn yes_fetched(&self, machine: &str) -> Result<i64, LedgerError> {
        let sql = "SELECT coalesce(max(payload_json->>'$.kept'), 0) FROM events
             WHERE kind = 'attention.recorded' AND payload_json->>'$.type' = 'yes'
               AND payload_json->>'$.said.machine' = ?1";
        Ok(self.conn().query_row(sql, [machine], |r| r.get(0))?)
    }

    /// What this machine knows of each thing on `machine` it ever asked about, by its name there.
    pub fn yes_views(&self, machine: &str) -> Result<Vec<(String, View)>, LedgerError> {
        let on = format!(", on {machine}");
        let mut views = std::collections::BTreeMap::<String, View>::new();
        for q in self.asked_elsewhere(machine)? {
            let Some(act) = q.act.as_ref().and_then(|act| act.strip_suffix(&on)) else {
                continue;
            };
            let view = views.entry(act.into()).or_default();
            view.one_way |= q.over.is_none() && q.one_way();
            view.no = view.no.take().max(q.no_at());
        }
        for yes in self.yes_or_no(|act| act.ends_with(&on))? {
            let view = yes.act.strip_suffix(&on).and_then(|act| views.get_mut(act));
            if let Some(view) = view.filter(|_| !yes.no && yes.over.is_none()) {
                view.stands.push(yes.id);
            }
        }
        Ok(views.into_iter().collect())
    }

    /// Stores what `machine` now knows of `act`, which is here, when that is news.
    pub fn yes_viewed(&self, actor: &Actor, machine: &str, act: &str, view: &View) -> Checked<()> {
        let last = self.views_of(act)?.into_iter().find(|(m, _)| m == machine);
        if last.map_or_else(View::default, |(_, view)| view) == *view {
            return Ok(Ok(()));
        }
        let sql = "SELECT coalesce(max(id), 0) FROM events";
        let newest: i64 = self.conn().query_row(sql, [], |r| r.get(0))?;
        let key = format!("view:{}:{machine}:{newest}", digest(act));
        let fields = [
            ("type", json!("view")),
            ("by", json!("owner")),
            ("act", json!(act)),
            ("machine", json!(machine)),
            ("view", json!(view)),
        ];
        let plan = |_: &Connection, _: &str| Ok(Ok(attention(None, None, fields)));
        let (applied, _) =
            self.apply_planned(actor, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        Ok(match applied {
            Applied::Refused(refused) => Err(refused),
            _ => Ok(()),
        })
    }

    /// The newest view each other machine told of `act`.
    pub(crate) fn views_of(&self, act: &str) -> Result<Vec<(String, View)>, LedgerError> {
        let mut stmt = self.conn().prepare(
            "SELECT payload_json FROM events WHERE idempotency_key >= 'view:' || ?1 || ':'
               AND idempotency_key < 'view:' || ?1 || ';' ORDER BY id",
        )?;
        let mut rows = stmt.query([digest(act)])?;
        let mut views = std::collections::BTreeMap::new();
        while let Some(r) = rows.next()? {
            let p: Value =
                serde_json::from_str(&r.get::<_, String>(0)?).map_err(std::io::Error::other)?;
            let view = serde_json::from_value(p["view"].clone()).map_err(std::io::Error::other)?;
            views.insert(p["machine"].as_str().unwrap_or_default().into(), view);
        }
        Ok(views.into_iter().collect())
    }

    /// The yeses taken back here that `machine`, which has their thing, was not told of.
    pub fn yes_backs(&self, machine: &str) -> Result<Vec<Back>, LedgerError> {
        let mut stmt = self.conn().prepare(
            "SELECT id, payload_json, at FROM events WHERE idempotency_key >= 'withdrawn:'
               AND idempotency_key < 'withdrawn;' AND payload_json->>'$.for' = ?1 ORDER BY id",
        )?;
        let mut rows = stmt.query([machine])?;
        let mut backs = Vec::new();
        while let Some(r) = rows.next()? {
            let p: Value =
                serde_json::from_str(&r.get::<_, String>(1)?).map_err(std::io::Error::other)?;
            backs.push(Back {
                id: r.get(0)?,
                command: serde_json::from_value(p["command"].clone())
                    .map_err(std::io::Error::other)?,
                why: p["note"].as_str().unwrap_or_default().into(),
                at: r.get(2)?,
            });
        }
        Ok(backs)
    }

    /// Whether the withdrawal `id` of `machine` is stored here.
    pub fn yes_is_back(&self, machine: &str, id: i64) -> Result<bool, LedgerError> {
        let sql = "SELECT EXISTS (SELECT 1 FROM events WHERE idempotency_key >= 'withdrawn:'
             AND idempotency_key < 'withdrawn;' AND payload_json->>'$.back' = ?1)";
        Ok(self
            .conn()
            .query_row(sql, [format!("{machine}:{id}")], |r| r.get(0))?)
    }

    fn yes_store(&self, actor: &Actor, act: &str, said: &Said, more: Value) -> Checked<i64> {
        // An answer to another machine's question has no message: its question is the one yes.
        let question = said.question.map(|q| q.to_string());
        let message = said.message.clone().or(question).unwrap_or_default();
        let chat = said.chat.as_ref().or(said.machine.as_ref());
        let chat = chat.map(String::as_str).unwrap_or_default();
        let key = format!(
            "yes:{}:{}:{chat}:{message}",
            digest(&about(act)),
            digest(act)
        );
        let fields = [
            ("type", json!("yes")),
            ("by", json!("owner")),
            ("act", json!(act)),
            ("said", json!(said)),
        ];
        let more = more.as_object().into_iter().flatten();
        let more = more.map(|(field, v)| (field.as_str(), v.clone()));
        let fields: Vec<_> = fields.into_iter().chain(more).collect();
        let plan = |_: &Connection, _: &str| Ok(Ok(attention(None, None, fields)));
        let (applied, _) =
            self.apply_planned(actor, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        Ok(match applied {
            Applied::Committed(e) | Applied::Replayed(e) => Ok(e.id),
            Applied::Refused(refused) => Err(refused),
            Applied::Heartbeat { .. } => unreachable!("a yes is an event"),
        })
    }

    /// What the owner said to `act`, or to the same thing before it changed, oldest first.
    pub fn yeses(&self, act: &str) -> Result<Vec<Yes>, LedgerError> {
        Ok(self.yeses_and_over(act)?.0)
    }

    /// And the messages that let `act` run no more, with why. One message is one yes, whichever
    /// question it answered, also one whose lane or repo ended.
    fn yeses_and_over(&self, act: &str) -> Result<(Vec<Yes>, Over), LedgerError> {
        let of = about(act);
        let mut all = self.yes_or_no(|q| about(q) == of)?;
        // An older chaperone wrote no `used`, only the question on what it let run. A merge may be
        // tried again.
        let old = "SELECT max(at) FROM events WHERE payload_json->>'$.said.question' = ?1
             AND payload_json->>'$.said.machine' IS NULL
             AND payload_json->>'$.said.act' NOT LIKE 'the merge of %'";
        for yes in all.iter_mut().filter(|y| y.act == act && y.over.is_none()) {
            let at: Option<String> = self.conn().query_row(old, [yes.id], |r| r.get(0))?;
            yes.used = at.is_some();
            yes.over = at.map(|at| format!("{USED}, at {at}"));
        }
        let own = all.len();
        let mut stmt = self.conn().prepare(&format!(
            "SELECT e.id, e.payload_json, u.at, e.id IN {PUT_ASIDE} FROM events e
             LEFT JOIN events u ON u.idempotency_key = 'yes_used:' || e.id
             WHERE e.idempotency_key >= 'yes:' || ?1 || ':' AND e.idempotency_key < 'yes:' || ?1 || ';'",
        ))?;
        let mut rows = stmt.query([digest(&of)])?;
        while let Some(r) = rows.next()? {
            let text: String = r.get(1)?;
            let p: Value = serde_json::from_str(&text).map_err(std::io::Error::other)?;
            let said = serde_json::from_value(p["said"].clone()).map_err(std::io::Error::other)?;
            all.push(Yes {
                id: r.get(0)?,
                act: p["act"].as_str().unwrap_or_default().into(),
                said,
                asked_at: p["asked_at"].as_str().map(String::from),
                whole: p["whole"] == true,
                copy: p["copy"] == true,
                asked_on: p["asked_on"].as_str().map(String::from),
                no: false,
                used: r.get::<_, Option<String>>(2)?.is_some(),
                over: r
                    .get::<_, Option<String>>(2)?
                    .map(|at| format!("{USED}, at {at}"))
                    .or(r.get::<_, bool>(3)?.then(|| ASIDE.into())),
            });
        }
        let mut last_use = None;
        for yes in all.iter().filter(|y| y.act == act && y.used) {
            let sql = "SELECT max(at) FROM events WHERE idempotency_key = ?1";
            let at: Option<String> =
                (self.conn()).query_row(sql, [used_key(yes.id)], |r| r.get(0))?;
            last_use = last_use.max(at);
        }
        let views = self.views_of(act)?;
        // What came from another machine: an answer to a question here ends with that question.
        let came = all.iter_mut().skip(own);
        for yes in came.filter(|y| y.act == act && y.over.is_none() && !y.copy) {
            if yes.said.machine.is_none() {
                continue;
            }
            let machine = yes.asked_on.as_deref().unwrap_or_default();
            let view = views.iter().find(|(m, _)| m == machine);
            let ended = (yes.said.question.zip(view))
                .is_some_and(|(id, (_, view))| !view.stands.contains(&id));
            if last_use.as_ref() > Some(&yes.said.typed_at) {
                // A run uses up every yes there is: this one was not here yet.
                yes.used = true;
                yes.over = Some(format!("{USED}: what it allows ran after it was typed"));
            } else if ended {
                yes.over = Some(format!(
                    "counts no more on {machine}: it was put aside there, or who asked for it is done"
                ));
            }
        }
        let given = all.iter().filter(|y| y.act == act);
        let given = given.map(|y| (y.said.message.clone(), y.over.clone()));
        let asked = self.ever_asked(act)?.into_iter();
        let asked = asked.filter_map(|q| Some((q.answer?.message, q.over)));
        let over: Over = given
            .chain(asked)
            .filter_map(|(message, over)| message.zip(over))
            .collect();
        for yes in all.iter_mut().filter(|y| y.act == act && y.over.is_none()) {
            let mut same = over
                .iter()
                .filter(|(m, _)| Some(m) == yes.said.message.as_ref());
            yes.over = same.next().map(|(_, why)| why.clone());
            yes.used = yes.over.as_deref().is_some_and(|why| why.starts_with(USED));
        }
        all.sort_by(|a, b| a.said.typed_at.cmp(&b.said.typed_at));
        Ok((all, over))
    }

    /// The owner takes back what they said yes to, `act`. Anyone may record it: it lets nothing run.
    pub fn yes_withdraw(
        &self,
        actor: &Actor,
        act: &str,
        (work, why): (Option<i64>, &str),
        more: Value,
    ) -> Checked<crate::checks::Recorded> {
        if !one_line(why) {
            let why = "--why is one non-blank line of at most 500 characters";
            return Ok(Err(Refusal::InvalidInput(why.into())));
        }
        let sql = "SELECT coalesce(max(id), 0) FROM events";
        let newest: i64 = self.conn().query_row(sql, [], |r| r.get(0))?;
        let of = more["back"]
            .as_str()
            .map_or(newest.to_string(), String::from);
        let key = format!("withdrawn:{}:{of}", digest(act));
        let fields = [
            ("type", json!("withdrawn")),
            ("by", json!("owner")),
            ("act", json!(act)),
            ("note", json!(why)),
        ];
        let more = more.as_object().into_iter().flatten();
        let more = more.map(|(field, v)| (field.as_str(), v.clone()));
        let fields: Vec<_> = fields.into_iter().chain(more).collect();
        let plan = |_: &Connection, _: &str| Ok(Ok(attention(work, None, fields)));
        let (applied, _) =
            self.apply_planned(actor, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        Ok(crate::checks::recorded(applied, work))
    }

    pub fn yes_withdrawn(&self, act: &str) -> Result<Option<String>, LedgerError> {
        let sql = "SELECT max(coalesce(payload_json->>'$.typed_at', at)) FROM events
             WHERE idempotency_key >= 'withdrawn:' || ?1 || ':'
             AND idempotency_key < 'withdrawn:' || ?1 || ';'";
        Ok(self.conn().query_row(sql, [digest(act)], |r| r.get(0))?)
    }

    pub(crate) fn put_said(&self, mutation: &mut Mutation) {
        if let (Some(said), Mutation::Event { payload, .. }) = (&*self.said.borrow(), mutation) {
            payload.rest.insert("said".into(), json!(said));
        }
    }

    /// When the owner's words last approved `act`, at any limit.
    pub fn last_said(&self, act: &str) -> Result<Option<String>, LedgerError> {
        let sql = "SELECT max(at) FROM events WHERE (payload_json->>'$.said.act' = ?1
               OR payload_json->>'$.said.act' LIKE ?1 || ' at %')
             AND payload_json->>'$.type' IS NOT 'yes'";
        Ok(self.conn().query_row(sql, [act], |r| r.get(0))?)
    }

    pub fn event_at(&self, id: i64) -> Result<Option<String>, LedgerError> {
        let sql = "SELECT max(at) FROM events WHERE id = ?1";
        Ok(self.conn().query_row(sql, [id], |r| r.get(0))?)
    }

    /// An empty value in `fields` is a field that is not there.
    pub fn last_at(
        &self,
        (kind, lane, fields): (EventKind, Option<i64>, serde_json::Value),
    ) -> Result<Option<String>, LedgerError> {
        let sql = "SELECT max(at) FROM events WHERE kind = ?1 AND (?2 IS NULL OR lane_id = ?2)
             AND NOT EXISTS (SELECT 1 FROM json_each(?3) f
               WHERE lower(coalesce(payload_json->>('$.' || f.key), '')) != lower(f.value))";
        let args = params![kind.to_string(), lane, fields.to_string()];
        Ok(self.conn().query_row(sql, args, |r| r.get(0))?)
    }
}
