# `work`

`work create`: write, `--dry-run`. `--source` is `linear`, `github`, `note`, `issue` or `manual`, else `invalid_input`; with a bot
run's key as `--source-id` it is stored as `bot` ([bots.md](../bots.md)).

`work get`: read. `owner_decisions.machines` is the `source_freshness` of the other machines' decisions.

`work list`: read, paged. `--status` takes the statuses of the contract.

`work claim`: write, `--dry-run`. `settings_warning` is there when the lane's `.claude/settings.local.json` was not written. Where
that is because git tracks the file, `session_flags` (a list of `claude` arguments) and `session_env` (an object of environment
variables) make the session light instead. Give both at every start, also with `--resume`: Claude Code does not keep them.
A server `mcp_servers` names is defined by the repo's `.mcp.json` or the caller's own `.claude.json`; the warning names one that is not.
The user's own skills and plugins stay on there, whatever `plugins` and `skills` name; a plugin's tool servers do not.
`next`, on a claim that is no renewal, outside a lane's or orchestrator's session, says that a session open before it is started again.

`work update`: write, `--dry-run`. `--status` takes the statuses of the contract.

`work heartbeat`: write with no event, `--dry-run`. Hidden.

`work cancel`: destructive, `--dry-run`.

`work handoff`: write, `--dry-run`; a ready or done one may call gh.

`work words`: write, `--dry-run`.

`work captures`: write, pushes.

`work handoffs`: read.

`work events`: read. Hidden.

`work ready`: write, `--dry-run`. Hidden. Without the owner's yes: never a session that has held the lane; an orchestrator up
to the repo's tier.

`work merged`: write. The owner by default.

`work sweep-merged`: write. Hidden.

`work go-on`: write. The owner by default.

`work rate`: write.
