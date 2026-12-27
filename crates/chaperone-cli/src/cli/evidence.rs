use clap::Subcommand;

/// Print a text a check or a session stored, by its sha256
///
/// The evidence store beside the ledger: text a check or a harness session
/// stored, named by its sha256
#[derive(Subcommand, Debug)]
pub enum EvidenceCmd {
    /// Print the text stored under a hash (a `prompt_ref`, `answer_ref` or
    /// `evidence_ref` of a check event, as `check run` prints it), hashed
    /// again, not in an envelope:
    /// piped, its bytes; on a terminal, control characters other than
    /// newline and tab escaped. Refused: an unknown ref (not_found), a ref that
    /// is not 12 to 64 lowercase hex or a prefix two files share
    /// (invalid_input), a file whose bytes no longer match its name
    /// (internal). Never opens the ledger
    Show {
        /// The sha256, or a unique prefix of at least 12 of its digits
        #[arg(value_name = "REF")]
        reference: String,
    },
}
