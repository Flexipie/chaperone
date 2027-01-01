# `migrate`, `doctor`, `install`, `timer`, `slot`, `pipeline` and `hook`

`migrate`: write, no event. No actor.

`doctor`: read, calls herdr.

`install`: no ledger, writes the marketplace dir, calls claude.
A session open while it changes `hooks.json` keeps the old hooks: `inbox` and `doctor` name it until it is resumed.

`uninstall`: no ledger, removes the marketplace dir, calls claude.

`timer install`: no ledger, writes the timer's files, calls systemctl or launchctl.

`timer check`: read, no ledger, calls systemctl or launchctl.

`timer remove`: no ledger, deletes the timer's files, calls systemctl or launchctl.

`slot run`: reads and writes the session's lane, if it has one (in a smoke only the lane's repo is known, from
`$CHAPERONE_SLOT_REPO`).

`slot list`: read, no ledger.

`pipeline current`: read, no ledger. Hidden.

`pipeline limits`: read (the ledger only with `--work`). Hidden.

`hook`: read; `stop-failure`, `resume` and `prompt` write, as do `session-start` and `stop` that hand over an answer, any that
stops a session for its account, and `tool-batch` and `stop` in a bot's run. No actor. Hidden. The plugin sends `pre-bash` every Bash command. It denies a merge by gh in plain
form, to stop a mistake: every other way to build one is open. A lane that is done or cancelled keeps `pre-bash`.

`yes name`: write, when what the other machine knows is news; only for another machine's chaperone. Hidden.

`yes take`: write; as `yes name`. Hidden.

`yes kept`: write; as `yes name`. Hidden.

`suite wanted`: read; what `queue run` on another machine asks before it offers, `{items: [{work_id, repo, head, suite, needs}]}`.
Hidden.

`suite offer`: write, no event; JSON on stdin. Only from another machine's chaperone, as the owner. No actor. Hidden.

`suite record`: write; JSON on stdin. As `suite offer`; the event's actor is `queue`, `run`. No actor. Hidden.

`suite run`: internal, `queue run` starts it as a process of its own; no ledger, writes `clones/`, `checkouts/suite` and
`targets/suite-*` beside it, calls git, gh and ssh. Hidden.

`reread-machines`: internal, another command starts it as a process of its own. Hidden.
