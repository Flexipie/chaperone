use clap::Subcommand;

#[derive(Subcommand, Debug)]
pub enum SuiteCmd {
    /// On stdin what another machine could run now; prints the one it is to run
    Offer,
    /// On stdin the result of one
    Record,
    /// Runs one for the machine that gave it, and records it there
    Run {
        #[arg(long)]
        machine: String,
        job: String,
    },
}
