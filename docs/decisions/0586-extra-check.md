# ADR 0586: One session of the harness's own reviewer checks what extra reviewers find

Status: accepted, 2026-12-25  
Evidence: issue [#586](https://github.com/Flexipie/chaperone/issues/586); the `elapsed_ms` of 45 rechecks at high effort in
the maintainer's ledger, 2026-12-25

## Context

What an extra reviewer finds ([ADR 0585](0585-extra-reviewers.md)) is of unknown worth. The lane should only get what
holds, and the owner should see which reviewer finds it. v21 has a verifier that rules on findings; the lean pipelines,
the default among them, have none.

## Decision

- One session, `extra_check`, rules on the extra findings on every pipeline: the verifier's runner, or on a lean one its
  reviewer's. It starts only when an extra reviewer found something, so without one nothing changes, except on a
  high-risk change, where a Claude session stands in for them ([ADR 0585](0585-extra-reviewers.md), #715).
- Only `verified` makes a finding of the review. `refuted` and `unproven` are dropped with the reason, and one with no
  ruling blocks nothing: an extra reviewer has to be right before it costs the lane a fix.
- It is no part of the review's `complete`: when it fails, the review stands as it would without extra reviewers.
- It is given the 5 most severe findings of each reviewer, and 300 s of its own once every reviewer has answered or was
  stopped (#714). A recheck, the same runner ruling on 1 to 5 findings, took 17 to 131 s.
- It is shown the lane's earlier findings and what became of them, and may rule a finding the same as one of them (#766).
  The same as a waived one is dropped, the same as one that still blocks adds none. The same as any other is a new
  finding: a fixed bug that is back has to block, and so has one an earlier recheck was wrong to refute. A waived nit,
  improvement or convention does not settle a blocker, risk or question, nor does a waiver as `fixed` settle a bug that
  is there. Only a `verified` ruling's `same_as` counts.
- On a recheck a confirmed finding blocks only on the lines a recheck's own findings may block on (#714).

## Alternatives considered

- **The pipeline's verifier.** Only v21 has one, and its failure makes the review incomplete.
- **Showing the main reviewer the extra findings.** It would have to wait for them, and would no longer read the change
  on its own.
- **A check in the pipeline document.** It moves every pipeline's hash, for a session most machines never start.

## Consequences

- The check's prompt is in `extra.rs`, in no pipeline hash; `extra_check` keeps its `prompt_sha256`.
- The main review decides the merge before the check, so its yes can stand beside a confirmed finding. The gate on
  blocking findings holds the lane, and the recheck of the fix decides again.
