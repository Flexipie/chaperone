# `ask`, `attention`, `inbox`, `answer` and `overrule`

`ask`: write.

`attention record`: write.

`inbox`: read, unpaged, with `source_freshness`, lines without `--json`; asks GitHub for the merge queue state of lanes in review.
A question's row has `cause`, why the work exists: `stored: "..."`, `from the issue: "..."` or `not known: ...`, cut to one line.

`answer`: write, calls herdr. The owner by default. Without the owner's yes: never a session that has held the lane; an
orchestrator, but not on a `question.one_way` or one that asks for a yes to a command, and with `--why` on another question to the owner:
a lane's product or scope one, and any while full send is on.

`overrule`: write, calls herdr, starts `wake-orchestrator`. The owner by default. Of a waiver made while full send was on, or of a
fix no review was left to read, on a lane still open, the finding blocks again and a size is overturned, unless a newer waiver replaced it; a recheck stays granted.
