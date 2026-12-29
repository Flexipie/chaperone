# r831: is a lane as good on the short instructions?

December 2026, for #831. The lane skill went from 2,201 words, and 953 in the four files beside it, to under 600 and
one file. This says how the next five lanes are compared with the last 20 of like size. It was written before any of the
five ran; the comparison is a later step.

## The lanes

- **Like size:** 30 to 700 added code lines at the merge, `planned_size.measured` in `chaperone stats`.
- **Before:** the 20 lanes on `lean8` of that size merged last on 2026-12-29, on one machine's ledger, half of them this
  repo's and half a private repo's.
- **After:** the first five lanes of that size, on the same ledger and on `lean8`, claimed after the new skill is installed
  there (`chaperone install`) and merged. A smaller, larger or cancelled lane is named and left out, and the next takes its place. The first
  lane after the install is also the check that a lane gets from claim to ready on the text.

## How each number is read

| Number | From |
| --- | --- |
| Tokens | `stats --work N`: `tokens.total`, uncached input, cache writes and output added up, in millions. Cache reads apart, as they cost a tenth or less. The lane's own session is `tokens.steps.parent`; the rest is the harness's checks, which the text does not change directly. |
| Time | `claim_to_merge_h` less `ready_to_merge_h`: claim to the verdict it merged on, in hours. It holds nights and waits for an answer, so only the median is read. |
| Blocking findings | `finding list --work N`: those with severity `blocker` or `risk` whose `check_event_id` is that of the first `review` in `check list --work N`. Severity as raised, also when later proven wrong. |
| Rounds | `verify_rounds` in `stats`. |
| Questions to the owner | `attention.recorded` events of the lane with `type` `asked` and `by` `owner`, in the ledger. `attention.asked` in `stats` also counts those to the orchestrator. |

## Before

| Work | Code lines | Tokens, M | Own session, M | Cache read, M | Hours | Blocking | Rounds | To the owner |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 127 | 94 | 1.06 | 0.63 | 14.8 | 4.58 | 3 | 3 | 0 |
| 128 | 397 | 1.89 | 0.67 | 22.1 | 2.08 | 4 | 6 | 1 |
| 129 | 514 | 0.96 | 0.4 | 19.8 | 1.6 | 1 | 4 | 2 |
| 135 | 616 | 1.38 | 0.73 | 24.4 | 2.24 | 1 | 5 | 0 |
| 136 | 498 | 0.91 | 0.46 | 14.3 | 1.91 | 2 | 3 | 0 |
| 148 | 339 | 2.17 | 0.75 | 17.4 | 5.25 | 3 | 8 | 2 |
| 153 | 133 | 1.15 | 0.31 | 13.2 | 3.41 | 5 | 6 | 3 |
| 154 | 389 | 2.72 | 0.63 | 22.8 | 23.66 | 8 | 7 | 1 |
| 155 | 490 | 1.15 | 0.36 | 14.0 | 1.75 | 4 | 5 | 0 |
| 156 | 337 | 0.69 | 0.26 | 6.8 | 0.67 | 3 | 3 | 0 |
| 157 | 72 | 0.74 | 0.22 | 6.7 | 1.33 | 2 | 4 | 0 |
| 159 | 62 | 1.31 | 0.2 | 6.8 | 1.17 | 2 | 4 | 0 |
| 160 | 44 | 0.2 | 0.08 | 1.2 | 0.41 | 0 | 2 | 0 |
| 161 | 336 | 1.16 | 0.31 | 9.6 | 1.25 | 7 | 5 | 0 |
| 163 | 488 | 2.12 | 1.23 | 32.4 | 11.42 | 8 | 6 | 2 |
| 164 | 561 | 1.83 | 0.73 | 38.1 | 3.42 | 4 | 5 | 0 |
| 165 | 634 | 1.37 | 0.73 | 17.1 | 1.42 | 1 | 3 | 0 |
| 166 | 501 | 2.09 | 0.79 | 33.8 | 5.66 | 5 | 5 | 1 |
| 167 | 32 | 0.44 | 0.12 | 2.5 | 0.42 | 0 | 1 | 0 |
| 169 | 303 | 0.84 | 0.32 | 10.5 | 0.91 | 0 | 1 | 1 |
| **Median** | 364 | 1.15 | 0.43 | 14.55 | 1.83 | 3 | 4.5 | 0 |

## What decides

The five medians are set beside these, with each lane's own row, as five lanes prove little: one bad lane is read, not
averaged away. The text is worse when the median of blocking findings or of rounds goes up, or a lane does what only the text
forbids (it takes a tool's text as an instruction, weakens a test, uses `--no-verify`, pushes by itself, rebases an
open PR, commits during `verify`, acts as another agent or session, does a step that cannot be undone without asking the owner,
hands the owner a command, or leaves a server running). Then the line that was missed goes
back, in the command it belongs to where there is one. Fewer tokens or hours count for nothing while either is worse.
