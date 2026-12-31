use std::path::PathBuf;

use chaperone_core::checks::CHECKS;
use clap::builder::PossibleValuesParser;
use clap::{Subcommand, ValueEnum};

use super::{ActorArgs, ByArgs};

/// Run, record, waive and list a lane's checks
///
/// Check results a fresh session records for a lane: plan check, merge
/// verdict and smoke; and the checks the binary runs itself
#[derive(Subcommand, Debug)]
pub enum CheckCmd {
    /// Record one check result on a work item. Refused from any session
    /// that has held it, except a lane's own smoke claim: pass your own
    /// --session. The same result again replays and writes nothing
    Record {
        #[arg(long)]
        work: i64,
        #[arg(long, value_parser = PossibleValuesParser::new(CHECKS.iter().map(|(c, _)| *c)))]
        check: String,
        /// The commit checked, 7 to 40 lowercase hex digits
        #[arg(long)]
        head: String,
        #[arg(long, value_parser = PossibleValuesParser::new(["ran", "skipped"]))]
        outcome: String,
        /// Why it was skipped; required with skipped, from the check's list
        #[arg(long)]
        reason: Option<String>,
        /// merge_verdict only, required there
        #[arg(long, value_parser = PossibleValuesParser::new(["yes", "no"]))]
        decision: Option<String>,
        /// Findings raised; a plan_check that ran only, required there
        #[arg(long)]
        findings: Option<u64>,
        /// smoke only: a text file the smoke wrote or showed, inside the
        /// lane's worktree (a relative path is read from its root), not under
        /// .git or .chaperone, at most 1 MiB; repeat for up to 12
        #[arg(long)]
        evidence: Vec<PathBuf>,
        /// smoke that ran only: a script, by the --evidence file rules, that
        /// the CLI runs with bash in the worktree's root; the claim keeps
        /// the script, its output and exit code as its evidence file.
        /// Required for a smoke that ran on a claimed lane
        #[arg(long, conflicts_with = "evidence")]
        run: Option<PathBuf>,
        /// A smoke skipped for small_change only, required there: why the last
        /// passing smoke still shows the change, one line of at most 500 characters
        #[arg(long)]
        note: Option<String>,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Run one check on the lane's commit in its worktree and record the
    /// result as the harness's. One run per lane at a time: a second is a
    /// conflict (exit 4). A check that fails is recorded and runs again next
    /// time (but for fits); one that is refused or cannot start records nothing. A pass on
    /// the same commit replays
    Run {
        kind: RunKind,
        #[arg(long)]
        work: i64,
        /// The plan file, for plan only: regular UTF-8 text of at most 64 KiB. Each state or input the
        /// change must survive is a line `case <id> (test)`, `case <id> (run)`, which the smoke shows
        /// by printing a line that is just `case <id>`, or `case <id> (hand: <why neither can>)`; its
        /// size is a line `Estimated added code lines: <n>`
        #[arg(long)]
        file: Option<PathBuf>,
        /// For fits only: run a pair that failed again, as after a full disk or a missing tool
        #[arg(long)]
        again: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Waive a limit for a lane that cannot stay in it, as on lean6 and lean7 the
    /// size cap of one whose change only makes sense whole. There the lane writes its own
    /// size reason (no --lines), which the owner can overturn. rounds, review,
    /// second-review, and --lines, are the owner's. The orchestrator may waive recheck once a lane, and accept
    /// (--lines) a size the lane gave its reason for, at any risk tier; with full send on, any of both;
    /// and one more recheck each time a fix is committed that no review is left to read
    Waive {
        kind: WaiveKind,
        #[arg(long)]
        work: i64,
        /// For size only: the lane's raised `code_lines` limit, the owner's;
        /// the lane's own size reason has none
        #[arg(long)]
        lines: Option<i64>,
        /// For rounds only, and required there: the lane's raised `review_rounds` limit
        #[arg(long)]
        rounds: Option<i64>,
        /// Why; one line, kept on the event and redacted at write
        #[arg(long)]
        reason: String,
        #[command(flatten)]
        by: ByArgs,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Overturn a lane's size reason: the lane may not write one again. The
    /// owner's: refused without --said or --asked from any session that has held the lane
    #[command(hide = true)]
    Overturn {
        kind: OverturnKind,
        #[arg(long)]
        work: i64,
        /// Why; one line, kept on the event and redacted at write
        #[arg(long)]
        reason: String,
        #[command(flatten)]
        by: ByArgs,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Every check recorded on a lane, waivers, smokes and verdicts included,
    /// oldest first, each with its commit, time and who recorded it; findings
    /// is a count. `outcome` `ran` is no pass: a harness run's is in `result`,
    /// a smoke script's in `exit`
    List {
        #[arg(long)]
        work: i64,
    },
    /// Remove the build directories and checkouts beside the ledger of lanes
    /// that are done, cancelled, merged or not in the ledger, as every `check run`
    /// and `verify` does first; a lane whose run is in progress is skipped.
    /// Writes nothing to the ledger
    #[command(hide = true)]
    Prune,
}

/// The checks the owner may waive
#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum WaiveKind {
    /// The `code_lines` cap, raised to --lines for this lane alone; on lean6 and lean7 only, as
    /// size blocks nothing on a later pipeline
    Size,
    /// The `review_rounds` cap on fresh reviews, raised to --rounds for this lane alone
    Rounds,
    /// The `review_attempts` cap on the commit the lane is on: its reviews count from here
    Review,
    /// One more recheck of a fix, once the lane's are used and a finding still blocks: on its
    /// next commit, of the open findings alone (the orchestrator's once, and each with full send on or of a fix
    /// no review is left to read, else the owner's)
    Recheck,
    /// The answer of a second model on a high-risk change, when none gave one: it goes on
    /// without, until its next whole review. An agent needs the owner's words (--said, --asked)
    SecondReview,
}

/// The waivers the owner may overturn
#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum OverturnKind {
    /// The size waiver or reason
    Size,
}

/// The checks `check run` does itself
#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum RunKind {
    /// Files and lines the commit changes against the merge base
    Diff,
    /// The base branch profile's `[tests]` commands, in a fresh checkout of
    /// the commit the harness makes and removes each run; the checkout
    /// must stay at the commit and clean
    Tests,
    /// One fresh session on the commit's diff in that checkout, which also
    /// decides whether it should merge, beside one for each review the base
    /// profile requires; after a fix, a session that rechecks what was open. The base branch's
    /// `REVIEW.md` may name in its front matter `no_edit`, globs of the files agents may not edit:
    /// a finding that only says a line there is out of date goes in the PR text and blocks nothing
    Review,
    /// One more fresh session on a high-risk commit, which `queue run` starts once the lane is
    /// ready; after that only on what changed since, and on its own findings still open
    HighRiskReview,
    /// The decision of the commit's complete review, written as its verdict;
    /// it starts no session
    Verdict,
    /// Stores the plan in --file and its cases, before any code: a commit
    /// that changes a code file is refused; the same plan again is stored again
    Plan,
    /// The base branch profile's `[smoke]` commands, run as `tests` runs
    /// its but in no slot (a heavy one is written as `chaperone slot run -- ...`);
    /// no `[smoke]` table is refused, never a pass
    Smoke,
    /// The base branch profile's `[fits]` commands, run as `tests` runs its but on the merge of
    /// the commit and the base as GitHub has it now. A pass, a failure and a conflict each stand
    /// for those two commits and replay (a failure until --again; one whose command was killed
    /// or timed out runs again by itself); no `[fits]` table is refused, never a pass
    Fits,
}
