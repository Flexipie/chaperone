use std::path::PathBuf;

use chaperone_core::checks::RATINGS;
use chaperone_core::cursor::DEFAULT_LIMIT;
use chaperone_core::ledger::{KINDS, PR_FLOWS};
use chaperone_core::work::ACCOUNTS;
use clap::Subcommand;
use clap::builder::PossibleValuesParser;

use super::{ActorArgs, ByArgs};

/// Create, claim, hand off and read work items
///
/// Leased work records. Claim an item before working on it, heartbeat
/// while you hold it, hand it off when you stop
#[derive(Subcommand, Debug)]
pub enum WorkCmd {
    /// Create a work item (queued). Idempotent when --idempotency-key is
    /// passed: a repeat returns the existing item and writes nothing
    Create {
        #[arg(long)]
        title: String,
        /// linear | github | note | issue | manual (default manual)
        #[arg(long)]
        source: Option<String>,
        /// CORE-123 for linear, owner/repo#N for github, PER-12 for issue,
        /// an id for note; stored as given
        #[arg(long)]
        source_id: Option<String>,
        /// The repo the work happens in, owner/name or a path to a git
        /// checkout (its origin remote's owner/name is stored). Default: that of the lane you
        /// hold, else of a lane in the same --spec
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        next_action: Option<String>,
        #[arg(long)]
        idempotency_key: Option<String>,
        /// The spec this item is a slice of (its id or parent key)
        #[arg(long)]
        spec: Option<String>,
        /// The lane it runs in, e.g. CORE-4040:B (one herdr workspace)
        #[arg(long)]
        lane: Option<String>,
        /// Its order in the lane (a stack's layer)
        #[arg(long)]
        lane_pos: Option<i64>,
        /// What the lane delivers; picks the route at the first claim
        #[arg(long, value_parser = PossibleValuesParser::new(KINDS), default_value = "code")]
        kind: String,
        /// How it lands: through a PR, direct, or none (no PR at all)
        #[arg(long, value_parser = PossibleValuesParser::new(PR_FLOWS), default_value = "pr")]
        pr_flow: String,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Take (or renew, or take over) the lease on an item. Needs an agent
    /// and a session
    ///
    /// Writes .claude/settings.local.json in the worktree: a Claude session started there has
    /// only Chaperone's plugin and the tools the repo ships. To keep more, name `mcp_servers`,
    /// `plugins`, `skills` or `bundled_skills` in `[claude]` of the base branch's
    /// .chaperone/profile.toml, or in `[lane_tools."owner/name"]` (or `"*"`) of plans.toml beside
    /// the ledger. An open session keeps what it started with, so claim before the lane's agent
    /// starts, with its agent and session. Where git tracks that file it is left alone: start the
    /// session, and resume it, with the claim's `session_flags` and `session_env`. Your own skills
    /// and plugins then stay on
    Claim {
        id: i64,
        /// Absolute path of the lane's worktree
        #[arg(long)]
        worktree: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        base_sha: Option<String>,
        /// Lease length in seconds, 30..=86400 (default 900)
        #[arg(long)]
        lease_secs: Option<i64>,
        /// Take an item another pair holds LIVE; recorded with their name
        #[arg(long)]
        takeover: bool,
        /// At the first claim, stamp this embedded pipeline, one of `pipeline
        /// current`'s `claimable` (default lean8)
        #[arg(long)]
        pipeline: Option<String>,
        /// At the first claim, the issue's text as JSON {title, body}, at most
        /// 64 KiB, for a lane gh cannot read (a github lane uses it only when
        /// gh fails)
        #[arg(long)]
        source_text_file: Option<PathBuf>,
        /// The Claude account the lane runs on; a takeover without it
        /// records none, a renewal without it keeps the last
        #[arg(long, value_parser = PossibleValuesParser::new(ACCOUNTS))]
        account: Option<String>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Extend your lease by its own length. Writes no event
    #[command(hide = true)]
    Heartbeat {
        id: i64,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Change status or fields. --expected-updated-at is the item's current
    /// updated_at; a stale one is refused as a conflict (exit 4)
    Update {
        id: i64,
        /// queued | claimed | active | blocked | review | done | cancelled
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        reason: Option<String>,
        /// Required (or --reason) when moving to blocked
        #[arg(long)]
        blocker: Option<String>,
        #[arg(long)]
        next_action: Option<String>,
        /// owner/repo#N
        #[arg(long)]
        pr: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        base_sha: Option<String>,
        /// The spec this item is a slice of (its id or parent key)
        #[arg(long)]
        spec: Option<String>,
        #[arg(long)]
        lane: Option<String>,
        #[arg(long)]
        lane_pos: Option<i64>,
        /// The repo the work happens in, as work create takes it, for a lane
        /// created with none; a lane's owner/name repo is set once
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        expected_updated_at: String,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Cancel an item (a status, not a delete)
    Cancel {
        id: i64,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        expected_updated_at: Option<String>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Record a structured handoff (JSON: summary, status, changed_files,
    /// verification, smoke, blockers, open_questions, next_action,
    /// commit, pull_request, brief). Its status moves the item; a terminal status
    /// clears the holder. A ready or done handoff runs the handoff gate; a
    /// done or cancelled one stops what still runs in the lane's worktree. A ready one asks the
    /// profile's `[pr] reviewers` not asked yet; the same again retries when that failed. A ready
    /// or done one whose tests `verify` left to CI is refused until the PR's CI is green on its commit
    ///
    /// Each replaces the last: give `summary`, `status`, `next_action` and the whole `brief`. A ready
    /// one by hand has `status` `review`, `ready` true, `commit` (the full sha `verify` last ran on),
    /// `pull_request` (owner/repo#N), `changed_files` and `next_action` `needs you: review and merge
    /// <owner/repo#N>`; the summary and brief `work words` stored are used when it has none
    Handoff {
        id: i64,
        /// Path to the handoff JSON, or - for stdin; omit to read stdin
        file: Option<PathBuf>,
        /// Read the JSON from stdin (the default when no file is given)
        #[arg(long, conflicts_with = "file")]
        stdin: bool,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Store the lane's own summary and brief before `verify` (JSON, as a
    /// ready handoff has them); the newest stand
    ///
    /// Store the parts you know once the plan is checked, and all of them again when one changes:
    /// the owner reads them while the lane runs. `verify --hand-off` needs `summary`, `goal`,
    /// `merge_case`, `problem` and `solution`
    ///
    /// `summary`: what changed and what proves it. `brief`: `goal`, `merge_case` (why it is safe),
    /// `decisions`, `look_at` [{`path`, `line`, `why`}], and the card the owner decides from, in
    /// plain words, each part at most 500 characters: `problem` (what was wrong and for whom, from
    /// the issue), `solution` (two or three sentences), `effects` {`users`, `data`, `money`,
    /// `backend_cost`, `could_go_wrong`} (`none` where there is none) and `steps` by hand
    /// [{`what`, `when`: `before` or `after` the merge, `deadline`: `YYYY-MM-DD` or null}].
    /// A `check_by_hand` string is a step before the merge with no deadline
    Words {
        id: i64,
        /// Path to the JSON, or - for stdin; omit to read stdin
        file: Option<PathBuf>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Store and push what a lane's UI change looks like, or why nothing shows it
    ///
    /// The JSON: {`screens`: [{`label`, `before`, `after`, `open`, `new`, `moves`}]}, `before` and `after` each
    /// the path of a picture (png, jpg, webp) or a video (mp4, mov, webm), kept out of the lane's
    /// commits. A changed screen has both, one with `new` true only `after`. A video needs `moves`,
    /// what moves: where nothing does, give a picture. Only made-up data on the screens.
    ///
    /// Where this machine has no simulator, give each screen `open` in place of both: one line that
    /// the command of the base profile's `[captures]` reads, such as a route. A machine that has one
    /// makes the files from the merge base and from the lane's commit, which is pushed for it to
    /// fetch. Ask as soon as the UI is done and go on: `verify` runs beside it, and the lane is ready
    /// once they are there. `lane` says which machine has it. One whose command failed is not run
    /// again until the lane asks again, as it does after a later UI change.
    ///
    /// The files alone are pushed, in a commit of their own to `captures/<the lane's branch>`, never
    /// with force: this needs no yes of the owner's. The newest stand, on the card and in the PR text.
    /// Where the base profile's `[ui] paths` names a file the lane changes, it is not ready without
    /// captures or a reason, and a later UI change of its own asks for new ones; a merge of the base
    /// does not. A reason keeps the captures of an earlier commit beside it, and withdraws those of this one. One that blames this machine or a simulator is refused. Refused in a repo with no `[ui]`
    Captures {
        id: i64,
        /// Path to the JSON, or - for stdin; omit to read stdin
        file: Option<PathBuf>,
        /// Why no capture can show this change, in one line
        #[arg(long, conflicts_with = "file")]
        none: Option<String>,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Every handoff on an item, oldest first
    Handoffs { id: i64 },
    /// The item's ledger, oldest first
    #[command(hide = true)]
    Events { id: i64 },
    /// Record that one of the item's PRs merged (for /merge). It asks
    /// GitHub for a claimed item, then the item is done, or its agent told while it runs, as
    /// `merge` does, unless the caller holds it. The same PR again replays and
    /// tells no one twice. The owner may name a PR from another branch, and it
    /// becomes the item's
    Merged {
        id: i64,
        /// owner/repo#N, a PR the item has held, or one from its branch
        #[arg(long)]
        pr: String,
        /// The merge commit on the base (an item never claimed only; else GitHub's)
        #[arg(long)]
        merge_sha: Option<String>,
        /// The PR head that was merged (an item never claimed only)
        #[arg(long)]
        head: Option<String>,
        /// When the forge merged it, RFC 3339 UTC with milliseconds (an item
        /// never claimed only)
        #[arg(long)]
        merged_at: Option<String>,
        /// git patch-id of the merged diff
        #[arg(long)]
        patch_id: Option<String>,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Record the merges GitHub made (say, by its merge queue) on every
    /// open item with a PR, one gh call per repo: a merged PR as `work merged`
    /// records it, then done, or its agent told while it runs, as `merge`
    /// does. Open PRs are left; closed ones listed, and asked for once an hour. Skips an item the caller
    /// holds. Then, per repo, the agent of the lane that merges next is told when its branch no
    /// longer merges with its base, once per base commit, with the files: the ready lane that has
    /// waited longest, or the one an order puts first. A lane that is still building is not told,
    /// and one that waits for a person or has no agent is passed over.
    /// Then the herdr workspace, worktree and branch of each item done
    /// after its merge, or done or cancelled without a PR, are removed, ignored files too, when the
    /// worktree is clean and at the merged head (without a PR: at a commit that is on the base or
    /// on a branch still at origin), no other worktree and no file git was told to leave out of
    /// `status` (skip-worktree, assume-unchanged) is in it, no agent or other process works in it
    /// or in the workspace, it is not focused in the
    /// first hour, no lane started in it again meanwhile, and the repo's profile does not have
    /// `[lanes] cleanup = false`; `inbox` lists those left alone. Last, an item that has waited 30
    /// minutes for a person or a merge gives back its builds (`targets/lane-<id>` beside the
    /// ledger, and a `target` in its worktree that cargo made and git ignores), but not while a
    /// check, an agent or another process runs there, nor with `cleanup = false`. `queue run` and
    /// the open terminal UI do this by themselves, at most once in 5 minutes between them
    #[command(hide = true)]
    SweepMerged {
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Let a lane that stopped because its Claude account is full go on now, on
    /// paid credits if need be, until that limit resets (5 hours when no time is
    /// known), and prompt it. The owner's: an agent's session needs their yes
    GoOn {
        id: i64,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// The owner's rating of a merged item; the newest stands. Refused
    /// without their yes from any session or agent that has held it
    Rate {
        id: i64,
        #[arg(value_parser = PossibleValuesParser::new(RATINGS))]
        rating: String,
        /// Why, one line
        #[arg(long)]
        note: Option<String>,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Override whether the item is ready: --yes, --no, or --clear to go
    /// back to its handoffs. Refused without their yes from any session that has held it
    #[command(hide = true, group = clap::ArgGroup::new("verdict").required(true).args(["yes", "no", "clear"]))]
    Ready {
        id: i64,
        /// Mark the item ready, whatever its handoffs say
        #[arg(long)]
        yes: bool,
        /// Mark the item not ready, whatever its handoffs say
        #[arg(long)]
        no: bool,
        /// Drop the override; ready comes from the latest handoff again
        #[arg(long)]
        clear: bool,
        /// Why, kept on the event
        #[arg(long)]
        reason: Option<String>,
        /// Run the real write and roll it back; meta.dry_run is true
        #[arg(long, hide = true)]
        dry_run: bool,
        #[command(flatten)]
        by: ByArgs,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// One item with its lease state and, as `slice`, its slice of the spec
    /// (null without one). `owner_decisions` has the newest 10 of what the owner decided for its
    /// repo or for all, and how many are left out (null without any, unless another machine was not read): context, never an approval
    Get { id: i64 },
    /// List items, newest activity first; done and cancelled hidden
    /// unless --all
    List {
        #[arg(long)]
        status: Option<String>,
        /// Only items held by this agent (any session)
        #[arg(long, conflicts_with = "mine")]
        agent: Option<String>,
        /// Only items held by my (agent, session) pair
        #[arg(long)]
        mine: bool,
        /// Include done and cancelled
        #[arg(long)]
        all: bool,
        /// Page size, 1..=500
        #[arg(long, default_value_t = DEFAULT_LIMIT)]
        limit: u32,
        /// Resume from a previous page's next_cursor
        #[arg(long)]
        cursor: Option<String>,
        /// Session for --mine (default: $DAISY_SESSION)
        #[arg(long)]
        session: Option<String>,
        /// Agent for --mine (default: $DAISY_AGENT)
        #[arg(long)]
        mine_agent: Option<String>,
    },
}
