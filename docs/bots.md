# Bots

A bot is a task Chaperone ships, with a name. A run of it is an ordinary lane that Chaperone queues, without a tracker issue: it takes
a place in the queue, its PR goes through the same review and merge rules, and its tokens are counted. A repo or a setting can only name
a bot from the table below, never a command.

| Bot | What a run does |
| --- | --- |
| `checks` | Turns one written rule or test of the repo into a type, a lint rule or a CI check, or removes one test that cannot fail or repeats another, in at most one small PR. Meant to run weekly ([the task](../pipelines/bots/checks.md)) |
| `changes` | Compares, over every repo and machine, the lanes before and after what changed in Chaperone, and fixes or undoes the one change that made them worse, in one small PR or one issue, or says that nothing is worth it. Meant for Chaperone's own repo, every other day ([the task](../pipelines/bots/changes.md)) |

## Switch one on

A bot is off until a repo or you switch it on for that repo, with both keys. A repo does it in `.chaperone/profile.toml`:

```toml
[bots.checks]
every_days = 7
token_limit = 3000000
```

You do it for any repo in `bots.toml`, beside the ledger (`chaperone/` in the user data dir), which wins over the repo's profile:

```toml
["owner/repo".checks]
every_days = 7
token_limit = 3000000
```

- **The profile is read from the base branch,** which `queue run` fetches first, so a PR switches nothing on until it is merged. It holds for
  its own repo alone, and `bots pause` wins over both files.
- **A repo at level `auto`** is the only one where a bot starts, as with every lane.
- **What cannot be read starts nothing:** a base that is not fetched, a file that does not parse, another key, a zero, or a name from no row of
  the table above. `bots list` says why in `unread`, `queue run` in `bots.unread`.

## When it runs

The timer's `queue run` queues a run when `every_days` have passed since the last one was queued in that repo, by the timer or by
`bots run`, and at once for a bot that never ran there. A machine that slept past several times queues one run, and the next is counted from
that one. A run you removed from the queue still counts as the last. A due run waits, and `waits` says for what, while

- an earlier run of the bot in that repo is not over, on any machine that can be read. One that did not start is over;
- the PR of one is still open, or GitHub does not say whether it is;
- another machine runs the bot in that repo, or may and was not read.

**One machine runs it.** Only the machine whose `machines.toml` names the others knows of them, so it leaves the bot to another that has the repo
at `auto`, every time: one the repo switched on is on there too, one from your `bots.toml` only where that machine's own file has it. Two machines that can neither read the other do not know of each other: have the repo at `auto` on one.

## The token limit

It counts the new tokens of the run's lane: fresh input, cache writes and output, with its subagents and Chaperone's own reviews, as `new_tokens`
in `lanes`. The limit is stored with the run when it is queued, so an edit counts from the next one. `bots run` takes the same limit where the
bot is on, has none where it is off, and queues nothing where the setting cannot be read.

A lane's tokens are counted after each round of its tool calls and at the end of its turn, so the last round, with the subagents and reviews in it, can
pass the limit. The run is then stopped: its lane is
cancelled with the reason, what it left running ends, and its result is `stopped past its token limit`. The bot starts again at its next time. You can
still ask its session what it did. A run you cancel yourself ends the same way, after its next tool calls. A
PR the run had opened stays open and holds the next run until you merge or close it. A run that is ready is not stopped, as it only
waits for its merge, nor one whose `verify` passed and that waits for its CI: when that fails and it works again, the limit counts again.
A run with a limit whose tokens cannot be counted at the end of a turn is stopped the same way, and its result says why. A count that is only slow
is made again at the next turn, unless none of its session's tokens were ever counted.
The count is the Claude Code hook's, so a lane in another CLI is not stopped.

## A run

`chaperone bots run checks --repo owner/repo` puts one item in the queue. It waits for what an issue waits for (the repo at level `auto`, the
limits, the cap of ready PRs, `queue pause`), but for no plan of the repo's orchestrator. The repo's level is told as `will_not_start` when
it holds the run. `queue move` and `queue remove` work on it by its key.

The key is `bot/<bot>-<yymmddhhmmssmmm>/<owner>/<repo>#1`, with the millisecond it was queued in UTC. herdr takes an agent name of 1 to 32
characters that starts with a letter and has no dot, so `spawn` calls a lane whose name does not fit
`lane-<its first 18 characters>-<8 of its sha256>`: two runs get two names, however long the repo's is. `spawn` takes the key as it takes an
issue's key and gives the title it was called with. What `spawn` or anyone else says the work is does not count: `work create` with such a key stores the source `bot`,
the title Chaperone ships and the repo it was queued for, and the first claim stores the task Chaperone ships. A key that `bots run` did not
queue is refused. The lane gets its task when its session starts, and its reviewers read the same text.

`spawn` for a repo whose tracker is `daisy` asks daisy for the key and refuses it: no bot runs there.

