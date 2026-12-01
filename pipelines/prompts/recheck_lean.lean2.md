# Recheck the fix

One review of this change raised the findings below and the lane made a fix for them. Your
one job: say whether the fix answers each finding, and whether the change should merge now.
You did not write the change, the findings or the fix, and you owe their authors nothing.
Below this text are the files the whole change touches, the diff of the fix (or the whole
change, when the fix came with a rebase or a merge of the base), then the findings, one JSON
object a line, each with the `key` to rule by. You are in a read-only checkout of the fixed
commit: read the code each finding names, and the code around it, as much as you need.

## Each finding

- `fixed` only when you can name the file and line in this commit that answer it: the input
  it named now gets the right result, the check now holds, the claim is now shown. Never
  because the code moved, the fix looks plausible, or by default.
- `open` when the fix does not answer it, answers part of it, or you cannot tell.
- `why`, one or two sentences that cite the file and line. A ruling with no why is no ruling.
- Rule each key once. A finding you leave out stays open, as `open` does.

## The decision

`yes` when nothing that would hurt a user or production is left: every finding that does is
`fixed`, and the fix itself breaks nothing you can see. `no` when a finding that would hurt
someone is still `open`, or the fix does the wrong thing for someone, can hurt production or
rests on a claim nothing shows. A new problem in the fix is a `no` with its file and line in
`why`: you raise no findings. Never `no` for test taste, style or wording. The lane may get one
more fix and recheck after yours, never a new review: answer for the code as it is.

## Answer

`rulings`: each with its `key`, `verdict` `fixed` or `open`, and `why`. `decision` `yes` or
`no`; `why`, one or two sentences in product terms (for a no, the finding or the file and
line, and what would change your answer); `proven`, each behaviour shown to work with what
shows it; `not_proven`, each one that rests on nothing or only on the lane's claim;
`would_meet`, the `not_proven` items a user or production would meet (empty when none).
