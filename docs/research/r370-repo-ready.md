# R370: Is a repo ready for agent work

Status: 2026-11-30. Evidence for issue [#370](https://github.com/Flexipie/chaperone/issues/370), part of #367. The skill is [`plugin/skills/repo-ready/SKILL.md`](../../plugin/skills/repo-ready/SKILL.md).

## Answer

- **What a lane needs from the repo costs no tokens once it is there.** That means a strict lint and a typecheck it can run in seconds, a command for one test file, a CI that fails fast on every PR, and short agent rules that name those commands and the test bar. Between them, the sources below ask for all of these. None of them gives a target CI time.
- **The skill audits first and changes nothing.** It prints one line per item with a state (`good`, `weak`, `missing`, or `unknown` when the read failed) and the evidence. It records `git status --porcelain --ignored` before and after the audit, and stops if a tracked file changed. Only after that does it rank changes by saving per cost, and it applies only the ones the user names.
- **When a correction comes up twice, the fix is a check.** The skill reads the review threads of the last 30 merged PRs and, on a Chaperone ledger, the findings of the newest 30 done lanes. It turns each correction seen on two or more PRs or lanes into a lint rule or CI check proposal. A correction with no mechanical form is named as such, together with the one line it would take.
- **This repo (run A)** has fast CI (median 2.8 min) and a stated test bar. The audit found four gaps: no agent rules file, `coverage` is not a required check (although CONTRIBUTING.md says every job is), GitHub secret scanning is off, and the profile has no `[smoke]`. The most repeated correction was a new branch with no test that fails without it, on 16 of 18 done lanes. Applying any of these is the owner's call, in its own PR.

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

This repo, at `ccc84bb` on the branch for #370. The worktree had no build directory, so the first build was cold.

```
fmt and lint | weak | rustfmt.toml:1; ci.yml:23,30 and profile `[tests]` run clippy `-D warnings`; Cargo.toml:24-25 sets only `unsafe_code = "forbid"`: no clippy rules beyond the default, no clippy.toml; autofix is `cargo fmt` / `cargo clippy --fix`; `cargo fmt --check` -> exit 0, 1 s; `cargo clippy --workspace --all-targets --locked -- -D warnings` -> exit 0, 17.65 s cold (empty target/), 0.13 s warm
typecheck | good | `cargo check --workspace --all-targets --locked` -> exit 0, 4.35 s (warm deps after clippy); Rust is strict, and Cargo.toml:25 forbids unsafe
tests: one file alone | good | `cargo nextest run -p chaperone-core --test eval --locked` -> 14 passed, 11 s wall (warm), 0.023 s of test time
tests: quick set | weak | the only named command is `cargo nextest run --workspace` (CONTRIBUTING.md:23). Run as `... --locked` -> 319 passed, 2 skipped; 100 s cold including the build, 57.8 s of test run. No faster set is named
tests: stated bar | good | CONTRIBUTING.md:41 (each test fails when the behaviour breaks; a new refusal or branch has a test that fails without it), CONTRIBUTING.md:48-59 (tests per area touched); there is no PR template
CI: every PR | good | .github/workflows/ci.yml:3-4 `on: pull_request` with no branch filter, so it covers main
CI: time | good | `gh run list --event pull_request --limit 20` -> workflow `ci`, median 2.8 min (4 of 20 failed)
CI: required checks | weak | `gh api .../rules/branches/main` -> `[]`; `.../branches/main/protection` -> 9 contexts (fmt, clippy, test linux/macos, doc, deny, budgets linux/macos, doc-numbers). `coverage` is not one of them, although CONTRIBUTING.md:84 says every job is required. enforce_admins is false
CI: known flakes | good | `pipeline-profile --section "Known flakes"` -> "None yet." (exit 0)
agent rules: present and short | missing | `fd -H '^(AGENTS|CLAUDE)\.md$'` -> none at the root or nested; only CONTRIBUTING.md (145 lines) for people
agent rules: names the commands | weak | no agent rules. CONTRIBUTING.md:20-24 names fmt, clippy and the full nextest. Not named: typecheck, one test file, a quick set, start
agent rules: test bar and house rules | weak | the bar is in CONTRIBUTING.md:41,48-59, not in agent rules; none of the repeated corrections below is written down
chaperone profile | weak | `git show origin/main:.chaperone/profile.toml` -> `[tests] commands`, `[cases] catalogue` and `[diff] code` present; `[smoke]` missing
local hooks | missing | no .pre-commit-config.yaml, lefthook.yml or .husky; `git config core.hooksPath` -> unset (exit 1); the common .git/hooks has only *.sample
dependency audit | good | ci.yml:164-171 `cargo deny --locked check`; deny.toml:1-3 `[advisories]` with `yanked = "deny"`; no dependabot/renovate
secret scanning | missing | no gitleaks or trufflehog in CI or hooks; `gh api repos/Flexipie/chaperone --jq .security_and_analysis` -> secret_scanning and push_protection both "disabled" (the repo is PUBLIC)
start command | good | nothing to start: a CLI (`chaperone`) with no server, and the board UI was removed (README.md:15)
port per worktree | good | no server: `rg 'TcpListener|bind\(|serve|daemon' crates/*/src` -> no listener
review history | good | `gh pr list --state merged --limit 30` plus comments and reviews for each -> only #362 had any (4 inline daisy findings, 2 reviews); `chaperone work list --all --status done --limit 30` -> 18 Flexipie/chaperone lanes; `chaperone finding list --work <id>` for each -> 225 findings (153 review, 68 plan_check, 4 pr_review)

git status: tracked unchanged; new ignored: target/

Repeated corrections:
- A new branch or refusal with no test that fails without it (16 of 18 lanes): lanes 146, 148, 151, 153, 169, 174, 175, 176, 178, 179, 181, 182 (also #362), 184, 185, 186, 189
- A second copy of a query, list or figure that already exists: lanes 148, 153, 169, 174, 176, 179, 182 (also #362), 186, 189
- A doc, contract or doc comment left stale by the change: lanes 147 (CONTRIBUTING Comments row), 151 (CONTRIBUTING v20, cli-contract tokens), 169, 178, 182, 184
- The required review eval is missing for a prompt or lens change: lanes 147, 148, 153, 175
- Comments that explain our own code or restate it: lanes 146, 181, 186
- A v21 change also reaches v20 lanes through prompt text kept in code: lanes 151, 153, 175
- An unrelated change bundled in: lanes 146, 147

Ranked changes:

1. Make `coverage_report.py` exit 1 when a PR adds src lines in chaperone-core or chaperone-cli that no test reaches (chaperone-fake excluded, since its profile is never collected), and update CONTRIBUTING.md:92 to match | cost: ~30 min, ~10 lines, 0 CI time (the job already runs) | saves: the "no test that fails without it" blocker round, found on 16 of 18 lanes | PR: .github/scripts/coverage_report.py + CONTRIBUTING.md | needs: none. It blocks only with 2. Code reached only by the crash or concurrency tests would show as a false positive and need an exemption.
2. Add `coverage` to main's required status checks | cost: 1 min, 0 lines, 0 CI time | saves: a red coverage gate merging anyway; makes CONTRIBUTING.md:84 true | PR: none, a branch protection setting (`gh api -X POST .../protection/required_status_checks/contexts`) | needs: none
3. Turn on GitHub secret scanning and push protection | cost: 1 min, 0 lines, 0 CI time | saves: a token a lane commits is blocked at push instead of leaking from a public repo | PR: none, a repo setting (`gh api -X PATCH repos/Flexipie/chaperone` security_and_analysis) | needs: none
4. Add AGENTS.md (~30 lines): fmt, clippy, `cargo check --workspace --all-targets`, one file `cargo nextest run -p <crate> --test <file>` (11 s), quick set (58 s warm), and a link to CONTRIBUTING for the bar | cost: 15 min, ~30 lines | saves: each lane working out the commands and running the full suite to check one file | PR: AGENTS.md only | needs: none
5. CI job `prompt-eval`: when `git diff --name-only HEAD^1 HEAD -- pipelines/prompts` is non-empty, fail unless the PR body has both eval `mean` figures (add `edited` to the pull_request types so a body fix re-runs it) | cost: 20 min, ~15 lines in ci.yml, ~10 s CI | saves: the missing-eval finding (4 lanes), which today is waived or left open | PR: ci.yml | needs: none
6. Add `["python3", ".github/scripts/added_comments.py", "origin/main"]` to the profile's `[tests] commands`, so a lane sees the comments it added before review | cost: 5 min, 1 line, ~1 s per run | saves: the comment-nit finding (3 lanes) | PR: .chaperone/profile.toml | needs: none
7. A `[[companions]]` rule: `crates/chaperone-core/src/stats.rs` needs `docs/cli-contract.md` | cost: 5 min, 4 lines | saves: part of the stale-contract findings (lanes 151, 182). Stale doc comments have no mechanical form; the one line would be "When you change a function, reread its doc comment and the docs/ line that names it" | PR: .chaperone/profile.toml | needs: none
8. A test that snapshots v20's fully assembled review and verifier prompt text, code-side sections included, using the existing pattern in crates/chaperone-cli/tests/help.rs | cost: 30 min, ~30 lines plus a snapshot file | saves: the "v21 change also reaches v20" round (3 lanes) | PR: one test in crates/chaperone-core/tests/v20.rs | needs: none
9. Add `[smoke] commands` to the profile (at least `cargo run -p chaperone-cli --locked -- --version`, ideally a claim-to-handoff round trip on a temp ledger) | cost: 15 min, ~5 lines | saves: each lane writing its own smoke | PR: .chaperone/profile.toml | needs: none
10. A nextest `quick` profile that leaves out property, crash, concurrency and budgets, named in AGENTS.md | cost: 15 min, ~5 lines in .config/nextest.toml | saves: part of the 58 s per local run (time not measured) | PR: .config/nextest.toml + AGENTS.md | needs: none
11. `[workspace.lints.clippy] unwrap_used = "deny"`, clippy.toml `allow-unwrap-in-tests = true`, and fix or allow the 9 counted unwraps (the report step stays) | cost: 30 min, ~20 lines | saves: unwraps caught by clippy at 0.13 s warm instead of in a report-only CI warning | PR: Cargo.toml, clippy.toml, the 9 sites | needs: none
12. A `.githooks/pre-commit` running `cargo fmt --check` (1 s), turned on with `git config core.hooksPath .githooks` | cost: 5 min, ~3 lines | saves: little, since fmt is already the first `[tests]` command | PR: .githooks/ + AGENTS.md line | needs: none
13. A second copy of an existing query or figure (9 lanes): no mechanical form (it is semantic, often SQL in strings). The one line would be: "Before adding a query, list or figure, `rg` the column or field name and reuse the one that already computes it."
14. Unrelated change bundled (2 lanes): no mechanical form. The one line would be: "Leave out any edit to a file or line the goal does not need, wording included."

Which of these should I apply?
```

### Run B

A scratch repo: `git init`, one file (`app.py`), committed and pushed to a bare repo in the scratch dir as `origin`, so `origin/main` resolves. It has no `.chaperone/`, no `.github/` and no agent rules. `gh` runs with an empty config dir and no token, so every gh read fails.

```
format and lint | missing | no `pyproject.toml`, `ruff.toml`, `setup.cfg` or `.flake8` (`git ls-files` -> `app.py` only); `ruff` is not installed (`which ruff` -> not found), so the time is unknown
typecheck | missing | no mypy or pyright config in the repo; `which mypy pyright` -> not found, so the time is unknown
tests: one file alone | missing | the repo has no test files (`git ls-files` -> `app.py`, and `app.py:1` is `print("hello")`)
tests: quick set | missing | no rules, README or profile names a quick command, so the time is unknown: no quick command named
tests: stated bar | missing | no `AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md` or PR template (`git ls-files` -> `app.py`)
CI: every PR | missing | no `.github/workflows/` and no other CI config in the tree
CI: time | unknown | `gh run list --event pull_request --limit 20 ...` -> exit 4, "To get started with GitHub CLI, please run: gh auth login"
CI: required checks | unknown | `gh repo view --json nameWithOwner` -> exit 4 (not logged in), so owner/repo is unresolved; `gh api .../rules/branches/main` -> same auth error. Origin is a local bare repo (`scratchpad/runb/origin.git`), not GitHub
CI: known flakes | unknown | `pipeline-profile --section "Known flakes"` -> exit 1, "origin isn't a GitHub remote"; there are no agent rules or `CONTRIBUTING.md` to fall back on
agent rules: present and short | missing | no `AGENTS.md` or `CLAUDE.md` at the root or nested (`git ls-files` -> `app.py`)
agent rules: names the commands | missing | there are no agent rules
agent rules: test bar and house rules | missing | there are no agent rules, and no review history could be read (see review history)
chaperone profile | missing | `git show origin/main:.chaperone/profile.toml` -> "fatal: path '.chaperone/profile.toml' does not exist in 'origin/main'" (`origin/main` resolves, from `git symbolic-ref --short refs/remotes/origin/HEAD`)
local hooks | missing | no `.pre-commit-config.yaml`, `lefthook.yml` or `.husky/`; `git config core.hooksPath` -> exit 1 (unset); `.git/hooks` holds only `*.sample` files
dependency audit | missing | no `.github/dependabot.yml`, no `renovate.json`, no audit step (there is no CI and there are no hooks); the repo declares no dependencies
secret scanning | unknown | no gitleaks or trufflehog in hooks or CI (there are none); `gh api repos/<owner>/<repo> --jq .security_and_analysis` -> exit 4, gh not logged in
start command | missing | `app.py` is the entry point (`app.py:1` `print("hello")`), but no README or agent rules name a command such as `python3 app.py`
port per worktree | good | no server: `app.py:1` only prints and listens on no port
review history | unknown | GitHub: `gh pr list --state merged --limit 30 --json number` -> exit 4, not logged in. Ledger: `chaperone work list --all --status done --limit 30 --format jsonl` -> 31 items (Flexipie/chaperone 18, naiss-ride/mobile-app 8, Flexipie/a-populated-place 4, 1 with no slug), 0 for this repo, so no `chaperone finding list` calls were run

git status: tracked unchanged; new ignored: none

Repeated corrections: none. The GitHub review history could not be read, and the ledger has no done lanes for this repo.

1. Add a root `AGENTS.md` (about 20 lines) that names the start command (`python3 app.py`), the lint, typecheck, one-file and quick test commands, and the test bar (no tests that only restate the code) | cost: 10 min, ~20 lines, 0 CI time | saves: every lane stops guessing how to run, check and test the repo, which turns the 3 agent-rules lines and the start-command line good | PR: docs only, one new file | needs: none
2. Add one stdlib test file, `tests/test_app.py` (`unittest`, runs `app.py` and checks its output), with `python3 -m unittest` as the quick command | cost: 10 min, ~15 lines, 0 CI time until item 4 | saves: lanes get a one-file test command and a quick set that runs in under a second | PR: tests only | needs: none
3. Add `.chaperone/profile.toml` on main with `[smoke]` (`python3 app.py`), `[tests] commands` (`python3 -m unittest`) and `[diff] code` (`*.py`) | cost: 10 min, ~10 lines, 0 CI time | saves: lane checks get a smoke and test command from the base branch instead of improvising one | PR: profile only | needs: none
4. Add `.github/workflows/ci.yml` with `on: pull_request: branches: [main]`, running `python3 -m py_compile app.py` and `python3 -m unittest` | cost: 15 min, ~20 lines, about 30 s of CI per PR | saves: every PR gets a fast automatic no instead of a reviewer catching a broken file | PR: CI only | needs: a GitHub remote with Actions (origin is a local bare repo today)
5. Add `pyproject.toml` with a strict ruff config (`select` beyond the default, for example `E,F,W,I,B,UP`), and run `ruff check` and `ruff format --check` in CI | cost: 15 min, ~15 lines, about 5 s of CI | saves: style and obvious-bug comments stop coming up in review, and autofix becomes available | PR: lint config plus a CI step | needs: new dev dependency `ruff`
6. Add `[tool.mypy] strict = true` and a `mypy .` CI step | cost: 10 min, ~5 lines, about 10 s of CI | saves: type errors are caught before review | PR: typecheck config plus a CI step | needs: new dev dependency `mypy`
7. Add a local pre-commit hook that runs the lint and the quick tests (a plain `.githooks/pre-commit` with `core.hooksPath`, or `.pre-commit-config.yaml`) | cost: 10 min, ~10 lines, 0 CI time | saves: lanes catch lint and test failures before pushing | PR: hooks only | needs: none for `.githooks`, or the `pre-commit` tool for the config file
8. Add a gitleaks step to CI | cost: 10 min, ~8 lines, about 10 s of CI | saves: a committed secret is caught before merge | PR: CI only | needs: the gitleaks action (a new CI tool) and item 4
9. Make the CI job a required check on `main` through a branch ruleset | cost: 5 min, 0 lines, 0 CI time | saves: a red PR cannot merge | PR: none (repo setting) | needs: a GitHub remote, admin access and item 4
10. Add `.github/dependabot.yml` | cost: 5 min, ~6 lines, 0 CI time | saves: little today, since the repo has no dependencies; it matters once 5 or 6 land | PR: config only | needs: a GitHub remote

Which of these should I apply?
```
