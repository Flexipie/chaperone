use clap::Subcommand;

use super::ActorArgs;

/// Record daisy's review of a lane
///
/// Daisy's review jobs, as recorded in the ledger. The worker stays in
/// daisy; lanes keep `daisy-cli reviews local` and `daisy-cli reviews get --wait`
#[derive(Subcommand, Debug)]
pub enum ReviewsCmd {
    /// Read a daisy review job with `daisy-cli reviews get` and record it on
    /// a work item: requested while it runs, finished (with its findings)
    /// once done. Recording the same state again writes nothing. With
    /// --none, record why the lane's head has no daisy PR review instead
    Record {
        #[arg(long)]
        work: i64,
        /// The daisy review job id
        #[arg(long, required_unless_present = "none", conflicts_with = "none")]
        job: Option<i64>,
        /// Why there is no review (daisy not running, the review failed, it
        /// did not finish in the time stated); one line
        #[arg(long, value_name = "WHY")]
        none: Option<String>,
        #[command(flatten)]
        actor: ActorArgs,
    },
}
