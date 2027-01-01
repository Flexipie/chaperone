//! Daisy's handoff input and its validation, and the rows `work handoffs`
//! and `work events` print, in daisy's shapes.

use serde::{Deserialize, Serialize};

use crate::ledger::{Refusal, STATUSES};

const VERIFICATION_STATUSES: &[&str] = &["passed", "failed", "skipped"];
const SUMMARY_CHARS: usize = 4000;
const SMOKE_ENTRIES: usize = 12;
const SMOKE_WHAT_CHARS: usize = 300;
const SMOKE_SHOWS_CHARS: usize = 1000;
const SMOKE_EVIDENCE_CHARS: usize = 500;
/// The brief is read on a card; a lane that pastes its whole report into
/// it has missed the point.
const BRIEF_TEXT_CHARS: usize = 2000;
const BRIEF_ITEM_CHARS: usize = 500;
pub const BRIEF_ITEMS: usize = 20;
const LOOK_AT_PATH_CHARS: usize = 300;

/// Daisy's `HandoffInput`. Unknown fields are dropped, so only these are
/// stored: an older skill's `areas` is accepted and not kept.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HandoffInput {
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub verification: Vec<Verification>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub smoke: Vec<Smoke>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default)]
    pub open_questions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<Brief>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Verification {
    pub command: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Smoke {
    pub what: String,
    pub shows: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Brief {
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub merge_case: String,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub look_at: Vec<LookAt>,
    /// Steps before the merge with no deadline. It stays a list of strings: an older chaperone
    /// cannot read the handoff otherwise.
    #[serde(default)]
    pub check_by_hand: Vec<String>,
    /// What was wrong, and for whom.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub problem: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub solution: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects: Option<Effects>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    pub users: String,
    pub data: String,
    pub money: String,
    pub backend_cost: String,
    pub could_go_wrong: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub what: String,
    pub when: When,
    /// `YYYY-MM-DD`.
    #[serde(default)]
    pub deadline: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum When {
    Before,
    After,
}

impl Step {
    pub fn said(&self) -> String {
        let when = match self.when {
            When::Before => "before",
            When::After => "after",
        };
        let by = self.deadline.as_ref();
        let by = by.map_or("no deadline".into(), |day| format!("by {day}"));
        format!("{when} the merge, {by}: {}", self.what)
    }
}

/// Stored before `verify` for a later step (`work words`). `commit` is the
/// one the lane was on when it wrote them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Words {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub brief: Brief,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LookAt {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
    #[serde(default)]
    pub why: String,
}

/// A handoff's `commit`: 7 to 64 hex characters.
fn commit_ok(c: &str) -> bool {
    (7..=64).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_hexdigit())
}

fn too_long(what: &str, s: &str, max: usize) -> Result<(), Refusal> {
    if s.chars().count() > max {
        return Err(Refusal::InvalidInput(format!(
            "{what} is longer than {max} characters"
        )));
    }
    Ok(())
}

fn is_date(s: &str) -> bool {
    let shape = |(i, b): (usize, u8)| match i {
        4 | 7 => b == b'-',
        _ => b.is_ascii_digit(),
    };
    if s.len() != 10 || !s.bytes().enumerate().all(shape) {
        return false;
    }
    let n = |at: std::ops::Range<usize>| s[at].parse::<u32>().unwrap_or_default();
    let (year, month, day) = (n(0..4), n(5..7), n(8..10));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => 0,
    };
    (1..=days).contains(&day)
}

fn invalid<T>(msg: String) -> Result<T, Refusal> {
    Err(Refusal::InvalidInput(msg))
}

impl HandoffInput {
    /// It moves the lane to ready: `ready: true`, and not a `done` handoff
    /// (which may still carry the flag after a merge).
    pub fn enters_ready(&self) -> bool {
        self.ready == Some(true) && self.status.as_deref() != Some("done")
    }

    pub fn or_words(&mut self, words: Words) {
        if self.summary.trim().is_empty() {
            self.summary = words.summary;
        }
        let Some(own) = &mut self.brief else {
            self.brief = Some(words.brief);
            return;
        };
        let stored = words.brief;
        for (own, stored) in [
            (&mut own.problem, stored.problem),
            (&mut own.solution, stored.solution),
        ] {
            if own.trim().is_empty() {
                *own = stored;
            }
        }
        if own.effects.is_none() {
            own.effects = stored.effects;
        }
        if own.steps.is_empty() {
            own.steps = stored.steps;
        }
        if own.check_by_hand.is_empty() {
            own.check_by_hand = stored.check_by_hand;
        }
    }

