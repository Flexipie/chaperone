use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::io::IsTerminal;
use std::path::Path;

use chaperone_core::checks::{FITS, THREADS_WAIVER};
use chaperone_core::git::ChangedFile;
use chaperone_core::glob::glob;
use chaperone_core::ledger::{self, Actor, Ledger, Refusal};
use chaperone_core::merge::{self, Done};
use chaperone_core::risk::{Risk, Tier, orchestrates};
use chaperone_core::standing::Standing;
use chaperone_core::work::{DEPLOY, Mark, OVERLAP, deploy_order};
use serde_json::{Value, json};

use crate::checks::{lane_pipeline, name_stale, refuse, run_diff};
use crate::cli::ActorArgs;
use crate::fits::{Fits, Pair, Pr, default_base, message};
use crate::high_risk;
use crate::output::{CliError, Outcome};
use crate::said;
use crate::work::one;
use crate::worktree::RiskRules;

/// Whatever the base profile's `[risk]` says.
const ALWAYS_HIGH: [&str; 2] = [".github/workflows/**", ".chaperone/**"];
/// What the standing approval never covers, whatever `[standing_merge]` says (#739): what no revert
/// undoes, and the code of the rule itself.
const ONE_WAY: [&str; 12] = [
    ".github/workflows/**",
    ".chaperone/**",
    "**/migrations/**",
    "crates/chaperone-cli/src/high_risk.rs",
    "crates/chaperone-cli/src/merge.rs",
    "crates/chaperone-cli/src/worktree.rs",
    "crates/chaperone-core/src/merge.rs",
    "crates/chaperone-core/src/pipeline/eval.rs",
    "crates/chaperone-core/src/review.rs",
    "crates/chaperone-core/src/risk.rs",
    "crates/chaperone-core/src/standing.rs",
    "pipelines/prompts/high_risk_review.md",
];
const CHANGED_ONLY: [&str; 2] = ["assertion_changed", "snapshot_changed"];

pub const SESSION_MARKERS: [&str; 2] = ["CHAPERONE_WORK", "CHAPERONE_ORCHESTRATOR"];

/// Set over ssh, which asks no further machine.
pub const LOCAL: &str = "CHAPERONE_LOCAL";

/// Set over ssh when the command runs there on the owner's yes alone (#885).
pub const ON_YES: &str = "CHAPERONE_ON_YES";

/// Where the owner typed the answer a machine is told over ssh (#632).
pub const FROM: &str = "CHAPERONE_FROM";

/// [`said::hint`] puts the command before it.
pub const NAMELESS: &str = "came over ssh with no name and no terminal, so chaperone cannot tell \
    whose it is: an agent sets DAISY_AGENT and DAISY_SESSION; the owner types it in a terminal \
    (`ssh -t`)";

fn in_session(marker: &str) -> bool {
    std::env::var_os(marker).is_some()
}

pub fn in_agent_session() -> bool {
    SESSION_MARKERS.into_iter().any(in_session)
}

fn outside_a_session() -> bool {
    ActorArgs::default().resolve() == Actor::default() && !in_agent_session()
}

pub fn typed_from(place: &str) -> Option<String> {
    if from_another() {
        return std::env::var(FROM).ok();
    }
    let owners = outside_a_session() && std::io::stdin().is_terminal();
    owners.then(|| place.into())
}

pub fn approves(work: i64) -> Result<(), Refusal> {
    if outside_a_session() {
        return Ok(());
    }
    Err(Refusal::InvalidInput(format!(
        "only the owner approves a merge, and this is an agent's session: once they said yes in \
         this chat, pass their words, `chaperone approve --work {work} --said \"<their words>\"`{}",
        said::lapsed()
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
        "an approval is typed in a terminal, and this input is none: an agent passes the words \
         the owner typed in its chat, `chaperone approve --work {work} --said \"<their words>\"`"
    )))
}

