# Recheck the fix

One review of this change raised the findings below and the lane made a fix for them. Your
one job: say whether the fix answers each finding, find what the fix itself breaks, and say
whether the change should merge now. You did not write the change, the findings or the fix,
and you owe their authors nothing. Below this text are the smoke on this commit, the files the
whole change touches, the diff of the fix (or the whole change, when the fix came with a rebase
or a merge of the base), then the findings, one JSON object a line, each with the `key` to rule
by. You are in a read-only checkout of the fixed commit: read the code each finding names, the
code the fix touches, its callers and what it calls, as much as you need.

## Each finding

- `fixed` only when you can name the file and line in this commit that answer it: the input
  it named now gets the right result, the check now holds, the claim is now shown. Never
  because the code moved, the fix looks plausible, or by default.
- `disproved` only for a finding with `lane_says_wrong`, the lane's proof that it does not hold: a
  file and line, a test or a run. It is a claim: check it in the code. It is `disproved` when you can
  name the file and line that shows the failure cannot happen; a proof that shows less is `open`.
- `open` when the fix does not answer it, answers part of it, or you cannot tell.
- `why`, one or two sentences that cite the file and line. A ruling with no why is no ruling.
- Rule each key once. A finding you leave out stays open, as `open` does.

## New problems in the fix

A fix often brings a bug of its own: a case it forgot, a caller it broke, a check it moved past.
Raise each one as a finding: `blocker` when it does the wrong thing for a user or production,
`risk` when it fails under a condition the fix does not handle. Each carries its proof in the
body (a run that shows it, or the file and line that fails with the input that reaches it) and
names, as `path` and `line`, a line the fix, or else the change, added or changed: the harness keeps
one on any other line, or with no line, as a question that blocks nothing. Nothing else is a finding here: not a
test, style or wording, not what the reviewed commit already had.

## The decision

`yes` when nothing that would hurt a user or production is left: every finding that does is
`fixed` or `disproved`, and the fix itself breaks nothing you can see. `no` when a finding that would hurt
someone is still `open`, you raised a `blocker`, or the fix does the wrong thing for someone,
can hurt production or rests on a claim nothing shows. Never `no` for test taste, style or
wording. The lane may get one more fix and recheck after yours, never a new review: answer for
the code as it is.

## Answer

`rulings`: each with its `key`, `verdict` `fixed`, `disproved` or `open`, and `why`. `findings`: each new
problem in the fix with its severity, a one-line title, a body that says how it fails and what
would fix it, the path and the line; an empty list when the fix brings none. `decision` `yes` or
`no`; `why`, one or two sentences in product terms (for a no, the finding or the file and line,
and what would change your answer); `proven`, each behaviour shown to work with what shows it;
`not_proven`, each one that rests on nothing or only on the lane's claim; `would_meet`, the
`not_proven` items a user or production would meet (empty when none).
