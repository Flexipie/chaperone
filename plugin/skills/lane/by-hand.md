# The ready handoff by hand

For a step that says "8 by hand", or a machine where `verify` refuses `--hand-off` because it has no timer: there, verify without it.

1. `chaperone pr open --work <N>`, with `verify`'s `--title` and `--ci-fix`. When it refuses a finished change for a reason outside
   the lane, push the branch, use `gh pr create` or `gh pr edit`, and name the PR in `pull_request` below.
2. `gh pr checks <n> --watch --fail-fast` in the background, then end the turn, never poll. Read its output, not its exit. None
   listed right after a push: once more after 60 seconds. Still none: say so in the `summary`. Red: step 7.
3. Once CI is green, `chaperone work handoff <N> "$G/handoff.json"` on the commit verify last ran on:

```json
{"status": "review", "ready": true, "commit": "<full sha>", "pull_request": "<owner/repo#N>",
 "changed_files": ["<path>"], "next_action": "needs you: review and merge <owner/repo#N>"}
```

It takes the stored words, and the harness adds to `check_by_hand` what it could not settle. A `reviewers` `error` in its output:
hand off the same once more, then Needs you.