impl ActorArgs {
    /// A spawned session that lost its names is refused, never the owner. One that also unset the
    /// markers is not stopped (#544).
    pub fn or_owner(&self) -> Result<Actor, Refusal> {
        let actor = self.resolve();
        if actor != Actor::default() || in_agent_session() {
            return actor.check().map(|()| actor);
        }
        // An agent's `ssh <host> chaperone merge` would count as the owner's. A pipe in the owner's
        // own ssh terminal is refused too; a forced one (`ssh -tt`) passes (#682, #691).
        let over_ssh = std::env::var_os("SSH_CONNECTION").is_some() && !from_another();
        if over_ssh && said::owner().is_none() && !std::io::stdin().is_terminal() {
            return Err(Refusal::InvalidInput(NAMELESS.into()));
        }
        Ok(Actor {
            agent: Some("owner".into()),
            session: Some("cli".into()),
        })
    }

    /// In a session chaperone started, its marker decides, whatever the flags say.
    pub fn merges(&self, by: Option<String>) -> Result<(Actor, Option<String>), Refusal> {
        if let Some(owner) = said::owner() {
            return Ok((owner, None));
        }
        let [lane, orchestrator] = SESSION_MARKERS.map(in_session);
        if orchestrator {
            let who = ActorArgs::default().or_owner()?;
            return Ok((who, Some("orchestrator".into())));
        }
        if lane {
            return Err(Refusal::InvalidInput(format!(
                "a lane's session merges nothing on its own: once the owner said yes in this \
                 chat, run it with `--said \"<their words>\"`{}",
                said::lapsed()
            )));
        }
        Ok((self.or_owner()?, by))
    }
}

