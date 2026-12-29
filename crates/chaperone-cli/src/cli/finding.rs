use chaperone_core::checks::{ATTENTION_BY, LANE_OUTCOMES, WAIVER_KINDS};
use clap::builder::PossibleValuesParser;
use clap::{Args, Subcommand};

use super::ActorArgs;

/// List, dispute, label, answer or waive a lane's findings
///
/// A lane's review findings: list them, the lane labels or disputes one,
/// the owner waives one
#[derive(Subcommand, Debug)]
pub enum FindingCmd {
    /// Every finding of the lane's complete harness reviews, of any commit,
    /// of its newest daisy PR review and of an old lane's newest plan
    /// check, oldest first, with the reason
    /// of each one's newest move; blocks is true for those the no_blocking_findings
    /// gate counts
    List {
        #[arg(long)]
        work: i64,
    },
    /// Say an open finding of a daisy review is wrong, citing the file:line,
    /// repo rule or task text that answers it. Only from a session that has
    /// held the lane; a harness review's finding is fixed, or proven wrong
    /// with `label`
    Dispute(FindingArgs),
    /// Stop an open, verified or disputed finding blocking: the owner's, the
    /// orchestrator's or, but for a review's risk from lean7 on, a session's
    /// with no event on the lane (--kind), never the lane's. Never waive a finding where a gate fails open on a path a lane can reach:
    /// fix it or ask the owner
    Waive(WaiveArgs),
    /// Answer an open question finding, as anyone may
    Answer(FindingArgs),
    /// Give an open review finding that does not block its outcome: left
    /// unfixed, or fixed in a commit; or say with `wrong` that a risk does not
    /// hold: it blocks until a recheck rules on the proof in --reason. Only from a session that has held the
    /// lane; it keeps the finding's status, and `pr open` lists the outcome
    Label(LabelArgs),
    /// Make a refuted or waived finding block again, as verified. Refused
    /// without --said or --asked from any session that has held the lane: the owner's
    Overturn(FindingArgs),
}

/// One finding, addressed as the ledger does, and why
#[derive(Args, Debug)]
pub struct FindingArgs {
    /// The event id of the check.finished that raised it (`work events`)
    pub event: i64,
    /// The finding's key in that check (its id in `daisy-cli reviews get`)
    pub key: String,
    /// Why; kept on the event and redacted at write
    #[arg(long)]
    pub reason: String,
    /// Run the real write and roll it back; meta.dry_run is true
    #[arg(long, hide = true)]
    pub dry_run: bool,
    #[command(flatten)]
    pub actor: ActorArgs,
}

/// A waiver: the finding, its kind and what backs it
#[derive(Args, Debug)]
pub struct WaiveArgs {
    #[command(flatten)]
    pub finding: FindingArgs,
    /// fixed and disproved need --ref. scope, deferred and accepted are
    /// countersigned: written by a fresh session, one with no event on the
    /// lane but its own such waivers, or the orchestrator while full send is on
    /// or of a fix no review is left to read
    #[arg(long, value_parser = PossibleValuesParser::new(WAIVER_KINDS))]
    pub kind: String,
    /// The commit and test, the file:line, the owner text or the follow-up
    /// issue; one line of at most 500 characters
    #[arg(long = "ref", value_name = "REF")]
    pub reference: Option<String>,
    /// Who you act as. A review's risk from lean7 on needs `owner` or
    /// `orchestrator` here; on a high-risk lane any session but the lane's own
    /// needs `owner`, as an `owner:` finding does on any lane, and --agent orchestrator is refused with it too,
    /// but on a `cut:` finding of a lane that gave its own size reason, with full send on, or of a fix no review is left to read
    #[arg(long, value_parser = PossibleValuesParser::new(ATTENTION_BY))]
    pub by: Option<String>,
}

/// A label: the finding, its outcome and why
#[derive(Args, Debug)]
pub struct LabelArgs {
    #[command(flatten)]
    pub finding: FindingArgs,
    /// wrong: it does not hold; intentional: real, left as it is on purpose;
    /// did_not_matter: real, not worth a change; fixed: fixed in the lane,
    /// in --commit on a harness review's
    #[arg(long, value_parser = PossibleValuesParser::new(LANE_OUTCOMES.iter().chain(&["fixed"])))]
    pub outcome: String,
    /// The commit that fixed it, on the lane's branch (an ancestor of its
    /// head), 7 to 40 lowercase hex digits; only with fixed
    #[arg(long)]
    pub commit: Option<String>,
}
