# Contributing

The bar and the evidence are in
[docs/research/r14-engineering-standards.md](docs/research/r14-engineering-standards.md).
This file is the short version a pull request has to meet. These rules apply to
every PR.

## License

Chaperone is dual-licensed under MIT and Apache-2.0 (`MIT OR Apache-2.0`).
By contributing, you agree that your contribution is available under both
licenses. The texts are in `LICENSE-MIT` and `LICENSE-APACHE`. See
[ADR 0001](docs/decisions/0001-name-license-oss-posture.md).

## Setup

Install the Rust toolchain named in `rust-toolchain.toml` (1.95, the compiler
the startup numbers were measured with). From the repo root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
```

`cargo test --workspace` is acceptable when nextest is not installed. CI runs
nextest. Format with the stable `rustfmt` from that toolchain.

Release builds use thin LTO, `codegen-units = 1`, and stripped symbols. Debug
builds are for the test job. Startup and binary-size budgets apply to release
builds only.

## Rules and what enforces them

Each rule names what checks it. A lens is a review session (`pipelines/prompts/`);
"judgment" means only a person reviewing the PR catches it.

| Rule | Enforced by |
| --- | --- |
| **Comments.** Only these stay: a license header; behavior forced by something outside our control (platform, vendor, protocol); public API docs; an issue link for a constraint the code cannot express. A surprise in our own code gets a rename or a reshape, not a comment. No comment restates the code. | `verify`'s `tidy` step, which commits the cuts it can prove leave the code as it was, before the review (`lean9` has no such step: there only the review looks). A cut it cannot prove goes to the review, which raises one that holds as a `nit`, never a blocking finding. The `report` CI job lists each added `//` line with no issue, URL or doc link and each added `///` on an item that is not `pub`. |
| **Tests.** Each test fails when the behavior breaks and keeps passing when only internals change. A new refusal or branch has a test that fails without it. | The review, by the profile's `[review] test_bar`. The `coverage` CI job for the files it gates (CI plan, below). |
| **Size.** The smallest complete change: the least code that fully meets the goal, with no speculative options, fallbacks or layers and no unrelated cleanup. At most 400 added code lines per PR (`code_lines` in the pipeline); removed lines (`removed_code`) and test files (`[size] tests` in the profile, `test_lines`) are never capped. Past the cap, each part that could be cut or split into its own PR, tests this table does not ask for included, is a finding. Never reach the cap by compressing code, removing checks or dropping behavior: cut what the goal does not need or split a piece that stands alone. | The review is asked, past the cap, what could be cut or split; each `cut:` finding is an `improvement`, which blocks nothing (on lean6 and lean7 it blocks), the PR and the merge page show the size, and `chaperone stats` counts `lanes_over_cap` and `lanes_with_cut_finding`. |

When an agent repeats a mistake whose rule exists here but nothing enforces it,
move the rule up a level: design, then types, then lint, then a test. A rule
that stays only in this file is the last resort.

## Tests a change has to bring

| You touched | The PR includes |
| --- | --- |
| The write function or the predicate evaluator | Branch coverage of that module stays at 100%. The rebuild property still passes. |
| A ledger write path | The crash tests (`SIGKILL` before commit, `SIGKILL` in the commit loop) and the 50-process concurrency test, against that write function. |
| A gate or a pipeline document | A unit pass and a unit fail for the predicate. A validation or CAS refusal writes nothing; a gate denial appends one `gate.denied` and leaves the lane where it was. |
| Spawn, supervise, or the agent argv | A script under the fake agent (`crates/chaperone-fake`) that exits cleanly, and the kill test that records `session.exited` once and does not respawn. |
| An event kind | `docs/events.md` and the enum updated together. The drift test passes. |
| A CLI flag | The `--help` snapshot updated in the same commit. |
| A performance budget | The table in the R14 note updated, with the measurement in the PR. |
| A review prompt, model or lens | `chaperone review eval --repos <clones> --runs 3` with main's build and with the PR's, both `mean`s in the PR. The change is rejected only if its `mean` is 2 or more below main's. |

