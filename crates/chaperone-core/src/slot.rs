//! The machine's heavy-job slots: files in one directory every repo and
//! ledger shares, each held by an OS file lock the kernel releases when its
//! holder dies, so no crash leaves the queue stuck. Waiters queue first come
//! first served by ticket; only the first live one takes a free slot.

use std::fs::File;
use std::io::{Read, Seek, Write};
use std::num::NonZeroU32;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::ledger::{LedgerError, Refusal};

/// Slots when the directory has no `limit` file.
pub const DEFAULT_LIMIT: NonZeroU32 = NonZeroU32::new(2).unwrap();
/// A wait past this is a long wait: said once, and marked in the list.
pub const LONG_WAIT: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_millis(200);

/// Who holds or waits for a slot, as its file holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub lane: String,
    pub command: String,
    pub pid: u32,
    pub since_ms: u64,
    /// One slot at a time per repo; none is never held back by a repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

impl Entry {
    /// This process, from now.
    pub fn new(lane: String, command: String) -> Self {
        Entry {
            lane,
            command,
            pid: std::process::id(),
            since_ms: now_ms(),
            repo: None,
        }
    }
}

/// The slots held, by number, and the live waiters in queue order.
#[derive(Debug, Default, PartialEq)]
pub struct Queue {
    pub held: Vec<(u32, Entry)>,
    pub waiting: Vec<Entry>,
}

impl Queue {
    /// The line a waiter for `entry` says: whom it waits for, and since
    /// [`LONG_WAIT`] when `long`.
    pub fn waiting_line(&self, entry: &Entry, long: bool) -> String {
        let who = |e: &Entry| match &e.repo {
            Some(repo) => format!("{} `{}` on {repo}", e.lane, e.command),
            None => format!("{} `{}`", e.lane, e.command),
        };
        let held: Vec<_> = self.held.iter().map(|(_, e)| who(e)).collect();
        let mut line = format!(
            "chaperone: {} waits for a heavy slot{}{}, held by {}",
            entry.lane,
            match &entry.repo {
                Some(repo) => format!(" (one at a time on {repo})"),
                None => String::new(),
            },
            if long { " for 10 minutes or more" } else { "" },
            if held.is_empty() {
                "none".into()
            } else {
                held.join(", ")
            }
        );
        if !self.waiting.is_empty() {
            let ahead: Vec<_> = self.waiting.iter().map(who).collect();
            line += &format!("; behind {}", ahead.join(", "));
        }
        line
    }

    /// Whether `entry` may take a free slot: its repo holds none, and each
    /// live waiter ahead of it is held back by its own repo.
    fn takes(&self, entry: &Entry) -> bool {
        let busy = |e: &Entry| e.repo.is_some() && self.held.iter().any(|(_, h)| h.repo == e.repo);
        !busy(entry) && self.waiting.iter().all(busy)
    }
}

/// A held slot: freed when this is dropped or the process ends.
#[derive(Debug)]
pub struct Held {
    pub n: u32,
    /// The limit it was taken under.
    pub limit: NonZeroU32,
    _lock: File,
}

/// `dir/limit`, else [`DEFAULT_LIMIT`]: a whole number of 1 or more.
pub fn limit(dir: &Path) -> Result<Result<NonZeroU32, Refusal>, LedgerError> {
    let path = dir.join("limit");
    match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ok(DEFAULT_LIMIT)),
        Err(e) => Err(e.into()),
        Ok(text) => Ok(text.trim().parse().map_err(|_| {
            Refusal::InvalidInput(format!(
                "{} must be a whole number of 1 or more, not {text:?}",
                path.display()
            ))
        })),
    }
}

/// Waits its turn for a slot in `dir`, below its [`limit`] read again on
/// each try and while a slot is held for its repo, then holds it for
/// `entry`, since the time it is taken. `waiting` is told the queue each
/// time those holding or ahead change, and with `true` once after
/// [`LONG_WAIT`].
pub fn take(
    dir: &Path,
    entry: &Entry,
    mut waiting: impl FnMut(&Queue, bool),
) -> Result<Result<Held, Refusal>, LedgerError> {
    std::fs::create_dir_all(dir)?;
    let (mine, ticket) = enqueue(dir, entry)?;
    let mut told = None;
    let mut long = false;
    loop {
        let limit = match limit(dir)? {
            Ok(limit) => limit,
            Err(refused) => return Ok(Err(refused)),
        };
        // Waiters first: a taker writes its slot entry before it drops its
        // wait file, so it is seen in one or the other.
        let ahead = live_waiters(dir, &ticket)?;
        let queue = Queue {
            held: held(dir)?,
            waiting: ahead,
        };
        if queue.takes(entry) && queue.held.len() < limit.get() as usize {
            for n in 0..limit.get() {
                let mut slot = open(&dir.join(format!("slot-{n}")))?;
                if lock(&slot)? {
                    let since_ms = now_ms();
                    let holder = Entry {
                        since_ms,
                        ..entry.clone()
                    };
                    slot.set_len(0)?;
                    slot.write_all(&serde_json::to_vec(&holder).map_err(std::io::Error::from)?)?;
                    std::fs::remove_file(dir.join(&ticket))?;
                    drop(mine);
                    return Ok(Ok(Held {
                        n,
                        limit,
                        _lock: slot,
                    }));
                }
            }
        }
        let waited = now_ms().saturating_sub(entry.since_ms);
        let late = !long && waited >= LONG_WAIT.as_millis() as u64;
        if told.as_ref() != Some(&queue) || late {
            long |= late;
            waiting(&queue, late);
            told = Some(queue);
        }
        std::thread::sleep(POLL);
    }
}

