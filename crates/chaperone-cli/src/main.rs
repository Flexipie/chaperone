//! chaperone: the lane CLI, with daisy-cli's argv, envelope and exit codes
//! (docs/cli-contract.md), so a skill switches by changing the binary path.

mod blockers;
mod bots;
mod captured;
mod checks;
mod cleanup;
mod cli;
mod counts;
mod decision;
mod eval;
mod evidence;
mod explain;
mod first_lane;
mod fits;
mod high_risk;
mod holds;
mod hook;
mod inbox;
mod issues;
mod lane;
mod lane_settings;
mod lanes;
mod machines;
mod merge;
mod numbers;
mod old_hooks;
mod orchestrate;
mod output;
mod plans;
mod plugin;
mod queue;
mod quiet;
mod report;
mod review_pr;
mod said;
mod slot;
mod space;
mod spec;
mod starts;
mod suites;
mod tail;
mod timer;
mod tui;
mod update;
mod work;
mod worktree;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use chaperone_core::github;
use chaperone_core::ledger::{Ledger, SCHEMA_VERSION};
use chaperone_core::pipeline;
use chaperone_core::stats::Cohort;
use clap::FromArgMatches;
use clap::error::ErrorKind;
use clap::parser::ValueSource;
use serde_json::json;

use cli::{
    Cli, Cmd, EvidenceCmd, Format, PipelineCmd, PrCmd, QueueCmd, ReviewCmd, SlotCmd, SuiteCmd,
};
use machines::Machines;
use output::{CliError, Meta, Outcome};
use said::{Asked, open};

fn main() {
    let started = Instant::now();
    let meta = Meta::default();
    let parsed = cli::command().try_get_matches().and_then(|m| {
        let default = m.value_source("format") == Some(ValueSource::DefaultValue);
        Ok((
            Cli::from_arg_matches(&m)?,
            default,
            Asked::of(&cli::command(), &m),
        ))
    });
    let (cli, no_format, asked) = match parsed {
        Ok(parsed) => parsed,
        Err(e) => match e.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => e.exit(),
            _ => finish(Err(CliError::from_clap(&e)), &meta, Format::Json, started),
        },
    };
    let format = cli.format;
    let mut meta = meta;
    let name = cli.cmd.as_ref().and_then(Cmd::write_name);
    let db = cli.db.clone();
    let result = run(cli, no_format, &asked, &mut meta).map_err(|e| said::hint(e, name, &asked));
    if let Ok(db) = db.map_or_else(default_db, Ok) {
        said::ended(&db, result.as_ref().ok());
    }
    finish(result, &meta, format, started)
}

fn finish(result: Result<Outcome, CliError>, meta: &Meta, format: Format, started: Instant) -> ! {
    let (text, code) = match &result {
        Ok(outcome) => (output::render_ok(outcome, meta, format), 0),
        Err(e) => (output::render_err(e, meta), output::exit_code(e)),
    };
    let _ = if result.is_ok() {
        std::io::stdout().write_all(text.as_bytes())
    } else {
        std::io::stderr().write_all(text.as_bytes())
    };
    counts::record(result.as_ref().err(), started.elapsed());
    std::process::exit(code);
}

fn braked(cmd: &Cmd, db: &Path, asked: &Asked) -> Result<(), CliError> {
    let passes = matches!(cmd, Cmd::Migrate | Cmd::Hook { .. } | Cmd::Summarize { .. });
    if passes || cmd.write_name().is_none() || !merge::in_agent_session() || asked.said.is_some() {
        return Ok(());
    }
    let who = cli::ActorArgs::default().resolve();
    let session = who.session.as_deref().unwrap_or_default();
    if !session.starts_with("orchestrator:") {
        return Ok(());
    }
    Ledger::open_read_only(db)?
        .orchestrator_brake(&who)?
        .map_or(Ok(()), |r| Err(r.into()))
}