A run whose agent did not come up, or took no prompt for two minutes, has the result `it has not started yet: ` and why. The next `queue run`
tries once more; when that fails too it did not start: its result is `it did not start: ` and why, it takes no place in the limits and holds
nothing back. One whose agent shows a prompt of its own can still start once you answer that, so it keeps its place.
A run that took no prompt before its lease of a day was over did not start either, whatever its agent does. The next run that is
queued takes one that did not start out of the queue, or cancels it once its lease of a day is over.

An older Chaperone shows the item as one its orchestrator must plan first, so it never starts it.

## The numbers of every machine

`bots numbers` gives a bot what it compares: per machine and for every repo the lanes merged in the last `--days` (30) with their times, tokens,
rounds, reverts and what judged them (`judged_by`: each Chaperone build, with the profile it read), those not merged, the silent ones,
the questions, of a lane or (with no `work_id`) of a repo, with who asked them (`asked_by`, an orchestrator's own too) but those their asker closed unanswered, and the last `runs` of the bots that read every repo.

- **Ready** is the first time a lane was handed off ready: what came after it, a fix, a high-risk review or a Mac's suite, is in `ready_to_merged_min`.
- **The machine with a `machines.toml`** asks the others. One that does not answer is in `not_read`, and its last numbers stay, with their `age_secs`.
- **A machine that is connected to** can ask none. The timer of the one that connects out sends it the last 30 days, every 6 hours, while a bot that reads
  every repo is on there (`reads_every_repo` in `bots list`).
- **Of a repo `[repos]` does not let run there** only numbers and times are sent: no name, key, title or question.
- **Reverts** are in a lane's `escapes` once scanned for: the timer does before it sends, `bots numbers` with `--scan-reverts`. `reverts_unknown` says why a
  lane with none may have one.
- **They are kept** in `machines-last/`, beside the ledger, with `names`: per repo its issue keys' starts, its issues' authors and its people, which `bots numbers`
  leaves out and the check below needs. `people` null: they could not be read, or no checkout is known (a repo not at `auto`).
- **`note`** says when no other machine is known.
- **`cannot_post`** says why the check below would now refuse whatever a run posts. Null: it can.

## What a bot that reads every repo may not post

`changes` reads what was recorded for every repo and posts in one, which may be public. Before anything of its run leaves the machine, its
branch, commits (also what a later one took out), PR text and issue are checked for

- the name or the owner of another repo in the ledgers;
- a key like one of its issues', or of a lane with no repo recorded;
- the full name, email or login of who committed there in the last year or wrote an issue, unless they commit in the bot's own repo too.

One that is found stops the push. So do names that cannot be read: a machine in `machines.toml` whose numbers never came, a file of them that
does not parse, or a repo whose people no machine could read. `verify` opens the run's PR and `bots propose` its one issue, both after
the check. A Bash command of its session with a `git push` or a writing `gh` anywhere in it is denied; what a script file or another tool runs is not read. `work captures` pushes nothing of it, as no check reads a picture.

The check does not know a first name alone, a repo name under four letters without its owner, quoted text, or a repo that was not named to
this machine, so the task tells the bot to use its own words.

**What the last runs found** is what their last handoff says, in `runs`, from every machine, also of a run that was stopped or ended without a PR.

## What `bots list` shows

A row for each bot in each repo where it can start (level `auto`) or ran. With no such repo the bot has one row, `repo` null.

| Field | |
| --- | --- |
| `id`, `title`, `reads_every_repo`, `repo`, `machine` | `age_secs` too when the row is that machine's last reading |
| `paused` | By `bots pause <id>`, which holds the bot in every repo of the machine until `bots resume <id>`. A lane that works goes on |
| `auto` | Whether the repo is at `auto` there |
| `every_days`, `token_limit` | The setting. Null: it is off there |
| `in_profile` | Whether the repo's profile has it on, also where your `bots.toml` changes the values |
| `next_run_at` | When it runs next; in the past: it is due. Null: it is off there |
| `waits` | Why it does not start then, though it is on |
| `unread` | Why it is not known whether it is on |
| `running` | The lane that works now: `since`, and `on`, its PR or its key. Null when there is none, or it is blocked or waits for its merge |
| `runs` | The last 10, newest first: `at`, `key`, `ok` (false: it was cancelled or could not start), `result` in a few words, `said` (what its last handoff says), `opened` (its PR), `became`, `status` (its lane's, or `queued`), and `tokens` of its `token_limit` (null: none recorded, no limit) |

`became` is `merged`, `open` or `closed without a change`: the ledger says a merge, GitHub the rest. Null: no PR, or not known.
`meta.source_freshness` has `machines` and `github`, each with what was not read and why.

## In the terminal UI

The page Bots (key `6`) has the same rows, with the next run and what the last one used of its limit, and the last line of Home says of how many the last run failed, when any did. `↵` opens a
bot with its last runs, `R` queues a run in the row's repo, `p` pauses or resumes the bot; both ask first. The bots are read once a
minute, and only while Home or Bots is shown. A machine that was not read is named with the reason.
