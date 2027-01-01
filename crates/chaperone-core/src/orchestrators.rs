//! One orchestrator session per repo (#491): which session may act, what it
//! was told, and what it decided. All of it is in the ledger, so the next
//! session carries on from there.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checks::{Recorded, one_line, recorded};
use crate::ledger::{
    Actor, Checked, Event, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal, exists,
};
use crate::overlap::{self, MergeOrder, merge_orders};
use crate::pipeline::canonical_string;
use crate::questions::{ASKED, CLOSED, OF_REPO, attention, unanswerable};
use crate::queue::{LANE_REPO, circular, levels, queued, reorder};
use crate::risk::orchestrates;
use crate::spec::slice::KEY_LANES;
use crate::work::OWNER_UI;

/// From each prompt. What is still open when it runs out is told again, or
/// to a new session when this one is still busy.
const LEASE_SECS: u32 = 3600;
/// The context, in tokens, past which a session is replaced, until `orchestrate --max-context`.
pub const MAX_CONTEXT: u32 = 500_000;
pub const CHAT_CONTEXT: u64 = 800_000;
const CHAT_SECS: u32 = 600;
const SUMMARY_CHARS: usize = 4000;
/// Sessions started in one hour before the next has to wait.
const STARTS: u32 = 3;
/// The term of the partial index `events_orchestrator`, as it has it.
pub(crate) const INDEXED: &str = "kind IN ('orchestrator.started', 'orchestrator.decided')";

/// A repo at [`Level::Watch`](crate::queue::Level::Watch) or above.
#[derive(Clone, Debug, Serialize)]
pub struct Orchestrator {
    pub repo: String,
    pub path: String,
    pub session: Option<String>,
    pub lease_expires_at: Option<String>,
    pub woken_at: Option<String>,
    pub told: Vec<String>,
    /// Sessions started in the last hour.
    pub starts: u32,
    pub paused_at: Option<String>,
    pub resumed_at: Option<String>,
}

impl Orchestrator {
    pub fn starts_too_often(&self) -> bool {
        self.starts >= STARTS
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Decision {
    pub at: String,
    pub about: String,
    pub why: String,
}

#[derive(Clone, Debug)]
pub struct Chat {
    pub live: bool,
    pub summarized: bool,
    pub outgrown_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Before {
    pub session: String,
    pub summary: Option<String>,
    pub summarized_at: Option<String>,
    pub typed_after: bool,
}

/// How the key of each waiver [`Ledger::choices`] lists starts. An answer's starts with
/// `attention:choice:`, where an older binary reads no other event.
pub(crate) const WAIVED: &str = "full_send:waived:";

/// What an orchestrator chose that the owner can overrule: an answer or a `--tell` that changes what
/// gets built, or the waiver of a finding or a size.
#[derive(Clone, Debug, Serialize)]
pub struct Choice {
    pub id: i64,
    pub repo: String,
    pub work_id: i64,
    pub key: Option<String>,
    /// None for a waiver or a `--tell`.
    pub question: Option<i64>,
    /// The waived finding: the check that raised it, and its key.
    #[serde(skip)]
    pub finding: Option<(i64, String)>,
    /// The commit a limit was waived on.
    #[serde(skip)]
    pub head: Option<String>,
    pub choice: String,
    pub why: String,
    pub chosen_at: String,
    pub instead: Option<String>,
    pub overruled_at: Option<String>,
}

pub(crate) const OVERRULE_OF: &str =
    "lane_id = ?1 AND idempotency_key LIKE 'attention:' || ?1 || ':asked:overruled:%'";

/// Whether the orchestrator of `o.repo` is paused.
pub(crate) const PAUSED: &str = "coalesce((SELECT json_extract(payload_json, '$.on') FROM events
    WHERE idempotency_key >= 'orchestrator.paused:' || lower(o.repo) || ':'
      AND idempotency_key < 'orchestrator.paused:' || lower(o.repo) || ';'
    ORDER BY +id DESC LIMIT 1), 0)";

struct Noted {
    at: String,
    key: String,
    summary: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Order {
    /// Go first among the repo's queued items, within the places those hold.
    #[serde(rename = "order")]
    pub queue: Vec<String>,
    pub start_after: Vec<String>,
    pub merge_before: Vec<i64>,
    pub merge_after: Vec<i64>,
}

impl Ledger {
    pub fn orchestrators(&self) -> Result<Vec<Orchestrator>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT repo, path, session, lease_expires_at, woken_at, told_json,
               (SELECT count(*) FROM events WHERE {INDEXED} AND kind = 'orchestrator.started'
                  AND json_extract(payload_json, '$.repo') = orchestrators.repo
                  AND at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hour'))
             FROM orchestrators ORDER BY repo"
        ))?;
        let rows = stmt.query_map([], |r| {
            let told: String = r.get(5)?;
            Ok((
                Orchestrator {
                    repo: r.get(0)?,
                    path: r.get(1)?,
                    session: r.get(2)?,
                    lease_expires_at: r.get(3)?,
                    woken_at: r.get(4)?,
                    told: Vec::new(),
                    starts: r.get(6)?,
                    paused_at: None,
                    resumed_at: None,
                },
                told,
            ))
        })?;
        rows.map(|row| {
            let (row, told) = row?;
            let told = serde_json::from_str(&told).map_err(std::io::Error::other)?;
            let (paused_at, resumed_at) = match last_pause(self.conn(), &row.repo)? {
                Some((at, true)) => (Some(at), None),
                Some((at, false)) => (None, Some(at)),
                None => (None, None),
            };
            Ok(Orchestrator {
                told,
                paused_at,
                resumed_at,
                ..row
            })
        })
        .collect()
    }

