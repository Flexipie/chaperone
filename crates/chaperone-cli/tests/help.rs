use std::process::Command;

/// Each command's `--help` against its snapshot. Regenerate one with:
/// `cargo run -q -p chaperone-cli -- <args> --help > crates/chaperone-cli/tests/snapshots/<file>`
#[test]
fn help_matches_snapshots() {
    for (args, snapshot) in [
        (&[][..], include_str!("snapshots/help.txt")),
        (&["work"], include_str!("snapshots/work.txt")),
        (
            &["work", "create"],
            include_str!("snapshots/work-create.txt"),
        ),
        (&["work", "claim"], include_str!("snapshots/work-claim.txt")),
        (
            &["work", "heartbeat"],
            include_str!("snapshots/work-heartbeat.txt"),
        ),
        (
            &["work", "update"],
            include_str!("snapshots/work-update.txt"),
        ),
        (
            &["work", "cancel"],
            include_str!("snapshots/work-cancel.txt"),
        ),
        (&["work", "get"], include_str!("snapshots/work-get.txt")),
        (
            &["work", "merged"],
            include_str!("snapshots/work-merged.txt"),
        ),
        (
            &["work", "sweep-merged"],
            include_str!("snapshots/work-sweep-merged.txt"),
        ),
        (&["work", "list"], include_str!("snapshots/work-list.txt")),
        (
            &["work", "handoff"],
            include_str!("snapshots/work-handoff.txt"),
        ),
        (&["work", "words"], include_str!("snapshots/work-words.txt")),
        (
            &["work", "captures"],
            include_str!("snapshots/work-captures.txt"),
        ),
        (
            &["work", "handoffs"],
            include_str!("snapshots/work-handoffs.txt"),
        ),
        (
            &["work", "events"],
            include_str!("snapshots/work-events.txt"),
        ),
        (&["work", "rate"], include_str!("snapshots/work-rate.txt")),
        (&["work", "ready"], include_str!("snapshots/work-ready.txt")),
        (&["explain"], include_str!("snapshots/explain.txt")),
        (&["plans"], include_str!("snapshots/plans.txt")),
        (&["queue"], include_str!("snapshots/queue.txt")),
        (&["bots"], include_str!("snapshots/bots.txt")),
        (&["bots", "list"], include_str!("snapshots/bots-list.txt")),
        (
            &["bots", "numbers"],
            include_str!("snapshots/bots-numbers.txt"),
        ),
        (
            &["bots", "propose"],
            include_str!("snapshots/bots-propose.txt"),
        ),
        (&["bots", "run"], include_str!("snapshots/bots-run.txt")),
        (&["bots", "pause"], include_str!("snapshots/bots-pause.txt")),
        (
            &["bots", "resume"],
            include_str!("snapshots/bots-resume.txt"),
        ),
        (&["issues"], include_str!("snapshots/issues.txt")),
        (&["draft"], include_str!("snapshots/draft.txt")),
        (&["overrule"], include_str!("snapshots/overrule.txt")),
        (&["decision"], include_str!("snapshots/decision.txt")),
        (
            &["decision", "add"],
            include_str!("snapshots/decision-add.txt"),
        ),
        (
            &["decision", "list"],
            include_str!("snapshots/decision-list.txt"),
        ),
        (
            &["decision", "replace"],
            include_str!("snapshots/decision-replace.txt"),
        ),
        (
            &["decision", "withdraw"],
            include_str!("snapshots/decision-withdraw.txt"),
        ),
        (&["queue", "add"], include_str!("snapshots/queue-add.txt")),
        (&["queue", "list"], include_str!("snapshots/queue-list.txt")),
        (&["queue", "next"], include_str!("snapshots/queue-next.txt")),
        (&["queue", "run"], include_str!("snapshots/queue-run.txt")),
        (
            &["queue", "level"],
            include_str!("snapshots/queue-level.txt"),
        ),
        (
            &["queue", "pause"],
            include_str!("snapshots/queue-pause.txt"),
        ),
        (
            &["queue", "resume"],
            include_str!("snapshots/queue-resume.txt"),
        ),
        (&["queue", "move"], include_str!("snapshots/queue-move.txt")),
        (
            &["queue", "direct"],
            include_str!("snapshots/queue-direct.txt"),
        ),
        (
            &["queue", "full-send"],
            include_str!("snapshots/queue-full-send.txt"),
        ),
        (
            &["queue", "remove"],
            include_str!("snapshots/queue-remove.txt"),
        ),
        (
            &["queue", "limit"],
            include_str!("snapshots/queue-limit.txt"),
        ),
        (&["spec"], include_str!("snapshots/spec.txt")),
        (
            &["spec", "create"],
            include_str!("snapshots/spec-create.txt"),
        ),
        (&["spec", "get"], include_str!("snapshots/spec-get.txt")),
        (&["spec", "list"], include_str!("snapshots/spec-list.txt")),
        (
            &["spec", "update"],
            include_str!("snapshots/spec-update.txt"),
        ),
        (
            &["spec", "approve"],
            include_str!("snapshots/spec-approve.txt"),
        ),
        (
            &["spec", "decide"],
            include_str!("snapshots/spec-decide.txt"),
        ),
        (&["check"], include_str!("snapshots/check.txt")),
        (
            &["check", "record"],
            include_str!("snapshots/check-record.txt"),
        ),
        (&["check", "run"], include_str!("snapshots/check-run.txt")),
        (
            &["check", "waive"],
            include_str!("snapshots/check-waive.txt"),
        ),
        (
            &["check", "overturn"],
            include_str!("snapshots/check-overturn.txt"),
        ),
        (&["check", "list"], include_str!("snapshots/check-list.txt")),
        (
            &["check", "prune"],
            include_str!("snapshots/check-prune.txt"),
        ),
        (&["reviews"], include_str!("snapshots/reviews.txt")),
        (
            &["reviews", "record"],
            include_str!("snapshots/reviews-record.txt"),
        ),
        (&["review"], include_str!("snapshots/review.txt")),
        (
            &["review", "eval"],
            include_str!("snapshots/review-eval.txt"),
        ),
        (&["review", "pr"], include_str!("snapshots/review-pr.txt")),
        (&["attention"], include_str!("snapshots/attention.txt")),
        (
            &["attention", "record"],
            include_str!("snapshots/attention-record.txt"),
        ),
        (&["ask"], include_str!("snapshots/ask.txt")),
        (&["withdraw"], include_str!("snapshots/withdraw.txt")),
        (&["close"], include_str!("snapshots/close.txt")),
        (&["inbox"], include_str!("snapshots/inbox.txt")),
        (&["answer"], include_str!("snapshots/answer.txt")),
        (&["step"], include_str!("snapshots/step.txt")),
        (&["brief"], include_str!("snapshots/brief.txt")),
        (&["orchestrate"], include_str!("snapshots/orchestrate.txt")),
        (&["decide"], include_str!("snapshots/decide.txt")),
        (&["summarize"], include_str!("snapshots/summarize.txt")),
        (&["evidence"], include_str!("snapshots/evidence.txt")),
        (
            &["evidence", "show"],
            include_str!("snapshots/evidence-show.txt"),
        ),
        (&["slot"], include_str!("snapshots/slot.txt")),
        (&["slot", "run"], include_str!("snapshots/slot-run.txt")),
        (&["slot", "list"], include_str!("snapshots/slot-list.txt")),
        (&["finding"], include_str!("snapshots/finding.txt")),
        (
            &["finding", "list"],
            include_str!("snapshots/finding-list.txt"),
        ),
        (
            &["finding", "dispute"],
            include_str!("snapshots/finding-dispute.txt"),
        ),
        (
            &["finding", "waive"],
            include_str!("snapshots/finding-waive.txt"),
        ),
        (
            &["finding", "answer"],
            include_str!("snapshots/finding-answer.txt"),
        ),
        (
            &["finding", "label"],
            include_str!("snapshots/finding-label.txt"),
        ),
        (
            &["finding", "overturn"],
            include_str!("snapshots/finding-overturn.txt"),
        ),
        (&["stats"], include_str!("snapshots/stats.txt")),
        (&["report"], include_str!("snapshots/report.txt")),
        (&["lane"], include_str!("snapshots/lane.txt")),
        (&["lanes"], include_str!("snapshots/lanes.txt")),
        (&["verify"], include_str!("snapshots/verify.txt")),
        (&["pr"], include_str!("snapshots/pr.txt")),
        (&["pr", "open"], include_str!("snapshots/pr-open.txt")),
        (&["merge"], include_str!("snapshots/merge.txt")),
        (&["approve"], include_str!("snapshots/approve.txt")),
        (&["pipeline"], include_str!("snapshots/pipeline.txt")),
        (
            &["pipeline", "current"],
            include_str!("snapshots/pipeline-current.txt"),
        ),
        (
            &["pipeline", "limits"],
            include_str!("snapshots/pipeline-limits.txt"),
        ),
        (&["doctor"], include_str!("snapshots/doctor.txt")),
        (&["migrate"], include_str!("snapshots/migrate.txt")),
        (&["install"], include_str!("snapshots/install.txt")),
        (&["uninstall"], include_str!("snapshots/uninstall.txt")),
        (&["timer"], include_str!("snapshots/timer.txt")),
        (
            &["timer", "install"],
            include_str!("snapshots/timer-install.txt"),
        ),
        (
            &["timer", "check"],
            include_str!("snapshots/timer-check.txt"),
        ),
        (
            &["timer", "remove"],
            include_str!("snapshots/timer-remove.txt"),
        ),
        (&["hook"], include_str!("snapshots/hook.txt")),
        (&["work", "go-on"], include_str!("snapshots/work-go-on.txt")),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
            .args(args)
            .arg("--help")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), snapshot, "{args:?}");
    }
}

