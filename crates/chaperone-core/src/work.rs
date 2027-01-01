//! Work items: lanes in daisy's `work get` shape, and the work commands,
//! each one event through the write function, planned against the row
//! inside its transaction.

mod handoff;
mod lane_page;
mod lanes;
mod merge_page;
mod step;
pub(crate) use self::lane_page::CURRENT_PR_MERGED;

use std::collections::BTreeMap;
use std::convert::Infallible;

use rusqlite::{Connection, OptionalExtension, Row, ToSql};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use self::handoff::{
    BRIEF_ITEMS, Brief, Effects, Handoff, HandoffInput, LookAt, Smoke, Step, Verification, When,
    Words, WorkEvent,
};
pub use self::lane_page::{GateRow, Gates, LanePage, LaneStory, Plan, Question};
pub use self::lanes::LaneRow;
pub(crate) use self::lanes::first_claim;
pub use self::merge_page::{
    CARD, CI, DEPLOY, GITHUB, Mark, MergePage, ORDER, OVERLAP, PEOPLE, Point, Section, WHAT, WHY,
    WORDING, deploy_order,
};
pub(crate) use self::merge_page::{judged, unread_reviews};
pub use self::step::{
    CI_MINS, CONFLICTS, CiWait, EMPTY_MINS, Nudged, Progress, QUIET_KEY, QUIET_MINS, WAIT_MINS,
    WAITS_FOR_CI, may_wait_for_ci, step_name, waits_for,
};
use crate::bots;
use crate::captures::{Ask, Captures};
use crate::cursor::{self, Cursor, Page};
use crate::engine;
use crate::full_send;
use crate::ledger::{
    Actor, Applied, Change, Checked, Event, EventKind, Ledger, LedgerError, MAX_LEASE_SECS,
    MIN_LEASE_SECS, Mutation, Payload, Refusal, SOURCES, STATUSES, exists, has_held, lease_held,
};
use crate::pipeline::{Phase, sha_prefix_eq};
use crate::queue;

const ENTITY: &str = "work item";
/// The gated transition every embedded pipeline runs.
const HANDOFF: &str = "handoff";
const DEFAULT_LEASE_SECS: i64 = 900;
/// Daisy's `tool` on handoff and event rows.
const TOOL: &str = "chaperone";
/// The owner's pause agent (the removed board's), and the blocker it
/// writes: the one update it may make over another pair's live lease (#119). It moves `updated_at`,
/// so the lane's next `--expected-updated-at` is stale and it reads the pause.
pub const OWNER_UI: &str = "owner-ui";
pub const PAUSED_BY_OWNER: &str = "paused by owner";
/// The Claude accounts a lane may run on (`work claim --account`).
pub const ACCOUNTS: &[&str] = &["work", "personal"];

/// The events that carry a handoff (events.md, folded rows): what `work
/// handoffs` lists and where "the latest handoff" is read.
pub(crate) const IS_HANDOFF: &str = "kind IN ('lane.handed_off', 'phase.entered')
      AND json_extract(payload_json, '$.handoff') IS NOT NULL";

pub(crate) const SLOT_RUN: &str = "slot_run";

/// The filter on `lanes` rows of the repo `?2`.
const IN_REPO: &str = "repo_slug = ?2 COLLATE NOCASE";

/// Daisy's `WorkItem` fields, plus Chaperone's kind, pr_flow, phase and
/// pipeline stamp. `repo_id` and `linear_outbox` are always null.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkItem {
    pub id: i64,
    pub title: String,
    pub source: String,
    pub source_id: Option<String>,
    pub source_key: Option<String>,
    pub repo_id: Option<i64>,
    pub repo_slug: Option<String>,
    pub status: String,
    pub agent: Option<String>,
    pub session: Option<String>,
    pub claimed_at: Option<String>,
    pub lease_secs: Option<i64>,
    pub lease_expires_at: Option<String>,
    pub last_heartbeat_at: Option<String>,
    pub base_sha: Option<String>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub blocker: Option<String>,
    pub next_action: Option<String>,
    pub pr_ref: Option<String>,
    pub idempotency_key: Option<String>,
    pub spec_id: Option<i64>,
    pub lane_key: Option<String>,
    pub lane_pos: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    /// none | active | expired, against the read's `now`.
    pub lease_state: String,
    pub linear_outbox: Option<Value>,
    pub kind: String,
    pub pr_flow: String,
    pub phase: Option<String>,
    pub pipeline_id: Option<String>,
    pub pipeline_hash: Option<String>,
    pub route: Option<String>,
    /// The Claude account the newest claim or takeover named, or a
    /// renewal since that named one; null when it named none.
    pub account: Option<String>,
    /// The Claude session a `rate_limit` stop left (`hook stop-failure`),
    /// for a resume on another account.
    pub cli_session_id: Option<String>,
}

/// `?1` is now. `source_key` is the source id for a tracker source, as
/// daisy shows it, and for a bot's. The idempotency key is the lane's first event's, which
/// is its `lane.created` (one seek on `events_lane`), as the caller gave
/// it: less the `create:` it is stored under ([`create_key`]).
const SELECT: &str = "SELECT id, title, source, source_id,
      CASE WHEN source IN ('linear', 'github', 'issue', 'bot') THEN source_id END AS source_key,
      repo_slug, status, agent, session, claimed_at, lease_secs, lease_expires_at,
      last_heartbeat_at, base_sha, branch, worktree_path, blocker, next_action, pr_ref,
      (SELECT iif(substr(idempotency_key, 1, 7) = 'create:', substr(idempotency_key, 8), idempotency_key)
       FROM events WHERE lane_id = lanes.id ORDER BY id LIMIT 1),
      spec_id, lane_key, lane_pos, created_at, updated_at,
      CASE WHEN lease_expires_at IS NULL THEN 'none'
           WHEN lease_expires_at > ?1 THEN 'active' ELSE 'expired' END,
      kind, pr_flow, phase, pipeline_id, pipeline_hash, route,
      (SELECT json_extract(payload_json, '$.account') FROM events
       WHERE lane_id = lanes.id AND (kind IN ('lane.claimed', 'lane.taken_over')
         OR (kind = 'lane.renewed' AND json_extract(payload_json, '$.account') IS NOT NULL))
       ORDER BY id DESC LIMIT 1) AS account,
      cli_session_id
    FROM lanes";

impl WorkItem {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(WorkItem {
            id: r.get(0)?,
            title: r.get(1)?,
            source: r.get(2)?,
            source_id: r.get(3)?,
            source_key: r.get(4)?,
            repo_id: None,
            repo_slug: r.get(5)?,
            status: r.get(6)?,
            agent: r.get(7)?,
            session: r.get(8)?,
            claimed_at: r.get(9)?,
            lease_secs: r.get(10)?,
            lease_expires_at: r.get(11)?,
            last_heartbeat_at: r.get(12)?,
            base_sha: r.get(13)?,
            branch: r.get(14)?,
            worktree_path: r.get(15)?,
            blocker: r.get(16)?,
            next_action: r.get(17)?,
            pr_ref: r.get(18)?,
            idempotency_key: r.get(19)?,
            spec_id: r.get(20)?,
            lane_key: r.get(21)?,
            lane_pos: r.get(22)?,
            created_at: r.get(23)?,
            updated_at: r.get(24)?,
            lease_state: r.get(25)?,
            linear_outbox: None,
            kind: r.get(26)?,
            pr_flow: r.get(27)?,
            phase: r.get(28)?,
            pipeline_id: r.get(29)?,
            pipeline_hash: r.get(30)?,
            route: r.get(31)?,
            account: r.get(32)?,
            cli_session_id: r.get(33)?,
        })
    }
}

/// The newest `work ready` on an item while it still overrides (a cleared
/// one is `ready: null` and reads as none). Daisy's `ReadyOverride`.
#[derive(Clone, Debug, Serialize)]
pub struct ReadyOverride {
    pub ready: bool,
    pub reason: Option<String>,
    pub by: Option<String>,
    pub at: String,
}

/// One item on the board, in daisy's `BoardItem` field names.
#[derive(Clone, Debug, Serialize)]
pub struct BoardItem {
    pub item: WorkItem,
    pub handoff: Option<Handoff>,
    pub ready_override: Option<ReadyOverride>,
    pub ready: bool,
    pub ready_reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct CreateInput {
    pub title: String,
    /// linear | github | note | issue | manual (default manual); a bot run's key makes it bot.
    pub source: Option<String>,
    pub source_id: Option<String>,
    /// Stored as given.
    pub repo: Option<String>,
    pub next_action: Option<String>,
    pub idempotency_key: Option<String>,
    /// A spec id, or its parent key.
    pub spec: Option<String>,
    pub lane_key: Option<String>,
    pub lane_pos: Option<i64>,
    /// code | docs | measure | investigation.
    pub kind: String,
    /// pr | direct.
    pub pr_flow: String,
}

#[derive(Clone, Debug, Default)]
pub struct ClaimInput {
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub base_sha: Option<String>,
    /// 30..=86400, default 900.
    pub lease_secs: Option<i64>,
    /// Take an item another pair holds live.
    pub takeover: bool,
    /// At the first claim, the claimable pipeline to stamp
    /// ([`crate::pipeline::claimable`]).
    pub pipeline: Option<String>,
    /// At the first claim, the tracker's issue as `{title, body, from}`,
    /// `from` the harness's read or the caller's text, or why the harness
    /// could not read it (`{error}`).
    pub source_text: Option<Value>,
    /// One of [`ACCOUNTS`]: the Claude account the lane runs on.
    pub account: Option<String>,
}

/// What `update` may change; a field left None is kept.
#[derive(Clone, Debug, Default)]
pub struct UpdateInput {
    pub status: Option<String>,
    pub reason: Option<String>,
    pub blocker: Option<String>,
    pub next_action: Option<String>,
    pub pr_ref: Option<String>,
    pub branch: Option<String>,
    pub base_sha: Option<String>,
    /// A spec id, or its parent key.
    pub spec: Option<String>,
    pub lane_key: Option<String>,
    pub lane_pos: Option<i64>,
    /// The commit a first PR is opened on (`pr open`); else the latest
    /// handoff's.
    pub head_sha: Option<String>,
    /// Set once: a lane with a repo refuses another.
    pub repo: Option<String>,
    /// The Claude session id `hook stop-failure` read.
    pub cli_session_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct WorkFilter {
    pub status: Option<String>,
    pub agent: Option<String>,
    pub session: Option<String>,
    /// done and cancelled are hidden unless asked for.
    pub include_terminal: bool,
}

pub struct EndedWorktree {
    pub work_id: i64,
    pub branch: Option<String>,
    pub worktree: String,
    /// The PR head that merged, None for a lane that ended without a PR.
    pub merged: Option<String>,
    /// Since the merge, or since a lane without a PR ended.
    pub ended_mins: i64,
}

impl Ledger {
    /// Appends one `lane.created`, or with the key of an earlier create
    /// returns that item and writes nothing. With `dry_run` the write runs
    /// and is rolled back. `at` None reads the clock under the write lock.
    pub fn work_create(
        &self,
        actor: &Actor,
        input: &CreateInput,
        at: Option<&str>,
        dry_run: bool,
    ) -> Checked<WorkItem> {
        let run = match bots::create(self.conn(), input)? {
            Ok(run) => run,
            Err(r) => return Ok(Err(r)),
        };
        let input = run.as_ref().unwrap_or(input);
        let (mut payload, key) = match create_payload(input) {
            Ok(v) => v,
            Err(r) => return Ok(Err(r)),
        };
        // Read before the write lock: only a binary from before the prefix
        // could store the bare key in between.
        let key = key.map(|k| create_key(self.conn(), &k)).transpose()?;
        let (applied, item) = self.apply_planned(
            actor,
            key.as_deref(),
            at,
            dry_run,
            |conn, _| {
                let spec_id = match input.spec.as_deref().map(|s| resolve_spec(conn, s)) {
                    Some(spec) => match spec? {
                        Ok(id) => Some(id),
                        Err(r) => return Ok(Err(r)),
                    },
                    None => None,
                };
                if payload.repo.is_none() {
                    payload.repo = inherited_repo(conn, actor, spec_id, &payload.lane_key)?;
                }
                Ok(Ok(Mutation::Event {
                    kind: EventKind::LaneCreated,
                    lane_id: None,
                    spec_id,
                    payload,
                }))
            },
            |conn, applied, at| match applied {
                Applied::Committed(e) | Applied::Replayed(e) => {
                    get_row(conn, e.lane_id.unwrap_or_default(), at)
                }
                _ => Ok(None),
            },
        )?;
        Ok(item_of(applied, item))
    }

