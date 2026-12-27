# `queue`, `issues` and `draft`

`queue add`: write, `--dry-run`; at `auto` starts `wake-orchestrator`. The owner by default. `--direct` and `--approve` are the
owner's: no lane and no orchestrator without their yes.

`queue list`: read, unpaged, with `source_freshness`.

`queue next`: read.

`queue move`: write, `--dry-run`. The owner by default.

`queue remove`: write, `--dry-run`. The owner by default.

`queue direct`: write, `--dry-run`. The owner by default.

`queue limit`: write, `--dry-run`. The owner by default; any agent may.

`queue level`: write, `--dry-run`; starts `wake-orchestrator`, at `off` calls herdr. The owner by default.

`queue pause`: write, `--dry-run`. The owner by default.

`queue resume`: write, `--dry-run`; with `--orchestrator` starts `wake-orchestrator`. The owner by default.

`queue run`: write, calls spawn, herdr and gh (hands off lanes that wait for CI, reruns known flakes, and jobs that never got a
machine there and on ready lanes). Hidden.

`issues`: read, no cursor, with `source_freshness`; calls gh or daisy-cli.

`draft`: write to herdr, and to the ledger only with `--start`, then the owner by default. Without it no actor.
