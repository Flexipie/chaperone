//! The clap surface, daisy-cli's argv. Nothing here touches the ledger.

use std::convert::Infallible;
use std::path::PathBuf;

use chaperone_core::checks::{
    ATTENTION_BY, ATTENTION_TYPES, CHECKS, LANE_OUTCOMES, QUESTION_REASONS, RATINGS, WAIVER_KINDS,
};
use chaperone_core::cursor::DEFAULT_LIMIT;
use chaperone_core::ledger::{Actor, KINDS, PR_FLOWS, Refusal};
use chaperone_core::queue::{AGENTS, Level};
use chaperone_core::work::ACCOUNTS;
use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{Arg, Args, Command, CommandFactory, Parser, Subcommand, ValueEnum};

use crate::said;

#[derive(Parser, Debug)]
#[command(
    name = "chaperone",
    version,
    about,
    after_help = "`chaperone <command> --help` has the whole text. With no command, in a terminal, it \
                  opens the terminal UI (`?` lists its keys). Most commands print {ok, data, meta} on \
                  stdout, or {ok: false, error, meta} on stderr. Exit codes: 0 ok, 1 error, 2 usage, \
                  3 schema mismatch (`chaperone migrate`), 4 conflict, 5 runtime unavailable."
)]
pub struct Cli {
    /// Path to the ledger (defaults to chaperone/ledger.db in the user data dir)
    #[arg(long, global = true)]
    pub db: Option<PathBuf>,
    /// Output format: json is one {ok, data, meta} object; jsonl is one
    /// item per line followed by a trailer that is the only line with an
    /// `ok` key
    #[arg(long, global = true, value_enum, default_value_t = Format::Json)]
    pub format: Format,
    #[command(subcommand)]
    pub cmd: Option<Cmd>,
}

pub fn command() -> Command {
    said::OWNERS.iter().fold(Cli::command(), takes_said)
}

fn takes_said(at: Command, path: &&str) -> Command {
    let (name, rest) = path.split_once(' ').unwrap_or((path, ""));
    at.mut_subcommand(name, |c| match rest {
        "" => c
            .arg(Arg::new("said").long("said").value_name("WORDS").help(
                "The owner's words, as they typed them in this agent session's chat: the command \
                 then runs as the owner",
            ))
            .arg(
                Arg::new("asked")
                    .long("asked")
                    .value_name("QUESTION")
                    .value_parser(clap::value_parser!(i64))
                    .conflicts_with("said")
                    .help(
                        "In place of --said, the id of the question this session asked with this \
                         command (`ask ... -- <command>`) and the owner answered with a yes",
                    ),
            ),
        rest => takes_said(c, &rest),
    })
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Json,
    Jsonl,
}