/// For an orchestrator the diff is measured first, so a `[risk]` the base
/// changed since the lane was verified holds; the same one replays.
/// `say` is told of a proof that takes minutes ([`crate::fits`]); every gate is asked again after
/// it, with the pair it has `proven`.
#[allow(clippy::too_many_arguments)]
pub fn merge(
    ledger: &Ledger,
    db: &Path,
    work: i64,
    head: Option<String>,
    despite: Option<&str>,
    by: Option<&str>,
    actor: &Actor,
    say: &dyn Fn(&str),
    proven: Option<Pair>,
) -> Result<Outcome, CliError> {
    ledger.orchestrator_holds(actor, by, work)??;
    if despite.is_some() && orchestrates(actor, by) {
        let why = "only the owner merges over people's unresolved threads: once they said yes in \
                   this chat, run it with `--said \"<their words>\"`";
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
    lane_pipeline(&item)?;
    let warnings = RefCell::new(Vec::new());
    let held = |head: &str| {
        let approval = ledger.approval(work, &pr, head);
        if orchestrates(actor, by)
            && let Some((_, Some(from))) = approval.map_err(|e| e.to_string())?
        {
            let approved = merge::short(&from.head_sha);
            if default_base(&pr)?.is_none() {
                return Err(format!(
                    "the owner approved {approved}, and the PR no longer targets the repo's \
                     default branch: a new yes is needed"
                ));
            }
            if high_risk::waits(ledger, &item, head).map_err(message)? {
                return Err(format!(
                    "the owner approved {approved}, and the high-risk review has not read the \
                     merge of the base since: you are told once it has"
                ));
            }
            // That review can have ended with a finding while GitHub was read.
            let board = ledger
                .now()
                .and_then(|now| ledger.work_board_item(work, &now));
            if !board.map_err(|e| e.to_string())?.is_some_and(|b| b.ready) {
                return Err(format!(
                    "the lane is no longer ready: `chaperone lane {work}` says why"
                ));
            }
        }
        let gates = ledger.lane_page(work).map_err(|e| e.to_string())?.gates;
        let handed = gates.and_then(|g| g.head).unwrap_or_default();
        let standing = ledger.without_yes((work, &pr), &handed, head);
        if orchestrates(actor, by)
            && standing.map_err(|e| e.to_string())?
            && default_base(&pr)?.is_none()
        {
            return Err(
                "the standing approval does not cover it: the PR does not target the repo's \
                 default branch, which its reviews read it against"
                    .into(),
            );
        }
        let open = crate::lanes::open_threads(&pr);
        let (people, bots) = open.map_err(|e| format!("the PR's review threads: {e}"))?;
        let unseen = said::unseen(&people);
        let people: Vec<_> = people.into_iter().map(|(says, _)| says).collect();
        if !bots.is_empty() {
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
        if !unseen.is_empty() {
            return Err(format!(
                "the owner typed that before these review threads were opened: {}. Tell them what \
                 the threads say, and pass what they type then",
                unseen.join("; ")
            ));
        }
        let deploy = deploy_order(ledger, work, head).map_err(|e| e.to_string())?;
        let rows = [
            (OVERLAP, crate::lanes::overlap(Some(&pr), None)),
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
        // After the merge nothing writes the PR text, and an orchestrator may merge past such a line.
        if let Err(e) = name_stale(ledger, db, &item, &pr, head) {
            let why = format!(
                "a line out of date in a file agents may not edit is not in the PR text: {}",
                message(e)
            );
            if orchestrates(actor, by) {
                return Err(why);
            }
            warnings.borrow_mut().push(why);
        }
        Ok(())
    };
    let ran = Cell::new(None);
    let fits = |head: &str| {
        let (repo, n) = pr.split_once('#').unwrap_or_default();
        let item = &item;
        let open = Pr {
            item,
            repo,
            n,
            head,
        };
        match open.fits(ledger, db, actor, proven.as_ref(), say)? {
            Fits::Yes => Ok(()),
            Fits::Unproven(why) => {
                let why = format!("{FITS}: not proven to build with the base as it is now: {why}");
                warnings.borrow_mut().push(why);
                Ok(())
            }
            Fits::Proved(pair) => {
                ran.set(Some(pair));
                Err("proven to fit the base: every gate is asked again".into())
            }
        }
    };
    let (gh, herdr, to) = (OsStr::new("gh"), OsStr::new("herdr"), head.as_deref());
    let from = "chaperone merge";
    let merged = merge::merge(
        ledger, actor, gh, herdr, work, &pr, to, by, from, &held, &fits,
    );
    if let pair @ Some(_) = ran.take() {
        return merge(ledger, db, work, head, despite, by, actor, say, pair);
    }
    let merged = merged.map_err(CliError::Internal)?.map_err(refuse)?;
    let Some(merged) = merged else {
        return one(
            json!({"work_id": work, "pr": pr, "merge_sha": null, "done_by": "queued",
            "told": false, "tell_error": null, "warnings": warnings.take()}),
        );
    };
    let (done_by, told, tell_error, stopped) = match merged.done {
        Done::Was => ("already", false, None, None),
        Done::HandedOff(stopped) => ("merge", false, None, stopped),
        Done::ByLane(told) => ("lane", told.is_ok(), told.err(), None),
    };
    let mut out = json!({"work_id": work, "pr": pr, "merge_sha": merged.sha, "done_by": done_by,
        "told": told, "tell_error": tell_error, "warnings": warnings.take()});
    crate::work::put_stopped(&mut out, stopped);
    one(out)
}

/// Judged by the base profile's `[risk]`, not the commit's own.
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
    let standing = rules.and_then(|r| r.one_way.as_ref()).map(|own| {
        let door = |f: &&ChangedFile| ONE_WAY.iter().any(|g| glob(g, &f.path)) || is(f, own);
        let one_way = files.iter().find(door).map(|f| f.path.clone());
        Standing { one_way }
    });
    let one_way = standing.as_ref().and_then(|s| s.one_way.as_ref());
    let (tier, why) = if let Some(f) = files.iter().find(always) {
        (Tier::High, format!("{:?} is always high", f.path))
    } else if let Some(f) = files.iter().find(|f| is(f, high)) {
        (Tier::High, format!("{:?} is in [risk] high", f.path))
    } else if let Some(path) = one_way {
        (Tier::High, format!("{path:?} is a one-way path"))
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
        standing,
    }
}
