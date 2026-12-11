//! The reader thread: its own read-only ledger, polled for
//! `PRAGMA data_version`, and a new snapshot when that changes or the window
//! asks for another lane or the done toggle. The window only draws the last
//! snapshot.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use chaperone_core::checks::LaneFinding;
use chaperone_core::ledger::{Ledger, LedgerError};
use chaperone_core::work::{Gates, HandoffInput, LaneEvent, WorkFilter, WorkItem};
use serde_json::Value;

use crate::words::{self, Line, s};

/// A poll is one pragma on an open connection; a commit shows within this.
const POLL: Duration = Duration::from_millis(500);
const DAY: i64 = 86_400;

/// What the window asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Want {
    pub selected: Option<i64>,
    /// Lanes done in the last day too.
    pub done: bool,
}

/// What the window asks for and the newest read, shared with the thread.
#[derive(Default)]
pub struct Shared {
    pub want: Want,
    pub snap: Option<Result<Snapshot, String>>,
}

pub struct Snapshot {
    pub rows: Vec<Row>,
    pub detail: Option<Detail>,
}

/// One lane in the list.
pub struct Row {
    pub id: i64,
    /// The issue it works, as its source names it (`CORE-5622`, `o/r#7`).
    pub key: Option<String>,
    pub title: String,
    pub repo: String,
    pub status: String,
    pub phase: Option<String>,
    /// Its newest event, seconds since the epoch: `updated_at` misses
    /// checks and attention.
    pub last: Option<i64>,
    /// A question is open or a gate refused it since its last handoff.
    pub flag: bool,
}

/// The selected lane.
pub struct Detail {
    pub item: WorkItem,
    pub handoff: Option<HandoffInput>,
    pub gates: Option<Gates>,
    /// The board's ready rule and why, for a lane not done.
    pub ready: Option<(bool, String)>,
    /// The issue's title and body the lane was given.
    pub issue: Option<(String, String)>,
    /// The spec's decisions for the lane's slice, as written.
    pub decisions: Vec<String>,
    /// Each question asked and its answer.
    pub asks: Vec<(String, Option<String>)>,
    pub plan_findings: Vec<LaneFinding>,
    /// Newest first.
    pub lines: Vec<Line>,
}

/// Starts the reader on `path`; `repaint` wakes the window after each read.
pub fn spawn(path: PathBuf, shared: Arc<Mutex<Shared>>, repaint: impl Fn() + Send + 'static) {
    thread::spawn(move || {
        let mut ledger = None;
        let mut last: Option<(i64, Want)> = None;
        loop {
            if ledger.is_none() {
                match Ledger::open_read_only(&path) {
                    Ok(l) => ledger = Some(l),
                    Err(e) => {
                        shared.lock().unwrap().snap = Some(Err(format!("{}: {e}", path.display())));
                        repaint();
                    }
                }
            }
            if let Some(l) = &ledger {
                let want = shared.lock().unwrap().want;
                match l.data_version() {
                    Ok(v) if last != Some((v, want)) => {
                        let snap = read(l, want, now()).map_err(|e| e.to_string());
                        shared.lock().unwrap().snap = Some(snap);
                        last = Some((v, want));
                        repaint();
                    }
                    Ok(_) => {}
                    Err(e) => {
                        shared.lock().unwrap().snap = Some(Err(e.to_string()));
                        ledger = None;
                        repaint();
                    }
                }
            }
            thread::sleep(POLL);
        }
    });
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// One snapshot: the lanes not done (and with `want.done` those done in
/// the day before `now`), and the selected lane's page.
pub fn read(ledger: &Ledger, want: Want, now: i64) -> Result<Snapshot, LedgerError> {
    let at = ledger.now()?;
    let mut items = list(ledger, &WorkFilter::default(), &at, None)?;
    if want.done {
        let done = WorkFilter {
            status: Some("done".into()),
            ..WorkFilter::default()
        };
        items.extend(list(ledger, &done, &at, Some(now - DAY))?);
    }
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let events = ledger.lane_events(item.id)?;
        rows.push(Row {
            last: events.last().and_then(|e| words::secs(&e.at)),
            flag: flag(&events),
            id: item.id,
            key: item.source_id,
            repo: item.repo_slug.unwrap_or_else(|| "(no repo)".into()),
            title: item.title,
            status: item.status,
            phase: item.phase,
        });
    }
    rows.sort_by(|a, b| a.repo.cmp(&b.repo).then(b.last.cmp(&a.last)));
    let detail = match want.selected {
        Some(id) => detail(ledger, id, &at)?,
        None => None,
    };
    Ok(Snapshot { rows, detail })
}

/// Every page of `filter`, newest activity first, stopping at the first
/// item updated before `since`.
fn list(
    ledger: &Ledger,
    filter: &WorkFilter,
    at: &str,
    since: Option<i64>,
) -> Result<Vec<WorkItem>, LedgerError> {
    let mut out = Vec::new();
    let mut cursor = None;
    loop {
        let page = ledger
            .work_list(filter, 500, cursor.as_deref(), at)?
            .map_err(|r| std::io::Error::other(r.to_string()))?;
        for item in page.items {
            if let (Some(since), Some(t)) = (since, words::secs(&item.updated_at))
                && t < since
            {
                return Ok(out);
            }
            out.push(item);
        }
        match page.next_cursor {
            Some(c) => cursor = Some(c),
            None => return Ok(out),
        }
    }
}

