//! chaperone: the lane CLI, with daisy-cli's argv, envelope and exit codes
//! (docs/cli-contract.md), so a skill switches by changing the binary path.

mod checks;
mod cleanup;
mod cli;
mod counts;
mod doctor;
mod eval;
mod evidence;
mod explain;
mod first_lane;
mod holds;
mod hook;
mod inbox;
mod issues;
mod lane;
mod lanes;
mod machines;
mod merge;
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
mod spec;
mod starts;
mod timer;
mod tui;
mod update;
mod work;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use chaperone_core::ledger::{Actor, Ledger, Refusal, SCHEMA_VERSION};
use chaperone_core::pipeline;
use chaperone_core::stats::{self, Cohort};
use clap::error::ErrorKind;
use clap::parser::ValueSource;
use clap::{CommandFactory, FromArgMatches};
use serde_json::json;

use cli::{Cli, Cmd, EvidenceCmd, Format, PipelineCmd, PrCmd, QueueCmd, ReviewCmd, SlotCmd};
use machines::Machines;
use output::{CliError, Meta, Outcome};

fn main() {
    let started = Instant::now();
    let meta = Meta::default();
    let parsed = Cli::command().try_get_matches().and_then(|m| {
        let default = m.value_source("format") == Some(ValueSource::DefaultValue);
        Ok((Cli::from_arg_matches(&m)?, default))
    });
    let (cli, no_format) = match parsed {
        Ok(parsed) => parsed,
        Err(e) => match e.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => e.exit(),
            _ => finish(Err(CliError::from_clap(&e)), &meta, Format::Json, started),
        },
    };
    let format = cli.format;
    let mut meta = meta;
    let result = run(cli, no_format, &mut meta);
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

