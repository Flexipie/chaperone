use std::convert::Infallible;

use chaperone_core::ledger::{Actor, Refusal};
use chaperone_core::queue::{AGENTS, Level};
use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{Args, Subcommand};

use super::ActorArgs;

fn gone_on(_: &str) -> Result<Infallible, String> {
    Err("it is `chaperone queue level auto <its checkout>` now, its cap `--ready <PRS>`".into())
}

/// The issues to work on next, from every repo, in one order
///
/// The issues to work on next, from every repo, in one order. An item leaves
/// when a lane of its key is claimed. Only `queue run` starts lanes
#[derive(Subcommand, Debug)]
pub enum QueueCmd {
    /// Put an issue at the end of the queue. Refused when it is in the queue,
    /// a lane has it or its work is over, on another machine in machines.toml too, as last
    /// read: `unchecked` names one not read. A machine without that file cannot look, and takes
    /// a key another one has. In a repo that is not at `auto` it does not
    /// start: `will_not_start` has the command that changes that
    ///
    /// It reads a GitHub issue's text with gh, a tracker's with daisy: `no_text` says why when it
    /// could not
    Add {
        /// owner/repo#N, or a tracker key (TEAM-123)
        key: String,
        /// Where the lane runs: owner/name or a path to its checkout (default:
        /// the repo of an owner/repo#N key; a tracker key needs it)
        #[arg(long)]
        repo: Option<String>,
        /// A name to group items by, one line
        #[arg(long)]
        label: Option<String>,
        /// Wait until this key's work item is merged or done, or, for a GitHub key
        /// with no lane anywhere, until GitHub calls it completed or merged (repeat
        /// the flag for more)
        #[arg(long, value_name = "KEY")]
        after: Vec<String>,
        /// The issue's title, for a tracker key this machine's daisy app cannot read
        #[arg(long, value_name = "TEXT", conflicts_with = "source_text_stdin")]
        title: Option<String>,
        /// Read the issue's title and text from stdin, as JSON {"title", "body"}: its
        /// lane starts and its reviewers read it on a machine without daisy
        #[arg(long)]
        source_text_stdin: bool,
        /// Why the work exists, in one to three plain sentences on one line: what happened or who
        /// asked, and what goes wrong without it. The merge page shows it and the review starts with it
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
        /// When that happened or was asked
        #[arg(long, value_name = "TEXT", requires = "reason")]
        when: Option<String>,
        /// Where it is written down: the message, the error, the lane or the measurement
        /// (default: the issue)
        #[arg(long, value_name = "URL", requires = "reason")]
        link: Option<String>,
        /// The CLI that runs the lane, not you: see --actor-agent
        #[arg(long, value_parser = PossibleValuesParser::new(AGENTS))]
        agent: Option<String>,
        #[arg(long, hide = true, num_args = 0, default_missing_value = "", value_parser = gone_on)]
        orchestrator: Option<Infallible>,
        /// Straight to a lane: the repo's orchestrator plans nothing first
        #[arg(long)]
        direct: bool,
        /// Start it only once you approved the orchestrator's plan: an answer to its question that
        /// does not begin with yes, ok or approved sends the plan back
        #[arg(long, conflicts_with = "direct")]
        approve: bool,
        /// Turn full send on for it and the lane that starts from it: see `queue full-send`
        #[arg(long)]
        full_send: bool,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: QueueActorArgs,
    },
    /// Every item in order, each with its `stage` (`planning`, `question` while
    /// one waits for its answer, `ready`) and why it is `waiting` (null: it may start).
    /// The other machines' as `inbox` shows them. `meta.lanes` is how many lanes
    /// of this machine work and how many wait for a merge
    List {
        /// Wait for a new reading of the other machines, 20 s at most
        #[arg(long)]
        live: bool,
    },
    /// What `queue run` would start now, in order, and what stops it:
    /// {start, waiting, running, lanes, limits, repos, levels, paused, stopped, stops}.
    /// A lane is running from its claim until it is merged, done or cancelled. With
    /// no machine limit set nothing may start. Starts nothing
    Next,
    /// Start what `queue next` lists, one after another, each with `spawn`
    /// from PATH. For the machine's timer (`timer install`). A second run at the same
    /// time is a conflict (exit 4). A start that fails is tried once more, by
    /// the next run. First it records the merges GitHub made, as `work
    /// sweep-merged` does, unless that ran by itself in the last 5 minutes,
    /// hands off or wakes each lane that waits for its CI (`verify --hand-off`, printed as
    /// `ci`), prompts once each lane that went quiet (idle, nothing recorded for 10
    /// minutes with none of its commands running, else for 30; one whose command only waits
    /// (`wait-for`, `gh pr checks --watch`, `gh run watch`) once that ran for 2 hours, and again
    /// 2 hours later), then does what `orchestrate` does for each repo at `watch` or `auto`
    #[command(hide = true)]
    Run {
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Set what runs by itself in a repo on this machine. `off`: nothing, and
    /// its orchestrator's pane is closed. `watch`: its orchestrator looks after
    /// the running lanes. `auto`: that, and the queued issues are planned and
    /// started within the limits. Each repo is off until this is run. Who may
    /// merge stays with the repo's `[risk]`. The owner's: an agent's session needs --said or --asked
    Level {
        #[arg(value_parser = PossibleValuesParser::new(Level::NAMES).map(|l| Level::named(&l).unwrap_or(Level::Off)))]
        level: Level,
        /// A path to its checkout (with --machine, on that one), or owner/name once it was on there
        repo: String,
        /// At `auto`, start nothing more while this many of its PRs are ready,
        /// those with a no verdict too (default: as it was, at first 3)
        #[arg(long, value_name = "PRS", value_parser = clap::value_parser!(u32).range(1..))]
        ready: Option<u32>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Stop `queue run` from starting anything. Running lanes go on. With
    /// --orchestrator, stop only what that repo's orchestrator does by itself:
    /// it is not woken and what it writes is refused, until `queue resume
    /// --orchestrator`. Its lanes go on, and items it released still start
    Pause {
        /// Only this repo's orchestrator: owner/name or a path to its checkout.
        /// The owner's: an agent's session needs --said or --asked
        #[arg(long, value_name = "REPO")]
        orchestrator: Option<String>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Undo `queue pause`, or the pause of one repo's --orchestrator
    Resume {
        /// Only this repo's orchestrator: owner/name or a path to its checkout.
        /// The owner's: an agent's session needs --said or --asked
        #[arg(long, value_name = "REPO")]
        orchestrator: Option<String>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Send an item straight to a lane, with no plan or with the plan and
    /// questions as they are. The owner's: an agent's session needs --said or --asked
    Direct {
        key: String,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Let the repo's orchestrator merge one queued issue or open lane at any risk
    ///
    /// Let the repo's orchestrator merge one queued issue or open lane at any risk, without your
    /// yes for each commit, answer its questions and waive its risks, size and rechecks. Set on a queued issue, it holds for the lane that starts from it.
    /// The verdict, the CI checks, a second review and people's threads hold a merge as before,
    /// and a repo whose `[risk] orchestrator` is "none" stays yours to merge. It ends when the
    /// lane is merged, done or cancelled. `on` is the owner's: an agent's session needs --said or
    /// --asked. `off` is anyone's and works at once
    FullSend {
        #[arg(value_parser = PossibleValuesParser::new(["on", "off"]).map(|s| s == "on"), action = clap::ArgAction::Set)]
        state: bool,
        /// Its key (owner/repo#N or TEAM-123), or the lane's work id
        lane: String,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Move an item in front of another, or to the end
    #[command(group(clap::ArgGroup::new("to").required(true)))]
    Move {
        key: String,
        /// Just before this key's item
        #[arg(long, group = "to", value_name = "KEY")]
        before: Option<String>,
        /// To the end of the queue
        #[arg(long, group = "to")]
        last: bool,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Take an item out of the queue, or with --after only a wait of it
    Remove {
        key: String,
        /// Drop only the wait for this key (repeat the flag for more): the item
        /// keeps its place and its plan
        #[arg(long, value_name = "KEY")]
        after: Vec<String>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Set how many lanes may work at once, here or in one repo; one that waits
    /// for its merge does not count
    Limit {
        /// 0 starts none
        lanes: u32,
        /// owner/name or a path to its checkout (default: the whole machine)
        #[arg(long)]
        repo: Option<String>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
}

/// [`ActorArgs`] where `--agent` is the lane's.
#[derive(Args, Debug, Clone)]
pub struct QueueActorArgs {
    /// Your agent name, [a-z0-9._-]{1,40} (default: $DAISY_AGENT)
    #[arg(long)]
    actor_agent: Option<String>,
    /// Your session id, [A-Za-z0-9._:-]{1,120} (default: $DAISY_SESSION)
    #[arg(long, hide = true)]
    session: Option<String>,
}

impl QueueActorArgs {
    pub fn or_owner(self) -> Result<Actor, Refusal> {
        ActorArgs {
            agent: self.actor_agent,
            session: self.session,
        }
        .or_owner()
    }
}
