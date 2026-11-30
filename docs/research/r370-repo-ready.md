# R370: Is a repo ready for agent work

Status: 2026-11-30. Evidence for issue [#370](https://github.com/Flexipie/chaperone/issues/370), part of #367. The skill is [`plugin/skills/repo-ready/SKILL.md`](../../plugin/skills/repo-ready/SKILL.md).

## Answer

- **What a lane needs from the repo costs no tokens once it is there.** That means a strict lint and a typecheck it can run in seconds, a command for one test file, a CI that fails fast on every PR, and short agent rules that name those commands and the test bar. Between them, the sources below ask for all of these. None of them gives a target CI time.
- **The skill audits first and changes nothing.** It prints one line per item with a state (`good`, `weak`, `missing`, or `unknown` when the read failed) and the evidence. It records `git status --porcelain --ignored` before and after the audit, and stops if a tracked file changed. Only after that does it rank changes by saving per cost, and it applies only the ones the user names.
- **When a correction comes up twice, the fix is a check.** The skill reads the review threads of the last 30 merged PRs and, on a Chaperone ledger, the findings of the newest 30 done lanes. It turns each correction seen on two or more PRs or lanes into a lint rule or CI check proposal. A correction with no mechanical form is named as such, together with the one line it would take.
- **This repo (run A)** has fast CI (median 2.8 min) and a stated test bar. The audit found four gaps: no agent rules file, `coverage` is not a required check (although CONTRIBUTING.md says every job is), GitHub secret scanning is off, and the profile has no `[smoke]`. The most repeated correction was a new branch with no test that fails without it, on 17 of the newest 30 done lanes. Applying any of these is the owner's call, in its own PR.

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

For each run, a fresh agent was given only the SKILL.md path and the repo path, plus machine rules: wrap timed commands in `chaperone slot run -- timeout 120`, keep scratch files outside the repo, and for run B, point `gh` at an empty config dir with no token. It did steps 1 and 2 and stopped at the question. The output below is what it printed, unedited.

### Run A

This repo, with the skill at `3c640da` on the branch for #370. The worktree's `target/` was already built, so timings are warm. The agent's output had its own fences, kept as printed. The `CI: required checks` line alone was rerun later, by a fresh agent told to audit only that item, with the skill at `0516b38`; it replaces the line printed at `3c640da` (`good`).

````
Audit of Flexipie/chaperone (worktree branch `chaperone-370-skill-repo-ready-audit-a-repo-for-agent-work-then-fix-what` at 3c640da; profile and required checks read from base `main`, origin/main c6917d2). All timings were warm, using the existing `target/` dir.

```
format and lint | weak | rustfmt.toml:1 (style_edition only); clippy `-D warnings` in .github/workflows/ci.yml:30 and CONTRIBUTING.md:22; no extra clippy rule set: Cargo.toml:24-25 only has `[workspace.lints.rust] unsafe_code = "forbid"`, there is no `[workspace.lints.clippy]` and no clippy.toml; autofix is available (`cargo fmt`, `cargo clippy --fix`); `cargo fmt --all -- --check` -> rc 0, 0.61 s; `cargo clippy --workspace --all-targets --locked -- -D warnings` -> rc 0, 0.37 s
typecheck | good | `cargo check --workspace --all-targets --locked` -> rc 0, 0.16 s; Rust's checker is strict by default, and unsafe is forbidden (Cargo.toml:25)
tests: one file alone | good | `cargo nextest run -p chaperone-core --test drift --locked` -> 1 passed, 0.35 s (the runner CONTRIBUTING.md:23 names, narrowed to one file; no one-file command is written down anywhere)
tests: quick set | unknown | no quick command named: CONTRIBUTING.md:23 names only the full suite `cargo nextest run --workspace` (budget "under 3 minutes", CONTRIBUTING.md:71); not run
tests: stated bar | good | CONTRIBUTING.md:41 "Each test fails when the behavior breaks and keeps passing when only internals change"; CONTRIBUTING.md:48-59 lists the tests each kind of change must bring; no PR template
CI: every PR | good | .github/workflows/ci.yml:3-4 `on: pull_request:` (every base branch, main included)
CI: time | good | `gh run list --event pull_request --limit 20 ...` -> workflow `ci`, 20 runs, median 2.8 min (15 success, 5 failure)
CI: required checks | weak | `gh api repos/Flexipie/chaperone/rules/branches/main` -> `[]` (no rulesets); `gh api repos/Flexipie/chaperone/branches/main/protection` -> classic protection on main (base from origin/main `.chaperone/profile.toml` `[git] base = "main"`), required contexts `fmt, clippy, test (linux), test (macos), doc, deny, budgets (linux), budgets (macos), doc-numbers` (strict:false). Not required: `coverage` (.github/workflows/ci.yml:82) runs on every PR (`on: pull_request`, ci.yml:4) and gates (a missed branch or region fails it), and CONTRIBUTING.md:84 and :91 put it in the "Required on every pull request" plan. `report` (ci.yml:151) also runs on every PR and is not required, but CONTRIBUTING.md:95 says that is on purpose ("Report only ... Not required"). Both gh calls worked on the first try. git status --porcelain --ignored is the same before and after.
CI: known flakes | good | `pipeline-profile --section "Known flakes"` -> "None yet." (exit 0); 4 of the 5 failed PR runs were read (doc, doc, test (macos), test (linux)+test (macos)+coverage), none of them classified
agent rules: present and short | missing | `git ls-files | rg -i 'agents\.md|claude\.md'` -> none at the root or nested; lanes are pointed at CONTRIBUTING.md (145 lines) by plugin/skills/lane/judgement.md:12
agent rules: names the commands | missing | no agent rules file; CONTRIBUTING.md:20-24 names fmt, clippy and the full suite only (no typecheck, one-file, quick-set or start command)
agent rules: test bar and house rules | weak | no agent rules file; the bar and house rules are in CONTRIBUTING.md:40-46, and none of the repeated corrections below is enforced or listed there
chaperone profile | weak | `git show origin/main:.chaperone/profile.toml` (c6917d2): `[diff] code` :28-29, `[cases] catalogue` :41-48, `[tests] commands` :62-68; no `[smoke]`, so `check run smoke` is refused (docs/cli-contract.md:534)
local hooks | missing | no .pre-commit-config.yaml, lefthook.yml or .husky/; `git config core.hooksPath` -> unset (rc 1); .git/hooks has only *.sample files (plugin/hooks/hooks.json holds Claude Code session hooks, not git hooks)
dependency audit | good | .github/workflows/ci.yml:164-171 `cargo deny --locked check` with deny.toml, and `deny` is a required check; no dependabot or renovate
secret scanning | missing | no gitleaks or trufflehog in ci.yml or hooks; `gh api repos/Flexipie/chaperone --jq .security_and_analysis` -> secret_scanning disabled, push_protection disabled (public repo; first try was a TLS timeout, retry ok)
start command | good | nothing to start: a CLI binary `chaperone` (crates/chaperone-cli/Cargo.toml:10 [[bin]]); the board UI was removed (README.md:15)
port per worktree | good | no server: `rg 'TcpListener|UdpSocket|\.bind\('` in crates -> none (only test strings in crates/chaperone-core/src/ledger/redact.rs:690-692)
review history | good | `gh pr list --state merged --limit 30` -> #310..#364; `gh api .../pulls/<n>/comments` + `gh pr view <n> --json reviews` -> comments and reviews only on #362 (4 + 2); #327 reviews had one TLS timeout, retry ok; `chaperone work list --all --status done --limit 500 --format jsonl` -> 142 done, kept the first 30 of Flexipie/chaperone (w111..w189); `chaperone finding list --work <id>` x30 -> 342 findings, has_more false on all
```

git status: tracked unchanged; new ignored: none (target/ was already there)

Corrections that came back on two or more lanes:

- **A new branch or refusal has no test that fails without it**: #276 (w182, also GitHub PR #362), #293 (w111), #296 (w186), #308 (w123), #321 (w138), #326 (w176), #330 (w146), #334 (w175), #337 (w151), #339 (w153), #340 (w169), #341 (w174), #347 (w178), #349 (w179), #351 (w181), #353 (w185), #360 (w189).
- **The write.rs/fold.rs coverage gate was red and the review had to point it out**: #276 (w182), #308 (w123), #326 (w176), #339 (w153), #269 (w148, at plan).
- **A comment explains our own code (Comments rule)**: #293 (w111), #296 (w186), #308 (w123), #321 (w138), #322 (w139), #330 (w146), #351 (w181). Stale doc comments: #309 (w131), #340 (w169).
- **A review prompt changed without the required review eval**: #269 (w148), #332 (w147), #334 (w175), #339 (w153).
- **A second copy of an existing query, helper, constant or number**: #269 (w148), #276 (w182), #296 (w186), #308 (w123), #316 (w134), #321 (w138), #326 (w176), #330 (w146), #339 (w153), #340 (w169), #341 (w174), #349 (w179), #360 (w189).
- **docs/cli-contract.md or CONTRIBUTING.md left saying the old behaviour**: #293 (w111), #308 (w123), #337 (w151), #357 (w184). Removed names still cited: #309 (w131), #311 (w132), #315 (w133).
- **A v21-only change reaches v20 or older lanes**: #308 (w123), #334 (w175), #337 (w151), #339 (w153), #340 (w169).
- **Agreed work is missing from the diff (an accepted plan finding or a done-when)**: #269 (w148), #293 (w111), #296 (w186), #308 (w123), #332 (w147), #341 (w174), #353 (w185), #360 (w189).
- **An unrelated change was bundled in**: #330 (w146), #332 (w147).

Ranked changes:

1. **Make `coverage` a required check on main** (`gh api -X PATCH repos/Flexipie/chaperone/branches/main/protection/required_status_checks` with the current 9 contexts plus `coverage`) | cost: 2 min, 0 lines, 0 CI time (the job already runs on every PR) | saves: a red write.rs/fold.rs gate can no longer reach merge, and review stops having to flag it (5 lanes) | PR: none, a repo setting | needs: none
2. **Turn on GitHub secret scanning and push protection** (`gh api -X PATCH repos/Flexipie/chaperone` with `security_and_analysis[secret_scanning][status]=enabled` and `[secret_scanning_push_protection][status]=enabled`) | cost: 1 min, 0 lines, 0 CI time | saves: a token committed by a lane is refused at push instead of being found later | PR: none, a repo setting | needs: GitHub secret scanning (a GitHub service, free on public repos)
3. **Run `.github/scripts/added_comments.py` (base: the lane's base) in `[tests] commands` in .chaperone/profile.toml.** It stays report-only, as CONTRIBUTING.md:40 wants, so the Comments rule is not tightened | cost: 5 min, 1 line, about 1 s per local check | saves: the comment nits that come back from review on 7 lanes, because the lane sees the list before review | PR: profile.toml only | needs: none
4. **New CI step: a PR that changes `pipelines/prompts/**` fails unless its body has two `mean` figures.** It also needs `types: [opened, synchronize, reopened, edited]` on `pull_request` in ci.yml | cost: 15 min, about 12 lines of YAML, about 5 s of CI | saves: the "missing review eval" finding (4 lanes) | PR: ci.yml only | needs: none
5. **A test in crates/chaperone-core/tests/v20.rs that pins v20's pipeline hash and its assembled lens prompt text** | cost: 20 min, about 15 test lines, under 1 s | saves: the "v21 change reaches v20" finding (5 lanes); the test fails the moment v20 moves | PR: one test file | needs: none
6. **AGENTS.md at the root, under 40 lines**: fmt, clippy, `cargo check --workspace --all-targets`, one file `cargo nextest run -p <crate> --test <file>`, a named quick set (`cargo nextest run --workspace -E 'not (binary(crash) | binary(concurrency))'`, timed in that PR), "nothing to start", and a pointer to CONTRIBUTING.md for the bar. It also carries the three one-line rules in items 13 to 15 | cost: 20 min, about 35 lines | saves: every agent outside a lane rereading the 145-line CONTRIBUTING.md to find commands; turns the three agent-rules lines and "tests: quick set" good | PR: AGENTS.md only | needs: none
7. **A companion rule in .chaperone/profile.toml: `crates/chaperone-core/src/stats.rs` needs `docs/cli-contract.md`** | cost: 5 min, 4 lines | saves: the stale cli-contract finding on stats output (#293, #337) | PR: profile.toml only | needs: none
8. **New CI step: for each `fn` or test name the PR removes, `rg -w <name> docs crates` must find nothing** | cost: 30 min, about 15 lines of shell, about 5 s of CI | saves: "still cites the removed X" (#309, #311, #315) | PR: ci.yml only | needs: none
9. **Make the coverage report fail on added `crates/chaperone-{core,cli}/src` lines that no test reaches** (`coverage_report.py` gets a failing exit) | cost: 1 h, about 20 lines, 0 CI time | saves: part of the most common finding (17 lanes). Two caveats: coverage shows a line was reached, not that a test fails without it, and code only the crash and concurrency tests reach shows as unreached (CONTRIBUTING.md:92), so expect false positives | PR: coverage_report.py and ci.yml | needs: none
10. **Add `[smoke]` to .chaperone/profile.toml** (for example `cargo run -q -p chaperone-cli -- doctor`; which command proves a change is your call) | cost: 10 min, 3 lines | saves: `check run smoke` being refused for this repo; turns the profile line good | PR: profile.toml only | needs: none
11. **`[workspace.lints.clippy] unwrap_used = "deny"` plus clippy.toml `allow-unwrap-in-tests = true`**, fixing or `#[expect]`-ing the 9 unwraps in .github/unwrap-count | cost: 45 min, about 25 lines, 0 CI time | saves: makes the report-only unwrap count a real gate; turns the lint line good | PR: Cargo.toml, clippy.toml and the 9 sites | needs: none
12. **A tracked `.githooks/pre-commit` running `cargo fmt --all -- --check` (0.6 s), with `core.hooksPath` set per clone** | cost: 10 min, 5 lines | saves: little (fmt did not show up in the PR runs I read); turns the local hooks line good | PR: .githooks only | needs: none
13. **Second copy of an existing query, helper or number (13 lanes): no mechanical form without a new clone-detection tool.** The line it would take: "Before adding a query, constant, helper or figure, rg for the one that exists and reuse it." | cost: 1 line (in item 6) | saves: the reuse findings | PR: with item 6 | needs: none
14. **Agreed work missing from the diff (8 lanes): no mechanical form in the repo** (an accepted plan finding stays `accepted` and nothing links it to a commit). The line it would take: "Before ready, check every accepted plan finding and every done-when against the diff; anything not done is split out and named in the handoff." | cost: 1 line (in item 6) | saves: the "accepted plan finding not done" blockers | PR: with item 6 | needs: none
15. **Unrelated change bundled (2 lanes): no mechanical form** (the size cap counts lines, not whether they belong). The line it would take: "No change the goal does not need: a rewording or timeout tweak is its own PR." | cost: 1 line (in item 6) | saves: the bundling findings | PR: with item 6 | needs: none

No change on this list weakens or removes a check.

Which of these should I apply?
````

### Run B

A scratch repo, with the skill at `3c640da`: `git init`, one file (`app.py`), committed and pushed to a bare repo in the scratch dir as `origin`, so `origin/main` resolves. It has no `.chaperone/`, no `.github/` and no agent rules. `gh` runs with an empty config dir and no token, so every gh read fails.

```
format and lint | missing | `git ls-tree -r --name-only origin/main` -> `app.py` only; no `pyproject.toml`, `ruff.toml`, `setup.cfg` or `.flake8`; `command -v ruff` -> not found; time unknown: nothing configured to run
typecheck | missing | no mypy or pyright config (only tracked file is `app.py:1` `print("hello")`); `command -v mypy pyright` -> not found; time unknown
tests: one file alone | missing | no test files tracked (`git ls-files` -> `app.py`); no quick command named anywhere; time unknown: no quick command named
tests: quick set | missing | no quick command in agent rules, README or CI (none of them exist); time unknown: no quick command named
tests: stated bar | missing | no `AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md` or PR template (`fd -H -I . --exclude .git` -> `app.py`)
CI: every PR | missing | no `.github/workflows/*` or other CI config in `origin/main` (`git ls-tree` -> `app.py` only)
CI: time | unknown | `gh run list --event pull_request --limit 20 ...` -> exit 4 "To get started with GitHub CLI, please run: gh auth login"; origin is a local bare repo (`.../scratchpad/runb/origin.git`), not GitHub
CI: required checks | unknown | owner/repo does not resolve: `gh repo view --json nameWithOwner` -> exit 4 "gh auth login"; origin is not a GitHub remote, so the rulesets and protection reads could not be made
CI: known flakes | unknown | `pipeline-profile --section "Known flakes"` -> exit 1 "origin isn't a GitHub remote"; no agent rules or `CONTRIBUTING.md` to hold a list
agent rules: present and short | missing | no `AGENTS.md` or `CLAUDE.md` at the root or nested (`fd -H -I . --exclude .git` -> `app.py`)
agent rules: names the commands | missing | no agent rules file
agent rules: test bar and house rules | missing | no agent rules file; no repeated corrections found (review history unknown)
chaperone profile | missing | `git rev-parse --short origin/main` -> `e5396a5`; `git show origin/main:.chaperone/profile.toml` -> "fatal: path '.chaperone/profile.toml' does not exist in 'origin/main'"
local hooks | missing | `git config core.hooksPath` -> unset (exit 1); `.git/hooks` has only `*.sample`; no `.pre-commit-config.yaml`, `lefthook.yml` or `.husky/`
dependency audit | missing | no `.github/dependabot.yml`, `renovate.json`, CI or hooks; also no dependency manifest (no `pyproject.toml` or `requirements*.txt`)
secret scanning | unknown | no gitleaks or trufflehog in hooks or CI (none exist); `gh api repos/<owner>/<repo> --jq .security_and_analysis` not runnable: owner/repo unresolved (`gh repo view` -> exit 4 "gh auth login")
start command | missing | `app.py:1` is a runnable script (`print("hello")`) but no README or agent rules name `python3 app.py`
port per worktree | good | good: no server (`app.py:1` prints and exits, binds no port)
review history | unknown | GitHub: `gh pr list --state merged --limit 30 --json number` -> exit 4 "gh auth login" (origin not GitHub); ledger: `chaperone work list --all --status done --limit 500 --format jsonl` -> 143 done lanes, 0 with a `repo_slug` for this repo (no GitHub slug to match)

git status: tracked unchanged; new ignored: none

Repeated corrections: none. GitHub review history could not be read, and the Chaperone ledger has 0 done lanes for this repo.

1. Add a short root `AGENTS.md` (under 40 lines) that names the start command `python3 app.py` and the test bar ("keep only tests that check behaviour, none that restate the code"), and names lint, typecheck, one test file and the quick set as changes 2 to 4 land | cost: 10 min, about 30 lines, 0 CI time | saves: each lane stops guessing how to run, check and test the repo, and stops writing tests that restate code (fixes agent rules: present and short, names the commands, test bar, tests: stated bar, start command) | PR: `AGENTS.md` only | needs: none
2. Add `pyproject.toml` with `[tool.ruff]` and a rule set beyond the default (`select = ["E","F","W","B","I","UP"]`), checked by `ruff check` and `ruff format --check` | cost: 10 min, about 15 lines, about 2 s per run | saves: a review round on style and simple bugs per lane, and each check returns in seconds (fixes format and lint) | PR: `pyproject.toml` ruff section | needs: ruff (new dev dependency, not installed)
3. Add `tests/test_app.py` with one behaviour test (run `app.py` and assert it prints `hello`). The quick set is `pytest -q`, and one file is `pytest tests/test_app.py` | cost: 10 min, about 10 lines, about 1 s | saves: lanes get a test file to run on its own and a quick set under 30 s, instead of proving changes by hand (fixes tests: one file alone, tests: quick set) | PR: `tests/test_app.py` plus a `[tool.pytest.ini_options]` section | needs: pytest (new dev dependency for the repo; present locally at `/opt/homebrew/bin/pytest`)
4. Add `.chaperone/profile.toml` with `[smoke]` `python3 app.py`, `[tests] commands = ["pytest -q"]`, an empty `[cases] catalogue` and `[diff] code = ["*.py"]` | cost: 10 min, about 15 lines, 0 CI time | saves: Chaperone lanes get a smoke and test command from the base branch instead of each lane working them out (fixes chaperone profile; gives known flakes a home) | PR: `.chaperone/profile.toml` only | needs: none
5. Add mypy in strict mode (`[tool.mypy] strict = true` in `pyproject.toml`), checked by `mypy .` | cost: 10 min, about 5 lines, about 3 s | saves: type errors caught before review once the code grows past one line (fixes typecheck) | PR: `pyproject.toml` mypy section | needs: mypy (new dev dependency)
6. Add a GitHub Actions workflow `.github/workflows/ci.yml` (`on: pull_request: branches: [main]`) that runs `ruff check`, `ruff format --check`, `mypy .` and `pytest -q` | cost: 20 min, about 25 lines, about 1 min CI per PR | saves: every PR is checked without anyone running the checks by hand (fixes CI: every PR; makes CI: time measurable) | PR: the workflow file only | needs: a GitHub remote (origin is a local bare repo today) and GitHub Actions, plus changes 2, 3 and 5
7. Require the CI job on `main` through a branch ruleset | cost: 5 min, 0 lines, 0 CI time | saves: a red PR can no longer merge (fixes CI: required checks) | PR: no PR, a GitHub setting | needs: a GitHub remote and change 6
8. Add a pre-commit hook (`.pre-commit-config.yaml` running `ruff check` and `ruff format --check`) | cost: 10 min, about 10 lines, about 2 s per commit | saves: lint failures caught at commit instead of in CI or review (fixes local hooks) | PR: the hook config only | needs: pre-commit (new dependency)
9. Add gitleaks to CI (`gitleaks/gitleaks-action` step in `ci.yml`) and turn on GitHub secret scanning | cost: 10 min, about 6 lines, about 10 s CI | saves: a leaked token stops at the PR instead of in history (fixes secret scanning) | PR: one CI step | needs: gitleaks action (new CI dependency), a GitHub remote and change 6
10. Add `.github/dependabot.yml` for `pip` once a dependency manifest exists | cost: 5 min, about 8 lines, 0 CI time | saves: little today (no dependencies); later, outdated or vulnerable dependencies show up as PRs (fixes dependency audit) | PR: `dependabot.yml` only | needs: a GitHub remote and Dependabot

Which of these changes should I apply? Name them by number. Each one gets its own branch and PR.
```
