//! What the owner reads to decide on a question or on a PR ready to merge (#755).

use serde::{Deserialize, Serialize};

use crate::card::Card;
use crate::ledger::{Ledger, LedgerError};
use crate::merge::short;
use crate::questions::Question;
use crate::queue::approving;
use crate::why;
use crate::work::{WorkItem, judged};

/// Each part is text to read: no command takes one as a yes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Decide {
    pub asks: String,
    #[serde(rename = "where")]
    pub place: String,
    pub why: String,
    pub checked: String,
    pub yes: String,
    /// The answer approves or holds a plan; a row of an older chaperone does not say.
    #[serde(default)]
    pub plan: bool,
    pub advice: String,
    /// The steps of the PR's card, as text.
    pub by_hand: Vec<String>,
}

pub fn not_known(why: &str) -> String {
    format!("not known: {why}")
}

impl Decide {
    /// `item` is the lane's, None for a repo's question.
    pub fn question(
        ledger: &Ledger,
        q: &Question,
        item: Option<&WorkItem>,
    ) -> Result<Decide, LedgerError> {
        let repo = q.repo.as_deref().unwrap_or_default();
        let asker = format!("the orchestrator of {repo}");
        let (mut place, why, runner) = match item {
            Some(item) => {
                let place = format!("{}, \"{}\"", key(item), item.title);
                (place, why::line(ledger, item)?, "the lane")
            }
            None => {
                let why = not_known(&format!("no lane asks this, {asker} does"));
                (format!("{repo}, no lane"), why, &*asker)
            }
        };
        if let Some(link) = &q.link {
            place += &format!("; more at {link}");
        }
        let waits = q.blocks.as_deref().map_or_else(
            || not_known("the question does not say what waits on it"),
            |blocks| format!("what waits on it: {blocks}"),
        );
        let runs = q.act.as_ref().map(|act| {
            format!(
                "lets {runner} run: {act}; an answer that does not start with {} runs nothing",
                approving()
            )
        });
        let plan = item.is_some_and(|i| i.status == "queued") && ledger.decides_plan(q)?;
        let approves = plan.then(|| {
            format!(
                "approves the plan, and the queue starts the lane once it is released; an answer \
                 that does not start with {} holds it",
                approving()
            )
        });
        let does: Vec<String> = runs.into_iter().chain(approves).collect();
        let yes = match does.is_empty() {
            true => format!("runs no command, the lane reads your answer; {waits}"),
            false => format!("{}; {waits}", does.join("; ")),
        };
        let said = |text: &Option<String>, what: &str| {
            let none = || not_known(&format!("the question does not say what {what}"));
            text.clone().unwrap_or_else(none)
        };
        Ok(Decide {
            asks: q.question.clone(),
            place,
            why,
            checked: said(&q.checked, "was checked"),
            yes,
            plan,
            advice: said(&q.recommendation, "its asker advises"),
            by_hand: Vec::new(),
        })
    }

    pub fn merge(ledger: &Ledger, item: &WorkItem) -> Result<Decide, LedgerError> {
        let handoff = ledger.lane_page(item.id)?.handoff.map(|h| h.handoff);
        let commit = handoff.and_then(|h| h.commit);
        let pr = item.pr_ref.as_deref();
        let judged = match &commit {
            Some(commit) => Some(judged(ledger, item, commit)?),
            None => None,
        };
        let no_commit = || not_known("the lane handed off no commit");
        let (checked, advice, refused) = match judged {
            Some(j) => (
                format!("{}; CI is not read here", j.checked),
                j.advice
                    .unwrap_or_else(|| not_known("no review gave a verdict on this commit")),
                j.refused,
            ),
            None => (
                no_commit(),
                no_commit(),
                Some("the lane handed off no commit".into()),
            ),
        };
        let at = commit.as_deref().map(short);
        let refused = refused.or_else(|| pr.is_none().then(|| "it has no PR".into()));
        let yes = match refused {
            Some(why) => format!("merges nothing, chaperone refuses it: {why}"),
            None => format!(
                "merges it at {}, or puts it in the repo's merge queue; that cannot be undone",
                at.unwrap_or_default()
            ),
        };
        let at = at.map_or(String::new(), |at| format!(" at {at}"));
        Ok(Decide {
            asks: format!("Merge {}, \"{}\"?", pr.unwrap_or("this lane"), item.title),
            place: format!("{}, {}{at}", key(item), pr.unwrap_or("no PR")),
            why: why::line(ledger, item)?,
            checked,
            yes,
            plan: false,
            advice,
            by_hand: Card::of(ledger, item.id, commit.as_deref())?.by_hand(),
        })
    }
}

fn key(item: &WorkItem) -> String {
    let work = || format!("work {}", item.id);
    item.source_id.clone().unwrap_or_else(work)
}
