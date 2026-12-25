//! `chaperone merge`, who may run it or approve, and the risk tier `check run diff` gives a commit.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::IsTerminal;
use std::path::Path;

use chaperone_core::checks::THREADS_WAIVER;
use chaperone_core::git::ChangedFile;
use chaperone_core::ledger::{self, Actor, Ledger, Refusal};
use chaperone_core::merge::{self, Done};
use chaperone_core::risk::{Risk, Tier, orchestrates};
use chaperone_core::tidy;
use chaperone_core::work::{DEPLOY, Mark, OVERLAP, deploy_order};
use chaperone_graph::{RiskRules, glob};
use serde_json::{Value, json};

use crate::checks::{lane_pipeline, refuse, run_diff};
use crate::cli::ActorArgs;
use crate::output::{CliError, Outcome};
use crate::work::one;

/// Files that are high risk whatever the base profile's `[risk]` says.
const ALWAYS_HIGH: [&str; 2] = [".github/workflows/**", ".chaperone/**"];
/// The test changes that make a commit at least medium risk; the rest, which weaken a test, high.
const CHANGED_ONLY: [&str; 2] = ["assertion_changed", "snapshot_changed"];

/// Set in the sessions lanes and orchestrators run in.
pub const SESSION_MARKERS: [&str; 2] = ["CHAPERONE_WORK", "CHAPERONE_ORCHESTRATOR"];

/// Set for the chaperone run over ssh: it asks no further machine.
pub const LOCAL: &str = "CHAPERONE_LOCAL";

fn in_session(marker: &str) -> bool {
    std::env::var_os(marker).is_some()
}

pub fn approves(work: i64) -> Result<(), Refusal> {
    let named = ActorArgs::default().resolve();
    if named == Actor::default() && !SESSION_MARKERS.into_iter().any(in_session) {
        return Ok(());
    }
    Err(Refusal::InvalidInput(format!(
        "only the owner approves a merge, and this is an agent's session: they run `chaperone \
         approve --work {work}` in a terminal of their own"
    )))
}

/// Set over ssh, which has no terminal: another machine's chaperone runs this one.
pub fn from_another() -> bool {
    std::env::var_os(LOCAL).is_some()
}

pub fn typed(work: i64) -> Result<(), Refusal> {
    if std::io::stdin().is_terminal() || from_another() {
        return Ok(());
    }
    Err(Refusal::InvalidInput(format!(
        "an approval is typed in a terminal, and this input is none: the owner runs `chaperone \
         approve --work {work}` in one"
    )))
}

impl ActorArgs {
    /// A spawned session that lost its names is refused, never the owner.
    pub fn or_owner(&self) -> Result<Actor, Refusal> {
        let spawned = SESSION_MARKERS.into_iter().any(in_session);
        let actor = match self.resolve() {
            Actor {
                agent: None,
                session: None,
            } if !spawned => Actor {
                agent: Some("owner".into()),
                session: Some("cli".into()),
            },
            actor => actor,
        };
        actor.check().map(|()| actor)
    }

    /// In a session chaperone started, its marker decides, whatever the flags say.
    pub fn merges(&self, by: Option<String>) -> Result<(Actor, Option<String>), Refusal> {
        let [lane, orchestrator] = SESSION_MARKERS.map(in_session);
        if orchestrator {
            let who = ActorArgs::default().or_owner()?;
            return Ok((who, Some("orchestrator".into())));
        }
        if lane {
            return Err(Refusal::InvalidInput(
                "a lane's session merges nothing: the owner does, with `chaperone merge` in a \
                 terminal of their own"
                    .into(),
            ));
        }
        Ok((self.or_owner()?, by))
    }
}

