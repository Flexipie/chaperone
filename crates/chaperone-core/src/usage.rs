//! `usage report` and `usage get`: R11's `usage.reported`, one event per
//! provider message, read from the lane's transcripts (origin
//! `transcript`; the R4 adapters write the same kind later). Totals are
//! sums over those events, never a stored counter.

mod scan;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Map, Value, json};

pub use scan::{Session, context, last_model};

use crate::checks::lane_exists;
use crate::ledger::{
    Actor, Applied, Checked, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal,
};
use crate::runner::Run;

const ENTITY: &str = "work item";

/// The transcript homes to read: the Claude config dir (`~/.claude`) and
/// the Codex home (`~/.codex`), or one folder of `<claude>/projects` (a
/// hook's own transcript's). At least one; each but the folder must exist.
#[derive(Clone, Debug, Default)]
pub struct Roots {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    pub claude_project: Option<PathBuf>,
}

/// What `usage report` did. `existing` messages were already on the lane;
/// `pending` ones are still being written and wait for the next report.
#[derive(Clone, Debug, Serialize)]
pub struct Reported {
    pub work_id: i64,
    pub written: usize,
    pub existing: usize,
    pub pending: usize,
    pub sessions: Vec<Session>,
}

/// What an open lane has used so far.
#[derive(Clone, Debug)]
pub struct OpenUsage {
    /// The model of its newest message that is not a subagent's.
    pub model: Option<String>,
    /// Fresh input, cache writes and output; cache reads are left out.
    pub tokens: Option<i64>,
}

fn invalid<T>(msg: String) -> Checked<T> {
    Ok(Err(Refusal::InvalidInput(msg)))
}

