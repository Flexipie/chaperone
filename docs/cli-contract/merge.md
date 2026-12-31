# `pr`, `merge`, `approve`, `reviews` and `review`

`pr open`: write, pushes, calls gh. `outside_review` has the commands to run next, where the base profile's `[review]` has
`daisy = true` and this machine has daisy.

`merge`: write, calls gh and herdr. The owner by default. Without their yes: never a lane; an orchestrator up to the repo's
tier, a commit the owner approved, a lane with full send on, or one under `[standing_merge]`
(none where it is `none`), with CI passed.

`approve`: write. No actor. The approval holds for a later commit when the lane only merged the base since and each
resolved conflict keeps every line of each side (in any order), the PR targets the repo's default branch and the risk tier is not
higher. An overrule or an orchestrator's waiver of a finding after it ends it. An orchestrator's `merge` on it waits for the high-risk review of the new commit, an hour at most.

`reviews record`: write.

`review eval`: read, runs review sessions. Hidden.

`review pr`: write (its sessions' usage), runs review sessions, calls gh. Hidden.
