//! Which open lanes change the same files, and the order their PRs merge in
//! (#542). Both come from the ledger: each lane's newest diff check, and what
//! the repo's orchestrator decided.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;

use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;

use crate::ledger::{Evidence, Ledger, LedgerError};
use crate::queue::MERGED;

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Changed {
    pub path: String,
    /// None: git counts no lines in it.
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

impl Changed {
    fn lines(&self) -> u64 {
        self.added.unwrap_or(0) + self.removed.unwrap_or(0)
    }
}

impl fmt::Display for Changed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match (self.added, self.removed) {
            (Some(added), Some(removed)) => write!(f, "+{added} -{removed}"),
            _ => f.write_str("binary"),
        }
    }
}

/// What a lane's newest diff check measured.
#[derive(Debug)]
pub struct Measured {
    pub head: String,
    /// An error when the evidence store cannot give the list.
    pub files: io::Result<Vec<Changed>>,
    /// The store kept only the end of the list.
    pub cut: bool,
}

/// The files two lanes both change, as each of them changes it.
#[derive(Debug, PartialEq)]
pub struct Shared<'a> {
    /// The lanes' places in the list given.
    pub lanes: (usize, usize),
    pub files: Vec<(&'a Changed, &'a Changed)>,
}

/// Each pair of `lanes` that change the same files. The pair, and in it the
/// file, where the lane that changes less changes the most lines comes first.
pub fn shared<'a>(lanes: &[&'a [Changed]]) -> Vec<Shared<'a>> {
    let least = |(a, b): &(&Changed, &Changed)| a.lines().min(b.lines());
    let mut pairs = Vec::new();
    for (i, a) in lanes.iter().enumerate() {
        let ours: HashMap<&str, &Changed> = a.iter().map(|f| (&*f.path, f)).collect();
        for (j, b) in lanes.iter().enumerate().skip(i + 1) {
            let both = b.iter().filter_map(|f| Some((*ours.get(&*f.path)?, f)));
            let mut files: Vec<_> = both.collect();
            files.sort_by_key(|f| std::cmp::Reverse(least(f)));
            if !files.is_empty() {
                let lanes = (i, j);
                pairs.push(Shared { lanes, files });
            }
        }
    }
    pairs.sort_by_key(|p| std::cmp::Reverse(p.files.iter().map(least).sum::<u64>()));
    pairs
}

/// `first`'s PR merges before `then`'s; each is a work id and its key.
#[derive(Clone, Debug)]
pub struct MergeOrder {
    pub first: (i64, String),
    pub then: (i64, String),
    pub why: String,
}

impl MergeOrder {
    fn same_pair(&self, o: &MergeOrder) -> bool {
        let (a, b) = (self.first.0, self.then.0);
        (a, b) == (o.first.0, o.then.0) || (b, a) == (o.first.0, o.then.0)
    }
}

/// What `orders` say of lane `work`, and whether it merges first.
pub fn said(orders: &[MergeOrder], work: i64) -> Option<(bool, String)> {
    let mut of: Vec<_> = orders.iter().filter(|o| o.then.0 == work).collect();
    let first = of.is_empty();
    if first {
        of.extend(orders.iter().filter(|o| o.first.0 == work));
    }
    if of.is_empty() {
        return None;
    }
    let other = |o: &&MergeOrder| if first { &o.then.1 } else { &o.first.1 }.clone();
    let names = of.iter().map(other).collect::<Vec<_>>().join(", ");
    let mut whys: Vec<&str> = of.iter().map(|o| &*o.why).collect();
    whys.dedup();
    let whys = whys.join("; ");
    Some(match first {
        true => (true, format!("merge this first, before {names}: {whys}")),
        false => (false, format!("merge {names} before this: {whys}")),
    })
}

pub(crate) fn circular(mut orders: Vec<MergeOrder>, new: Vec<MergeOrder>, work: i64) -> bool {
    orders.retain(|o| !new.iter().any(|n| n.same_pair(o)));
    orders.extend(new);
    let (mut next, mut seen) = (vec![work], HashSet::new());
    while let Some(at) = next.pop() {
        for o in orders.iter().filter(|o| o.first.0 == at) {
            if o.then.0 == work {
                return true;
            }
            if seen.insert(o.then.0) {
                next.push(o.then.0);
            }
        }
    }
    false
}

pub(crate) fn merge_orders(conn: &Connection) -> Result<Vec<MergeOrder>, LedgerError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT lanes.id, coalesce(lanes.source_id, 'work ' || lanes.id),
           coalesce(json_extract(e.payload_json, '$.merge_before'), '[]'),
           coalesce(json_extract(e.payload_json, '$.merge_after'), '[]'),
           coalesce(json_extract(e.payload_json, '$.why'), '')
         FROM lanes LEFT JOIN events e
           ON e.idempotency_key > 'decided:ready:' || lanes.id || ':'
             AND e.idempotency_key < 'decided:ready:' || lanes.id || ';'
         WHERE lanes.status NOT IN ('queued', 'done', 'cancelled') AND NOT {MERGED}
         ORDER BY e.id"
    ))?;
    type Row = (i64, String, String, String, String);
    let rows: Vec<Row> = stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let open: HashMap<i64, &String> = rows.iter().map(|r| (r.0, &r.1)).collect();
    let mut orders: Vec<MergeOrder> = Vec::new();
    for (id, _, before, after, why) in &rows {
        let ids = |list: &str| serde_json::from_str::<Vec<i64>>(list).map_err(io::Error::other);
        let before = ids(before)?.into_iter().map(|b| (*id, b));
        let after = ids(after)?.into_iter().map(|a| (a, *id));
        for (first, then) in before.chain(after) {
            let named = |id: i64| Some((id, open.get(&id)?.to_string()));
            let (Some(first), Some(then)) = (named(first), named(then)) else {
                continue;
            };
            let why = why.clone();
            let order = MergeOrder { first, then, why };
            orders.retain(|o| !o.same_pair(&order));
            orders.push(order);
        }
    }
    Ok(orders)
}

impl Ledger {
    /// The orders in force: both lanes are open and unmerged, and no later
    /// decision is about the same two.
    pub fn merge_orders(&self) -> Result<Vec<MergeOrder>, LedgerError> {
        merge_orders(self.conn())
    }

    /// None when no diff check of the lane ran yet.
    pub fn lane_files(&self, store: &Evidence, work: i64) -> Result<Option<Measured>, LedgerError> {
        let sql = "SELECT json_extract(payload_json, '$.head_sha'),
                     coalesce(json_extract(payload_json, '$.evidence_ref'), ''),
                     coalesce(json_extract(payload_json, '$.files_truncated'), 0)
                   FROM events WHERE lane_id = ?1 AND kind = 'check.finished'
                     AND json_extract(payload_json, '$.check') = 'diff'
                     AND json_extract(payload_json, '$.producer.kind') = 'harness'
                   ORDER BY id DESC LIMIT 1";
        let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?));
        let newest = self.conn().query_row(sql, [work], row).optional()?;
        Ok(newest.map(|(head, evidence, cut)| {
            let files = store.get(&evidence).and_then(|list| {
                let partial_lines = usize::from(cut);
                let lines = list.lines().skip(partial_lines);
                let files = lines.map(|l| serde_json::from_str(l).map_err(io::Error::other));
                files.collect()
            });
            Measured { head, files, cut }
        }))
    }
}
