use clap::{Args, Subcommand};

use super::ActorArgs;

/// The bots Chaperone ships and what became of their runs
#[derive(Subcommand, Debug)]
pub enum BotsCmd {
    /// Each bot in each repo where it can start (level auto) or ran: whether it is paused, what it
    /// runs now, when it runs next (`next_run_at`; null: it is off there, or `unread` says why that is
    /// not known) and why it `waits` then, and its last 10 runs, newest first, each with its new
    /// `tokens` of its `token_limit`, the PR it `opened` and what that `became` (null: not known). The other machines' as `inbox` shows them; what was not read is
    /// named in meta.source_freshness. Read-only
    List {
        /// Wait for a new reading of the other machines, 20 s at most
        #[arg(long)]
        live: bool,
    },
    /// Queue a run of a bot in a repo: an ordinary lane, which needs no issue and no plan of the
    /// repo's orchestrator. The owner's: an agent's session needs --said or --asked
    Run {
        /// The repo it works in, owner/name or a path to a git checkout
        #[arg(long)]
        repo: String,
        #[command(flatten)]
        bot: BotArgs,
    },
    /// Start no run of a bot on this machine until `bots resume`, in any repo; one that works goes
    /// on. The owner's: an agent's session needs --said or --asked
    Pause(BotArgs),
    /// Undo `bots pause`. The owner's: an agent's session needs --said or --asked
    Resume(BotArgs),
}

#[derive(Args, Debug)]
pub struct BotArgs {
    /// The bot's id, as `bots list` shows it
    pub id: String,
    #[command(flatten)]
    pub actor: ActorArgs,
}
