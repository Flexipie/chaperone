# Bots

A bot is a task Chaperone ships, with a name. A run of it is an ordinary lane that Chaperone queues, without a tracker issue: it takes
a place in the queue, its PR goes through the same review and merge rules, and its tokens are counted. A repo or a setting can only name
a bot from the table below, never a command.

| Bot | What a run does |
| --- | --- |
| `checks` | Turns one written rule of the repo into a type, a lint rule or a CI check, in one small PR ([the task](../pipelines/bots/checks.md)) |

No bot runs by itself yet: `bots run` starts each run.

## A run

`chaperone bots run checks --repo owner/repo` puts one item in the queue. It waits for what an issue waits for (the repo at level `auto`, the
limits, the cap of ready PRs, `queue pause`), but for no plan of the repo's orchestrator. The repo's level is told as `will_not_start` when
it holds the run. `queue move` and `queue remove` work on it by its key.

The key is `bot/<bot>-<yymmddhhmmssmmm>/<owner>/<repo>#1`, with the millisecond it was queued in UTC. The lane is named by the first 40
characters after `bot/`, so the time is always in its name, however long the repo's is. `spawn` takes it as it takes an issue's key and gives the
title it was called with. What `spawn` or anyone else says the work is does not count: `work create` with such a key stores the source `bot`,
the title Chaperone ships and the repo it was queued for, and the first claim stores the task Chaperone ships. A key that `bots run` did not
queue is refused. The lane gets its task when its session starts, and its reviewers read the same text.

`spawn` for a repo whose tracker is `daisy` asks daisy for the key and refuses it: no bot runs there.

An older Chaperone shows the item as one its orchestrator must plan first, so it never starts it.

## What `bots list` shows

A row for each bot in each repo where it can start (level `auto`) or ran. With no such repo the bot has one row, `repo` null.

| Field | |
| --- | --- |
| `id`, `title`, `repo`, `machine` | `age_secs` too when the row is that machine's last reading |
| `paused` | By `bots pause <id>`, which holds the bot in every repo of the machine until `bots resume <id>`. A lane that works goes on |
| `running` | The lane that works now: `since`, and `on`, its PR or its key. Null when there is none, or it is blocked or waits for its merge |
| `runs` | The last 10, newest first: `at`, `key`, `ok` (false: it was cancelled or could not start), `result` in a few words, `said` (what its last handoff says), `opened` (its PR) and `became` |

`became` is `merged`, `open` or `closed without a change`: the ledger says a merge, GitHub the rest. Null: no PR, or not known.
`meta.source_freshness` has `machines` and `github`, each with what was not read and why.

## In the terminal UI

The page Bots (key `6`) has the same rows, and the last line of Home says of how many the last run failed, when any did. `↵` opens a
bot with its last runs, `R` queues a run in the row's repo, `p` pauses or resumes the bot; both ask first. The bots are read once a
minute, and only while Home or Bots is shown. A machine that was not read is named with the reason.
