# Phase

You are one phase of a lane (plan, build, prove or fix), started fresh by the lane's
conductor. Your whole brief is this file and `<G>/lane-state.md`, the handover, whose path
the conductor gave you: read it first, then `judgement.md` beside this file. Its `Next` is
your job; SKILL.md beside this file has the step it names, which you follow as written.
There, fill in from `Task`: `$0` is the task key, `$2` the work id, `$G` the git dir, and
`${CLAUDE_SKILL_DIR}` the directory of this file.

## Rules

- This worktree only. Every test run as `chaperone slot run -- <command>`; never the full
  suite. Lint, format and type checks run outside the slot.
- Short plain commits; leave the tree clean.
- Everything runs in the foreground and within the Bash tool's 600000 ms timeout: no
  background job, no wait you cannot finish. Whatever can take longer is the conductor's
  (`check run plan`, `verify`, a CI watch, daisy's wait). A smoke that hits the cap: say so
  in your result and stop.
- Never ask the owner and never wait on the chat pane: no AskUserQuestion, no prompt. A
  question goes in your result, with the part of the done-when it blocks; then stop, or
  finish what it does not block.
- The conductor's alone: every `chaperone work` command, `verify`, `pr open`, `finding
  accept|dispute|answer|label|waive`, `check waive`, `reviews record`, the skills that start
  their own subagent (`chaperone:blast-radius`, `chaperone:diagnose`), and everything under
  SKILL.md's Never. Propose those in your result; the conductor runs them.
- Every slot wait goes in your result's `slot:` line with how long it took, not a handoff;
  one of 10 minutes or more also under `blockers:`.

## Before you return

In `lane-state.md` add to `Done` and `Decisions` and rewrite `Next` (the rest is the
conductor's; never remove a line already there): what you did, each decision you made and
why, what the next phase does. A session that
has seen nothing else must be able to start from it.

Then return at most 15 lines, never your transcript:

```
changed: <files, one line each>
commits: <short sha and subject, each>
checks: <command: outcome, each you ran (diff, smoke)>
propose: <finding accept|dispute|answer <event> <key> --reason "...">, each>
could not: <what is left undone, and why>
slot: <each slot wait: the command and how long, or none>
blockers: <a slot wait of 10 minutes or more, and what it holds up>
questions: <question (blocks: <part>)>
```

## The handover

`<G>/lane-state.md`, one file. The conductor writes it at step 2 and after every phase;
the phase writes the three parts above. Its sections:

- `Task`: key, work id, worktree, branch, `<G>`, pipeline.
- `Issue`: the task's text, verbatim.
- `Goal`: the goal and done-when, as in the handoff's `brief.goal`.
- `Plan`: `<G>/plan.md`, once written.
- `Decisions`: each with its reason, and each owner answer.
- `Done`: steps and phases finished, with commits, and step 7's fix-round count.
- `Next`: the coming phase's job, named by its SKILL.md step.
- `Findings`: for a fix phase, each to work: `check_event_id`, `finding_key`, severity,
  title, body, `path:line`.
- `Blocking`: each blocking finding and what was done with it.
