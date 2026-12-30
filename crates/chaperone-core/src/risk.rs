//! The risk tier of a lane's diff (#275), as `check run diff` stores it,
//! and what an orchestrator or a fresh agent may do on the lane at it.
//! Who acts is as declared, like the session rules: a guard for honest agents.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::checks::{Recorded, pipeline_of, recorded};
use crate::full_send::{Waived, settles};
use crate::ledger::{
    Actor, Checked, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal, exists, has_held,
    held_by,
};
use crate::merge::short;
use crate::orchestrators::OVERRULE_OF;
use crate::pipeline::{Pipeline, sha_prefix_eq};
use crate::standing::Standing;
use crate::work::IS_HANDOFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    /// Only as `[risk] orchestrator`: the owner merges every tier.
    None,
    Low,
    Medium,
    High,
}

impl Tier {
    pub fn name(self) -> &'static str {
        match self {
            Tier::None => "none",
            Tier::Low => "low",
            Tier::Medium => "medium",
            Tier::High => "high",
        }
    }
}

/// The `risk` of a `diff` event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Risk {
    pub tier: Tier,
    /// The path and rule that decided it, on one line.
    pub why: String,
    /// The highest tier an orchestrator acts on: `[risk] orchestrator`.
    pub orchestrator: Tier,
    /// None where the base profile gives no standing approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<Standing>,
}

/// Who merges a lane: `owner` or `orchestrator`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Merges {
    pub by: String,
    pub why: String,
}

impl Merges {
    pub fn said(&self) -> String {
        let who = match self.by.as_str() {
            "orchestrator" => "an orchestrator may merge",
            _ => "you merge",
        };
        format!("{who}: {}", self.why)
    }
}

const OWNER_ONLY: &str = "the repo's profile leaves every merge to the owner";

impl Risk {
    pub fn merges(&self) -> Merges {
        let tier = self.tier.name();
        let (by, why) = if self.orchestrator == Tier::None {
            ("owner", OWNER_ONLY.into())
        } else if self.tier > self.orchestrator {
            ("owner", format!("{tier} risk ({})", self.why))
        } else {
            ("orchestrator", format!("{tier} risk ({})", self.why))
        };
        let by = by.into();
        Merges { by, why }
    }
}

/// Whether the actor is the orchestrator: declared by `by`, or by its agent
/// name whatever `by` says.
pub fn orchestrates(actor: &Actor, by: Option<&str>) -> bool {
    by == Some("orchestrator") || actor.agent.as_deref() == Some("orchestrator")
}

const APPROVAL_OF: &str = "lane_id = ?1 AND kind = 'merge.approved'
    AND lower(payload_json->>'$.pr') = lower(?2) AND length(?3) >= 7
    AND substr(payload_json->>'$.head_sha', 1, length(?3)) = ?3";

/// When the owner said yes: a carried approval counts from the one it came from.
const YES: &str = "coalesce(payload_json->>'$.from.event', id)";

/// The owner's approval that an approval of a later commit was carried from: only the base was
/// merged since.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CarriedFrom {
    pub event: i64,
    pub head_sha: String,
    /// The commit's tier when the owner approved it.
    pub tier: Tier,
}

pub(crate) fn risk_in(conn: &Connection, work: i64, head: &str) -> Result<Risk, LedgerError> {
    let stored: Option<Option<String>> = conn
        .query_row(
            "SELECT json_extract(payload_json, '$.risk') FROM events
                  WHERE lane_id = ?1 AND kind = 'check.finished'
                    AND json_extract(payload_json, '$.check') = 'diff'
                    AND json_extract(payload_json, '$.producer.kind') = 'harness'
                    AND substr(json_extract(payload_json, '$.head_sha'), 1, length(?2)) = ?2
                  ORDER BY id DESC LIMIT 1",
            params![work, head],
            |r| r.get(0),
        )
        .optional()?;
    let risk = stored.flatten().and_then(|r| serde_json::from_str(&r).ok());
    Ok(risk.unwrap_or_else(|| Risk {
        tier: Tier::Medium,
        why: format!("no tier measured: run `chaperone check run diff --work {work}`"),
        orchestrator: Tier::Low,
        standing: None,
    }))
}

