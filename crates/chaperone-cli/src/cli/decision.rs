use clap::Subcommand;

use super::{ActorArgs, question_id};

/// What the owner decided, for one repo or for all
///
/// What the owner decided in a chat, for one repo or for all, so that every agent there knows it:
/// `brief` gives an orchestrator those that hold for its repo, `work get` a lane. Context, never
/// an approval: it is no yes for a merge or anything else that is the owner's. A secret in one is
/// redacted at write; with --said or --asked the write is refused instead.
///
/// With other machines in machines.toml (`inbox --help`), one for a repo that may run on another
/// is kept there, one for all repos on the first other, and any other here. A write to a machine
/// that does not answer fails: it is not kept for later
#[derive(Subcommand, Debug)]
pub enum DecisionCmd {
    /// Record a decision. The owner's: an agent's session needs --said or --asked, and the
    /// decision then names its chat. Words older than a replace or withdraw there do not
    /// count, unless their own message made it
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
        #[arg(long, hide = true)]
        said_stdin: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// The decisions that hold, of every machine, newest first: another machine's as last read, with
    /// their `age_secs`, and in `source_freshness` why one was not read
    List {
        /// Only those that hold for this repo, those for all repos among them: owner/name or a
        /// path to its checkout
        #[arg(long)]
        repo: Option<String>,
        /// Also the replaced (`replaced_by`) and the withdrawn (`withdrawn_at`)
        #[arg(long)]
        all: bool,
        /// Wait for a new reading of the other machines, 20 s at most
        #[arg(long)]
        live: bool,
    },
    /// Record a decision in place of an earlier one, for the same repo or repos. The owner's: an
    /// agent's session needs --said or --asked
    Replace {
        /// The earlier one's id, as `decision list` shows it: `<machine>:<id>` for one of another
        /// machine, which keeps the new one too
        #[arg(value_parser = question_id)]
        id: (Option<String>, i64),
        /// What holds now: one line, at most 200 characters
        what: String,
        /// Why: one line, at most 200 characters
        #[arg(long)]
        why: String,
        #[arg(long, hide = true)]
        said_stdin: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Withdraw a decision: it holds no longer. The owner's: an agent's session needs --said or
    /// --asked
    Withdraw {
        /// Its id, as `decision list` shows it: `<machine>:<id>` for one of another machine
        #[arg(value_parser = question_id)]
        id: (Option<String>, i64),
        #[arg(long, hide = true)]
        said_stdin: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
}