// Parsed once per process, never stored in bulk.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand, Debug)]
pub enum Cmd {
    #[command(subcommand)]
    Work(WorkCmd),
    Queue {
        /// The machine whose queue it is, by its name in machines.toml
        /// (default: this one; `list` then shows every machine's)
        #[arg(long, global = true)]
        machine: Option<String>,
        #[command(subcommand)]
        cmd: QueueCmd,
    },
    /// Your scheduled bots on every machine, and what came of their runs
    ///
    /// Your scheduled bots, as the command that bots.toml names prints them:
    /// `command = ["<program>", "<argument>"]`, in a file beside the ledger of each
    /// machine that has bots. docs/bots.md has what it is called with and what it prints
    Bots {
        /// The machine whose bots they are, by its name in machines.toml
        /// (default: this one; `list` then shows every machine's)
        #[arg(long, global = true)]
        machine: Option<String>,
        #[command(subcommand)]
        cmd: BotsCmd,
    },
    /// A repo's open issues, from its tracker
    ///
    /// A repo's open issues, from the tracker its profile's `[tracker]` names:
    /// GitHub, also without a profile, or Linear, as the daisy app on this
    /// machine last read it. Yours first, then by state, then the newest.
    /// `taken` says that one is in the queue or in a lane, on any machine.
    /// When they cannot be read it fails and says why; `queue add` takes a
    /// key that is not listed. `has_more`: more match than --limit, or the tracker has more than
    /// was read; there is no next page. Read-only
    Issues {
        /// Only those with this in their number, title or labels; the one whose
        /// key or number it is comes first
        search: Option<String>,
        /// owner/name or a path to its checkout
        #[arg(long)]
        repo: String,
        #[arg(long, default_value_t = DEFAULT_LIMIT, value_parser = clap::value_parser!(u32).range(1..=500))]
        limit: u32,
    },
    /// Hand new work to a repo's orchestrator, in your words
    ///
    /// Hand new work to the repo's orchestrator session on this machine, in
    /// your words: it drafts the issues in its terminal and files none before
    /// the owner says yes there. Refused, with the text in the error's
    /// `details`, while that session is not waiting for a prompt, or not open
    /// and there is no --start
    Draft {
        /// owner/name or a path to its checkout
        #[arg(long)]
        repo: String,
        /// What should change, as you would say it
        #[arg(required_unless_present = "file")]
        text: Option<String>,
        /// A file with the text, at most 64 KiB
        #[arg(long, conflicts_with = "text")]
        file: Option<PathBuf>,
        /// When that session is not open, start one with the text in its first
        /// prompt, unless the repo is off (`queue level`)
        #[arg(long)]
        start: bool,
    },
    #[command(subcommand)]
    Spec(SpecCmd),
    #[command(subcommand)]
    Check(CheckCmd),
    #[command(subcommand)]
    Reviews(ReviewsCmd),
    #[command(subcommand, hide = true)]
    Review(ReviewCmd),
    #[command(subcommand, hide = true)]
    Usage(UsageCmd),
    #[command(subcommand)]
    Attention(AttentionCmd),
    /// Ask the owner or the orchestrator a question on a lane
    ///
    /// Ask the owner or the orchestrator a question on a lane, or with --key on
    /// a queued item that has none yet: `inbox` lists it until `chaperone answer
    /// <event_id>` answers it, the lane ends, or the item leaves the queue
    /// without one. One to the owner is one question, with one `?`: ask each by
    /// itself.
    /// Every text is one line of at most 500 characters, redacted at write.
    /// The same question again with nothing new on the lane replays
    Ask(AskArgs),
    /// What needs you, across repos and machines
    ///
    /// What needs you, across repos, one line each: open questions, answers
    /// their lane has not read yet, lanes ready to merge, lanes blocked or
    /// stopped, what `queue run` does not start until you act and orchestrators
    /// nothing wakes, then the newest choices orchestrators made for you
    /// (`overrule`) and a line per repo: whether it is looked after. A lane
    /// whose PR is in GitHub's merge queue says its position, one thrown out of
    /// it the reason. From this machine's ledger and that of each other machine in machines.toml, over
    /// ssh: its rows as last read, with their age, while a new reading for the
    /// next call is taken in the background. Read-only
    ///
    /// machines.toml, beside the ledger, has `machine = "<this one's name>"`, for each other one a
    /// `[[remote]]` table with `machine`, `ssh` (its host) and, if wanted, `terminal = "mosh"`, and
    /// under `[repos]` the machines a repo may run on, `"owner/name" = ["<machine>"]` (one left
    /// out: this one alone). ssh must find `chaperone` on the PATH of the other machine.
    ///
    /// A `[[tests.suites]]` of the base profile that needs macos, on a lane whose machine is no Mac,
    /// is run by a Mac before the merge, by the `queue run` timer there: its machines.toml has the
    /// lane's machine as a `[[remote]]` and names itself for the repo under `[repos]`. Of the Macs
    /// that asked in the last 15 minutes one with a free slot runs it, then the quickest so far;
    /// `[checks."owner/name"]` with `"<suite>" = "<machine>"`, in the machines.toml of the lane's
    /// machine, picks one yourself. Until it passed the lane `waits for a Mac` and `merge` refuses it
    Inbox {
        /// The rows as the usual envelope, not lines
        #[arg(long)]
        json: bool,
        /// Wait for a new reading of the other machines, 20 s at most
        #[arg(long)]
        live: bool,
        #[arg(long, hide = true)]
        question: Option<i64>,
    },
    /// What the commands that go by kept readings leave running for the next call
    #[command(hide = true)]
    RereadMachines {
        view: String,
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// What two machines say to each other about a suite only one of them can run
    #[command(subcommand, hide = true)]
    Suite(SuiteCmd),
    #[command(hide = true)]
    WakeOrchestrator {
        repo: String,
        #[arg(long)]
        turn_ended: bool,
    },
    /// Answer a question and prompt its lane
    ///
    /// Answer a question once (another answer is a conflict that shows the
    /// first; the same one again prompts a lane that has not read it), then
    /// prompt the lane through herdr when its agent is idle;
    /// else the lane's next session-start or stop hook hands it over. For the
    /// owner (the default with no agent and session set, but refused over ssh
    /// with no terminal) or an orchestrator
    Answer {
        /// The question's id, as `inbox` shows it: `<machine>:<id>` for one
        /// on another machine, whose ledger takes the answer
        #[arg(value_parser = question_id)]
        id: (Option<String>, i64),
        /// One line, at most 500 characters. Redacted at write
        text: String,
        /// Whose answer it is (default: the agent's own). An orchestrator
        /// passes on the owner's with --said
        #[arg(long, value_parser = PossibleValuesParser::new(ATTENTION_BY))]
        by: Option<String>,
        /// An orchestrator's: this is a choice made for the owner, for this
        /// reason. `brief` and `inbox` list it, and `overrule` changes it
        #[arg(long, value_name = "REASON")]
        why: Option<String>,
        #[arg(long, hide = true)]
        said_stdin: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// The one page of a repo an orchestrator starts from
    ///
    /// The one page an orchestrator starts from, of one repo: what waits for
    /// its judgement (each with the id `decide` takes), the owner's open
    /// questions, the lanes, which of them change the same files (by their
    /// newest diff check), the queue, the other machines' lanes and queues
    /// as last read, the limits, what was chosen for the owner and the newest
    /// decisions. At most 20 lines each, and how many more. First what the session before this one wrote
    /// of its chat with the owner (`summarize`), whole. Read-only
    Brief {
        /// owner/name or a path to its checkout
        #[arg(long)]
        repo: String,
        /// Every line, as the usual envelope
        #[arg(long)]
        json: bool,
    },
    /// Keep one orchestrator session for a repo
    ///
    /// Keep one orchestrator session for a repo, as the tab `orchestrator` of
    /// the herdr workspace of its main checkout, opened if it is not: starts
    /// it while the repo has lanes or queued items, wakes it when something
    /// new waits for its judgement, and replaces it when it is gone, past
    /// --max-context (once it wrote its summary, and up to 800000 not while
    /// the owner chats with it), or still busy an hour after its last prompt with
    /// something open. Each `queue run` does the same for a repo at `watch` or
    /// `auto`. Run by hand it starts one without work too
    Orchestrate {
        /// owner/name or a path to its checkout
        #[arg(long)]
        repo: String,
        /// Replace the session once its context holds more tokens than this
        /// (default: the last one passed, else 500000)
        #[arg(long, value_name = "TOKENS")]
        max_context: Option<u32>,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// The orchestrator's decision on something `brief` lists
    ///
    /// The orchestrator's one decision on something `brief` lists to judge,
    /// which takes it off that list. On a question it passes it to the owner
    /// (`answer` answers it). A second decision replays the first. Refused
    /// from any session but the repo's orchestrator
    Decide {
        /// The id, as `brief` shows it
        about: String,
        /// One line, at most 500 characters. Redacted at write
        #[arg(long)]
        why: String,
        /// Tell the lane this first, once, as an answer reaches it: one line
        #[arg(long)]
        tell: Option<String>,
        /// Put these queued keys first among the repo's items, in this order;
        /// other repos' items keep their places
        #[arg(long, value_name = "KEY", value_delimiter = ',')]
        order: Vec<String>,
        /// A queued item starts only once the lanes of these keys are merged,
        /// done or cancelled; a ready lane's PR is to merge after theirs,
        /// which the inbox and the merge page say and nothing enforces
        #[arg(long, value_name = "KEY", value_delimiter = ',')]
        after: Vec<String>,
        /// A ready lane's PR is to merge before those of these open lanes
        #[arg(long, value_name = "KEY", value_delimiter = ',')]
        before: Vec<String>,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Change a choice an orchestrator made for you
    ///
    /// Overrule a choice an orchestrator made for the owner, once: its lane is
    /// told what to do instead as `answer` tells it. With no lane left to
    /// tell, the repo's orchestrator judges what follows. The owner's: an agent's
    /// session needs --said or --asked
    Overrule {
        /// The choice's id, as `inbox` and `brief` show it: `<machine>:<id>`
        /// for one on another machine
        #[arg(value_parser = question_id)]
        id: (Option<String>, i64),
        /// What to do instead: one line, at most 500 characters. Redacted at
        /// write
        instead: String,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// The orchestrator's summary of its chat with the owner, for the repo's
    /// next session: `brief` shows it there as information. Another one
    /// replays the first until the owner types again
    #[command(hide = true)]
    Summarize {
        /// The text: at most 4000 characters. Redacted at write
        #[arg(long)]
        file: PathBuf,
        #[command(flatten)]
        actor: ActorArgs,
    },
    #[command(subcommand)]
    Finding(FindingCmd),
    #[command(subcommand)]
    Evidence(EvidenceCmd),
    #[command(subcommand)]
    Slot(SlotCmd),
    /// Numbers of merged lanes: time, tokens, checks, attention
    ///
    /// R11's lane and cohort numbers, read from the ledger: claim to
    /// merge, tokens, peak context, attention, checks and the verdict on
    /// the merged head. A number nothing records yet is null, and
    /// `missing` names what it needs
    #[command(group(clap::ArgGroup::new("cohort").required(true)))]
    Stats {
        /// Lanes with a PR merged at or after this: YYYY-MM-DD (00:00 UTC)
        /// or RFC 3339 UTC with milliseconds
        #[arg(long, group = "cohort")]
        merged_since: Option<String>,
        /// These work items (repeat the flag for more)
        #[arg(long, group = "cohort")]
        work: Vec<i64>,
        /// First record each revert of a merged lane's PR on its repo's
        /// default branch (gh api), so `reverts` is known
        #[arg(long)]
        scan_reverts: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// One day of every machine on one page
    ///
    /// One day of every machine in machines.toml on one page, as text: how long
    /// the merged lanes waited, were built, checked and merged, then what cost time or
    /// failed: silent lanes, lanes with many rounds, failed starts, ended orchestrators,
    /// the extra reviewers, refused and slow commands. First, as it is now, how full each
    /// machine's disk is (`! NEARLY FULL` over 85 %) and what lanes' worktrees, with
    /// their own builds, and the harness's check builds take of it. Each number is followed by the day
    /// before's and the median of the seven days before, and `! WORSE` when it is well above
    /// both. The other machines are asked at once, for at most 20 s; one that cannot be read
    /// is named as not read. At most five of each; with `--format json` (or jsonl) all of
    /// them, as {ok, data, meta}. What nothing recorded is not known, never 0. Read-only
    Report {
        /// YYYY-MM-DD, from midnight to midnight by this machine's clock
        /// (default: today)
        #[arg(long)]
        day: Option<String>,
        /// What another machine's report asks this one, as UTC time boundaries
        #[arg(
            long,
            hide = true,
            value_delimiter = ',',
            num_args = 1,
            conflicts_with = "day"
        )]
        ends: Vec<String>,
    },
    /// Every lane in one row, those that need you first
    ///
    /// Every lane's row, needs-you first: the work item, its lane state and
    /// why, its step and last activity, and its newest handoff, from the
    /// ledger alone. A field only GitHub or herdr knows is unknown, and
    /// `missing` names the source. The other machines in machines.toml are
    /// read as `inbox` reads them. Read-only
    Lanes {
        /// Also lanes done more than three days ago
        #[arg(long)]
        all: bool,
        /// Only lanes in this repo (owner/name, any case)
        #[arg(long)]
        repo: Option<String>,
        /// Instead of the lanes, the PRs in GitHub's merge queue of --repo, or of each repo these
        /// lanes are in, on any machine, `*` before your own and those of lanes. Of the default
        /// branch; a repo with no merge queue is left out. Lines, or with `--format json` (or
        /// jsonl) the envelope
        #[arg(long, conflicts_with = "live")]
        merge_queue: bool,
        /// Also ask herdr for each lane's agent and GitHub for each open
        /// lane's PR and issue (one query per repo, all at once). A source
        /// that has not answered in 10 s is given up on: its lanes name it in
        /// `missing`, and meta.source_freshness says why. Waits for a new
        /// reading of the other machines too, 20 s at most
        #[arg(long)]
        live: bool,
    },
    /// What is left on each AI account
    ///
    /// What is left on each AI account in plans.toml (beside the ledger), on
    /// this machine and the others it names: per window the percentage left
    /// and when it resets, how old the reading is, and the tokens lanes spent
    /// on it in the last 7 days. An account that cannot be read says why and
    /// keeps its last reading. Reads only what each tool prints, never a
    /// credential file
    ///
    /// plans.toml has `machine` (this one's name), `claude_limit` (the percent used at which a
    /// Claude login is full and no session goes on there, 98 when unset) and `team_command`. Each
    /// `[[account]]` has `tool` (claude, codex, cursor or google), `name` (for claude, what
    /// `work claim --account` takes), `config_dir` (claude only), `shared` and `team_user` (read
    /// from team_command). Each `[[remote]]` has `machine` and `command`, its `plans --json`.
    /// `[lane_tools]` is in `work claim --help`
    Plans {
        /// The {ok, data, meta} object instead of lines
        #[arg(long)]
        json: bool,
        /// Use the last reading of an account when it is at most this old
        #[arg(long, value_name = "SECS", default_value_t = 0)]
        max_age: u32,
        /// Only this machine's accounts, none of plans.toml's remotes
        #[arg(long)]
        local: bool,
    },
    /// One lane's page, or with --merge the page before its merge
    ///
    /// One lane's page, as text: goal, step, PR, tokens, questions and
    /// answers, decisions, findings and what became of them, checks and
    /// plan, from the ledger alone. With `--format json` (or jsonl), the
    /// same as {ok, data, meta}. Read-only
    Lane {
        /// The work id, or the tracker key in any case (owner/repo#N,
        /// CORE-123): of several lanes on one key, the newest not cancelled
        lane: String,
        /// Only the page to read before its merge: what changes, what was
        /// checked and what was not, and who merges; asks GitHub for CI and
        /// unresolved comments
        #[arg(long)]
        merge: bool,
        /// The machine whose lane it is, by its name in machines.toml
        /// (default: this one)
        #[arg(long)]
        machine: Option<String>,
    },
    /// Write, again if it is there, the plain-words text `lane --merge` starts
    /// with, about the commit the lane last handed off: one session with no
    /// tools reads the goal, what was checked and the diff. A ready handoff
    /// starts it by itself. One that fails is recorded with why, exit 0; a
    /// second on the lane waits for the first
    #[command(hide = true)]
    Explain {
        /// The work id
        work: i64,
        /// Only when that commit has no text yet
        #[arg(long)]
        missing: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Run every check on a lane's commit, up to the first that stops it
    ///
    /// First `tidy`: it commits its cuts of comments that restate the code,
    /// and hands the first review the doc lines the change made false (on
    /// lean6 it stops until the lane has fixed each, or kept it with a
    /// reason, and runs again after the review). Then `check run` diff, smoke (where the base profile declares `[smoke]`
    /// and no smoke is carried to the commit), review, tests and verdict on
    /// the lane's commit in that order (the tests already run while an extra
    /// reviewer still reads, when the main review holds nothing), under one hold of the lane's run lock
    /// (a second run is a conflict, exit 4), stopping at the first step
    /// refused or not passed; the verdict runs only after a complete review
    /// that leaves no finding blocking, and a review stop lists them (also the comment and doc findings with no outcome).
    /// Then `cases`: a plan case no smoke showed and what the verdict says a
    /// user would meet go to the owner (on lean6 and lean7 such a case first
    /// sends the lane back once).
    /// Prints each step and where and why it stopped. The plan is not a step
    ///
    /// A cut is a whole comment the change added, between statements, without which the file's code
    /// is the same; the later steps run on the commit made of them. Nothing is cut with an
    /// uncommitted change in a tracked file, on a merge commit, once the lane is handed off ready,
    /// with no git identity, where `commit.gpgsign` is on or while a git command holds the index
    /// lock, which the harness holds meanwhile: a `git add` or `git commit` at that moment fails and
    /// can be run again. The trailer `Tidy-kept: <path>:<line> <why>` on a commit keeps the comment
    /// on that line, also one put back after its cut; a why that puts it off does not
    ///
    /// With `[ci] tests` in the base profile, a clean merge of the base onto a commit whose tests
    /// passed runs none here: its ready handoff waits on CI (#653). Not in a lane that changes
    /// `.github/`, `.config/` or a path `[ci] config` names (globs), as GitHub runs the PR's own
    /// workflows and test config. An older chaperone refuses a profile with `config`: update each
    /// machine first
    ///
    /// With CHAPERONE_CLAUDE_ACCOUNTS set (`name=path,name=path`), its Claude sessions, and those
    /// of `check run`, `explain` and `review pr`, run on the first account no lane is using, and
    /// start again on the next when one is used up. A path is absolute: a config dir, or a program
    /// run in place of `claude`, which must pass every argument on (they carry the session's tools,
    /// sandbox and limits). Your own login is the path `command -v claude` prints
    Verify {
        #[arg(long)]
        work: i64,
        /// The lane's smoke script, recorded first as `check record --check
        /// smoke --outcome ran --run <script>` on the lane's commit; one that
        /// claims nothing (exits other than 0) stops verify there
        #[arg(long)]
        smoke: Option<PathBuf>,
        /// Once every step passed, `pr open`; then `queue run` hands the lane
        /// off ready when the PR's CI is green, and prompts the lane when it is red (but
        /// reruns known flakes once per commit: `jobs`, `tests` and `failed` in the base profile's
        /// `[flakes]`, and a job that never got a machine until it gets one),
        /// the base conflicts, a gate refuses or 60 minutes passed (`inbox` has it as `red CI`
        /// while no agent can be told). A conflict waits, however long, while another lane of the
        /// repo merges first. Green is every check the base requires there and
        /// passed, or, where it requires none, those there 10 minutes after the push. An
        /// answer, a prompt, a send-back or a handoff since `verify` began refuses or ends it.
        /// An open question or an uncommitted change holds it back. No lane an overrule holds
        /// is handed off: only its own handoff lifts that. Needs
        /// the lane's `work words` and this machine's timer (`timer install`).
        /// Removes an untracked `--smoke` script first, and puts it back if `pr open` fails
        #[arg(long)]
        hand_off: bool,
        /// `pr open`'s
        #[arg(long, requires = "hand_off")]
        title: Option<String>,
        /// `pr open`'s
        #[arg(long, requires = "hand_off")]
        ci_fix: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    #[command(subcommand)]
    Pr(PrCmd),
    /// Merge a lane's PR
    ///
    /// The owner's merge of the lane's PR: on a
    /// YES verdict on --head, the lane ready and GitHub's PR head still
    /// --head, `gh pr merge --squash --delete-branch --match-head-commit`
    /// (on a merge queue GitHub's `enqueuePullRequest`, which only joins it), then
    /// `pr.merged`, then the done handoff unless the lane's lease is
    /// live and its agent runs, when `herdr agent prompt` tells it to hand
    /// off done.
    /// Refused without --said or --asked from any lane's session and any session or agent that has
    /// held the lane, with either until CI has passed; and always on
    /// a person's unresolved thread and on an unread required review; `warnings`
    /// name other open PRs on the same files and the deploy order
    Merge {
        #[arg(long)]
        work: i64,
        /// The machine whose lane it is, by its name in machines.toml
        /// (default: this one). Its own chaperone merges, by its own ledger
        #[arg(long)]
        machine: Option<String>,
        /// The head you confirm (default: the lane's handoff head)
        #[arg(long)]
        head: Option<String>,
        /// Merge over people's unresolved review threads, with why, one line:
        /// kept in the ledger. The owner's only
        #[arg(long, value_name = "WHY")]
        despite_threads: Option<String>,
        #[command(flatten)]
        by: ByArgs,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Approve a lane's PR at its commit, for the orchestrator to merge
    ///
    /// Approve the merge of a lane's PR at the commit it handed off, as the
    /// owner: the repo's orchestrator then merges that commit, and no other,
    /// above its risk tier too, once every check passed. From a terminal outside
    /// any agent's session, or with --said or --asked from one. A later commit needs its own approval
    Approve {
        #[arg(long)]
        work: i64,
        /// The machine whose lane it is, by its name in machines.toml
        /// (default: this one)
        #[arg(long)]
        machine: Option<String>,
        /// The commit you approve (default: the lane's handoff head)
        #[arg(long)]
        head: Option<String>,
    },
    #[command(subcommand, hide = true)]
    Pipeline(PipelineCmd),
    /// Check what would stop a first lane
    ///
    /// What would stop the first lane of each repo that is switched on: its
    /// checkout, Claude Code's trust in it, the gh and claude logins, and the
    /// tools its base profile's `[tests]` and `[smoke]` start.
    /// Any finding is a `drift` error (exit 1) listing each. Read-only
    Doctor,
    /// Create the ledger, or migrate it to this binary's version
    ///
    /// Create the ledger, or migrate it to this binary's version after a
    /// backup. Refuses a file that is not a Chaperone ledger
    Migrate,
    /// Install the Claude Code plugin embedded in this binary
    ///
    /// Write the Claude Code plugin embedded in this binary as a
    /// marketplace in the user data dir, replacing what was there, and
    /// register it with `claude plugin marketplace add` and `claude plugin
    /// install chaperone@chaperone --scope user`. Safe to run again.
    /// Never reads the ledger
    Install,
    /// Remove what `install` registered
    ///
    /// `claude plugin uninstall` and `claude plugin marketplace remove` for
    /// what `install` registered (a refusal of what is not there is
    /// reported, not an error), then delete the marketplace directory
    Uninstall,
    #[command(subcommand)]
    Timer(TimerCmd),
    /// The plugin's Claude Code hook, in a session started with
    /// $CHAPERONE_WORK, for the lane it claimed last, else that one: reads
    /// the hook's JSON on stdin and prints the hook's answer, not an
    /// envelope. Nothing outside a lane on a schema 2 pipeline, but in the
    /// session `orchestrate` starts ($CHAPERONE_ORCHESTRATOR): `pre-bash`
    /// there denies a merge by gh, `prompt` records when the owner typed, and
    /// `stop` past the context limit asks for its summary or ends its lease,
    /// and wakes it. The plugin's shim keeps every failure silent
    #[command(hide = true)]
    Hook { event: HookEvent },
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum HookEvent {
    /// The lane's state, gates not passing yet and commands, as context
    SessionStart,
    /// Deny `gh pr merge`, and `chaperone work ready --yes` without --said or --asked
    PreBash,
    /// End the turn before the next model call while the session's Claude
    /// login is full; `queue run` goes on with it once there is room
    ToolBatch,
    /// Block a stop once the branch moved past the lane's ready handoff, while
    /// the lane needs someone it has not asked, on an answer it has not read, or
    /// once it is done and its lane has a next item queued
    Stop,
    /// Record the API error the turn stopped on, once per error kind, and a
    /// `rate_limit` stop's Claude session id; after `server_error`, prompt the
    /// lane to carry on, twice at most until it moves
    StopFailure,
    /// Record a prompt typed into the lane as attention `prompted`; any prompt
    /// lifts the lane's `api: ` blocker
    Prompt,
    /// The resume `stop-failure` starts, detached: waits, then prompts the
    /// lane unless it moved
    #[value(hide = true)]
    Resume,
}

/// The lane's pull request
#[derive(Subcommand, Debug)]
pub enum PrCmd {
    /// Under the lane's run lock (a second run is a conflict, exit 4), on
    /// a clean worktree at the lane's branch tip: `check run diff` (the
    /// same tree replays), refused with a file git counts no lines of that
    /// is no asset. The repo's tests are left to CI.
    /// Then `git push origin <commit>:refs/heads/<branch>`
    /// and `gh pr create`, or an edit when the lane holds a PR or gh
    /// lists one for the branch, with a body made from ledger facts; a PR
    /// new to the ledger is recorded as `pr.opened` on that commit
    Open {
        #[arg(long)]
        work: i64,
        /// Default on create: the work item's title; on edit, kept. With the
        /// base profile's `[pr] title`, needed until the lane records its PR and
        /// refused unless it fits; after that, the PR's own title is kept only
        /// when it fits
        #[arg(long)]
        title: Option<String>,
        /// Open it as a draft (create only)
        #[arg(long)]
        draft: bool,
        /// The push only fixes a red CI: not a round since the PR opened
        #[arg(long)]
        ci_fix: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
}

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

impl Cmd {
    /// The command's name when it writes, refused under
    /// `DAISY_CLI_READONLY=1` (a dry run included: it takes the write lock).
    pub fn write_name(&self) -> Option<&'static str> {
        match self {
            Cmd::Migrate => Some("migrate"),
            Cmd::Check(CheckCmd::Record { .. }) => Some("check record"),
            Cmd::Check(CheckCmd::Run { .. }) => Some("check run"),
            Cmd::Check(CheckCmd::Waive { .. }) => Some("check waive"),
            Cmd::Check(CheckCmd::Overturn { .. }) => Some("check overturn"),
            Cmd::Check(CheckCmd::List { .. } | CheckCmd::Prune) => None,
            Cmd::Verify { .. } => Some("verify"),
            Cmd::Explain { .. } => Some("explain"),
            Cmd::Pr(PrCmd::Open { .. }) => Some("pr open"),
            Cmd::Merge { .. } => Some("merge"),
            Cmd::Approve { .. } => Some("approve"),
            Cmd::Reviews(ReviewsCmd::Record { .. }) => Some("reviews record"),
            Cmd::Review(ReviewCmd::Pr { .. }) => Some("review pr"),
            Cmd::Review(ReviewCmd::Eval { .. }) => None,
            Cmd::Work(WorkCmd::Create { .. }) => Some("work create"),
            Cmd::Work(WorkCmd::Claim { .. }) => Some("work claim"),
            Cmd::Work(WorkCmd::Heartbeat { .. }) => Some("work heartbeat"),
            Cmd::Work(WorkCmd::Update { .. }) => Some("work update"),
            Cmd::Work(WorkCmd::Cancel { .. }) => Some("work cancel"),
            Cmd::Work(WorkCmd::Handoff { .. }) => Some("work handoff"),
            Cmd::Work(WorkCmd::Words { .. }) => Some("work words"),
            Cmd::Work(WorkCmd::Ready { .. }) => Some("work ready"),
            Cmd::Work(WorkCmd::Merged { .. }) => Some("work merged"),
            Cmd::Work(WorkCmd::SweepMerged { .. }) => Some("work sweep-merged"),
            Cmd::Work(WorkCmd::GoOn { .. }) => Some("work go-on"),
            Cmd::Work(WorkCmd::Rate { .. }) => Some("work rate"),
            Cmd::Work(
                WorkCmd::Get { .. }
                | WorkCmd::List { .. }
                | WorkCmd::Handoffs { .. }
                | WorkCmd::Events { .. }
                | WorkCmd::Board { .. },
            ) => None,
            Cmd::Queue { cmd, .. } => match cmd {
                QueueCmd::Add { .. } => Some("queue add"),
                QueueCmd::Direct { .. } => Some("queue direct"),
                QueueCmd::FullSend { .. } => Some("queue full-send"),
                QueueCmd::Move { .. } => Some("queue move"),
                QueueCmd::Remove { .. } => Some("queue remove"),
                QueueCmd::Limit { .. } => Some("queue limit"),
                QueueCmd::Level { .. } => Some("queue level"),
                QueueCmd::Pause { .. } => Some("queue pause"),
                QueueCmd::Resume { .. } => Some("queue resume"),
                QueueCmd::Run { .. } => Some("queue run"),
                QueueCmd::List { .. } | QueueCmd::Next => None,
            },
            Cmd::Bots { cmd, .. } => match cmd {
                BotsCmd::Run(_) => Some("bots run"),
                BotsCmd::Pause(_) => Some("bots pause"),
                BotsCmd::Resume(_) => Some("bots resume"),
                BotsCmd::List { .. } => None,
            },
            Cmd::Spec(SpecCmd::Create { .. }) => Some("spec create"),
            Cmd::Spec(SpecCmd::Update { .. }) => Some("spec update"),
            Cmd::Spec(SpecCmd::Approve { .. }) => Some("spec approve"),
            Cmd::Spec(SpecCmd::Decide { .. }) => Some("spec decide"),
            Cmd::Spec(SpecCmd::Get { .. } | SpecCmd::List) => None,
            Cmd::Usage(UsageCmd::Report { .. }) => Some("usage report"),
            Cmd::Attention(AttentionCmd::Record { .. }) => Some("attention record"),
            Cmd::Ask(_) => Some("ask"),
            Cmd::Answer { .. } => Some("answer"),
            Cmd::Orchestrate { .. } => Some("orchestrate"),
            Cmd::WakeOrchestrator { .. } => Some("wake-orchestrator"),
            Cmd::Decide { .. } => Some("decide"),
            Cmd::Overrule { .. } => Some("overrule"),
            Cmd::Summarize { .. } => Some("summarize"),
            Cmd::Draft { .. } => Some("draft"),
            Cmd::Inbox { .. } | Cmd::Brief { .. } | Cmd::Issues { .. } => None,
            Cmd::Stats {
                scan_reverts: true, ..
            } => Some("stats --scan-reverts"),
            Cmd::Finding(FindingCmd::Dispute(_)) => Some("finding dispute"),
            Cmd::Finding(FindingCmd::Waive(_)) => Some("finding waive"),
            Cmd::Finding(FindingCmd::Answer(_)) => Some("finding answer"),
            Cmd::Finding(FindingCmd::Label(_)) => Some("finding label"),
            Cmd::Finding(FindingCmd::Overturn(_)) => Some("finding overturn"),
            Cmd::Finding(FindingCmd::List { .. }) => None,
            Cmd::Evidence(EvidenceCmd::Show { .. }) => None,
            Cmd::Hook {
                event: HookEvent::StopFailure,
            } => Some("hook stop-failure"),
            Cmd::Hook { .. }
            | Cmd::Stats { .. }
            | Cmd::Report { .. }
            | Cmd::Lanes { .. }
            | Cmd::Plans { .. }
            | Cmd::Lane { .. }
            | Cmd::RereadMachines { .. }
            | Cmd::Pipeline(_)
            | Cmd::Doctor
            | Cmd::Slot(_)
            | Cmd::Install
            | Cmd::Uninstall
            | Cmd::Suite(SuiteCmd::Wanted { .. })
            | Cmd::Timer(TimerCmd::Check) => None,
            Cmd::Suite(_) => Some("suite"),
            Cmd::Timer(TimerCmd::Install) => Some("timer install"),
            Cmd::Timer(TimerCmd::Remove) => Some("timer remove"),
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum SuiteCmd {
    /// The suites ready lanes wait for a machine that runs this system to run
    Wanted {
        #[arg(long)]
        system: String,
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

fn question_id(text: &str) -> Result<(Option<String>, i64), String> {
    let (machine, id) = match text.split_once(':') {
        Some((machine, id)) => (Some(machine.to_string()), id),
        None => (None, text),
    };
    let id = id.parse().map_err(|_| "it is <id> or <machine>:<id>")?;
    Ok((machine, id))
}

fn gone_on(_: &str) -> Result<Infallible, String> {
    Err("it is `chaperone queue level auto <its checkout>` now, its cap `--ready <PRS>`".into())
}

/// Who the caller acts as, where the lane's risk tier limits the orchestrator.
#[derive(Args, Debug, Clone)]
pub struct ByArgs {
    /// Who you act as (default: owner). --agent orchestrator is always the
    /// orchestrator, who above the base profile's `[risk] orchestrator` tier
    /// (low without one) may only merge a commit the owner approved, or with full
    /// send on merge the lane and waive its size and rechecks
    #[arg(long, value_parser = PossibleValuesParser::new(ATTENTION_BY))]
    by: Option<String>,
}

impl ByArgs {
    pub fn resolve(&self) -> Option<&str> {
        said::by(self.by.as_deref())
    }
}

/// Who is acting. Every write needs the (agent, session) pair; the ledger
/// refuses one without it.
#[derive(Args, Debug, Clone, Default)]
pub struct ActorArgs {
    /// Your agent name, [a-z0-9._-]{1,40} (default: $DAISY_AGENT)
    #[arg(long, alias = "actor-agent", global = true, hide = true)]
    pub agent: Option<String>,
    /// Your session id, [A-Za-z0-9._:-]{1,120} (default: $DAISY_SESSION)
    #[arg(long, global = true, hide = true)]
    pub session: Option<String>,
}

impl ActorArgs {
    pub fn resolve(&self) -> Actor {
        if let Some(owner) = said::owner() {
            return owner;
        }
        let pick = |flag: &Option<String>, var: &str| {
            flag.clone()
                .or_else(|| std::env::var(var).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        Actor {
            agent: pick(&self.agent, "DAISY_AGENT"),
            session: pick(&self.session, "DAISY_SESSION"),
        }
    }
}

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
    /// starts, with its agent and session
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
    /// known), and prompt it. The owner's: an agent's session needs --said or --asked
    GoOn {
        id: i64,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// The owner's rating of a merged item; the newest stands. Refused
    /// without --said or --asked from any session or agent that has held it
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
    /// back to its handoffs. Refused without --said or --asked from any session that has held it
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
    /// (null without one)
    Get { id: i64 },
    /// Every open item with its newest handoff and whether it is ready: the
    /// owner's override, else status review and a ready handoff. Every item
    /// is under `other`; specs are not grouped yet
    #[command(hide = true)]
    Board {
        /// Only items in this repo (owner/name, any case)
        #[arg(long)]
        repo: Option<String>,
    },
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
    /// Without --slice or --key it is spec-wide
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

/// Run, record, waive and list a lane's checks
///
/// Check results a fresh session records for a lane: plan check, merge
/// verdict and smoke; and the checks the binary runs itself
#[derive(Subcommand, Debug)]
pub enum CheckCmd {
    /// Record one check result on a work item. Refused from any session
    /// that has held it, except a lane's own smoke claim: pass your own
    /// --session. The same result again replays and writes nothing
    Record {
        #[arg(long)]
        work: i64,
        #[arg(long, value_parser = PossibleValuesParser::new(CHECKS.iter().map(|(c, _)| *c)))]
        check: String,
        /// The commit checked, 7 to 40 lowercase hex digits
        #[arg(long)]
        head: String,
        #[arg(long, value_parser = PossibleValuesParser::new(["ran", "skipped"]))]
        outcome: String,
        /// Why it was skipped; required with skipped, from the check's list
        #[arg(long)]
        reason: Option<String>,
        /// merge_verdict only, required there
        #[arg(long, value_parser = PossibleValuesParser::new(["yes", "no"]))]
        decision: Option<String>,
        /// Findings raised; a plan_check that ran only, required there
        #[arg(long)]
        findings: Option<u64>,
        /// smoke only: a text file the smoke wrote or showed, inside the
        /// lane's worktree (a relative path is read from its root), not under
        /// .git or .chaperone, at most 1 MiB; repeat for up to 12
        #[arg(long)]
        evidence: Vec<PathBuf>,
        /// smoke that ran only: a script, by the --evidence file rules, that
        /// the CLI runs with bash in the worktree's root; the claim keeps
        /// the script, its output and exit code as its evidence file.
        /// Required for a smoke that ran on a claimed lane
        #[arg(long, conflicts_with = "evidence")]
        run: Option<PathBuf>,
        /// A smoke skipped for small_change only, required there: why the last
        /// passing smoke still shows the change, one line of at most 500 characters
        #[arg(long)]
        note: Option<String>,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Run one check on the lane's commit in its worktree and record the
    /// result as the harness's. One run per lane at a time: a second is a
    /// conflict (exit 4). A check that fails is recorded and runs again next
    /// time (but for fits); one that is refused or cannot start records nothing. A pass on
    /// the same commit replays
    Run {
        kind: RunKind,
        #[arg(long)]
        work: i64,
        /// The plan file, for plan only: regular UTF-8 text of at most 64 KiB
        #[arg(long)]
        file: Option<PathBuf>,
        /// For fits only: run a pair that failed again, as after a full disk or a missing tool
        #[arg(long)]
        again: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Waive a limit for a lane that cannot stay in it, as on lean6 and lean7 the
    /// size cap of one whose change only makes sense whole. There the lane writes its own
    /// size reason (no --lines), which the owner can overturn. rounds, review,
    /// second-review, and --lines, are the owner's. The orchestrator may waive recheck once a lane, and accept
    /// (--lines) a size the lane gave its reason for, at any risk tier; with full send on, any of both
    Waive {
        kind: WaiveKind,
        #[arg(long)]
        work: i64,
        /// For size only: the lane's raised `code_lines` limit, the owner's;
        /// the lane's own size reason has none
        #[arg(long)]
        lines: Option<i64>,
        /// For rounds only, and required there: the lane's raised `review_rounds` limit
        #[arg(long)]
        rounds: Option<i64>,
        /// Why; one line, kept on the event and redacted at write
        #[arg(long)]
        reason: String,
        #[command(flatten)]
        by: ByArgs,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Overturn a lane's size reason: the lane may not write one again. The
    /// owner's: refused without --said or --asked from any session that has held the lane
    #[command(hide = true)]
    Overturn {
        kind: OverturnKind,
        #[arg(long)]
        work: i64,
        /// Why; one line, kept on the event and redacted at write
        #[arg(long)]
        reason: String,
        #[command(flatten)]
        by: ByArgs,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Every check recorded on a lane, waivers, smokes and verdicts included,
    /// oldest first, each with its commit, time and who recorded it; findings
    /// is a count. `outcome` `ran` is no pass: a harness run's is in `result`,
    /// a smoke script's in `exit`
    List {
        #[arg(long)]
        work: i64,
    },
    /// Remove the build directories and checkouts beside the ledger of lanes
    /// that are done, cancelled, merged or not in the ledger, as every `check run`
    /// and `verify` does first; a lane whose run is in progress is skipped.
    /// Writes nothing to the ledger
    #[command(hide = true)]
    Prune,
}

/// The checks the owner may waive
#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum WaiveKind {
    /// The `code_lines` cap, raised to --lines for this lane alone; on lean6 and lean7 only, as
    /// size blocks nothing on a later pipeline
    Size,
    /// The `review_rounds` cap on fresh reviews, raised to --rounds for this lane alone
    Rounds,
    /// The `review_attempts` cap on the commit the lane is on: its reviews count from here
    Review,
    /// One more recheck of a fix, once the lane's are used and a finding still blocks: on its
    /// next commit, of the open findings alone (the orchestrator's once, and each with full send on, else the owner's)
    Recheck,
    /// The answer of a second model on a high-risk change, when none gave one: it goes on
    /// without, until its next whole review. An agent needs the owner's words (--said, --asked)
    SecondReview,
}

/// The waivers the owner may overturn
#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum OverturnKind {
    /// The size waiver or reason
    Size,
}

/// The checks `check run` does itself
#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum RunKind {
    /// Files and lines the commit changes against the merge base
    Diff,
    /// The base branch profile's `[tests]` commands, in a fresh checkout of
    /// the commit the harness makes and removes each run; the checkout
    /// must stay at the commit and clean
    Tests,
    /// One fresh session on the commit's diff in that checkout, which also
    /// decides whether it should merge, beside one for each review the base
    /// profile requires; after a fix, a session that rechecks what was open
    Review,
    /// One more fresh session on a high-risk commit, which `queue run` starts once the lane is
    /// ready; after that only on what changed since, and on its own findings still open
    HighRiskReview,
    /// The decision of the commit's complete review, written as its verdict;
    /// it starts no session
    Verdict,
    /// Stores the plan in --file and its cases, before any code: a commit
    /// that changes a code file is refused; the same plan again is stored again
    Plan,
    /// The base branch profile's `[smoke]` commands, run as `tests` runs
    /// its but in no slot (a heavy one is written as `chaperone slot run -- ...`);
    /// no `[smoke]` table is refused, never a pass
    Smoke,
    /// The base branch profile's `[fits]` commands, run as `tests` runs its but on the merge of
    /// the commit and the base as GitHub has it now. A pass, a failure and a conflict each stand
    /// for those two commits and replay (a failure until --again; one whose command was killed
    /// or timed out runs again by itself); no `[fits]` table is refused, never a pass
    Fits,
}

/// The harness review itself, outside any lane
#[derive(Subcommand, Debug)]
pub enum ReviewCmd {
    /// Run a pipeline's review on each entry
    /// of a set of past changes, in a fresh checkout of its head, and print
    /// per entry and run hit, miss, false_alarm, clean, skipped (not on
    /// this machine) or error (a session did not run), each entry's k of N
    /// runs, totals, the score and its mean per run. Never opens the ledger
    Eval {
        /// The set: TOML `[[entry]]` tables of name, repo, base, head, goal
        /// and, for a change with a bug the review must find, `bug = {paths,
        /// words, what}`; `known`, a list of the same, matches real leftovers
        /// that are not scored
        #[arg(long, default_value = "evals/review.toml")]
        set: PathBuf,
        /// The directory of the local clones: repo `owner/name` is read
        /// from <repos>/<name>
        #[arg(long)]
        repos: PathBuf,
        /// Only the entry with this name
        #[arg(long)]
        only: Option<String>,
        /// Review each entry this many times
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
        runs: u16,
        /// Also the extra reviewers the entry's repo or this machine lists:
        /// `with_extra` has the score with what they find that is confirmed,
        /// and each one's findings, time and tokens
        #[arg(long)]
        extra: bool,
        /// The pipeline whose review runs, by id; the one a claim stamps when
        /// absent
        #[arg(long)]
        pipeline: Option<String>,
    },
    /// Run the current pipeline's review on a pull request's head, open or
    /// merged, with no lane: in a clone of its repo, in the same read-only
    /// checkout a lane's review gets. Prints the decision and every finding
    /// in full. Posts nothing; records only the tokens its sessions used
    Pr {
        /// owner/repo#N
        pr: String,
        /// The review as the usual envelope, not text
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
}

/// Record daisy's review of a lane
///
/// Daisy's review jobs, as recorded in the ledger. The worker stays in
/// daisy; lanes keep `daisy-cli reviews local` and `daisy-cli reviews get --wait`
#[derive(Subcommand, Debug)]
pub enum ReviewsCmd {
    /// Read a daisy review job with `daisy-cli reviews get` and record it on
    /// a work item: requested while it runs, finished (with its findings)
    /// once done. Recording the same state again writes nothing. With
    /// --none, record why the lane's head has no daisy PR review instead
    Record {
        #[arg(long)]
        work: i64,
        /// The daisy review job id
        #[arg(long, required_unless_present = "none", conflicts_with = "none")]
        job: Option<i64>,
        /// Why there is no review (daisy not running, the review failed, it
        /// did not finish in the time stated); one line
        #[arg(long, value_name = "WHY")]
        none: Option<String>,
        #[command(flatten)]
        actor: ActorArgs,
    },
}

/// Token usage per provider message, read from a lane's transcripts
#[derive(Subcommand, Debug)]
pub enum UsageCmd {
    /// Read the transcripts that started in the work item's worktree and
    /// record one usage event per message it does not have yet. Counts and
    /// ids only. Reporting again writes nothing new
    Report {
        #[arg(long)]
        work: i64,
        /// Claude Code's config dir (default: $CLAUDE_CONFIG_DIR, else
        /// ~/.claude, when it exists)
        #[arg(long)]
        claude_dir: Option<PathBuf>,
        /// Codex's home (default: $CODEX_HOME, else ~/.codex, when it
        /// exists)
        #[arg(long)]
        codex_dir: Option<PathBuf>,
        #[command(flatten)]
        actor: ActorArgs,
    },
}

/// List, dispute, label, answer or waive a lane's findings
///
/// A lane's review findings: list them, the lane labels or disputes one,
/// the owner waives one
#[derive(Subcommand, Debug)]
pub enum FindingCmd {
    /// Every finding of the lane's complete harness reviews, of any commit,
    /// of its newest daisy PR review and of an old lane's newest plan
    /// check, oldest first, with the reason
    /// of each one's newest move; blocks is true for those the no_blocking_findings
    /// gate counts
    List {
        #[arg(long)]
        work: i64,
    },
    /// Say an open finding of a daisy review is wrong, citing the file:line,
    /// repo rule or task text that answers it. Only from a session that has
    /// held the lane; a harness review's finding is fixed, or proven wrong
    /// with `label`
    Dispute(FindingArgs),
    /// Stop an open, verified or disputed finding blocking: the owner's, the
    /// orchestrator's or, but for a review's risk from lean7 on, a session's
    /// with no event on the lane (--kind), never the lane's. Never waive a finding where a gate fails open on a path a lane can reach:
    /// fix it or ask the owner
    Waive(WaiveArgs),
    /// Answer an open question finding, as anyone may
    Answer(FindingArgs),
    /// Give an open review finding that does not block its outcome: left
    /// unfixed, or fixed in a commit; or say with `wrong` that a risk does not
    /// hold: it blocks until a recheck rules on the proof in --reason. Only from a session that has held the
    /// lane; it keeps the finding's status, and `pr open` lists the outcome
    Label(LabelArgs),
    /// Make a refuted or waived finding block again, as verified. Refused
    /// without --said or --asked from any session that has held the lane: the owner's
    Overturn(FindingArgs),
}

/// One finding, addressed as the ledger does, and why
#[derive(Args, Debug)]
pub struct FindingArgs {
    /// The event id of the check.finished that raised it (`work events`)
    pub event: i64,
    /// The finding's key in that check (its id in `daisy-cli reviews get`)
    pub key: String,
    /// Why; kept on the event and redacted at write
    #[arg(long)]
    pub reason: String,
    /// Run the real write and roll it back; meta.dry_run is true
    #[arg(long, hide = true)]
    pub dry_run: bool,
    #[command(flatten)]
    pub actor: ActorArgs,
}

/// A waiver: the finding, its kind and what backs it
#[derive(Args, Debug)]
pub struct WaiveArgs {
    #[command(flatten)]
    pub finding: FindingArgs,
    /// fixed and disproved need --ref. scope, deferred and accepted are
    /// countersigned: written by a fresh session, one with no event on the
    /// lane but its own such waivers, or the orchestrator while full send is on
    #[arg(long, value_parser = PossibleValuesParser::new(WAIVER_KINDS))]
    pub kind: String,
    /// The commit and test, the file:line, the owner text or the follow-up
    /// issue; one line of at most 500 characters
    #[arg(long = "ref", value_name = "REF")]
    pub reference: Option<String>,
    /// Who you act as. A review's risk from lean7 on needs `owner` or
    /// `orchestrator` here; on a high-risk lane any session but the lane's own
    /// needs `owner`, as an `owner:` finding does on any lane, and --agent orchestrator is refused with it too,
    /// but on a `cut:` finding of a lane that gave its own size reason, or with full send on
    #[arg(long, value_parser = PossibleValuesParser::new(ATTENTION_BY))]
    pub by: Option<String>,
}

/// A label: the finding, its outcome and why
#[derive(Args, Debug)]
pub struct LabelArgs {
    #[command(flatten)]
    pub finding: FindingArgs,
    /// wrong: it does not hold; intentional: real, left as it is on purpose;
    /// did_not_matter: real, not worth a change; fixed: fixed in the lane,
    /// in --commit on a harness review's
    #[arg(long, value_parser = PossibleValuesParser::new(LANE_OUTCOMES.iter().chain(&["fixed"])))]
    pub outcome: String,
    /// The commit that fixed it, on the lane's branch (an ancestor of its
    /// head), 7 to 40 lowercase hex digits; only with fixed
    #[arg(long)]
    pub commit: Option<String>,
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
        /// asked, and what goes wrong without it. The merge page and the review start with it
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

/// Your scheduled bots on every machine, and what came of their runs
#[derive(Subcommand, Debug)]
pub enum BotsCmd {
    /// Each bot: what it runs now, its next run, its tokens today, whether it is paused or
    /// stopped by its limit, and its last runs, newest first, each with what the issue or PR it
    /// opened `became` (null: not known). The other machines' as `inbox` shows them; one that
    /// was not read is named in meta.source_freshness. Read-only
    List {
        /// Wait for a new reading of the other machines, 20 s at most for each kind of row
        #[arg(long)]
        live: bool,
    },
    /// Start a bot now. The owner's: an agent's session needs --said or --asked
    Run(BotArgs),
    /// Start a bot no more until `bots resume`. The owner's: an agent's session needs --said or --asked
    Pause(BotArgs),
    /// Undo `bots pause`. The owner's: an agent's session needs --said or --asked
    Resume(BotArgs),
}

#[derive(Args, Debug)]
pub struct BotArgs {
    /// The bot's id, as `bots list` shows it
    pub id: String,
    #[command(flatten)]
    pub actor: ActorArgs,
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

#[derive(Args, Debug)]
#[command(group(clap::ArgGroup::new("on").required(true)))]
pub struct AskArgs {
    #[arg(long, group = "on")]
    pub work: Option<i64>,
    /// A planned issue in the queue, before it has a lane: the question is on
    /// the work item its lane will claim, made here when there is none
    #[arg(long, group = "on")]
    pub key: Option<String>,
    /// Who it goes to. One with a command or --reason question.one_way is always the owner's. A
    /// lane's question.product or question.scope, and any with full send on, is the orchestrator's
    /// while one not paused is on
    #[arg(long, value_parser = PossibleValuesParser::new(ATTENTION_BY))]
    pub to: String,
    /// R12's reason id
    #[arg(long, value_parser = PossibleValuesParser::new(QUESTION_REASONS))]
    pub reason: String,
    /// The question, readable with no other context
    pub question: String,
    /// The answer you recommend, and why
    #[arg(long)]
    pub recommend: String,
    /// One possible answer (repeat the flag for more): give them where there
    /// are any to choose from
    #[arg(long)]
    pub option: Vec<String>,
    /// The part of the done-when that waits on the answer
    #[arg(long)]
    pub blocks: String,
    /// Where to read more: a URL or a file:line
    #[arg(long)]
    pub link: Option<String>,
    /// The command of the owner's that their yes lets this session run, as it will run it, with
    /// `--asked <event_id>` then added. They see what it does
    #[arg(last = true, value_name = "COMMAND")]
    pub command: Vec<String>,
    #[command(flatten)]
    pub actor: ActorArgs,
}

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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Command;
    use clap::error::ErrorKind;

    fn leaves(c: &Command, path: &str, out: &mut Vec<String>) {
        for s in c.get_subcommands() {
            let p = format!("{path} {}", s.get_name()).trim_start().to_string();
            if s.has_subcommands() {
                leaves(s, &p, out);
            } else {
                out.push(p);
            }
        }
    }

    fn lacking(doc: &str) -> Vec<&str> {
        let spans = doc.split('`').skip(1).step_by(2);
        let calls = spans.filter_map(|s| s.trim_start().strip_prefix("chaperone "));
        calls
            .filter(|call| {
                let argv = std::iter::once("chaperone").chain(call.split_whitespace());
                super::command().try_get_matches_from(argv).is_err_and(|e| {
                    matches!(
                        e.kind(),
                        ErrorKind::InvalidSubcommand | ErrorKind::UnknownArgument
                    )
                })
            })
            .collect()
    }

    fn owners_without_words(c: &Command, path: &str, out: &mut Vec<String>) {
        let about = c.get_about().map(|a| a.to_string());
        let args = c.get_arguments().filter_map(|a| a.get_help());
        let texts = about.into_iter().chain(args.map(|h| h.to_string()));
        let owners = texts.into_iter().any(|t| t.contains("The owner's"));
        if owners && c.get_arguments().all(|a| a.get_id() != "said") {
            out.push(path.to_string());
        }
        for s in c.get_subcommands() {
            owners_without_words(s, &format!("{path} {}", s.get_name()), out);
        }
    }

    #[test]
    fn a_command_whose_help_calls_it_the_owners_takes_their_words() {
        let mut out = Vec::new();
        owners_without_words(&super::command(), "", &mut out);
        assert!(out.is_empty(), "add to said::OWNERS: {out:?}");
    }

    #[test]
    fn cli_contract_has_one_paragraph_per_command() {
        let docs = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs"));
        let groups = std::fs::read_dir(docs.join("cli-contract")).unwrap();
        let mut text = String::new();
        for file in groups {
            text += &std::fs::read_to_string(file.unwrap().path()).unwrap();
            text += "\n";
        }
        let entry = |p: &str| Some(p.trim_start().strip_prefix('`')?.split_once("`:")?.0.into());
        let names: Vec<String> = text.split("\n\n").filter_map(entry).collect();
        let mut ours = Vec::new();
        leaves(&super::command(), "", &mut ours);
        let count = |all: &[String], c: &String| all.iter().filter(|a| *a == c).count();
        let off = |c: &String| count(&names, c) != 1 || count(&ours, c) != 1;
        let off: Vec<_> = names.iter().chain(&ours).filter(|c| off(c)).collect();
        assert!(off.is_empty(), "no command, or not one paragraph: {off:?}");

        text += &std::fs::read_to_string(docs.join("cli-contract.md")).unwrap();
        assert_eq!(lacking(&text), [""; 0], "the binary lacks these");
        let sample = "`chaperone jobs get 1` and `chaperone work get --nope`";
        assert_eq!(lacking(sample), ["jobs get 1", "work get --nope"]);
    }
}
