# `orchestrate`, `brief`, `decide` and `summarize`

`brief`: read, calls herdr, lines without `--json`.

`orchestrate`: write, calls herdr. The owner by default.

`decide`: write, calls herdr with `--tell` and for a `stuck:` id. What `--tell` says is a choice the owner can overrule, with its
`--why`, unless `--changes-nothing`.

`summarize`: write. Hidden.

`wake-orchestrator`: internal, another command starts it as a process of its own. Hidden.
