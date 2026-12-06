# R389: Replaying the outside reviewer's bugs against the lean2 review

Status: 2026-12-06. Evidence for issue [#389](https://github.com/Flexipie/chaperone/issues/389). The prompt is [`pipelines/prompts/review_lean.lean2.md`](../../pipelines/prompts/review_lean.lean2.md), and the harness is `chaperone review eval` ([contract](../cli-contract.md#review-eval)) with [`evals/replay.py`](../../evals/replay.py).

## Answer

- **The new prompt finds about half as many again of the bugs the outside reviewer caught.** On the replay set, it found 33 of 97 bug instances, against 21 of 94 for the old prompt. The runs that found at least one bug went from 13 of 48 to 21 of 49.
- **It did not raise more of what lanes judged noise.** Findings matching ones a lane labelled wrong or did_not_matter went from 1 to 0.
- **It does raise more findings overall: 74 standing, against 44.** Of the findings that matched no replayed bug, there were 41, against 23. Nobody has labelled those, so this eval cannot say whether they are real bugs the outside reviewer missed or new noise. The `stats` labels on the next lean2 lanes will show which.
- **Cost:** 51 sessions each. Cache reads rose from 32.7M tokens to 39.5M, and output from 0.54M to 0.61M. The 2.1M token cap stopped 3 old-prompt runs and 2 new-prompt runs, all on the same two lanes. These are scored as `error`, the same outcome a lane gets.
- **On the checked-in set** (`evals/review.toml`, `--runs 3`, CONTRIBUTING's rule for a prompt change), both prompts score 30/36 once two real leftovers the new prompt found are listed as `known`. Before that, the new prompt scored 26/36 against 30/36. Details are below.
- **Still one session per review.** The recheck prompt, `rechecks = 2`, the caps and the gates are unchanged.

## Method

- **The set comes from the ledger, not from hand-picked cases.** `evals/replay.py` takes every merged lean2 lane (24) and the first daisy review of its PR. That review is the head the lane's own reviewer had passed. Every finding daisy marks `useful` with severity `risk` or `blocker` is a bug. The lane's own review findings whose newest label is `wrong` or `did_not_matter` are its noise. 17 lanes had at least one such bug, giving 35 bugs and 9 noise findings. The other 7 lanes had none.
- **The matchers were written before any run.** Each matcher is a finding's path plus words written from daisy's title. A review finding matches when it is on that path and its title or body contains one of the words.
- **The comparison:** Two debug builds with the same harness code, differing only in the prompt (pipeline hash `74522d29…` old, `a5972654…` new). Each ran `review eval --pipeline lean2 --runs 3` on the same set, in fresh checkouts, with the goal from the lane's newest handoff. No plan, smoke or earlier findings were given, which is the same for both prompts.
- **What stays local:** The set, the eval output and the clones stay on the owner's machine, because the repo is private. Only these aggregates are committed.

## What the prompt adds

The bug kinds come from the issue's list of what the outside reviewer kept catching:

- **A reading method:** read every other writer of each changed field, pair each dry run with its apply, and walk the done-when item by item.
- **Seven bug kinds to hunt:**
  - a second writer that overwrites a value someone set;
  - twins that disagree (a dry run and its apply, or a guard the sibling paths have);
  - a per-item figure computed over all items, or a thing counted twice;
  - a test that mixes a fixed date with the clock;
  - one failing record that halts a loop;
  - a done-when item that nothing shows;
  - docs or descriptions the change makes false.
- **A severity change:** a doc that someone acts on and the change makes false is now a `risk`, no longer a comment `nit`.

## Per-entry spread (counts only)

The gains are concentrated: 5 of the 17 lanes found more with the new prompt, 2 found fewer, and 10 were level. Seven lanes stayed at 0 under both prompts; this eval does not show why.

## The checked-in set

`review eval --pipeline lean2 --runs 3` on `evals/review.toml` ran with both builds, with no fallbacks. 3 of the 15 entries were skipped on both builds because the local clone lacks their commits.

- **Raw scores:** the old prompt scored 30/36 (mean 10.0) and the new one 26/36 (mean 8.67). That is inside CONTRIBUTING's rule, which rejects a change only when it scores 2 or more below main's.
- **Hits were close:** 5 of 9 old against 4 of 9 new. The passage loss bug went from 1 of 3 runs to 0 of 3.
- **False alarms rose from 2 to 5,** but 4 of the new 5 are real leftovers the set did not list:
  - the shepherd ⌘K actions page keeps the same captured-selection Return handler the change fixed on the palette, and it is still there on main;
  - a strain lane doc still describes the sheet mismatch the change fixed.

  These are the sibling-path and stale-doc kinds the new prompt hunts. Both are now `known` in the set. Each of those 4 runs raised only that one finding, so re-scoring the same runs with them gives 30/36 for both prompts (mean 10.0).