fn help(args: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
        .args(args.split_whitespace())
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success(), "{args}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn the_root_help_has_one_short_line_per_command() {
    let root = help("");
    assert!(root.len() < 4000, "{} characters", root.len());
    let list = root.split("Commands:\n").nth(1).unwrap();
    let list = list.split("\n\n").next().unwrap();
    for line in list.lines() {
        assert!(line.len() <= 80 && !line.ends_with('.'), "{line}");
    }
}

#[test]
fn what_only_the_harness_uses_is_hidden_and_still_parses() {
    let lists = |group: &str, name: &str| {
        let shown = help(group);
        shown
            .lines()
            .any(|l| l.split_whitespace().next() == Some(name))
    };
    for (group, hidden) in [
        ("", "summarize explain review pipeline hook"),
        ("check", "overturn prune"),
        ("work", "heartbeat ready sweep-merged events"),
        ("queue", "run"),
        ("spec", "list"),
        ("queue add", "--session --dry-run"),
        ("work claim", "--agent --session --dry-run"),
    ] {
        for name in hidden.split(' ') {
            assert!(!lists(group, name), "{group} {name}");
            help(&match name.starts_with("--") {
                true if name == "--dry-run" => format!("{group} {name}"),
                true => format!("{group} {name} x"),
                false => format!("{group} {name}"),
            });
        }
    }
    assert!(lists("work list", "--agent") && lists("queue add", "--agent"));
}