    /// Takes, renews or takes over the lease, as daisy's `claim`: an unheld
    /// item is claimed, the holder's own pair renews, an expired lease is
    /// taken over, and a live one held by another pair is refused unless
    /// `takeover`. `queued` moves to `claimed`; other statuses are kept.
    pub fn work_claim(
        &self,
        actor: &Actor,
        id: i64,
        input: &ClaimInput,
        at: Option<&str>,
        dry_run: bool,
    ) -> Checked<WorkItem> {
        // Before the row is read, as daisy: a bad length is never a conflict.
        let secs = input.lease_secs.unwrap_or(DEFAULT_LEASE_SECS);
        if !(MIN_LEASE_SECS..=MAX_LEASE_SECS).contains(&secs) {
            return Ok(Err(Refusal::InvalidInput(format!(
                "lease_secs must be between {MIN_LEASE_SECS} and {MAX_LEASE_SECS}, got {secs}"
            ))));
        }
        // Every reader resolves a relative path against its own directory.
        if let Some(wt) = &input.worktree_path
            && !std::path::Path::new(wt).is_absolute()
        {
            return Ok(Err(Refusal::InvalidInput(format!(
                "worktree must be an absolute path, got '{wt}'"
            ))));
        }
        if let Some(a) = input.account.as_deref().filter(|a| !ACCOUNTS.contains(a)) {
            return Ok(Err(Refusal::InvalidInput(format!(
                "account must be one of {ACCOUNTS:?}, got '{a}'"
            ))));
        }
        self.write_lane(actor, id, at, dry_run, |conn, item| {
            use EventKind::*;
            if is_terminal(&item.status) {
                return Ok(Err(Refusal::InvalidInput(format!(
                    "work item {id} is {}; reopen it first (update --status queued)",
                    item.status
                ))));
            }
            let mut p = Payload {
                lease_secs: Some(secs),
                ..Payload::default()
            };
            let from = || json!({ "agent": item.agent, "session": item.session });
            let kind = match &item.session {
                None => LaneClaimed,
                Some(_) if held_by(item, actor) => LaneRenewed,
                Some(_) if item.lease_state != "active" => {
                    p.rest.insert("from".into(), from());
                    p.rest.insert("reason".into(), json!("lease expired"));
                    p.rest
                        .insert("expired_at".into(), json!(item.lease_expires_at));
                    LaneTakenOver
                }
                Some(_) if input.takeover => {
                    p.rest.insert("from".into(), from());
                    p.rest.insert("reason".into(), json!("forced"));
                    p.rest
                        .insert("live_until".into(), json!(item.lease_expires_at));
                    LaneTakenOver
                }
                Some(_) => return Ok(Err(holder_refusal(item))),
            };
            if let Some(pipeline) = &input.pipeline {
                if kind != LaneClaimed {
                    return Ok(Err(Refusal::InvalidInput(format!(
                        "work item {id} is held; --pipeline goes with its first claim only"
                    ))));
                }
                p.pipeline_id = Some(pipeline.clone());
            }
            if let Some(text) = input
                .source_text
                .clone()
                .filter(|_| item.pipeline_id.is_none())
            {
                p.rest.insert("source_text".into(), text);
            }
            if let Some(account) = &input.account {
                p.rest.insert("account".into(), json!(account));
            }
            if kind != LaneRenewed {
                put(&mut p.changed, "agent", &item.agent, &actor.agent);
                put(&mut p.changed, "session", &item.session, &actor.session);
            }
            if item.status == "queued" {
                put(&mut p.changed, "status", &item.status, "claimed");
            }
            if kind == LaneClaimed
                && let Some(sent) = full_send::of_claim(conn, item.source_key.as_deref())?
            {
                p.rest.insert("full_send".into(), json!(sent));
            }
            if item.repo_slug.is_none()
                && let Some(repo) = queue::repo_of(conn, item.source_key.as_deref())?
            {
                put(&mut p.changed, "repo_slug", &item.repo_slug, repo);
            }
            for (field, from, to) in [
                ("worktree_path", &item.worktree_path, &input.worktree_path),
                ("branch", &item.branch, &input.branch),
                ("base_sha", &item.base_sha, &input.base_sha),
            ] {
                if let Some(to) = to {
                    put(&mut p.changed, field, from, to);
                }
            }
            Ok(Ok(lane_event(kind, id, p)))
        })
    }

    /// Extends the holder's lease by its own length. Writes no event.
    pub fn work_heartbeat(
        &self,
        actor: &Actor,
        id: i64,
        at: Option<&str>,
        dry_run: bool,
    ) -> Checked<WorkItem> {
        self.write_lane(actor, id, at, dry_run, |_, item| {
            if item.session.is_none() {
                return Ok(Err(Refusal::InvalidInput(format!(
                    "work item {id} is not claimed; claim it first"
                ))));
            }
            Ok(Ok(Mutation::Heartbeat { lane_id: id }))
        })
    }

    /// Status and field changes, as daisy's `update`: the owner check, the
    /// `--expected-updated-at` stamp, `transition_ok`, and `blocked` needs a
    /// blocker or a reason. A move to a terminal status clears the holder;
    /// a move out of one reopens.
    pub fn work_update(
        &self,
        actor: &Actor,
        id: i64,
        input: &UpdateInput,
        expected_updated_at: Option<&str>,
        at: Option<&str>,
        dry_run: bool,
    ) -> Checked<WorkItem> {
        use EventKind::*;
        if let Some(pr) = &input.pr_ref
            && !pr_ref_ok(pr)
        {
            return Ok(Err(Refusal::InvalidInput(format!(
                "pr_ref must look like owner/repo#123, got '{pr}'"
            ))));
        }
        let lane_key = match check_lane(&input.lane_key) {
            Ok(v) => v,
            Err(r) => return Ok(Err(r)),
        };
        self.write_lane(actor, id, at, dry_run, |conn, item| {
            // The owner's pause passes over a live lease; the write's lease
            // guard refuses it unless it changes nothing else.
            let pause = actor.agent.as_deref() == Some(OWNER_UI);
            if !pause && let Err(r) = check_owner(item, actor) {
                return Ok(Err(r));
            }
            let spec_id = match input.spec.as_deref().map(|s| resolve_spec(conn, s)) {
                Some(spec) => match spec? {
                    Ok(id) => Some(id),
                    Err(r) => return Ok(Err(r)),
                },
                None => None,
            };
            let mut p = Payload::default();
            let mut kind = LaneUpdated;
            if let Some(to) = &input.status {
                if !STATUSES.contains(&to.as_str()) {
                    return Ok(Err(Refusal::InvalidInput(format!(
                        "status must be one of {STATUSES:?}, got '{to}'"
                    ))));
                }
                if !transition_ok(&item.status, to) {
                    return Ok(Err(Refusal::InvalidInput(format!(
                        "cannot move work item {id} from {} to {to}",
                        item.status
                    ))));
                }
                if to == "blocked"
                    && trimmed(&input.blocker).is_none()
                    && trimmed(&input.reason).is_none()
                {
                    return Ok(Err(Refusal::InvalidInput(
                        "moving to blocked needs --blocker or --reason".into(),
                    )));
                }
                if is_terminal(&item.status) {
                    kind = LaneReopened;
                }
                if is_terminal(to) {
                    kind = if to == "cancelled" {
                        LaneCancelled
                    } else {
                        LaneUpdated
                    };
                    if item.session.is_some() {
                        put(&mut p.changed, "agent", &item.agent, Value::Null);
                        put(&mut p.changed, "session", &item.session, Value::Null);
                    }
                }
                put(&mut p.changed, "status", &item.status, to);
            }
            if expected_updated_at.is_some_and(|t| t != item.updated_at) {
                return Ok(Err(Refusal::Conflict {
                    entity: ENTITY,
                    message: format!("{ENTITY} was changed by another process; reload and retry"),
                }));
            }
            for (field, from, to) in [
                ("blocker", &item.blocker, trimmed(&input.blocker)),
                (
                    "next_action",
                    &item.next_action,
                    trimmed(&input.next_action),
                ),
                ("pr_ref", &item.pr_ref, input.pr_ref.clone()),
                ("branch", &item.branch, trimmed(&input.branch)),
                ("base_sha", &item.base_sha, trimmed(&input.base_sha)),
                ("lane_key", &item.lane_key, lane_key.clone()),
                (
                    "cli_session_id",
                    &item.cli_session_id,
                    trimmed(&input.cli_session_id),
                ),
            ] {
                if let Some(to) = to {
                    put(&mut p.changed, field, from, to);
                }
            }
            if let Some(repo) = trimmed(&input.repo) {
                if !repo_slug_ok(&repo) {
                    return Ok(Err(repo_refusal(&repo)));
                }
                // One stored before the check, a local path, is corrected once.
                if let Some(held) = item
                    .repo_slug
                    .as_ref()
                    .filter(|r| **r != repo && repo_slug_ok(r))
                {
                    return Ok(Err(Refusal::InvalidInput(format!(
                        "work item {id} is in {held}; its repo is set once"
                    ))));
                }
                put(&mut p.changed, "repo_slug", &item.repo_slug, repo);
            }
            if let Some(spec) = spec_id {
                put(&mut p.changed, "spec_id", item.spec_id, spec);
            }
            if let Some(pos) = input.lane_pos {
                put(&mut p.changed, "lane_pos", item.lane_pos, pos);
            }
            if let Some(reason) = &input.reason {
                p.rest.insert("reason".into(), json!(reason));
            }
            // Done is gated, on the commit of the latest handoff.
            if input.status.as_deref() == Some("done") {
                let head = latest_commit(conn, id)?;
                return Ok(Ok(engine::enter(id, HANDOFF, Phase::Done, head, "done", p)));
            }
            // The PR's first arrival is its own event, with the commit of the
            // latest handoff.
            if kind == LaneUpdated
                && item.pr_ref.is_none()
                && let Some(pr) = &input.pr_ref
            {
                kind = PrOpened;
                p.head_sha = match &input.head_sha {
                    Some(head) => Some(head.clone()),
                    None => latest_commit(conn, id)?,
                };
                p.rest.insert("pr".into(), json!(pr));
            } else if kind == LaneUpdated && item.pr_ref.is_some() {
                p.head_sha = input.head_sha.clone();
            }
            Ok(Ok(lane_event(kind, id, p)))
        })
    }

