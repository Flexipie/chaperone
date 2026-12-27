use std::path::PathBuf;

use clap::Subcommand;

use super::ActorArgs;

/// Token usage per provider message, read from a lane's transcripts
#[derive(Subcommand, Debug)]
pub enum UsageCmd {
    /// Read the transcripts that started in the work item's worktree and
    /// record one usage event per message it does not have yet. Counts and
    /// ids only. Reporting again writes nothing new
    Report {
        #[arg(long)]
        work: i64,
        /// Claude Code's config dir (default: $CLAUDE_CONFIG_DIR, else
        /// ~/.claude, when it exists)
        #[arg(long)]
        claude_dir: Option<PathBuf>,
        /// Codex's home (default: $CODEX_HOME, else ~/.codex, when it
        /// exists)
        #[arg(long)]
        codex_dir: Option<PathBuf>,
        #[command(flatten)]
        actor: ActorArgs,
    },
}
