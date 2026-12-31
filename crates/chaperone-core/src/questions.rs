//! A lane's questions (#485): each `asked` on an open lane, its one answer,
//! and the `read` a lane's hook records when the answer reaches the lane.
//! Also a repo's (#879), which its orchestrator asks and which is on no lane.

use std::sync::LazyLock;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::checks::{Recorded, check_event, invalid, one_line, recorded};
use crate::decide::not_known;
use crate::full_send::{orchestrated, settles};
use crate::ledger::{
    Actor, Applied, Checked, EventKind, Ledger, LedgerError, Mutation, Payload, Refusal, exists,
    has_held,
};
use crate::orchestrators::holds;
use crate::risk::orchestrates;
use crate::work::OWNER_UI;

/// The first answer to question `q.id`; the ones after it never count.
const ANSWER: &str = "(SELECT min(id) FROM events WHERE lane_id IS q.lane_id AND id > q.id
    AND kind = 'attention.recorded' AND json_extract(payload_json, '$.type') = 'answered'
    AND json_extract(payload_json, '$.answers') = q.id)";
/// What a lane asks about its review is never the owner's (#882). Its product or scope question, and
/// with full send on any but a one-way one, goes to a running orchestrator. One that asks for a yes
/// to a command (#632) is the owner's.
static OWNERS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "(json_extract(q.payload_json, '$.reason') IS 'question.one_way'
    OR json_extract(q.payload_json, '$.act') IS NOT NULL
    OR EXISTS (SELECT 1 FROM events WHERE idempotency_key = 'decided:question:' || q.id)
    OR (json_extract(q.payload_json, '$.by') = 'owner' AND NOT (
      (json_extract(q.payload_json, '$.reason') = 'question.verdict_no'
        OR json_extract(q.payload_json, '$.reason') IN ('question.product', 'question.scope') AND {}
        OR {})
      AND EXISTS (SELECT 1 FROM events WHERE lane_id = q.lane_id AND actor_session = q.actor_session
        AND kind IN ('lane.claimed', 'lane.taken_over')))))",
        orchestrated("q.lane_id"),
        settles("q.lane_id")
    )
});
/// `q` is a question, or a handoff that lists some. A reopened lane keeps its old ones closed, and so
/// does a repo that was switched off.
pub(crate) const CLOSED: &str = "(EXISTS (SELECT 1 FROM lanes WHERE id = q.lane_id
      AND status IN ('done', 'cancelled'))
    OR EXISTS (SELECT 1 FROM events WHERE lane_id = q.lane_id AND id > q.id
      AND kind = 'lane.reopened')
    OR q.lane_id IS NULL AND EXISTS (SELECT 1 FROM events WHERE lane_id IS NULL AND id > q.id
      AND kind = 'orchestrator.switched' AND NOT json_extract(payload_json, '$.on')
      AND json_extract(payload_json, '$.repo') = json_extract(q.payload_json, '$.repo')
        COLLATE NOCASE))";
pub(crate) const ASKED: &str =
    "q.kind = 'attention.recorded' AND json_extract(q.payload_json, '$.type') = 'asked'";

/// How the key of each question of a repo starts, and of no other event.
pub(crate) const OF_REPO: &str = "repo_asked:";
const REPO_ASKED: &str = "q.idempotency_key >= 'repo_asked:' AND q.idempotency_key < 'repo_asked;'";

/// Why the yes to a repo's question `q` is no longer to be used, NULL while it is. A question is shown
/// exactly as long.
const OVER: &str = "CASE
    WHEN EXISTS (SELECT 1 FROM events WHERE idempotency_key = 'repo_read:' || q.id)
      THEN 'was already used'
    WHEN EXISTS (SELECT 1 FROM events WHERE idempotency_key = 'decided:answered:' || q.id)
      THEN 'was put aside with `chaperone decide`' END";

/// What an orchestrator told a lane by itself (`decide --tell`, #882): read as an answer is, with no
/// question before it.
pub(crate) const TOLD: &str =
    "q.kind = 'attention.recorded' AND json_extract(q.payload_json, '$.type') = 'told'";