/// The lane's newest attention is a question, or a gate refused it after
/// its newest handoff.
fn flag(events: &[LaneEvent]) -> bool {
    let newest = |f: &dyn Fn(&LaneEvent) -> bool| events.iter().rev().find(|e| f(e)).map(|e| e.id);
    let asked = events
        .iter()
        .rev()
        .find(|e| e.kind == "attention.recorded")
        .is_some_and(|e| s(&e.payload, "type") == "asked");
    let denied = newest(&|e| e.kind == "gate.denied");
    let handed = newest(&|e| e.payload["handoff"].is_object());
    asked || denied > handed
}

fn detail(ledger: &Ledger, id: i64, at: &str) -> Result<Option<Detail>, LedgerError> {
    let Ok(item) = ledger.work_get(id, at)? else {
        return Ok(None);
    };
    let page = ledger.lane_page(id)?;
    let ready = ledger
        .work_board_item(id, at)?
        .map(|b| (b.ready, b.ready_reason));
    let events = ledger.lane_events(id)?;
    let issue = events
        .iter()
        .rev()
        .map(|e| &e.payload["source_text"])
        .find(|t| t.is_object())
        .map(|t| (s(t, "title").to_string(), s(t, "body").to_string()));
    let decisions = match (item.spec_id, &item.source_id) {
        (Some(spec), Some(key)) => match ledger.spec_slice(Some(&spec.to_string()), key, None)? {
            Ok(v) => v.decisions.into_iter().map(|d| d.text).collect(),
            Err(_) => Vec::new(),
        },
        _ => Vec::new(),
    };
    Ok(Some(Detail {
        handoff: page.handoff.map(|h| h.handoff),
        gates: page.gates,
        ready,
        issue,
        decisions,
        asks: asks(&events),
        plan_findings: ledger.plan_findings(id)?,
        lines: words::timeline(&events),
        item,
    }))
}

/// Each `asked` with the `answered` that names it, oldest first.
fn asks(events: &[LaneEvent]) -> Vec<(String, Option<String>)> {
    let note = |p: &Value| format!("{}: {}", s(p, "by"), s(p, "note"));
    let attention = || events.iter().filter(|e| e.kind == "attention.recorded");
    attention()
        .filter(|e| s(&e.payload, "type") == "asked")
        .map(|q| {
            let answer = attention()
                .find(|a| s(&a.payload, "type") == "answered" && a.payload["answers"] == q.id)
                .map(|a| note(&a.payload));
            (note(&q.payload), answer)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use chaperone_core::checks::AttentionInput;
    use chaperone_core::ledger::Actor;
    use chaperone_core::work::{ClaimInput, CreateInput};
    use serde_json::json;

    use super::*;

    #[test]
    fn snapshot_of_a_seeded_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        let w = Ledger::open_and_migrate(&path).unwrap();
        let a = Actor {
            agent: Some("core-1".into()),
            session: Some("s1".into()),
        };
        let create = |title: &str| CreateInput {
            title: title.into(),
            source: Some("issue".into()),
            source_id: Some("o/r#7".into()),
            repo: Some("o/r".into()),
            kind: "code".into(),
            pr_flow: "pr".into(),
            ..CreateInput::default()
        };
        let id = w
            .work_create(&a, &create("a lane"), None, false)
            .unwrap()
            .unwrap()
            .id;
        let claim = ClaimInput {
            source_text: Some(json!({"title": "the issue", "body": "do it", "from": "caller"})),
            ..ClaimInput::default()
        };
        w.work_claim(&a, id, &claim, None, false).unwrap().unwrap();
        let ask = AttentionInput {
            work: id,
            kind: "asked".into(),
            by: "owner".into(),
            reason: Some("question.scope".into()),
            note: Some("which table?".into()),
            ..AttentionInput::default()
        };
        let asked = w.attention_record(&a, &ask).unwrap().unwrap().event_id;
        let other = w
            .work_create(&a, &create("another"), None, false)
            .unwrap()
            .unwrap()
            .id;

        let r = Ledger::open_read_only(&path).unwrap();
        let want = Want {
            selected: Some(id),
            done: false,
        };
        let snap = read(&r, want, now()).unwrap();
        let ids: Vec<(i64, bool)> = snap.rows.iter().map(|r| (r.id, r.flag)).collect();
        assert_eq!(ids, [(other, false), (id, true)]);
        let d = snap.detail.unwrap();
        assert_eq!(d.issue, Some(("the issue".into(), "do it".into())));
        assert_eq!(d.asks, [("owner: which table?".to_string(), None)]);
        assert_eq!(d.lines[0].text, "owner asked: which table?");

        let answer = AttentionInput {
            kind: "answered".into(),
            answers: Some(asked),
            note: Some("the rides one".into()),
            reason: None,
            ..ask
        };
        w.attention_record(&a, &answer).unwrap().unwrap();
        let snap = read(&r, want, now()).unwrap();
        assert!(snap.rows.iter().all(|r| !r.flag));
        let d = snap.detail.unwrap();
        let answered = Some("owner: the rides one".to_string());
        assert_eq!(d.asks, [("owner: which table?".to_string(), answered)]);
    }
}
