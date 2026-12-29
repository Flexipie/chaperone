# `migrate`, `doctor`, `install`, `timer`, `slot`, `pipeline` and `hook`

`migrate`: write, no event. No actor.

`doctor`: read. With the plugin installed it also calls herdr, and names each open lane or orchestrator session that runs on
older hooks than the installed ones.

`install`: no ledger, writes the marketplace dir, calls claude. It puts the hash of `hooks.json` in each hook's command, so that a
session says which hooks it runs on. Claude Code reads that file only when a session starts or is resumed: a session open during an
install that changes it keeps the old hooks, and `/reload-plugins`, `/compact` and `/clear` did not change that (2.1.358, headless).
`inbox` and `doctor` name it until it is resumed.

`uninstall`: no ledger, removes the marketplace dir, calls claude.

`timer install`: no ledger, writes the timer's files, calls systemctl or launchctl.

`timer check`: read, no ledger, calls systemctl or launchctl.

`timer remove`: no ledger, deletes the timer's files, calls systemctl or launchctl.

`slot run`: reads and writes the session's lane, if it has one (in a smoke only the lane's repo is known, from
`$CHAPERONE_SLOT_REPO`).

`slot list`: read, no ledger.

`pipeline current`: read, no ledger. Hidden.

`pipeline limits`: read (the ledger only with `--work`). Hidden.

`hook`: read; `stop-failure`, `resume` and `prompt` write, as do `session-start` and `stop` that hand over an answer, and any that
stops a session for its account. No actor. Hidden. Each call of a session with a
terminal, so not of a `claude -p`, keeps the hash it was passed in `<ledger>.hooks-<agent>`, written when it changed. The plugin sends `pre-bash` every Bash command. It denies a merge by gh in plain
form, to stop a mistake: every other way to build one is open. A lane that is done or cancelled keeps `pre-bash`;
of its other hooks only `stop` still answers, with its lane's next item.

`suite wanted`: read; what `queue run` on another machine asks before it offers, `{items: [{work_id, repo, head, suite, needs}]}`.
Hidden.

`suite offer`: write, no event; JSON on stdin. Only from another machine's chaperone, as the owner. No actor. Hidden.

`suite record`: write; JSON on stdin. As `suite offer`; the event's actor is `queue`, `run`. No actor. Hidden.

`suite run`: internal, `queue run` starts it as a process of its own; no ledger, writes `clones/`, `checkouts/suite` and
`targets/suite-*` beside it, calls git, gh and ssh. Hidden.

`reread-machines`: internal, another command starts it as a process of its own. Hidden.
