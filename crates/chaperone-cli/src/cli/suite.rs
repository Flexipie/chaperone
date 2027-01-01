use clap::Subcommand;

#[derive(Subcommand, Debug)]
pub enum SuiteCmd {
    /// The suites ready lanes wait for a machine that runs this system to run
    Wanted {
        #[arg(long)]
        system: String,
        /// The captures lanes wait for, in place of the suites
        #[arg(long)]
        captures: bool,
    },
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
