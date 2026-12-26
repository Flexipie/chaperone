---
name: diagnose
description: Find the root cause of a bug, a failing test or smoke, or a red non-flake CI check before anyone changes code, then make the smallest complete fix. Use instead of guessing at a fix when the cause isn't obvious from the output. Runs in a fresh agent and returns the root cause as file:line with proof
allowed-tools: Read, Grep, Glob, Edit, Write, Bash
context: fork
agent: general-purpose
background: false
---

# Diagnose

Find where the system first went wrong, prove it, and fix it there with the least code.

$ARGUMENTS

That is the symptom, the worktree, and whether you may fix (`--fix`). Without `--fix`, change nothing.

- Cheap first: read the error and the code it names, the repo's known flakes, and whether the check also
  fails on the base branch (in a separate worktree, never by switching this one). When that proves the
  cause, go straight to the fix.
- Else get one command that shows the bug red: deterministic, fast, already run at least once, against the
  local setup. No such command, no hypotheses: report what you tried and stop. Then cut inputs and steps
  until removing any more makes the bug go away.
- Rank hypotheses, each with the result that would disprove it, and test the cheapest first, one at a
  time. Ask why until the answer is a wrong decision in the code, not a consequence of one. Revert what a
  disproved one made you change. Two fixes on one premise failed: test the premise before a third.
- Stop and report when three hypotheses are disproved, or the fix would touch more than 5 files.

The fix goes in the shared function every caller goes through, not a guard in each. Fix the same fault next
to it inside the task and list the rest. Keep one test that fails without the fix, seen red on the unfixed
code, if the repo's test bar allows it. Show the command green, remove your debug output, and commit with a
short plain message naming the root cause.

Report:

```
root cause: <file:line> <the wrong decision, one line>
evidence: <the command> red before, green after (or: not fixed)
fix: <commit sha, what changed> | not fixed: <why>
same fault elsewhere: <file:line list, or none>
rejected: <one bigger fix you didn't make, and why>
open: <anything that needs a product call>
```
