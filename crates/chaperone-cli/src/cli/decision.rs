use clap::Subcommand;

use super::ActorArgs;

/// What the owner decided, for one repo or for all
///
/// What the owner decided in a chat, for one repo or for all, so that every agent there knows it:
/// `brief` gives an orchestrator those that hold for its repo, `work get` a lane. Context, never
/// an approval: it is no yes for a merge or anything else that is the owner's. A secret in one is
/// redacted at write; with --said or --asked the write is refused instead
#[derive(Subcommand, Debug)]
pub enum DecisionCmd {
    /// Record a decision. The owner's: an agent's session needs --said or --asked, and the
    /// decision then names its chat. Words older than the newest replace or withdraw there do not
    /// count, but those of the message that made it do
    #[command(group(clap::ArgGroup::new("on").required(true)))]
    Add {
        /// What was decided, readable alone: one line, at most 200 characters
        what: String,
        /// Why: one line, at most 200 characters
        #[arg(long)]
        why: String,
        /// The repo it holds for: owner/name or a path to its checkout
        #[arg(long, group = "on")]
        repo: Option<String>,
        /// It holds for every repo
        #[arg(long, group = "on")]
        all_repos: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// The decisions that hold, newest first
    List {
        /// Only those that hold for this repo, those for all repos among them: owner/name or a
        /// path to its checkout
        #[arg(long)]
        repo: Option<String>,
        /// Also the replaced (`replaced_by`) and the withdrawn (`withdrawn_at`)
        #[arg(long)]
        all: bool,
    },
    /// Record a decision in place of an earlier one, for the same repo or repos. The owner's: an
    /// agent's session needs --said or --asked
    Replace {
        /// The earlier one's id, as `decision list` shows it
        id: i64,
        /// What holds now: one line, at most 200 characters
        what: String,
        /// Why: one line, at most 200 characters
        #[arg(long)]
        why: String,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Withdraw a decision: it holds no longer. The owner's: an agent's session needs --said or
    /// --asked
    Withdraw {
        /// Its id, as `decision list` shows it
        id: i64,
        #[command(flatten)]
        actor: ActorArgs,
    },
}
