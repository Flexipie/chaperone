# `lanes`, `lane`, `explain`, `report`, `stats` and `plans`

`lanes`: read, unpaged, with `source_freshness`; the ledger alone without `--live` and `--merge-queue`; lines with `--merge-queue`
and no `--format`. `suites`: what a lane handed off ready needs a Mac for, `{name, commit, needs, ran}`, `ran` null while it waits.
`waits_for`: with `--live`, the command an idle lane waits for, else null.

`lane`: read; a page of text unless `--format` is given; with `--merge` calls gh. `card` in `merge_page`, and the same on a ready row of
`inbox`: `{problem, solution, effects, steps}`, as `work words --help` has them; a part nobody wrote starts with `not known:`. An older chaperone gives none.

`explain`: write, runs one session. Hidden.

`report`: read; a page of text unless `--format` is given.

`stats`: read (a write with `--scan-reverts`). With `--daily`: `{now, total, repos, prs}`, with `source_freshness`,
over every machine: of another one its last reading, never waited for. One that did not answer has its `error` there,
and the `age_secs` of its numbers, which still count; null when it was never read, and then it is in no number.
A lane's merged PRs count once the PR it holds is merged, on the day of the newest merge, as in `report`.
One closed and replaced is not waited for.

- `total`, and each of `repos` (with its `repo`; one with no merge in the 14 days is left out): `days` (14, the oldest
  first, each with its `day`), and `today` and `week`, each `{now, before}`.
- Each of those is `{start, end, merged, without_owner, start_to_merge_h, new_tokens_per_pr}`, each number
  `{value, lanes}`: `lanes` are the work ids it is made of, `<machine>:<id>` on another machine. `value` is null when it
  is known of none.
- `prs`: each of those PRs, with its lane, `machine` and `age_secs`, the `merged_at` it is counted on, `start_to_merge_h`,
  `new_tokens` (what the lane spent after a reopening goes to the PR after it) and `stepped_in`: any of `answered`,
  `approved`, `waived`, `overruled`, `sent_back`, `taken_over`, `reopened`, `cancelled` and `merged`, empty when the owner
  did none of them since the lane's merge before. `merged`: they merged it themselves, or it was above the orchestrator's
  tier (as is one of a lane with no measured diff) and no orchestrator is known to have. Never where its diff says the
  profile leaves every merge to the owner.
- The tokens of a lane's last turn before it was done can count for the PR after its reopening.

`plans`: read, unpaged, lines without `--json`; calls each AI tool, keeps the last readings beside the ledger.