impl Ledger {
    /// Whether the actor is the owner, who has never held lane `work`: read
    /// as declared, as sessions are.
    pub fn is_owner(&self, actor: &Actor, work: i64) -> Result<bool, LedgerError> {
        Ok(actor.agent.as_deref() == Some("owner") && !held_by(self.conn(), work, actor)?)
    }

    /// The risk of lane `work`'s newest harness diff on `head` (a sha or a
    /// prefix; empty, on any commit). With none, or one from before the
    /// tier, medium, and only low is the orchestrator's.
    pub fn risk(&self, work: i64, head: &str) -> Result<Risk, LedgerError> {
        risk_in(self.conn(), work, head)
    }

    /// Why the actor, acting as `by`, may not do `what` on lane `work` at
    /// `head`: it is the orchestrator, and the tier is above its limit.
    pub fn risk_refusal(
        &self,
        actor: &Actor,
        by: Option<&str>,
        work: i64,
        head: &str,
        what: &str,
    ) -> Result<Option<String>, LedgerError> {
        if !orchestrates(actor, by) {
            return Ok(None);
        }
        let risk = self.risk(work, head)?;
        Ok((risk.tier > risk.orchestrator).then(|| refusal(work, &risk, what)))
    }

    /// The owner's approval of that commit, full send or the repo's standing approval lifts it.
    pub(crate) fn merge_refusal(
        &self,
        actor: &Actor,
        by: Option<&str>,
        (work, pr): (i64, &str),
        handed: &str,
        oid: &str,
    ) -> Result<Option<String>, LedgerError> {
        let Some(why) = self.risk_refusal(actor, by, work, handed, "merges it")? else {
            return Ok(None);
        };
        if self.risk(work, handed)?.orchestrator == Tier::None {
            return Ok(Some(format!("{why}, with `chaperone merge --work {work}`")));
        }
        if self.merge_approved(work, pr, oid)? || self.full_send(work)?.is_some() {
            return Ok(None);
        }
        let gap = match self.standing(work, pr, handed)? {
            Some(Ok(())) => return Ok(None),
            Some(Err(gap)) => format!(". The standing approval does not cover it: {gap}"),
            None => String::new(),
        };
        Ok(Some(format!(
            "{why}, or approves {} for you: `chaperone approve --work {work} --head {oid}`, \
             which you run with `--said \"<their words>\"` once they said yes in this chat{gap}",
            short(oid)
        )))
    }

    /// Whether it is above the tier with no yes of the owner's: an orchestrator that
    /// [`Ledger::merge_refusal`] let through merges it under the standing approval.
    pub(crate) fn without_yes(
        &self,
        (work, pr): (i64, &str),
        handed: &str,
        oid: &str,
    ) -> Result<bool, LedgerError> {
        let risk = self.risk(work, handed)?;
        let above = risk.tier > risk.orchestrator;
        Ok(above && self.full_send(work)?.is_none() && !self.merge_approved(work, pr, oid)?)
    }

    pub fn merge_approved(&self, work: i64, pr: &str, head: &str) -> Result<bool, LedgerError> {
        Ok(self.approval(work, pr, head)?.is_some())
    }

