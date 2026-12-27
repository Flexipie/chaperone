use clap::Subcommand;

use super::ActorArgs;

/// The lane's pull request
#[derive(Subcommand, Debug)]
pub enum PrCmd {
    /// Under the lane's run lock (a second run is a conflict, exit 4), on
    /// a clean worktree at the lane's branch tip: `check run diff` (the
    /// same tree replays), refused with a file git counts no lines of that
    /// is no asset. The repo's tests are left to CI.
    /// Then `git push origin <commit>:refs/heads/<branch>`
    /// and `gh pr create`, or an edit when the lane holds a PR or gh
    /// lists one for the branch, with a body made from ledger facts; a PR
    /// new to the ledger is recorded as `pr.opened` on that commit
    Open {
        #[arg(long)]
        work: i64,
        /// Default on create: the work item's title; on edit, kept. With the
        /// base profile's `[pr] title`, needed until the lane records its PR and
        /// refused unless it fits; after that, the PR's own title is kept only
        /// when it fits
        #[arg(long)]
        title: Option<String>,
        /// Open it as a draft (create only)
        #[arg(long)]
        draft: bool,
        /// The push only fixes a red CI: not a round since the PR opened
        #[arg(long)]
        ci_fix: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
}
