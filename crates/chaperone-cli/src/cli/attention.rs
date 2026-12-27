use chaperone_core::checks::{ATTENTION_BY, ATTENTION_TYPES, QUESTION_REASONS};
use clap::Subcommand;
use clap::builder::PossibleValuesParser;

use super::ActorArgs;

/// Interventions on a lane by the orchestrator or the owner
#[derive(Subcommand, Debug)]
pub enum AttentionCmd {
    /// Record one intervention: a question asked, its answer, a nudge, a
    /// send-back or a revive. The same record again with nothing new on the
    /// lane replays; pass --idempotency-key for a real repeat
    Record {
        #[arg(long)]
        work: i64,
        #[arg(long = "type", value_parser = PossibleValuesParser::new(ATTENTION_TYPES))]
        kind: String,
        /// Who handled it (for asked, who the question went to)
        #[arg(long, value_parser = PossibleValuesParser::new(ATTENTION_BY))]
        by: String,
        /// asked only, required there: R12's reason id
        #[arg(long, value_parser = PossibleValuesParser::new(QUESTION_REASONS))]
        reason: Option<String>,
        /// sent_back only, required there: the send-back round, 1 or more
        #[arg(long)]
        round: Option<u64>,
        /// answered only, required there: the event id of the question
        #[arg(long)]
        answers: Option<i64>,
        /// One line, at most 500 characters; required for answered (the
        /// answer; a lane closes its own `ask` with the words its owner typed
        /// in its chat since). Redacted at write
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        idempotency_key: Option<String>,
        #[command(flatten)]
        actor: ActorArgs,
    },
}