    /// When it was recorded, and what it was carried from.
    /// None once a choice was overruled after the owner's yes. A carried one holds up to the tier
    /// the owner approved.
    pub fn approval(
        &self,
        work: i64,
        pr: &str,
        head: &str,
    ) -> Result<Option<(String, Option<CarriedFrom>)>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT at, payload_json->>'$.from' FROM events
              WHERE {APPROVAL_OF} AND {YES} > ?4 ORDER BY id DESC"
        ))?;
        let overruled = self.newest_overrule(work)?.unwrap_or_default();
        let rows = stmt.query_map(params![work, pr, head, overruled], |r| {
            Ok((r.get(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        let tier = self.risk(work, head)?.tier;
        for row in rows {
            let (at, from) = row?;
            let Some(from) = from else {
                return Ok(Some((at, None)));
            };
            let from: CarriedFrom = serde_json::from_str(&from).map_err(std::io::Error::other)?;
            if tier <= from.tier {
                return Ok(Some((at, Some(from))));
            }
        }
        Ok(None)
    }

    /// The owner's approvals of earlier commits of `pr` that `head` may take over when only the
    /// base was merged since, newest first: none when `head` has one. Not one measured against
    /// another branch than the default one, whose commits the owner was not shown.
    pub fn approvals_to_carry(
        &self,
        work: i64,
        pr: &str,
        head: &str,
    ) -> Result<Vec<CarriedFrom>, LedgerError> {
        if self.merge_approved(work, pr, head)? {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn().prepare(
            "SELECT id, payload_json->>'$.head_sha',
                    (SELECT CASE WHEN d.payload_json->>'$.base' LIKE 'refs/%' THEN NULL
                              ELSE d.payload_json->>'$.risk.tier' END FROM events d
                      WHERE d.lane_id = ?1 AND d.kind = 'check.finished' AND d.id < e.id
                        AND d.payload_json->>'$.check' = 'diff'
                        AND d.payload_json->>'$.producer.kind' = 'harness'
                        AND d.payload_json->>'$.head_sha' = e.payload_json->>'$.head_sha'
                      ORDER BY d.id DESC LIMIT 1)
               FROM events e
              WHERE lane_id = ?1 AND kind = 'merge.approved' AND actor_agent = 'owner'
                AND lower(payload_json->>'$.pr') = lower(?2)
                AND payload_json->>'$.from' IS NULL AND id > ?3
              ORDER BY id DESC",
        )?;
        let overruled = self.newest_overrule(work)?.unwrap_or_default();
        let rows = stmt.query_map(params![work, pr, overruled], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?))
        })?;
        let now = self.risk(work, head)?.tier;
        let mut found = Vec::new();
        for row in rows {
            let (event, head_sha, tier) = row?;
            let tier = tier.and_then(|t| serde_json::from_value(json!(t)).ok());
            if let Some(tier) = tier.filter(|tier| now <= *tier) {
                found.push(CarriedFrom {
                    event,
                    head_sha,
                    tier,
                });
            }
        }
        Ok(found)
    }

    /// The caller has checked that only the base was merged from `from` to `head`.
    pub fn carry_approval(
        &self,
        actor: &Actor,
        (work, pr): (i64, &str),
        head: &str,
        from: &CarriedFrom,
    ) -> Checked<Recorded> {
        let rest = [("pr".to_string(), json!(pr)), ("from".into(), json!(from))];
        let approval = Mutation::Event {
            kind: EventKind::MergeApproved,
            lane_id: Some(work),
            spec_id: None,
            payload: Payload {
                head_sha: Some(head.into()),
                rest: rest.into_iter().collect(),
                ..Payload::default()
            },
        };
        let applied = self.apply(actor, None, &self.now()?, approval)?;
        Ok(recorded(applied, Some(work)))
    }

    /// A choice on the lane was overruled, and the lane has not handed off since it read that, nor
    /// the owner approved `head` since. An approval carried to `head` is none: they did not see it.
    pub fn overrule_holds(
        &self,
        work: i64,
        pr: Option<&str>,
        head: &str,
    ) -> Result<bool, LedgerError> {
        let sql = format!(
            "SELECT 1 FROM (SELECT id AS asked FROM events WHERE {OVERRULE_OF})
             WHERE asked > coalesce((SELECT max(id) FROM events
                      WHERE {APPROVAL_OF} AND payload_json->>'$.from' IS NULL), 0)
               AND NOT EXISTS (SELECT 1 FROM events
                 WHERE idempotency_key = 'attention:' || ?1 || ':read:' || asked
                   AND id < (SELECT max(id) FROM events WHERE lane_id = ?1 AND {IS_HANDOFF}))"
        );
        exists(self.conn(), &sql, params![work, pr, head])
    }

    pub fn who_merges(
        &self,
        work: i64,
        pr: Option<&str>,
        head: &str,
    ) -> Result<Merges, LedgerError> {
        let risk = self.risk(work, head)?;
        let approved = match pr {
            Some(pr) if risk.orchestrator != Tier::None => self.approval(work, pr, head)?,
            _ => None,
        };
        let mut merges = match approved {
            Some((_, from)) => {
                let said = match &from {
                    Some(from) => {
                        format!("{}; only the base was merged since", short(&from.head_sha))
                    }
                    None => short(head).into(),
                };
                Merges {
                    by: "orchestrator".into(),
                    why: format!("{} risk, and the owner approved {said}", risk.tier.name()),
                }
            }
            None => {
                let mut merges = risk.merges();
                match self.standing(work, pr.unwrap_or_default(), head)? {
                    Some(Ok(())) => {
                        merges.by = "orchestrator".into();
                        merges.why += "; the repo's standing approval covers it";
                    }
                    Some(Err(gap)) => {
                        merges.why += &format!("; the standing approval does not cover it: {gap}");
                    }
                    None => {}
                }
                merges
            }
        };
        if let Some(on) = self.full_send(work)? {
            if risk.orchestrator != Tier::None {
                merges.by = "orchestrator".into();
            }
            merges.why += &format!("; {}", on.said());
        }
        Ok(merges)
    }

    /// The caller has checked that the owner asks.
    pub fn merge_approve(&self, work: i64, head: Option<&str>) -> Checked<Recorded> {
        let invalid = |m: String| Ok(Err(Refusal::InvalidInput(m)));
        let item = match self.work_get(work, &self.now()?)? {
            Ok(item) => item,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let page = self.lane_page(work)?;
        let handed = page.gates.and_then(|g| g.head).unwrap_or_default();
        let Some(pr) = item.pr_ref.filter(|_| !handed.is_empty()) else {
            return invalid(format!(
                "work item {work} has no PR and commit handed off to approve: `chaperone lane \
                 {work}` says where it is"
            ));
        };
        if page.merged.is_some() {
            return invalid(format!("{pr} is merged already"));
        }
        let head = head.unwrap_or(&handed);
        if !sha_prefix_eq(head, &handed, 7..=40, true) {
            return invalid(format!(
                "the lane handed off {handed}, not {head}: `chaperone approve --work {work} \
                 --head {handed}`"
            ));
        }
        let full = if head.len() > handed.len() {
            head
        } else {
            &handed
        };
        if full.len() != 40 {
            return invalid(format!(
                "the lane handed off {handed}, a short sha: `chaperone approve --work {work} \
                 --head <the PR head's full sha>`"
            ));
        }
        if self.risk(work, full)?.orchestrator == Tier::None {
            return invalid(format!(
                "{OWNER_ONLY}, so an approval does nothing: `chaperone merge --work {work}`, \
                 with `--said \"<their words>\"` once they said yes in this chat"
            ));
        }
        let owner = Actor {
            agent: Some("owner".into()),
            session: Some("cli".into()),
        };
        let approval = Mutation::Event {
            kind: EventKind::MergeApproved,
            lane_id: Some(work),
            spec_id: None,
            payload: Payload {
                head_sha: Some(full.into()),
                rest: [("pr".to_string(), json!(pr))].into_iter().collect(),
                ..Payload::default()
            },
        };
        let mut key = format!("approved:{work}:{}:{full}", pr.to_lowercase());
        // After an overruled choice the owner can approve the same commit again (#590).
        if let Some(id) = self.newest_overrule(work)? {
            key += &format!(":{id}");
        }
        let plan = |_: &rusqlite::Connection, _: &str| Ok(Ok(approval));
        let (applied, _) =
            self.apply_planned(&owner, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, Some(work)))
    }

    /// Whether a high-risk finding of lane `work` goes to its orchestrator, as its questions do, and
    /// not where every merge is the owner's, as nothing there tells which finding is about money.
    pub fn waives_high(&self, work: i64, risk: &Risk) -> Result<bool, LedgerError> {
        let sql = format!("SELECT 1 WHERE {}", settles("?1"));
        Ok(risk.orchestrator != Tier::None && exists(self.conn(), &sql, [work])?)
    }

    /// Why the actor may not waive a finding of lane `work`: on a high one,
    /// anyone but the lane, whose deferral has its own rules, and the orchestrator while full send
    /// is on, needs to declare itself the owner. Below it a risk is the orchestrator's too, and no other session's,
    /// on a pipeline that settles risks (#706). An `owner:` finding is the
    /// owner's to waive at any risk: no revert undoes it.
    pub fn finding_waive_refusal(
        &self,
        actor: &Actor,
        by: Option<&str>,
        work: i64,
        (event, key): (i64, &str),
    ) -> Result<Option<String>, LedgerError> {
        let what = Waived::Finding(event, key);
        if let Some(why) = self.taken_back_refusal(actor, by, work, what)? {
            return Ok(Some(why));
        }
        let cut = exists(
            self.conn(),
            "SELECT 1 FROM findings WHERE check_event_id = ?1 AND finding_key = ?2
               AND title LIKE 'cut:%'",
            params![event, key],
        )?;
        if cut && orchestrates(actor, by) && self.size_reason(work)? {
            return Ok(None);
        }
        let one_way = exists(
            self.conn(),
            "SELECT 1 FROM findings WHERE check_event_id = ?1 AND finding_key = ?2
               AND title LIKE 'owner:%'",
            params![event, key],
        )?;
        let risk = self.risk(work, "")?;
        let owner = by == Some("owner") && !orchestrates(actor, by);
        let session = actor.session.as_deref().unwrap_or_default();
        if owner || has_held(self.conn(), work, session)? {
            return Ok(None);
        }
        if risk.tier < Tier::High && !one_way {
            let mut found = self.lane_findings(work)?.into_iter();
            let risky = found
                .any(|f| f.check_event_id == event && f.finding_key == key && f.risk())
                && pipeline_of(self.conn(), work)?.is_some_and(Pipeline::settles_risks);
            return Ok((risky && !orchestrates(actor, by)).then(|| {
                format!(
                    "finding {event}/{key} is a risk: only the owner waives it, with --by owner, \
                     or the orchestrator, with --by orchestrator"
                )
            }));
        }
        if one_way {
            return Ok(Some(format!(
                "finding {event}/{key} is an `owner:` one: only the owner waives it, with --by owner"
            )));
        }
        if self.waives_high(work, &risk)? && self.full_send_lets(actor, work, what)?.is_some() {
            return Ok(None);
        }
        let what = "waives its findings, with --by owner";
        Ok(Some(refusal(work, &risk, what)))
    }

    /// An orchestrator may accept that size at any tier (#525): it lets no
    /// weaker check through.
    pub fn size_reason(&self, work: i64) -> Result<bool, LedgerError> {
        exists(
            self.conn(),
            "SELECT 1 FROM events e WHERE lane_id = ?1 AND kind = 'check.finished'
               AND payload_json->>'$.check' = 'size_waiver'
               AND payload_json->>'$.reason' IS NULL AND payload_json->>'$.lines' IS NULL
               AND NOT EXISTS (SELECT 1 FROM events WHERE lane_id = ?1 AND id > e.id
                 AND kind = 'check.finished' AND payload_json->>'$.check' = 'size_waiver'
                 AND payload_json->>'$.reason' = 'overturned')",
            params![work],
        )
    }

    pub fn size_accepted(&self, work: i64) -> Result<Vec<(String, String, String)>, LedgerError> {
        let mut stmt = self.conn().prepare(
            "SELECT coalesce(e.actor_agent, 'unknown'),
                    coalesce(f.title, 'size of ' || (e.payload_json->>'$.lines') || ' lines'),
                    coalesce(e.payload_json->>'$.reason', e.payload_json->>'$.note', '')
               FROM events e LEFT JOIN findings f ON f.event_id = e.id
                AND f.status = 'waived' AND f.title LIKE 'cut:%'
              WHERE e.lane_id = ?1 AND coalesce(e.actor_agent, '') NOT IN ('owner', 'owner-ui')
                AND (e.kind = 'finding.updated' AND f.id IS NOT NULL
                  OR e.kind = 'check.finished' AND e.payload_json->>'$.lines' IS NOT NULL
                    AND e.id = (SELECT max(id) FROM events WHERE lane_id = ?1
                      AND kind = 'check.finished' AND payload_json->>'$.check' = 'size_waiver'))
              ORDER BY e.id",
        )?;
        let rows = stmt.query_map([work], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn refusal(work: i64, risk: &Risk, what: &str) -> String {
    if risk.orchestrator == Tier::None {
        return format!("lane {work}: {OWNER_ONLY}: only the owner {what}");
    }
    let (tier, why) = (risk.tier.name(), &risk.why);
    format!("lane {work} is {tier} risk ({why}): only the owner {what}")
}