/// The UI opens only in a terminal: a pipe gets the usage error at once, and
/// no terminal codes.
#[test]
fn no_command_without_a_terminal_is_a_usage_error() {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
        .env("HOME", home.path())
        .env_remove("XDG_DATA_HOME")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let error: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(error["error"]["code"], "usage");
}

#[test]
fn a_usage_error_names_what_is_valid() {
    for (args, names) in [
        ("verdict", "'verify'"),
        ("work heartbeat list", "`chaperone work list`"),
        ("queue on --ready-cap 3", "`chaperone queue` takes add,"),
        ("queue off", "level, pause"),
        ("jobs get 1", "`chaperone` takes work, queue,"),
        ("reviews get 1", "`chaperone reviews` takes record"),
        ("doctor --skills x", "`chaperone doctor` takes"),
        ("usage report --work 1", "unrecognized subcommand 'usage'"),
        ("work release 1", "'release'"),
        ("merge --work 1 --rating clean", "`chaperone merge` takes"),
        (
            "orchestrate --repo o/r --off",
            "`chaperone orchestrate` takes",
        ),
        (
            "check record --check quality_gate",
            "plan_check, merge_verdict, smoke",
        ),
        (
            "check record --check kept_tests",
            "plan_check, merge_verdict, smoke",
        ),
        (
            "check record --check review_round",
            "plan_check, merge_verdict, smoke",
        ),
        ("queue level auto o/r --ready-cap 3", "'--ready'"),
        ("finding show", "`chaperone finding` takes list, dispute"),
        ("inbox --repo o/r", "`chaperone inbox` takes --json, --live"),
        ("--nope", "`chaperone` takes --db, --format"),
        ("queue level", "<LEVEL> <REPO>"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_chaperone"))
            .args(args.split(' '))
            .output()
            .unwrap();
        let error: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(
            (out.status.code(), &error["error"]["code"]),
            (Some(2), &"usage".into())
        );
        let message = error["error"]["message"].as_str().unwrap();
        assert!(message.contains(names), "{args}: {message}");
        assert!(!message.contains("to pass "), "{args}: {message}");
    }
}
