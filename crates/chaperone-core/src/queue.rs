//! The work queue: one ordered list of issues from every repo, and how many
//! lanes may run at once. An item leaves when a lane of its key is claimed.
//! `queue run` starts the ones that wait for nothing.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::checks::{Recorded, one_line, recorded};
use crate::ledger::{
    Actor, Checked, Event, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal,
    check_schema, exists,
};
use crate::spec::slice::{KEY_LANES, SPEC_FOR_KEY};
use crate::work::{issue_key_ok, pr_ref_ok, repo_refusal, repo_slug_ok};

/// The CLIs a lane may run in (`queue add --agent`).
pub const AGENTS: &[&str] = &["claude", "codex", "cursor"];

/// The failed starts after which an item waits for someone.
pub const TRIES: u32 = 2;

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
}

#[derive(Clone, Debug, Serialize)]
pub struct QueueItem {
    pub key: String,
    pub repo: String,
    pub label: Option<String>,
    pub agent: Option<String>,
    pub after: Vec<String>,
    pub added_at: String,
    /// The parent key of the spec that has a slice for it.
    pub spec: Option<String>,
    /// Starts that failed, and why the last one did.
    pub failed: u32,
    pub error: Option<String>,
    /// Why it may not start now, None when it may.
    pub waiting: Option<String>,
}

/// A lane that counts against the limits: past `queued`, and not merged,
/// done or cancelled.
#[derive(Clone, Debug, Serialize)]
pub struct Running {
    pub work_id: i64,
    pub key: Option<String>,
    pub repo: Option<String>,
    pub status: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Limits {
    /// None: never set, so nothing may start.
    pub machine: Option<u32>,
    /// By `owner/name`, lowercased.
    pub repos: BTreeMap<String, u32>,
}

/// A repo `queue run` may start lanes in.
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
    /// The repos switched on, by `owner/name`, lowercased.
    pub repos: BTreeMap<String, QueueRepo>,
    pub paused: bool,
    /// Why the last run could start nothing at all, until one starts a lane.
    pub stopped: Option<String>,
    /// Each stop once, however many items or runs it holds.
    pub stops: Vec<Stop>,
}

/// Never stored in this machine's ledger.
#[derive(Clone, Debug, Default)]
pub struct Elsewhere {
    pub lanes: Vec<LaneThere>,
    pub queued: Vec<QueuedThere>,
    pub unread: Vec<String>,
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
    /// The times this start failed.
    pub failed: u32,
}

impl Unprompted {
    /// What starts the lane's work.
    pub fn prompt(&self) -> String {
        format!("/chaperone:lane {} --work {}", self.key, self.work_id)
    }
}

/// A `lanes` row whose holder did nothing since its claim (`hook prompt`).
const NO_PROMPT: &str = "l.status = 'claimed' AND l.last_heartbeat_at IS l.claimed_at";

