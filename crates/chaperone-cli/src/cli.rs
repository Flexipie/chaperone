//! The clap surface, daisy-cli's argv. Nothing here touches the ledger.

mod attention;
mod bots;
mod check;
mod decision;
mod evidence;
mod finding;
mod pipeline;
mod pr;
mod queue;
mod review;
mod reviews;
mod slot;
mod spec;
mod suite;
mod timer;
mod work;

use std::path::PathBuf;

use chaperone_core::checks::{ATTENTION_BY, QUESTION_REASONS};
use chaperone_core::cursor::DEFAULT_LIMIT;
use chaperone_core::ledger::Actor;
use chaperone_core::steps::STEP_OUTCOMES;
use chaperone_core::work::pr_ref_ok;
use clap::builder::PossibleValuesParser;
use clap::{Arg, Args, Command, CommandFactory, Parser, Subcommand, ValueEnum};

use crate::said;
pub use attention::AttentionCmd;
pub use bots::{BotArgs, BotsCmd};
pub use check::{CheckCmd, OverturnKind, RunKind, WaiveKind};
pub use decision::DecisionCmd;
pub use evidence::EvidenceCmd;
pub use finding::{FindingCmd, LabelArgs};
pub use pipeline::PipelineCmd;
pub use pr::PrCmd;
pub use queue::QueueCmd;
pub use review::ReviewCmd;
pub use reviews::ReviewsCmd;
pub use slot::SlotCmd;
pub use spec::SpecCmd;
pub use suite::SuiteCmd;
pub use timer::TimerCmd;
pub use work::WorkCmd;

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
        "" => c.arg(Arg::new("said").long("said").value_name("WORDS").help(
            "The owner's words, as they typed them in this agent session's chat: the command \
                 then runs as the owner. A yes they gave in another chat, the UI or a terminal, on \
                 any of their machines, needs no flag: run the command as it is",
        )),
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
    /// The bots Chaperone ships and what became of their runs
    ///
    /// The bots Chaperone ships, on every machine, and what became of their runs. A run is an
    /// ordinary lane whose task Chaperone wrote (docs/bots.md)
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
    /// Close a question you asked that settled itself
    ///
    /// For the session that asked it, or the one its lane or repo has now. The lane goes on. It is no
    /// yes: what the question asked for still needs one. The owner sees the question with your reason,
    /// and can still answer it; until then a one-way one keeps the merge theirs. A question that
    /// decides a plan cannot be closed
    Close {
        /// The question's id
        id: i64,
        /// What settled it: one line, at most 500 characters
        #[arg(long)]
        why: String,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Record that the owner took back their yes to a command
    ///
    /// No yes they gave to it before now counts, nor an approval of that merge. It lets nothing run,
    /// so any agent may record it
    Withdraw {
        /// What they said: one line, at most 500 characters
        #[arg(long)]
        why: String,
        /// The command, as it would run
        #[arg(last = true, required = true, value_name = "COMMAND")]
        command: Vec<String>,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// What needs you, across repos and machines
    ///
    /// What needs you, across repos, one line each, under an open question and a PR ready to
    /// merge an indented line for each of where, why, what was checked, what a yes does and the
    /// advice: open questions, answers
    /// their lane has not read yet, lanes ready to merge, lanes blocked or
    /// stopped, what `queue run` does not start until you act and orchestrators
    /// nothing wakes, then the newest choices orchestrators made for you
    /// (`overrule`) and a line per repo: whether it is looked after. A lane
    /// whose PR is in GitHub's merge queue says its position, one thrown out of
    /// it the reason. From this machine's ledger and that of each other machine in machines.toml, over
    /// ssh: its rows as last read, with their age, while a new reading for the
    /// next call is taken in the background, which also stores the yeses they have for this one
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
    ///
    /// `card`, on each row of a lane here and in `lanes`, and in `lane --format json`: `{problem, goal,
    /// solution, effects, steps, from, captures}`, as `work words --help` has them, a part nobody wrote
    /// as `not known: <why>`. Until the lane says its problem and goal they are the words of its issue
    /// or plan, cut, or why it was queued: `from` has who says each, `lane`, `issue`, `plan` or
    /// `queue`. `captures`: null, or `at` and `shows` (the lane's commits they were stored on and are
    /// of), `commit` and `branch` (what holds the files), `files` [{`path`, `url`, `kind`, `side`,
    /// `label`, `moves`}] and a `reason` why there are none of `at`, `out_of_date`, and `gone`: whether
    /// the branch lost them, null but in `lane --merge --format json`, which asks GitHub. `now` is what
    /// the lane does, in one line. A row of an older chaperone has `older`, which says so, and
    /// `no_card` where a PR to merge has none
    ///
    /// A question has `why_asked` and, for each of its `options`, `outcomes` `{option, leads_to,
    /// advised}` (`advised` null: the asker marked none). A lane's open questions are its `asks` in
    /// `lanes` and `lane`
    ///
    /// A step by hand after a merge (`steps` of the card the PR merged with) is a row of the group
    /// `step` until `chaperone step` says it is done or not needed: `pr`, `merged_at`, `step`,
    /// `deadline` (null: none), `close_with` (that command) and `state`, `overdue`, `due soon`
    /// (3 days or less) or `to do`. The nearest deadline is first. Chaperone never runs a step
    ///
    /// A high-risk PR the orchestrator merged under the repo's standing approval is a row of the
    /// group `merged` for 14 days: `pr`, `merged_at`, `changes`, `reason` (why it was made) and
    /// `undo` (how to revert it, which chaperone never does)
    Inbox {
        /// The rows as the usual envelope, not lines
        #[arg(long)]
        json: bool,
        /// Wait for a new reading of the other machines, 20 s at most
        #[arg(long)]
        live: bool,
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
    /// What two machines say to each other about a yes of the owner's
    #[command(subcommand, hide = true)]
    Yes(YesCmd),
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
        /// An orchestrator's own answer needs this or --changes-nothing: the reason for a choice
        /// that changes what gets built. The PR's card, `brief` and `inbox` show it, and
        /// `overrule` changes it
        #[arg(long, value_name = "REASON")]
        why: Option<String>,
        /// The answer changes nothing that gets built, so it is on no card. Not sure: --why
        #[arg(long, conflicts_with = "why")]
        changes_nothing: bool,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Say that a step after a merge is done or not needed
    ///
    /// Say that a step by hand after a merge is done or not needed: until then `inbox` shows it.
    /// Once: the other answer is a conflict that shows the first. Chaperone never runs a step.
    /// The owner's: an agent's session needs their yes, and what they said is kept
    Step {
        #[arg(value_parser = PossibleValuesParser::new(STEP_OUTCOMES))]
        outcome: String,
        /// The merged PR, as `inbox` shows it: owner/repo#N, or
        /// `<machine>:owner/repo#N` for one merged on another machine
        #[arg(value_parser = step_pr)]
        pr: (Option<String>, String),
        /// The step itself, in the words `inbox` shows
        step: String,
        #[command(flatten)]
        actor: ActorArgs,
    },
    #[command(subcommand)]
    Decision(DecisionCmd),
    /// The one page of a repo an orchestrator starts from
    ///
    /// The one page an orchestrator starts from, of one repo: what waits for
    /// its judgement (each with the id `decide` takes), the owner's open
    /// questions, the lanes, which of them change the same files (by their
    /// newest diff check), the queue, the other machines' lanes and queues
    /// as last read, the limits, what the owner decided (`decision list`),
    /// what was chosen for the owner and the newest decisions. At most 20 lines each, and how many more. First what the session before this one wrote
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
        /// Tell the lane this first, once: one line. The PR's card shows it with --why, and the
        /// owner can overrule it
        #[arg(long)]
        tell: Option<String>,
        /// What --tell says changes nothing that gets built, so it is on no card. Not sure: leave
        /// it out
        #[arg(long, requires = "tell")]
        changes_nothing: bool,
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
    /// session needs their yes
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
        /// Instead, per repo and in total, the PRs merged on each of the last 14
        /// local days, today beside yesterday until the same hour, and the last 7
        /// days beside the 7 before: how many, how many without the owner stepping
        /// in, the median hours from claim to merge and the mean of new tokens
        /// (not from the cache) a PR, each with its lanes; `prs` says by what the
        /// owner stepped in. Over every machine in machines.toml, of another one as
        /// last read: `meta.source_freshness` has the age and why one was not read
        #[arg(long, group = "cohort", conflicts_with = "scan_reverts")]
        daily: bool,
        /// This machine's merged PRs alone, for another machine's `--daily`
        #[arg(long, hide = true, requires = "daily")]
        rows: bool,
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
    /// reason, and runs again after the review; lean9 has no such step). Then `check run` diff, smoke (where the base profile declares `[smoke]`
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
    /// Refused without their yes from any lane's session and any session or agent that has
    /// held the lane, with either until CI has passed; and always on
    /// a person's unresolved thread and on an unread required review; `warnings`
    /// name other open PRs on the same files and the deploy order
    ///
    /// The table `[standing_merge]` of the base profile is the repo's standing approval: an orchestrator
    /// merges a high-risk PR without the owner's yes. Its `one_way` has path globs that stay the
    /// owner's, beside migrations, workflows, `.chaperone/` and the rule's own code; each is high risk. It needs every
    /// gate passed, a yes, every suite passed on a machine that has what it needs, the high-risk review clean on this
    /// commit read against the default branch as all the lane's checks and still the PR's base, `no` from it on each kind of step no revert undoes, no blocker or risk waived, no
    /// question or overrule open, and no step before the merge on the card. The refusal names the
    /// first that fails. It lifts no waiver, and does nothing where `[risk] orchestrator` is `none`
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
    /// owner: the repo's orchestrator then merges that commit above its risk
    /// tier too, once every check passed. From a terminal outside any agent's
    /// session, or on their yes from one. A later commit needs its own
    /// approval, unless it only merges the base, at no higher risk. An overrule ends it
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
    /// tools its base profile's `[tests]` and `[smoke]` start. Also each open
    /// session whose hooks are older than the installed plugin's.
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

#[derive(Subcommand, Debug)]
pub enum YesCmd {
    /// What the command is about here, and the yeses there are to it
    Name {
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Store the yes on stdin, checked against what the command is about now
    Take {
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// The yeses kept here for a machine this one cannot call, after the one with this id, and those
    /// given here to what its open questions, on stdin, are about
    Kept { machine: String, after: i64 },
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum HookEvent {
    /// The lane's state, gates not passing yet and commands, as context
    SessionStart,
    /// Deny `gh pr merge`, and `chaperone work ready --yes` without their yes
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
            Cmd::Work(WorkCmd::Captures { .. }) => Some("work captures"),
            Cmd::Work(WorkCmd::Ready { .. }) => Some("work ready"),
            Cmd::Work(WorkCmd::Merged { .. }) => Some("work merged"),
            Cmd::Work(WorkCmd::SweepMerged { .. }) => Some("work sweep-merged"),
            Cmd::Work(WorkCmd::GoOn { .. }) => Some("work go-on"),
            Cmd::Work(WorkCmd::Rate { .. }) => Some("work rate"),
            Cmd::Work(
                WorkCmd::Get { .. }
                | WorkCmd::List { .. }
                | WorkCmd::Handoffs { .. }
                | WorkCmd::Events { .. },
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
                BotsCmd::Run { .. } => Some("bots run"),
                BotsCmd::Pause(_) => Some("bots pause"),
                BotsCmd::Resume(_) => Some("bots resume"),
                BotsCmd::Propose { .. } => Some("bots propose"),
                BotsCmd::Take => Some("bots take"),
                BotsCmd::Send => Some("bots send"),
                BotsCmd::Numbers {
                    scan_reverts: true, ..
                } => Some("bots numbers --scan-reverts"),
                BotsCmd::List { .. } | BotsCmd::Numbers { .. } => None,
            },
            Cmd::Spec(SpecCmd::Create { .. }) => Some("spec create"),
            Cmd::Spec(SpecCmd::Update { .. }) => Some("spec update"),
            Cmd::Spec(SpecCmd::Approve { .. }) => Some("spec approve"),
            Cmd::Spec(SpecCmd::Decide { .. }) => Some("spec decide"),
            Cmd::Spec(SpecCmd::Get { .. } | SpecCmd::List) => None,
            Cmd::Attention(AttentionCmd::Record { .. }) => Some("attention record"),
            Cmd::Decision(cmd) => match cmd {
                DecisionCmd::Add { .. } => Some("decision add"),
                DecisionCmd::Replace { .. } => Some("decision replace"),
                DecisionCmd::Withdraw { .. } => Some("decision withdraw"),
                DecisionCmd::List { .. } => None,
            },
            Cmd::Ask(_) => Some("ask"),
            Cmd::Close { .. } => Some("close"),
            Cmd::Withdraw { .. } => Some("withdraw"),
            Cmd::Answer { .. } => Some("answer"),
            Cmd::Step { .. } => Some("step"),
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
            Cmd::Yes(YesCmd::Take { .. }) => Some("yes take"),
            Cmd::Yes(_) => None,
            Cmd::Timer(TimerCmd::Install) => Some("timer install"),
            Cmd::Timer(TimerCmd::Remove) => Some("timer remove"),
        }
    }
}

fn step_pr(text: &str) -> Result<(Option<String>, String), String> {
    let (machine, pr) = match text.split_once(':') {
        Some((machine, pr)) => (Some(machine.to_string()), pr),
        None => (None, text),
    };
    if !pr_ref_ok(pr) {
        return Err("it is owner/repo#N or <machine>:owner/repo#N".into());
    }
    Ok((machine, pr.into()))
}

fn question_id(text: &str) -> Result<(Option<String>, i64), String> {
    let (machine, id) = match text.split_once(':') {
        Some((machine, id)) => (Some(machine.to_string()), id),
        None => (None, text),
    };
    let id = id.parse().map_err(|_| "it is <id> or <machine>:<id>")?;
    Ok((machine, id))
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

#[derive(Args, Debug)]
#[command(group(clap::ArgGroup::new("on").required(true)))]
pub struct AskArgs {
    #[arg(long, group = "on")]
    pub work: Option<i64>,
    /// A planned issue in the queue, before it has a lane: the question is on
    /// the work item its lane will claim, made here when there is none
    #[arg(long, group = "on")]
    pub key: Option<String>,
    /// For the repo's running orchestrator, to ask for a yes to a command: the question is on no
    /// lane. The answer wakes the repo's orchestrator
    #[arg(long, group = "on")]
    pub repo: Option<String>,
    /// Who it goes to. One with a command or --reason question.one_way is always the owner's. Any other
    /// question.verdict_no of a lane is the orchestrator's, and so is its question.product or
    /// question.scope, and any with full send on, while one not paused is on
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
    /// What you checked before you asked, and what it showed. A question to the owner, or with a command, needs it
    #[arg(long)]
    pub checked: Option<String>,
    /// One possible answer (repeat the flag for more): give them where there
    /// are any to choose from
    #[arg(long)]
    pub option: Vec<String>,
    /// Why the question comes up now, in plain words
    #[arg(long)]
    pub why: Option<String>,
    /// What choosing an --option leads to, as `<n>: <text>`, `<n>` its number from 1 (repeat the
    /// flag for each). `inbox` shows a part you leave out as not known
    #[arg(long, value_name = "N: TEXT", value_parser = numbered)]
    pub leads_to: Vec<(usize, String)>,
    /// The number of the --option you advise
    #[arg(long, value_name = "N")]
    pub advise: Option<usize>,
    /// The part of the done-when that waits on the answer
    #[arg(long)]
    pub blocks: String,
    /// Where to read more: a URL or a file:line
    #[arg(long)]
    pub link: Option<String>,
    /// The command of the owner's that their yes lets an agent run, as it will run it: once, by any
    /// session on any of their machines. They see what it does. Refused when they said yes to it already
    #[arg(last = true, value_name = "COMMAND")]
    pub command: Vec<String>,
    #[command(flatten)]
    pub actor: ActorArgs,
}

fn numbered(given: &str) -> Result<(usize, String), String> {
    let (n, text) = given.split_once(':').ok_or("it is `<n>: <text>`")?;
    let n = n.trim().parse().map_err(|_| "it is `<n>: <text>`")?;
    Ok((n, text.trim().into()))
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
