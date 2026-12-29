# `check`, `verify` and `evidence`

`check record`: write. With `--outcome skipped`, `--reason` is `measure`, `investigation`, `docs` or `tests` for `plan_check`, and
`nothing_runs`, `attempt_failed` or `small_change` for `smoke`.

`check run`: write.

`check run plan` has `next` and `catalogue`, the states the profile's `[cases]` names, when a case may be missing.

`check waive`: write. `size` with no `--lines`: only a session that has held the lane. The others without the owner's yes: never
such a session; an orchestrator up to the repo's tier, and at any tier for `recheck`, once per lane, and for the `size` of a lane
that gave its own reason; while full send is on, any `size` and each further `recheck`, for the session that holds the repo's orchestrator lease; and with it off, for that
session, one more `recheck` each time every open finding it would rule on has a fix no review is left to read (`finding.md`). Once the owner
overruled a waiver of it, or overturned the size, that kind is theirs on the lane, full send or not. `second-review` takes the owner's yes from any agent.

`check overturn`: write. Hidden. Without the owner's yes: never a session that has held the lane; an orchestrator up to the repo's
tier.

`check list`: read.

`check prune`: read, removes directories. Hidden.

`verify`: write; with `--hand-off` pushes and calls gh. `hand_off` has `pr open`'s `outside_review`.

`evidence show`: read, no ledger.
