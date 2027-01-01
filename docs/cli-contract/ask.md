# `ask`, `close`, `withdraw`, `attention`, `inbox`, `answer` and `overrule`

`ask`: write. A question to the owner, or with a command, needs `--checked`; one an orchestrator passes on to the owner may lack it.
`--repo`: from its running orchestrator, with a command, for the owner alone. Its row has `work_id` null and
the repo as `key`, until that ran or `decide answered:<id>`.

`close`: write. The question's row then has `state` `closed` and `settled`, the reason.

`withdraw`: write.

`attention record`: write.

`inbox`: read (stores yeses), unpaged, with `source_freshness`, lines without `--json`; asks GitHub for the merge queue state of lanes in review.
A question's row has `cause`, why the work exists: `stored: "..."`, `from the issue: "..."` or `not known: ...`, cut to one line.
Questions and PRs ready to merge have `decide`: `asks`, `where`, `why`, `checked`, `yes` (what a yes does),
`advice` and `by_hand`, each text, and `plan`, true if the answer approves or holds a plan. An unknown
part starts `not known: `. `card`, `now`, `why_asked`, `outcomes`, `older`: `inbox --help`.
A question of the orchestrator's while none is on, or it is paused, has `to` `owner`, and `nobody`, which says so. A `card` has `choices`: what the
orchestrator chose on the lane, each with its `id` for `overrule` and its `why`.

`answer`: write, calls herdr. The owner by default. Without the owner's yes: never a session that has held the lane; an
orchestrator, but not on a `question.one_way` or one that asks for a yes to a command. It says `--why`, which shows the answer to the
owner as a choice they can overrule, or `--changes-nothing`; on a question to the owner always `--why`: there it answers
a lane's product or scope one, and any while full send is on. A lane's `question.verdict_no` with no command goes to the orchestrator, whoever it was put to.

`step`: write. The owner by default.

`overrule`: write, calls herdr, starts `wake-orchestrator`. The owner by default. Of an orchestrator's waiver, on a lane still
open, the finding blocks again and a size is overturned, unless a newer waiver replaced it. Of an answer or a `decide --tell`,
the lane is told what to do instead.
