# R370: Is a repo ready for agent work

Status: 2026-11-30. Evidence for issue [#370](https://github.com/Flexipie/chaperone/issues/370), part of #367. The skill is [`plugin/skills/repo-ready/SKILL.md`](../../plugin/skills/repo-ready/SKILL.md).

## Answer

- **What a lane needs from the repo costs no tokens once it is there.** That means a strict lint and a typecheck it can run in seconds, a command for one test file, a CI that fails fast on every PR, and short agent rules that name those commands and the test bar. Between them, the sources below ask for all of these. None of them gives a target CI time.
- **The skill audits first and changes nothing.** It prints one line per item with a state (`good`, `weak`, `missing`, or `unknown` when the read failed) and the evidence. It records `git status --porcelain --ignored` before and after the audit, and stops if a tracked file changed. Only after that does it rank changes by saving per cost, and it applies only the ones the user names.
- **When a correction comes up twice, the fix is a check.** The skill reads the review threads of the last 30 merged PRs and, on a Chaperone ledger, the findings of the newest 30 done lanes. It turns each correction seen on two or more PRs or lanes into a lint rule or CI check proposal. A correction with no mechanical form is named as such, together with the one line it would take.
- **This repo (run A)** has fast CI (median 2.8 min) and a stated test bar. The audit found four gaps: no agent rules file, `coverage` is not a required check (although CONTRIBUTING.md says every job is), GitHub secret scanning is off, and the profile has no `[smoke]`. The most repeated correction was a new branch with no test that fails without it, on 18 of the newest 30 done lanes. Applying any of these is the owner's call, in its own PR.

## Sources

Each was fetched on 2026-11-30 and says what is attributed to it.

- AGENTS.md (agents.md, undated), https://agents.md/: suggests sections for build and test commands, testing, code style and security. Agents run the checks the file lists. In a monorepo the closest file wins.
- Best practices for Claude Code (Anthropic, undated), https://code.claude.com/docs/en/best-practices: keep CLAUDE.md short and name the test, typecheck and lint commands, and how to run one test file. Rules that can have no exceptions belong in hooks. A secret-scanning commit hook is one of its examples. Use one worktree per parallel task.
- Custom instructions with AGENTS.md (OpenAI Codex docs, undated), https://learn.chatgpt.com/docs/agent-configuration/agents-md: nested files, with the closest one overriding. Combined size is capped at 32 KiB. Example rules name the test and lint commands.
- Adding repository custom instructions for GitHub Copilot (GitHub Docs, undated), https://docs.github.com/en/copilot/how-tos/configure-custom-instructions/add-repository-instructions: list the bootstrap, build, test, run and lint steps, each checked by running it. Also list how long commands take, known errors and the CI checks. Keep the file to 2 pages at most.
- Configure the development environment for agents (GitHub Docs, undated), https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent/customize-the-agent-environment: install dependencies once in a `copilot-setup-steps` job. Without it the agent installs by trial and error.
- Risks and mitigations for GitHub Copilot cloud agent (GitHub Docs, undated), https://docs.github.com/en/copilot/concepts/agents/coding-agent/risks-and-mitigations: secret scanning and CodeQL run on the agent's work, and new dependencies are checked against the advisory database.
- Introducing Agent Readiness (Factory, 2026-01-20), https://factory.com/news/agent-readiness: scores repos on linters, type checkers, formatters, AGENTS.md, tests that run locally, security scanning and branch protection. "Missing pre-commit hooks mean the agent waits ten minutes for CI feedback instead of five seconds."
- Git worktrees for parallel AI coding agents (Upsun developer blog, undated), https://developer.upsun.com/posts/ai/git-worktrees-for-parallel-ai-coding-agents: worktrees share default ports and the local database. It gives each worktree its own port offset in `.env`. The post ends by promoting the vendor's own product.

## How the runs were made

For each run, a fresh agent was given only the SKILL.md path and the repo path, plus two machine rules: wrap timed commands in `chaperone slot run -- timeout 120`, and for run B, point `gh` at an empty config dir with no token. It did steps 1 and 2 and stopped at the question. The output below is what it printed, unedited.

### Run A

This repo, with the skill at `178a0da` on the branch for #370. The worktree's `target/` was already built, so timings are warm. The agent's output had its own fences, kept as printed.

````
```
format and lint | weak | rustfmt.toml:1 (style_edition 2024), clippy with -D warnings in ci.yml:30 and the base profile's [tests] commands; `chaperone slot run -- timeout 120 cargo fmt --check` -> exit 0, 0.75 s; `... cargo clippy --workspace --all-targets --locked -- -D warnings` -> exit 0, 5.3 s warm (only chaperone-cli rebuilt); autofix available (cargo fmt, clippy --fix); no rules beyond the default set: Cargo.toml:24-25 has only `unsafe_code = "forbid"`, no clippy.toml, no [workspace.lints.clippy], unwrap_used is a report-only count (.github/unwrap-count = 9, ci.yml:161-162)
typecheck | good | `chaperone slot run -- timeout 120 cargo check --workspace --all-targets --locked` -> exit 0, 0.72 s warm; Rust is checked by the compiler, unsafe forbidden at Cargo.toml:25
tests: one file alone | good | `chaperone slot run -- timeout 120 cargo nextest run -p chaperone-core --test eval --locked` -> 14 passed, 0.36 s warm (already built)
tests: quick set | weak | the only named test command is `cargo nextest run --workspace` (CONTRIBUTING.md:23, base profile [tests]); `chaperone slot run -- timeout 120 cargo nextest run --workspace --locked` -> 319 passed, 2 skipped, 61.2 s warm (56.0 s of tests; slowest: review_eval each_outcome_is_scored 25.0 s, property refusal_writes_nothing 12.9 s, verify review_rounds_* about 10-12 s each). No faster set named
tests: stated bar | good | CONTRIBUTING.md:41 (a test fails when the behaviour breaks, passes when only internals change; a new refusal or branch has a test that fails without it), CONTRIBUTING.md:48-59 (tests per kind of change); no PR template in the repo
CI: every PR | good | .github/workflows/ci.yml:3-4 `on: pull_request:` with no branch filter, so main is covered
CI: time | good | `gh run list --event pull_request --limit 20 --json workflowName,conclusion,createdAt,updatedAt` -> workflow `ci`, 20 runs, median 2.8 min (2.0 to 3.6), 4 of 20 failed
CI: required checks | weak | `gh api repos/Flexipie/chaperone/rules/branches/main` -> []; `gh api repos/Flexipie/chaperone/branches/main/protection` -> 9 required: fmt, clippy, test (linux), test (macos), doc, deny, budgets (linux), budgets (macos), doc-numbers. `coverage` is not required, though CONTRIBUTING.md:84 says every job in its table is required and CONTRIBUTING.md:92 lists coverage
CI: known flakes | good | `pipeline-profile --section "Known flakes"` -> exit 0, "None yet."
agent rules: present and short | missing | `fd -H -t f '^(AGENTS|CLAUDE)\.md$' -E target .` -> no file at the root or nested
agent rules: names the commands | missing | no agent rules; CONTRIBUTING.md:20-24 names fmt, clippy and the full nextest only. Typecheck, one test file and a quick set are named nowhere. Start: nothing to start
agent rules: test bar and house rules | weak | no agent rules; the bar and house rules live only in CONTRIBUTING.md:38-59 and nothing points an agent to it
chaperone profile | weak | `git show origin/main:.chaperone/profile.toml` -> [tests] commands (fmt, clippy, nextest, doc), [cases] catalogue (5 entries), [diff] code = ["pipelines/**", "plugin/**"]; no [smoke] table
local hooks | missing | no .pre-commit-config.yaml, lefthook.yml or .husky/; `git config core.hooksPath` -> unset; the hooks dir holds only *.sample files
dependency audit | good | ci.yml:164-171 `cargo deny --locked check` (deny.toml), required; `chaperone slot run -- timeout 120 cargo deny --locked check` -> exit 0, 1.8 s, "advisories ok, bans ok, licenses ok, sources ok" (3 warnings: unmatched license allowances deny.toml:10-12); no dependabot.yml or renovate.json
secret scanning | missing | no gitleaks or trufflehog in ci.yml and no hooks; `gh api repos/Flexipie/chaperone --jq .security_and_analysis` -> secret_scanning disabled, secret_scanning_push_protection disabled (the repo is public)
start command | good: nothing to start | a CLI and its library; README.md:15 says the board UI was removed (#309); `rg 'TcpListener|bind\(|UnixListener' crates` -> no listener
port per worktree | good: no server | as above, nothing listens on a port
review history | weak | GitHub: `gh pr list --state merged --limit 30 --json number` -> 30 PRs; `gh api .../pulls/<n>/comments` and `gh pr view <n> --json reviews` for each -> 4 comments and 2 reviews, all on #362 (the same findings as lane 182). Ledger: `chaperone work list --all --status done --limit 500 --format jsonl` -> 142 done items, 92 for Flexipie/chaperone, kept the first 30 (182 189 186 185 184 183 181 179 178 175 176 174 169 153 151 148 147 146 145 144 139 136 138 137 134 133 123 132 131 111); `chaperone finding list --work <id>` for each -> 342 findings (225 review, 113 plan_check, 4 pr_review), 0 read failures. 12 repeated corrections below
```

git status: tracked unchanged; new ignored: none (target/ was already there before the audit, and the build output went into it)

Repeated corrections:
1. A new branch or refusal shipped with no test that fails without it. Lanes 111, 123, 133, 138, 146, 148, 151, 153, 169, 174, 175, 178, 179, 181, 182 (PR #362), 185, 186, 189.
2. The gated write.rs coverage failed in CI, or would have. Lanes 123, 148, 153, 176, 182.
3. A comment explains our own code, which the Comments rule does not allow. Lanes 111, 123, 138, 139, 146, 181, 186.
4. A review prompt or lens changed without the review-eval comparison CONTRIBUTING.md:59 requires. Lanes 147, 148, 153, 175 (raised and refuted on 111).
5. Docs, doc comments or contract text still describe the old behaviour. Lanes 111, 123, 131, 132, 133, 139, 151, 169, 178, 182, 184.
6. A second copy of a helper, query, constant or figure that already exists. Lanes 123, 134, 138, 148, 153, 169, 174, 176, 179, 182, 186, 189.
7. Behaviour meant for v21 also reaches v20 or other pipelines (code-side prompt text, hook gating). Lanes 123, 151, 153, 175.
8. A plan finding was accepted but not done by review time. Lanes 123, 147, 174.
9. The done-when is only partly met, but the PR still closes the issue. Lanes 148, 183, 185, 186, 189.
10. An --help snapshot is missing or stale for a CLI change. Lanes 132, 181.
11. An unrelated change was bundled in. Lanes 146, 147.
12. Output or a read that can grow without bound. Lanes 151, 153 (this is already the [cases] catalogue entry "a read that grows without bound").

```
1. Add a root AGENTS.md (~30 lines) naming fmt (0.75 s), clippy, typecheck `cargo check --workspace --all-targets --locked` (0.7 s), one file `cargo nextest run -p <crate> --test <file>` (0.4 s warm), the quick set, "nothing to start", and a link to CONTRIBUTING.md for the bar and house rules | cost: 15 min, ~30 lines, 0 CI time | saves: each lane stops working out the commands and running the 61 s full suite to check one file; turns the three agent-rules lines good | PR: AGENTS.md only | needs: none
2. Make `coverage` a required check, as CONTRIBUTING.md:84 already says it is (`gh api -X POST repos/Flexipie/chaperone/branches/main/protection/required_status_checks/contexts -f 'contexts[]=coverage'`) | cost: 1 min, 0 lines, 0 CI time (the job already runs on every PR) | saves: a PR with a red eval/write/fold gate (correction 2) can no longer merge; turns "CI: required checks" good | PR: none, a branch-protection setting | needs: none
3. Turn on GitHub secret scanning and push protection (`gh api -X PATCH repos/Flexipie/chaperone -f 'security_and_analysis[secret_scanning][status]=enabled' -f 'security_and_analysis[secret_scanning_push_protection][status]=enabled'`) | cost: 1 min, 0 lines, 0 CI time | saves: a token a lane commits is blocked at push, not found later; turns "secret scanning" good | PR: none, a repo setting | needs: none (free on a public repo)
4. Correction 4 as a CI check: a step in the `doc-numbers` job that fails when `git diff --name-only HEAD^1 HEAD -- pipelines/prompts` is non-empty and `$PR_BODY` (github.event.pull_request.body) does not hold two `mean` figures | cost: 15 min, ~10 lines of yaml, ~2 s CI | saves: the review round that asks for the eval on lanes 147, 148, 153, 175 | PR: ci.yml only | needs: none
5. Correction 1 as a CI check: `coverage_report.py` exits 1 when the PR adds lines under crates/chaperone-core/src or crates/chaperone-cli/src that no test reaches (it already lists them, ci.yml:105-107) | cost: 30 min, ~15 lines, 0 CI time added | saves: the "no test fails without it" round, the most repeated finding (18 of 30 lanes) | PR: coverage_report.py + the CONTRIBUTING.md:92 row | needs: none. Caveat from CONTRIBUTING.md:92: code that only the crash and concurrency tests reach, and chaperone-fake, show up as unreached, so those need an exemption or the step gives false failures. Only blocks merge once item 2 is done
6. Correction 3 as a check: `added_comments.py` exits 1 when it lists anything, the `report` job's comment step becomes required, and `["python3", ".github/scripts/added_comments.py", "origin/main"]` is added to the profile's [tests] commands so lanes see it before review | cost: 20 min, ~5 lines script + 1 line profile, 0 CI time | saves: the comment-rule round on lanes 111, 123, 138, 139, 146, 181, 186 | PR: script + profile + CONTRIBUTING.md:40 row | needs: none. This turns CONTRIBUTING.md:40's "nit, never blocking" into a failing check, so the rule text changes too: your call
7. Correction 10 as a test: help.rs walks the clap command tree and fails on any subcommand with no snapshot entry (today the list in crates/chaperone-cli/tests/help.rs:7 is kept by hand, so a new command with no snapshot passes) | cost: 20 min, ~20 lines | saves: the missing or stale snapshot finding on lanes 132, 181 | PR: tests/help.rs only | needs: none
8. Correction 2 run locally: add the chaperone-core branch-coverage gate (ci.yml:100-101 and 108-116) to the profile's [tests] commands, so a lane hits it before review | cost: 20 min, ~3 lines in the profile, local time unmeasured (instrumented chaperone-core tests), 0 CI time | saves: the late "write.rs coverage gate fails" round on lanes 123, 148, 153, 176, 182 | PR: profile only | needs: cargo-llvm-cov and the pinned nightly-2026-10-20 on every machine that runs lanes (both are installed on this one)
9. Correction 7 as a test: snapshot the v20 lens and verifier prompt text as the code assembles it, so code-side text added to every pipeline fails the test (V20_HASH at crates/chaperone-core/src/pipeline/mod.rs:368 only pins the document, not text added in code) | cost: 30 min, ~30 lines + snapshot files | saves: the prompt half of correction 7 (lanes 153, 175); the hook-gating half (lane 123) needs its own test | PR: chaperone-core tests only | needs: none
10. Correction 8 as a gate: a v21 predicate that refuses ready while a plan_check finding is `accepted` and not fixed or verified | cost: 1-2 h, ~40 lines + a unit pass and a unit fail (CONTRIBUTING.md:54) | saves: the "accepted plan finding not done" blocker on lanes 123, 147, 174 | PR: pipeline v21 + engine test | needs: none
11. Correction 9 as a check: `chaperone pr open` writes "Part of #N" instead of "Closes #N" when the handoff lists done-when items left out | cost: 45 min, ~20 lines + test | saves: the owner question on lanes 148, 183, 185, 186, 189 | PR: pr open + its test | needs: none
12. A nextest `quick` profile in .config/nextest.toml that leaves out property, crash, concurrency, review_eval and budgets, named in AGENTS.md as the quick set | cost: 15 min, ~5 lines | saves: part of the 61 s on every local run (not measured: the skill only runs tests through a command the repo names); could turn "tests: quick set" good | PR: .config/nextest.toml + AGENTS.md | needs: none
13. Add a [smoke] table to the profile that builds the binary and runs `work create` then `work get` against a temp ledger | cost: 20 min, ~5 lines | saves: the verdict then needs a passing harness smoke (docs/cli-contract.md:678), not only the lane's own claim; turns "chaperone profile" good | PR: profile only | needs: none
14. A pre-commit hook in the repo (.githooks/pre-commit running `cargo fmt --check`, 0.75 s) enabled with `git config core.hooksPath .githooks` | cost: 10 min, ~5 lines | saves: an fmt-only CI failure (cause of the 4 of 20 failed runs not checked); turns "local hooks" good | PR: .githooks only | needs: none, but core.hooksPath must be set in each clone or worktree
15. `[workspace.lints.clippy] unwrap_used = "deny"` with `allow-unwrap-in-tests = true` in a new clippy.toml, fixing the 9 unwraps outside tests and dropping the count file | cost: 30 min, ~20 lines | saves: the report-only unwrap warning becomes a clippy error lanes see locally; turns "format and lint" good | PR: Cargo.toml + clippy.toml + the 9 call sites | needs: none
16. Correction 5 (stale docs) has no mechanical form: no lint finds prose that describes old behaviour. The one line it would take, in AGENTS.md: "After changing a behaviour, rg its old name and value in docs/, CONTRIBUTING.md and doc comments, and fix each hit in the same PR." | cost: 2 min, 1 line | saves: some of the 11 lanes' doc findings | PR: with item 1 | needs: none
17. Correction 6 (second copies) has no reliable mechanical form: a clone detector only catches textual copies and would be a new tool. The one line it would take, in AGENTS.md: "Before writing a query, helper, constant or figure, rg for an existing one and reuse it." | cost: 2 min, 1 line | saves: some of the 12 lanes' duplication findings | PR: with item 1 | needs: none
18. Correction 11 (bundled changes) has no mechanical form, and its one line already exists (CONTRIBUTING.md:42, "no unrelated cleanup"). Nothing to add | cost: 0 | saves: nothing new | PR: none | needs: none
19. Correction 12 (unbounded growth) is already covered by the [cases] catalogue entry "a read that grows without bound", which `check run plan` asks about. Nothing to add | cost: 0 | saves: nothing new | PR: none | needs: none
```

Which of these should I apply?
````

### Run B

A scratch repo, with the skill at `178a0da`: `git init`, one file (`app.py`), committed and pushed to a bare repo in the scratch dir as `origin`, so `origin/main` resolves. It has no `.chaperone/`, no `.github/` and no agent rules. `gh` runs with an empty config dir and no token, so every gh read fails.

```
format and lint | missing | `git ls-files` -> `app.py` only; no `pyproject.toml`, `ruff.toml`, `setup.cfg` or `.flake8`; check time unknown: no linter configured and nothing is installed
typecheck | missing | `git ls-files` -> `app.py` only; no mypy or pyright config; time unknown: no checker configured
tests: one file alone | missing | `git ls-files` -> `app.py` only, so there are no test files to try
tests: quick set | missing | no quick command is named anywhere (no agent rules, README or CONTRIBUTING); timing `unknown: no quick command named`
tests: stated bar | missing | no `AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md` or `.github/pull_request_template.md` (`git ls-files` -> `app.py`)
CI: every PR | missing | no `.github/workflows/` and no other CI config (`git ls-files` -> `app.py`)
CI: time | unknown | `gh run list --event pull_request --limit 20 --json ...` -> exit 4 "To get started with GitHub CLI, please run: gh auth login"; origin is a local bare repo (`git remote -v` -> `.../runb/origin.git`)
CI: required checks | unknown | `gh repo view --json nameWithOwner` -> exit 4 (gh auth login); `gh api repos/{owner}/{repo}/rules/branches/main` -> exit 4; `gh api repos/{owner}/{repo}/branches/main/protection` -> exit 4
CI: known flakes | unknown | `pipeline-profile --section "Known flakes"` -> exit 1 "origin isn't a GitHub remote: .../runb/origin.git"; there are no agent rules or `CONTRIBUTING.md` to hold a flakes list
agent rules: present and short | missing | no `AGENTS.md` or `CLAUDE.md` at the root or nested (`git ls-files` -> `app.py`)
agent rules: names the commands | missing | there are no agent rules
agent rules: test bar and house rules | missing | there are no agent rules, and review history found no repeated corrections
chaperone profile | missing | `git rev-parse --verify origin/main` -> `e5396a5`; `git show origin/main:.chaperone/profile.toml` -> exit 128 "path '.chaperone/profile.toml' does not exist in 'origin/main'"
local hooks | missing | no `.pre-commit-config.yaml`, `lefthook.yml` or `.husky/`; `git config core.hooksPath` -> unset (exit 1); `.git/hooks` holds only `*.sample` files
dependency audit | missing | no `.github/dependabot.yml`, `renovate.json`, CI or hooks; `app.py:1` imports nothing, so there are no dependencies yet
secret scanning | missing | no gitleaks or trufflehog in hooks or CI (neither exists). The GitHub setting is unknown: `gh api repos/{owner}/{repo} --jq .security_and_analysis` -> exit 4 (gh auth login)
start command | good | nothing to start: `app.py:1` is `print("hello")`, a one-line script with no server or long-running process
port per worktree | good | no server (`app.py:1`)
review history | unknown | GitHub: `gh pr list --state merged --limit 30 --json number` -> exit 4 (gh auth login), so that source is unknown. Ledger: `chaperone work list --all --status done --limit 500 --format jsonl` -> exit 0, 142 done lanes, 0 for this repo (the repo has no `owner/repo` slug because origin is not a GitHub remote)

git status: tracked unchanged; new ignored: none

Repeated corrections: none. GitHub review history is unknown (gh exit 4), and the ledger has no lanes for this repo.

1. Add `AGENTS.md` (under 30 lines). It names the lint, format, typecheck, one-test-file and quick-set commands (from changes 2 and 3), says `python3 app.py` runs the app, and states the test bar: keep only tests that prove behaviour, none that restate the code | cost: ~10 min, ~25 lines, 0 CI time | saves: each lane stops guessing the commands and the bar, and stops writing tests that get rejected | PR: agent rules only | needs: none
2. Add `tests/test_app.py` using stdlib `unittest` (it runs `app.py` and checks the output is `hello`), with `python3 -m unittest discover -s tests` as the quick set and `python3 -m unittest tests.test_app` for one file | cost: ~10 min, ~10 lines, under 1 s locally | saves: each lane gets a quick set that runs in seconds plus a working one-file command, instead of no proof at all | PR: first test and quick command | needs: none
3. Add a `[tool.ruff]` config in a new `pyproject.toml` that selects rules beyond the default (for example `E`, `F`, `I`, `B`, `UP`), and run `ruff check` and `ruff format --check` as the checks | cost: ~10 min, ~10 lines, a few seconds per run | saves: style and simple-bug comments get caught before review, with autofix available | PR: lint and format config | needs: ruff (new dev tool)
4. Add `.chaperone/profile.toml` on main with `[tests] commands` (the quick set from change 2), `[smoke]` (`python3 app.py` prints `hello`), `[diff] code` (`*.py`) and an empty `[cases] catalogue` | cost: ~10 min, ~15 lines, 0 CI time | saves: chaperone checks can read the base branch's commands and smoke test instead of reporting `missing` on every lane | PR: pipeline profile only | needs: none
5. Add `.github/workflows/ci.yml`, triggered `on: pull_request` for `main`, that runs `ruff check`, `ruff format --check` and the unittest quick set | cost: ~15 min, ~25 lines, ~1 min CI per PR | saves: every PR gets a fast no without anyone running the checks by hand, and the job can be marked as a required check | PR: CI workflow | needs: GitHub Actions (CI service). Origin is currently a local bare repo, not GitHub, so this only runs once the repo is on GitHub
6. Add a `.pre-commit-config.yaml` that runs `ruff check` and `ruff format --check` before each commit | cost: ~5 min, ~10 lines, about 1 s per commit | saves: lint failures get caught before push, not in CI or review | PR: local hooks | needs: pre-commit (new tool) and ruff
7. Add a gitleaks step to the CI workflow from change 5 (`gitleaks/gitleaks-action`) | cost: ~5 min, ~5 lines, ~20 s CI per PR | saves: a committed secret gets caught before merge, not after | PR: secret scanning step | needs: gitleaks action (new CI dependency)
8. Add typechecking with `mypy --strict` (`[tool.mypy] strict = true` in `pyproject.toml`) and run it in CI | cost: ~10 min, ~5 lines, a few seconds of CI | saves: little today, because `app.py` is one line; type errors get caught once the code grows | PR: typecheck | needs: mypy (new dev tool)
9. Add `.github/dependabot.yml` for `pip` and `github-actions` | cost: ~5 min, ~10 lines, 0 CI time | saves: almost nothing for pip today (no dependencies), but the Actions added in changes 5 and 7 would get update PRs | PR: dependency audit | needs: Dependabot (GitHub service)

Which of these should I apply?
```