fn braked(cmd: &Cmd, db: &Path) -> Result<(), CliError> {
    let passes = matches!(cmd, Cmd::Migrate | Cmd::Hook { .. } | Cmd::Summarize { .. });
    let said = || std::env::args().any(|a| a == "--said" || a.starts_with("--said="));
    if passes || cmd.write_name().is_none() || !merge::in_agent_session() || said() {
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
fn run(cli: Cli, text: bool, meta: &mut Meta) -> Result<Outcome, CliError> {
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
    if let Some(cmd) = &cli.cmd {
        braked(cmd, &path)?;
    }
    let Some(cmd) = cli.cmd else {
        if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
            let why = "a command is required: the UI opens only in a terminal";
            let error = Cli::command().error(ErrorKind::MissingSubcommand, why);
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
        Cmd::Work(cmd) => work::run(&Ledger::open(&path)?, &path, cmd, meta, cli.format),
        Cmd::Queue { machine, cmd } => {
            let timed = matches!(cmd, QueueCmd::Run { .. }) && machine.is_none();
            let run = || {
                let machines = Machines::load(&path)?;
                queue::run(&Ledger::open(&path)?, &path, &machines, machine, cmd, meta)
            };
            match timed {
                true => timer::recorded(&path, run),
                false => run(),
            }
        }
        Cmd::Issues {
            search,
            repo,
            limit,
        } => {
            let machines = Machines::load(&path)?;
            let (ledger, typed) = (Ledger::open(&path)?, search.unwrap_or_default());
            issues::run(&ledger, &machines, repo, &typed, limit as usize, meta)
        }
        Cmd::Draft {
            repo,
            text,
            file,
            start,
        } => orchestrate::draft(&path, repo, text, file.as_deref(), start),
        Cmd::Spec(cmd) => spec::run(&Ledger::open(&path)?, cmd, meta),
        Cmd::Check(cmd) => checks::check(&Ledger::open(&path)?, &path, cmd),
        Cmd::Lanes { all, repo, live } => {
            let machines = Machines::load(&path)?;
            let ledger = Ledger::open(&path)?;
            lanes::run(&ledger, &machines, all, repo.as_deref(), live, meta)
        }
        Cmd::Lane {
            lane,
            merge,
            machine,
        } => match Machines::named(&path, machine.as_deref())? {
            Some((_, remote)) => lane::there(&remote, &lane, merge, text),
            None => lane::run(&Ledger::open(&path)?, &path, &lane, merge, text),
        },
        Cmd::Explain {
            work,
            missing,
            actor,
        } => {
            let ledger = Ledger::open(&path)?;
            explain::run(&ledger, &path, work, missing, &actor.resolve())
        }
        Cmd::Plans {
            json,
            max_age,
            local,
        } => plans::run(&Ledger::open(&path)?, &path, json, Some(max_age), local),
        Cmd::Verify { work, smoke, actor } => {
            checks::verify(&Ledger::open(&path)?, &path, work, smoke, &actor.resolve())
        }
        Cmd::Pr(PrCmd::Open {
            work,
            title,
            draft,
            ci_fix,
            actor,
        }) => {
            let ledger = Ledger::open(&path)?;
            let gh = Path::new("gh");
            let actor = actor.resolve();
            checks::pr_open(&ledger, &path, work, (title, draft, ci_fix), gh, &actor)
        }
        Cmd::Merge {
            work,
            machine,
            head,
            rating,
            despite_threads,
            by,
            actor,
        } => {
            let (actor, by) = actor.merges(by.by)?;
            if let Some((machines, remote)) = Machines::named(&path, machine.as_deref())? {
                let merged = remote.merge(&machines::argv())?;
                for view in [machines::INBOX, machines::LANES] {
                    let _ = machines.refresh(view);
                }
                return Ok(Outcome::One(merged));
            }
            let ledger = Ledger::open(&path)?;
            merge::merge(
                &ledger,
                &path,
                work,
                head,
                rating,
                despite_threads.as_deref(),
                by.as_deref(),
                &actor,
            )
        }
        Cmd::Approve {
            work,
            machine,
            head,
            said,
        } => {
            if said.is_some() {
                let ledger = Ledger::open(&path)?;
                let act = said::merge(&ledger, work, head.as_deref())?;
                let (said, there) = (said.as_deref(), machine.is_some());
                said::owners(&ledger, said, there, &Actor::default(), &act)?;
                return checks::approve(&ledger, work, head.as_deref());
            }
            merge::approves(work)?;
            merge::typed(work)?;
            if let Some((machines, remote)) = Machines::named(&path, machine.as_deref())? {
                let approved = remote.write(&machines::argv())?;
                let _ = machines.refresh(machines::LANES);
                return Ok(Outcome::One(approved));
            }
            checks::approve(&Ledger::open(&path)?, work, head.as_deref())
        }
        Cmd::Reviews(cmd) => checks::reviews(&Ledger::open(&path)?, cmd),
        Cmd::Review(ReviewCmd::Eval {
            set,
            repos,
            only,
            runs,
            pipeline,
        }) => eval::run(&path, &set, &repos, only, runs.into(), pipeline),
        Cmd::Review(ReviewCmd::Pr {
            pr,
            reviewer,
            json,
            actor,
        }) => {
            let (ledger, actor) = (Ledger::open(&path)?, actor.resolve());
            review_pr::run(&ledger, &path, &pr, reviewer, json, &actor)
        }
        Cmd::Jobs(cmd) => checks::jobs(&Ledger::open(&path)?, cmd),
        Cmd::Usage(cmd) => checks::usage(&Ledger::open(&path)?, cmd),
        Cmd::Attention(cmd) => checks::attention(&Ledger::open(&path)?, cmd),
        Cmd::Ask(args) => inbox::ask(&Ledger::open(&path)?, &path, args),
        Cmd::Inbox { json, live } => {
            let machines = Machines::load(&path)?;
            inbox::inbox(&Ledger::open(&path)?, &path, &machines, json, live, meta)
        }
        Cmd::Answer {
            id,
            text,
            by,
            said,
            why,
            actor,
        } => {
            let machines = Machines::load(&path)?;
            let ledger = Ledger::open(&path)?;
            if said.is_some() {
                let (there, id) = (id.0.is_some(), id.1);
                let act = said::answer(&ledger, id, &text)?;
                let owner = said::owners(&ledger, said.as_deref(), there, &actor.resolve(), &act)?;
                return inbox::answer_as(
                    &ledger,
                    id,
                    &text,
                    None,
                    None,
                    &owner.unwrap_or_default(),
                );
            }
            let (by, why) = (by.as_deref(), why.as_deref());
            inbox::answer(&ledger, &machines, id, &text, by, why, &actor)
        }
        Cmd::RereadMachines { view, args } => {
            Machines::load(&path)?.reread(&view, &args);
            Ok(Outcome::Written)
        }
        Cmd::WakeOrchestrator { repo, turn_ended } => {
            let machines = Machines::load(&path)?;
            orchestrate::wake_now(&Ledger::open(&path)?, &path, &machines, &repo, turn_ended)?;
            Ok(Outcome::Written)
        }
        Cmd::Brief { repo, json } => {
            let machines = Machines::load(&path)?;
            orchestrate::brief(&Ledger::open(&path)?, &path, &machines, repo, json)
        }
        Cmd::Orchestrate {
            repo,
            max_context,
            off: _,
            actor,
        } => orchestrate::run(&Ledger::open(&path)?, &path, repo, max_context, &actor),
        Cmd::Decide {
            about,
            why,
            tell,
            order,
            after,
            before,
            actor,
        } => {
            let ledger = Ledger::open(&path)?;
            let sides = (&after[..], &before[..]);
            orchestrate::decide(&ledger, &about, &why, tell, order, sides, &actor)
        }
        Cmd::Overrule {
            id,
            instead,
            said,
            actor,
        } => {
            let ledger = Ledger::open(&path)?;
            let act = said::overrule(&ledger, &id, &instead)?;
            let words = said.as_deref();
            let owner = said::owners(&ledger, words, id.0.is_some(), &actor.resolve(), &act)?;
            let actor = owner.map_or(actor, |o| cli::ActorArgs {
                agent: o.agent,
                session: o.session,
            });
            let machines = Machines::load(&path)?;
            orchestrate::overrule(&ledger, &path, &machines, id, &instead, &actor)
        }
        Cmd::Summarize { file, actor } => {
            orchestrate::summarize(&Ledger::open(&path)?, &file, &actor)
        }
        Cmd::Escape(cmd) => checks::escape(&Ledger::open(&path)?, cmd),
        Cmd::Finding(cmd) => checks::finding(&Ledger::open(&path)?, cmd, meta),
        Cmd::Evidence(EvidenceCmd::Show { reference }) => evidence::show(&path, &reference),
        Cmd::Slot(SlotCmd::Run {
            kind: _,
            repo,
            command,
        }) => match slot::run(&command, repo)? {},
        Cmd::Slot(SlotCmd::List) => slot::list(),
        Cmd::Stats {
            merged_since,
            work,
            scan_reverts,
            actor,
        } => {
            let cohort = match merged_since {
                Some(since) => Cohort::MergedSince(since),
                None => Cohort::Work(work),
            };
            let ledger = Ledger::open(&path)?;
            if scan_reverts {
                let lanes = ledger.stats(&cohort, false)??;
                let ids = lanes["lanes"].as_array().into_iter().flatten();
                let ids: Vec<i64> = ids.filter_map(|l| l["id"].as_i64()).collect();
                checks::scan_reverts(&ledger, &actor.resolve(), ledger.merges(Some(&ids))?)?;
            }
            Ok(Outcome::One(ledger.stats(&cohort, scan_reverts)??))
        }
        Cmd::Report { day } => report::run(&Ledger::open(&path)?, &path, day.as_deref(), text),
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
                    let ledger = Ledger::open(&path)?;
                    checks::lane_pipeline(&ledger.work_get(work, &ledger.now()?)??)?
                }
                None => pipeline::current(),
            };
            let at = json!({ "id": p.id, "hash": p.hash });
            Ok(Outcome::One(json!({ "pipeline": at, "limits": p.limits })))
        }
        Cmd::Pipeline(PipelineCmd::History {
            dotfiles,
            repo,
            scan_reverts,
            actor,
        }) => {
            let root = dotfiles
                .or_else(|| dirs::home_dir().map(|h| h.join("dotfiles")))
                .ok_or_else(|| {
                    CliError::from(Refusal::InvalidInput(
                        "no home directory to find ~/dotfiles in; pass --dotfiles".into(),
                    ))
                })?;
            let versions = stats::changelog(&root)?;
            let ledger = Ledger::open(&path)?;
            if scan_reverts {
                let mut merges = ledger.merges(None)?;
                if let Some(repo) = &repo {
                    let prefix = format!("{}#", repo.to_lowercase());
                    merges.retain(|m| m.pr.to_lowercase().starts_with(&prefix));
                }
                checks::scan_reverts(&ledger, &actor.resolve(), merges)?;
            }
            Ok(Outcome::One(ledger.pipeline_history(
                &versions,
                repo.as_deref(),
                scan_reverts,
            )??))
        }
        Cmd::Doctor { skills, .. } if skills.is_empty() => first_lane::run(&Ledger::open(&path)?),
        Cmd::Doctor { skills, repo } => doctor::run(&skills, repo.as_deref()),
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
