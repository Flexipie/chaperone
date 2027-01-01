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
    /// What a bot compares: per machine, for every repo, the lanes merged in the last days with their
    /// times in minutes, tokens and what judged them, those not merged, the silent ones, the questions and
    /// the last runs of the bots that read every repo. Another machine's are asked for, or are what it sent
    /// last, with their `age_secs`; `not_read` names one that was not read, and `cannot_post` says why a run
    /// of such a bot could post nothing now. Read-only without --scan-reverts
    Numbers {
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u16).range(1..=365))]
        days: u16,
        /// First record each revert of a merged lane's PR on its repo's default branch (gh api);
        /// without it `reverts_unknown` says that a lane with none in `escapes` may have one
        #[arg(long)]
        scan_reverts: bool,
    },
    /// Open the one issue of a run that reads every repo, in its own repo, unless the text names another repo, a key
    /// or a person of one. The same run again gives the issue it opened. Queues nothing
    Propose {
        #[arg(long)]
        title: String,
        /// The issue's text
        #[arg(long)]
        file: std::path::PathBuf,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// On stdin the numbers of another machine, from its timer
    #[command(hide = true)]
    Take,
    /// Sends this machine's numbers to each other one that has a bot on that reads every repo
    #[command(hide = true)]
    Send,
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
