use clap::Subcommand;

/// The pipeline documents this binary runs
#[derive(Subcommand, Debug)]
pub enum PipelineCmd {
    /// The pipeline a new claim stamps: {id, hash, claimable}, `claimable`
    /// the embedded pipelines a first claim may stamp (`work claim
    /// --pipeline`), the default among them. Skills read the version from
    /// here rather than naming one
    Current,
    /// The `[limits]` table of the lane's pipeline, else of the one a new
    /// claim stamps: {pipeline: {id, hash}, limits}
    Limits {
        /// The lane (default: the pipeline a new claim stamps)
        #[arg(long)]
        work: Option<i64>,
    },
}
