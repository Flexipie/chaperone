# `lanes`, `lane`, `explain`, `report`, `stats` and `plans`

`lanes`: read, unpaged, with `source_freshness`; the ledger alone without `--live` and `--merge-queue`; lines with `--merge-queue`
and no `--format`. `suites`: what a lane handed off ready needs a Mac for, `{name, commit, needs, ran}`, `ran` null while it waits.
`waits_for`: with `--live`, the command an idle lane waits for, else null.

`lane`: read; a page of text unless `--format` is given; with `--merge` calls gh.

`explain`: write, runs one session. Hidden.

`report`: read; a page of text unless `--format` is given.

`stats`: read (a write with `--scan-reverts`). With `--daily`: `{now, total, repos, prs}`, of this machine's
ledger alone. A lane's PRs count once all of them are merged, on the day of the last, as in `report`.

- `total`, and each of `repos` (with its `repo`; one with no merge in the 14 days is left out): `days` (14, the oldest
  first, each with its `day`), and `today` and `week`, each `{now, before}`.
- Each of those is `{start, end, merged, without_owner, start_to_merge_h, new_tokens_per_pr}`, each number
  `{value, lanes}`: `lanes` are the work ids it is made of. `value` is null when it is known of none.
- `prs`: each of those PRs, with its lane, the `merged_at` it is counted on, `start_to_merge_h`, `new_tokens` (of a lane with
  two PRs, half each) and `stepped_in`: any of `answered`, `approved`, `waived`, `overruled`, `sent_back`, `taken_over`,
  `reopened`, `cancelled` and `merged`, empty when the owner did none of them since the lane's merge before. `merged`: they
  merged it themselves, or it was above the orchestrator's tier (as is a lane with no measured diff) and no orchestrator is
  known to have. Never where the lane's newest diff says the profile leaves every merge to the owner.

`plans`: read, unpaged, lines without `--json`; calls each AI tool, keeps the last readings beside the ledger.