/// `merge`: [`merge::merge`] of the lane's PR, then its `rating`.
/// For an orchestrator the diff is measured first, so a `[risk]` the base
/// changed since the lane was verified holds; the same one replays.
#[allow(clippy::too_many_arguments)]
pub fn merge(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    head: Option<String>,
    rating: Option<String>,
    despite: Option<&str>,
    by: Option<&str>,
    actor: &Actor,
) -> Result<Outcome, CliError> {
    ledger.orchestrator_holds(actor, by, work)??;
    if despite.is_some() && orchestrates(actor, by) {
        let why = "only the owner merges over people's unresolved threads";
        return Err(refuse(why.into()));
    }
    let item = ledger.work_get(work, &ledger.now()?)??;
    let pr = item
        .pr_ref
        .clone()
        .ok_or_else(|| refuse(format!("work item {work} has no PR")))?;
    if orchestrates(actor, by) {
        let _lock = ledger::lock_lane(db, work)??;
        let gates = ledger.lane_page(work)?.gates;
        let handed = gates.and_then(|g| g.head).unwrap_or_default();
        if let Outcome::One(rec) = run_diff(ledger, db, work, actor)?
            && let Some(tip) = rec["payload"]["head_sha"].as_str()
            && !tip.starts_with(&handed)
        {
            return Err(refuse(format!(
                "the lane's branch is at {tip}, past its handoff's {handed}, so its risk cannot be \
                 measured: only the owner merges it, with `chaperone merge --work {work}`"
            )));
        }
    }
    let tidies = tidy::plan(lane_pipeline(&item)?).map_err(refuse)?.is_some();
    let warnings = RefCell::new(Vec::new());
    let held = |head: &str| {
        let open = crate::lanes::open_threads(&pr);
        let (people, bots) = open.map_err(|e| format!("the PR's review threads: {e}"))?;
        if tidies && !bots.is_empty() {
            return Err(format!(
                "comment or doc findings of review bots are open on the PR; fix each or answer why \
                 it is wrong, and resolve its thread: {}",
                bots.join("; ")
            ));
        }
        if !people.is_empty() && despite.is_none() {
            return Err(format!(
                "review threads of people are unresolved on the PR: {}; answer and resolve each, or \
                 the owner merges over them with `--despite-threads <why>`",
                people.join("; ")
            ));
        }
        let deploy = deploy_order(ledger, work, head).map_err(|e| e.to_string())?;
        let rows = [
            (OVERLAP, crate::lanes::overlap(Some(&pr))),
            (DEPLOY, deploy),
        ];
        let warned = rows.iter().flat_map(|(name, rows)| {
            let rows = rows.iter().filter(|r| r.mark == Mark::Unchecked);
            rows.map(move |r| format!("{name}: {}", r.text))
        });
        warnings.borrow_mut().extend(warned);
        if let Some(why) = despite.filter(|_| !people.is_empty()) {
            let n = Some(people.len() as i64);
            merge::done(ledger.limit_waive(actor, work, head, THREADS_WAIVER, n, why))?;
        }
        Ok(())
    };
    let (gh, herdr, head) = (OsStr::new("gh"), OsStr::new("herdr"), head.as_deref());
    let from = "chaperone merge";
    let merged = merge::merge(ledger, actor, gh, herdr, work, &pr, head, by, from, &held)
        .map_err(CliError::Internal)?
        .map_err(refuse)?;
    let Some(merged) = merged else {
        return one(
            json!({"work_id": work, "pr": pr, "merge_sha": null, "done_by": "queued",
            "told": false, "tell_error": null, "rating": null, "warnings": warnings.take()}),
        );
    };
    let (done_by, told, tell_error, stopped) = match merged.done {
        Done::Was => ("already", false, None, None),
        Done::HandedOff(stopped) => ("merge", false, None, stopped),
        Done::ByLane(told) => ("lane", told.is_ok(), told.err(), None),
    };
    if let Some(rating) = &rating {
        ledger.lane_rate(actor, work, rating, None)??;
    }
    let mut out = json!({"work_id": work, "pr": pr, "merge_sha": merged.sha, "done_by": done_by,
        "told": told, "tell_error": tell_error, "rating": rating, "warnings": warnings.take()});
    crate::work::put_stopped(&mut out, stopped);
    one(out)
}

/// The tier of a commit that changes `files` and does `changes` to tests
/// its base had, by the base profile's `[risk]`. High wins over low; a
/// commit is low only when every file it changes is.
pub(crate) fn risk(files: &[ChangedFile], changes: &[Value], rules: Option<&RiskRules>) -> Risk {
    let (low, high) = rules.map_or((&[][..], &[][..]), |r| (&r.low, &r.high));
    let is = |f: &ChangedFile, globs: &[String]| globs.iter().any(|g| glob(g, &f.path));
    let always = |f: &&ChangedFile| ALWAYS_HIGH.iter().any(|g| glob(g, &f.path));
    let mut weakened = changes
        .iter()
        .filter(|c| !CHANGED_ONLY.iter().any(|k| c["kind"] == *k));
    let test = |c: &Value| {
        let kind = c["kind"].as_str().unwrap_or_default();
        format!("{kind} in {}", c["path"])
    };
    let (tier, why) = if let Some(f) = files.iter().find(always) {
        (Tier::High, format!("{:?} is always high", f.path))
    } else if let Some(f) = files.iter().find(|f| is(f, high)) {
        (Tier::High, format!("{:?} is in [risk] high", f.path))
    } else if let Some(c) = weakened.next() {
        (Tier::High, test(c))
    } else if let Some(c) = changes.first() {
        (Tier::Medium, test(c))
    } else if let Some(f) = files.iter().find(|f| !is(f, low)) {
        (Tier::Medium, format!("{:?} is not in [risk] low", f.path))
    } else if files.is_empty() {
        (Tier::Medium, "no file changed".into())
    } else {
        (Tier::Low, "every file is in [risk] low".into())
    };
    Risk {
        tier,
        why,
        orchestrator: rules.map_or(Tier::Low, |r| r.orchestrator),
    }
}