    pub fn work_words(
        &self,
        actor: &Actor,
        id: i64,
        words: &Words,
        dry_run: bool,
    ) -> Checked<WorkItem> {
        if let Err(r) = words.validate() {
            return Ok(Err(r));
        }
        self.say(actor, id, ("words", words), dry_run)
    }

    pub fn work_captures(
        &self,
        actor: &Actor,
        id: i64,
        captures: &Captures,
        dry_run: bool,
    ) -> Checked<WorkItem> {
        self.say(actor, id, ("captures", captures), dry_run)
    }

    pub fn work_capture_ask(
        &self,
        actor: &Actor,
        id: i64,
        ask: &Ask,
        dry_run: bool,
    ) -> Checked<WorkItem> {
        self.say(actor, id, ("capture_ask", ask), dry_run)
    }

    fn say(
        &self,
        actor: &Actor,
        id: i64,
        (field, said): (&str, &impl Serialize),
        dry_run: bool,
    ) -> Checked<WorkItem> {
        let stored = serde_json::to_value(said).map_err(std::io::Error::other)?;
        self.write_lane(actor, id, None, dry_run, |_, item| {
            if is_terminal(&item.status) {
                return Ok(Err(Refusal::InvalidInput(format!(
                    "work item {id} is {}",
                    item.status
                ))));
            }
            if let Err(r) = check_owner(item, actor) {
                return Ok(Err(r));
            }
            let mut p = Payload::default();
            p.rest.insert(field.into(), stored);
            Ok(Ok(lane_event(EventKind::LaneUpdated, id, p)))
        })
    }

    pub fn lane_captures(&self, id: i64) -> Result<Option<Captures>, LedgerError> {
        self.newest_said(id, "$.captures", "$.captures")
    }

    /// Minutes since the lane last stored captures.
    pub fn captures_mins(&self, id: i64) -> Result<Option<i64>, LedgerError> {
        let sql = "SELECT (unixepoch(?2) - unixepoch(max(at))) / 60 FROM events
                    WHERE lane_id = ?1 AND kind = 'lane.updated'
                      AND json_extract(payload_json, '$.captures') IS NOT NULL";
        let now = self.now()?;
        Ok(self
            .conn()
            .query_row(sql, rusqlite::params![id, now], |r| r.get(0))?)
    }

    /// The lane's open ask for captures: what it stores later, files or a reason, ends it.
    pub fn lane_capture_ask(&self, id: i64) -> Result<Option<Ask>, LedgerError> {
        self.newest_said(id, "$.capture_ask", "$.captures")
    }

    pub fn lane_words(&self, id: i64) -> Result<Option<Words>, LedgerError> {
        self.newest_said(id, "$.words", "$.words")
    }

    /// At `field` of the lane's `lane.updated` events since it was last reopened, unless a later
    /// one has `ended`.
    fn newest_said<T: DeserializeOwned>(
        &self,
        id: i64,
        field: &str,
        ended: &str,
    ) -> Result<Option<T>, LedgerError> {
        let newest: Option<String> = self
            .conn()
            .query_row(
                "SELECT json_extract(payload_json, ?2) FROM events
                 WHERE lane_id = ?1 AND kind = 'lane.updated'
                   AND json_extract(payload_json, ?2) IS NOT NULL
                   AND id > coalesce((SELECT max(id) FROM events
                     WHERE lane_id = ?1 AND kind = 'lane.reopened'), 0)
                   AND id >= coalesce((SELECT max(id) FROM events
                     WHERE lane_id = ?1 AND kind = 'lane.updated'
                       AND json_extract(payload_json, ?3) IS NOT NULL), 0)
                 ORDER BY id DESC LIMIT 1",
                rusqlite::params![id, field, ended],
                |r| r.get(0),
            )
            .optional()?;
        let said = newest.map(|said| serde_json::from_str(&said)).transpose();
        Ok(said.map_err(std::io::Error::other)?)
    }

    /// `head` starts the wait for its CI, which what came after event `from` ends, or with
    /// `reason` says why it cannot end green; None ends it, for `reason`.
    pub fn wait_for_ci(
        &self,
        actor: &Actor,
        id: i64,
        head: Option<&str>,
        from: Option<i64>,
        reason: Option<&str>,
    ) -> Checked<WorkItem> {
        self.write_lane(actor, id, None, false, |_, item| {
            if let Err(r) = check_owner(item, actor) {
                return Ok(Err(r));
            }
            let mut p = Payload::default();
            p.rest.insert("ci_wait".into(), json!(head));
            if let Some(from) = from {
                p.rest.insert("from".into(), json!(from));
            }
            if let Some(reason) = reason {
                p.rest.insert("reason".into(), json!(reason));
            }
            Ok(Ok(lane_event(EventKind::LaneUpdated, id, p)))
        })
    }

    pub fn slot_ran(&self, actor: &Actor, id: i64, wait_ms: u64, run_ms: u64) -> Checked<WorkItem> {
        self.write_lane(actor, id, None, false, |_, item| {
            if is_terminal(&item.status) {
                return Ok(Err(Refusal::InvalidInput(format!(
                    "work item {id} is {}",
                    item.status
                ))));
            }
            if let Err(r) = check_owner(item, actor) {
                return Ok(Err(r));
            }
            let mut p = Payload::default();
            let ran = json!({"wait_ms": wait_ms, "run_ms": run_ms});
            p.rest.insert(SLOT_RUN.into(), ran);
            Ok(Ok(lane_event(EventKind::LaneUpdated, id, p)))
        })
    }

    pub fn rerun_ci(
        &self,
        actor: &Actor,
        id: i64,
        wait: &CiWait,
        names: &str,
    ) -> Checked<WorkItem> {
        self.write_lane(actor, id, None, false, |_, item| {
            if let Err(r) = check_owner(item, actor) {
                return Ok(Err(r));
            }
            let mut p = Payload::default();
            p.rest.insert("ci_wait".into(), json!(wait.head));
            p.rest.insert("from".into(), json!(wait.from));
            p.rest.insert("reran".into(), json!(names));
            Ok(Ok(lane_event(EventKind::LaneUpdated, id, p)))
        })
    }

