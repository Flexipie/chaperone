//! What the owner reads first on a PR to merge (#863): only this makes it.

use serde::{Deserialize, Serialize};

use crate::captures::Shown;
use crate::decide::not_known;
use crate::ledger::{Ledger, LedgerError};
use crate::pipeline::sha_prefix_eq;
use crate::steps::one_spaced;
use crate::work::{Effects, Mark, Point, Step, When};
use crate::{cases, review, why};

pub const NO_CARD: &str = "no card: the chaperone that wrote this is older, update it there";

pub const OLDER: &str = "the chaperone that wrote this is older and does not say all of it: update \
                         it there";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub problem: String,
    /// This and `from` are empty from a chaperone older than #886.
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub from: From,
    pub solution: String,
    pub effects: Effects,
    pub steps: Vec<Step>,
    /// None from a chaperone older than #882.
    #[serde(default)]
    pub choices: Vec<Chosen>,
    /// None too from a chaperone older than #897.
    #[serde(default)]
    pub captures: Option<Shown>,
}

/// Who says a part: `lane`, or until it does `issue`, `plan` or `queue` (why it was queued). None: nobody.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct From {
    pub problem: Option<String>,
    pub goal: Option<String>,
}

/// A choice of the orchestrator's that the owner can overrule by its `id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chosen {
    pub id: i64,
    pub choice: String,
    pub why: String,
}

impl Chosen {
    fn said(&self) -> String {
        let Chosen { id, choice, why } = self;
        one_spaced(&format!(
            "chosen for you: {choice} (why: {why}; to change it: `chaperone overrule {id} \
             \"<what to do instead>\"`)"
        ))
    }
}

fn by_lane(text: String) -> (String, &'static str) {
    (text, "lane")
}

impl Card {
    /// In the words of the ready handoff on `head`, else the stored ones: a lane that goes on
    /// after ready stores new words before it hands off again.
    pub fn of(ledger: &Ledger, work: i64, head: Option<&str>) -> Result<Card, LedgerError> {
        let mut handoffs = ledger.work_handoffs(work)?;
        let last = handoffs.pop().map(|h| h.handoff).unwrap_or_default();
        let commit = last.commit.as_deref();
        let same = |head| commit.is_some_and(|c| sha_prefix_eq(c, head, 7..=64, false));
        let ready = last.enters_ready() && head.is_none_or(same);
        let words = match ready && last.brief.is_some() {
            true => None,
            false => ledger.lane_words(work)?.map(|w| w.brief),
        };
        let at = head.or(commit).unwrap_or_default().to_string();
        let earlier = handoffs.into_iter().rev().filter_map(|h| h.handoff.brief);
        let goals = words.iter().chain(&last.brief).map(|b| b.goal.clone());
        let goals = goals.chain(earlier.map(|b| b.goal));
        let goal = goals.into_iter().find(|goal| !goal.trim().is_empty());
        let brief = words.or(last.brief).unwrap_or_default();
        let problem = Some(brief.problem).filter(|text| !text.trim().is_empty());
        let (mut problem, mut goal) = (problem.map(by_lane), goal.map(by_lane));
        if (problem.is_none() || goal.is_none())
            && let Ok(item) = ledger.work_get(work, &ledger.now()?)?
        {
            if problem.is_none() {
                problem = why::problem(ledger, &item)?;
            }
            if goal.is_none() {
                goal = why::goal(ledger, &item)?;
            }
        }
        let from = |part: &Option<(String, &str)>| part.as_ref().map(|(_, from)| from.to_string());
        let from = From {
            problem: from(&problem),
            goal: from(&goal),
        };
        let text = |part: Option<(String, &str)>| part.map(|(text, _)| text).unwrap_or_default();

        let mut by_hand = brief.check_by_hand;
        if !at.is_empty()
            && let Some(cases) = cases::on_head(ledger, work, &at)?
        {
            let left = cases.rest.get("to_owner").and_then(|v| v.as_array());
            let left = left.into_iter().flatten().filter_map(|v| v.as_str());
            by_hand.extend(left.map(String::from));
        }
        by_hand.extend(review::owner_fixed(ledger, work)?);
        let mut steps = brief.steps;
        for what in by_hand {
            let when = When::Before;
            if !steps.iter().any(|s| s.what == what && s.when == when) {
                let deadline = None;
                steps.push(Step {
                    what,
                    when,
                    deadline,
                });
            }
        }
        steps.sort_by_key(|s| s.when);
        let choices = ledger.lane_choices(work)?.into_iter();
        let choices = choices.map(|c| Chosen {
            id: c.id,
            choice: c.choice,
            why: c.why,
        });
        let said = |text: String| match text.trim().is_empty() {
            true => not_known("the lane does not say it"),
            false => text,
        };
        let e = brief.effects.unwrap_or_default();
        Ok(Card {
            problem: said(text(problem)),
            goal: said(text(goal)),
            from,
            solution: said(brief.solution),
            effects: Effects {
                users: said(e.users),
                data: said(e.data),
                money: said(e.money),
                backend_cost: said(e.backend_cost),
                could_go_wrong: said(e.could_go_wrong),
            },
            steps,
            choices: choices.collect(),
            captures: Shown::on(ledger, work, &at)?,
        })
    }

    pub fn by_hand(&self) -> Vec<String> {
        self.steps.iter().map(Step::said).collect()
    }

    pub fn rows(&self) -> Vec<Point> {
        let e = &self.effects;
        let problem = match self.from.problem.as_deref() {
            Some(from) if from != "lane" => format!("problem, from the {from}"),
            _ => "problem".into(),
        };
        let parts = [
            (&*problem, &self.problem),
            ("solution", &self.solution),
            ("users", &e.users),
            ("data", &e.data),
            ("money", &e.money),
            ("backend cost", &e.backend_cost),
            ("could go wrong", &e.could_go_wrong),
        ];
        let parts = parts.map(|(part, text)| format!("{part}: {text}"));
        let choices = self.choices.iter().map(Chosen::said);
        let said = parts.into_iter().chain(choices);
        let said = said.map(|text| Point::new(Mark::Note, text));
        let captures = self.captures.iter().flat_map(Shown::rows);
        said.chain(captures).collect()
    }
}