    /// Daisy's rules, in daisy's order and words.
    pub fn validate(&self) -> Result<(), Refusal> {
        let summary = self.summary.trim();
        if summary.is_empty() {
            return invalid("handoff summary is empty".into());
        }
        too_long("handoff summary", summary, SUMMARY_CHARS)?;
        if let Some(s) = &self.status
            && !STATUSES.contains(&s.as_str())
        {
            return invalid(format!(
                "handoff status must be one of {STATUSES:?}, got '{s}'"
            ));
        }
        for v in &self.verification {
            if v.command.trim().is_empty() {
                return invalid("a verification entry has no command".into());
            }
            if !VERIFICATION_STATUSES.contains(&v.status.as_str()) {
                return invalid(format!(
                    "verification status must be one of {VERIFICATION_STATUSES:?}, got '{}'",
                    v.status
                ));
            }
        }
        if self.smoke.len() > SMOKE_ENTRIES {
            return invalid(format!("smoke has more than {SMOKE_ENTRIES} entries"));
        }
        for s in &self.smoke {
            if s.what.trim().is_empty() || s.shows.trim().is_empty() {
                return invalid("a smoke entry needs both what and shows".into());
            }
            too_long("smoke what", &s.what, SMOKE_WHAT_CHARS)?;
            too_long("smoke shows", &s.shows, SMOKE_SHOWS_CHARS)?;
            if let Some(e) = &s.evidence {
                too_long("smoke evidence", e, SMOKE_EVIDENCE_CHARS)?;
            }
        }
        if let Some(c) = &self.commit
            && !commit_ok(c)
        {
            return invalid(format!("commit must be 7 to 64 hex characters, got '{c}'"));
        }
        if let Some(pr) = &self.pull_request
            && !super::pr_ref_ok(pr)
            && !pr.starts_with("https://")
        {
            return invalid(format!(
                "pull_request must be owner/repo#N or an https URL, got '{pr}'"
            ));
        }
        if let Some(brief) = &self.brief {
            brief.validate()?;
        }
        Ok(())
    }
}

impl Words {
    pub(super) fn validate(&self) -> Result<(), Refusal> {
        let summary = match self.summary.trim() {
            "" if self.brief == Brief::default() => {
                return invalid("the words say nothing: no `summary` and no `brief`".into());
            }
            "" => "none yet",
            said => said,
        };
        HandoffInput {
            summary: summary.into(),
            commit: self.commit.clone(),
            brief: Some(self.brief.clone()),
            ..HandoffInput::default()
        }
        .validate()
    }

    /// What the PR and the ready handoff still need of them.
    pub fn lacks(&self, work: i64) -> Option<String> {
        let brief = &self.brief;
        let parts = [
            ("summary", &self.summary),
            ("goal", &brief.goal),
            ("merge_case", &brief.merge_case),
        ];
        let lacks = parts.iter().filter(|(_, text)| text.trim().is_empty());
        let lacks: Vec<_> = lacks.map(|(part, _)| format!("no `{part}`")).collect();
        brief.no_card(work).or_else(|| {
            (!lacks.is_empty()).then(|| {
                format!(
                    "the stored words have {}, which the PR needs: store them whole with \
                     `chaperone work words {work} <file>` (its --help has the form)",
                    lacks.join(" and ")
                )
            })
        })
    }
}

impl Brief {
    /// Why a lane with this brief is not ready: what its card lacks, and how to give it.
    pub fn no_card(&self, work: i64) -> Option<String> {
        let parts = [("problem", &self.problem), ("solution", &self.solution)];
        let lacks = parts.iter().filter(|(_, text)| text.trim().is_empty());
        let lacks: Vec<_> = lacks.map(|(part, _)| format!("no `{part}`")).collect();
        (!lacks.is_empty()).then(|| {
            format!(
                "the brief has {}, which the owner decides from: store the words again with \
                 `chaperone work words {work} <file>` (its --help has the form)",
                lacks.join(" and ")
            )
        })
    }

