# ADR 0513: The plan of a queued issue is a spec, released by the orchestrator's decision

Status: accepted, 2026-12-24  
Evidence: issue [#513](https://github.com/Flexipie/chaperone/issues/513)

## Context

An issue is explored and planned by its repo's orchestrator before a lane starts. The plan and its questions have to
outlive the session that made them, show like any other question, and reach the lane.

## Decision

Nothing new is stored but the owner's word on an item (`queue.marked`).

- The plan is a spec with a section for the issue's key. It is versioned, a lane reads it already, and `queue run`
  already names it to `spawn`.
- A question is on the work item the lane will claim. `ask --key` makes it under `spawn`'s idempotency key, `lane:<key>`,
  so there is one whichever comes first. A `queued` work item counts as no lane.
- The decision on `queued:<key>:<added_at>` releases the item. The queue reads the rest: an open question holds it.

## Alternatives considered

- **Columns on `queue_items`, or a table of plans.** A migration, which older binaries refuse to write after, for what
  specs hold, and the lane would need a second place to read.
- **Questions on the queue item.** `inbox`, `answer`, the UI and the lane's hooks all find a question by its work item.
- **The orchestrator releases an item after each answer.** It would have to be awake for the owner's answer to count.

## Consequences

- `spawn` must keep creating its work item with `lane:<key>`. With another key the lane would not see the answers.
- An item in a repo whose orchestrator is off starts with no plan, as before, unless a question on it is open, the owner
  refused its plan, or it is marked `--approve` and not yet approved.
- Taken out and queued again, an issue is planned again: its old plan is there to start from, its old questions are
  closed.
- A finished issue is not queued again, nor one whose cancelled lane was already reviewed (the owner's decision,
  2026-12-25). Its lane would go on with the first one's review and verdict, so follow-up work gets a new issue. A
  cancelled lane that was never reviewed reopens, with its old questions closed.
- A no to any one-way question holds the item, until the plan has changed and the owner was asked about it again.