impl Ledger {
    /// Scans the transcripts that started in lane `work`'s worktree and
    /// appends one `usage.reported` per message the lane does not have,
    /// each in its own transaction, keyed `usage:<lane>:<message_id>`. A
    /// rerun appends nothing; one cut short by a crash leaves whole events,
    /// and the next run adds the rest. A transcript it cannot read refuses
    /// the report before anything is written.
    pub fn usage_report(&self, actor: &Actor, work: i64, roots: &Roots) -> Checked<Reported> {
        let worktree: Option<Option<String>> = self
            .conn()
            .query_row(
                "SELECT worktree_path FROM lanes WHERE id = ?1",
                [work],
                |r| r.get(0),
            )
            .optional()?;
        let Some(worktree) = worktree else {
            return Ok(Err(Refusal::NotFound {
                entity: ENTITY,
                id: work,
            }));
        };
        let Some(stored) = worktree else {
            return invalid(format!(
                "work item {work} has no worktree_path, so no transcript can be matched to it"
            ));
        };
        // `/` or a relative path would match every transcript or none.
        let worktree = stored.trim_end_matches('/').to_string();
        if !worktree.starts_with('/') {
            return invalid(format!(
                "work item {work} has worktree_path {stored:?}; usage needs an absolute folder below /"
            ));
        }
        if roots.claude.is_none() && roots.codex.is_none() && roots.claude_project.is_none() {
            return invalid(
                "no transcript folder to read; pass --claude-dir or --codex-dir".into(),
            );
        }
        let mut found = scan::Scan::default();
        type Read = fn(&Path, &str, &mut scan::Scan) -> std::io::Result<()>;
        for (root, read) in [
            (&roots.claude, scan::claude as Read),
            (&roots.codex, scan::codex),
        ] {
            let Some(root) = root else { continue };
            if !root.is_dir() {
                return invalid(format!("{} is not a folder", root.display()));
            }
            read(root, &worktree, &mut found)?;
        }
        if let Some(project) = &roots.claude_project {
            scan::claude_projects(vec![project.clone()], &worktree, &mut found)?;
        }
        let have: HashSet<String> = self
            .conn()
            .prepare(
                "SELECT idempotency_key FROM events
                 WHERE lane_id = ?1 AND kind = 'usage.reported'",
            )?
            .query_map([work], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        // Lanes worked in turn in one worktree split its transcripts by
        // claim: a message is the lane's whose newest claim is at or before
        // it, and one before every claim (or with no time) the first's.
        let claims: Vec<(String, i64)> = self
            .conn()
            .prepare(
                "SELECT e.at, e.lane_id FROM lanes l JOIN events e ON e.lane_id = l.id
                 WHERE rtrim(l.worktree_path, '/') = ?1
                   AND e.kind IN ('lane.claimed', 'lane.taken_over')
                 ORDER BY e.at, e.id",
            )?
            .query_map([&worktree], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let split = claims.iter().any(|c| c.1 == work) && claims.iter().any(|c| c.1 != work);
        let owner = |at: Option<&str>| {
            let newest = claims
                .iter()
                .rev()
                .find(|c| at.is_some_and(|t| c.0.as_str() <= t));
            newest.or(claims.first()).map(|c| c.1)
        };
        let mut out = Reported {
            work_id: work,
            written: 0,
            existing: 0,
            pending: found.sessions.iter().map(|s| s.pending).sum(),
            sessions: found.sessions,
        };
        for usage in found.usage {
            if split && owner(usage.at.as_deref()) != Some(work) {
                continue;
            }
            let key = format!("usage:{work}:{}", usage.message_id);
            if have.contains(&key) {
                out.existing += 1;
                continue;
            }
            let payload = Payload {
                source: Some(usage.source.into()),
                rest: usage.fields,
                ..Payload::default()
            };
            match self.usage_event(actor, Some(work), &key, payload)? {
                Applied::Committed(_) => out.written += 1,
                Applied::Replayed(_) => out.existing += 1,
                Applied::Refused(r) => return Ok(Err(r)),
                Applied::Heartbeat { .. } => unreachable!("usage_report writes an event"),
            }
        }
        Ok(Ok(out))
    }

    /// One `usage.reported` (source and origin `harness`) for a session
    /// the harness ran: `labels` say what ran it, then the session's id
    /// and counts, and R11's token fields (Codex's when `labels` say
    /// `cli` `codex`, else Claude's). Its message is `run:<session id>`,
    /// so a retry appends nothing. A session that left no id wrote nothing
    /// to count. With no lane, `labels` name the `pr` it reviewed.
    pub fn usage_run(
        &self,
        actor: &Actor,
        work: Option<i64>,
        mut labels: Map<String, Value>,
        run: &Run,
    ) -> Checked<()> {
        let Some(session) = &run.session_id else {
            return Ok(Ok(()));
        };
        let message_id = format!("run:{session}");
        let of = work.map_or("pr".into(), |id| id.to_string());
        let key = format!("usage:{of}:{message_id}");
        labels.extend([
            ("message_id".into(), json!(message_id)),
            ("origin".into(), json!("harness")),
            ("session_id".into(), json!(session)),
            ("raw".into(), scan::counts(&run.model_usage)),
        ]);
        let tokens = tokens(labels.get("cli") == Some(&json!("codex")), &run.model_usage);
        labels.extend(tokens.as_object().cloned().unwrap_or_default());
        let payload = Payload {
            source: Some("harness".into()),
            rest: labels,
            ..Payload::default()
        };
        Ok(match self.usage_event(actor, work, &key, payload)? {
            Applied::Refused(r) => Err(r),
            _ => Ok(()),
        })
    }

    /// One `usage.reported` (source `side`, origin `record`) for a run of
    /// `cli` outside the harness, from its JSON result `out`: only the
    /// `conversation_id` and the `usage` counts are kept, never the
    /// response. A usage value that is not a count is refused. The same
    /// conversation again appends nothing; `written` says which.
    pub fn usage_record(
        &self,
        actor: &Actor,
        work: i64,
        cli: &str,
        model: &str,
        out: &Value,
    ) -> Checked<Value> {
        if !lane_exists(self.conn(), work)? {
            return Ok(Err(Refusal::NotFound {
                entity: ENTITY,
                id: work,
            }));
        }
        let Some(id) = out["conversation_id"].as_str().filter(|s| !s.is_empty()) else {
            return invalid("the result has no conversation_id".into());
        };
        let Some(usage) = out["usage"].as_object() else {
            return invalid("the result has no usage object".into());
        };
        if let Some((k, _)) = usage.iter().find(|(_, v)| !v.is_u64()) {
            return invalid(format!("usage.{k} is not a count"));
        }
        let message_id = format!("{cli}:{id}");
        let key = format!("usage:{work}:{message_id}");
        let mut rest = Map::from_iter([
            ("cli".into(), json!(cli)),
            ("model".into(), json!(model)),
            ("origin".into(), json!("record")),
            ("session_id".into(), json!(id)),
            ("message_id".into(), json!(message_id)),
            ("raw".into(), json!(usage)),
        ]);
        let tokens = scan::agy_tokens(&out["usage"]);
        rest.extend(tokens.as_object().cloned().unwrap_or_default());
        let payload = Payload {
            source: Some("side".into()),
            rest,
            ..Payload::default()
        };
        Ok(match self.usage_event(actor, Some(work), &key, payload)? {
            Applied::Committed(_) => Ok(json!({"work_id": work, "written": true})),
            Applied::Replayed(_) => Ok(json!({"work_id": work, "written": false})),
            Applied::Refused(r) => Err(r),
            Applied::Heartbeat { .. } => unreachable!("usage_record writes an event"),
        })
    }

    /// Appends `payload` as a `usage.reported` on lane `work` under `key`,
    /// or replays the one stored there.
    fn usage_event(
        &self,
        actor: &Actor,
        work: Option<i64>,
        key: &str,
        payload: Payload,
    ) -> Result<Applied, LedgerError> {
        let (applied, _) = self.apply_planned(
            actor,
            Some(key),
            None,
            false,
            |_, _| {
                Ok(Ok(Mutation::Event {
                    kind: EventKind::UsageReported,
                    lane_id: work,
                    spec_id: None,
                    payload,
                }))
            },
            |_, _, _| Ok(()),
        )?;
        Ok(applied)
    }

    /// The model and tokens of every lane not done or cancelled that has
    /// usage.
    pub fn usage_open(&self) -> Result<HashMap<i64, OpenUsage>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT lane_id,
                    sum(coalesce({FRESH}, 0) + coalesce(payload_json->>'cache_write', 0)
                        + coalesce(payload_json->>'output', 0)),
                    (SELECT payload_json->>'model' FROM events
                      WHERE lane_id = e.lane_id AND kind = 'usage.reported'
                        AND payload_json->>'source' = 'parent' ORDER BY id DESC LIMIT 1)
               FROM events e WHERE kind = 'usage.reported'
                AND lane_id IN (SELECT id FROM lanes WHERE status NOT IN ('done', 'cancelled'))
              GROUP BY lane_id"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                OpenUsage {
                    tokens: r.get(1)?,
                    model: r.get(2)?,
                },
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Lane `work`'s usage: one row per transcript (`cli`, session, and the
    /// subagent when it is one), and totals per `source`. `known` is false
    /// when the lane has no usage event: unknown, not zero. A sum skips the
    /// messages where that field is null; a field null on every message
    /// stays null.
    pub fn usage_get(&self, work: i64) -> Checked<Value> {
        let conn = self.conn();
        if !lane_exists(conn, work)? {
            return Ok(Err(Refusal::NotFound {
                entity: ENTITY,
                id: work,
            }));
        }
        // The totals' fields, then what names a transcript row.
        const SUMS: [&str; 7] = [
            "uncached_input",
            "cache_read",
            "cache_write",
            "output",
            "reasoning",
            "input_total",
            "output_total",
        ];
        const NAMES: [&str; 4] = ["source", "cli", "session_id", "agent_id"];
        let f = |k: &str| match k {
            "uncached_input" => FRESH.into(),
            _ => format!("json_extract(payload_json, '$.{k}')"),
        };
        let rows = |group: &[&str], extra: &[(&str, String)]| {
            let mut cols = vec![
                ("messages".to_string(), "count(*)".to_string()),
                (
                    "peak_input_total".into(),
                    format!("max({})", f("input_total")),
                ),
            ];
            cols.extend(
                SUMS.iter()
                    .map(|k| (k.to_string(), format!("sum({})", f(k)))),
            );
            cols.extend(group.iter().map(|k| (k.to_string(), f(k))));
            cols.extend(extra.iter().map(|(k, e)| (k.to_string(), e.clone())));
            let select: Vec<&str> = cols.iter().map(|(_, e)| e.as_str()).collect();
            let by: Vec<String> = group.iter().map(|k| f(k)).collect();
            let sql = format!(
                "SELECT {} FROM events WHERE lane_id = ?1 AND kind = 'usage.reported'
                 GROUP BY {} ORDER BY min(id)",
                select.join(", "),
                by.join(", ")
            );
            let mut stmt = conn.prepare(&sql)?;
            let found = stmt.query_map(params![work], |r| {
                let mut m = Map::new();
                for (i, (name, _)) in cols.iter().enumerate() {
                    m.insert(name.clone(), sql_json(r.get(i)?));
                }
                Ok(m)
            })?;
            found.collect::<Result<Vec<_>, _>>()
        };
        let sources = rows(
            &NAMES,
            &[
                ("agent_type", format!("max({})", f("agent_type"))),
                ("description", format!("max({})", f("description"))),
                ("models", format!("group_concat(DISTINCT {})", f("model"))),
            ],
        )?;
        let mut totals = Map::new();
        for mut row in rows(&NAMES[..1], &[])? {
            let source = row.remove("source");
            let source = source.as_ref().and_then(Value::as_str).unwrap_or_default();
            totals.insert(source.into(), row.into());
        }
        Ok(Ok(json!({
            "work_id": work,
            "known": !sources.is_empty(),
            "totals": totals,
            "sources": sources,
        })))
    }
}

/// Tokens one CLI's sessions spent, from [`Ledger::usage_by_plan`].
#[derive(Clone, Debug)]
pub struct PlanTokens {
    pub cli: String,
    /// The Claude account; none for another CLI, or when none was named.
    pub account: Option<String>,
    /// The [`SPLIT`] counts.
    pub tokens: Map<String, Value>,
}

impl Ledger {
    /// Every lane's tokens reported at or after `since`, per CLI and, for
    /// Claude, per account as `stats` counts `by_account`: the account the
    /// event names, else the one the lane was on when it was appended.
    pub fn usage_by_plan(&self, since: &str) -> Result<Vec<PlanTokens>, LedgerError> {
        let sums = SPLIT.map(|k| match k {
            "uncached_input" => format!("sum({FRESH})"),
            _ => format!("sum(json_extract(payload_json, '$.{k}'))"),
        });
        let sql = format!(
            "WITH claims AS MATERIALIZED (
               SELECT lane_id, id, json_extract(payload_json, '$.account') AS account FROM events
               WHERE kind IN ('lane.claimed', 'lane.taken_over')
                 OR (kind = 'lane.renewed' AND json_extract(payload_json, '$.account') IS NOT NULL))
             SELECT coalesce(json_extract(payload_json, '$.cli'), 'claude') AS cli,
               CASE WHEN coalesce(json_extract(payload_json, '$.cli'), 'claude') = 'claude'
                 THEN coalesce(json_extract(payload_json, '$.account'),
                   (SELECT c.account FROM claims c
                    WHERE c.lane_id = events.lane_id AND c.id < events.id
                    ORDER BY c.id DESC LIMIT 1)) END AS account,
               {}
             FROM events WHERE kind = 'usage.reported' AND at >= ?1
             GROUP BY 1, 2 ORDER BY 1, 2",
            sums.join(", ")
        );
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt.query_map([since], |r| {
            let mut tokens = Map::new();
            for (i, k) in SPLIT.iter().enumerate() {
                tokens.insert(k.to_string(), sql_json(r.get(i + 2)?));
            }
            Ok(PlanTokens {
                cli: r.get(0)?,
                account: r.get(1)?,
                tokens,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

/// A `usage.reported` payload's fresh input in SQL: Codex events recorded
/// before #217 hold the cache in `uncached_input`, so where the input
/// includes the cache it is the total less the cache read.
pub(crate) const FRESH: &str = "CASE WHEN json_extract(payload_json, '$.input_includes_cache') \
    THEN json_extract(payload_json, '$.input_total') - json_extract(payload_json, '$.cache_read') \
    ELSE json_extract(payload_json, '$.uncached_input') END";

/// The four token counts every cost report shows: fresh input, cache
/// write, cache read and output. A count the CLI did not report is null,
/// never 0.
pub const SPLIT: [&str; 4] = ["uncached_input", "cache_write", "cache_read", "output"];

/// R11's token fields of a harness session's usage: Codex's, else
/// Claude's `modelUsage` summed over models, unknown when any model lacks
/// the count.
pub fn tokens(codex: bool, usage: &Value) -> Value {
    if codex {
        return scan::codex_tokens(usage);
    }
    let models = usage.as_object().filter(|m| !m.is_empty());
    let sum = |k: &str| {
        models?
            .values()
            .map(|m| m.get(k).and_then(Value::as_u64))
            .sum()
    };
    scan::claude_tokens([
        sum("inputTokens"),
        sum("cacheReadInputTokens"),
        sum("cacheCreationInputTokens"),
        sum("outputTokens"),
    ])
}

/// The [`SPLIT`] of a harness session's usage.
pub fn split(codex: bool, usage: &Value) -> Map<String, Value> {
    let all = tokens(codex, usage);
    SPLIT
        .iter()
        .map(|k| (k.to_string(), all[k].clone()))
        .collect()
}

fn sql_json(v: rusqlite::types::Value) -> Value {
    use rusqlite::types::Value as V;
    match v {
        V::Null => Value::Null,
        V::Integer(i) => json!(i),
        V::Real(f) => json!(f),
        V::Text(t) => json!(t),
        V::Blob(_) => Value::Null,
    }
}
