//! The plain-words text the merge page starts with (#531). No gate reads it.

use std::io;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::checks::{BODY_CHARS, NOTE_CHARS, Recorded, RunInput};
use crate::ledger::{Actor, Checked, Evidence, Ledger, LedgerError};
use crate::pipeline;
use crate::review::{self, Agents, PROMPT_DIFF_BYTES, Planned, cut, fenced};
use crate::work::{CI, MergePage, PEOPLE, WHAT};

pub const CHECK: &str = "explain";

/// The current pipeline's, whatever the lane's: a lane on an older one gets a text too.
pub fn plan() -> Result<Planned<'static>, String> {
    review::planned(pipeline::current(), CHECK, CHECK)
}

/// Whether lane `work` has a text about commit `head`.
pub fn written(ledger: &Ledger, work: i64, head: &str) -> Result<bool, LedgerError> {
    Ok(ledger.conn().query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
           AND json_extract(payload_json, '$.check') = ?2
           AND json_extract(payload_json, '$.outcome') = 'ran'
           AND json_extract(payload_json, '$.head_sha') = ?3)",
        params![work, CHECK, head],
        |r| r.get(0),
    )?)
}

/// What the session is given of the change.
pub struct Given<'a> {
    pub goal: &'a str,
    pub page: &'a MergePage,
    pub base: &'a str,
    pub diff: &'a str,
    /// The paths the base branch's `REVIEW.md` skips.
    pub skipped: &'a [String],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Said {
    changes: String,
    risks: String,
    look_at: String,
    merge: String,
    why: String,
}

fn said(out: Value) -> Result<Said, String> {
    let mut said: Said =
        serde_json::from_value(out).map_err(|e| format!("not a plain-words answer: {e}"))?;
    let texts = [
        &mut said.changes,
        &mut said.risks,
        &mut said.look_at,
        &mut said.why,
    ];
    for text in texts {
        *text = cut(&one_line(text), BODY_CHARS);
        if text.is_empty() {
            return Err("a plain-words answer with an empty part".into());
        }
    }
    Ok(said)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn schema() -> Value {
    let word = json!({"type": "string"});
    json!({"type": "object", "additionalProperties": false,
        "required": ["changes", "risks", "look_at", "merge", "why"],
        "properties": {"changes": word, "risks": word, "look_at": word,
            "merge": {"type": "string", "enum": ["yes", "no"]}, "why": word}})
}

fn checked(page: &MergePage) -> String {
    let unread = [WHAT, CI, PEOPLE];
    let sections = page.sections.iter();
    let sections = sections.filter(|s| !unread.contains(&s.name.as_str()));
    sections
        .map(|s| {
            let rows = s.rows.iter();
            let rows = rows.map(|r| format!("- {:?}: {}\n", r.mark, r.text));
            format!("{}\n{}\n", s.name, rows.collect::<String>())
        })
        .collect()
}

pub fn record(
    ledger: &Ledger,
    actor: &Actor,
    mut input: RunInput,
    planned: &Planned<'_>,
    agents: &Agents<'_>,
    given: &Given<'_>,
    store: &Evidence,
) -> Checked<Recorded> {
    let diff = review::without(given.diff, given.skipped);
    let shown = review::whole_lines(&diff, PROMPT_DIFF_BYTES);
    let diff_cut = shown.len() < diff.len();
    let change = format!(
        "## What was checked\n\n{}\n## The diff\n\n{}{}",
        fenced("", &checked(given.page)),
        if diff_cut {
            "It was too long to show whole: this is its start. Say that you did not see the rest.\n\n"
        } else {
            ""
        },
        fenced("diff", shown)
    );
    let prompt = review::prompt(planned, given.goal, &Value::Null, &change);
    let dir = std::env::temp_dir();
    let session = review::one(planned, agents, &dir, prompt, &schema(), store, said)?;
    if let Err(r) = review::usage(ledger, actor, input.work, CHECK, &session)? {
        return Ok(Err(r));
    }
    input.fields.extend([
        ("base".into(), json!(given.base)),
        ("diff_cut".into(), json!(diff_cut)),
        ("session".into(), session.session()),
    ]);
    match &session.outcome {
        Ok(said) => {
            let text = serde_json::to_value(said).map_err(io::Error::other)?;
            input.fields.insert("text".into(), text);
            let key = ledger.tree_key(&input, CHECK)?;
            ledger.finish_run(actor, &input, true, &key)
        }
        Err(why) => failed(ledger, actor, input, why),
    }
}

/// That no text was written, and `why`.
pub fn failed(ledger: &Ledger, actor: &Actor, mut input: RunInput, why: &str) -> Checked<Recorded> {
    let why = cut(&one_line(why), NOTE_CHARS);
    input.fields.insert("reason".into(), json!("no_answer"));
    input.fields.insert("error".into(), json!(why));
    let key = ledger.tree_key(&input, CHECK)?;
    ledger.finish_run(actor, &input, false, &key)
}
