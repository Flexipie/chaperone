# r874: do lanes still need the passes that tidy comments and docs?

December 2026, for #874, part 1 of #836. `lean9` is `lean8` without the comment pass and the docs pass that `verify` runs
first. This says how the first five lanes on it are compared with the five before. It was written before any of the five
ran; the comparison is a later step, in #836.

## The lanes

- **Like size:** 30 to 700 added code lines at the merge, `planned_size.measured` in `chaperone stats`, as in
  [r831](r831-lane-instructions.md). This repo only.
- **Before:** the five lanes on `lean8` of that size merged last by 2026-12-30 12:40 UTC, the table below. A `lean8` lane
  merged later, #874's own too, is in neither group. All five were claimed after the short lane instructions of #848 merged.
- **After:** the first five lanes of that size on `lean9` to merge. A smaller, larger or cancelled lane is named and left out,
  and the next takes its place. `cohort.pipelines` in `stats` has the two kinds apart.

## How each number is read

| Number | From |
| --- | --- |
| Comments to cut, stale docs | The reader, below. |
| Tokens | `stats --work N`: `tokens.total`, uncached input, cache writes and output added up, in millions. Cache reads apart. The passes are the steps `tidy_comments` and `tidy_docs`. |
| Time | `claim_to_merge_h` less `ready_to_merge_h`, in hours, as in r831. The passes' own is `timing.tidy.total_ms`. |
| Rounds | The different `head_sha` of the harness's `diff` in `check list --work N`, for both groups. `verify_rounds` is that on `lean9`, but on `lean8` it counts the passes' commits, which also has a round that stopped at the smoke. |
| Findings on comments and docs | `finding list --work N`, those of the `review` check with no `same_as`: `kind` `comment`, or a `nit` or `convention` on a file in `docs/` or a `.md`. With no pass before it, the review may raise more. |
| Rounds they start | Of the rounds, those before which every finding still open was one of these. Read by hand from the two lists. |

## The reader

One fresh session, which is not told what is compared, reads all ten changes in one sitting:

1. For each lane, the diff of its squash commit on `main` against that commit's parent, and the files as that commit has
   them, with no `.git`. The ten are named A to J in a random order. The key is kept out of what the reader gets.
2. It gets the Comments rule of `CONTRIBUTING.md` and the same two questions for each: which comments the diff adds would
   you cut under this rule, and which lines of a doc, a help text or a comment did the change make false? Each answer is a
   `path:line` and a reason.
3. An answer counts when the line is there and, for a stale one, the code shows it is false. That is checked before the key
   is opened.

A change that names `lean9` or the passes gives itself away: it is still read, and named beside the result.

## Before

| Work | PR | Code lines | Tokens, M | Of it the passes, M | Cache read, M | Hours | The passes, min | Rounds | Comment and doc findings |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 184 | #860 | 203 | 1.47 | 0.23 | 17.1 | 1.0 | 1.8 | 7 | 0 |
| 187 | #865 | 623 | 3.12 | 0.45 | 26.9 | 0.91 | 3.0 | 11 | 1 |
| 189 | #866 | 132 | 0.81 | 0.13 | 6.8 | 0.58 | 1.1 | 3 | 0 |
| 191 | #867 | 460 | 2.07 | 0.34 | 22.0 | 1.08 | 3.3 | 6 | 2 |
| 194 | #871 | 55 | 0.43 | 0.06 | 2.6 | 0.33 | 0.4 | 1 | 0 |
| **Median** | | 203 | 1.47 | 0.23 | 17.1 | 0.91 | 1.8 | 6 | 0 |

## What decides

Without the passes is worse when the reader's comments to cut per 100 added code lines (all five lanes together), or its stale
lines (all five together), go up. Five lanes prove little, so each lane's own row is shown, and a rise that is one lane's is
read, not averaged away. Tokens and time decide nothing while either is worse. Where neither is, they say what the passes cost,
less what the review's extra findings and the rounds they start cost instead.