    pub fn ci_reruns(&self, id: i64) -> Result<Vec<(String, String)>, LedgerError> {
        let mut stmt = self.conn().prepare_cached(
            "SELECT payload_json->>'$.ci_wait', payload_json->>'$.reran' FROM events
              WHERE lane_id = ?1 AND kind = 'lane.updated'
                AND payload_json->>'$.reran' IS NOT NULL ORDER BY id",
        )?;
        let rows = stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records that the jobs `names`, which never got a machine, were rerun on `head` (#725).
    /// With `from` its CI wait starts again.
    pub fn rerun_lost(
        &self,
        actor: &Actor,
        id: i64,
        head: &str,
        from: Option<i64>,
        names: &str,
    ) -> Checked<WorkItem> {
        self.write_lane(actor, id, None, false, |_, item| {
            if let Err(r) = check_owner(item, actor) {
                return Ok(Err(r));
            }
            let mut p = Payload::default();
            let no_machine = json!({"head": head, "jobs": names});
            p.rest.insert("no_machine".into(), no_machine);
            if let Some(from) = from {
                p.rest.insert("ci_wait".into(), json!(head));
                p.rest.insert("from".into(), json!(from));
            }
            Ok(Ok(lane_event(EventKind::LaneUpdated, id, p)))
        })
    }

    /// How many [`Ledger::rerun_lost`] recorded on `head`, and the minutes since the newest.
    pub fn lost_reruns(&self, id: i64, head: &str) -> Result<(i64, i64), LedgerError> {
        let mut stmt = self.conn().prepare_cached(
            "SELECT count(*), coalesce((unixepoch(?3) - unixepoch(max(at))) / 60, 0) FROM events
              WHERE lane_id = ?1 AND kind = 'lane.updated'
                AND payload_json->>'$.no_machine.head' = ?2",
        )?;
        let now = self.now()?;
        Ok(stmt.query_row(rusqlite::params![id, head, now], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?)
    }

    pub fn newest_event(&self) -> Result<i64, LedgerError> {
        let sql = "SELECT coalesce(max(id), 0) FROM events";
        Ok(self.conn().query_row(sql, [], |r| r.get(0))?)
    }

    pub fn ends_ci_wait(&self, work: i64, from: i64) -> Result<bool, LedgerError> {
        step::ends_ci_wait(self.conn(), work, from)
    }

    pub fn ci_wait(&self, item: &WorkItem) -> Result<Option<CiWait>, LedgerError> {
        step::ci_wait(self.conn(), item, &self.now()?)
    }

    /// Drops a blocker [`api_blocked`] finds, by the lane's holder only. A
    /// `blocked` item is `active` again, on its newest handoff's next action.
    pub fn work_lift_api_block(&self, actor: &Actor, id: i64) -> Checked<WorkItem> {
        self.write_lane(actor, id, None, false, |conn, item| {
            if !api_blocked(item) || !held_by(item, actor) {
                return Ok(Err(Refusal::InvalidInput(format!(
                    "work item {id} is not blocked on an API error in this session"
                ))));
            }
            let mut p = Payload::default();
            put(&mut p.changed, "blocker", &item.blocker, Value::Null);
            if item.status == "blocked" {
                put(&mut p.changed, "status", &item.status, "active");
                let next = latest_handoff(conn, id, "next_action")?;
                put(&mut p.changed, "next_action", &item.next_action, next);
            }
            Ok(Ok(lane_event(EventKind::LaneUpdated, id, p)))
        })
    }

    /// `update` to cancelled from any non-terminal status, clearing the holder.
    pub fn work_cancel(
        &self,
        actor: &Actor,
        id: i64,
        reason: Option<String>,
        expected_updated_at: Option<&str>,
        at: Option<&str>,
        dry_run: bool,
    ) -> Checked<WorkItem> {
        let input = UpdateInput {
            status: Some("cancelled".into()),
            reason,
            ..UpdateInput::default()
        };
        self.work_update(actor, id, &input, expected_updated_at, at, dry_run)
    }

    /// Records a handoff, as daisy's `record_handoff`: validated, owner
    /// checked, its `status` moved (a terminal one clears the holder), and its first blocker, `next_action`, PR and commit
    /// applied to the item. One `lane.handed_off`, or for a ready or done
    /// handoff the gated `phase.entered` (or `gate.denied`).
    ///
    /// `observed_head` is the commit the caller read in the lane's worktree
    /// just before this write (the ledger makes no git call): the tip of
    /// the lane's branch, or `HEAD` when the item names none or the
    /// worktree does not have it. A handoff that enters
    /// ready must name it as its `commit`, so the checks on that commit are
    /// checks on what the branch holds. A handoff to `done` is not checked
    /// (the branch may have moved on after the merge), and neither is None:
    /// the worktree is gone, or the caller has none to read.
    pub fn work_handoff(
        &self,
        actor: &Actor,
        id: i64,
        input: &HandoffInput,
        observed_head: Option<&str>,
        at: Option<&str>,
        dry_run: bool,
    ) -> Checked<Handoff> {
        self.hand_off(actor, id, input, observed_head, at, dry_run, None)
    }

    /// The done handoff of a lane whose merge is recorded, over the live
    /// lease of session `gone`, whose agent no longer runs. Another session's
    /// live lease still refuses.
    pub(crate) fn work_done_merged(
        &self,
        actor: &Actor,
        id: i64,
        input: &HandoffInput,
        gone: Option<&str>,
    ) -> Checked<Handoff> {
        self.hand_off(actor, id, input, None, None, false, gone)
    }

    #[allow(clippy::too_many_arguments)]
    fn hand_off(
        &self,
        actor: &Actor,
        id: i64,
        input: &HandoffInput,
        observed_head: Option<&str>,
        at: Option<&str>,
        dry_run: bool,
        gone: Option<&str>,
    ) -> Checked<Handoff> {
        if let Err(r) = input.validate() {
            return Ok(Err(r));
        }
        let no_card = input.brief.clone().unwrap_or_default().no_card(id);
        if let Some(why) = no_card.filter(|_| input.enters_ready()) {
            return Ok(Err(Refusal::InvalidInput(why)));
        }
        if let (true, Some(head)) = (input.enters_ready(), observed_head) {
            let said = match input.commit.as_deref() {
                Some(c) if sha_prefix_eq(c, head, 7..=64, false) => None,
                Some(c) => Some(format!("says '{c}'")),
                None => Some("names no commit".into()),
            };
            if let Some(said) = said {
                return Ok(Err(Refusal::InvalidInput(format!(
                    "a ready handoff names the commit the lane is on: that is {head}, the \
                     handoff {said}; record the checks on {head} and hand it off, or check \
                     out the commit that was checked"
                ))));
            }
        }
        let stored = serde_json::to_value(input).map_err(std::io::Error::other)?;
        let (applied, _) = self.apply_planned(
            actor,
            None,
            at,
            dry_run,
            |conn, at| {
                let Some(item) = get_row(conn, id, at)? else {
                    return Ok(Err(Refusal::NotFound { entity: ENTITY, id }));
                };
                let mut p = Payload::default();
                if let Err(r) = check_owner(&item, actor) {
                    if gone.is_none() || item.session.as_deref() != gone {
                        return Ok(Err(r));
                    }
                    p.rest.insert("past_lease".into(), json!(gone));
                }
                if let Some(to) = input.status.as_ref().filter(|s| **s != item.status) {
                    // It would open the old questions again; `lane.reopened` does not (#552).
                    if is_terminal(&item.status) {
                        return Ok(Err(Refusal::InvalidInput(format!(
                            "a handoff cannot move work item {id} out of {}: {}",
                            item.status,
                            queue::way_back(conn, &item)?
                        ))));
                    }
                    if !transition_ok(&item.status, to) {
                        return Ok(Err(Refusal::InvalidInput(format!(
                            "handoff cannot move work item {id} from {} to {to}",
                            item.status
                        ))));
                    }
                    if is_terminal(to) && item.session.is_some() {
                        put(&mut p.changed, "agent", &item.agent, Value::Null);
                        put(&mut p.changed, "session", &item.session, Value::Null);
                    }
                    put(&mut p.changed, "status", &item.status, to);
                }
                for (field, from, to) in [
                    ("blocker", &item.blocker, input.blockers.first()),
                    ("next_action", &item.next_action, input.next_action.as_ref()),
                    (
                        "pr_ref",
                        &item.pr_ref,
                        input.pull_request.as_ref().filter(|p| pr_ref_ok(p)),
                    ),
                    ("base_sha", &item.base_sha, input.commit.as_ref()),
                ] {
                    if let Some(to) = to {
                        put(&mut p.changed, field, from, to);
                    }
                }
                p.rest.insert("handoff".into(), stored);
                // A needs-you or progress handoff is not gated, so it always reaches the owner (#18).
                let done = input.status.as_deref() == Some("done");
                if done || input.enters_ready() {
                    let to = if done { Phase::Done } else { Phase::Ready };
                    let status = input.status.as_deref().unwrap_or(&item.status);
                    let head = input.commit.clone();
                    return Ok(Ok(engine::enter(id, HANDOFF, to, head, status, p)));
                }
                Ok(Ok(lane_event(EventKind::LaneHandedOff, id, p)))
            },
            |_, _, _| Ok(()),
        )?;
        match applied {
            Applied::Committed(e) | Applied::Replayed(e) if e.kind == EventKind::GateDenied => {
                Ok(Err(denied(e)))
            }
            Applied::Committed(e) => Ok(Ok(Handoff {
                id: e.id,
                work_id: e.lane_id,
                job_id: None,
                agent: e.actor.agent,
                session: e.actor.session,
                tool: TOOL.into(),
                // The stored copy, redacted (R13), not the input.
                handoff: serde_json::from_value(e.payload.rest["handoff"].clone())
                    .map_err(std::io::Error::other)?,
                created_at: e.at,
            })),
            Applied::Refused(r) => Ok(Err(r)),
            // No key and no heartbeat, so nothing else comes back.
            other => Err(std::io::Error::other(format!("handoff write returned {other:?}")).into()),
        }
    }

    /// The owner's override of ready: `Some(true)` ready, `Some(false)` not,
    /// `None` back to the handoffs. One `lane.ready_overridden`, which
    /// leaves `updated_at` alone. Refused from any session that has held
    /// the lane.
    pub fn work_ready(
        &self,
        actor: &Actor,
        id: i64,
        ready: Option<bool>,
        reason: Option<String>,
        at: Option<&str>,
        dry_run: bool,
    ) -> Checked<WorkItem> {
        self.write_lane(actor, id, at, dry_run, |conn, _| {
            let Some(session) = actor.session.as_deref() else {
                return Ok(Err(Refusal::InvalidInput(
                    "work ready needs a session".into(),
                )));
            };
            if has_held(conn, id, session)? {
                return Ok(Err(Refusal::InvalidInput(format!(
                    "work ready is the owner's override; session {session} has held work item {id}"
                ))));
            }
            let mut p = Payload::default();
            p.rest.insert("ready".into(), json!(ready));
            p.rest.insert("reason".into(), json!(trimmed(&reason)));
            Ok(Ok(lane_event(EventKind::LaneReadyOverridden, id, p)))
        })
    }

    /// Every handoff on an item, oldest first. An unknown item has none.
    pub fn work_handoffs(&self, id: i64) -> Result<Vec<Handoff>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT id, lane_id, actor_agent, actor_session,
                    json_extract(payload_json, '$.handoff'), at
             FROM events WHERE lane_id = ?1 AND {IS_HANDOFF} ORDER BY id"
        ))?;
        let mut rows = stmt.query([id])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            out.push(handoff_at(r, 0)?);
        }
        Ok(out)
    }

    /// Daisy's board: every open item with its newest handoff, its override
    /// and the ready rule's answer, one at a time in board order so a caller
    /// need not hold the board. One statement, so one snapshot. Stops at
    /// `f`'s first error.
    pub fn work_board_each<E>(
        &self,
        now: &str,
        f: impl FnMut(BoardItem) -> Result<(), E>,
    ) -> Result<Result<(), E>, LedgerError> {
        self.board_rows(now, None, f)
    }

    /// One item as the board shows it, or None when it is not on the board
    /// (unknown, done or cancelled).
    pub fn work_board_item(&self, id: i64, now: &str) -> Result<Option<BoardItem>, LedgerError> {
        let mut out = None;
        let Ok(()) = self.board_rows(now, Some(("id = ?2", &id)), |b| {
            out = Some(b);
            Ok::<_, Infallible>(())
        })?;
        Ok(out)
    }

    fn board_rows<E>(
        &self,
        now: &str,
        only: Option<(&str, &dyn ToSql)>,
        mut f: impl FnMut(BoardItem) -> Result<(), E>,
    ) -> Result<Result<(), E>, LedgerError> {
        let one = only.map_or(String::new(), |(filter, _)| format!("AND {filter}"));
        let mut stmt = self.conn().prepare(&format!(
            "SELECT l.*, h.id, h.lane_id, h.actor_agent, h.actor_session,
                    json_extract(h.payload_json, '$.handoff'), h.at,
                    json_extract(o.payload_json, '$.ready'),
                    json_extract(o.payload_json, '$.reason'), o.actor_agent, o.at
             FROM ({SELECT} WHERE status NOT IN ('done', 'cancelled') {one}) AS l
             LEFT JOIN events h ON h.id = (SELECT id FROM events
               WHERE lane_id = l.id AND {IS_HANDOFF} ORDER BY id DESC LIMIT 1)
             LEFT JOIN events o ON o.id = (SELECT id FROM events
               WHERE lane_id = l.id AND kind = 'lane.ready_overridden' ORDER BY id DESC LIMIT 1)
             ORDER BY l.lane_key IS NULL, l.lane_key, l.lane_pos IS NULL, l.lane_pos, l.id"
        ))?;
        let mut rows = match only {
            Some((_, value)) => stmt.query(rusqlite::params![now, value])?,
            None => stmt.query([now])?,
        };
        while let Some(r) = rows.next()? {
            let item = WorkItem::from_row(r)?;
            let handoff = match r.get::<_, Option<i64>>(34)? {
                Some(_) => Some(handoff_at(r, 34)?),
                None => None,
            };
            let ready_override = match r.get::<_, Option<bool>>(40)? {
                Some(ready) => Some(ReadyOverride {
                    ready,
                    reason: r.get(41)?,
                    by: r.get(42)?,
                    at: r.get(43)?,
                }),
                None => None,
            };
            let (mut ready, mut ready_reason) =
                ready_rule(&item, handoff.as_ref(), ready_override.as_ref());
            // The lane's word is only the prefilter: ready stands while the
            // gate its handoff passed still holds on that commit. Few lanes
            // get here, so the projection is read for those alone.
            if let (true, None, Some(h)) = (ready, &ready_override, &handoff) {
                let head = h.handoff.commit.as_deref();
                let held = engine::decide(self.conn(), item.id, HANDOFF, Phase::Ready, head)?;
                let lost = match held {
                    Ok(Ok(())) => None,
                    Ok(Err(d)) => Some(format!("{} no longer holds", d.gate)),
                    Err(Refusal::PipelineUnknown { pipeline_id, .. }) => {
                        Some(format!("this binary does not know pipeline {pipeline_id}"))
                    }
                    Err(r) => Some(format!("its gate could not be read ({r:?})")),
                };
                if let Some(why) = lost {
                    ready = false;
                    ready_reason = format!("the lane said ready, but {why}");
                }
            }
            let item = BoardItem {
                item,
                handoff,
                ready_override,
                ready,
                ready_reason,
            };
            if let Err(e) = f(item) {
                return Ok(Err(e));
            }
        }
        Ok(Ok(()))
    }

    /// The item's lane actions, oldest first, with daisy's action words.
    /// Engine and check events are not lane actions and are left out. An
    /// unknown item has none.
    pub fn work_events(&self, id: i64) -> Result<Vec<WorkEvent>, LedgerError> {
        let mut stmt = self.conn().prepare(
            "SELECT id, lane_id, actor_agent, actor_session, kind,
                    json_extract(payload_json, '$.reason'), payload_json, at,
                    json_extract(payload_json, '$.handoff') IS NOT NULL
             FROM events WHERE lane_id = ?1 AND kind != 'usage.reported' ORDER BY id",
        )?;
        let mut rows = stmt.query([id])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let kind: String = r.get(4)?;
            let kind: EventKind = kind.parse().map_err(std::io::Error::other)?;
            let Some(action) = action(kind, r.get(8)?) else {
                continue;
            };
            out.push(WorkEvent {
                id: r.get(0)?,
                work_id: r.get(1)?,
                agent: r.get(2)?,
                session: r.get(3)?,
                tool: TOOL.into(),
                action: action.into(),
                reason: r.get(5)?,
                detail_json: r.get(6)?,
                at: r.get(7)?,
            });
        }
        Ok(out)
    }

