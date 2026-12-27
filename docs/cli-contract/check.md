# `check`, `verify` and `evidence`

`check record`: write. With `--outcome skipped`, `--reason` is `measure`, `investigation`, `docs` or `tests` for `plan_check`, and
`nothing_runs`, `attempt_failed` or `small_change` for `smoke`.

`check run`: write. Each session of `review` and `high-risk-review` gets, beside `REVIEW.md`, the base branch's rule files for the
files the lane changes: the `AGENTS.md` and `CLAUDE.md` of each folder above one, and the `.md` and `.mdc` files of `.agents/rules`,
`.claude/rules` and `.cursor/rules` whose `paths:` or `globs:` match one (or that have none). Most folders
first, counting those in an `AGENTS.md` or `CLAUDE.md` file's path or before the first `*` of the pattern that matches (none: 0),
32 KiB in all. The section names what it cuts or leaves out, the symlinks and `@` imports it does not follow (unless it reads the file they name), a submodule,
and a pattern it cannot read (`*` and `**` are all it knows), whose file counts as matching. The rules set no limit and skip no
file. `review eval` and `review pr` give the same.

`check waive`: write. `size` with no `--lines`: only a session that has held the lane. The others without the owner's yes: never
such a session; an orchestrator up to the repo's tier, and at any tier for `recheck`, once per lane, and for the `size` of a lane
that gave its own reason. `second-review` takes the owner's yes from any agent.

`check overturn`: write. Hidden. Without the owner's yes: never a session that has held the lane; an orchestrator up to the repo's
tier.

`check list`: read.

`check prune`: read, removes directories. Hidden.

`verify`: write; with `--hand-off` pushes and calls gh.

`evidence show`: read, no ledger.
