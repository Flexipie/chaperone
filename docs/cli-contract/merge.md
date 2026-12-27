# `pr`, `merge`, `approve`, `reviews`, `review` and `usage`

`pr open`: write, pushes, calls gh.

`merge`: write, calls gh and herdr. The owner by default. Without the owner's yes: never a lane; an orchestrator up to the repo's
tier, or a commit the owner approved, with every CI check passed.

`approve`: write. No actor.

`reviews record`: write.

`review eval`: read, runs review sessions. Hidden.

`review pr`: write (its sessions' usage), runs review sessions, calls gh. Hidden.

`usage report`: write. Hidden.
