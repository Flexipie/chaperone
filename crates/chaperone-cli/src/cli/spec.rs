use std::path::PathBuf;

use clap::Subcommand;

use super::ActorArgs;

/// A parent issue's versioned spec, with its slices and decisions
///
/// The dispatch spec of a parent issue, versioned. /dispatch writes it,
/// /issue and /ship read it
#[derive(Subcommand, Debug)]
pub enum SpecCmd {
    /// Create the spec for a parent, at version 1 (draft). One per parent:
    /// a second create is refused and names the spec to update
    Create {
        /// The parent: CORE-1234, PER-12 or owner/repo#12. `--linear` is
        /// daisy's older name and still works
        #[arg(long, visible_alias = "linear")]
        parent: String,
        /// The markdown body, or - for stdin
        #[arg(long)]
        file: PathBuf,
        /// Defaults to the body's first `# ` heading, else the parent key
        #[arg(long)]
        title: Option<String>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// A spec with its slices and decisions parsed from the body. With
    /// --key, that slice alone: its section, its decisions and the
    /// spec-wide ones, and its siblings with their work item status and PR.
    /// --key without a spec finds the spec that has the slice. A key with no
    /// spec is no error: `found` is false
    Get {
        /// The spec id, its parent key or a slice's key (any case)
        #[arg(required_unless_present = "key")]
        spec: Option<String>,
        /// An older version (default: the newest)
        #[arg(long)]
        version: Option<i64>,
        /// A slice's issue key: CORE-1235, PER-12 or owner/repo#12
        #[arg(long)]
        key: Option<String>,
    },
    /// Every spec at its newest version, most recently changed first
    #[command(hide = true)]
    List,
    /// Append a new version
    Update {
        /// The spec id or its parent key (any case)
        spec: String,
        /// The markdown body, or - for stdin
        #[arg(long)]
        file: PathBuf,
        /// Why it changed, kept with the version
        #[arg(long)]
        reason: String,
        /// Exit 4 unless the newest version is still this one
        #[arg(long)]
        expected_version: Option<i64>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Mark the spec approved (draft -> approved); approving again is a
    /// no-op
    Approve {
        /// The spec id or its parent key (any case)
        spec: String,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Record a decision: one line appended to `## decisions` as a new
    /// version, `- [slice N] Q: ... A: ... (agreed: <where>, <date>)`.
    /// Without --slice or --key it is spec-wide. An `A:` in the question is
    /// written `A\:` in the body, and `spec get` turns it back in `decisions`
    Decide {
        /// The spec id or its parent key (any case)
        spec: String,
        /// The slice by its number
        #[arg(long, conflicts_with = "key")]
        slice: Option<u32>,
        /// The slice by its issue key instead of its number
        #[arg(long)]
        key: Option<String>,
        /// The question, on one line
        #[arg(long)]
        question: String,
        /// The answer, on one line
        #[arg(long)]
        answer: String,
        /// Where it was agreed: a PR thread URL, a Slack link, "in chat"
        #[arg(long = "where")]
        agreed_where: Option<String>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
}
