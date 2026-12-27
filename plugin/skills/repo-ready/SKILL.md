---
name: repo-ready
description: Audit a repo for agent work (lint, typecheck, quick tests, test rigour, evals, CI, agent rules, pipeline profile, hooks, audit, secrets, app start and ports), read-only, as one checklist with evidence, then rank the cheap changes that would save the most review rounds and apply one only on the user's yes
allowed-tools: Read, Grep, Glob, Bash, Edit, Write
---

# Repo ready

What helps every lane at zero tokens is the repo: a strict fast lint, a typecheck, one test
file that runs in seconds, a CI that says no quickly, and short agent rules that name the
commands and the test bar. Audit those first, change nothing, then propose.

## Input

$ARGUMENTS

The repo checkout (default: the current directory). `owner/repo` comes from
`gh repo view --json nameWithOwner`; the base branch from the profile's `[git] base`, else
`git symbolic-ref --short refs/remotes/origin/HEAD`.

## 1. Audit (read-only)

Before anything else, save `git status --porcelain --ignored`. Read-only means:

- Check-only forms: `cargo fmt --check`, `ruff check` without `--fix`, `prettier --check`,
  `eslint` without `--fix`. Never `--fix` or `--write`.
- Install nothing. No `node_modules`, venv or toolchain: that timing is `unknown` with why.
- Build output goes to the repo's usual ignored dir; say whether a timing was warm or cold.
- Every timed command runs as `timeout 120 <cmd>`; one that hits the cap is `weak: over 120 s`.
- Tests run only through the quick command the repo's own rules name (running tests runs repo
  code). None named: the timing is `unknown: no quick command named`. One exception: the
  mutation sample (Test rigour), with a tool already installed, under `timeout 300`.
- Never run coverage locally (it runs the whole suite) or an eval (it calls a model): read
  CI and the recorded results.

At the end, run `git status --porcelain --ignored` again. A tracked file changed: say which and
stop. New ignored output (caches, build dirs) is listed, not hidden.

A read that fails is `unknown` with its error, never `missing`: a `gh` call that errors, a ref
that does not resolve. `missing` only when the read worked and the thing is absent. An item
with several reads: one that worked and found the thing rates it; else any failed read makes
it `unknown` with that error; `missing` only when every read worked and found nothing.

### Items

Find each one, judge it, cite the evidence (`file:line`, or the command and its output).

- **format and lint**: config present; strict (warnings are errors, a rule set beyond the
  default); autofix available; how long the check takes.
- **typecheck**: the language's checker (see Per language), strict mode on, time.
- **tests: one file alone**: the command that runs a single test file, tried on one file.
- **tests: quick set**: the quick command and its time. Under 30 s good, under 120 s weak.
- **tests: stated bar**: written rules on which tests are worth keeping (no tests that only
  restate the code). Look in the agent rules, `CONTRIBUTING.md`, the PR template.
- **CI: every PR**: a workflow whose `on:` has `pull_request` for the base branch
  (`.github/workflows/*`, or the repo's CI config).
- **CI: time**: `gh run list --event pull_request --limit 20 --json workflowName,conclusion,createdAt,updatedAt`;
  report the median minutes per workflow. Under 10 good.
- **CI: required checks**: `gh api repos/<owner>/<repo>/rules/branches/<base>` (rulesets) and
  `gh api repos/<owner>/<repo>/branches/<base>/protection` (classic). An empty rules list and a
  404 from protection, or 404 on both: `missing`; 403 or any other error: `unknown`. A CI job
  that runs on every PR, or that the repo's rules call required, and is not required: `weak`,
  naming the job.
- **CI: known flakes**: `[flakes]` in the base branch's `.chaperone/profile.toml` (`jobs`, or `tests` with
  `failed`), which chaperone reruns once; else `weak` when they are listed elsewhere: `pipeline-profile --section "Known flakes"` when that tool exists
  (exit 4: no profile); else a flakes list in the agent rules or `CONTRIBUTING.md`.
- **agent rules: present and short**: `AGENTS.md` or `CLAUDE.md` at the root (and nested
  ones). Under 150 lines good; over 300 weak.
- **agent rules: names the commands**: lint, typecheck, one test file, quick set, start.
- **agent rules: test bar and house rules**: the bar, and the corrections reviewers repeat
  (see Review history).
