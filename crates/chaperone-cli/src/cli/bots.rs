use clap::{Args, Subcommand};

use super::ActorArgs;

/// Your scheduled bots on every machine, and what came of their runs
#[derive(Subcommand, Debug)]
pub enum BotsCmd {
    /// Each bot: what it runs now, its next run, its tokens today, whether it is paused or
    /// stopped by its limit, and its last runs, newest first, each with what the issue or PR it
    /// opened `became` (null: not known). The other machines' as `inbox` shows them; one that
    /// was not read is named in meta.source_freshness. Read-only
    List {
        /// Wait for a new reading of the other machines, 20 s at most for each kind of row
        #[arg(long)]
        live: bool,
    },
    /// Start a bot now. The owner's: an agent's session needs --said or --asked
    Run(BotArgs),
    /// Start a bot no more until `bots resume`. The owner's: an agent's session needs --said or --asked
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
