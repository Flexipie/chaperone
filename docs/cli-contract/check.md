# `check`, `verify` and `evidence`

`check record`: write. With `--outcome skipped`, `--reason` is `measure`, `investigation`, `docs` or `tests` for `plan_check`, and
`nothing_runs`, `attempt_failed` or `small_change` for `smoke`.

`check run`: write.

`check run plan` has `next` and `catalogue`, the states the profile's `[cases]` names, when a case may be missing.

`check waive`: write. `size` with no `--lines`: only a session that has held the lane. The others without the owner's yes: never
such a session, and as an orchestrator only the session that settles the lane's review (`finding.md`), at any risk tier. Once the owner
overturned the size or overruled its waiver, it is theirs on the lane. `second-review` takes the owner's yes from any agent.

`check overturn`: write. Hidden. Without the owner's yes: never a session that has held the lane; an orchestrator up to the repo's
tier.

`check list`: read.

`check prune`: read, removes directories. Hidden.

`verify`: write; with `--hand-off` pushes and calls gh. `hand_off` has `pr open`'s `outside_review`.

`evidence show`: read, no ledger.