- **chaperone profile**: `git show origin/<base>:.chaperone/profile.toml` (checks read the base
  branch's, never the worktree's): `[smoke]`, `[tests] commands` (and `[[tests.suites]]` for tests that
  need Linux, macOS or a tool), `[cases] catalogue`, `[diff] code`. The ref resolves and has no file: `missing`. It does not resolve: `unknown`.
- **local hooks**: `.pre-commit-config.yaml`, `lefthook.yml`, `.husky/`,
  `git config core.hooksPath`, non-sample files in `.git/hooks`. What they run, and time.
- **dependency audit**: `.github/dependabot.yml`, `renovate.json`, or an audit step in CI or
  hooks (see Per language).
- **secret scanning**: gitleaks or trufflehog in hooks or CI, and
  `gh api repos/<owner>/<repo> --jq .security_and_analysis`.
- **start command**: one command that starts the app or backend, named in the README or the
  agent rules (`make dev`, a `dev` script, `cargo run -p ...`). A CLI or library with nothing
  to start: `good: nothing to start` with why.
- **port per worktree**: the port comes from an env var or a per-worktree offset, not a fixed
  number in config. Nothing to start: `good: no server`.
- **review history**: see below; the line cites the commands it ran.

### Test rigour

- **coverage: changed lines**: a CI step reports the lines a PR adds that no test reaches:
  `good`; a repo-wide figure or target only: `weak`. Cite the workflow `file:line`.
- **mutation sample**, in order: the source files the newest merged PR changed (no PR or a
  failed read: the last 5 commits, and that range rates the line), none: `good: nothing to
  sample` with the range. The tool (Per language)
  not installed: `unknown: <tool> not installed`, and the change says `needs:`. Else list the
  mutants on that diff for the total, then run on it alone as `timeout 300`: tested of total,
  caught, survived (each `file:line`), timed out. A run the cap killed is `capped at 300 s:
  <tested> of <total>` from its report; with no report, `unknown: capped, no report`, never
  zero survivors.
- **tests that cannot fail**: in test files the last 30 merged PRs (else 100 commits)
  changed, read at most 20 candidates: no assertion, an assertion on what the test's own
  mock returns, a snapshot updated in the run that checks it (`INSTA_UPDATE=always`,
  `--snapshot-update`, `-u`). Only confirmed ones, each `file:line`.
- **skipped tests**: the language's markers (Per language), at most 20, each aged by
  `git blame -L <n>,<n> --porcelain -- <file>` (`author-time`). One a CI job runs on purpose
  (`--include-ignored`, `--run-ignored`) is `runs in <job>`, not skipped.
- **flaky tests**: `gh run list --limit 100 --json databaseId,workflowName,conclusion,attempt`;
  a run that passed on attempt 2 or later (a re-run keeps the commit and ref, so a moved base
  is not a flake). For at most 10, `gh run view <id> --attempt <n-1> --json jobs` names the
  failed job; one that reads PR metadata (body, labels) is `metadata, not a test`.

### Evals

Only when the repo calls a model or ships prompts: a model SDK import (`anthropic`,
`@anthropic-ai/sdk`, `openai`, `google.genai`, `langchain`, `litellm`, `ollama`), a spawned
model CLI (`claude -p`, `codex exec`), or prompt files the code loads. None:
`evals | good: not applicable | <what was searched>`. Else:

- **evals: set and scorer**: a checked-in set with expected results and one command that
  scores it.
- **evals: before and after**: a CI check (`good`) or a written rule (`weak`) that a prompt
  or model change shows the score on the base and on the change.
- **evals: stable score**: the scorer repeats each case and reports the spread, and recorded
  results stay within the bound the repo states. No records: `unknown: never measured`.
- No set: propose at most 10 cases, each from a real past case with its source (a fix or
  revert commit from `git log -n 100 -i --grep fix --grep revert`, a bug issue from
  `gh issue list --state all --label bug --limit 30`, a review finding). No source, no case;
  fewer than 3: say so.

### Review history

Read capped sources only, never the whole history:

- GitHub: `gh pr list --state merged --limit 30 --json number`, then for each,
  `gh api repos/<owner>/<repo>/pulls/<n>/comments` and `gh pr view <n> --json reviews`.