/// The queue as it stands; dead waiters' files are removed.
pub fn list(dir: &Path) -> Result<Queue, LedgerError> {
    if !dir.is_dir() {
        return Ok(Queue::default());
    }
    Ok(Queue {
        held: held(dir)?,
        waiting: live_waiters(dir, "")?,
    })
}

/// Its wait file, under the queue lock: the next ticket of the counter
/// `queue.lock` holds, never one handed out before while the counter
/// lives (and past every wait file left, should it be lost). It is written
/// under a temp name and locked before the rename, so no scanner sees it
/// unlocked while it lives.
fn enqueue(dir: &Path, entry: &Entry) -> Result<(File, String), LedgerError> {
    let mut queue = open(&dir.join("queue.lock"))?;
    queue.lock()?;
    let mut counter = String::new();
    queue.read_to_string(&mut counter)?;
    let waiting = std::fs::read_dir(dir)?.filter_map(|e| {
        e.ok()?
            .file_name()
            .to_str()?
            .strip_prefix("wait-")?
            .parse()
            .ok()
    });
    let last = waiting
        .chain(counter.trim().parse().ok())
        .max()
        .unwrap_or(0u64);
    queue.set_len(0)?;
    queue.rewind()?;
    queue.write_all((last + 1).to_string().as_bytes())?;
    let ticket = format!("wait-{:020}", last + 1);
    let temp = dir.join(format!(".{ticket}"));
    let mut file = open(&temp)?;
    file.try_lock().map_err(std::io::Error::from)?;
    file.set_len(0)?;
    file.write_all(&serde_json::to_vec(entry).map_err(std::io::Error::from)?)?;
    std::fs::rename(&temp, dir.join(&ticket))?;
    drop(queue);
    Ok((file, ticket))
}

/// The live waiters with a ticket before `before` (all of them for ""),
/// in order; a wait file whose lock can be taken has no live waiter.
fn live_waiters(dir: &Path, before: &str) -> Result<Vec<Entry>, LedgerError> {
    let mut names: Vec<String> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("wait-") && (before.is_empty() || n.as_str() < before))
        .collect();
    names.sort();
    let mut live = Vec::new();
    for name in names {
        let path = dir.join(&name);
        let Some(mut file) = open_existing(&path)? else {
            continue;
        };
        if lock(&file)? {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        } else if let Some(entry) = read_entry(&mut file)? {
            live.push(entry);
        }
    }
    Ok(live)
}

/// The slots held, any number left from a higher limit included.
fn held(dir: &Path) -> Result<Vec<(u32, Entry)>, LedgerError> {
    let mut held = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let name = e?.file_name();
        let Some(n) = name
            .to_str()
            .and_then(|n| n.strip_prefix("slot-")?.parse().ok())
        else {
            continue;
        };
        let Some(mut file) = open_existing(&dir.join(&name))? else {
            continue;
        };
        if !lock(&file)? {
            let entry = read_entry(&mut file)?.unwrap_or_else(|| Entry {
                lane: "?".into(),
                command: "?".into(),
                pid: 0,
                since_ms: 0,
                repo: None,
            });
            held.push((n, entry));
        }
    }
    held.sort_by_key(|(n, _)| *n);
    Ok(held)
}

fn open(path: &Path) -> std::io::Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

fn open_existing(path: &Path) -> std::io::Result<Option<File>> {
    match File::options().read(true).write(true).open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        file => file.map(Some),
    }
}

/// Takes the file's lock without waiting: false when another holds it.
fn lock(file: &File) -> std::io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// None while its holder has not written it yet.
fn read_entry(file: &mut File) -> std::io::Result<Option<Entry>> {
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(serde_json::from_str(&text).ok())
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