No test reaches the network (#623). `.cargo/test-runner` puts a `gh`, a `claude` and an `ssh` that fail
first on every test's `PATH`, so a test of a command that calls one brings its own, put before that
`PATH`; a test that sets a whole `PATH` takes `common::bare_path`. The runner also unsets
`CHAPERONE_EXTRA_REVIEWERS`, by which a test would start the machine's real reviewers, and `SSH_CONNECTION`, by which the owner's commands are refused (#682).

No test writes in the user's data folder (#670). The runner sets `HOME` to `test-home`, beside the test's
binary in the build directory, and unsets `XDG_DATA_HOME`, so a chaperone a test starts without `--db`
uses the default ledger there. Tests that run at once share that folder: one that needs files in it sets a
`HOME` of its own.

No test runs as the session that started it (#685). The runner unsets `CHAPERONE_WORK`,
`CHAPERONE_ORCHESTRATOR`, `DAISY_AGENT`, `DAISY_SESSION` and `CLAUDE_CODE_SESSION_ID`, so a test gives the
same result inside a lane's session as outside it; one that needs any of them sets it itself.

A test quotes every path it puts in a shell script (#813): the timer's suite on a Mac builds under
`~/Library/Application Support`, and CI builds the tests under a path with a space too.

The five layers and their time limits:

| Layer | PR budget |
| --- | --- |
| Unit | under 10 s, each test under 50 ms |
| Property (4 properties, 256 cases, seed = commit sha) | under 30 s |
| Crash (2 tests) | under 20 s |
| Concurrency (4 tests, one of them 50 processes × 40 events) | under 30 s, 60 s timeout each |
| Lane (fake agent scripts, each under 2 s, cap 20) | under 30 s |

The whole test job stays under 3 minutes. Crash and concurrency tests do not
run beside each other (nextest `threads-required`).

Property tests pass the clock in. The write function reads the clock only
when none is passed (a CLI command), once the write lock is held. A failing
property prints its seed. Re-run that seed before changing the assertion.

The in-process `verdict_on_head` fixture and a lane script that hits the same
refusal are both required once the engine and the supervisor exist. The
fixture does not need the fake agent. The script does.

## CI plan

Required on every pull request. A red job is a failed PR. `regress` waits on
its bench dependency (#56); the other jobs run now.

| Job | What it runs |
| --- | --- |
| `fmt` | `cargo fmt --all -- --check` |
| `clippy` | `cargo clippy --workspace --all-targets -- -D warnings` |
| `test` | `cargo nextest run --workspace` on Ubuntu (`test (linux)`). Timeout 10 min. |
| `coverage` | llvm-cov. A missed branch or region in `eval`, ledger `write` or `fold` fails the job. In `write` and `fold` a region that is only a `?` is exempt: most propagate a SQLite error no test reaches without fault injection, and the rest propagate a refusal whose own check is gated. Those gates read `chaperone-core`'s tests alone. On a PR the job also prints, per file, the lines the PR adds under `crates/*/src` that no test reaches (the same missed regions and `?` exemption, counting every crate's tests and code reached through the spawned binary), and a total. That report never fails the job. Code only the crash and concurrency tests reach shows in it (they do not run under instrumentation), and so does `chaperone-fake`'s own code: the agent runner clears the fake's environment, so its profile is never collected. |
| `doc` | `cargo doc -p chaperone-core --no-deps` with warnings denied. |
| `deny` | `cargo deny check` (licenses, advisories, bans, sources). |
| `report` | Report only, never fails on what it finds: the comments the PR adds that the Comments rule names, and the `clippy::unwrap_used` count outside test code against `.github/unwrap-count`, warned when it goes up. Not required. |
| `budgets` | Release build. Coarse ceilings: `--version` p50 ≤ 100 ms, open-and-exit p50 ≤ 150 ms, 1,000 full-sync commits ≤ 10 s, one-shot RSS ≤ 32 MiB, on Ubuntu (`budgets (linux)`). Follower p99 ≤ 50 ms joins when the follower exists. Timeout 20 min. |
| `regress` | Linux instruction counts, ≤ +10% against the base branch, on the pipeline hash, `to_ready`, and 100 in-memory appends. |

`test` and `budgets` run on macOS after the merge only, on each commit of `main` (`test (macos)`, 20 min, and
`budgets (macos)`, in `.github/workflows/macos.yml`, #728). They are not required on a pull request: the full suite
runs on a Mac of ours before the merge (#727), and the macOS budgets are measured only after it. A job that
fails on `main` is told to the repo's orchestrator, once per commit. One that never got a machine is not a failure.

Windows is not required. A tag (`v*`) is a separate workflow: the tag matches
`Cargo.toml`, property tests run 10,000 cases, and the workflow publishes two
stripped binaries (`aarch64-apple-darwin`, `x86_64-unknown-linux-musl`) under
15 MiB, SQLite bundled. `cargo publish` is not part of CI.

Product budgets (reference machine, not the hosted runner) live in the R14
note. The ones a release has to meet: startup p50 ≤ 10 ms, one writer ≥ 2,000
commits/s, follower p50 ≤ 5 ms, one-shot RSS ≤ 8 MiB, ≤ 256 KiB per idle lane
in the supervisor. Paste the measured figures into the release notes.

## Versions

Four axes, so a pipeline tweak is not a binary release and a migration is not
a silent CLI break.

| Axis | Rule |
| --- | --- |
| Binary `0.y.z` | A minor bump may break CLI flags. A patch bump must not. 1.0 is the vision's milestone 8, not the first public commit. |
| `PRAGMA user_version` | Older binaries refuse to write. The newer binary is the only migrator. |
| Integration contract | Starts at 0, shared with the event schema ([docs/events.md](docs/events.md)). A removed or renamed field, kind or tool bumps it. A new nullable field does not. |
| Pipeline id + hash | A lane runs the document its id names, as this binary has it. Its stamped hash records the document at claim. lean8 (#650) is the default a claim stamps and is edited in place ([ADR 0004](docs/decisions/0004-pipeline-semantic-hash.md), #244), so a running lane picks up an edited prompt. v19, v20 (#367), v21 and lean1 (#647) and lean2 to lean5 (#648) are no longer embedded; lean6 and lean7 each go once no lane is on it. lean9 (#874) is lean8 without the `tidy` step, for a repo whose spawn profile names it, until #836 decides. Lanes of a pipeline that is gone still read, and `stats` counts all of them but a v19 lane as schema 2. Each was a new id, not the one before edited, because `stats` groups lanes by pipeline id, never by the stamped hash. New claims can move. |

## Docs and decisions

Document a public interface in the same PR that adds it: event kinds in
`docs/events.md`, the pipeline in `pipelines/`, CLI flags in `--help`, and what a command's help does not say in its
paragraph in `docs/cli-contract/`.

An architectural choice that picks among real alternatives gets a file in
`docs/decisions/`, with the alternatives and the evidence. Research notes in
`docs/research/` stay the evidence. Link them. Don't paste them into the ADR.

A new ADR or research note takes the number of the issue it comes from, not the
next free one: `docs/decisions/0080-<slug>.md`, `docs/research/r80-<slug>.md`.
CI checks it against the branch name. Migrations stay sequential: two lanes that
add one conflict on `MIGRATIONS`, and the second to merge renumbers
([ADR 0080](docs/decisions/0080-numbered-files-take-the-issue-number.md)).

## Dependencies

Name a new dependency in the PR: what it is for, and what licenses it pulls in.
`cargo deny` has to pass. Adapters ship in this repo. A lane does not download
code at start.

## Commits

Short subject, plain language, one change. No attribution trailer and no
`Co-Authored-By`.
