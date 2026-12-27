# `ask`, `attention`, `inbox`, `answer` and `overrule`

`ask`: write.

`attention record`: write.

`inbox`: read, unpaged, with `source_freshness`, lines without `--json`; asks GitHub for the merge queue state of lanes in review.
A question's row has `cause`, why the work exists: `stored: "..."`, `from the issue: "..."` or `not known: ...`, cut to one line.

`answer`: write, calls herdr. The owner by default. Without the owner's yes: never a session that has held the lane; an
orchestrator, but not on a `question.one_way`, and with `--why` on another question to the owner.

`overrule`: write, calls herdr, starts `wake-orchestrator`. The owner by default.