    /// The name and checkout `repo` was last switched on with, also when it is off now.
    pub fn last_checkout(&self, repo: &str) -> Result<Option<(String, String)>, LedgerError> {
        let sql = "SELECT json_extract(payload_json, '$.repo') AS name,
                          json_extract(payload_json, '$.path') AS path
             FROM events WHERE kind IN ('queue.switched', 'orchestrator.switched')
               AND path IS NOT NULL AND name = ?1 COLLATE NOCASE ORDER BY id DESC LIMIT 1";
        let found = (self.conn()).query_row(sql, [repo], |r| Ok((r.get(0)?, r.get(1)?)));
        Ok(found.optional()?)
    }

    /// A number `repo` was last switched on with, also when it is off now.
    pub fn last_set(&self, repo: &str, field: &str) -> Result<Option<u32>, LedgerError> {
        let sql = "SELECT json_extract(payload_json, '$.' || ?2) AS was
             FROM events WHERE kind IN ('queue.switched', 'orchestrator.switched')
               AND was IS NOT NULL AND json_extract(payload_json, '$.repo') = ?1 COLLATE NOCASE
             ORDER BY id DESC LIMIT 1";
        let found = (self.conn()).query_row(sql, [repo, field], |r| r.get(0));
        Ok(found.optional()?)
    }