    /// One write on an existing item: `plan` sees the row as of `at`, read
    /// under the write lock, and the item comes back as the write left it.
    fn write_lane(
        &self,
        actor: &Actor,
        id: i64,
        at: Option<&str>,
        dry_run: bool,
        plan: impl FnOnce(&Connection, &WorkItem) -> Checked<Mutation>,
    ) -> Checked<WorkItem> {
        let (applied, item) = self.apply_planned(
            actor,
            None,
            at,
            dry_run,
            |conn, at| match get_row(conn, id, at)? {
                Some(item) => plan(conn, &item),
                None => Ok(Err(Refusal::NotFound { entity: ENTITY, id })),
            },
            |conn, _, at| get_row(conn, id, at),
        )?;
        Ok(item_of(applied, item))
    }

    /// One item, its lease state read against `now`.
    pub fn work_get(&self, id: i64, now: &str) -> Checked<WorkItem> {
        Ok(get_row(self.conn(), id, now)?.ok_or(Refusal::NotFound { entity: ENTITY, id }))
    }

    /// The accounts a review should not spend, against `now`: those lanes on
    /// a live lease run on, and those a lane stopped on `rate_limit` on with
    /// no lane claimed or renewed onto them since (a stop does not say
    /// which limit ran out, so only a move back says it reset).
    pub fn accounts_busy(&self, now: &str) -> Result<Vec<String>, LedgerError> {
        let sql = format!(
            "SELECT account FROM (
               SELECT account FROM ({SELECT} WHERE lease_expires_at > ?1)
               UNION
               SELECT account FROM (
                 SELECT s.id, (SELECT json_extract(a.payload_json, '$.account') FROM events a
                         WHERE a.lane_id = s.lane_id AND a.id < s.id
                           AND (a.kind IN ('lane.claimed', 'lane.taken_over')
                             OR (a.kind = 'lane.renewed'
                                 AND json_extract(a.payload_json, '$.account') IS NOT NULL))
                         ORDER BY a.id DESC LIMIT 1) AS account
                 FROM events s
                 WHERE s.kind = 'attention.recorded'
                   AND json_extract(s.payload_json, '$.type') = 'stopped'
                   AND json_extract(s.payload_json, '$.note') = 'rate_limit') r
               WHERE NOT EXISTS (SELECT 1 FROM events n
                 WHERE n.id > r.id
                   AND n.kind IN ('lane.claimed', 'lane.taken_over', 'lane.renewed')
                   AND json_extract(n.payload_json, '$.account') = r.account))
             WHERE account IS NOT NULL"
        );
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt.query_map([now], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The open lane this agent and session hold that they claimed last:
    /// a session that works several items in turn is on that one now.
    pub fn work_claimed_last(&self, actor: &Actor) -> Result<Option<i64>, LedgerError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id FROM lanes
                 WHERE agent = ?1 AND session = ?2 AND status NOT IN ('done', 'cancelled')
                 ORDER BY (SELECT max(e.id) FROM events e WHERE e.lane_id = lanes.id
                             AND e.kind IN ('lane.claimed', 'lane.taken_over')) DESC
                 LIMIT 1",
                rusqlite::params![actor.agent, actor.session],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The newest claim by herdr's agent `name`, else the newest by its `workspace`, and who made
    /// it: also of an item that has ended.
    pub fn work_claimed_by(
        &self,
        name: Option<&str>,
        workspace: Option<&str>,
    ) -> Result<Option<(i64, String)>, LedgerError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT lane_id, actor_agent FROM events
                 WHERE kind IN ('lane.claimed', 'lane.taken_over')
                   AND (actor_agent = ?1 OR actor_session = ?2)
                 ORDER BY actor_agent IS ?1 DESC, id DESC LIMIT 1",
                rusqlite::params![name, workspace],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Another open lane, past queued, names `worktree` too (a stack layer
    /// worked in the same folder).
    pub fn work_shares_worktree(&self, id: i64, worktree: &str) -> Result<bool, LedgerError> {
        Ok(self.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM lanes WHERE id != ?1
               AND status NOT IN ('queued', 'done', 'cancelled')
               AND rtrim(worktree_path, '/') = rtrim(?2, '/'))",
            rusqlite::params![id, worktree],
            |r| r.get(0),
        )?)
    }

    /// The first queued item, by `lane_pos`, on `id`'s spec and lane key;
    /// none for an item with no lane key.
    pub fn work_next_in_lane(&self, id: i64) -> Result<Option<i64>, LedgerError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT n.id FROM lanes l
                 JOIN lanes n ON n.spec_id IS l.spec_id AND n.lane_key = l.lane_key
                 WHERE l.id = ?1 AND n.status = 'queued'
                 ORDER BY n.lane_pos IS NULL, n.lane_pos, n.id
                 LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The branch of `id`'s stack parent: the item just below it, by
    /// `lane_pos`, on its spec and lane key that is open and has a branch.
    pub fn work_stack_parent(&self, id: i64) -> Result<Option<String>, LedgerError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT n.branch FROM lanes l
                 JOIN lanes n ON n.spec_id IS l.spec_id AND n.lane_key = l.lane_key
                 WHERE l.id = ?1 AND n.lane_pos < l.lane_pos AND n.branch IS NOT NULL
                   AND n.status NOT IN ('done', 'cancelled')
                 ORDER BY n.lane_pos DESC, n.id DESC
                 LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The tracker key of the newest item on `branch` in `repo`.
    pub fn work_key_on_branch(
        &self,
        repo: Option<&str>,
        branch: &str,
    ) -> Result<Option<String>, LedgerError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT source_id FROM lanes
                 WHERE branch = ?1 AND repo_slug IS ?2
                   AND source IN ('linear', 'github', 'issue', 'bot')
                 ORDER BY id DESC
                 LIMIT 1",
                rusqlite::params![branch, repo],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Whether the lane's current PR has a `pr.merged`: a lane that took
    /// another PR since reads false.
    pub fn work_pr_merged(&self, id: i64) -> Result<bool, LedgerError> {
        let sql = format!("SELECT 1 {}", lane_page::CURRENT_PR_MERGED);
        exists(self.conn(), &sql, [id])
    }

    /// The worktrees of lanes whose work is over: done after a merge, or ended without a PR.
    pub fn work_ended_worktrees(&self, now: &str) -> Result<Vec<EndedWorktree>, LedgerError> {
        let mut stmt = self.conn().prepare(
            "SELECT l.id, l.branch, l.worktree_path, json_extract(e.payload_json, '$.head_sha'),
                    (unixepoch(?1) - unixepoch(coalesce(e.at, l.updated_at))) / 60
             FROM lanes l LEFT JOIN events e ON e.lane_id = l.id AND e.kind = 'pr.merged'
               AND lower(json_extract(e.payload_json, '$.pr')) = lower(l.pr_ref)
             WHERE l.worktree_path IS NOT NULL
               AND ((l.status = 'done' AND e.id IS NOT NULL)
                 OR (l.status IN ('done', 'cancelled') AND l.pr_ref IS NULL))
               AND NOT EXISTS (SELECT 1 FROM lanes o
                 WHERE o.id != l.id AND rtrim(o.worktree_path, '/') = rtrim(l.worktree_path, '/')
                   AND o.status NOT IN ('done', 'cancelled'))
             ORDER BY coalesce(e.id, l.head_event_id)",
        )?;
        let rows = stmt.query_map([now], |r| {
            Ok(EndedWorktree {
                work_id: r.get(0)?,
                branch: r.get(1)?,
                worktree: r.get(2)?,
                merged: r.get(3)?,
                ended_mins: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn work_worktrees(&self) -> Result<Vec<String>, LedgerError> {
        let sql = "SELECT DISTINCT rtrim(worktree_path, '/') FROM lanes
                   WHERE worktree_path IS NOT NULL";
        let mut stmt = self.conn().prepare(sql)?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Newest activity first, keyset `[updated_at, id]`.
    pub fn work_list(
        &self,
        filter: &WorkFilter,
        limit: u32,
        cursor: Option<&str>,
        now: &str,
    ) -> Checked<Page<WorkItem>> {
        let checked = (|| {
            if let Some(s) = &filter.status
                && !STATUSES.contains(&s.as_str())
            {
                return Err(Refusal::InvalidInput(format!(
                    "status must be one of {STATUSES:?}, got '{s}'"
                )));
            }
            Ok((
                cursor::check_limit(limit)?,
                cursor.map(|c| Cursor::decode(c, 2)).transpose()?,
            ))
        })();
        let (limit, cursor) = match checked {
            Ok(v) => v,
            Err(r) => return Ok(Err(r)),
        };
        let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(now.to_string())];
        let mut clauses = Vec::new();
        if filter.status.is_none() && !filter.include_terminal {
            clauses.push("status NOT IN ('done', 'cancelled')".to_string());
        }
        for (column, value) in [
            ("status", &filter.status),
            ("agent", &filter.agent),
            ("session", &filter.session),
        ] {
            if let Some(v) = value {
                params.push(Box::new(v.clone()));
                clauses.push(format!("{column} = ?{}", params.len()));
            }
        }
        if let Some(Cursor(parts)) = &cursor {
            // Typed binds: an integer id compared to text sorts wrong.
            let (Some(at), Some(id)) = (parts[0].as_str(), parts[1].as_i64()) else {
                return Ok(Err(Refusal::InvalidInput("malformed cursor".into())));
            };
            let n = params.len();
            params.push(Box::new(at.to_string()));
            params.push(Box::new(id));
            clauses.push(format!(
                "(updated_at < ?{a} OR (updated_at = ?{a} AND id < ?{b}))",
                a = n + 1,
                b = n + 2
            ));
        }
        params.push(Box::new(limit + 1));
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "{SELECT} {where_sql} ORDER BY updated_at DESC, id DESC LIMIT ?{}",
            params.len()
        );
        let rows = self
            .conn()
            .prepare(&sql)?
            .query_map(
                rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())),
                WorkItem::from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Ok(cursor::from_rows(rows, limit, |w| {
            vec![json!(w.updated_at), json!(w.id)]
        })))
    }
}

/// A handoff event read from columns `base..base + 6` (id, lane, agent,
/// session, handoff JSON, at).
pub(crate) fn handoff_at(r: &Row, base: usize) -> Result<Handoff, LedgerError> {
    let raw: String = r.get(base + 4)?;
    Ok(Handoff {
        id: r.get(base)?,
        work_id: r.get(base + 1)?,
        job_id: None,
        agent: r.get(base + 2)?,
        session: r.get(base + 3)?,
        tool: TOOL.into(),
        handoff: serde_json::from_str(&raw).map_err(std::io::Error::other)?,
        created_at: r.get(base + 5)?,
    })
}

/// Daisy's ready rule, as far as the ledger knows it: the owner's override
/// wins; else the item is in `review` and its newest handoff says ready (a
/// ready handoff only exists past the `handoff` gate; the board then asks
/// the gate again, so a later record can unsay it). Daisy also wants a
/// review on the PR head and no open thread from a person; the ledger sees
/// neither, nor a commit pushed after that handoff with no check on it, so callers check them.
fn ready_rule(
    item: &WorkItem,
    handoff: Option<&Handoff>,
    over: Option<&ReadyOverride>,
) -> (bool, String) {
    if let Some(o) = over {
        let by = o.by.as_deref().unwrap_or("someone");
        let why = o
            .reason
            .as_deref()
            .map(|r| format!(": {r}"))
            .unwrap_or_default();
        let verdict = if o.ready { "ready" } else { "not ready" };
        return (o.ready, format!("marked {verdict} by {by}{why}"));
    }
    if item.status != "review" {
        return (false, format!("status is {}, not review", item.status));
    }
    if handoff.and_then(|h| h.handoff.ready) != Some(true) {
        return (false, "the lane has not said ready".into());
    }
    (true, "the lane says ready".into())
}

/// How `work create` stores a caller's key: under `create:`, so it can
/// never take a key a command derives (`deny:`, `merged:`, `check:`, ...)
/// and block that write for good. A create stored under the bare key,
/// before the prefix, still replays under it.
fn create_key(conn: &Connection, key: &str) -> Result<String, LedgerError> {
    let bare: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM events
                        WHERE idempotency_key = ?1 AND kind = 'lane.created')",
        [key],
        |r| r.get(0),
    )?;
    Ok(if bare {
        key.into()
    } else {
        format!("create:{key}")
    })
}