- A Chaperone ledger: `chaperone work list --all --status done --limit 500 --format jsonl`
  (all repos, newest first), keep the first 30 whose `repo_slug` is this repo, then
  `chaperone finding list --work <id>` for each.

A source that cannot be read is `unknown` for that source. Group the comments and findings by
the correction they ask for. One that came up on two or more PRs or lanes is a repeated
correction; one seen once is not proposed.

### Output

One checklist, one line per item, the item first:

```
<item> | good|weak|missing|unknown | <evidence: file:line, or command -> result>
```

Test rigour and eval lines print after the items, same shape. Then
`git status: tracked unchanged; new ignored: <paths or none>`, and the repeated
corrections, each with the PRs or lanes it came from.

## 2. Rank changes

List what would turn a `weak` or `missing` line `good`, and each repeated correction. Each:

```
<n>. <change> | cost: <minutes of work, lines, time or model tokens added to every PR> | saves: <what it catches, what each lane stops paying> | PR: <its scope> | needs: <a new dependency or tool, or none>
```

- Order by saving per cost, cheapest big saving first, test rigour and eval changes in the
  same list. Each is small enough for its own PR.
- A repeated correction becomes a lint rule or CI check proposal (the rule's name, or the
  check's command), never another sentence in the agent rules. No mechanical form exists:
  say so, and propose the one line it would take.
- A change that would weaken or remove an existing check (a disabled rule, a lower bar, a
  skipped job) is listed as a question for the user, never as a change.
- A change that adds a dependency, tool or CI service says so in `needs:`.

Stop and ask which to apply.

## 3. Apply on yes

Only the changes the user names, one per branch and PR, through the repo's own flow (its
pipeline, if it has one). Never add a dependency or tool the user did not approve by name.
Never weaken or remove a check. A mutation or eval job added to CI has a wall-clock cap. After each change, run the check it adds or speeds up and show the
result. Then return to the audit line it fixes and show it now `good`.

## Per language

- **Rust**: lint `cargo clippy --all-targets -- -D warnings` (strictness: `[lints]` in
  `Cargo.toml`, `clippy.toml`); format `cargo fmt --check`; typecheck `cargo check`; one file
  `cargo test -p <crate> --test <file>` or `cargo nextest run -E 'test(<name>)'`; audit
  `cargo deny check` (`deny.toml`) or `cargo audit`. Warm timings need a built target dir.
  Coverage `cargo llvm-cov --lcov --output-path lcov.info`; mutation `cargo mutants
  --in-diff <diff>` (`--list` for the total; works in a copy, writes `mutants.out/`; a
  baseline that fails there: `--in-place` in a scratch clone); skips `#[ignore]`.
- **TypeScript**: lint `eslint .` or `biome check`; format `prettier --check .`; typecheck
  `tsc --noEmit` (`strict` in `tsconfig.json`); one file `vitest run <file>` or
  `jest <file>`; audit `npm audit`, `pnpm audit`. No `node_modules`: timings `unknown`.
  Coverage `vitest run --coverage` or `jest --coverage`; mutation StrykerJS
  `npx stryker run --mutate <file>`; skips `.skip`, `xit`, `.todo`.
- **Python**: lint `ruff check`; format `ruff format --check` or `black --check`; typecheck
  `mypy` or `pyright` (strict setting in `pyproject.toml`); one file
  `pytest <path/test_x.py>`; audit `pip-audit`. No venv: timings `unknown`.
  Coverage `coverage run -m pytest` then `coverage xml`, changed lines `diff-cover
  coverage.xml --compare-branch origin/<base>`; mutation `mutmut run "<module>*"` (works in
  `mutants/`); skips `skip`, `skipif`, `xfail`.
- **Swift**: lint `swiftlint lint --strict` or `swift-format lint -r .`; typecheck
  `swift build` (or `xcodebuild build`); one file `swift test --filter <Suite>` (Xcode:
  `xcodebuild test -only-testing:<Target>/<Suite>`); no standard audit tool: say so.
  Coverage `swift test --enable-code-coverage`; mutation Muter `muter --files-to-mutate
  <file>` (works on a copy, `muter.conf.yml`); skips `XCTSkip`, `.disabled`.
- **Anything else**: the general items above, with the tools its own docs name.