const MERGED: &str = "EXISTS (SELECT 1 FROM events WHERE lane_id = lanes.id AND kind = 'pr.merged'
    AND lower(json_extract(payload_json, '$.pr')) = lower(lanes.pr_ref))";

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
        let fields = json!({ "key": key, "label": add.label, "agent": add.agent, "after": after });
        self.queue_write(actor, EventKind::QueueAdded, Some(repo), fields, dry_run)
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
        self.queue_write(actor, EventKind::QueueRemoved, None, fields, dry_run)
    }

    /// How many lanes may run at once in `repo`, or on the whole machine.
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

    /// Lets `queue run` start lanes in `repo`, whose checkout is at `path`,
    /// while fewer than `ready_cap` of its PRs are ready.
    pub fn queue_on(
        &self,
        actor: &Actor,
        repo: String,
        path: &str,
        ready_cap: u32,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let fields = json!({ "on": true, "path": path, "ready_cap": ready_cap });
        self.queue_write(actor, EventKind::QueueSwitched, Some(repo), fields, dry_run)
    }

    /// Switches `repo` off, or with none pauses (`on` false) or resumes the
    /// whole queue.
    pub fn queue_switch(
        &self,
        actor: &Actor,
        repo: Option<String>,
        on: bool,
        dry_run: bool,
    ) -> Checked<Recorded> {
        let fields = json!({ "on": on });
        self.queue_write(actor, EventKind::QueueSwitched, repo, fields, dry_run)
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

    /// The lanes a `queue.started` names since their claim that took no prompt.
    pub fn queue_unprompted(&self) -> Result<Vec<Unprompted>, LedgerError> {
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
                    (SELECT count(*) {failed})
               FROM lanes l WHERE {NO_PROMPT} AND l.source_id IS NOT NULL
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
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records that the start of `lane` failed (#525), unless it took a prompt meanwhile.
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
        let running = tx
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
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let spec = SPEC_FOR_KEY.replace("?1", "queue_items.key");
        let mut items = tx
            .prepare(&format!(
                "SELECT key, repo, label, agent, after_json, added_at, failed, error,
                   (SELECT external_key FROM specs WHERE id = ({spec}))
                 FROM queue_items ORDER BY pos"
            ))?
            .query_map([], |r| {
                let after: String = r.get(4)?;
                Ok(QueueItem {
                    key: r.get(0)?,
                    repo: r.get(1)?,
                    label: r.get(2)?,
                    agent: r.get(3)?,
                    after: serde_json::from_str(&after).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            4,
                            rusqlite::types::Type::Text,
                            e.into(),
                        )
                    })?,
                    added_at: r.get(5)?,
                    failed: r.get(6)?,
                    error: r.get(7)?,
                    spec: r.get(8)?,
                    waiting: None,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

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
        let Ok(()) = self.work_board_each(&self.now()?, None, |b| {
            let lane = running.iter().find(|r| r.work_id == b.item.id);
            if let Some(repo) = lane.and_then(|r| r.repo.as_ref())
                && b.ready
                && b.item.pr_ref.is_some()
                && let Some(repo) = repos.get_mut(&repo.to_lowercase())
            {
                repo.ready += 1;
            }
            Ok::<_, Infallible>(())
        })?;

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
        let mut total = running.len();
        let mut in_repo: HashMap<String, usize> = HashMap::new();
        for repo in running.iter().filter_map(|r| r.repo.as_ref()) {
            *in_repo.entry(repo.to_lowercase()).or_default() += 1;
        }
        for item in &mut items {
            let here = in_repo.entry(item.repo.to_lowercase()).or_default();
            let mut held = elsewhere.holds(&item.key, Some(&item.added_at));
            let mut why = held.next().map(|(_, what)| what);
            for key in &item.after {
                why = why.or(uncleared(&tx, key, elsewhere)?.map(|w| format!("after {key}: {w}")));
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
                    let why = format!(
                        "its start failed {} times: {error} (to try again: queue remove, then queue add)",
                        item.failed
                    );
                    Some(needs(&item.repo, Some(&item.key), why))
                })
                .or_else(|| match on {
                    None => Some(format!(
                        "{} is not switched on: `chaperone queue on <its checkout>`",
                        item.repo
                    )),
                    Some((repo, on)) if on.ready >= on.ready_cap => {
                        let why = format!("its ready PRs are at the cap of {}", on.ready_cap);
                        Some(needs(repo, None, why))
                    }
                    Some(_) => None,
                })
                .or_else(|| paused.then(|| "paused: `chaperone queue resume`".into()))
                .or_else(|| match repo_limit {
                    Some(&n) if *here >= n as usize => {
                        Some(format!("{} is at its limit of {n}", item.repo))
                    }
                    _ => None,
                })
                .or_else(|| match limits.machine {
                    None => Some("no machine limit is set: `chaperone queue limit <n>`".into()),
                    Some(n) if total >= n as usize => {
                        Some(format!("the machine is at its limit of {n}"))
                    }
                    Some(_) => None,
                });
            if item.waiting.is_none() {
                *here += 1;
                total += 1;
            }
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
            paused,
            stopped,
            stops,
        })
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

fn uncleared(
    conn: &Connection,
    key: &str,
    elsewhere: &Elsewhere,
) -> Result<Option<String>, LedgerError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id, status, status = 'done' OR {MERGED} FROM lanes
         WHERE {KEY_LANES} ORDER BY id"
    ))?;
    let lanes: Vec<(i64, String, bool)> = stmt
        .query_map([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut live = lanes.iter().filter(|(_, status, _)| status != "cancelled");
    if let Some((id, status, _)) = live.clone().find(|(_, _, cleared)| !cleared) {
        return Ok(Some(format!("work item {id} is {status}")));
    }
    let mut there = elsewhere.lanes_of(key);
    if let Some(l) = there.clone().find(|l| l.status != "done" && !l.merged) {
        let (id, machine, status) = (l.work_id, &l.machine, &l.status);
        return Ok(Some(format!("work item {id} on {machine} is {status}")));
    }
    if live.next().is_some() || there.next().is_some() {
        return Ok(None);
    }
    if queued(conn, key)? {
        return Ok(Some("still in the queue".into()));
    }
    if let Some((_, what)) = elsewhere.holds(key, None).next() {
        return Ok(Some(format!("still {what}")));
    }
    let mut why = match lanes.last() {
        Some((id, ..)) => format!("work item {id} was cancelled"),
        None => "not in the queue and never started".into(),
    };
    for unread in &elsewhere.unread {
        why += &format!("; {unread}");
    }
    Ok(Some(why))
}

fn queued(conn: &Connection, key: &str) -> Result<bool, LedgerError> {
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
                return Ok(Err(Refusal::NotFoundRef {
                    entity: "queue item",
                    reference: key.into(),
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
    let circular = exists(
        conn,
        "WITH RECURSIVE up(key) AS (
           SELECT value FROM json_each(?2)
           UNION
           SELECT a.value FROM up JOIN queue_items q ON q.key = up.key, json_each(q.after_json) a)
         SELECT 1 FROM up WHERE key = ?1 COLLATE NOCASE",
        params![key, after.to_string()],
    )?;
    if circular {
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
           WHERE id = ?1 AND source IN ('linear', 'issue', 'github'))",
        [lane],
    )?;
    Ok(())
}
