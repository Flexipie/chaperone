use clap::Subcommand;

/// The timer that calls `queue run` every 5 minutes
///
/// The timer that calls `queue run` every 5 minutes: a systemd user timer on
/// Linux, a launchd agent on macOS. Its runs use the default ledger, whatever --db says. On macOS
/// `remove`, and an `install` that changes the file, stop a run under way.
/// One it did not write is never changed.
#[derive(Subcommand, Debug)]
pub enum TimerCmd {
    /// Safe to run again. On Linux the timer stops at logout unless lingering
    /// is on (`loginctl enable-linger`).
    Install,
    /// Read-only: whether the timer runs (null when that cannot be read), and
    /// when `queue run` last ran.
    Check,
    /// Safe to run again.
    Remove,
}
