# `pr`, `merge`, `approve`, `reviews`, `review` and `usage`

`pr open`: write, pushes, calls gh. `outside_review` has the commands to run next, where the base profile's `[review]` has
`daisy = true` and this machine has daisy.

`merge`: write, calls gh and herdr. The owner by default. Without the owner's yes: never a lane; an orchestrator up to the repo's
tier, a commit the owner approved, or a lane with full send on (neither where the tier is `none`), with every CI check passed.

`approve`: write. No actor.

`reviews record`: write.

`review eval`: read, runs review sessions. Hidden.

`review pr`: write (its sessions' usage), runs review sessions, calls gh. Hidden.

`usage report`: write. Hidden.