fn get_row(conn: &Connection, id: i64, now: &str) -> Result<Option<WorkItem>, LedgerError> {
    Ok(conn
        .query_row(
            &format!("{SELECT} WHERE id = ?2"),
            rusqlite::params![now, id],
            WorkItem::from_row,
        )
        .optional()?)
}

/// The item a write left, or why it was refused.
fn item_of(applied: Applied, item: Option<Option<WorkItem>>) -> Result<WorkItem, Refusal> {
    match (applied, item.flatten()) {
        (Applied::Refused(r), _) => Err(r),
        (Applied::Committed(e) | Applied::Replayed(e), _) if e.kind == EventKind::GateDenied => {
            Err(denied(e))
        }
        (_, Some(item)) => Ok(item),
        // The read runs only after a write that named an existing lane.
        (_, None) => Err(Refusal::InvalidInput("the write left no work item".into())),
    }
}

/// A gated command's refusal, from the `gate.denied` it appended or replayed.
fn denied(e: Event) -> Refusal {
    let p = e.payload;
    Refusal::GateDenied {
        work: e.lane_id,
        transition: p.transition.unwrap_or_default(),
        gate: p.gate.unwrap_or_default(),
        fact_paths: p.fact_paths.unwrap_or_default(),
    }
}

/// The commit of the lane's latest handoff, the head a `work update`
/// names (events.md, folded rows).
fn latest_commit(conn: &Connection, id: i64) -> Result<Option<String>, LedgerError> {
    latest_handoff(conn, id, "commit")
}

fn latest_handoff(conn: &Connection, id: i64, field: &str) -> Result<Option<String>, LedgerError> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT json_extract(payload_json, '$.handoff.{field}') FROM events
                 WHERE lane_id = ?1 AND {IS_HANDOFF} ORDER BY id DESC LIMIT 1"
            ),
            [id],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}

fn lane_event(kind: EventKind, id: i64, payload: Payload) -> Mutation {
    Mutation::Event {
        kind,
        lane_id: Some(id),
        spec_id: None,
        payload,
    }
}

fn put(
    changed: &mut BTreeMap<String, Change>,
    field: &str,
    from: impl Serialize,
    to: impl Serialize,
) {
    changed.insert(
        field.into(),
        Change {
            from: json!(from),
            to: json!(to),
        },
    );
}

/// Daisy's status moves. `claim` moves `queued` to `claimed`
/// itself; nothing moves to `claimed` here.
pub(crate) fn transition_ok(from: &str, to: &str) -> bool {
    matches!(
        (from, to),
        (
            "claimed",
            "active" | "blocked" | "review" | "done" | "cancelled"
        ) | ("active", "blocked" | "review" | "done" | "cancelled")
            | ("blocked", "active" | "review" | "done" | "cancelled")
            | ("review", "active" | "done" | "cancelled")
            | ("queued", "blocked" | "done" | "cancelled")
            | ("done" | "cancelled", "queued")
    )
}

/// Daisy's action word for a lane event; None for events that are not lane
/// actions. No catch-all, so a new kind has to be placed here.
fn action(kind: EventKind, carries_handoff: bool) -> Option<&'static str> {
    use EventKind::*;
    Some(match kind {
        LaneCreated => "create",
        LaneClaimed => "claim",
        LaneRenewed => "renew",
        LaneTakenOver => "takeover",
        LaneUpdated | PrOpened => "update",
        LaneReopened => "reopen",
        LaneCancelled => "cancel",
        LaneReleased => "release",
        LaneHandedOff => "handoff",
        LaneReadyOverridden => "ready_override",
        PhaseEntered if carries_handoff => "handoff",
        PhaseEntered => "update",
        SpecCreated | SpecRevised | SpecApproved | GateDenied | CheckRequested | CheckFinished
        | FindingUpdated | UsageReported | PrMerged | MergeApproved | EscapeRecorded
        | AttentionRecorded | DossierNoted | BacklogPrioritised | QueueAdded | QueueMoved
        | QueueRemoved | QueueLimited | QueueSwitched | QueueStarted | QueueFailed
        | QueueMarked | QueueUnafter | OrchestratorSwitched | OrchestratorStarted
        | OrchestratorWoken | OrchestratorEnded | OrchestratorDecided => {
            return None;
        }
        OrchestratorPrompted
        | OrchestratorOutgrown
        | OrchestratorSummarized
        | OrchestratorPaused
        | OrchestratorOverruled
        | SessionHeld
        | BotAsked
        | FullSendSwitched
        | DecisionRecorded
        | DecisionWithdrawn => return None,
    })
}

pub fn is_terminal(status: &str) -> bool {
    matches!(status, "done" | "cancelled")
}

/// Its blocker is the `api: <kind>` a turn that ended on an API error left.
pub fn api_blocked(item: &WorkItem) -> bool {
    item.blocker
        .as_deref()
        .is_some_and(|b| b.starts_with("api: "))
}

/// The exact (agent, session) pair holds the item.
fn held_by(item: &WorkItem, actor: &Actor) -> bool {
    item.session.is_some() && (&item.agent, &item.session) == (&actor.agent, &actor.session)
}

fn holder_refusal(item: &WorkItem) -> Refusal {
    lease_held(
        item.agent.clone(),
        item.session.clone(),
        item.lease_expires_at.clone(),
    )
}

/// Daisy's owner rule for every change but claim and heartbeat: a live
/// lease held by another pair refuses everyone else.
pub(crate) fn check_owner(item: &WorkItem, actor: &Actor) -> Result<(), Refusal> {
    if item.lease_state == "active" && !held_by(item, actor) {
        return Err(holder_refusal(item));
    }
    Ok(())
}

