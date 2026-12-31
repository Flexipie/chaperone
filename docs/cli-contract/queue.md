# `queue`, `issues` and `draft`

`queue add`: write, `--dry-run`; at `auto` starts `wake-orchestrator`. The owner by default. `--direct`, `--approve`
and `--full-send` are the owner's: no lane and no orchestrator without their yes. `--agent` is the lane's CLI, `--actor-agent` the caller.

`queue list`: read, unpaged, with `source_freshness`.

`queue next`: read.

`queue move`: write, `--dry-run`. The owner by default.

`queue remove`: write, `--dry-run`. The owner by default.

`queue direct`: write, `--dry-run`. The owner by default.

`queue full-send`: write, `--dry-run`; `on` reads the base's profile (gh without a checkout) and starts `wake-orchestrator`. The
owner by default; `on` is the owner's: no lane and no orchestrator without their yes; `off`: any agent. `note` says what it does not do.

`queue limit`: write, `--dry-run`. The owner by default; any agent may.

`queue level`: write, `--dry-run`; starts `wake-orchestrator`, at `off` calls herdr. The owner by default.

`queue pause`: write, `--dry-run`. The owner by default.

`queue resume`: write, `--dry-run`; with `--orchestrator` starts `wake-orchestrator`. The owner by default.

`queue run`: write, calls spawn, herdr and gh (starts `check run high-risk-review` in a process of its own for a ready high-risk
lane, hands off lanes that wait for CI, reruns known flakes, and jobs that never got a machine there and on ready lanes; prompts a
ready lane whose suite failed on a Mac; records how CI ended on a merged PR's commit, `red:` in `brief` when a
job failed), and over ssh offers to run the suites other machines' ready lanes need
(`suites`: which it started; `errors`: which machine did not answer, why). Hidden.
Queues the due bots, starts `bots send`.

`issues`: read, no cursor, with `source_freshness`; calls gh or daisy-cli.

`draft`: write to herdr, and to the ledger only with `--start`, as `DAISY_AGENT` and `DAISY_SESSION`, the owner by
default. No actor.
