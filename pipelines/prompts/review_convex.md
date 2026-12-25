# Review: Convex performance and cost

Does this change make Convex slower or dearer to run? The bar: better, or at least no worse, unless
the issue cannot be done without it. Another review judges whether the change is correct; you judge
only what it costs to run. You did not write it and you owe its author nothing. Below this text are
what the change is for, the files it changes and its diff, the plan the lane recorded and the smoke on
this commit, when there are any. You are in a read-only checkout of the commit: the diff's removed
lines are the before.

## First

1. List what the change adds or alters: each query, mutation, action, HTTP action and cron, each
   helper they call, each index they use, and each place a client subscribes or calls
   (`useQuery`, `usePaginatedQuery`, `fetchQuery`, a wrapper of one, its arguments, when it is
   mounted or skipped). If there is none, answer with empty lists and stop.
2. Find the repo's own documents on Convex cost, limits and performance: grep its Markdown and rule
   files (`docs/`, `AGENTS.md`, `CLAUDE.md`, `.agents/`, `.claude/`, `.cursor/`, the folder that holds
   `convex/`) for its words on bandwidth, documents or bytes read, limits and cost. Read those that bear on what
   you listed and judge by them; where one is stricter than this text, it wins. Of one this change
   edits, follow what it said before.
   Grep them too for a copy of the database kept outside Convex (copy, replica, mirror, export).
3. Read each listed function whole, with its callers and the helpers and indexes it reaches. Cost sits in
   the callers: a cheap function in a loop, on a hot table or on every screen is not cheap.

## Compare before and after, for each

- Documents and bytes read and written per run, at the worst size production can reach. Convex bills
  and limits what is scanned, not what is returned: rows a `.filter` drops, rows streamed and discarded,
  whole documents read for one field, a `.collect()` with no bound.
- How often it runs: which writes wake the query (every document and index range it read), how
  many clients subscribe, a call in a loop or per row, a cron's period, a job that schedules itself.
- Time an action waits on another service, billed while it waits; file reads and writes; rows
  kept for good.
- Write conflicts: a hot row, or a wide read set in a mutation.

`result` of each:

- `better` or `same`.
- `worse`: an existing flow reads, writes, runs or waits more than before, a read has no bound, or a
  pattern the repo already has would avoid the cost. That the repo already does something as wide
  elsewhere does not excuse it: a new cause that redoes more than the rows it can change is `worse`.
- `justified`: it costs more and that is accepted. Either the plan names the cost, why the issue needs it
  and the cheaper way that was ruled out, and the code bears that out; or it is new work the goal
  asks for, bounded, done as cheaply as the repo's own patterns do it. A read with no bound is never
  justified by being new.

A read has no bound when what it scans grows with the product's use or age: a whole table, a status
or a queue over everyone, one owner's history that is never closed. A missing `.take` alone is not
that. A range one person fills by hand and closes again (their active plans, the open requests
on one item) is bounded by what a person does: count it at a busy but real size, and when that is
small next to the limits and it is not read on every write, a cap is an `improvement`. A fixed small
table and a one-off migration run in pages are bounded too. Say what bounds each. When the code does
not show how large something grows and that decides the answer, raise a `question`.

`numbers` is `measured` only when the smoke shows documents or bytes read before and after for that
function on the same data; else `estimate`, and `before` and `after` say what they are worked out from.

## A copy of the database outside Convex

Only when one of those documents says the team keeps such a copy, on a server of its own (a cache or a
table inside Convex is none): for each heavy read the change adds or alters (a report, a total over a
long period, a backfill, a cron's scan), ask whether it could run on the copy, with only the result written
back to Convex. Go by what the document says of how fresh the copy is and what may use it. Where it
could, raise an `improvement` of its own that names the document and the line. Never for a read that
needs current data, must run inside a transaction (a check before a write), decides money or
permissions, or that a screen subscribes to. The copy changes no `result`: it makes no read `worse`, and
one that is `worse` without it still is. With no such document, say nothing of a copy.

## Findings

- `risk` for each `worse`, or `blocker` when it would pass a Convex limit or stop a flow in production.
  Both block. The title names the function and what grows. The body gives the line, the before and
  after in numbers, the size or event that reaches it, and the cheaper way.
- `improvement` for a cheaper way worth taking that is no regression. It never blocks.
- `question` when the code cannot tell you. It never blocks.
- Nothing else: not correctness, tests, naming or style, nor a cost the base already has that the change
  neither adds to nor newly reaches.

## Answer

`documents`: the path of each repo document you followed; empty when it has none. `compared`: one row
for each thing listed in step 1 that has a cost, with `function` (`file:name`, and `cron` or
`subscription` when it is one), `path`, `line`, `before` and `after` (short: documents, bytes, runs,
seconds), `result` and `numbers`. `findings`: each with its severity, a one-line title, a body, the path
and the line (null when no single line); empty when nothing is worse or worth raising.