    /// Every fault in one refusal, each entry by its index in the JSON.
    fn validate(&self) -> Result<(), Refusal> {
        let mut faults = Vec::new();
        let mut count = |what: &str, n: usize| {
            if n > BRIEF_ITEMS {
                faults.push(format!("{what} has {n} entries (limit {BRIEF_ITEMS})"));
            }
        };
        count("decisions", self.decisions.len());
        count("check_by_hand", self.check_by_hand.len());
        count("look_at", self.look_at.len());
        count("steps", self.steps.len());
        let mut text = |what: String, s: &str, max: usize| {
            let n = s.chars().count();
            if n > max {
                faults.push(format!("{what} is {n} characters (limit {max})"));
            }
        };
        text("goal".into(), &self.goal, BRIEF_TEXT_CHARS);
        text("merge_case".into(), &self.merge_case, BRIEF_TEXT_CHARS);
        for (what, list) in [
            ("decisions", &self.decisions),
            ("check_by_hand", &self.check_by_hand),
        ] {
            for (i, s) in list.iter().enumerate() {
                text(format!("{what}[{i}]"), s, BRIEF_ITEM_CHARS);
            }
        }
        for (i, l) in self.look_at.iter().enumerate() {
            text(format!("look_at[{i}].path"), &l.path, LOOK_AT_PATH_CHARS);
            text(format!("look_at[{i}].why"), &l.why, BRIEF_ITEM_CHARS);
        }
        let effects = self.effects.clone().unwrap_or_default();
        for (what, s) in [
            ("problem", &self.problem),
            ("solution", &self.solution),
            ("effects.users", &effects.users),
            ("effects.data", &effects.data),
            ("effects.money", &effects.money),
            ("effects.backend_cost", &effects.backend_cost),
            ("effects.could_go_wrong", &effects.could_go_wrong),
        ] {
            text(what.into(), s, BRIEF_ITEM_CHARS);
        }
        for (i, s) in self.steps.iter().enumerate() {
            text(format!("steps[{i}].what"), &s.what, BRIEF_ITEM_CHARS);
        }
        for (i, s) in self.steps.iter().enumerate() {
            if s.what.trim().is_empty() {
                faults.push(format!("steps[{i}] has no what"));
            }
            if s.deadline.as_ref().is_some_and(|day| !is_date(day)) {
                faults.push(format!("steps[{i}].deadline is not a date (YYYY-MM-DD)"));
            }
        }
        for (i, l) in self.look_at.iter().enumerate() {
            if l.path.trim().is_empty() {
                faults.push(format!("look_at[{i}] has no path"));
            }
        }
        if faults.is_empty() {
            return Ok(());
        }
        invalid(format!("brief: {}", faults.join("; ")))
    }
}

/// Daisy's `Handoff` row. `id` is the id of the event that carries it;
/// `job_id` is always null.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Handoff {
    pub id: i64,
    pub work_id: Option<i64>,
    pub job_id: Option<i64>,
    pub agent: Option<String>,
    pub session: Option<String>,
    pub tool: String,
    pub handoff: HandoffInput,
    pub created_at: String,
}

/// Daisy's `WorkEvent` row: `action` is daisy's word for the event kind,
/// `detail_json` the event's payload.
#[derive(Clone, Debug, Serialize)]
pub struct WorkEvent {
    pub id: i64,
    pub work_id: i64,
    pub agent: Option<String>,
    pub session: Option<String>,
    pub tool: String,
    pub action: String,
    pub reason: Option<String>,
    pub detail_json: String,
    pub at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_brief_refusal_names_every_entry_over_a_limit() {
        let look = |path: usize, why: usize| LookAt {
            path: "p".repeat(path),
            line: None,
            why: "é".repeat(why),
        };
        let mut brief = Brief {
            goal: "g".repeat(2000),
            decisions: vec!["é".repeat(500); 20],
            look_at: vec![look(300, 500); 20],
            ..Brief::default()
        };
        assert!(brief.validate().is_ok());
        brief.decisions[1].push('é');
        brief.check_by_hand = vec!["c".into(); 21];
        brief.look_at = vec![look(1, 501), look(301, 1), look(0, 1)];
        let Err(Refusal::InvalidInput(why)) = brief.validate() else {
            panic!("accepted");
        };
        assert_eq!(
            why,
            "brief: check_by_hand has 21 entries (limit 20); \
             decisions[1] is 501 characters (limit 500); \
             look_at[0].why is 501 characters (limit 500); \
             look_at[1].path is 301 characters (limit 300); \
             look_at[2] has no path"
        );
    }
}