pub(crate) fn trimmed(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// A lane name: trimmed, at most 80 printable characters.
fn check_lane(lane: &Option<String>) -> Result<Option<String>, Refusal> {
    let lane = trimmed(lane);
    if let Some(lane) = &lane
        && (lane.chars().count() > 80 || lane.chars().any(char::is_control))
    {
        return Err(Refusal::InvalidInput(format!(
            "lane must be at most 80 printable characters, got '{lane}'"
        )));
    }
    Ok(lane)
}

/// A spec by its parent key in any case, through `specs_key`.
pub(crate) const SPEC_BY_KEY: &str = "SELECT id FROM specs WHERE external_key = ?1 COLLATE NOCASE";

/// A spec by id, or by its parent key in any case.
pub(crate) fn resolve_spec(conn: &Connection, spec: &str) -> Checked<i64> {
    let spec = spec.trim();
    Ok(match spec.parse::<i64>() {
        Ok(id) => conn
            .query_row("SELECT id FROM specs WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .ok_or(Refusal::NotFound { entity: "spec", id }),
        Err(_) => conn
            .query_row(SPEC_BY_KEY, [spec], |r| r.get(0))
            .optional()?
            .ok_or_else(|| Refusal::NotFoundRef {
                entity: "spec",
                reference: spec.into(),
            }),
    })
}

/// Daisy's create rules: trimmed title, a known source with a source id in
/// its shape, a Linear key uppercased, lane and key length caps.
fn create_payload(input: &CreateInput) -> Result<(Payload, Option<String>), Refusal> {
    let invalid = |m: String| Err(Refusal::InvalidInput(m));
    let title = input.title.trim();
    if title.is_empty() {
        return invalid("title is empty".into());
    }
    let source = input.source.as_deref().unwrap_or("manual");
    if !SOURCES.contains(&source) {
        return invalid(format!("source must be one of {SOURCES:?}, got '{source}'"));
    }
    let source_id = trimmed(&input.source_id).map(|s| {
        if source == "linear" {
            s.to_uppercase()
        } else {
            s
        }
    });
    match source_id.as_deref() {
        None if source == "manual" => {}
        None => return invalid(format!("source '{source}' needs a source_id")),
        Some(id) => {
            let ok = match source {
                "linear" => issue_key_ok(id),
                "github" => pr_ref_ok(id),
                bots::SOURCE => bots::of_key(id).is_some(),
                "note" => id.parse::<i64>().is_ok(),
                _ => id.chars().count() <= 200,
            };
            if !ok {
                return invalid(format!("source_id '{id}' is not a valid {source} id"));
            }
        }
    }
    if let Some(repo) = input.repo.as_deref().filter(|r| !repo_slug_ok(r)) {
        return Err(repo_refusal(repo));
    }
    let lane_key = check_lane(&input.lane_key)?;
    let key = trimmed(&input.idempotency_key);
    if key.as_ref().is_some_and(|k| k.len() > 200) {
        return invalid("idempotency_key is longer than 200 characters".into());
    }
    // `create:k` would answer for the lane stored under the key `k`.
    if key.as_ref().is_some_and(|k| k.starts_with("create:")) {
        return invalid("idempotency_key cannot start with 'create:'".into());
    }
    let payload = Payload {
        title: Some(title.into()),
        source: Some(source.into()),
        source_id,
        repo: input.repo.clone(),
        next_action: trimmed(&input.next_action),
        lane_key,
        lane_pos: input.lane_pos,
        kind: Some(input.kind.clone()),
        pr_flow: Some(input.pr_flow.clone()),
        ..Payload::default()
    };
    Ok((payload, key))
}

/// A create with no repo takes the one of the lane its session holds, else
/// of a lane in the same spec, else of one with the same lane key in the
/// same spec or, with none, in none: a key is unique only per spec (#385).
fn inherited_repo(
    conn: &Connection,
    actor: &Actor,
    spec_id: Option<i64>,
    lane_key: &Option<String>,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT repo_slug FROM lanes WHERE repo_slug IS NOT NULL
           AND ((agent = ?1 AND session = ?2) OR spec_id = ?3
                OR (spec_id IS ?3 AND lane_key = ?4))
         ORDER BY agent = ?1 AND session = ?2 DESC, spec_id = ?3 DESC, id DESC LIMIT 1",
        rusqlite::params![actor.agent, actor.session, spec_id, lane_key],
        |r| r.get(0),
    )
    .optional()
}

/// `TEAM-123`: 2 to 10 uppercase letters, a dash, digits.
pub fn issue_key_ok(key: &str) -> bool {
    key.split_once('-').is_some_and(|(team, num)| {
        (2..=10).contains(&team.len())
            && team.chars().all(|c| c.is_ascii_uppercase())
            && !num.is_empty()
            && num.chars().all(|c| c.is_ascii_digit())
    })
}

/// `owner/name`.
pub fn repo_slug_ok(slug: &str) -> bool {
    let part_ok = |p: &str| {
        !matches!(p, "" | "." | "..")
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    slug.split_once('/')
        .is_some_and(|(owner, name)| part_ok(owner) && part_ok(name))
}

pub fn repo_refusal(repo: &str) -> Refusal {
    Refusal::InvalidInput(format!("repo must be owner/name, got '{repo}'"))
}

/// `owner/name#digits`.
pub fn pr_ref_ok(pr_ref: &str) -> bool {
    pr_ref.split_once('#').is_some_and(|(slug, num)| {
        repo_slug_ok(slug) && !num.is_empty() && num.chars().all(|c| c.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: &str = "2026-11-03T00:00:00.000Z";
    const T1: &str = "2026-11-03T00:01:00.000Z";

    fn pair(agent: &str, session: &str) -> Actor {
        Actor {
            agent: Some(agent.into()),
            session: Some(session.into()),
        }
    }

    fn ledger() -> (tempfile::TempDir, Ledger) {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open_and_migrate(&dir.path().join("ledger.db")).unwrap();
        (dir, ledger)
    }

    fn create(ledger: &Ledger, lane: Option<&str>, pos: Option<i64>) -> Result<WorkItem, Refusal> {
        let input = CreateInput {
            title: "t".into(),
            spec: lane.map(|_| "1".into()),
            lane_key: lane.map(String::from),
            lane_pos: pos,
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        ledger
            .work_create(&pair("a", "s"), &input, Some(T0), false)
            .unwrap()
    }

    fn kinds(ledger: &Ledger) -> Vec<String> {
        ledger
            .conn()
            .prepare("SELECT kind FROM events WHERE lane_id IS NOT NULL ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// Daisy's lease rules: claim, renew, refuse a live lease, take over an
    /// expired one or with --takeover, and heartbeat only by the holder.
    #[test]
    fn lease_rules() {
        let (_dir, ledger) = ledger();
        let (a, b) = (pair("a", "s1"), pair("b", "s2"));
        let id = create(&ledger, None, None).unwrap().id;
        let claim = |who: &Actor, at: &str, takeover: bool| {
            let input = ClaimInput {
                lease_secs: Some(30),
                takeover,
                ..ClaimInput::default()
            };
            ledger.work_claim(who, id, &input, Some(at), false).unwrap()
        };
        let item = claim(&a, T0, false).unwrap();
        assert_eq!(
            (item.status.as_str(), item.claimed_at.as_deref()),
            ("claimed", Some(T0))
        );
        let held = Refusal::LeaseHeld {
            by: "a/s1".into(),
            until: "2026-11-03T00:00:30.000Z".into(),
        };
        assert_eq!(claim(&b, T0, false).unwrap_err(), held);
        assert_eq!(
            ledger
                .work_heartbeat(&b, id, Some(T0), false)
                .unwrap()
                .unwrap_err(),
            held
        );
        claim(&a, T0, false).unwrap();
        claim(&b, T1, false).unwrap();
        let item = claim(&a, T1, true).unwrap();
        assert_eq!(item.agent.as_deref(), Some("a"));
        assert_eq!(
            kinds(&ledger),
            [
                "lane.created",
                "lane.claimed",
                "lane.renewed",
                "lane.taken_over",
                "lane.taken_over"
            ]
        );
    }

    /// A repo is `owner/name`; a lane that holds a path from before the
    /// check is corrected once, then set once as any other (#417).
    #[test]
    fn repo_is_owner_name_and_a_path_is_corrected_once() {
        let (_dir, ledger) = ledger();
        let a = pair("a", "s");
        let with = |repo: &str| CreateInput {
            title: "t".into(),
            repo: Some(repo.into()),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        let Err(Refusal::InvalidInput(why)) = ledger
            .work_create(&a, &with("/Users/me/app"), None, false)
            .unwrap()
        else {
            panic!("a path was stored");
        };
        assert_eq!(why, "repo must be owner/name, got '/Users/me/app'");
        let id = ledger
            .work_create(&a, &with("o/r"), None, false)
            .unwrap()
            .unwrap()
            .id;
        ledger
            .conn()
            .execute(
                "UPDATE lanes SET repo_slug = '/Users/me/app' WHERE id = ?1",
                [id],
            )
            .unwrap();
        let set = |repo: &str| {
            let input = UpdateInput {
                repo: Some(repo.into()),
                ..UpdateInput::default()
            };
            ledger
                .work_update(&a, id, &input, None, None, false)
                .unwrap()
        };
        let Err(Refusal::InvalidInput(why)) = set("../app") else {
            panic!("a path replaced a path");
        };
        assert_eq!(why, "repo must be owner/name, got '../app'");
        assert_eq!(
            set("acme/app").unwrap().repo_slug.as_deref(),
            Some("acme/app")
        );
        let Err(Refusal::InvalidInput(why)) = set("acme/other") else {
            panic!("an owner/name repo changed");
        };
        assert_eq!(
            why,
            format!("work item {id} is in acme/app; its repo is set once")
        );
    }

    /// The update stamp and the owner check refuse and write nothing; a
    /// fresh stamp writes.
    #[test]
    fn update_rules() {
        let (_dir, ledger) = ledger();
        let (a, b) = (pair("a", "s1"), pair("b", "s2"));
        let item = create(&ledger, None, None).unwrap();
        ledger
            .work_claim(&a, item.id, &ClaimInput::default(), Some(T0), false)
            .unwrap()
            .unwrap();
        let update = |who: &Actor, status: &str, stamp: &str| {
            let input = UpdateInput {
                status: Some(status.into()),
                ..UpdateInput::default()
            };
            ledger
                .work_update(who, item.id, &input, Some(stamp), Some(T0), false)
                .unwrap()
        };
        assert!(matches!(
            update(&a, "active", T1),
            Err(Refusal::Conflict { .. })
        ));
        assert!(matches!(
            update(&b, "active", T0),
            Err(Refusal::LeaseHeld { .. })
        ));
        assert_eq!(kinds(&ledger).len(), 2);
        // No clock passed: the write reads it under its lock.
        let input = UpdateInput {
            status: Some("active".into()),
            ..UpdateInput::default()
        };
        let item = ledger
            .work_update(&a, item.id, &input, Some(T0), None, false)
            .unwrap()
            .unwrap();
        assert_eq!(item.status, "active");
        assert!(item.updated_at.as_str() > T1, "{}", item.updated_at);
    }

    #[test]
    fn a_done_passes_only_the_named_lease_of_a_merged_lane() {
        let (_dir, ledger) = ledger();
        let (a, sweep) = (pair("a", "s1"), pair("queue", "run"));
        let id = create(&ledger, None, None).unwrap().id;
        let claim = ClaimInput::default();
        ledger
            .work_claim(&a, id, &claim, None, false)
            .unwrap()
            .unwrap();
        let input = UpdateInput {
            pr_ref: Some("o/r#1".into()),
            ..UpdateInput::default()
        };
        let update = ledger.work_update(&a, id, &input, None, None, false);
        update.unwrap().unwrap();
        let done = |gone| {
            let input = HandoffInput {
                summary: "s".into(),
                status: Some("done".into()),
                ..HandoffInput::default()
            };
            ledger.work_done_merged(&sweep, id, &input, gone).unwrap()
        };
        let held = |r: Result<Handoff, Refusal>| matches!(r, Err(Refusal::LeaseHeld { .. }));
        assert!(held(done(Some("s1"))), "its PR is not merged");
        let merged = crate::checks::MergedInput {
            work: id,
            pr: "o/r#1".into(),
            merge_sha: "abcdef1".into(),
            head: "1234567".into(),
            merged_at: T1.into(),
            patch_id: None,
        };
        ledger.work_merged(&sweep, &merged).unwrap().unwrap();
        assert!(held(done(None)));
        assert!(held(done(Some("s0"))), "another session took the lane");
        let get = || ledger.work_get(id, T1).unwrap().unwrap();
        assert_eq!(get().session.as_deref(), Some("s1"));
        done(Some("s1")).unwrap();
        assert_eq!((get().status.as_str(), get().session), ("done", None));
    }

    /// Access: over a live lease, owner-ui may pause the lane and do
    /// nothing else, and no other pair may pause it.
    #[test]
    fn owner_pause_passes_a_live_lease() {
        let (_dir, ledger) = ledger();
        let (a, ui, b) = (pair("a", "s1"), pair(OWNER_UI, "ui:1"), pair("b", "s2"));
        let item = create(&ledger, None, None).unwrap();
        let item = ledger
            .work_claim(&a, item.id, &ClaimInput::default(), Some(T0), false)
            .unwrap()
            .unwrap();
        let pause = UpdateInput {
            status: Some("blocked".into()),
            blocker: Some(PAUSED_BY_OWNER.into()),
            ..UpdateInput::default()
        };
        let update = |who: &Actor, input: &UpdateInput| {
            let at = Some(item.updated_at.as_str());
            ledger.work_update(who, item.id, input, at, Some(T1), false)
        };
        let more = [
            UpdateInput {
                next_action: Some("x".into()),
                ..pause.clone()
            },
            UpdateInput {
                reason: Some("x".into()),
                ..pause.clone()
            },
            UpdateInput {
                blocker: Some("stuck".into()),
                ..pause.clone()
            },
            UpdateInput {
                status: Some("active".into()),
                ..UpdateInput::default()
            },
        ];
        for input in &more {
            let r = update(&ui, input).unwrap();
            assert!(matches!(r, Err(Refusal::LeaseHeld { .. })), "{input:?}");
        }
        let r = update(&b, &pause).unwrap();
        assert!(matches!(r, Err(Refusal::LeaseHeld { .. })));
        assert_eq!(kinds(&ledger).len(), 2);
        let paused = update(&ui, &pause).unwrap().unwrap();
        assert_eq!(
            (paused.status.as_str(), paused.blocker.as_deref()),
            ("blocked", Some(PAUSED_BY_OWNER))
        );
        // The lane's agent still holds it, and resumes it.
        assert_eq!(paused.session.as_deref(), Some("s1"));
    }

    /// A stack's layers share a lane at different positions; a taken slot,
    /// by create or by update, is a conflict.
    #[test]
    fn lane_slots_are_unique() {
        let (_dir, ledger) = ledger();
        let spec = Payload {
            parent_key: Some("Flexipie/harness#1".into()),
            title: Some("t".into()),
            body: Some("b".into()),
            ..Payload::default()
        };
        ledger
            .apply(
                &pair("a", "s"),
                None,
                T0,
                Mutation::Event {
                    kind: EventKind::SpecCreated,
                    lane_id: None,
                    spec_id: None,
                    payload: spec,
                },
            )
            .unwrap();
        create(&ledger, Some("L"), Some(1)).unwrap();
        let second = create(&ledger, Some("L"), Some(2)).unwrap();
        create(&ledger, Some("L"), None).unwrap();
        for refused in [
            create(&ledger, Some("L"), Some(2)),
            create(&ledger, Some("L"), None),
            ledger
                .work_update(
                    &pair("a", "s"),
                    second.id,
                    &UpdateInput {
                        lane_pos: Some(1),
                        ..UpdateInput::default()
                    },
                    None,
                    Some(T0),
                    false,
                )
                .unwrap(),
        ] {
            assert!(
                matches!(refused, Err(Refusal::Conflict { .. })),
                "{refused:?}"
            );
        }
    }

    /// A refused handoff writes nothing; a status moves by `transition_ok`
    /// and a terminal one clears the holder and its lease; ready is
    /// refused from a session that held the lane and leaves `updated_at`.
    #[test]
    fn handoff_and_ready_rules() {
        let (_dir, ledger) = ledger();
        let (a, owner) = (pair("a", "s1"), pair("o", "o1"));
        let id = create(&ledger, None, None).unwrap().id;
        ledger
            .work_claim(&a, id, &ClaimInput::default(), Some(T0), false)
            .unwrap()
            .unwrap();
        let handoff = |summary: String, status: &str| {
            let input = HandoffInput {
                summary,
                status: Some(status.into()),
                ..HandoffInput::default()
            };
            ledger
                .work_handoff(&a, id, &input, None, Some(T1), false)
                .unwrap()
        };
        for refused in [
            handoff("x".repeat(4001), "active"),
            handoff("s".into(), "queued"),
        ] {
            assert!(
                matches!(refused, Err(Refusal::InvalidInput(_))),
                "{refused:?}"
            );
        }
        assert_eq!(kinds(&ledger).len(), 2);
        // A needs-you handoff is not gated (ready and done: tests/handoff_gate.rs).
        // An older skill's `areas` is accepted and not stored.
        let input = json!({"summary": "s", "status": "blocked", "areas": ["core"]});
        let input: HandoffInput = serde_json::from_value(input).unwrap();
        let h = ledger
            .work_handoff(&a, id, &input, None, Some(T1), false)
            .unwrap()
            .unwrap();
        assert_eq!(h.id, 3);
        assert!(
            serde_json::to_value(&h.handoff)
                .unwrap()
                .get("areas")
                .is_none()
        );
        assert_eq!(ledger.work_get(id, T1).unwrap().unwrap().status, "blocked");
        assert!(matches!(
            ledger
                .work_ready(&a, id, Some(true), None, Some(T1), false)
                .unwrap(),
            Err(Refusal::InvalidInput(_))
        ));
        let before = ledger.work_get(id, T1).unwrap().unwrap().updated_at;
        let item = ledger
            .work_ready(&owner, id, Some(true), None, Some(T1), false)
            .unwrap()
            .unwrap();
        assert_eq!(item.updated_at, before);
    }

    /// The first claim stamps the newest pipeline and the route the lane's
    /// kind and flow pick, over any stamp the caller passed. A claim after
    /// an older binary's `lane.released` keeps it, no other kind may carry one, and a lane stamped
    /// with a pipeline this binary cannot load refuses claim, renewal and
    /// takeover and writes nothing.
    #[test]
    fn stamp_is_written_once_and_an_unknown_one_refuses() {
        let (_dir, ledger) = ledger();
        let (a, b) = (pair("a", "s1"), pair("b", "s2"));
        for kind in ["investigation", "code"] {
            let input = CreateInput {
                title: "t".into(),
                kind: kind.into(),
                pr_flow: "direct".into(),
                ..CreateInput::default()
            };
            ledger
                .work_create(&a, &input, Some(T0), false)
                .unwrap()
                .unwrap();
        }
        let claim = |who: &Actor, takeover: bool| {
            let input = ClaimInput {
                takeover,
                ..ClaimInput::default()
            };
            ledger.work_claim(who, 1, &input, Some(T0), false).unwrap()
        };
        // As a binary from before #635 wrote it.
        let release = |who: &Actor| {
            let mut p = Payload::default();
            put(&mut p.changed, "agent", &who.agent, Value::Null);
            put(&mut p.changed, "session", &who.session, Value::Null);
            put(&mut p.changed, "status", "claimed", "queued");
            let event = lane_event(EventKind::LaneReleased, 1, p);
            let done = ledger.apply(who, None, T0, event).unwrap();
            assert!(matches!(done, Applied::Committed(_)), "{done:?}");
        };
        let stamp = |id: i64| -> (String, String, String) {
            ledger
                .conn()
                .query_row(
                    "SELECT pipeline_id, pipeline_hash, route FROM lanes WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap()
        };
        let stamped = |id: i64| -> i64 {
            ledger
                .conn()
                .query_row(
                    "SELECT count(*) FROM events WHERE lane_id = ?1
                     AND json_extract(payload_json, '$.pipeline_hash') IS NOT NULL",
                    [id],
                    |r| r.get(0),
                )
                .unwrap()
        };
        let newest = crate::pipeline::current();
        let want = |route: &str| (newest.id.clone(), newest.hash.clone(), route.to_string());

        let item = claim(&a, false).unwrap();
        assert_eq!(
            (item.pipeline_id, item.pipeline_hash, item.route),
            (
                Some(newest.id.clone()),
                Some(newest.hash.clone()),
                Some("investigation".into())
            )
        );
        release(&a);
        claim(&a, false).unwrap();
        assert_eq!((stamp(1), stamped(1)), (want("investigation"), 1));

        // A forged stamp: replaced on a first claim, refused on any other kind.
        let mut held = Payload {
            lease_secs: Some(60),
            pipeline_hash: Some("forged".into()),
            ..Payload::default()
        };
        put(&mut held.changed, "agent", &None::<String>, "a");
        put(&mut held.changed, "session", &None::<String>, "s1");
        let forged = [
            Payload {
                pipeline_id: Some("v18".into()),
                ..Payload::default()
            },
            Payload {
                pipeline_hash: Some("forged".into()),
                ..Payload::default()
            },
            Payload {
                route: Some("direct".into()),
                ..Payload::default()
            },
        ];
        assert!(matches!(
            ledger
                .apply(&a, None, T0, lane_event(EventKind::LaneClaimed, 2, held))
                .unwrap(),
            Applied::Committed(_)
        ));
        assert_eq!(stamp(2), want("direct"));
        for p in forged {
            assert_eq!(
                ledger
                    .apply(&a, None, T0, lane_event(EventKind::LaneUpdated, 2, p))
                    .unwrap(),
                Applied::Refused(Refusal::InvalidInput(
                    "lane.updated carries no pipeline stamp".into()
                ))
            );
        }
        ledger.rebuild().unwrap();
        assert_eq!(
            (stamp(1), stamp(2)),
            (want("investigation"), want("direct"))
        );

        // A newer binary's stamp.
        ledger
            .conn()
            .execute("UPDATE lanes SET pipeline_id = 'v99' WHERE id = 1", [])
            .unwrap();
        let events = || kinds(&ledger).len();
        let before = events();
        let unknown = Err(Refusal::PipelineUnknown {
            pipeline_id: "v99".into(),
            pipeline_hash: newest.hash.clone(),
        });
        assert_eq!(claim(&a, false).map(|_| ()), unknown, "renew");
        assert_eq!(claim(&b, true).map(|_| ()), unknown, "takeover");
        release(&a);
        assert_eq!(claim(&b, false).map(|_| ()), unknown, "claim");
        assert_eq!(events(), before + 1);
    }

    /// A claim moves an unchecked lane's worktree and branch; once the
    /// harness has checked the lane, a claim keeps them, may set a branch
    /// the lane did not have, and changes neither once set.
    #[test]
    fn worktree_and_branch_freeze_after_a_harness_check() {
        let (_dir, ledger) = ledger();
        let claim = |wt: &str, branch: Option<&str>| {
            let input = ClaimInput {
                worktree_path: Some(wt.into()),
                branch: branch.map(String::from),
                ..ClaimInput::default()
            };
            let item = ledger.work_claim(&pair("a", "s1"), 1, &input, Some(T0), false);
            item.unwrap().map(|i| (i.worktree_path, i.branch))
        };
        let both = |wt: &str, branch: Option<&str>| Ok((Some(wt.into()), branch.map(String::from)));
        create(&ledger, None, None).unwrap();
        assert_eq!(claim("/old", None), both("/old", None));
        assert_eq!(claim("/wt", None), both("/wt", None));
        let run = crate::checks::RunInput {
            work: 1,
            check: "diff".into(),
            ..Default::default()
        };
        ledger.check_run(&pair("h", "s9"), &run).unwrap().unwrap();
        assert_eq!(claim("/wt", Some("b")), both("/wt", Some("b")));
        assert_eq!(claim("/wt/", Some("b")), both("/wt/", Some("b")));
        let frozen = |f: &str| {
            let why = format!("{f} is frozen: lane 1 has a harness check, so it cannot change");
            Err(Refusal::InvalidInput(why))
        };
        assert_eq!(claim("/x", Some("b")), frozen("worktree_path"));
        assert_eq!(claim("/wt", Some("c")), frozen("branch"));
        assert_eq!(claim("/wt", Some("b/")), frozen("branch"));
    }

    /// A relative worktree is refused and writes nothing; an absolute one
    /// is claimed.
    #[test]
    fn a_relative_worktree_is_refused() {
        let (_dir, ledger) = ledger();
        create(&ledger, None, None).unwrap();
        let claim = |wt: &str| {
            let input = ClaimInput {
                worktree_path: Some(wt.into()),
                ..ClaimInput::default()
            };
            ledger.work_claim(&pair("a", "s1"), 1, &input, Some(T0), false)
        };
        let events = || -> i64 {
            let sql = "SELECT count(*) FROM events";
            ledger.conn().query_row(sql, [], |r| r.get(0)).unwrap()
        };
        let before = events();
        let why = "worktree must be an absolute path, got 'rel/dir'";
        let refused = claim("rel/dir").unwrap().map(|_| ());
        assert_eq!(refused, Err(Refusal::InvalidInput(why.into())));
        assert_eq!(events(), before);
        let item = ledger.work_get(1, T0).unwrap().unwrap();
        assert_eq!((item.session, item.worktree_path), (None, None));
        let item = claim("/abs/wt").unwrap().unwrap();
        assert_eq!(item.worktree_path.as_deref(), Some("/abs/wt"));
    }

    #[test]
    fn a_slot_run_is_recorded_beside_the_lanes_state() {
        let (_dir, ledger) = ledger();
        create(&ledger, None, None).unwrap();
        let (a, b) = (pair("a", "s1"), pair("b", "s2"));
        let claimed = ledger.work_claim(&a, 1, &ClaimInput::default(), None, false);
        let before = claimed.unwrap().unwrap().updated_at;
        let fact = || crate::engine::newest_fact_event(ledger.conn(), 1).unwrap();
        let anchor = fact();
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(ledger.slot_ran(&b, 1, 10, 20).unwrap().is_err());
        assert_eq!(ledger.newest_event().unwrap(), anchor.unwrap());
        ledger.slot_ran(&a, 1, 10, 20).unwrap().unwrap();
        assert!(ledger.newest_event().unwrap() > anchor.unwrap());
        assert_eq!(fact(), anchor);
        let updated_at = || ledger.work_get(1, T0).unwrap().unwrap().updated_at;
        assert_eq!(updated_at(), before);
        ledger.rebuild().unwrap();
        assert_eq!(updated_at(), before);
        let cancelled = ledger.work_cancel(&a, 1, None, Some(&before), None, false);
        cancelled.unwrap().unwrap();
        assert!(ledger.slot_ran(&a, 1, 10, 20).unwrap().is_err());
    }
}
