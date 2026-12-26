//! `check run plan`: the lane's plan kept before any code exists, with the
//! size it estimates and the cases its change must survive, as a harness
//! `plan` the review and `verify`'s cases read.

use serde::Serialize;
use serde_json::{Map, json};

use crate::checks::{Recorded, RunInput};
use crate::ledger::{Actor, Checked, Evidence, Kept, Ledger};

/// The event's check, with the harness producer.
pub const EVENT_CHECK: &str = "plan";

/// The SQL condition on an event that is a lane's plan, `plan_check` before #650.
pub(crate) const STORED: &str = "kind = 'check.finished'
    AND json_extract(payload_json, '$.check') IN ('plan', 'plan_check')";

/// The line a plan states its size on, lowercased.
const ESTIMATE: &str = "estimated added code lines:";

/// The plan's estimate of its added code lines: the number after
/// `Estimated added code lines:` (any case) on the first line that starts
/// with it, past list, heading and bold marks, thousands separators (`,`
/// `_` `'`) dropped. None when no line states one.
pub fn estimate(plan: &str) -> Option<i64> {
    let marks = |c: char| matches!(c, '-' | '*' | '#' | '>') || c.is_whitespace();
    let separator = |c: char| matches!(c, ',' | '_' | '\'');
    plan.lines().find_map(|l| {
        let l = l.trim_start_matches(marks).to_lowercase();
        let n = l.strip_prefix(ESTIMATE)?.trim_start_matches(marks);
        let n = n
            .chars()
            .take_while(|&c| c.is_ascii_digit() || separator(c));
        n.filter(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .ok()
    })
}

/// A state or input the plan says its change must survive, and how it is
/// shown: `test`, `run`, or `hand` with `why` neither can show it.
#[derive(Debug, Serialize)]
pub struct Case {
    pub id: String,
    pub how: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The plan's cases: each line that starts `case <id> (<how>)`, past list,
/// heading and bold marks, `<id>` letters, digits, `-`, `_` and `.` (in
/// backticks or not, lowercased), `<how>` `test`, `run` or `hand: <why>`
/// up to the first `)`. A line with another `how`, or a `hand` with no
/// reason, is not read.
pub fn cases(plan: &str) -> Vec<Case> {
    let marks = |c: char| matches!(c, '-' | '*' | '#' | '>') || c.is_whitespace();
    let named = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    plan.lines()
        .filter_map(|l| {
            let l = l.trim_start_matches(marks);
            let rest = l.get(..5).filter(|w| w.eq_ignore_ascii_case("case "))?;
            let (id, rest) = l[rest.len()..].split_once('(')?;
            let id = id.trim().trim_matches('`').to_lowercase();
            let (how, _) = rest.split_once(')')?;
            let (how, why) = match how.split_once(':') {
                Some((how, why)) => (how, Some(why.trim())),
                None => (how, None),
            };
            let how = match (how.trim().to_lowercase().as_str(), why) {
                ("test", None) => "test",
                ("run", None) => "run",
                ("hand", Some(why)) if !why.is_empty() => "hand",
                _ => return None,
            };
            (!id.is_empty() && id.chars().all(named)).then(|| Case {
                id,
                how,
                why: why.map(str::to_string),
            })
        })
        .collect()
}

/// The reason of a plan stored as a skipped `plan_check`, before #650.
pub const NO_SESSION: &str = "no_session";

/// `check run plan`: the
/// plan written to `store` and one [`EVENT_CHECK`], its `plan_ref`, `estimate`
/// and `cases`, which the review and `verify`'s cases read.
pub fn keep(
    ledger: &Ledger,
    actor: &Actor,
    mut input: RunInput,
    hash: &str,
    plan: &Kept,
    store: &Evidence,
) -> Checked<Recorded> {
    store.write(plan)?;
    input.check = EVENT_CHECK.into();
    input.profile = Some(hash.into());
    input.fields = Map::from_iter([
        ("plan_ref".into(), json!(plan.stored.hash)),
        ("estimate".into(), json!(estimate(&plan.text))),
        ("cases".into(), json!(cases(&plan.text))),
    ]);
    let key = ledger.tree_key(&input, &plan.stored.hash)?;
    ledger.finish_run(actor, &input, true, &key)
}

#[cfg(test)]
mod tests {
    use super::estimate;

    #[test]
    fn the_estimate_line() {
        for (plan, want) in [
            ("Estimated added code lines: 900", Some(900)),
            (
                "intro\n- estimated added code lines: 150 (tests aside)",
                Some(150),
            ),
            ("## Estimated added code lines: **240**", Some(240)),
            (
                "> ESTIMATED ADDED CODE LINES:  12\nEstimated added code lines: 99",
                Some(12),
            ),
            (
                "Estimated added code lines: 1,200 (tests aside)",
                Some(1200),
            ),
            ("Estimated added code lines: about 300", None),
            ("Size: 300 lines", None),
            ("", None),
        ] {
            assert_eq!(estimate(plan), want, "{plan:?}");
        }
    }
}