/// `text`: no `--format` was given, so a command with a text page prints it.
fn run(cli: Cli, text: bool, asked: &Asked, meta: &mut Meta) -> Result<Outcome, CliError> {
    let read_only = std::env::var_os("DAISY_CLI_READONLY").is_some_and(|v| v == "1");
    // Before the ledger opens, so a refused write never takes its lock.
    if let Some(command) = cli.cmd.as_ref().and_then(Cmd::write_name)
        && read_only
    {
        return Err(CliError::ReadOnly(command));
    }
    let path = match cli.db {
        Some(path) => path,
        None => default_db()?,
    };
    github::beside(&path);
    if let Some(cmd) = &cli.cmd {
        braked(cmd, &path, asked)?;
        said::check(&path, cmd, asked)?;
    }
    let Some(cmd) = cli.cmd else {
        if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
            let why = "a command is required: the UI opens only in a terminal";
            let error = cli::command().error(ErrorKind::MissingSubcommand, why);
            return Err(CliError::from_clap(&error));
        }
        return tui::run(&path, read_only);
    };
    match cmd {
        Cmd::Migrate => {
            Ledger::open_and_migrate(&path)?;
            Ok(Outcome::One(
                json!({ "path": path, "schema_version": SCHEMA_VERSION }),
            ))
        }
        Cmd::Work(cmd) => work::run(&open(&path)?, &path, cmd, meta),
        Cmd::Queue { machine, cmd } => {
            let timed = matches!(cmd, QueueCmd::Run { .. }) && machine.is_none();
            let run = || {
                let machines = Machines::load(&path)?;
                queue::run(&open(&path)?, &path, &machines, machine, cmd, meta)
            };
            match timed {
                true => timer::recorded(&path, run),
                false => run(),
            }
        }
        Cmd::Bots { machine, cmd } => {
            let machines = Machines::load(&path)?;
            let ledger = open(&path)?;
            let there = machines::argv();
            bots::run(&ledger, &machines, machine.as_deref(), cmd, &there, meta)
        }
        Cmd::Issues {
            search,
            repo,
            limit,
        } => {
            let machines = Machines::load(&path)?;
            let (ledger, typed) = (open(&path)?, search.unwrap_or_default());
            issues::run(&ledger, &machines, repo, &typed, limit as usize, meta)
        }
        Cmd::Draft {
            repo,
            text,
            file,
            start,
        } => orchestrate::draft(&path, repo, text, file.as_deref(), start),
        Cmd::Spec(cmd) => spec::run(&open(&path)?, cmd, meta),
        Cmd::Check(cmd) => checks::check(&open(&path)?, &path, cmd),
        Cmd::Lanes {
            all,
            repo,
            merge_queue,
            live,
        } => {
            let machines = Machines::load(&path)?;
            let ledger = open(&path)?;
            if merge_queue {
                return lanes::merge_queues(&ledger, &machines, all, repo.as_deref(), text, meta);
            }
            lanes::run(&ledger, &machines, all, repo.as_deref(), live, meta)
        }
        Cmd::Lane {
            lane,
            merge,
            machine,
        } => match Machines::named(&path, machine.as_deref())? {
            Some((_, remote)) => lane::there(&remote, &lane, merge, text),
            None => lane::run(&open(&path)?, &path, &lane, merge, text),
        },
        Cmd::Explain {
            work,
            missing,
            actor,
        } => {
            let ledger = open(&path)?;
            explain::run(&ledger, &path, work, missing, &actor.resolve())
        }
        Cmd::Plans {
            json,
            max_age,
            local,
        } => plans::run(&open(&path)?, &path, json, Some(max_age), local),
        Cmd::Verify {
            work,
            smoke,
            hand_off,
            title,
            ci_fix,
            actor,
        } => {
            let tail = hand_off.then_some((title, ci_fix));
            checks::verify(&open(&path)?, &path, work, smoke, tail, &actor.resolve())
        }
        Cmd::Pr(PrCmd::Open {
            work,
            title,
            draft,
            ci_fix,
            actor,
        }) => {
            let ledger = open(&path)?;
            let gh = Path::new("gh");
            let actor = actor.resolve();
            checks::pr_open(&ledger, &path, work, (title, draft, ci_fix), gh, &actor)
        }
        Cmd::Merge {
            work,
            machine,
            head,
            despite_threads,
            said_stdin: _,
            by,
            actor,
        } => {
            let (actor, by) = actor.merges(by.resolve().map(String::from))?;
            if let Some((machines, remote)) = Machines::named(&path, machine.as_deref())? {
                let merged = remote.merge(&machines::argv(), said::passed_on())?;
                for view in [machines::INBOX, machines::LANES] {
                    let _ = machines.refresh(view);
                }
                return Ok(Outcome::One(merged));
            }
            let ledger = open(&path)?;
            merge::merge(
                &ledger,
                &path,
                work,
                head,
                despite_threads.as_deref(),
                by.as_deref(),
                &actor,
                &|said| eprintln!("{said}"),
                None,
            )
        }
        Cmd::Approve {
            work,
            machine,
            head,
            said_stdin: _,
        } => {
            if said::owner().is_none() {
                merge::approves(work)?;
                merge::typed(work)?;
            }
            if let Some((machines, remote)) = Machines::named(&path, machine.as_deref())? {
                let approved = remote.approve(&machines::argv(), said::passed_on())?;
                let _ = machines.refresh(machines::LANES);
                return Ok(Outcome::One(approved));
            }
            checks::approve(&open(&path)?, work, head.as_deref())
        }
        Cmd::Reviews(cmd) => checks::reviews(&open(&path)?, cmd),
        Cmd::Review(ReviewCmd::Eval {
            set,
            repos,
            only,
            runs,
            extra,
            pipeline,
        }) => eval::run(&path, &set, &repos, only, (runs.into(), extra), pipeline),
        Cmd::Review(ReviewCmd::Pr { pr, json, actor }) => {
            let (ledger, actor) = (open(&path)?, actor.resolve());
            review_pr::run(&ledger, &path, &pr, json, &actor)
        }
        Cmd::Attention(cmd) => checks::attention(&open(&path)?, cmd),
        Cmd::Ask(args) => inbox::ask(&open(&path)?, &path, args),
        Cmd::Close { id, why, actor } => {
            work::one(open(&path)?.question_close(&actor.resolve(), id, &why)??)
        }
        Cmd::Withdraw {
            why,
            command,
            actor,
        } => said::withdraw(&open(&path)?, &path, &command, &why, &actor),
        Cmd::Inbox {
            question: Some(id), ..
        } => {
            let ledger = open(&path)?;
            let answer = ledger.stored_answer(id)?;
            let asked = ledger.questions(None)?.into_iter().find(|q| q.id == id);
            let unread = asked.filter(|q| q.answer.as_ref().is_some_and(|a| a.unread));
            let (asked_at, reason) = unread.map(|q| (q.asked_at, q.reason)).unzip();
            Ok(Outcome::One(
                json!({ "id": id, "answer": answer, "asked_at": asked_at, "reason": reason }),
            ))
        }
        Cmd::Inbox { json, live, .. } => {
            let machines = Machines::load(&path)?;
            inbox::inbox(&open(&path)?, &path, &machines, json, live, meta)
        }
        Cmd::Answer {
            id,
            text,
            by,
            why,
            changes_nothing,
            said_stdin: _,
            actor,
        } => {
            let machines = Machines::load(&path)?;
            let ledger = open(&path)?;
            let (by, why) = (said::by(by.as_deref()), (why.as_deref(), changes_nothing));
            let from = merge::typed_from("terminal");
            let from = from.as_deref();
            inbox::answer(&ledger, &machines, id, &text, by, why, from, &actor)
        }
        Cmd::Step {
            outcome,
            pr,
            step,
            said_stdin: _,
            actor,
        } => {
            let machines = Machines::load(&path)?;
            inbox::step(&open(&path)?, &machines, &outcome, pr, &step, &actor)
        }
        Cmd::RereadMachines { view, args } => {
            Machines::load(&path)?.reread(&view, &args);
            Ok(Outcome::Written)
        }
        Cmd::Suite(SuiteCmd::Wanted { system, captures }) => {
            suites::wanted(&open(&path)?, &system, captures)
        }
        Cmd::Suite(SuiteCmd::Offer) => suites::offer(&open(&path)?, &path),
        Cmd::Suite(SuiteCmd::Record) => suites::record(&open(&path)?, &path),
        Cmd::Suite(SuiteCmd::Run { machine, job }) => suites::run(&path, &machine, &job),
        Cmd::WakeOrchestrator { repo, turn_ended } => {
            let machines = Machines::load(&path)?;
            orchestrate::wake_now(&open(&path)?, &path, &machines, &repo, turn_ended)?;
            Ok(Outcome::Written)
        }
        Cmd::Decision(cmd) => {
            let machines = Machines::load(&path)?;
            decision::run(&open(&path)?, &machines, cmd, meta)
        }
        Cmd::Brief { repo, json } => {
            let machines = Machines::load(&path)?;
            orchestrate::brief(&open(&path)?, &path, &machines, repo, json)
        }
        Cmd::Orchestrate {
            repo,
            max_context,
            actor,
        } => orchestrate::run(&open(&path)?, &path, repo, max_context, &actor),
        Cmd::Decide {
            about,
            why,
            tell,
            changes_nothing,
            order,
            after,
            before,
            actor,
        } => {
            let ledger = open(&path)?;
            let sides = (&after[..], &before[..]);
            orchestrate::decide(
                &ledger,
                &about,
                &why,
                (tell, changes_nothing),
                order,
                sides,
                &actor,
            )
        }
        Cmd::Overrule { id, instead, actor } => {
            let machines = Machines::load(&path)?;
            orchestrate::overrule(&open(&path)?, &path, &machines, id, &instead, &actor)
        }
        Cmd::Summarize { file, actor } => orchestrate::summarize(&open(&path)?, &file, &actor),
        Cmd::Finding(cmd) => checks::finding(&open(&path)?, cmd, meta),
        Cmd::Evidence(EvidenceCmd::Show { reference }) => evidence::show(&path, &reference),
        Cmd::Slot(SlotCmd::Run {
            kind: _,
            repo,
            command,
        }) => match slot::run(&path, &command, repo)? {},
        Cmd::Slot(SlotCmd::List) => slot::list(),
        Cmd::Stats {
            merged_since,
            work,
            daily,
            rows,
            scan_reverts,
            actor,
        } => {
            let cohort = match merged_since {
                Some(since) => Cohort::MergedSince(since),
                None => Cohort::Work(work),
            };
            let ledger = open(&path)?;
            if daily {
                let now = ledger.now()?;
                let mut prs = ledger.merged_prs(&now)?;
                if rows {
                    return work::items(prs);
                }
                let machines = Machines::load(&path)?;
                let read = machines.add(&mut prs, machines.ask(machines::DAILY, false));
                meta.source_freshness = read.map(|m| json!({ "machines": m }));
                return Ok(Outcome::One(ledger.daily(
                    &now,
                    &machines.machine,
                    prs,
                )??));
            }
            if scan_reverts {
                let lanes = ledger.stats(&cohort, false)??;
                let ids = lanes["lanes"].as_array().into_iter().flatten();
                let ids: Vec<i64> = ids.filter_map(|l| l["id"].as_i64()).collect();
                checks::scan_reverts(&ledger, &actor.resolve(), ledger.merges(&ids)?)?;
            }
            Ok(Outcome::One(ledger.stats(&cohort, scan_reverts)??))
        }
        Cmd::Report { day, ends } => {
            let ledger = Ledger::open(&path)?;
            if !ends.is_empty() {
                let days = report::own_days(&ledger, &path, &ends)?;
                let space = space::read(&ledger, &path);
                return Ok(Outcome::One(json!({ "days": days, "space": space })));
            }
            report::run(&ledger, &path, day.as_deref(), text)
        }
        Cmd::Pipeline(PipelineCmd::Current) => {
            let p = pipeline::current();
            let claimable: Vec<_> = pipeline::claimable()
                .iter()
                .map(|n| json!({ "id": n.id, "hash": n.hash }))
                .collect();
            Ok(Outcome::One(
                json!({ "id": p.id, "hash": p.hash, "claimable": claimable }),
            ))
        }
        Cmd::Pipeline(PipelineCmd::Limits { work }) => {
            let p = match work {
                Some(work) => {
                    let ledger = open(&path)?;
                    checks::lane_pipeline(&ledger.work_get(work, &ledger.now()?)??)?
                }
                None => pipeline::current(),
            };
            let at = json!({ "id": p.id, "hash": p.hash });
            Ok(Outcome::One(json!({ "pipeline": at, "limits": p.limits })))
        }
        Cmd::Doctor => first_lane::run(&open(&path)?, &path),
        Cmd::Install => plugin::install(Path::new("claude")),
        Cmd::Uninstall => plugin::uninstall(Path::new("claude")),
        Cmd::Timer(cmd) => timer::run(cmd, &path),
        Cmd::Hook { event } => hook::run(event, &path),
    }
}

fn default_db() -> Result<PathBuf, CliError> {
    dirs::data_dir()
        .map(|d| d.join("chaperone").join("ledger.db"))
        .ok_or_else(|| CliError::Internal("no user data directory; pass --db".into()))
}
