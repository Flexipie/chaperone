# Findings, and what differs on lean2, v21 and lean1

## The bar

Only a finding with `blocks` (a proven `blocker` or `risk`, not settled) or a check failing
on this head holds a lane; no other finding, gate or round does. One that does not block is
never fixed alone and never earns a verify: `pr open` lists it in the PR body as open, with
the outcome you give it (`finding label`, SKILL.md step 7). A comment one you delete or
shorten in a commit you make anyway, never disputing it.

`chaperone finding list --work <N>` lists every finding of every complete review of the lane,
any commit's (also its newest outside PR review's, `check` `pr_review`): `check_event_id`,
`finding_key`, `severity`, `title`, `body`, `path`, `line`, `head_sha` (the commit it was
raised on), `status`, and `blocks`, true for exactly the ones verify's "N finding(s) still
block" counts. `chaperone check run verdict --work <N>` replays the verdict: `decision`,
`why`, `not_proven`.

## The plan check (v21, lean1)

Step 3's `check run plan` runs a session (up to `plan_timeout`; `run_in_background: true`).
- `outcome` `ran`: fix the plan for each finding that holds; a `question` you cannot answer
  from the task, or one that needs a product call, is Needs you. Run again only after a real
  design change (each run is a paid session). Before the diff check, answer each `blocker`
  and `question` (on v21, every finding; `check` `plan_check`): `chaperone finding accept
  <event> <key> --reason "<how the plan acts on it>"`, `finding dispute ... --reason "<why it
  does not hold>"`, or for a `question` `finding answer ... --reason "<the answer>"`. Until
  each has one, `check run diff`, `review` and `verify` refuse; the PR body lists the rest.
  Answer any other before `check run review` or never. An accepted one the diff does not
  address blocks. Past `code_lines` on v21 it asks split or keep, as a finding you answer.
- `skipped`, `no_answer`: run again. Refused at `plan_attempts`, or because the commit already
  changes code: `chaperone check run diff --work <N>`, then `chaperone check waive plan --work
  <N> --reason "<why it cannot run>"`. Refused after an overturn: Needs you.
- Ready denied at `plan_or_no_code`: Needs you.

## Each blocking finding (v21)

Weigh it (`judgement.md`, "Weighing a finding"), then one of:
- It holds: fix it at the root and commit. The next verify's verifier rules it `fixed` only
  when it can name the line that fixes it.
- It is wrong: `chaperone finding dispute <event_id> <finding_key> --reason "<the reference
  that answers it>"`, a `file:line`, a repo rule or the task's text. The next verify's
  verifier rules on it: `refuted`, it stops blocking and the PR body lists it with the
  ruling; `verified`, fix it, or disputing again is the owner's: Needs you. A finding titled
  `owner:`, or one the owner overturned, is the owner's too: dispute it and Needs you, naming
  `chaperone finding waive <event_id> <finding_key> --kind disproved --ref <ref> --reason
  <why>`. Never argue in prose, the PR or the handoff.
- It holds but cannot be fixed in this lane (a repo rule forbids the edit, or it is outside
  the slice): `chaperone finding waive <event_id> <finding_key> --kind deferred --ref "<the
  rule, or the follow-up issue>" --reason "<why not here>"`. Never for one titled `owner:`,
  one the owner overturned, or a disputed one: those are refused.

Fix every blocking finding at once, then 5 and verify once. A third verify that stops at
`review` or `verdict`: Needs you. A `why` that names `review_rounds` and ends "needs you":
Needs you, with the findings that still block. One that says the lane "has one more by
itself": fix as for `review`, back to 5.

Verdict no: it stands for the tree; only a commit that changes the tree, or the owner waiving
or an independent session refuting a finding raised before it, reopens it. Fix what `why`
names; for something `not_proven`, add the proof the tree can carry or Needs you. `skipped`
with `no_answer`: verify again; past `verdict_attempts`: Needs you. Review not complete: a
lens or the verifier gave no answer; verify again, past `review_attempts`: Needs you.

## lean2

As lean3, but verify runs no `[tests]` and ready needs none: run the tests that touch the
change yourself before verify, and leave the rest to CI. No smoke carries or is skipped: every
new commit that changes code needs a new smoke.

## lean1

One review, one fix, one recheck. The fix fixes every blocking finding that holds, at the
root, in one go, with no dispute (it is the owner's: Needs you) and no deferral (refused
before the recheck). Then 5 and verify, which rechecks it. Defer what the recheck leaves open
(`--kind deferred --ref "recheck <event>"`), never with another commit; an `owner:` one, or a
`no`: Needs you.

## The outside PR review (v21, lean2, lean3, lean4; base profile `[review]` `daisy = true`)

Beside step 7's CI watch, after every `pr open` push, in the background:
`/Applications/daisy.app/Contents/MacOS/daisy-cli reviews wait --pr <owner/repo#N>
--timeout-secs 1200` (it waits for the review of the PR's current head). Then:
- `done` true, status `reviewed` or `posted`: `chaperone reviews record --work <N> --job
  <job_id>`. A finding (`check` `pr_review`) a user or production would meet is fixed inside
  step 7's rounds (commit, 5, 6, `pr open`, wait again) and labelled `--outcome fixed
  --commit <sha> --reason "<one line>"`; any other `--outcome wrong|intentional|did_not_matter`, with
  `chaperone finding label`. Once the rounds are spent, label each one still open
  `intentional` with the reason `fix rounds spent` and go ready: the PR body lists them for
  the owner, and they are never a Needs you or a waiver.
- Exit 5 (the reviewer's app not running), status `failed` or `cancelled`, or `done` false at
  the timeout: `chaperone reviews record --work <N> --none "<why, and the job if one>"`.
- Then `chaperone pr open --work <N>` again, so the PR body shows the review and each outcome.
  Ready is refused (`pr_review_labelled`) while a finding of the newest recorded review has no
  outcome.

A lane that did this has handled the outside review itself: the orchestrator does not relay
its findings back as a send-back.
