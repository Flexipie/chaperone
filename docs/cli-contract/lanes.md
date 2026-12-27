# `lanes`, `lane`, `explain`, `report`, `stats` and `plans`

`lanes`: read, unpaged, with `source_freshness`; the ledger alone without `--live` and `--merge-queue`; lines with `--merge-queue`
and no `--format`.

`lane`: read; a page of text unless `--format` is given; with `--merge` calls gh.

`explain`: write, runs one session. Hidden.

`report`: read; a page of text unless `--format` is given.

`stats`: read (a write with `--scan-reverts`).

`plans`: read, unpaged, lines without `--json`; calls each AI tool, keeps the last readings beside the ledger.
