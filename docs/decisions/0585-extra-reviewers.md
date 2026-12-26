# ADR 0585: Extra reviewers run in bwrap, beside the pipeline's lenses

Status: accepted, 2026-12-25  
Evidence: issue [#585](https://github.com/Flexipie/chaperone/issues/585); real runs of `cursor-agent` 2026.12.23 and
`agy` inside `bwrap` 0.9.0 on a made-up sample, 2026-12-25

## Context

A second opinion from another tool's model is worth having only if it cannot hurt: it may not write, run commands, read
secrets, hold `verify` up past its own time limit or change its verdict. The tools' own read-only modes were tried first:

- `cursor-agent --mode ask` still offers a shell, web fetch, web search and subagents. Deny rules in its
  `cli-config.json` refused each of them, a subagent's shell too. Its `--sandbox enabled` does not start inside `bwrap`.
- `agy` under deny rules still searched the web. As a custom agent whose `tools` is `[read_file]`, it had no shell,
  write, search or subagent tool. A path that is not in its allow list is refused, and that ends its answer.
- Both run the hooks of the folder they start in (`.cursor/hooks.json`, `.agents/hooks.json`), so a pull request could
  run commands in its own review. Started in an empty folder, neither did.
- Both report tokens. How a used-up account reads was not seen; it is a failure like any other, shown in the tool's words.

## Decision

- Each tool runs in `bwrap` with its rules written by Chaperone, started in an empty folder, the checkout read-only at
  `/repo`. Where `bwrap` does not work the tool is not run, and the result says so.
- They are no lenses: no pipeline or hash knows them, and since #715 (below) one gate asks whether one answered. What they find is in the review event's own `extra`, never in
  `findings`, so it cannot block, whatever severity it claims. Since [ADR 0586](0586-extra-check.md) one the harness's
  own reviewer confirms is a finding too.
- They start with the main review, on the same commit and material, and each has 20 minutes from its own start (#714,
  below). They run on every review, and on a recheck that may still raise findings, where they see only what changed.
- `agy` runs `gemini-4-neon-high` (#714, below).
- `verify` runs the tests beside them once the main review says yes, and waits for their answer before the verdict. The
  review is one event, stored when they are done, whatever the tests said. A main review that did not answer stops them.
- One with no answer in its last three runs on a machine is skipped there for an hour, then tried once (#614; a day before
  #715). An error at the
  start counts as no answer. What a stopped one printed is kept as evidence.

## Why `agy` did not answer (#614)

It answered none of its first six real reviews, each stopped after 290 to 339 s. Run on 2026-12-26 (`agy` 1.6.4) with the
harness's own command on two merged diffs of this repo, it neither hung nor waited for a login or a permission: at its default
effort it goes on reading files and thinking, up to 126 s in one turn.

| Diff | Where | Effort | Answer |
| --- | --- | --- | --- |
| #611, 106 KB | `bwrap` | default | none in 600 s (25 turns, 59 files read) |
| #611, 106 KB | no `bwrap` | default | none in 420 s |
| #611, 106 KB | `bwrap` | medium | 296 s, and none in 240 s on a second run |
| #611, 106 KB | `bwrap` | low | 94 s, 71 s |
| #611, 106 KB | no `bwrap` | low | 104 s |
| #608, 44 KB | `bwrap` | low | 69 s |

Low was the only effort that fitted the wait of 180 s after the main review, and 0 of 43 runs answered in it.

## Gemini Neon, with the time it needs (#714)

Run on 2026-12-26 with the harness's own command, `agy` 1.6.4. With `--model` the agent still had `read_file` and no shell,
web, write or subagent tool, though its `init` event lists them.

| Diff | High | Medium |
| --- | --- | --- |
| #611, 103 KB | 488 s, 282k tokens | 296 s, 169k |
| #681, 78 KB | 551 s, 406k tokens | 338 s, 201k |
| #693, 93 KB | 837 s, 341k tokens | 364 s, 170k |

High raised about twice as many findings as medium on these and on four of the changes below. The limit of 20 minutes
leaves room over the slowest, 837 s.

`review eval --extra`, one run each on nine past changes of this repo: the six of `evals/review.toml` and three whose bug
was found only after the lane (#362, #601, #688).

- **Finds:** 13 findings, 12 confirmed by `extra_check` and 1 dropped. 7 of the 12 were new, 5 repeated another finding.
- **Known bugs:** none of the four the main review missed (those three and one rustdoc link), so no entry's outcome changed.
- **False alarms:** none on the 3 clean changes. Whether the 7 new ones are real rests on `extra_check` alone.
- **Time and tokens:** 191 to 534 s, median 407 s; 118k to 332k tokens each.

## A high-risk change needs an answer (#715)

On 2026-12-26 all 34 reviews from 08:14 to 19:56 in the maintainer's ledger skipped both reviewers: `agy` had not answered in
time, and Cursor's team quota was used up until 2027-01-01. Nothing said so but a line in each PR.

- From lean7 on, the gate `second_review` holds a high-risk change until a second model that saw the whole change answered. An
  answer on a recheck, on a later review of only the diff since the last, or on a commit that was not high risk yet, does not
  count; the fixes after an answer do not ask for another.
- There a reviewer that failed is asked once more, but not one that ran out of its 20 minutes. When none answered, the
  pipeline's `second_review` session reviews: a fresh Claude session on another model than the main review's
  (`claude-sonnet-5-6`), on the same commit and material, never shown the main review. `extra_check` rules on its findings.
  While the lane has no answer it also runs on a later commit, on the whole change: beside the recheck, or alone when no
  other session reviews that commit. A commit can make a change high risk.
- When that one does not answer either, `verify` stops, and the owner decides with `check waive second-review`, which an
  agent runs only with the owner's words. It counts until the lane's next whole review.
- On any other change nothing waits. The PR body and the merge page always say who gave the second review, or that nobody did.
- The orchestrator of the repo where a reviewer missed for the third time hears of it, once until it answers again. A line per
  rest would come up to 24 times a day.

Cursor as the only stand-in was chosen first, and dropped for its empty quota. A Claude model shares more blind spots with the
main review than Gemini does, so it comes last.

## Alternatives considered

- **Lenses of the pipeline.** A lens that fails makes the review incomplete, which is what an extra one must never do.
- **Findings in `findings`, marked unconfirmed.** Every gate, count and page that reads the table would need to leave
  them out, and one that forgot would block a lane.
- **The tool's own read-only mode alone.** See above: it does not hold.
- **A second review event for a late answer.** Every reader of reviews (rounds, rechecks, verdict, merge page) would need
  to know it, and a finding both reviews made could not be marked so.

## Consequences

- `bwrap` cannot allow one host alone. No network but the model's rests on the tool having no shell and no web tool, so
  a new tool, or a big update of one, needs the same tries again before it is listed in `extra.rs`.
- `/etc`, `/usr` and `/opt` are readable inside, with the caller's rights.
- A `verify` killed while it waits leaves no reviewer running, but the main review was not stored yet and runs again. Its
  answer is in the evidence store.
- A login that is renewed inside the sandbox is not written back.
