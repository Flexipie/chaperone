# Your scheduled bots

`chaperone bots list` shows the scheduled bots of every machine, and `bots run`, `bots pause` and `bots resume` act on one.
Chaperone runs no bots and knows none by name: on each machine it calls one command of yours, which does.

## The setting

`bots.toml`, beside the ledger (`chaperone/` in the user data dir) of each machine that has bots:

```toml
command = ["/home/me/bin/bots", "--json"]
```

It is a program and its arguments, never a shell line. A program with a `/` in it that does not start with one is found
from the folder of `bots.toml`, where the command also runs. Without the file that machine has no bots to show. A repo's
profile cannot name the command: a repo must not choose what runs on your machine.

## In the terminal UI

With the setting on any machine, `chaperone` with no command has the page Bots (key `6`), and the last line of Home says of
how many the last run failed, when any did. `↵` opens a bot with its last runs, `R` runs it now, `p` pauses or resumes it; both ask
first. The bots are read once a minute, and only while Home or Bots is shown. A machine that was not read is named with the
reason, and its bots stay as last read. Without the setting the UI shows nothing of this.

## What the command is called with

| Arguments added | It |
| --- | --- |
| `list` | prints the JSON below, within 10 s |
| `run <id>` | starts the bot now and returns, within 30 s: it does not wait for the run. What it leaves running must not keep its stdout or stderr open |
| `pause <id>` | starts the bot no more until `resume` |
| `resume <id>` | undoes `pause` |

It gets the environment of the caller, less what names an agent or a session (your own settings stay), so a bot never passes for the one that
started it.

Exit 0 is done. On any other, the last line of stderr is shown as the reason. An id is only ever one that `list` printed
just before.

## What `list` prints

```json
{"bots": [{
  "id": "sweep",
  "title": "Looks for flaky tests",
  "running": {"since": "2026-12-27T03:00:00Z", "on": "owner/repo#12"},
  "paused": false,
  "stopped": false,
  "next_run_at": "2026-12-28T03:00:00Z",
  "tokens_today": 120000,
  "token_limit": 500000,
  "runs": [{
    "at": "2026-12-26T03:00:00Z",
    "ok": true,
    "result": "one flaky test found",
    "said": "retry_twice fails when the port is taken",
    "opened": "owner/repo#40"
  }]
}]}
```

| Field | Rule |
| --- | --- |
| `id` | Required. 1 to 80 of `A-Z a-z 0-9 . _ -`, not `-` first, each once |
| `paused`, `stopped` | Required. By you, and by its daily token limit |
| `running` | Null when it does not run now; `on` is a repo, issue or PR, or null |
| `runs` | Required, `[]` before the first. Each needs `at` (when it began), `ok` and `result`, one plain line. The newest 10 are shown, newest first, so the first is the last run |
| `opened` | The issue or PR the run opened: `owner/repo#N`, or a tracker key |
| the rest | Null or left out when there is none |

Times are UTC as above. At most 50 bots and 1 MiB. Fields not named here are ignored. Every text is shown as one line of
at most 500 characters, with secrets and control characters taken out.

## What `bots list` adds

- On a bot: `machine`, and `age_secs` when the row is that machine's last reading. The id and the machine together name a bot.
- On a run: `became`, what became of what it opened: `queued`, `being built`, `merged`, `open`, `closed without a change` or
  `closed as completed` (an issue closed as done with no lane of it merged). The queues and lanes of every machine say it
  first, then GitHub. Null: nothing was opened, or it is not known.
- `meta.source_freshness`: `machines`, `queue`, `lanes` and `github`, each with what was not read and why. A command that
  fails is named there. With no other machine in `machines.toml` it is the error of `bots list` itself.
