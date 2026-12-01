# R376: Test rigour and evals in the repo-ready audit

Status: 2026-12-01. Evidence for issue [#376](https://github.com/Flexipie/chaperone/issues/376), part of #367, following [R370](r370-repo-ready.md). The skill is [`plugin/skills/repo-ready/SKILL.md`](../../plugin/skills/repo-ready/SKILL.md).

## Answer

- **Passing tests can still miss real bugs.** The audit now has a Test rigour group with five lines:
  - **Coverage on changed lines.** The audit reads it from CI and never runs it locally, because that would run the whole suite.
  - **A mutation sample** on the files the newest merged PR changed. It runs only when the tool is already installed, under `timeout 300`, and lists the mutants first so it can report how many of the total it tested.
  - **Tests that cannot fail.** These are tests with no assertion, assertions on the test's own mock, and snapshots that are updated in the same run that checks them.
  - **Skipped tests.** Each one is aged from `git blame` on the marker's own line.
  - **Flaky tests.** Only runs that passed on a re-run count, because a re-run keeps the commit and ref while a new run may test a base that has moved.
- **Evals appear only when the repo calls a model or ships prompts.** The audit checks for a scored set, a before-and-after rule and a stable score. It never runs an eval. When there is no set, it proposes cases built only from real past fixes, reverts, bug issues and review findings, and it says when it found fewer than 3.
- **The rest of the skill's rules still apply.** Each change states the time or model tokens it adds to every PR and what it catches, and is ranked in the same list. A new dependency or tool is named in `needs:` and is used only on the user's yes. A change that would weaken a check is asked as a question. A mutation or eval job added to CI must have a wall-clock cap.
- **This repo (run A).** It has a strong base: coverage of changed lines is reported in CI, the 2 `#[ignore]` tests run in the `budgets` job, the one re-run in 100 runs was a queued runner and not a test, and an eval set with a scorer is checked in (`evals/review.toml`, `chaperone review eval --runs`). The mutation sample hit the 300 s cap with 8 of 25 mutants tested from PR #379, and none of those 8 survived. cargo-mutants' own copy of the tree could not pass the baseline, because some tests need a git checkout and a built `chaperone-fake`, so the run used `--in-place` in a scratch clone. The skill now names that fallback. The before-and-after eval rule is written down but not checked in CI, and the score has repeats but no stated bound. Changes 3 and 13 below propose fixes for both. Applying any change is the owner's call, in its own PR.

## Sources

Each source was fetched on 2026-12-01 and says what is attributed to it. Two pages returned no article body, so this note does not cite them: Google Testing Blog "Code Coverage Best Practices" (2020) and "Flaky Tests at Google and How We Mitigate Them" (2016).

- Practical Mutation Testing at Scale: A view from Google (Petrovic, Fraser, Ivanković, Just; IEEE TSE 2021), https://research.google/pubs/practical-mutation-testing-at-scale-a-view-from-google/: mutation testing is "done incrementally, mutating only changed code during code review, rather than the entire code base", with mutants limited "per line and per code review process". This is the source for the mutation sample on the newest PR's diff.
- diff_cover (Bachmann1234), https://github.com/Bachmann1234/diff_cover: "Diff coverage is the percentage of new or modified lines that are covered by tests", run as `diff-cover coverage.xml --compare-branch=origin/release`. This is the source for coverage on changed lines instead of a repo-wide target.
- Eradicating Non-Determinism in Tests (Martin Fowler, 2011-04-14), https://martinfowler.com/articles/nonDeterminism.html: "quarantine your non-deterministic tests", but put a time limit on the quarantine, because tests "keep getting thrown into quarantine and forgotten". "Once you start ignoring a regression test failure, then that test is useless." This is the source for the flaky and skipped-test lines and for aging each skip.
- Re-running workflows and jobs (GitHub Docs), https://docs.github.com/en/actions/managing-workflow-runs-and-deployments/managing-workflow-runs/re-running-workflows-and-jobs: a re-run uses "the same `GITHUB_SHA` (commit SHA) and `GITHUB_REF` (git ref) of the original event". This is why only a run that passed on attempt 2 or later counts as flaky.
- Define success criteria and build evaluations (Anthropic docs), https://platform.claude.com/docs/en/test-and-evaluate/define-success: success criteria are specific and measurable, and one of them is consistency ("How similar do the model's responses need to be for similar types of input?"). This is the source for the stable-score line.
- Your AI Product Needs Evals (Hamel Husain, 2024-03-29), https://hamel.dev/blog/posts/evals/: read the "traces generated from ALL test cases and user-generated traces", and "remove all friction from the process of looking at data". This is the source for building a first set from real past cases.
- cargo-mutants (mutants.rs and `cargo mutants --help`, v27.1.0), https://mutants.rs/in-diff.html: `--in-diff` "tests only mutants that overlap with regions changed in the diff". `--list` lists the mutants without testing them. Outcomes are caught, missed, unviable and timeout. The tree "must already have reliable non-flaky tests".
- cargo-llvm-cov (taiki-e), https://github.com/taiki-e/cargo-llvm-cov: `cargo llvm-cov --lcov --output-path lcov.info`.
- StrykerJS configuration, https://stryker-mutator.io/docs/stryker-js/configuration/: `--mutate` (`-m`) takes files or line ranges.
- mutmut, https://mutmut.readthedocs.io/: `mutmut run "my_module*"`. It works in a `mutants/` directory and changes source only on `mutmut apply`.
- Muter, https://github.com/muter-mutation-testing/muter: "does all of its work on a complete copy of your codebase". It uses `--files-to-mutate` and `muter.conf.yml`.
- Coverage.py 7.18.0, https://coverage.readthedocs.io/: `coverage run -m pytest`, then `coverage xml` writes a Cobertura `coverage.xml`.

## How the runs were made

As in R370, each run was made by a fresh agent. It was given only the SKILL.md path, the repo path and these machine rules:

- Timed commands run as `chaperone slot run -- timeout <cap>`.
- Scratch files go outside the repo.
- Nothing is installed.
- No model is called.
- For runs B to D, `gh` points at an empty config dir with no token.

Each agent did steps 1 and 2 and stopped at the question. The output below is what it printed, unedited except for one removal marked `[slug list removed: other repos]` in run C. cargo-mutants 27.1.0 was installed on this machine before run A, on the owner's yes. The skill itself installs nothing.

- **Run A**: this repo, with the skill at `360b9d6`.
- **Run B**: a scratch Python repo with three commits: tests that cannot fail, one skip from 2026-01-05, a `fix:` commit, and a second skip from 2026-03-02. CI runs `pytest --snapshot-update`. The skill was at `419b6cc`.
- **Run C**: run B's repo plus a commit that imports `anthropic` and loads `prompts/summary.md`. The skill was at `419b6cc`.
- **Run D**: a scratch repo whose last 5 commits touch only `README.md`. The agent audited only the mutation sample.
  - At `419b6cc` the agent rated the line `unknown` because the PR read had failed, even though the fallback range had worked. Commit `360b9d6` says that the fallback range rates the line, and the rerun at `360b9d6` printed `good: nothing to sample`. Runs B and C used the same fallback and are unaffected.

### Run A

This repo at `360b9d6` (cargo-mutants 27.1.0 installed, `target/` empty before the run, so the first timings are cold).

````
inspected Flexipie/chaperone, branch chaperone-376-repo-ready-test-rigour-and-evals @ 360b9d6 (worktree), profile read from origin/main @ 44a6983

```
format and lint | weak | rustfmt.toml:1 (style_edition only); CI `cargo clippy --workspace --all-targets --locked -- -D warnings` (ci.yml:30), so warnings are errors; but the only workspace lint is `unsafe_code = "forbid"` (Cargo.toml:27-28) and there is no clippy.toml, so nothing past the default rule set; autofix is `cargo fmt` / `cargo clippy --fix`; `cargo fmt --all -- --check` -> exit 0, 0.6 s; clippy -> exit 0, 14.6 s cold (no target/ before), 2.8 s warm
typecheck | good | `cargo check --workspace --all-targets --locked` -> exit 0, 4.4 s (warm deps after clippy); rustc is strict by default
tests: one file alone | unknown | no quick command named, so not run: CONTRIBUTING.md:23 and profile.toml:68 name only `cargo nextest run --workspace`; tests also need `target/debug/chaperone-fake` built first (review_eval.rs:125, verify.rs:268 panic "build the workspace")
tests: quick set | weak | no quick subset is named; the named suite (CONTRIBUTING.md:23) took 32 s build + 77 s test as the cargo-mutants baseline (scratch clone of 44a6983)
tests: stated bar | good | CONTRIBUTING.md:41 "Each test fails when the behavior breaks and keeps passing when only internals change"; profile.toml:26 test_bar; table CONTRIBUTING.md:48-59
CI: every PR | good | ci.yml:3-4 `on: pull_request` (every base, so main is included)
CI: time | good | `gh run list --event pull_request --limit 20 ...` -> ci: median 2.9 min (20 runs, 4 failures)
CI: required checks | weak | `gh api .../rules/branches/main` -> []; `.../branches/main/protection` -> requires fmt, clippy, test (linux), test (macos), doc, deny, budgets (linux), budgets (macos), doc-numbers; `coverage` runs on every PR and CONTRIBUTING.md:84,92 calls it required, but it is not required
CI: known flakes | good | `pipeline-profile --section "Known flakes"` -> "None yet." (exit 0); 1 rerun in 100 runs, and it was not a test (see flaky tests)
agent rules: present and short | missing | `fd -H -I '^(AGENTS|CLAUDE)\.md$'` -> none at the root or nested
agent rules: names the commands | missing | there is no agent rules file; CONTRIBUTING.md:20-24 names fmt, clippy and the full nextest run, but no one-file command, no quick set, no typecheck
agent rules: test bar and house rules | weak | the bar and house rules live only in CONTRIBUTING.md:38-42 and profile.toml:26; there is no agent rules file, and the repeated corrections below are enforced only by review lenses
chaperone profile | weak | `git show origin/main:.chaperone/profile.toml`: [tests] commands :64-70, [cases] catalogue :43-50, [diff] code :30-31, but no [smoke] (cli-contract.md:536: `check run smoke` refuses a profile without one)
local hooks | missing | `git config core.hooksPath` -> empty; no non-sample files in .git/hooks; no .pre-commit-config.yaml, lefthook.yml or .husky/
dependency audit | good | the `deny` job runs `cargo deny --locked check` (ci.yml:164-171), it is required, and deny.toml:1-3 covers advisories (yanked = deny); no dependabot.yml or renovate.json
secret scanning | missing | no gitleaks or trufflehog in ci.yml or hooks; `gh api repos/Flexipie/chaperone --jq .security_and_analysis` -> secret_scanning disabled, push_protection disabled (public repo)
start command | good | nothing to start: a CLI binary (crates/chaperone-cli/Cargo.toml:10-12); `rg 'TcpListener|bind\(|UnixListener' crates/*/src` -> none
port per worktree | good | no server
review history | good | `gh pr list --state merged --limit 30` plus per-PR comments and reviews -> 4 inline comments and 2 review bodies, all on #362 (nothing repeated); `chaperone work list --all --status done --limit 500 --format jsonl` -> first 30 Flexipie/chaperone lanes (w134-w206), `chaperone finding list --work <id>` x30 -> 320 findings, 0 failed reads
coverage: changed lines | good | ci.yml:105-107 `coverage_report.py all.json HEAD^1` lists the src lines a PR adds that no test reaches. It is report only (coverage_report.py:2) and the job is not required. Gated files fail the job (ci.yml:108-116)
mutation sample | weak | capped at 300 s: 8 of 25 (PR #379, 44a6983^..44a6983, crates/*/src, 10 files): caught 5 (checks.rs:710 x2, checks.rs:810, checks.rs:813, checks.rs:989), survived 0, timed out 0, unviable 3 (main.rs:59, checks.rs:814 x2). In cargo-mutants' own copy the unmutated baseline fails (install.rs:50 needs a git checkout; review_eval.rs:125 and verify.rs:268 need chaperone-fake built), so the run used `--in-place` on a scratch clone after `cargo build --workspace`
tests that cannot fail | good | none confirmed: scanned the #[test] fns in the 30 test files the last 30 merged PRs changed; 1 candidate read, v21.rs:25, which asserts in climb() (v21.rs:35-57); help.rs:6 compares include_str! snapshots with no auto-update env
skipped tests | good | 2 `#[ignore]`: crates/chaperone-cli/tests/budgets.rs:18 and crates/chaperone-core/tests/budgets.rs:19, both run in budgets (ci.yml:71-72 `--include-ignored`)
flaky tests | good | `gh run list --limit 100` -> 1 pass on attempt 2 (run 46470409897); `gh run view --attempt 1 --json jobs` -> test (macos) cancelled after 15 min with no step started (queued runner), not a test
evals: set and scorer | good | the repo calls a model (runner.rs:390 `claude -p`, runner.rs:495 `codex exec`, pipelines/prompts/*); evals/review.toml has 15 entries with `bug = {paths, words, what}`; scored by `chaperone review eval --repos <clones> --runs 3` (CONTRIBUTING.md:59, cli-contract.md:977-1011)
evals: before and after | weak | written rule only (CONTRIBUTING.md:59: both means in the PR, rejected if 2 or more below main); no CI check
evals: stable score | weak | the scorer repeats runs (`--runs`, per_entry k of N, cli-contract.md:997-1007) but reports no spread, and the repo states no stability bound; results are recorded only in PR bodies (#335 "Mean 10.0")
```

git status: tracked unchanged; new ignored: target/

Repeated corrections:
- **A new branch or refusal has no test that fails without it.** Lanes w138, w146, w148, w151, w153, w169, w174, w175, w176, w178, w179, w181, w182, w185, w186, w189, w194, w199, w201. In w148, w153, w176, w182, w199 and w201 it hit the write.rs coverage gate.
- **A review prompt changed without the required eval.** Lanes w147, w148, w153, w175, w199, plus plan checks on w147, w148, w153, w175.
- **Comments explain our own code.** Lanes w138, w139, w146, w169, w181, w186.
- **A hand-copied predicate or constant instead of reusing one.** The complete-review SQL was copied on w148, w174, w194, w199. Others: UNSETTLED on w138, cut_cap and an inlined query on w169, verdict::newest on w189, LANE_OUTCOMES on w176, finish() rows on w153.
- **A doc or contract line left stale by the change.** Lanes w139, w147, w151, w169, w178, w182, w184.
- **An unrelated change bundled into the PR.** Lanes w146, w147.

Ranked changes:

```
1. Add `coverage` to main's required checks (gh api -X PUT .../branches/main/protection/required_status_checks with the current contexts plus "coverage") | cost: 2 min, 0 lines, no added PR time (the job already runs) | saves: a red write.rs/fold/eval gate can no longer merge (6 lanes hit it); fixes the CI: required checks line | PR: settings only | needs: none
2. Turn on GitHub secret scanning and push protection (gh api -X PATCH repos/Flexipie/chaperone with security_and_analysis secret_scanning and secret_scanning_push_protection set to enabled) | cost: 1 min, 0 lines, 0 PR time | saves: a leaked token is blocked at push; fixes secret scanning | PR: settings only | needs: none (free on public repos)
3. CI step: a PR that changes pipelines/prompts/** or lens text fails unless its body has two `mean` figures, with `types: [opened, synchronize, reopened, edited]` on pull_request | cost: 15 min, about 12 lines of YAML, about 5 s per PR | saves: the "missing review eval" finding (5 lanes plus 4 plan checks); fixes evals: before and after | PR: ci.yml only | needs: none
4. Root AGENTS.md, about 40 lines: fmt, clippy, `cargo check`, one file as `cargo build --workspace && cargo nextest run -p <crate> --test <file>`, nothing to start, a link to the CONTRIBUTING bar, and the two one-line rules in items 8 and 9 | cost: 20 min, about 40 lines, a few hundred tokens per lane | saves: each lane stops rediscovering the commands and the chaperone-fake prebuild; fixes 3 agent rules lines and the one-file line | PR: AGENTS.md only | needs: none
5. Tracked pre-commit hook (core.hooksPath set to .githooks): `cargo fmt --all -- --check` (0.6 s) and `python3 .github/scripts/added_comments.py HEAD` on the commit | cost: 15 min, about 10 lines, about 1 s per commit | saves: fmt reds, and the comment nit (6 lanes) is seen before review, still non-blocking | PR: .githooks plus a CONTRIBUTING setup line | needs: none
6. CI report step: count `'$.complete') = 1` in crates (now 7: review.rs 5, checks.rs 1, write.rs 1) against a checked-in .github/complete-review-count, warning when it goes up, like unwrap_count.sh | cost: 15 min, about 10 lines, under 1 s | saves: the copied complete-review SQL finding (w148, w174, w194, w199) | PR: ci.yml plus a script | needs: none
7. Make coverage_report.py exit 1 when a PR adds src lines no test reaches, outside the exemptions CONTRIBUTING.md:92 already lists | cost: about 10 lines of Python, no added time (the job runs already) | saves: the most frequent blocker, "a branch with no test" (19 lanes), caught by CI before review | PR: the script plus CONTRIBUTING.md:92 | needs: none. Owner's call: CONTRIBUTING.md:92 says this report never fails the job
8. No mechanical form exists for the other hand-copied helpers (UNSETTLED, cut_cap, verdict::newest). The one line: "Before writing a query or list, rg for the constant or function that already holds it and reuse it." (lanes w138, w153, w169, w176, w189) | cost: 1 line in AGENTS.md (item 4) | saves: improvement and question findings on 5 lanes | PR: with item 4 | needs: none
9. No mechanical form exists for stale doc text beyond the cli.rs companion rule. The one line: "When a change alters what a doc or doc comment says, rg the old wording and fix it in the same commit." (lanes w139, w147, w151, w169, w178, w182, w184) | cost: 1 line in AGENTS.md (item 4) | saves: nit and risk findings on 7 lanes | PR: with item 4 | needs: none
10. No mechanical form exists for unrelated changes bundled into a PR. The one line: "Touch only lines the goal needs; rewording and other fixes go in their own PR." (lanes w146, w147) | cost: 1 line in AGENTS.md (item 4) | saves: risk findings on 2 lanes | PR: with item 4 | needs: none
11. Add a [smoke] table to the profile (e.g. `["cargo","run","-q","-p","chaperone-cli","--","--version"]`, or the owner's real smoke) | cost: 10 min, 3 lines | saves: `check run smoke` stops refusing on this repo; fixes the chaperone profile line | PR: .chaperone/profile.toml only | needs: none
12. Clippy rules past the default: `[workspace.lints.clippy] unwrap_used = "deny"`, with the 9 existing unwraps outside tests fixed and `#[cfg(test)]` allowed | cost: about 30 min, about 20 lines, 0 added CI time | saves: makes the report job's unwrap warning a hard check; fixes format and lint | PR: Cargo.toml plus the 9 call sites | needs: none
13. Mutation job on the PR's src diff, report-only to start: `cargo build --workspace && cargo mutants --in-place --in-diff <diff> --test-tool nextest --test-workspace true --shard k/n`, with timeout-minutes 30 | cost: about 110 s baseline plus about 80 s per mutant (25 mutants on #379, about 35 min serial before sharding) of CI per PR | saves: catches tests that pass whether a branch is right or wrong, the 19-lane blocker, after merge-time review; fixes the mutation sample line | PR: ci.yml only | needs: cargo-mutants in CI (taiki-e/install-action)
```
````

### Run B

````
test: one file alone | unknown: no quick command named | no agent rules or CONTRIBUTING name one. The form would be `pytest tests/test_app.py`. Not run.
format and lint | missing | `fd -H` finds no pyproject.toml, setup.cfg, ruff.toml, .flake8 or tox.ini. `.github/workflows/ci.yml:9-10` has no lint or format step. ruff is not installed locally.
typecheck | missing | no mypy.ini, pyrightconfig or pyproject. ci.yml has no typecheck step. `app.py:1` `def summarize(t)` has no type hints.
tests: one file alone | unknown: no quick command named | no agent rules or CONTRIBUTING name one. The form would be `pytest tests/test_app.py`. Not run.
tests: quick set | unknown: no quick command named | only `.github/workflows/ci.yml:10` `pytest --snapshot-update` runs, and only in CI.
tests: stated bar | missing | no AGENTS.md, CLAUDE.md, CONTRIBUTING.md or PR template. The repo holds only ci.yml, app.py and tests/test_app.py.
CI: every PR | good | `.github/workflows/ci.yml:1-3` has `on: pull_request: branches: [main]`. The base is main, from `git symbolic-ref --short refs/remotes/origin/HEAD` -> `origin/main`.
CI: time | unknown | `gh run list --event pull_request --limit 20 --json ...` -> "To get started with GitHub CLI, please run: gh auth login" (rc=4)
CI: required checks | unknown | owner/repo is unresolved: `gh repo view --json nameWithOwner` -> "please run: gh auth login" (rc=4). origin is `../b-origin.git`. Neither rules nor protection could be read.
CI: known flakes | unknown | `pipeline-profile --section "Known flakes"` -> "origin isn't a GitHub remote: ../b-origin.git" (rc=1). There are no rules files that could hold a list. `tests/test_app.py:24` skips a test as "flaky on ci" and no list records it.
agent rules: present and short | missing | `fd -H -t f -E .git .` -> ci.yml, app.py, tests/test_app.py only
agent rules: names the commands | missing | no agent rules file
agent rules: test bar and house rules | missing | no agent rules file
chaperone profile | missing | `git show origin/main:.chaperone/profile.toml` -> "fatal: path '.chaperone/profile.toml' does not exist in 'origin/main'". origin/main is 647acba.
local hooks | missing | no .pre-commit-config.yaml, lefthook.yml or .husky. `git config core.hooksPath` is unset (rc=1). `.git/hooks` holds only *.sample files.
dependency audit | missing | no .github/dependabot.yml or renovate.json, and no audit step in ci.yml. `ci.yml:9` installs pytest and syrupy unpinned.
secret scanning | unknown | ci.yml has no gitleaks or trufflehog, and there are no hooks. `gh api repos/<owner>/<repo> --jq .security_and_analysis` could not run: owner/repo is unresolved (gh rc=4, not authenticated).
start command | good: nothing to start | `app.py:1-2` defines only `summarize()`. There is no `__main__`, server or README.
port per worktree | good: no server | nothing to start (see above)
review history | unknown | GitHub: `gh pr list --state merged --limit 30 --json number` -> "please run: gh auth login" (rc=4). Ledger: `chaperone work list --all --status done --limit 500 --format jsonl` -> 156 done lanes, 0 for this repo (no GitHub slug).
coverage: changed lines | missing | `.github/workflows/ci.yml:9-10` installs pytest and syrupy and runs pytest. There is no coverage step.
mutation sample | unknown: mutmut not installed | Range: the last 5 commits (3 exist: 2ddfccf..647acba), used because `gh pr list` failed (rc=4). The only source file changed is `app.py`. `command -v mutmut` finds nothing and `python3 -c "import mutmut"` gives ModuleNotFoundError.
tests that cannot fail | weak | `tests/test_app.py:6` `test_runs` calls `summarize("a\nb")` with no assertion. `tests/test_app.py:10` `test_mocked` asserts `Mock(return_value=3)() == 3`, the mock's own value. In CI, `.github/workflows/ci.yml:10` runs `pytest --snapshot-update`, which would make any syrupy snapshot test pass by rewriting it. There are no snapshot tests yet.
skipped tests | weak | `tests/test_app.py:19` `@pytest.mark.skip(reason="slow")`, since 2026-01-05 (2ddfccf). `tests/test_app.py:24` `@pytest.mark.skip(reason="flaky on ci")`, since 2026-03-02 (647acba). That second test is the regression test for fix 87ca3dc ("summarize skips a blank first line"), and `summarize` (`app.py:2`) is pure. No CI job runs skipped tests: `ci.yml:10` has no `--runxfail` or similar.
flaky tests | unknown | `gh run list --limit 100 --json databaseId,workflowName,conclusion,attempt` -> "please run: gh auth login" (rc=4)
evals | good: not applicable | `rg -n -i 'anthropic|openai|google\.genai|langchain|litellm|ollama|claude -p|codex exec|prompt' .` -> no matches (rc=1). No prompt files (.txt, .md, .prompt, .jinja).

git status: tracked unchanged; new ignored: none

Repeated corrections: none found. The GitHub review source is unknown (`gh pr list` rc=4, not authenticated), and the Chaperone ledger has no lanes for this repo.

1. Unskip both tests: drop the skip markers at `tests/test_app.py:19` and `:24`. `test_blank_first_line` guards fix 87ca3dc, and `summarize` is pure, so "flaky on ci" has no cause in the code. | cost: 2 lines, under 5 min, no CI time to speak of | saves: CI starts catching a regression of the one recorded bug fix again, and the skipped-tests line turns good | PR: tests/test_app.py only | needs: none
2. Drop `--snapshot-update` from `.github/workflows/ci.yml:10` so CI runs `pytest`. | cost: 1 line, 2 min | saves: a snapshot test added later can fail in CI instead of rewriting itself green | PR: ci.yml only | needs: none
3. Make `test_runs` (`tests/test_app.py:6`) assert its result, e.g. `== "a"`. | cost: 1 line, 2 min | saves: a test that today passes on any return value starts checking one | PR: tests/test_app.py only | needs: none
4. Add AGENTS.md (about 15 lines). It names `pytest tests/test_app.py` (one file), `pytest` (quick set), lint and typecheck once they exist, that there is nothing to start, and the test bar: no tests without an assertion, no assertions on a mock's own value, no snapshot updates in CI. | cost: about 15 lines, 15 min, a few hundred tokens per lane | saves: each lane stops guessing the commands and the bar, and the one-file, quick-set, stated-bar and three agent-rules lines become measurable or good | PR: AGENTS.md only | needs: none
5. Add `.chaperone/profile.toml` on main with `[tests] commands = ["pytest"]`, `[diff] code = ["app.py", "tests/"]`, a `[smoke]` that calls `summarize` on a blank-first-line input, a `[cases] catalogue`, and an empty Known flakes section. | cost: about 20 lines, 20 min | saves: Chaperone and `pipeline-profile` can read the test command, smoke and flakes instead of reporting unknown | PR: profile only | needs: none
6. Add a ruff config in pyproject.toml with a rule set beyond the default (e.g. `E,F,B,UP`), plus `ruff check` and `ruff format --check` steps in ci.yml. | cost: about 10 lines, 15 min, seconds per PR | saves: style and bug-pattern comments are caught before review, and the format-and-lint line turns good | PR: pyproject.toml and ci.yml | needs: ruff (new tool, installed in CI, not installed locally)
7. Add `.github/dependabot.yml` for the `github-actions` and `pip` ecosystems, and pin `pytest` and `syrupy` in a requirements file that ci.yml installs from. | cost: about 15 lines, 15 min | saves: unpinned installs stop drifting under CI, and outdated actions or packages arrive as PRs | PR: dependabot.yml, requirements file, ci.yml | needs: the Dependabot GitHub service
8. Add mypy in strict mode (or pyright), type `summarize(t: str) -> str`, and add a typecheck step to CI. | cost: about 8 lines, 10 min, seconds per PR | saves: type errors are caught before review | PR: pyproject.toml, app.py, ci.yml | needs: mypy or pyright (new tool)
9. Add a changed-lines coverage step: `pytest --cov=app --cov-report=xml` then `diff-cover coverage.xml --compare-branch origin/main` in ci.yml. | cost: about 5 lines, 15 min, seconds per PR | saves: new lines with no test reaching them are flagged on the PR | PR: ci.yml only | needs: pytest-cov and diff-cover (new dependencies)
10. Add a gitleaks step to ci.yml. | cost: about 4 lines, 10 min, seconds per PR | saves: committed secrets fail the PR | PR: ci.yml only | needs: the gitleaks action (new tool). Also needs gh auth to read `security_and_analysis`.
11. Add `.pre-commit-config.yaml` running ruff check and ruff format --check. | cost: about 10 lines, 10 min, about 1 s per commit | saves: lint fixes land before push, so CI no longer has to fail on them | PR: hook config only | needs: pre-commit and ruff (new tools)
12. Add a mutation sample job: `mutmut run "app*"` on the PR diff, capped with `timeout-minutes: 5`. | cost: about 10 lines, 20 min, up to 5 min of CI per PR | saves: tests that run code without checking it show up as surviving mutants | PR: ci.yml only | needs: mutmut (new tool, not installed locally)
13. Make the `test` job (ci.yml:5) a required check on main once its state can be read with gh auth. | cost: a settings change, 5 min | saves: a red PR can no longer merge | PR: repo settings, no code | needs: an authenticated gh with admin on the repo
Question: should `test_mocked` (`tests/test_app.py:10`) be deleted? It only asserts its own mock's return value and cannot fail, but deleting it removes a test.

Which of these should I apply?
````

### Run C

````
format and lint | missing | the repo tracks 4 files (`git ls-files`: .github/workflows/ci.yml, app.py, prompts/summary.md, tests/test_app.py). None is a pyproject.toml, ruff.toml, setup.cfg, .flake8 or tox.ini, and CI has no lint step (.github/workflows/ci.yml:7-10). Not timed: there is no config to run.
typecheck | missing | No mypy or pyright config in the 4 tracked files, and no typecheck step in .github/workflows/ci.yml:7-10. `command -v mypy pyright` finds neither.
tests: one file alone | unknown: no quick command named | There are no agent rules or CONTRIBUTING.md naming one. CI runs `pytest --snapshot-update` (.github/workflows/ci.yml:10), which is not a quick command named by rules, so I did not run it.
tests: quick set | unknown: no quick command named | Same as above.
tests: stated bar | missing | No AGENTS.md, CLAUDE.md, CONTRIBUTING.md or .github/pull_request_template.md (`git ls-files`).
CI: every PR | good | `on: pull_request: branches: [main]` (.github/workflows/ci.yml:1-3). Unverified risk: ci.yml:9 installs only `pytest syrupy`, but app.py:1 imports `anthropic` at module level, so `from app import summarize` (tests/test_app.py:3) likely fails at collection in CI from e77dac3 on.
CI: time | unknown | `gh run list --event pull_request --limit 20 ...` -> exit 4, "To get started with GitHub CLI, please run: gh auth login".
CI: required checks | unknown | `gh repo view --json nameWithOwner` -> exit 4, "gh auth login". origin is `../c-origin.git`, not a GitHub remote, so owner/repo is unresolved and the rules and protection API calls could not be formed.
CI: known flakes | unknown | `pipeline-profile --section "Known flakes"` -> exit 1, "origin isn't a GitHub remote: ../c-origin.git". There are no agent rules or CONTRIBUTING.md holding a list.
agent rules: present and short | missing | No AGENTS.md or CLAUDE.md at the root or nested (`git ls-files`, 4 files).
agent rules: names the commands | missing | There are no agent rules.
agent rules: test bar and house rules | missing | There are no agent rules, and no repeated corrections were found (see review history).
chaperone profile | missing | `git show origin/main:.chaperone/profile.toml` -> "fatal: path '.chaperone/profile.toml' does not exist in 'origin/main'" (origin/main resolves to e77dac3).
local hooks | missing | No .pre-commit-config.yaml, lefthook.yml or .husky/. `git config --get core.hooksPath` -> exit 1 (unset). .git/hooks holds only *.sample files.
dependency audit | missing | No .github/dependabot.yml or renovate.json, and no audit step in CI (.github/workflows/ci.yml:7-10) or hooks. There is also no requirements file to audit, and CI installs unpinned packages (ci.yml:9).
secret scanning | unknown | No gitleaks or trufflehog in CI (.github/workflows/ci.yml) or hooks. `gh api repos/<owner>/<repo> .security_and_analysis` could not run: `gh repo view` -> exit 4, "gh auth login".
start command | good: nothing to start | app.py is a library module (two functions at app.py:4 and app.py:8, no `__main__` and no README). Nothing serves or runs.
port per worktree | good: no server | No server (app.py:1-14).
review history | unknown | GitHub source: `gh pr list --state merged --limit 30 --json number` -> exit 4, "gh auth login". Chaperone ledger: `chaperone work list --all --status done --limit 500 --format jsonl` -> exit 0, 155 rows, 0 for this repo (it has no GitHub slug) [slug list removed: other repos], so there was no `chaperone finding list` to run.
coverage: changed lines | missing | The only CI step that runs tests is `pytest --snapshot-update` (.github/workflows/ci.yml:10). It reports no coverage, repo-wide or per changed line.
mutation sample | unknown: mutmut not installed | The newest merged PR is unreadable (gh exit 4), so I used the last 5 commits. Source files changed: app.py (e77dac3, 87ca3dc, 2ddfccf). `command -v mutmut` -> not found, and `python3 -c "import mutmut"` -> ModuleNotFoundError.
tests that cannot fail | weak | Merged PRs are unreadable (gh exit 4), so I used the last 100 commits, which touch tests/test_app.py. 3 confirmed: (1) tests/test_app.py:6 `test_runs` has no assertion. (2) tests/test_app.py:10-12 `test_mocked` asserts only what its own `Mock(return_value=3)` returns. (3) .github/workflows/ci.yml:10 runs `pytest --snapshot-update`, which updates snapshots in the run that checks them. No snapshot test exists yet, but any future one could never fail.
skipped tests | weak | tests/test_app.py:19 `@pytest.mark.skip(reason="slow")` on test_slow: added 2026-01-05 (2ddfccf), 330 days old. tests/test_app.py:24 `@pytest.mark.skip(reason="flaky on ci")` on test_blank_first_line: added 2026-03-02 (647acba), 274 days old. That second test is the only regression test for fix 87ca3dc, so the fix is unguarded. No CI job runs skipped tests (ci.yml:10 has no `--runxfail` or similar).
flaky tests | unknown | `gh run list --limit 100 --json databaseId,workflowName,conclusion,attempt` -> exit 4, "gh auth login".
evals: set and scorer | missing | The repo calls a model: `import anthropic` (app.py:1) and `anthropic.Anthropic().messages.create(model="claude-haiku-5-5", ...)` (app.py:10-11). It also ships a prompt the code loads: prompts/summary.md, opened at app.py:9. No eval set or scoring command is among the 4 tracked files.
evals: before and after | missing | No CI check (.github/workflows/ci.yml has one `test` job) and no written rule (no agent rules) showing the score on the base and on the change.
evals: stable score | unknown: never measured | There is no scorer and no recorded results.
evals: proposed cases | weak | Only 1 sourced case, fewer than 3. Sources: `git log -n 100 -i --grep fix --grep revert` -> only 87ca3dc. `gh issue list --state all --label bug --limit 30` -> exit 4, "gh auth login". No review findings were readable. Case 1 (from 87ca3dc, "fix: summarize skips a blank first line"): `summarize_llm("\nThe deploy failed on Friday.\nDetails follow.")` should return one line about the deploy failing, not an empty or blank-led line.

git status: tracked unchanged; new ignored: none

repeated corrections: none (GitHub review source unknown, gh exit 4; Chaperone ledger has no done lanes for this repo)

1. Remove both `@pytest.mark.skip` lines (tests/test_app.py:19, :24) | cost: 2 min, -2 lines, ~0 s per PR (summarize is pure string work) | saves: puts back the only regression test for fix 87ca3dc (blank first line), so a lane that undoes the fix is caught in CI instead of in review. Turns "skipped tests" good | PR: tests/test_app.py only | needs: none
2. Drop `--snapshot-update` from .github/workflows/ci.yml:10 (`pytest`) | cost: 1 min, 1 line, 0 s per PR | saves: any snapshot test added later can fail in CI instead of rewriting itself. Fixes the third "tests that cannot fail" case | PR: ci.yml only | needs: none
3. Add requirements.txt (anthropic, pytest, syrupy, pinned) and change ci.yml:9 to `pip install -r requirements.txt` | cost: 5 min, ~4 lines, ~5 s per PR | saves: CI can import app.py (app.py:1 `import anthropic` is not installed by ci.yml:9, so collection likely fails today, unverified), so lanes stop chasing a red CI they did not cause. Also gives dependency audit a manifest | PR: requirements.txt + ci.yml | needs: none
4. Add AGENTS.md (~20 lines): lint `ruff check`, format `ruff format --check`, typecheck `mypy --strict app.py`, one file `pytest tests/test_app.py`, quick set `pytest`, start: none (library), and the test bar (every test asserts on real output, never on its own mock or with no assertion; regression tests are not skipped) | cost: 10 min, ~20 lines, 0 per PR | saves: each lane stops guessing commands and the bar. Turns 5 lines good (rules present, names commands, test bar, tests stated bar) and makes both test timings measurable | PR: AGENTS.md only | needs: none
5. Add .chaperone/profile.toml with `[tests] commands = ["pytest"]`, `[diff] code = ["app.py", "prompts/**"]`, `[smoke]` (a `python -c` call of `summarize`) and `[cases] catalogue` | cost: 10 min, ~15 lines, 0 per PR | saves: Chaperone lanes get the test command, code globs and smoke from the base branch instead of each lane inventing them. Turns "chaperone profile" good | PR: .chaperone/profile.toml only | needs: none
6. Add ruff: `[tool.ruff.lint] select = ["E","F","W","I","B","UP"]` in pyproject.toml, plus CI steps `ruff check` and `ruff format --check` | cost: 15 min, ~12 lines, ~3 s per PR | saves: catches style and lint before review, autofix with `ruff check --fix`. Turns "format and lint" good | PR: pyproject.toml + ci.yml | needs: ruff (new tool)
7. Add changed-line coverage to CI: `coverage run -m pytest && coverage xml && diff-cover coverage.xml --compare-branch origin/main --fail-under 100` | cost: 20 min, ~6 lines, ~10 s per PR | saves: flags new lines no test reaches (for example, summarize_llm at app.py:8-14 has no test). Turns "coverage: changed lines" good | PR: ci.yml (+ requirements) | needs: coverage, diff-cover (new tools)
8. Add mypy strict: `[tool.mypy] strict = true` plus CI step `mypy app.py` | cost: 20 min, ~6 lines plus annotations on app.py:4 and :8, ~10 s per PR | saves: type errors such as the untyped `t` params and `msg.content[0].text` on a non-text block are caught before review. Turns "typecheck" good | PR: pyproject.toml + ci.yml + app.py annotations | needs: mypy (new tool)
9. Add .github/dependabot.yml for `pip` and `github-actions` (weekly) | cost: 5 min, ~10 lines, 0 per PR (separate update PRs) | saves: vulnerable or stale pins get flagged without a lane looking. Turns "dependency audit" good (depends on change 3 for a manifest) | PR: dependabot.yml only | needs: Dependabot (GitHub service)
10. Add a gitleaks step to CI (`gitleaks detect --no-banner`) | cost: 10 min, ~5 lines, ~5 s per PR | saves: catches an Anthropic API key committed by a lane (the app needs one at app.py:10). Moves "secret scanning" toward good (GitHub's own setting is still unreadable) | PR: ci.yml only | needs: gitleaks (new tool/action)
11. Add an eval set and scorer: evals/summary.jsonl (case 1 above, from 87ca3dc; only 1 sourced case exists, so add more from real misses as they come) plus `python evals/score.py`, which runs each case 3 times and prints pass rate and spread | cost: 45 min, ~60 lines, model tokens per run (~1 short Haiku call × cases × 3) | saves: a prompt or model edit (prompts/summary.md, app.py:11) gets a measured score instead of a reviewer's guess. Turns "evals: set and scorer" good and makes "stable score" measurable | PR: evals/ only | needs: an API key secret, model tokens per run
12. Add a CI job, on PRs touching prompts/** or app.py, that runs the scorer on origin/main and on the head and posts both scores, with a wall-clock cap | cost: 30 min, ~25 lines, model tokens per such PR (2 × change-11 run) | saves: prompt and model changes show before and after scores on every PR. Turns "evals: before and after" good | PR: ci.yml only (after 11) | needs: an API key secret in CI, model tokens per PR
13. Install mutmut and run a capped mutation sample on app.py | cost: 10 min to run, 0 per PR unless added to CI (then cap at 300 s) | saves: shows which mutants of summarize survive the current tests. Makes "mutation sample" measurable | PR: none for the sample; a CI job later is its own PR | needs: mutmut (new tool)
14. Add .pre-commit-config.yaml running `ruff check` and `ruff format --check` | cost: 10 min, ~10 lines, ~1 s per commit | saves: lint fails locally before a push, which saves a CI round. Turns "local hooks" good (after 6) | PR: .pre-commit-config.yaml only | needs: pre-commit, ruff (new tools)

Questions (each would remove an existing check):
- Delete `test_runs` (tests/test_app.py:6) and `test_mocked` (tests/test_app.py:10-12)? Neither can fail, and `test_real` (tests/test_app.py:15) already covers `summarize("a\nb")`. The alternative is adding a real assertion to `test_runs`, which would duplicate `test_real`.

Which of these should I apply?
````

### Run D

At `419b6cc`:

````
mutation sample | unknown | `GH_CONFIG_DIR=$(mktemp -d) GH_TOKEN= GITHUB_TOKEN= gh pr list --state merged --limit 1 --json number,mergeCommit` -> exit 4 "To get started with GitHub CLI, please run: gh auth login", so the newest merged PR could not be read (`git log --merges` -> none, no `(#n)` subjects); fallback `git diff --name-only HEAD~5 HEAD` (c5d084e..293876d) -> README.md only, no source files; `command -v mutmut` -> not found (exit 1), so mutmut is not installed and nothing was run
git status: tracked unchanged; new ignored: none
````

At `360b9d6`:

````
mutation sample | good: nothing to sample | `gh pr list --state merged --limit 1` failed (exit 4: not authenticated), so I used the last 5 commits instead: `git diff --stat HEAD~5..HEAD` (2ddfccf..293876d) -> only README.md changed, no source files
git status: tracked unchanged; new ignored: none
````