/// What an orchestrator says of its answer or `--tell`.
#[derive(Clone, Copy, Debug)]
pub enum Builds<'a> {
    /// It changes what gets built, for this reason: the owner can overrule it.
    Other(&'a str),
    Nothing,
}

/// Only `hook prompt` writes a `body`, so a lane's own record has none.
const TYPED: &str = "kind = 'attention.recorded'
    AND json_extract(payload_json, '$.type') = 'prompted'
    AND json_extract(payload_json, '$.by') = 'owner'
    AND json_extract(payload_json, '$.body') IS NOT NULL";

#[derive(Clone, Debug, Serialize)]
pub struct Question {
    pub id: i64,
    /// None for a repo's question.
    pub work_id: Option<i64>,
    pub key: Option<String>,
    pub repo: Option<String>,
    /// Who it goes to: `owner` or `orchestrator`.
    pub to: String,
    /// Why one of the orchestrator's is shown as the owner's ([`Ledger::shown_to`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nobody: Option<&'static str>,
    pub question: String,
    pub reason: Option<String>,
    pub recommendation: Option<String>,
    /// What the asker checked before it asked (#755).
    pub checked: Option<String>,
    pub options: Vec<String>,
    /// Why it comes up.
    pub why_asked: String,
    /// One for each of `options`.
    pub outcomes: Vec<Outcome>,
    pub blocks: Option<String>,
    pub link: Option<String>,
    /// What a yes lets the lane run, in chaperone's words (#632).
    pub act: Option<String>,
    /// Nobody asked: an orchestrator's `--tell`, its `question` what that is about.
    #[serde(skip)]
    pub told: bool,
    /// Why the yes to a repo's question is no longer to be used.
    #[serde(skip)]
    pub over: Option<String>,
    #[serde(skip)]
    asker: Actor,
    pub asked_at: String,
    pub answer: Option<Answer>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Outcome {
    pub option: String,
    pub leads_to: String,
    /// None when the asker marked no option.
    pub advised: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Answer {
    #[serde(skip)]
    pub(crate) id: i64,
    pub text: String,
    pub by: String,
    pub at: String,
    /// The owner gave it themselves (#632).
    #[serde(skip)]
    pub owners: bool,
    /// `chaperone answer` wrote it and the lane has not read it. An answer
    /// `attention record` wrote is one its caller already gave the lane.
    pub unread: bool,
}

impl Question {
    /// What the lane is told, in its prompt and by its hooks.
    pub fn told(&self, answer: &Answer) -> String {
        let (what, about) = match self.told {
            true => ("told", "It is about"),
            false => ("answer", "The question was"),
        };
        format!(
            "Chaperone ({what} {}), from the {}: {} {about}: {}",
            self.id, answer.by, answer.text, self.question
        )
    }
}

impl Ledger {
    /// The questions of every open lane, and what its orchestrator told it, oldest first, then each
    /// repo's until its command ran or its orchestrator decided; with `lane`, only of
    /// that work item, unless the session lost it to another, and of the
    /// lanes that agent and session hold.
    pub fn questions(&self, lane: Option<(i64, &Actor)>) -> Result<Vec<Question>, LedgerError> {
        let actor = lane.map(|(_, a)| a);
        let of_lanes = format!(
            "FROM lanes l JOIN events q ON q.lane_id = l.id AND ({ASKED} OR {TOLD})
             LEFT JOIN events a ON a.id = CASE WHEN {TOLD} THEN q.id ELSE {ANSWER} END
             WHERE NOT {CLOSED}
               AND (?1 IS NULL OR (l.agent = ?2 AND l.session = ?3)
                 OR (l.id = ?1 AND (l.session IS NULL OR NOT EXISTS (SELECT 1 FROM events
                   WHERE lane_id = l.id AND kind IN ('lane.claimed', 'lane.taken_over')
                     AND actor_session = ?3))))
             ORDER BY q.id"
        );
        let of = params![
            lane.map(|(id, _)| id),
            actor.and_then(|a| a.agent.as_deref()),
            actor.and_then(|a| a.session.as_deref())
        ];
        let mut out = self.questions_from(&of_lanes, of)?;
        if lane.is_none() {
            out.extend(self.repo_questions(&format!("{OVER} IS NULL"), params![])?);
        }
        Ok(out)
    }

    /// The questions nobody has answered, of lane `work` or of all.
    pub fn open_questions(&self, work: Option<i64>) -> Result<Vec<Question>, LedgerError> {
        let nobody = Actor::default();
        let mut open = self.questions(work.map(|id| (id, &nobody)))?;
        open.retain(|q| !q.told && q.answer.is_none());
        open.iter_mut().try_for_each(|q| self.shown_to(q))?;
        Ok(open)
    }

    /// Every reader lists by `to` what needs the owner, so an open question of the orchestrator's is
    /// theirs while none is on. Who may answer stays as it is.
    pub fn shown_to(&self, q: &mut Question) -> Result<(), LedgerError> {
        if q.to == "orchestrator"
            && q.answer.is_none()
            && let Some(work) = q.work_id
            && !self.orchestrator_on(work)?
        {
            q.nobody =
                Some("no orchestrator runs for its repo: the lane waits for one, or for you");
            q.to = "owner".into();
        }
        Ok(())
    }

    fn repo_questions(
        &self,
        which: &str,
        of: impl rusqlite::Params,
    ) -> Result<Vec<Question>, LedgerError> {
        let of_repos = format!(
            "FROM events q LEFT JOIN lanes l ON l.id = q.lane_id
             LEFT JOIN events a ON a.idempotency_key >= 'attention:answer:' || q.id || ':'
               AND a.idempotency_key < 'attention:answer:' || q.id || ';'
             WHERE {REPO_ASKED} AND {which} AND NOT {CLOSED} ORDER BY +q.id"
        );
        self.questions_from(&of_repos, of)
    }

    fn questions_from(
        &self,
        from: &str,
        of: impl rusqlite::Params,
    ) -> Result<Vec<Question>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT q.id, l.id, l.source_id,
                    coalesce(l.repo_slug, json_extract(q.payload_json, '$.repo')), q.at,
                    q.payload_json, a.at, a.payload_json,
                    EXISTS (SELECT 1 FROM events WHERE lane_id = q.lane_id AND id > a.id
                      AND kind = 'attention.recorded'
                      AND json_extract(payload_json, '$.type') = 'read'
                      AND json_extract(payload_json, '$.answers') = q.id), {}, a.id,
                    q.actor_agent, q.actor_session, {OVER}
             {from}",
            *OWNERS
        ))?;
        let mut rows = stmt.query(of)?;
        let text = |v: &Value, k: &str| v[k].as_str().map(String::from);
        let json = |s: &str| serde_json::from_str::<Value>(s).map_err(std::io::Error::other);
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let asked = json(&r.get::<_, String>(5)?)?;
            let answer = match r.get::<_, Option<String>>(7)? {
                Some(a) => {
                    let a = json(&a)?;
                    Some(Answer {
                        id: r.get(10)?,
                        text: text(&a, "note").unwrap_or_default(),
                        by: text(&a, "by").unwrap_or_default(),
                        at: r.get(6)?,
                        owners: a["by"] == "owner" && !(a["from"].is_null() && a["said"].is_null()),
                        unread: r.get::<_, Option<i64>>(1)?.is_none()
                            || a["to_lane"] == true && !r.get::<_, bool>(8)?,
                    })
                }
                None => None,
            };
            let told = asked["type"] == "told";
            let says = if told { "about" } else { "note" };
            let options = asked["options"].as_array().into_iter().flatten();
            let options: Vec<String> = options
                .filter_map(|o| o.as_str().map(String::from))
                .collect();
            let not_said = |what: &str| not_known(&format!("the question does not say {what}"));
            let outcomes = options.iter().enumerate().map(|(i, option)| Outcome {
                option: option.clone(),
                leads_to: match asked["leads_to"][i].as_str() {
                    Some(text) => text.into(),
                    None => not_said("what this leads to"),
                },
                advised: asked["advised"].as_u64().map(|n| n == i as u64 + 1),
            });
            out.push(Question {
                id: r.get(0)?,
                work_id: r.get(1)?,
                key: r.get(2)?,
                repo: r.get(3)?,
                to: if r.get(9)? { "owner" } else { "orchestrator" }.into(),
                nobody: None,
                told,
                over: r.get(13)?,
                question: text(&asked, says)
                    .or_else(|| text(&asked, "reason"))
                    .unwrap_or_default(),
                reason: text(&asked, "reason"),
                recommendation: text(&asked, "recommendation"),
                checked: text(&asked, "checked"),
                outcomes: outcomes.collect(),
                options,
                why_asked: text(&asked, "why").unwrap_or_else(|| not_said("why it comes up")),
                blocks: text(&asked, "blocks"),
                link: text(&asked, "link"),
                act: text(&asked, "act"),
                asker: Actor {
                    agent: r.get(11)?,
                    session: r.get(12)?,
                },
                asked_at: r.get(4)?,
                answer,
            });
        }
        Ok(out)
    }

    /// Returns the first answer, also after its lane has read it.
    pub fn stored_answer(&self, id: i64) -> Result<Option<String>, LedgerError> {
        Ok(first_answer(self.conn(), id)?.map(|(first, _)| first))
    }

    /// The questions whose yes is `who`'s to use: those it asked on lanes it holds, and those of
    /// the repo it is the orchestrator of now, whichever session asked.
    pub fn asked_by(&self, who: &Actor) -> Result<Vec<Question>, LedgerError> {
        let mut asked = self.questions(Some((0, who)))?;
        asked.retain(|q| q.asker == *who);
        if orchestrates(who, None) {
            let theirs = "EXISTS (SELECT 1 FROM orchestrators o WHERE o.session = ?1
                 AND o.repo = json_extract(q.payload_json, '$.repo') COLLATE NOCASE)";
            asked.extend(self.repo_questions(theirs, params![who.session])?);
        }
        Ok(asked)
    }

    /// The newest event after which `repo`'s orchestrator asks the same question anew: an answer, or
    /// a switch of the repo, which closed the ones before it.
    pub(crate) fn repo_asks_anew(&self, repo: &str) -> Result<Option<i64>, LedgerError> {
        let sql = "SELECT max(id) FROM events WHERE lane_id IS NULL
             AND (kind = 'orchestrator.switched' OR kind = 'attention.recorded'
               AND json_extract(payload_json, '$.type') = 'answered')
             AND json_extract(payload_json, '$.repo') = ?1 COLLATE NOCASE";
        Ok(self.conn().query_row(sql, [repo], |r| r.get(0))?)
    }

    /// The command of repo question `id` ran on its answer: that one waits for nobody now, nor does
    /// an earlier yes to the same command, as the first of a one-way one is.
    pub fn repo_answer_used(&self, actor: &Actor, id: i64) -> Result<(), LedgerError> {
        let asked = self.repo_questions("true", params![])?;
        let Some(used) = asked.iter().find(|q| q.id == id) else {
            return Ok(());
        };
        let same = |q: &&Question| {
            (&q.repo, &q.act) == (&used.repo, &used.act) && q.id <= id && q.answer.is_some()
        };
        for q in asked.iter().filter(same) {
            let fields = [
                ("type", json!("read")),
                ("by", json!("orchestrator")),
                ("answers", json!(q.id)),
            ];
            let read = attention(None, q.repo.clone(), fields);
            let key = format!("repo_read:{}", q.id);
            let plan = |_: &Connection, _: &str| Ok(Ok(read));
            self.apply_planned(actor, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        }
        Ok(())
    }

    pub fn answered_in_chat(&self, work: i64) -> Result<Vec<String>, LedgerError> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT q.id, coalesce(json_extract(q.payload_json, '$.note'),
                      json_extract(q.payload_json, '$.reason'))
             FROM events q WHERE q.lane_id = ?1 AND {ASKED} AND NOT {CLOSED} AND {ANSWER} IS NULL
               AND EXISTS (SELECT 1 FROM events WHERE lane_id = q.lane_id AND id > q.id AND {TYPED})
             ORDER BY q.id"
        ))?;
        let rows = stmt.query_map([work], |r| {
            let (id, question): (i64, String) = (r.get(0)?, r.get(1)?);
            Ok(format!(
                "question {id} is still open and the owner has typed in this lane since: \
                 {question} If that answered it: chaperone attention record --work {work} --type \
                 answered --by owner --answers {id} --note \"<the owner's words, as typed>\""
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A plan refused before a lane has the item, or a command a yes let run, is asked about again, maybe in the same words.
    pub(crate) fn newest_answer(
        &self,
        work: i64,
        to_lane: bool,
    ) -> Result<Option<i64>, LedgerError> {
        let sql = "SELECT max(e.id) FROM events e JOIN lanes l ON l.id = e.lane_id
             WHERE l.id = ?1 AND (?2 OR l.status = 'queued') AND e.kind = 'attention.recorded'
               AND json_extract(e.payload_json, '$.type') = 'answered'";
        Ok(self
            .conn()
            .query_row(sql, params![work, to_lane], |r| r.get(0))?)
    }

    /// The one answer to question `id`. `by` says whose it is, an
    /// orchestrator passing on the owner's; default, the actor's own, which
    /// says what it `builds`. The same answer again replays, so a prompt that failed can be sent again.
    pub fn question_answer(
        &self,
        actor: &Actor,
        by: Option<&str>,
        id: i64,
        text: &str,
        builds: Option<Builds<'_>>,
        from: Option<&str>,
    ) -> Checked<Recorded> {
        let own = match actor.agent.as_deref() {
            Some("owner" | OWNER_UI) => "owner",
            Some("orchestrator") => "orchestrator",
            agent => {
                return invalid(format!(
                    "only the owner or an orchestrator answers (--agent owner or orchestrator), \
                     not agent '{}'",
                    agent.unwrap_or_default()
                ));
            }
        };
        if !one_line(text) {
            return invalid("an answer is one non-blank line of at most 500 characters".into());
        }
        let by = by.unwrap_or(own);
        if by == "owner" && own != by {
            return invalid(format!(
                "question {id}: the owner's answer goes with their words, from the chat they typed \
                 them in: `chaperone answer {id} \"<answer>\" --said \"<their words>\"`"
            ));
        }
        let why = match builds {
            Some(Builds::Other(why)) => Some(why),
            _ => None,
        };
        if by == "owner" && builds.is_some() || why.is_some_and(|why| !one_line(why)) {
            return invalid(
                "--why is one non-blank line of at most 500 characters; it and --changes-nothing \
                 go with an orchestrator's own answer"
                    .into(),
            );
        }
        let digest = Sha256::digest(format!("{by}:{text}"));
        let of = if why.is_some() { "choice" } else { "answer" };
        let key = format!("attention:{of}:{id}:{digest:x}");
        let mut lane = None;
        let (applied, _) = self.apply_planned(
            actor,
            Some(&key),
            None,
            false,
            |conn, _| {
                type Asked = (Option<i64>, bool, bool, bool, Option<String>);
                let asked: Option<Asked> = conn
                    .query_row(
                        &format!(
                            "SELECT q.lane_id, {}, {CLOSED},
                               json_extract(q.payload_json, '$.by') = 'owner',
                               json_extract(q.payload_json, '$.repo')
                             FROM events q WHERE q.id = ?1 AND {ASKED}",
                            *OWNERS
                        ),
                        [id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()?;
                let Some((of, owners, closed, for_owner, repo)) = asked else {
                    return Ok(Err(Refusal::NotFound {
                        entity: "question",
                        id,
                    }));
                };
                if closed {
                    let end = match of {
                        Some(work) => format!("its lane, work item {work}, ended"),
                        None => "its repo was switched off".into(),
                    };
                    return invalid(format!("question {id} closed when {end}"));
                }
                let theirs = || invalid(format!("question {id} is the owner's to answer"));
                if let Some(work) = of {
                    if has_held(conn, work, actor.session.as_deref().unwrap_or_default())? {
                        return invalid("a lane does not answer its own question".into());
                    }
                    match holds(conn, actor, None, work)? {
                        Ok(true) if owners && by == "orchestrator" => return theirs(),
                        Ok(_) => {}
                        Err(refused) => return Ok(Err(refused)),
                    }
                } else if by != "owner" {
                    return theirs();
                }
                if let Some((first, stored)) = first_answer(conn, id)?
                    && stored.as_ref() != Some(&key)
                {
                    return Ok(Err(already(id, &first)));
                }
                if for_owner && by == "orchestrator" && why.is_none() {
                    return invalid(format!(
                        "question {id} was asked of the owner: --why \"<reason>\" lists your \
                         answer as a choice they can overrule"
                    ));
                }
                if by == "orchestrator" && builds.is_none() {
                    return invalid(
                        "--why \"<reason>\" shows your answer on the PR's card, where the owner can \
                         overrule it; --changes-nothing when it changes nothing that is built"
                            .into(),
                    );
                }
                lane = of;
                let fields = [
                    ("type", json!("answered")),
                    ("by", json!(by)),
                    ("answers", json!(id)),
                    ("note", json!(text)),
                    ("to_lane", json!(of.is_some())),
                ];
                let why = why.map(|w| ("why", json!(w)));
                let from = from.map(|from| ("from", json!(from)));
                let fields = fields.into_iter().chain(why).chain(from);
                Ok(Ok(attention(of, repo.filter(|_| of.is_none()), fields)))
            },
            |_, _, _| Ok(()),
        )?;
        Ok(recorded(applied, lane))
    }

    /// What an orchestrator tells lane `work` on `about`, a thing of its wake list, `line` its text
    /// there: once, a second replays the first.
    pub fn orchestrator_tell(
        &self,
        actor: &Actor,
        work: i64,
        (about, line): (&str, &str),
        text: &str,
        builds: Builds<'_>,
    ) -> Checked<Recorded> {
        if !one_line(text) {
            return invalid("--tell is one non-blank line of at most 500 characters".into());
        }
        let key = format!("attention:choice:told:{work}:{about}");
        let plan = |conn: &Connection, _: &str| {
            match holds(conn, actor, None, work)? {
                Ok(true) => {}
                Ok(false) => return invalid("only the repo's orchestrator tells a lane".into()),
                Err(refused) => return Ok(Err(refused)),
            }
            let over = "SELECT 1 FROM lanes WHERE id = ?1 AND status IN ('done', 'cancelled')";
            if exists(conn, over, [work])? {
                return invalid(format!("lane {work} is over: nobody is left to tell"));
            }
            let mut payload = Payload::default();
            payload.rest.extend([
                ("type".into(), json!("told")),
                ("by".into(), json!("orchestrator")),
                ("about".into(), json!(line)),
                ("note".into(), json!(text)),
                ("to_lane".into(), json!(true)),
                match builds {
                    Builds::Other(why) => ("why".into(), json!(why)),
                    Builds::Nothing => ("changes_nothing".into(), json!(true)),
                },
            ]);
            Ok(Ok(check_event(EventKind::AttentionRecorded, work, payload)))
        };
        let (applied, _) =
            self.apply_planned(actor, Some(&key), None, false, plan, |_, _, _| Ok(()))?;
        Ok(recorded(applied, Some(work)))
    }

    /// Marks the unread answers of `work` and of the lanes `actor` holds
    /// read, or only question `only`'s, and returns those it marked: two
    /// hooks never both hand one over.
    pub fn answers_read(
        &self,
        actor: &Actor,
        work: i64,
        only: Option<i64>,
    ) -> Result<Vec<String>, LedgerError> {
        let mut told = Vec::new();
        for q in self.questions(Some((work, actor)))? {
            let Some(answer) = q.answer.as_ref().filter(|a| a.unread) else {
                continue;
            };
            if only.is_some_and(|id| id != q.id) {
                continue;
            }
            let mut payload = Payload::default();
            payload.rest.extend([
                ("type".into(), json!("read")),
                ("by".into(), json!("lane")),
                ("answers".into(), json!(q.id)),
            ]);
            let Some(work) = q.work_id else { continue };
            let key = format!("attention:{work}:read:{}", q.id);
            let event = check_event(EventKind::AttentionRecorded, work, payload);
            let marked = self.apply_planned(
                actor,
                Some(&key),
                None,
                false,
                |_, _| Ok(Ok(event)),
                |_, _, _| Ok(()),
            );
            // Never `?`: the answers already marked would be lost.
            if matches!(marked, Ok((Applied::Committed(_), _))) {
                told.push(q.told(answer));
            }
        }
        Ok(told)
    }

    /// When lane `work` stopped with no fact on the lane since, and the error
    /// it stopped on.
    pub fn stopped(&self, work: i64) -> Result<Option<(String, String)>, LedgerError> {
        let after = crate::engine::newest_fact_event(self.conn(), work)?;
        Ok(self
            .conn()
            .query_row(
                "SELECT at, coalesce(json_extract(payload_json, '$.note'), 'an error') FROM events
                 WHERE lane_id = ?1 AND id > ?2 AND kind = 'attention.recorded'
                   AND json_extract(payload_json, '$.type') = 'stopped'
                 ORDER BY id DESC LIMIT 1",
                params![work, after.unwrap_or(0)],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }
}

pub(crate) fn unanswerable(
    question: Option<&str>,
    recommended: bool,
    checked: bool,
) -> Option<String> {
    let marks = question.unwrap_or_default().matches('?').count();
    let mut missing = Vec::new();
    if marks != 1 {
        missing.push(format!(
            "one question, with one `?` (this has {marks}): ask each question by itself, a URL \
             goes in --link"
        ));
    }
    if !recommended {
        missing.push(
            "a recommendation: `chaperone ask` takes it as --recommend, and each answer there is \
             to choose from as --option"
                .into(),
        );
    }
    if !checked {
        missing.push(
            "what you checked before you asked, and what it showed: --checked, \"nothing\" when you \
             checked nothing"
                .into(),
        );
    }
    (!missing.is_empty()).then(|| {
        format!(
            "the owner answers a question where it is read. Missing: {}",
            missing.join("; ")
        )
    })
}

pub(crate) fn chat_answer(conn: &Connection, work: i64, id: i64, words: &str) -> Checked<i64> {
    if let Some((first, _)) = first_answer(conn, id)? {
        return Ok(Err(already(id, &first)));
    }
    let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let words = flat(words);
    let holds = |body: &str| {
        let body = flat(body);
        body.match_indices(&words).any(|(at, _)| {
            let next = body[at + words.len()..].chars().next();
            let sides = [body[..at].chars().next_back(), next];
            !sides.into_iter().flatten().any(char::is_alphanumeric)
        })
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT id, json_extract(payload_json, '$.body') FROM events
         WHERE lane_id = ?1 AND id > ?2 AND {TYPED} ORDER BY id"
    ))?;
    let mut rows = stmt.query([work, id])?;
    while let Some(r) = rows.next()? {
        if holds(&r.get::<_, String>(1)?) {
            return Ok(Ok(r.get(0)?));
        }
    }
    invalid(format!(
        "no prompt the owner typed in this lane since question {id} has the words of --note: \
         quote them as typed, or leave the question for `chaperone answer`"
    ))
}

/// An `attention.recorded` of a lane, or of a repo and no lane.
pub(crate) fn attention(
    lane: Option<i64>,
    repo: Option<String>,
    fields: impl IntoIterator<Item = (impl Into<String>, Value)>,
) -> Mutation {
    let fields = fields.into_iter().map(|(k, v)| (k.into(), v));
    Mutation::Event {
        kind: EventKind::AttentionRecorded,
        lane_id: lane,
        spec_id: None,
        payload: Payload {
            repo,
            rest: fields.collect(),
            ..Payload::default()
        },
    }
}

fn already(id: i64, first: &str) -> Refusal {
    Refusal::Conflict {
        entity: "question",
        message: format!("question {id} is already answered, {first}"),
    }
}

/// The first answer in words, and its idempotency key.
fn first_answer(
    conn: &Connection,
    id: i64,
) -> Result<Option<(String, Option<String>)>, LedgerError> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT 'by the ' || json_extract(a.payload_json, '$.by') || ' at ' || a.at || ': '
                   || json_extract(a.payload_json, '$.note'), a.idempotency_key
                 FROM events q JOIN events a ON a.id = {ANSWER} WHERE q.id = ?1"
            ),
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}
