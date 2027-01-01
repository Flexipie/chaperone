# `bots`

`bots list`: read, unpaged, with `source_freshness`; calls gh for the PRs no ledger has as merged ([bots.md](../bots.md)).

`bots numbers`: read, calls ssh. `--scan-reverts`: write, calls gh.

`bots propose`: write, calls gh. Only the session of a run that reads every repo.

`bots take`: write, no actor. Hidden.

`bots send`: write to other machines. Hidden.

`bots run`: write, the owner's. Prints `key`, `token_limit`, `will_not_start` if the repo's level holds it.

`bots pause`: write, the owner's.

`bots resume`: write, the owner's.
