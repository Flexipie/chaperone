//! What the processes on one machine share of GitHub, in files beside the ledger: how long its
//! limit on the login lasts, and recent answers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::child;
use crate::ledger::{lock_path, replace};

const LIMITS: &str = ".github-limit";
const ANSWERS: &str = ".github-read";
const RESET_TIMEOUT: Duration = Duration::from_secs(10);
/// GitHub's window is an hour: a later end is a broken file or clock.
const LONGEST: u64 = 2 * 60 * 60;
const FIRST_WAIT: u64 = 2 * 60;
const LAST_WAIT: u64 = 10 * 60;
const USED_UP: &str = "GitHub's hourly limit is used up";
const REFUSES: &str = "GitHub refuses calls over its limit";

static LEDGER: OnceLock<PathBuf> = OnceLock::new();
static WRITES: Mutex<()> = Mutex::new(());

/// GitHub counts the two apart, each with its own reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    Graphql,
    /// REST, as `gh api rate_limit` names it.
    Core,
}

impl Api {
    /// None for a command that is not `gh` or that no limit holds.
    pub(crate) fn of(cmd: &Command) -> Option<Api> {
        if Path::new(cmd.get_program()).file_name()? != "gh" {
            return None;
        }
        let args: Vec<_> = cmd.get_args().take(2).collect();
        match (args.first()?.to_str()?, args.get(1)?.to_str()?) {
            ("auth", _) | ("api", "rate_limit") => None,
            ("api", "graphql") => Some(Api::Graphql),
            ("api", _) => Some(Api::Core),
            _ => Some(Api::Graphql),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Wait {
    /// Seconds since the epoch.
    until: u64,
    /// Refusals in a row whose reset GitHub did not say; 0 when it did.
    unknown: u32,
}

impl Wait {
    fn is_on(&self) -> bool {
        (1..=LONGEST).contains(&self.until.saturating_sub(now()))
    }

    fn says(&self) -> String {
        let minutes = self.until.div_ceil(60);
        let at = format!("{:02}:{:02} UTC", minutes / 60 % 24, minutes % 60);
        match self.unknown {
            0 => format!("{USED_UP}, it resets at {at}"),
            _ => format!("{REFUSES}, and when that ends is not known: next try at {at}"),
        }
    }
}

type Waits = BTreeMap<Api, Wait>;

/// Without it nothing is kept or shared.
pub fn beside(ledger: &Path) {
    let _ = LEDGER.set(ledger.to_path_buf());
}

/// In GitHub's words or in this module's.
pub fn is_limit(said: &str) -> bool {
    let lower = said.to_lowercase();
    lower.contains("rate limit") && lower.contains("exceeded")
        || [USED_UP, REFUSES].iter().any(|ours| said.contains(ours))
}

/// Why nothing may be asked of `api` now.
pub fn waits(api: Api) -> Option<String> {
    let wait = kept::<Waits>(LIMITS).remove(&api)?;
    wait.is_on().then(|| wait.says())
}

/// GitHub refused a call to `api`: how long everyone waits, and why.
pub fn refused(api: Api) -> String {
    let _one = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    let mut all = kept::<Waits>(LIMITS);
    let last = all.get(&api);
    if let Some(on) = last.filter(|w| w.is_on()) {
        return on.says();
    }
    let unknown = last.map_or(0, |w| w.unknown) + 1;
    let wait = match reset(api) {
        Some(until) => Wait { until, unknown: 0 },
        None => Wait {
            until: now() + (FIRST_WAIT * u64::from(unknown)).min(LAST_WAIT),
            unknown,
        },
    };
    let says = wait.says();
    all.insert(api, wait);
    keep(LIMITS, &json!(all));
    says
}

pub(crate) fn answered(api: Api) {
    let over = |all: &Waits| all.get(&api).is_some_and(|w| !w.is_on());
    if !over(&kept(LIMITS)) {
        return;
    }
    let _one = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    let mut all = kept::<Waits>(LIMITS);
    if over(&all) {
        all.remove(&api);
        keep(LIMITS, &json!(all));
    }
}

/// GitHub also refuses with points left, by a limit whose end it does not say (r84).
fn reset(api: Api) -> Option<u64> {
    let mut gh = Command::new("gh");
    gh.args(["api", "rate_limit"])
        .current_dir(std::env::temp_dir());
    let done = child::run(&mut gh, Instant::now() + RESET_TIMEOUT, 1 << 20).ok()?;
    let said: Value = serde_json::from_slice(&done.out).ok()?;
    let of = &said["resources"][json!(api).as_str()?];
    let until = of["reset"].as_u64().filter(|_| of["remaining"] == 0)?;
    let wait = Wait { until, unknown: 0 };
    wait.is_on().then_some(until)
}

/// The answer to `query` that any process read at most `max_age` seconds ago, and its age.
pub fn shared(query: &str, max_age: u64) -> Option<(Value, u64)> {
    let (at, answer) = kept::<BTreeMap<String, (u64, Value)>>(ANSWERS).remove(query)?;
    let age = now().checked_sub(at).filter(|age| *age <= max_age)?;
    Some((answer, age))
}

/// Drops what is older than `max_age`.
pub fn share(query: &str, answer: &Value, max_age: u64) {
    let _one = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    let (mut all, now) = (kept::<BTreeMap<String, (u64, Value)>>(ANSWERS), now());
    all.retain(|_, (at, _)| now.checked_sub(*at).is_some_and(|age| age <= max_age));
    all.insert(query.into(), (now, answer.clone()));
    keep(ANSWERS, &json!(all));
}

fn kept<T: DeserializeOwned + Default>(suffix: &str) -> T {
    let read = |ledger: &PathBuf| std::fs::read(lock_path(ledger, suffix)).ok();
    let text = LEDGER.get().and_then(read).unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

fn keep(suffix: &str, value: &Value) {
    if let Some(ledger) = LEDGER.get() {
        let _ = replace(&lock_path(ledger, suffix), value);
    }
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs()
}
