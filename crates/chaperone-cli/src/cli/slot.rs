use clap::{Subcommand, ValueEnum};

/// Run a heavy job in one of the machine's shared slots
///
/// The machine's heavy-job slots, shared by every repo and ledger: in
/// $CHAPERONE_SLOT_DIR, else chaperone/slots in the user data dir, at most
/// the number in its `limit` file (default 2)
#[derive(Subcommand, Debug)]
pub enum SlotCmd {
    /// Run the command in a slot: at once when one is free, else after those
    /// queued before it, saying on stderr whom it waits for. While its repo
    /// holds a slot, it lets the jobs of other repos go first. In a lane's
    /// session, the lane records how long it waited and ran. The slot is freed
    /// when the command ends or this process dies, but killing this process
    /// leaves the command running: stop it by a `trap` of its own. Inside a slot
    /// ($CHAPERONE_SLOT set) it runs at once. Prints no envelope once the
    /// command starts: exits with its code, 128 + the signal that killed it
    Run {
        #[arg(long, value_enum, default_value_t = SlotKind::Heavy)]
        kind: SlotKind,
        /// The repo the job counts for [default: that of the lane whose
        /// session or smoke runs it]
        #[arg(long)]
        repo: Option<String>,
        #[arg(last = true, required = true, value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// Who holds a slot and who waits, in queue order: lane, command, pid,
    /// since (ms since the epoch), seconds and repo when it has one; a wait
    /// past 10 minutes is `long_wait`
    List,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum SlotKind {
    /// Tests, simulators, backends: at most `limit` at once
    Heavy,
}