    /// A limit equal to its event's default was not passed by the owner, so this binary's own
    /// default holds. Events written before `default_context` existed had 150,000 (#578).
    pub fn context_limit(&self, repo: &str) -> Result<u32, LedgerError> {
        let sql = "SELECT nullif(json_extract(payload_json, '$.max_context'),
                     coalesce(json_extract(payload_json, '$.default_context'), 150000))
             FROM events WHERE kind = 'orchestrator.switched'
               AND json_extract(payload_json, '$.on')
               AND json_extract(payload_json, '$.repo') = ?1 COLLATE NOCASE
             ORDER BY id DESC LIMIT 1";
        let passed: Option<Option<u32>> =
            (self.conn().query_row(sql, [repo], |r| r.get(0))).optional()?;
        Ok(passed.flatten().unwrap_or(MAX_CONTEXT))
    }

    /// The time one lease before now.
    pub fn orchestrator_lease_ago(&self) -> Result<String, LedgerError> {
        let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-' || ?1 || ' seconds')";
        Ok(self.conn().query_row(sql, [LEASE_SECS], |r| r.get(0))?)
    }

    pub(crate) fn orchestrator_switch(
        &self,
        actor: &Actor,
        repo: &str,
        on: Option<(&str, u32)>,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let kind = EventKind::OrchestratorSwitched;
        self.orchestrator_write(actor, kind, repo, None, switched(on), dry_run)
    }

    /// Refused at off: this never raises a level.
    pub fn orchestrator_keep(
        &self,
        actor: &Actor,
        repo: &str,
        path: &str,
        max_context: u32,
    ) -> Checked<Recorded> {
        let plan = |conn: &Connection, _: &str| {
            if !levels(conn)?.contains_key(&repo.to_lowercase()) {
                return Ok(Err(is_off(repo)));
            }
            let fields = switched(Some((path, max_context)));
            repo_event(EventKind::OrchestratorSwitched, repo, fields).map(Ok)
        };
        let (applied, _) = self.apply_planned(actor, None, None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }

    /// The owner's brake on what `repo`'s orchestrator does by itself, or its end.
    pub fn orchestrator_pause(
        &self,
        actor: &Actor,
        repo: &str,
        on: bool,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let key = format!("{}{}:{on}", pause_keys(repo), self.now()?);
        let kind = EventKind::OrchestratorPaused;
        self.orchestrator_write(actor, kind, repo, Some(&key), json!({ "on": on }), dry_run)
    }

    /// Why `actor` may do nothing now: it is the orchestrator of a repo the owner paused.
    pub fn orchestrator_brake(&self, actor: &Actor) -> Result<Option<Refusal>, LedgerError> {
        paused(self.conn(), actor)
    }

    /// Gives `repo`'s lease to a new session, named in the answer's payload.
    /// Refused unless `replaces` still holds it, so two starts make one.
    pub fn orchestrator_start(
        &self,
        actor: &Actor,
        repo: &str,
        replaces: Option<&str>,
        why: &str,
    ) -> Checked<Recorded> {
        let fields = json!({ "replaces": replaces, "why": why });
        self.orchestrator_write(
            actor,
            EventKind::OrchestratorStarted,
            repo,
            None,
            fields,
            false,
        )
    }

    /// `session` was prompted, with `told` open: its lease starts again.
    pub fn orchestrator_woken(
        &self,
        actor: &Actor,
        repo: &str,
        session: &str,
        told: &[String],
    ) -> Checked<Recorded> {
        let fields = json!({ "session": session, "told": told });
        self.orchestrator_write(
            actor,
            EventKind::OrchestratorWoken,
            repo,
            None,
            fields,
            false,
        )
    }

    /// `session` may act no more.
    pub fn orchestrator_end(
        &self,
        actor: &Actor,
        repo: &str,
        session: &str,
        why: &str,
    ) -> Checked<Recorded> {
        let fields = json!({ "session": session, "why": why });
        self.orchestrator_write(
            actor,
            EventKind::OrchestratorEnded,
            repo,
            None,
            fields,
            false,
        )
    }

    /// The actor's one decision `about` a thing: a second replays the first.
    pub fn orchestrator_decide(
        &self,
        actor: &Actor,
        repo: &str,
        about: &str,
        why: &str,
        order: &Order,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let mut fields = json!(order);
        fields["session"] = json!(actor.session);
        fields["about"] = json!(about);
        fields["why"] = json!(why);
        let key = format!("decided:{about}");
        let kind = EventKind::OrchestratorDecided;
        self.orchestrator_write(actor, kind, repo, Some(&key), fields, dry_run)
    }

    /// The question `asked` with a command, of `repo` and no lane (#879).
    pub(crate) fn repo_ask(&self, actor: &Actor, repo: &str, asked: Payload) -> Checked<Recorded> {
        if !asked.rest.contains_key("act") {
            return Ok(Err(Refusal::InvalidInput(
                "a question of a repo asks for a yes to a command: end with `-- <command>`".into(),
            )));
        }
        let newest = self.repo_asks_anew(repo)?;
        let canonical = canonical_string(&json!({"repo": repo, "asked": asked, "after": newest}));
        let key = format!("{OF_REPO}{:x}", Sha256::digest(canonical));
        let plan = |conn: &Connection, _: &str| {
            let sql = "SELECT repo, session FROM orchestrators WHERE repo = ?1 COLLATE NOCASE";
            let on = conn.query_row(sql, [repo], |r| Ok((r.get(0)?, r.get(1)?)));
            let on: Option<(String, Option<String>)> = on.optional()?;
            let Some((repo, holder)) = on else {
                return Ok(Err(is_off(repo)));
            };
            if holder.is_none() || holder != actor.session || !orchestrates(actor, None) {
                return Ok(Err(held(&repo, holder.as_deref())));
            }
            Ok(Ok(attention(None, Some(repo), asked.rest)))
        };
        let (applied, _) =
            self.apply_planned(actor, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }

    /// The owner typed into the actor's session: when, never what.
    pub fn orchestrator_prompted(&self, actor: &Actor, repo: &str) -> Checked<Recorded> {
        let kind = EventKind::OrchestratorPrompted;
        self.orchestrator_note(actor, kind, repo, &self.now()?, json!({}))
    }

    pub fn orchestrator_outgrown(&self, actor: &Actor, repo: &str) -> Checked<Recorded> {
        let kind = EventKind::OrchestratorOutgrown;
        self.orchestrator_note(actor, kind, repo, &self.now()?, json!({}))
    }

    /// Another one replays the first until the owner types again.
    pub fn orchestrator_summarize(
        &self,
        actor: &Actor,
        repo: &str,
        summary: &str,
    ) -> Checked<Recorded> {
        let session = actor.session.as_deref().unwrap_or_default();
        let typed = self.orchestrator_noted(EventKind::OrchestratorPrompted, session)?;
        let typed = typed.map_or(String::new(), |t| t.key);
        let kind = EventKind::OrchestratorSummarized;
        self.orchestrator_note(actor, kind, repo, &typed, json!({ "summary": summary }))
    }

    fn orchestrator_note(
        &self,
        actor: &Actor,
        kind: EventKind,
        repo: &str,
        at: &str,
        mut fields: Value,
    ) -> Checked<Recorded> {
        fields["session"] = json!(actor.session);
        let session = actor.session.as_deref().unwrap_or_default();
        let key = format!("{kind}:{session}:{at}");
        self.orchestrator_write(actor, kind, repo, Some(&key), fields, false)
    }

    fn orchestrator_noted(
        &self,
        kind: EventKind,
        session: &str,
    ) -> Result<Option<Noted>, LedgerError> {
        let prefix = format!("{kind}:{session}:");
        let sql = "SELECT at, substr(idempotency_key, length(?1) + 1),
                          json_extract(payload_json, '$.summary')
             FROM events WHERE idempotency_key >= ?1 AND idempotency_key < ?2
             ORDER BY idempotency_key DESC LIMIT 1";
        let end = format!("{kind}:{session};");
        let row = |r: &rusqlite::Row| {
            Ok(Noted {
                at: r.get(0)?,
                key: r.get(1)?,
                summary: r.get(2)?,
            })
        };
        Ok((self.conn().query_row(sql, [prefix, end], row)).optional()?)
    }

    pub fn orchestrator_chat(&self, session: &str) -> Result<Chat, LedgerError> {
        let noted = |kind| self.orchestrator_noted(kind, session);
        let (typed_at, typed) = noted(EventKind::OrchestratorPrompted)?
            .map(|t| (t.at, t.key))
            .unzip();
        let sql = "SELECT coalesce(?1 > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2), 0)";
        let live = params![typed_at, format!("-{CHAT_SECS} seconds")];
        let live = self.conn().query_row(sql, live, |r| r.get(0))?;
        let summary = noted(EventKind::OrchestratorSummarized)?;
        Ok(Chat {
            live,
            summarized: summary.is_some_and(|s| s.key == typed.unwrap_or_default()),
            outgrown_at: noted(EventKind::OrchestratorOutgrown)?.map(|m| m.at),
        })
    }

    pub fn orchestrator_before(
        &self,
        repo: &str,
        current: Option<&str>,
    ) -> Result<Option<Before>, LedgerError> {
        let sql = format!(
            "SELECT json_extract(s.payload_json, '$.session') AS session FROM events s
             WHERE {INDEXED} AND kind = 'orchestrator.started'
               AND json_extract(payload_json, '$.repo') = ?1 AND session IS NOT ?2
               AND EXISTS (SELECT 1 FROM events w WHERE w.id > s.id
                 AND w.kind = 'orchestrator.woken'
                 AND json_extract(w.payload_json, '$.session')
                   = json_extract(s.payload_json, '$.session'))
             ORDER BY at DESC LIMIT 1"
        );
        let found = self
            .conn()
            .query_row(&sql, params![repo, current], |r| r.get(0));
        let Some(session) = found.optional()? else {
            return Ok(None);
        };
        let session: String = session;
        let noted = self.orchestrator_noted(EventKind::OrchestratorSummarized, &session)?;
        let (summary, summarized_at) = noted.map(|n| (n.summary, n.at)).unzip();
        let typed_after = summary.is_some() && !self.orchestrator_chat(&session)?.summarized;
        Ok(Some(Before {
            typed_after,
            session,
            summary: summary.flatten(),
            summarized_at,
        }))
    }

    fn orchestrator_write(
        &self,
        actor: &Actor,
        kind: EventKind,
        repo: &str,
        key: Option<&str>,
        mut fields: Value,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let plan = |_: &Connection, at: &str| {
            if kind == EventKind::OrchestratorStarted {
                fields["session"] = json!(format!("orchestrator:{at}"));
            }
            repo_event(kind, repo, fields).map(Ok)
        };
        let (applied, _) = self.apply_planned(actor, key, None, dry_run, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, None))
    }

    /// Whether the actor is the orchestrator of lane `work`'s repo; a refusal
    /// when it acts as one there and another session holds the lease. False
    /// where no orchestrator is switched on.
    pub fn orchestrator_holds(&self, actor: &Actor, by: Option<&str>, work: i64) -> Checked<bool> {
        holds(self.conn(), actor, by, work)
    }

    /// `repo`'s lanes its orchestrator merged in the last three days and has
    /// not said why, as (work id, PR, when it was recorded).
    pub fn orchestrator_merges(
        &self,
        repo: &str,
    ) -> Result<Vec<(i64, String, String)>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT lanes.id, json_extract(e.payload_json, '$.pr'), e.at FROM events e
             JOIN lanes ON lanes.id = e.lane_id
             WHERE e.kind = 'pr.merged' AND e.actor_session LIKE 'orchestrator:%'
               AND json_extract(e.payload_json, '$.merged_at')
                 > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-3 days')
               AND {LANE_REPO} = ?1 COLLATE NOCASE
               AND NOT EXISTS (SELECT 1 FROM events
                 WHERE idempotency_key = 'decided:merged:' || lanes.id || ':'
                   || json_extract(e.payload_json, '$.pr'))"
        ))?;
        let rows = stmt.query_map([repo], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether an orchestrator decided about the thing.
    pub fn orchestrator_decided(&self, about: &str) -> Result<bool, LedgerError> {
        let sql = "SELECT 1 FROM events WHERE idempotency_key = 'decided:' || ?1";
        exists(self.conn(), sql, [about])
    }

    /// When the last lane this decision put first was over, or a later decision
    /// released it.
    pub fn orchestrator_released(&self, about: &str) -> Result<Option<String>, LedgerError> {
        let sql = "SELECT max(coalesce(
                     (SELECT max(at) FROM events WHERE lane_id = l.id AND kind = 'pr.merged'
                       AND lower(json_extract(payload_json, '$.pr')) = lower(l.pr_ref)),
                     CASE WHEN l.status IN ('done', 'cancelled') THEN l.updated_at END,
                     (SELECT max(at) FROM events
                       WHERE idempotency_key > 'decided:ready:' || l.id || ':'
                         AND idempotency_key < 'decided:ready:' || l.id || ';'),
                     d.at))
                   FROM events d, json_each(d.payload_json, '$.merge_after') a
                     JOIN lanes l ON l.id = a.value
                   WHERE d.idempotency_key = 'decided:' || ?1";
        Ok(self.conn().query_row(sql, [about], |r| r.get(0))?)
    }

    /// Of each repo the newest `limit`, those not overruled first.
    pub fn choices(&self, repo: Option<&str>, limit: usize) -> Result<Vec<Choice>, LedgerError> {
        self.chosen(None, repo, limit, None)
    }

    /// Those of lane `work` that hold, newest first: not overruled, nor a waiver another took over.
    pub(crate) fn lane_choices(&self, work: i64) -> Result<Vec<Choice>, LedgerError> {
        let mut found = self.chosen(None, None, usize::MAX >> 1, Some(work))?;
        found.retain(|c| c.overruled_at.is_none());
        let mut holding = Vec::new();
        for choice in found {
            let waiver = choice.finding.is_some() || choice.head.is_some();
            if !waiver || self.waiver_stands(&choice)? {
                holding.push(choice);
            }
        }
        Ok(holding)
    }

    pub fn choice(&self, id: i64) -> Checked<Choice> {
        let found = self.chosen(Some(id), None, 1, None)?.pop();
        Ok(found.ok_or(Refusal::NotFound {
            entity: "choice",
            id,
        }))
    }

    fn chosen(
        &self,
        id: Option<i64>,
        repo: Option<&str>,
        limit: usize,
        work: Option<i64>,
    ) -> Result<Vec<Choice>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT id, repo, work, key, question, choice, why, at, instead, overruled_at,
               check_event, finding, head FROM (
               SELECT a.id, coalesce({LANE_REPO}, '') AS repo, lanes.id AS work, source_id AS key,
                 json_extract(a.payload_json, '$.answers') AS question,
                 json_extract(a.payload_json, '$.check_event_id') AS check_event,
                 json_extract(a.payload_json, '$.finding_key') AS finding,
                 json_extract(a.payload_json, '$.head_sha') AS head,
                 CASE a.kind WHEN 'finding.updated' THEN 'waived the finding: ' || f.title
                   WHEN 'check.finished' THEN 'granted a ' || replace(json_extract(a.payload_json, '$.check'), '_', ' ')
                   ELSE json_extract(a.payload_json, '$.note') END AS choice,
                 coalesce(json_extract(a.payload_json, '$.why'), json_extract(a.payload_json, '$.reason'),
                   json_extract(a.payload_json, '$.note')) AS why, a.at,
                 json_extract(o.payload_json, '$.note') AS instead, o.at AS overruled_at,
                 row_number() OVER (PARTITION BY lower(coalesce({LANE_REPO}, ''))
                   ORDER BY o.id IS NOT NULL, a.id DESC) AS place
               FROM events a JOIN lanes ON lanes.id = a.lane_id
               LEFT JOIN findings f ON f.check_event_id = json_extract(a.payload_json, '$.check_event_id')
                 AND f.finding_key = json_extract(a.payload_json, '$.finding_key')
               LEFT JOIN events o ON o.idempotency_key >= 'overruled:' || a.id || ':'
                 AND o.idempotency_key < 'overruled:' || a.id || ';'
               WHERE a.payload_json->>'$.changes_nothing' IS NULL
                 AND (a.idempotency_key >= 'attention:choice:' AND a.idempotency_key < 'attention:choice;'
                   OR a.idempotency_key >= 'full_send:waived:' AND a.idempotency_key < 'full_send:waived;')
                 AND (?1 IS NULL OR a.id = ?1) AND (?4 IS NULL OR a.lane_id = ?4))
             WHERE (?2 IS NULL OR repo = ?2 COLLATE NOCASE) AND place <= ?3
             ORDER BY overruled_at IS NOT NULL, id DESC"
        ))?;
        let rows = stmt.query_map(params![id, repo, limit as i64, work], |r| {
            Ok(Choice {
                id: r.get(0)?,
                repo: r.get(1)?,
                work_id: r.get(2)?,
                key: r.get(3)?,
                question: r.get(4)?,
                finding: Option::zip(r.get(10)?, r.get(11)?),
                head: r.get(12)?,
                choice: r.get(5)?,
                why: r.get(6)?,
                chosen_at: r.get(7)?,
                instead: r.get(8)?,
                overruled_at: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether the choice is a waiver, and still what its finding or size rests on: a newer one,
    /// the owner's too, is not this choice's to take back. A lane's own size reason lifts nothing.
    pub fn waiver_stands(&self, choice: &Choice) -> Result<bool, LedgerError> {
        let sql = "SELECT 1 FROM findings WHERE event_id = ?1 AND status = 'waived'
             UNION ALL SELECT 1 WHERE ?1 = (SELECT max(id) FROM events WHERE lane_id = ?2
               AND kind = 'check.finished' AND json_extract(payload_json, '$.check') = 'size_waiver'
               AND coalesce(json_extract(payload_json, '$.lines'),
                 json_extract(payload_json, '$.reason')) IS NOT NULL)";
        exists(self.conn(), sql, params![choice.id, choice.work_id])
    }

    /// The owner's words over a choice, once: a second is refused.
    pub fn orchestrator_overrule(
        &self,
        actor: &Actor,
        choice: &Choice,
        instead: &str,
        question: Option<i64>,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let digest = Sha256::digest(instead);
        let key = format!("overruled:{}:{digest:x}", choice.id);
        let fields = json!({
            "choice": choice.id, "what": choice.choice, "note": instead, "question": question,
        });
        let kind = EventKind::OrchestratorOverruled;
        self.orchestrator_write(actor, kind, &choice.repo, Some(&key), fields, dry_run)
    }

    /// The bool is set when no lane heard of the overrule: none was left, or it ended unread.
    #[allow(clippy::type_complexity)]
    pub fn overrules(
        &self,
        repo: &str,
    ) -> Result<Vec<(i64, String, String, String, bool)>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT json_extract(e.payload_json, '$.choice'), e.at,
               json_extract(e.payload_json, '$.what'), json_extract(e.payload_json, '$.note'),
               json_extract(e.payload_json, '$.question') IS NULL
                 OR EXISTS (SELECT 1 FROM events q
                   WHERE q.id = json_extract(e.payload_json, '$.question') AND {CLOSED}
                     AND NOT EXISTS (SELECT 1 FROM events WHERE idempotency_key
                       = 'attention:' || q.lane_id || ':read:' || q.id))
             FROM events e
             WHERE e.idempotency_key >= 'overruled:' AND e.idempotency_key < 'overruled;'
               AND json_extract(e.payload_json, '$.repo') = ?1 COLLATE NOCASE"
        ))?;
        let rows = stmt.query_map([repo], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The newest event that ends an approval the owner gave lane `work` before it: a choice
    /// overruled, their yes taken back, or a finding the orchestrator waived, which else it could
    /// merge on that approval.
    pub fn approval_ended(&self, work: i64) -> Result<Option<i64>, LedgerError> {
        let sql = format!(
            "SELECT max(id) FROM events WHERE {OVERRULE_OF} OR lane_id = ?1
               AND (idempotency_key >= '{WAIVED}finding:' AND idempotency_key < '{WAIVED}finding;'
                 OR idempotency_key >= 'withdrawn:' AND idempotency_key < 'withdrawn;')"
        );
        Ok(self.conn().query_row(&sql, [work], |r| r.get(0))?)
    }

    /// `repo`'s newest `limit` decisions, newest first.
    pub fn orchestrator_decisions(
        &self,
        repo: &str,
        limit: usize,
    ) -> Result<Vec<Decision>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT at, json_extract(payload_json, '$.about'), json_extract(payload_json, '$.why')
             FROM events WHERE {INDEXED} AND kind = 'orchestrator.decided'
               AND json_extract(payload_json, '$.repo') = ?1 ORDER BY at DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![repo, limit as i64], |r| {
            Ok(Decision {
                at: r.get(0)?,
                about: r.get(1)?,
                why: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn switched(on: Option<(&str, u32)>) -> Value {
    match on {
        Some((path, max)) => json!({
            "on": true, "path": path, "max_context": max, "default_context": MAX_CONTEXT,
        }),
        None => json!({ "on": false }),
    }
}

fn repo_event(kind: EventKind, repo: &str, fields: Value) -> Result<Mutation, LedgerError> {
    let payload = Payload {
        repo: Some(repo.into()),
        rest: serde_json::from_value(fields).map_err(std::io::Error::other)?,
        ..Payload::default()
    };
    Ok(Mutation::Event {
        kind,
        lane_id: None,
        spec_id: None,
        payload,
    })
}

pub fn is_off(repo: &str) -> Refusal {
    Refusal::InvalidInput(format!(
        "{repo} is off: `chaperone queue level watch <its checkout>` lets it have an orchestrator"
    ))
}

/// [`Ledger::orchestrator_holds`], inside a write.
pub(crate) fn holds(
    conn: &Connection,
    actor: &Actor,
    by: Option<&str>,
    work: i64,
) -> Checked<bool> {
    if !orchestrates(actor, by) {
        return Ok(Ok(false));
    }
    let sql = format!(
        "SELECT o.repo, o.session FROM lanes JOIN orchestrators o ON o.repo = {LANE_REPO}
         WHERE lanes.id = ?1"
    );
    let row: Option<(String, Option<String>)> = conn
        .query_row(&sql, [work], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((repo, holder)) = row else {
        let sql = format!("SELECT {LANE_REPO} FROM lanes WHERE id = ?1");
        let repo: Option<Option<String>> = conn.query_row(&sql, [work], |r| r.get(0)).optional()?;
        let was = started_for(conn, actor)?.zip(repo.flatten());
        return Ok(match was {
            Some((was, repo)) if was.eq_ignore_ascii_case(&repo) => Err(is_off(&repo)),
            _ => Ok(false),
        });
    };
    Ok(match holder == actor.session {
        true => Ok(true),
        false => Err(held(&repo, holder.as_deref())),
    })
}

fn pause_keys(repo: &str) -> String {
    format!("{}:{}:", EventKind::OrchestratorPaused, repo.to_lowercase())
}

fn last_pause(conn: &Connection, repo: &str) -> Result<Option<(String, bool)>, LedgerError> {
    let sql = "SELECT at, json_extract(payload_json, '$.on') FROM events
         WHERE idempotency_key >= ?1 AND idempotency_key < ?1 || ';' ORDER BY +id DESC LIMIT 1";
    let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?));
    Ok(conn.query_row(sql, [pause_keys(repo)], row).optional()?)
}

fn started_for(conn: &Connection, actor: &Actor) -> Result<Option<String>, LedgerError> {
    let session = actor.session.as_deref().unwrap_or_default();
    let Some(at) = session.strip_prefix("orchestrator:") else {
        return Ok(None);
    };
    let sql = format!(
        "SELECT json_extract(payload_json, '$.repo') FROM events
         WHERE {INDEXED} AND kind = 'orchestrator.started' AND at = ?1
           AND json_extract(payload_json, '$.session') = ?2"
    );
    Ok(conn
        .query_row(&sql, [at, session], |r| r.get(0))
        .optional()?)
}

fn paused(conn: &Connection, actor: &Actor) -> Result<Option<Refusal>, LedgerError> {
    let Some(repo) = started_for(conn, actor)? else {
        return Ok(None);
    };
    let last = last_pause(conn, &repo)?;
    Ok(last.filter(|(_, on)| *on).map(|(at, _)| Refusal::Conflict {
        entity: "orchestrator",
        message: format!(
            "the owner paused {repo}'s orchestrator at {at}: it does nothing by itself until they \
             resume it, so end your turn. What they ask for here still runs with `--said \"<their \
             words>\"` where a command takes it, `chaperone queue resume --orchestrator {repo}` too"
        ),
    }))
}

pub(crate) fn brake(
    conn: &Connection,
    actor: &Actor,
    mutation: &Mutation,
    merged: bool,
) -> Result<Option<Refusal>, LedgerError> {
    use EventKind::{
        OrchestratorOutgrown, OrchestratorPrompted, OrchestratorSummarized, SessionHeld,
    };
    match mutation {
        Mutation::Event {
            kind: OrchestratorPrompted | OrchestratorOutgrown | OrchestratorSummarized | SessionHeld,
            ..
        } => Ok(None),
        _ if merged => Ok(None),
        _ => paused(conn, actor),
    }
}

fn held(repo: &str, holder: Option<&str>) -> Refusal {
    let holder = match holder {
        Some(session) => format!("session {session} is {repo}'s orchestrator now"),
        None => format!("{repo} has no orchestrator session now"),
    };
    Refusal::Conflict {
        entity: "orchestrator",
        message: format!("{holder}: `chaperone orchestrate --repo {repo}` starts or wakes it"),
    }
}

/// The write's checks on an `orchestrator.*` event.
pub(crate) fn guard(conn: &Connection, event: &Event) -> Checked<()> {
    let p = &event.payload;
    let text = |k: &str| p.rest.get(k).and_then(Value::as_str);
    let invalid = |m: String| Ok(Err(Refusal::InvalidInput(m)));
    let repo = match &p.repo {
        Some(repo) if event.lane_id.is_none() && event.spec_id.is_none() => repo,
        _ => {
            return invalid(format!("{} names a repo and no lane or spec", event.kind));
        }
    };
    if event.kind == EventKind::OrchestratorSwitched {
        return Ok(Ok(()));
    }
    if event.kind == EventKind::OrchestratorOverruled {
        if !matches!(event.actor.agent.as_deref(), Some("owner" | OWNER_UI)) {
            return invalid("only the owner overrules a choice made for them".into());
        }
        if !text("note").is_some_and(one_line) {
            return invalid(
                "what to do instead is one non-blank line of at most 500 characters".into(),
            );
        }
        let sql = "SELECT at || ': ' || json_extract(payload_json, '$.note') FROM events
             WHERE idempotency_key >= ?1 || ':' AND idempotency_key < ?1 || ';'";
        let id = &p.rest["choice"];
        let first = conn.query_row(sql, [format!("overruled:{id}")], |r| r.get(0));
        let first: Option<String> = first.optional()?;
        return Ok(first.map_or(Ok(()), |first| {
            Err(Refusal::Conflict {
                entity: "choice",
                message: format!("choice {id} is already overruled, at {first}"),
            })
        }));
    }
    let sql = "SELECT session FROM orchestrators WHERE repo = ?1";
    let row: Option<Option<String>> = conn.query_row(sql, [repo], |r| r.get(0)).optional()?;
    let Some(holder) = row else {
        return Ok(Err(is_off(repo)));
    };
    if event.kind == EventKind::OrchestratorPaused {
        let on = p.rest["on"] == true;
        let was = last_pause(conn, repo)?.is_some_and(|(_, on)| on);
        let state = if on { "paused already" } else { "not paused" };
        return match on == was {
            true => invalid(format!("{repo}'s orchestrator is {state}")),
            false => Ok(Ok(())),
        };
    }
    let claimed = match event.kind {
        EventKind::OrchestratorStarted => text("replaces"),
        _ => text("session"),
    };
    if holder.as_deref() != claimed {
        return Ok(Err(held(repo, holder.as_deref())));
    }
    if event.kind == EventKind::OrchestratorSummarized {
        let summary = text("summary").unwrap_or_default();
        if summary.trim().is_empty() || summary.chars().count() > SUMMARY_CHARS {
            return invalid(format!(
                "the summary is 1 to {SUMMARY_CHARS} characters, not blank"
            ));
        }
    }
    if event.kind == EventKind::OrchestratorDecided {
        if !text("why").is_some_and(one_line) {
            return invalid("--why is one non-blank line of at most 500 characters".into());
        }
        if let Some(id) = text("about").and_then(|a| a.strip_prefix("question:")) {
            let sql = format!(
                "SELECT json_extract(q.payload_json, '$.note'),
                        json_extract(q.payload_json, '$.recommendation') IS NOT NULL
                 FROM events q WHERE q.id = ?1 AND {ASKED}"
            );
            let asked = conn.query_row(&sql, [id], |r| Ok((r.get(0)?, r.get(1)?)));
            let asked: Option<(Option<String>, bool)> = asked.optional()?;
            // One passed on without what was checked shows that as not known (#755).
            let checked = true;
            let why = asked.and_then(|(q, rec)| unanswerable(q.as_deref(), rec, checked));
            if let Some(why) = why {
                return invalid(format!(
                    "{why}. Ask the owner anew with `chaperone ask --to owner`, then `chaperone \
                     answer {id}` that you did"
                ));
            }
        }
        for key in keys(p, "order") {
            let sql = "SELECT 1 FROM queue_items WHERE key = ?1 AND repo = ?2 COLLATE NOCASE";
            if !exists(conn, sql, params![key, repo])? {
                return Ok(Err(Refusal::NotFoundRef {
                    entity: "queue item of this repo",
                    reference: key.into(),
                }));
            }
        }
        return ordered(conn, p, text("about").unwrap_or_default());
    }
    Ok(Ok(()))
}

fn ordered(conn: &Connection, p: &Payload, about: &str) -> Checked<()> {
    let circle = |what: &str| {
        let why = format!("{what} would wait for itself through --after or --before");
        Ok(Err(Refusal::InvalidInput(why)))
    };
    let after = keys(p, "start_after");
    if !after.is_empty() {
        let sql = format!("SELECT key FROM queue_items WHERE {THING} = ?1");
        let item: Option<String> = conn.query_row(&sql, [about], |r| r.get(0)).optional()?;
        let Some(item) = item else {
            let why = format!("--after goes with a queued item or a ready lane, not {about}");
            return Ok(Err(Refusal::InvalidInput(why)));
        };
        let lane = format!("SELECT 1 FROM lanes WHERE {KEY_LANES} AND status != 'cancelled'");
        for key in after {
            if !queued(conn, key)? && !exists(conn, &lane, [key])? {
                return Ok(Err(Refusal::NotFoundRef {
                    entity: "queue item or lane",
                    reference: key.into(),
                }));
            }
        }
        if circular(conn, &item, &p.rest["start_after"].to_string())? {
            return circle(&item);
        }
    }
    let ids = |k: &str| {
        let ids = p.rest.get(k).and_then(Value::as_array).into_iter();
        ids.flatten().filter_map(Value::as_i64)
    };
    let work = about.strip_prefix("ready:").and_then(|r| r.split_once(':'));
    let work = work.and_then(|(id, _)| id.parse().ok()).unwrap_or(0);
    let before = ids("merge_before").map(|id| (work, id));
    let new = before.chain(ids("merge_after").map(|id| (id, work)));
    let new = new.map(|(first, then)| MergeOrder {
        first: (first, String::new()),
        then: (then, String::new()),
        why: String::new(),
    });
    let new: Vec<_> = new.collect();
    if !new.is_empty() && overlap::circular(merge_orders(conn)?, new, work) {
        return circle(&format!("work item {work}"));
    }
    Ok(Ok(()))
}

const THING: &str = "'queued:' || key || ':' || added_at";

fn keys<'a>(p: &'a Payload, field: &str) -> Vec<&'a str> {
    let keys = p.rest.get(field).and_then(Value::as_array);
    keys.into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

pub(crate) fn fold(conn: &Connection, e: &Event) -> Result<(), LedgerError> {
    let p = &e.payload;
    let text = |k: &str| p.rest.get(k).and_then(Value::as_str);
    match e.kind {
        EventKind::OrchestratorSwitched if p.rest["on"] == true => conn.execute(
            "INSERT INTO orchestrators (repo, path, max_context) VALUES (?1, ?2, ?3)
             ON CONFLICT (repo) DO UPDATE SET path = excluded.path,
               max_context = excluded.max_context",
            params![p.repo, text("path"), p.rest["max_context"].as_i64()],
        )?,
        EventKind::OrchestratorSwitched => {
            conn.execute("DELETE FROM orchestrators WHERE repo = ?1", [&p.repo])?
        }
        EventKind::OrchestratorStarted | EventKind::OrchestratorWoken => conn.execute(
            "UPDATE orchestrators SET session = ?2, woken_at = ?3, told_json = ?4,
               lease_expires_at = strftime('%Y-%m-%dT%H:%M:%fZ', ?5, ?6 || ' seconds')
             WHERE repo = ?1",
            params![
                p.repo,
                text("session"),
                (e.kind == EventKind::OrchestratorWoken).then_some(&e.at),
                p.rest.get("told").unwrap_or(&json!([])).to_string(),
                e.at,
                LEASE_SECS
            ],
        )?,
        EventKind::OrchestratorEnded => conn.execute(
            "UPDATE orchestrators SET session = NULL, lease_expires_at = NULL, woken_at = NULL,
               told_json = '[]' WHERE repo = ?1",
            [&p.repo],
        )?,
        _ => {
            let repo = p.repo.as_deref().unwrap_or_default();
            reorder(conn, repo, &keys(p, "order"))?;
            let after = p.rest.get("start_after").unwrap_or(&json!([])).to_string();
            let sql = format!(
                "UPDATE queue_items SET after_json = (SELECT json_group_array(value) FROM
                   (SELECT value FROM json_each(after_json) UNION SELECT value FROM json_each(?2)))
                 WHERE {THING} = ?1 AND ?2 != '[]'"
            );
            conn.execute(&sql, params![text("about"), after])?
        }
    };
    Ok(())
}
