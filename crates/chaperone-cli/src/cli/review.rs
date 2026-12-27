use std::path::PathBuf;

use clap::Subcommand;

use super::ActorArgs;

/// The harness review itself, outside any lane
#[derive(Subcommand, Debug)]
pub enum ReviewCmd {
    /// Run a pipeline's review on each entry
    /// of a set of past changes, in a fresh checkout of its head, and print
    /// per entry and run hit, miss, false_alarm, clean, skipped (not on
    /// this machine) or error (a session did not run), each entry's k of N
    /// runs, totals, the score and its mean per run. Never opens the ledger
    Eval {
        /// The set: TOML `[[entry]]` tables of name, repo, base, head, goal
        /// and, for a change with a bug the review must find, `bug = {paths,
        /// words, what}`; `known`, a list of the same, matches real leftovers
        /// that are not scored
        #[arg(long, default_value = "evals/review.toml")]
        set: PathBuf,
        /// The directory of the local clones: repo `owner/name` is read
        /// from <repos>/<name>
        #[arg(long)]
        repos: PathBuf,
        /// Only the entry with this name
        #[arg(long)]
        only: Option<String>,
        /// Review each entry this many times
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
        runs: u16,
        /// Also the extra reviewers the entry's repo or this machine lists:
        /// `with_extra` has the score with what they find that is confirmed,
        /// and each one's findings, time and tokens
        #[arg(long)]
        extra: bool,
        /// The pipeline whose review runs, by id; the one a claim stamps when
        /// absent
        #[arg(long)]
        pipeline: Option<String>,
    },
    /// Run the current pipeline's review on a pull request's head, open or
    /// merged, with no lane: in a clone of its repo, in the same read-only
    /// checkout a lane's review gets. Prints the decision and every finding
    /// in full. Posts nothing; records only the tokens its sessions used
    Pr {
        /// owner/repo#N
        pr: String,
        /// The review as the usual envelope, not text
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
}
