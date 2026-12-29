# r746: the repo's rule files in the review prompt

December 2026, for #746. Does a review find more when its prompt has the base branch's rule files
that match the changed files? Not on these changes: no gain, no loss.

Taken out again in #830: it showed no gain, as reviewers open those files themselves.

## How

`chaperone review eval`, 3 runs per build: main at b49280f7 and this change. 15 past changes:

- Eight past misses of a private repo with some 80 rule files: risks another review confirmed on a
  commit the lane's own review had passed. The set holds that repo's text and is not committed.
- The seven entries of `evals/review.toml` whose repos have a `CLAUDE.md` (passage, shepherd).

The other entries' repos have no rule file, so their prompts are the same and were not run. Each
clone's base ref was set to the entry's base, so the rules are those of that day.

## Result

| | main | with the rules |
| --- | --- | --- |
| Score (hit or clean, of 45) | 20 | 22 |
| Mean of one run, of 15 | 6.67 | 7.33 |
| Known bugs matched on the misses, of 36 | 8 | 7 |
| Findings that block on the misses | 16 | 13 |
| False alarms on the seven entries, of 18 | 6 | 3 |
| Tokens read from cache | 39.9M | 40.5M |
| Tokens written to cache | 9.9M | 9.9M |
| Output tokens | 839k | 802k |

- Read by hand, two of main's matches and one of the new build's are another fault that shares a
  word with the known bug. Both builds really find the same one bug, in every run.
- The false alarms differ on one entry only.
- Main's reviewers already open the rule files in the checkout by themselves, in the lane's copy,
  and quote them. That is the likely reason no more is found.
- One change there matches up to 40 rule files, and 32 KiB holds two or three of them.

What the change gives is therefore not more findings but the base's copy of the rules, and the same
rules in the recheck and for the extra reviewers.
