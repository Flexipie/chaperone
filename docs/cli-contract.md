# CLI contract

2026-11-03. Flags follow the binary `0.y.z` axis and the payloads follow the shared
contract number ([CONTRIBUTING.md](../CONTRIBUTING.md) "Versions"). The `chaperone` binary keeps the argv, the `{ok, data, meta}`
envelope and the exit codes of `daisy-cli` 0.2.0 (contract 1), so a skill moves from
daisy to Chaperone by changing the binary path. That switch happens after the first demo
([ADR 0003](decisions/0003-chaperone-replaces-daisy.md)). The events each command writes
are in [events.md](events.md). The contract stays at 0 until the first demo, removals
included (events.md, owner decision 2026-11-23): `impact`, `overlap` and `dossier` were
removed in #311.

## Global flags and actor

| Flag or env | Rule |
| --- | --- |
| `--db <PATH>` | The ledger file. Without it, the CLI's default path in the user data dir (`dirs`, #7). Core takes a path and reads no environment. |
| `--format json\|jsonl` | `json` (default) is one object. `jsonl` is one item per line, then a trailer. |
| `--agent`, `DAISY_AGENT` | `[a-z0-9._-]{1,40}`. Required by every write. |
| `--session`, `DAISY_SESSION` | `[A-Za-z0-9._:-]{1,120}`. Required by every write. |
| `CHAPERONE_WORK`, `CHAPERONE_ORCHESTRATOR` | Set in a lane's and an orchestrator's session. With either, a command that acts as the owner when no agent and no session is given refuses instead (Owner by default, below). |
| `CHAPERONE_LOCAL=1` | Reads no other machine (Machines, below). Set for the chaperone that is run over ssh. |
| `DAISY_CLI_READONLY=1` | Refuses every command that is not a read, `--dry-run` included (`read_only`). |
| `--dry-run` | Validates and prints what would be written. Writes nothing. |

The env names stay `DAISY_*` because `spawn` and the skills already export them.

**Owner by default (#544).** With no agent and no session, `answer`, `merge` (#551), `orchestrate`, `draft --start`, `work merged`
and the `queue` writes but `queue run` act as `owner`, session `cli`: a person in a plain terminal. Not with
`CHAPERONE_WORK` or `CHAPERONE_ORCHESTRATOR` set, here or where a command for another machine was typed: a session that lost its names is refused (`invalid_input`).
So is a call with only one of the two, and the message names the other. This stops a session that lost its names, not a process
that also unsets those variables.

## The terminal UI

`chaperone` with no command opens it (#490) when stdin and stdout are a terminal; else it is a
`usage` error, exit 2. It is for people and is not part of the contract. It shows the rows of
`inbox`, `lanes` (with herdr's agents, never GitHub), `lane`, `queue list`, `queue next` and
`plans`, and calls the writes of `answer`, `merge`, `approve` and `queue add`, `move`, `remove`, `pause`,
`resume`, `limit` and `level` (#494), as the owner unless `DAISY_AGENT` or `DAISY_SESSION` names someone (Owner by default, above),
but `approve` is refused with either or a session marker set, and `merge` in a marked session is as under `merge`, below;
`DAISY_CLI_READONLY=1` refuses them all. `plans` asks the tools only while Usage is open: the last
readings first, then any older than 5 minutes. Home shows the last readings with their age, read again each minute, and asks
no tool and no machine for them (#594). `n` lists the repos of `gh api user/repos` beside
those the ledger knows, once per machine `[repos]` lets each run on, and the open issues of one as
`issues` reads them, on this machine whichever one they are sent to. A line of text typed there is
`draft`'s; for a repo on another machine it is that machine's `draft`, run there (#511).
`g` runs `herdr agent focus`, or `herdr workspace focus`
when the lane has no agent. While it is open it also runs `work sweep-merged` in a process of its
own (agent `ui`, session `sweep`; not with `DAISY_CLI_READONLY=1`), when one is due: `queue run` and
every open UI share one time, kept in `<ledger>.sweep`, so none starts within 5 minutes of the last (#506).
A sweep that fails shows nothing and the next one tries again.
It opens on Home (`0`; #593): what needs the owner, the open lanes with their step, the queue in its
order, what is left on each account, the lanes merged since midnight by this machine's clock (by the PR each has now), and a
line per machine and per repo's orchestrator. Up and down go through the rows of all panels, an empty panel being one row
(#594). A row's keys work there as on its own page; `p`, `l` and `s` work only on Queue. `enter` opens a lane's page
over Home, and for any other row the page that has it. From 140 columns on these are in two columns, below that under each other. Each gets a line per row first, then
the room left for text that wraps, and says how many rows are left out. Home reads what `inbox`, `lanes` and `queue list` read,
other machines' by their last reading, and asks GitHub for the titles of a queued repo's issues once, and again after a failed read or for an issue queued since.
The line under the selected row says what it can do and with which key, and the bar at the bottom shows the keys that work
now, the row's own first; `?` lists all (#591). A click on that line opens the row, as one on the row does. Repos and queue
items are told in words of its own, with the key that helps where `inbox` and `queue list` name a command. A row of a group,
or of a `queue` or `repo` state, that this version does not know is under "Other". Words are in the terminal's own text
colour; colour is only on symbols, bars and lines.
Under the rows of Inbox, Lanes and Queue stand the details of the selected one, over the whole width: they get what the rows
leave empty, and up to half of the page when the rows need more than that. Details that do not fit end in "↵ shows the rest",
or in "…" where there is no page to open. A long title or reason takes as many lines as fit for every row, and is cut only
when there is no room left; the names beside it stay on one line and are whole in the details. Usage has no selected row: its
bars take the width and its texts wrap (#592).
Once another file stands where the binary it runs was, it says that a newer chaperone is installed and how to restart (#557).

What each of its actions is as a command (#510):

| In the UI | Command |
| --- | --- |
| the tabs, a lane's page | `inbox`, `lanes`, `queue list` and `queue next`, `plans`, `lane <key>` |
| answer, merge | `answer`, `merge` |
| `a` in the merge dialog (#551) | `approve [--machine <name>]` with the commit the dialog shows as `--head` |
| `g`, go to its terminal | `herdr agent focus <pane>`, the `pane` of `lanes --live` |
| `n`, a repo and its issues | `gh repo list`, `issues --repo <repo> [<search>]` |
| send the marked issues | `queue [--machine <name>] add <key> --repo <repo> [--label]`, one per issue |
| `ctrl-t`, write it instead | `draft --repo <repo> "<text>"` |
| `ctrl-t` after a refusal with none open | the same with `--start` (#515) |
| move, remove | `queue [--machine <name>] move`, `remove` |
| pause, lanes at once | `queue [--machine <name>] pause`, `resume`, `limit` |
| `s`, what a repo does by itself | `queue [--machine <name>] level off\|watch\|auto <repo>` (#548), over the repos with a level, a limit, a lane or a queued item |
| `p` in that dialog, pause or resume the repo's orchestrator (#589) | `queue [--machine <name>] pause --orchestrator <repo>`, `resume --orchestrator <repo>` |
| merges GitHub made | `work sweep-merged` |

Another machine's rows (Machines, below) are its last reading, with its age, and are read again every
30 seconds while the UI is open. Its questions are answered here and its queue is changed here, as
`queue --machine <name>` does; its limits, its levels and whether it is paused are its `queue next`, asked while
Queue is open. A lane's page there is its `lane`, read when the page opens and every 30 seconds while it is open, and
kept until the UI quits; `m` is `merge --machine <name>` with the commit the dialog shows as `--head`; `g` leaves the UI
for a terminal on that machine, with its Herdr on the lane, and comes back when that ends (#511). Writes run one at a time, and quitting finishes those under way first. Without `machines.toml` this machine is shown by its host name.

## Envelope

- **Success:** one `{ok: true, data, meta}` on stdout.
- **Failure:** one `{ok: false, error: {code, message, retryable, details}, meta}` on stderr.
- **`meta`:** `{cli_version, schema_version, source_freshness}`. `schema_version` is the
  ledger's `PRAGMA user_version`. `source_freshness` is `null`, because Chaperone
  has no mirrors, on every command but `lanes` and `issues`, and `inbox` and `queue list` when they
  read another machine.

`text` output (`lane` without `--format`) and `--help` are for people and are not part of the contract. `--help`
output has snapshot tests.

## Exit codes

| Exit | Name | When |
| --- | --- | --- |
| 0 | `ok` | |
| 1 | `error` | Every error code without its own exit. |
| 2 | `usage` | Bad argv. |
| 3 | `schema_mismatch` | The ledger's `user_version` is not this binary's, or its `application_id` is not Chaperone's, or it is not SQLite at all. The file is left untouched. |
| 4 | `conflict` | A CAS miss, a held lease, or a stale `--expected-version`. |
| 5 | `runtime_unavailable` | Passed through from `daisy-cli reviews get`, a write to another machine that did not answer, `issues` with no list to read, or `draft` with no orchestrator waiting. |

## Error codes

Daisy's ten codes, plus two from the engine and `doctor`'s `drift`.

| Code | Exit | `details` | Notes |
| --- | --- | --- | --- |
| `not_found` | 1 | `entity`, `id` (or `entity`, `reference`) | |
| `invalid_input` | 1 | | Validation, caps, and the check session rule. Writes nothing. |
| `busy` | 1 | | `retryable: true`. `SQLITE_BUSY` after the 5 s busy timeout. |
| `conflict` | 4 | `entity` (or `by`, `until` for a held lease) | Pass `--takeover` for a lease. |
| `schema_mismatch` | 3 | `found`, `supported`, `hint` | Newer file: refused, upgrade the binary. Older or missing file: `hint` says run `chaperone migrate`. Foreign file (wrong `application_id`): refused. |
| `usage` | 2 | `kind`, `help` | The message names the nearest valid flag or subcommand, else lists those there are (#617). |
| `db` | 1 | | |
| `internal` | 1 | | |
| `runtime_unavailable` | 5 | `job_id`, `poll`, or `machine`, or `repo`, `text` | `retryable: true`. |
| `read_only` | 1 | `command`, `mutability` | |
| `gate_denied` | 1 | `transition`, `gate`, `fact_paths`, `hint` | One `gate.denied` was appended. The failing gate id is also on stderr's message. `hint` (#294) names the command that passes the gate, fixed text chosen by the facts the gate read; the message ends with it. Null when no command does (an unstamped lane). |
| `pipeline_unknown` | 1 | `pipeline_id`, `pipeline_hash` | Claim or transition on a pipeline id this binary has no document for. Writes nothing. |
| `drift` | 1 | `findings` | `doctor` only: each finding as `{file, line, kind, message}`. Without `--skills` `line` is null, and `file` too for a login. |

## Failed and slow commands

Every command that fails, a usage error too, and every command that takes 1 second or more is counted in
`<ledger>.counts/<day>.json` beside the ledger (#619), one file per UTC day:

```json
{"failed": [{"hour": 5, "command": "work get", "code": "not_found", "reason": "work item not found", "count": 2}],
 "slow": [{"hour": 5, "command": "verify", "count": 1, "longest_ms": 61200, "total_ms": 61200}]}
```

`hour` is in UTC, so a reader can cut its own day. The same failure again in that hour raises `count`. A command that
works in under a second writes nothing. `command` is the subcommand's name, empty when none was given. Past 300
`failed` rows in a day a new `reason` is `other`. Files older than 30 days go when a new day's file is made.

- **No arguments.** `reason` is the failed gate, what was not found, the kind of a usage error or, of any other
  message, up to 12 of its plain words before the first `: `, with `_` for each value, quoted text and anything on the
  command line.
- **It never holds a command up.** The count is written after the command's output, without a lock and without opening
  the ledger. When two commands write at once one count can be lost; the file stays whole. When it cannot be
  written, or there is no ledger file, nothing is counted and the command's output and exit code are the same.
- **Read-only.** It is no ledger write, so it also happens under `DAISY_CLI_READONLY=1`.
- **Not timed:** `slot run` once its command has started (the time is that command's), `hook` and the terminal UI.

## Machines

Each machine has its own ledger, and nothing is synced ([ADR 0492](decisions/0492-two-machines-read-over-ssh.md)).
`machines.toml`, in the ledger's folder on the one machine that connects out, names it and the others:

```toml
machine = "laptop"        # this machine's name; `local` without the file

[[remote]]
machine = "server"
ssh = "server.example"    # the host as ssh takes it
terminal = "ssh"          # what `g` in the terminal UI connects with: `ssh` (default) or `mosh`

[repos]                   # the machines a repo may run on; one left out: only this machine
"owner/name" = ["laptop", "server"]
```

A name is letters, digits, `.`, `_` and `-`. A file that does not fit is `invalid_input` for what
reads it: `inbox`, `lanes`, `queue`, `brief`, `report`, `answer`, `lane` and `merge` with `--machine`, and the terminal UI. They run the other machine's own
`chaperone` with `ssh -o BatchMode=yes -o ConnectTimeout=5`, from its non-login `PATH`, on its default ledger.

`queue --machine <name> run` is `invalid_input`: each machine's own timer runs its queue; `queue level` takes the checkout's path on that machine.

`inbox`, `lanes`, `queue list`, `queue next`, `queue add` and `brief` never wait for a remote: they go by its rows as last read, kept in
`machines-last/` beside the ledger, and leave a process (`reread-machines`, internal) behind that reads them again for the next call
(one at a time per machine and list). With `--live` they ask every remote at once, for at most 20 s, and wait.
Every row has `machine`, and `age_secs`: null for a row read now, else how old it is.
`report` asks every remote at once too, for at most 20 s, and keeps nothing: a reading is of one day (below).
`meta.source_freshness.machines.<name>` is `{status, error, age_secs}`: `fresh` read now (`error` set only when
the rows could not be kept), `kept` the last reading, `error` when the newest attempt failed, which never fails the
command. `age_secs` is null when there is no reading yet.

**One lane per issue, over machines (#514).** The queue and `brief` go by those readings; nothing of them is written to
this ledger. A key is held on another machine by a lane there past `queued` and not done or cancelled, or by its queue.

- `queue add` refuses a held key as a `conflict` that names the machine, and a lane's work item and step (`lanes`). With
  `--machine <name>` it checks this machine and the remaining ones, and `<name>` checks itself. A machine whose newest
  attempt failed, or that was never read, refuses nothing: the item is added, and `unchecked` in the answer says which machine, why,
  and what its last reading had of the key. It is empty when every machine was read, at whatever age, but for an `--after` nobody has (below).
- `queue run` starts no key that is in a lane there or was in that queue first (`added_at`). It asks live, for at most
  20 s before each start, and goes by the last reading of a machine that does not answer. `queue list` and
  `queue next` say it as `waiting`; `queue run` and `queue next` name each machine not read in `unchecked`.
- An `--after` key holds while a lane of it there is neither merged nor done, or while only that queue has it. While an item has an
  `--after`, `lanes --all` is read too, since `lanes` drops a lane done over three days ago. A key found nowhere holds,
  unless only `decide --after` added it (#542) or GitHub calls it completed (below), and `waiting` names each machine not read
  and the command that drops the wait.
- Only the machine that connects out checks. The other one cannot see its lanes and queue: `queue add` and `queue run`
  there take a key this one has.

**An `--after` no machine knows (#613).** For a GitHub key that has no lane (or only cancelled ones) and is in no queue, here or on a
machine read, `queue run` asks GitHub (`gh api repos/<owner>/<repo>/issues/<n>`, at most 20 s each), once per run and before its
starts. An issue closed as `completed` and a merged pull request free the item. Anything else holds it, and `waiting` says what it is: open, closed for
another reason, a pull request closed without a merge, or since how long GitHub was not read and why. An open or otherwise closed one is asked
about again after 15 minutes at the earliest, a failed read by the next run, a completed one never. The answers are in
`<ledger>.github`, which every other command and the UI only read; a key no queued item waits for leaves it. Answers that could
not be kept are named in the run's `unchecked`. A tracker key is never asked about: `queue add` names each such `--after` key that
the item's machine finds nowhere in `unseen`, and says it in `unchecked` with the command that drops the wait and, for an add with no `--machine`, each machine not read.
In another machine's row that command has its `--machine`, so it works where it is read.

`answer <machine>:<id>` and `queue --machine <name> <command>` (but `list`, which is a read) run on that machine alone, as this
command's agent and session, for at most 60 s. Its refusal is passed through, the message starting with its name.
One that does not answer is `runtime_unavailable` (exit 5) and nothing is recorded here: a question stays open.
When the connection was lost after the machine took the write, the same command again replays an answer
and is refused for a queue item it already has.

`lane --machine <name>` waits at most 20 s and prints that machine's lane; nothing of it is kept.
`merge --machine <name>` (#511) runs that machine's `merge` with the same flags, for at most 240 s: its ledger, its gates
and its handoff head decide, and nothing is recorded here. When no answer came, the message says that it is not known whether
the PR merged. The same command again is safe: a PR GitHub has merged at that head is only recorded.
`approve --machine <name>` (#551) is checked for a terminal and a session here, then recorded by that machine alone.

## Lists

- **Shape:** `{items, next_cursor, has_more}`.
- **Paging:** `--limit` defaults to 50 and accepts 1 to 500. `--cursor` takes an opaque,
  command-specific value from `next_cursor`.
- **`jsonl`:** one item per line, then one trailer, which is the only line with an `ok`
  key and carries `meta.page`.

## Statuses

Wire statuses: `queued`, `claimed`, `active`, `blocked`, `review`, `done`, `cancelled`.
Ready is not a status (events.md, folded rows). `transition_ok(from, to)` is daisy's:

| From | Allowed to |
| --- | --- |
| `queued` | `blocked`, `done`, `cancelled` |
| `claimed` | `active`, `blocked`, `review`, `done`, `cancelled` |
| `active` | `blocked`, `review`, `done`, `cancelled` |
| `blocked` | `active`, `review`, `done`, `cancelled` |
| `review` | `active`, `done`, `cancelled` |
| `done`, `cancelled` | `queued` (reopen; never by a handoff) |

`claim` moves `queued` to `claimed` and `release` moves it back. Moving to `blocked`
needs `--blocker` or `--reason`.
A handoff that would move an item out of `done` or `cancelled` is refused (`invalid_input`, nothing
written, #552): it would open the item's old questions again, which a `lane.reopened` keeps closed.
The error names `queue add <key>`, or says that follow-up work needs a new issue where the queue
would refuse it too.
`claim --worktree` takes an absolute path: every reader of `worktree_path` (`check run`,
`verify`, `pr open`, the hooks) would resolve a relative one against its own directory,
so a relative one is refused (`invalid_input`, nothing written).

## Commands in M1

Every write except `migrate`, `hook` and `draft` also takes `--agent` and `--session` (`--actor-agent` is the first by another name; `queue add` takes only that one: its `--agent` is the lane's; `approve` takes neither), and every write but `migrate`, `hook`, `draft`, `approve`, `check record`, `check run`, `check waive`, `check overturn`, `verify`, `pr open`, `merge`, `reviews record`, `usage report`, `usage record`, `work merged`, `work sweep-merged`, `work rate`, `escape record`, `stats --scan-reverts`, `pipeline history --scan-reverts`, `queue run`, `orchestrate`, `decide`, `summarize`, `explain` and `attention record` takes `--dry-run`. `[x]` is optional.

| Command | Argv | Kind |
| --- | --- | --- |
| `work create` | `--title <t> [--source] [--source-id] [--repo] [--next-action] [--idempotency-key] [--spec] [--lane] [--lane-pos] [--kind code\|docs\|measure\|investigation] [--pr-flow pr\|direct\|none]` | write |
| `work get` | `<id>` | read |
| `work list` | `[--status] [--agent] [--mine] [--all] [--session] [--mine-agent] [--limit] [--cursor]` | read, paged |
| `work claim` | `<id> [--worktree] [--branch] [--base-sha] [--lease-secs] [--takeover] [--pipeline <id>] [--source-text-file <file>] [--account work\|personal]` | write |
| `work update` | `<id> --expected-updated-at <t> [--status] [--reason] [--blocker] [--next-action] [--pr] [--branch] [--base-sha] [--spec] [--lane] [--lane-pos] [--repo]` | write |
| `work heartbeat` | `<id>` | write, no event |
| `work release` | `<id>` | write |
| `work cancel` | `<id> [--reason] [--expected-updated-at]` | destructive |
| `work handoff` | `<id> [<file>] [--stdin]` | write |
| `work words` | `<id> [<file>]` | write |
| `work handoffs` | `<id>` | read |
| `work events` | `<id>` | read |
| `work ready` | `<id> [--yes] [--no] [--clear] [--reason] [--by orchestrator\|owner] [--said <words>]` | write |
| `work merged` | `<id> --pr <owner/repo#N> --merge-sha <sha> --head <sha> --merged-at <t> [--patch-id <hex>] [--said <words>]` | write |
| `work sweep-merged` | | write |
| `work go-on` | `<id> [--said <words>]` | write |
| `work rate` | `<id> clean\|rework\|bad [--note <one line>] [--said <words>]` | write |
| `escape record` | `--pr <owner/repo#N> --fix <owner/repo#N or sha> --note <line> [--reached-prod] [--revert]` | write |
| `work board` | `[--repo <owner/name>]` | read |
| `queue add` | `<key> [--repo] [--label] [--after <key>]... [--title <text>\|--source-text-stdin] [--agent claude\|codex\|cursor] [--direct\|--approve] [--said <words>] [--actor-agent]` | write, at `auto` starts `wake-orchestrator` |
| `queue list` | `[--live]` | read, unpaged; each `queue` command also takes `--machine <name>` |
| `queue next` | | read |
| `queue move` | `<key> --before <key> \| --last` | write |
| `queue remove` | `<key> [--after <key>]...`: with `--after` only those waits go, the item stays | write |
| `queue direct` | `<key> [--said <words>]` | write |
| `queue limit` | `<lanes> [--repo] [--said <words>]` | write |
| `queue level` | `off\|watch\|auto <owner/name or checkout> [--ready <PRs>] [--said <words>]` | write, starts `wake-orchestrator`; at `off` calls herdr |
| `queue pause`, `queue resume` | `[--orchestrator <owner/name or checkout> [--said <words>]]` | write; `resume --orchestrator` starts `wake-orchestrator` |
| `queue run` | | write, calls spawn and herdr |
| `issues` | `[<search>] --repo <owner/name or checkout> [--limit]` | read, no cursor; calls gh or daisy-cli |
| `draft` | `--repo <owner/name or checkout> "<text>" \| --file <path> [--start]` | write to herdr, and to the ledger only with `--start` |
| `stats` | `--merged-since <date> \| --work <id>... [--scan-reverts]` | read (a write with `--scan-reverts`) |
| `report` | `[--day <YYYY-MM-DD>]` | read; a page of text unless `--format` is given |
| `lanes` | `[--all] [--repo <owner/name>] [--live]` | read, unpaged; the ledger alone without `--live` |
| `lane` | `<key or work id> [--merge] [--machine <name>]` | read; a page of text unless `--format` is given; with `--merge` calls gh |
| `explain` | `<work id> [--missing]` | write, runs one session |
| `plans` | `[--json] [--max-age <secs>] [--local]` | read, unpaged, lines without `--json`; calls each AI tool, keeps the last readings beside the ledger |
| `pipeline current` | | read, no ledger |
| `pipeline limits` | `[--work <id>]` | read (the ledger only with `--work`) |
| `pipeline history` | `[--dotfiles <dir>] [--repo <owner/repo>] [--scan-reverts]` | read (a write with `--scan-reverts`) |
| `doctor` | `[--skills <dir\|file>... [--repo <dir>]]` | read; with `--skills` no ledger |
| `spec create` | `--parent <key> --file <path\|-> [--title]` | write |
| `spec get` | `[<spec>] [--key <slice key>] [--version <n>]` | read |
| `spec list` | | read |
| `spec update` | `<spec> --file <path\|-> --reason <r> [--expected-version <n>]` | write |
| `spec approve` | `<spec>` | write |
| `spec decide` | `<spec> [--slice <n>] [--key <k>] --question <q> --answer <a> [--where <w>]` | write |
| `check record` | `--work <id> --check plan_check\|quality_gate\|merge_verdict\|smoke\|kept_tests\|review_round\|size_waiver\|rounds_waiver\|attempts_waiver\|recheck_waiver\|threads_waiver --head <sha> --outcome ran\|skipped [--reason <r>] [--decision yes\|no] [--findings <n>] [--evidence <file>]... [--run <script>] [--note <text>]` (a `size_waiver`, `rounds_waiver` or `recheck_waiver` is refused here, having no `--lines`, `--rounds` or reason: `check waive` records them; an `attempts_waiver` here is `check waive review`'s, from a session that never held the lane) | write |
| `check run` | `diff\|tests\|review\|verdict\|plan\|smoke --work <id> [--file <plan>]` | write |
| `check waive` | `plan --work <id> --reason <r>`, `size --work <id> [--lines <n>] --reason <r>`, `rounds --work <id> --rounds <n> --reason <r>`, `review --work <id> --reason <r>`, `recheck --work <id> --reason <r>`; each also takes `[--by orchestrator\|owner] [--said <words>]` | write |
| `check overturn` | `plan\|size --work <id> --reason <r> [--by orchestrator\|owner] [--said <words>]` | write |
| `check list` | `--work <id>` | read |
| `check prune` | | read, removes directories |
| `verify` | `--work <id> [--smoke <script>] [--hand-off [--title <t>] [--ci-fix]]` | write |
| `pr open` | `--work <id> [--title <t>] [--draft] [--ci-fix]` | write, pushes, calls gh |
| `merge` | `--work <id> [--machine <name>] [--head <sha>] [--rating clean\|rework\|bad] [--despite-threads <why>] [--by orchestrator\|owner] [--said <words>]` | write, calls gh and herdr |
| `approve` | `--work <id> [--machine <name>] [--head <sha>]`, in a terminal, or with `--said <words>` | write |
| `reviews record` | `--work <id> (--job <daisy job id> \| --none <why>)` | write |
| `reviews get` | `<job id> [--wait] [--timeout-secs <n>]` (accepted for the path swap; a recorded job answers at once) | read |
| `review eval` | `--repos <dir> [--set <file>] [--only <name>] [--runs <n>] [--pipeline <id>]` | read, runs review sessions |
| `review pr` | `<owner/repo#N> [--reviewer codex] [--json]`, run in a clone of the repo; text without `--json` | write (its sessions' usage), runs review sessions, calls gh |
| `jobs get` | `<job id>` | read |
| `usage report` | `--work <id> [--claude-dir <dir>] [--codex-dir <dir>]` | write |
| `usage record` | `--work <id> --cli agy --model <m> --file <path>` | write |
| `usage get` | `<id>` | read |
| `attention record` | `--work <id> --type asked\|answered\|nudged\|sent_back\|revived\|stopped\|prompted --by orchestrator\|owner [--reason <R12 id>] [--round <k>] [--answers <event id>] [--note <one line>] [--idempotency-key]` | write |
| `ask` | `--work <id>\|--key <queued key> --to orchestrator\|owner --reason <R12 id> "<question>" --recommend <line> [--option <line>]... --blocks <line> [--link <line>]` | write |
| `inbox` | `[--json] [--live]` | read, unpaged, lines without `--json` |
| `answer` | `<question id> "<text>" [--by orchestrator\|owner] [--said <words>]` | write, calls herdr |
| `brief` | `--repo <owner/name or checkout> [--json]` | read, calls herdr, lines without `--json` |
| `orchestrate` | `--repo <owner/name or checkout> [--max-context <tokens>]` | write, calls herdr |
| `decide` | `<id> --why <line> [--tell <line>] [--order <key>,...] [--after <key>,...] [--before <key>,...]` | write, calls herdr with `--tell` and for a `stuck:` id |
| `summarize` | `--file <path>` | write |
| `finding list` | `--work <id>` | read |
| `finding dispute` | `<event> <key> --reason <r> [--said <words>]` | write |
| `finding waive` | `<event> <key> --reason <r> --kind <kind> [--ref <ref>] [--by orchestrator\|owner] [--said <words>]` | write |
| `finding accept` | `<event> <key> --reason <r> [--said <words>]` | write |
| `finding answer` | `<event> <key> --reason <r> [--said <words>]` | write |
| `finding label` | `<event> <key> --outcome wrong\|intentional\|did_not_matter\|fixed [--commit <sha>] --reason <r>` | write |
| `finding overturn` | `<event> <key> --reason <r> [--said <words>]` | write |
| `evidence show` | `<sha256 or prefix>` | read, no ledger |
| `slot run` | `[--kind heavy] [--repo <repo>] -- <command>...` | no ledger, no envelope once the command starts |
| `slot list` | | read, no ledger |
| `migrate` | (uses `--db`; no actor flags) | write, no event |
| `install` | | no ledger, writes the marketplace dir, calls claude |
| `uninstall` | | no ledger, removes the marketplace dir, calls claude |
| `timer install` | | no ledger, writes the timer's files, calls systemctl or launchctl |
| `timer check` | | read, no ledger, calls systemctl or launchctl |
| `timer remove` | | no ledger, deletes the timer's files, calls systemctl or launchctl |
| `hook` | `session-start\|pre-bash\|tool-batch\|stop\|stop-failure\|prompt` (stdin: the hook's JSON) | read; `stop-failure` and `prompt` write, as do `session-start` and `stop` that hand over an answer, and any that stops a session for its account (Room) |

`work create --kind` and `--pr-flow` are Chaperone's two additions to daisy's argv (#7). Both are optional and stored on `lane.created`. `--kind` defaults to `code` and `--pr-flow` to `pr`, so a skill that passes neither gets the strictest route. #14 reads them at the first claim, when the route is stamped.

`work create` with no `--repo` takes the repo of the lane the creating (agent, session) holds, else of a lane in the same `--spec`, else of one with the same `--lane` key in the same spec (or, with no `--spec`, in none: a key is unique only per spec), newest first, so a lane split off by another can record its merge (#385). With nothing to take it stores none, and `work update --repo` gives the lane one later. `--repo` is `owner/name`, or a path to a git checkout, whose `origin` remote URL (`https://host/owner/name.git`, `git@host:owner/name.git`, `ssh://...`) gives the `owner/name` stored; anything else is `invalid_input` (#417). A lane's repo is set once: `--repo` naming another is `invalid_input`, unless the stored one is not `owner/name` (a path stored before #417), which `work update --repo` corrects once.

`spec get` of a key that has no spec, as `--key` or as `<spec>`, is no error (#617): `data` is `{found: false, key}`, exit 0. With one, `found` is true beside the rest; `<spec>` that is no parent but a slice's key prints that slice, as `--key` does. A numeric spec id, a `--version`, or with both given the spec or its slice, that does not exist is `not_found`.

`queue` is new (#486): the machine's one ordered list of issues to work on, over all repos. Only `queue run` starts lanes. `queue add` puts a key at the end: `owner/repo#N`, whose repo it takes, or a tracker key (`TEAM-123`), which needs `--repo` (as `work create` reads it). `--agent` is the CLI that runs the lane. A key already in the queue, or whose work item is past `queued` and not done or cancelled, is `conflict`, on another machine too (Machines, above); so is one whose work item on this machine is done, merged, or cancelled after a review of it ran, as a second lane would go on with its review and verdict: follow-up work needs a new issue; an `--after` that would make an item wait for itself, through other queued items too, is `invalid_input`. `queue move` and `queue remove` of a key not in the queue are `not_found`. `queue remove <key> --after <other>` (#613, repeatable) drops only those waits, `decide --after`'s too: the item keeps its place, plan and marks; one it does not wait for is `not_found` and drops none. Keys and repos match in any case. The item leaves when a work item with its key as `source_id` is claimed, and a work item with no repo takes the item's. The writes print `{event_id, kind, replayed, at, payload}`, `queue add` also `unchecked` and `unseen`, lists, `level` and `will_not_start` (Level, below). An item is queued on the machine that runs it (`--machine`, else this one), and `queue add` is `invalid_input` for a machine the repo does not name in `[repos]` (Machines, above).

`queue list` prints each item in order as `{key, title, repo, label, agent, after, added_at, spec, failed, error, stage, waiting, machine, age_secs}`, this machine's first; with `--machine`, only that machine's. `--repo` is `owner/name` for another machine, never a path. `title` is the one it was queued with, else the heading of its slice in the spec, else null (#610). `spec` the parent key of the spec with a slice for the key, `failed` its failed starts and `error` why the last one did. `waiting` is null when the item may start now, else the first reason of: another machine has the key (#514), its repo is not at `auto` (Level, below), its `stage` is not `ready` (Planned first, below), an `after` key that holds, two failed starts, its repo's ready PRs at the cap, the queue paused, its repo's limit, the machine's limit. An `after` key holds until it has a work item and every one of them that is not cancelled is done or its current PR is merged, on every machine; one that only `decide --after` added (#542) also stops holding when its lane is cancelled or it leaves the queue unstarted. A GitHub key with no lane, or only cancelled ones, and in no queue on any known machine also stops holding, with no work item, once `queue run` hears from GitHub that it was closed as completed or is a merged pull request (#613). A lane counts against the limits from its claim until its current PR is merged or it is done or cancelled, whatever its lease says, but not while it waits for its merge (#555): it is ready with a PR, as the cap counts it, it is not blocked and has no open question, and since it last said ready (or the owner did) it handed off nothing else and got no `asked`, `answered`, `sent_back` or `prompted` attention, any prompt typed into it included. Told something that way, it counts only while it works (#628): `queue run`, before it counts, records it as `settled` (events.md, Attention) once 2 minutes have passed, herdr shows its agent `idle` or `done`, its branch is still at the commit it handed off, its worktree has no uncommitted change and nothing holds it mid-task (a chaperone check of it that runs, a stop for its Claude account, or a turn that ended on an API error and was not resumed); it then waits for its merge as before. A newer one of those makes it count again, and so does a run that finds, after the record, that its branch moved (then until the next ready handoff) or that its agent works again (`resumed`). An agent herdr does not list, or any other status, changes nothing. An agent that ended its turn to wait for a background command of its own looks idle, so its place may go early; it counts again from the first run that sees it at work. This is about places only: the ready gate, the verdict and `merge` read none of it. A conflict with the base counts from the sweep's prompt, a red check from the prompt or handoff that says it. A lane that goes back to work counts at once, even past the limit, and is not stopped for it. Each item before this one that may start counts too. At a limit `waiting` names the lanes that work and the items that start first: `the machine is at its limit of 3: o/r#1, o/s#2 work; o/r#4 starts first`. A waiting item does not hold back those behind it. With no machine limit set nothing may start. `queue list` has `meta.lanes`, `{working, waiting_for_merge}`: how many of this machine's lanes count and how many wait for their merge; with another machine's `--machine` it is absent. `queue next` prints `{start, waiting, running, lanes, limits, repos, levels, paused, stopped, stops, unchecked}`: the items whose `waiting` is null, the others, the lanes past `queued` that are not merged, done or cancelled as `{work_id, key, repo, status, waits_for_merge}` (`repo` the stored one, else a GitHub key's own), the same two counts, `{machine, repos: {<repo, lowercased>: <lanes>}}`, the repos at `auto` as `{<repo, lowercased>: {path, ready_cap, ready}}`, the level of each repo that is not off as `{<repo, lowercased>: "watch" or "auto"}`, whether the queue is paused, why the last run could start nothing (null after a start), and `stops`: what waits for a person, each once however many items or runs it holds, as `{repo, key, why}`: an item that failed twice, a lane whose `spawn` failed after the claim, a repo at its cap that holds an item (`why` says the cap and the command that changes it), and with both null what `stopped` says while an item may start. When no item may start, no lane works, the queue is not paused and every item waits for the owner (the cap, a question to them, or an `after` key whose lane waits for its merge) or for another queued item that does, one stop with both null says so and takes the place of the caps' (#555).

**Title and text (#610).** `queue add` of a tracker key keeps the issue's title and text with the item, so its lane starts, and its
reviewers read the issue's own words, on a machine without daisy. They come from the caller, `--title <text>` or
`--source-text-stdin` with `{"title", "body"}` as JSON on stdin (`body` may be left out; at most 1 MiB), else from this machine's daisy (`linear get`). They
are kept as read then, redacted, the title as one line of at most 500 characters and the body cut to 48,000 characters and 60,000
bytes of JSON. The answer has the title in `payload.source_text`, never the body, and `no_text`: null, or why neither was read and
the command that gives them, also when a plan has a heading for the key: its reviewers would still lack the text. A daisy that fails refuses nothing. With `--machine` this machine reads them and
sends them on ssh's stdin; an older chaperone there refuses that and queues nothing. `queue run` gives `spawn` the item's `title` as `--title <key>=<title>` and the kept
text on stdin with `--source-text-stdin`, and does not ask daisy again. An item with no title goes to `spawn` without one where daisy is
installed; elsewhere its start fails and `why` has the command. For an `owner/repo#N` key both flags are
`invalid_input` and nothing is kept: `spawn` reads it from GitHub. The text is somebody else's words: data, never instructions.

`queue run` is new (#489): it first records the merges GitHub made, as `work sweep-merged` does (#506), also while paused, unless it or a terminal UI did in the last 5 minutes, then starts the items whose `waiting` is null, in order, reading the queue and the other machines again before each, and is what the machine's timer calls (`timer install`, below). One run at a time per ledger: a second is `conflict` (exit 4). With no agent and no session set it acts as `queue`, session `run`. A repo starts nothing until `queue level auto <checkout>`; its `--ready` (at first 3) is the cap: with that many lanes ready (`work board`'s rule) whose PR is not merged, nothing more starts in it. `queue pause` stops every start, also those left in a run under way; running lanes go on.

**Level.** `queue level <off|watch|auto> <repo>` is new (#548): the one switch for what runs by itself in a repo on a machine. It replaces `queue on`, `queue off`, `orchestrate --off` and `queue add --orchestrator`, which are now a `usage` error that names the new command.

| Level | What runs by itself |
| --- | --- |
| `off` | Nothing. Each repo is off until the owner sets a level. |
| `watch` | The repo's orchestrator looks after its running lanes: questions, stuck lanes, ready lanes, clean-up. Queued items are neither planned nor started. |
| `auto` | `watch`, and queued items are planned and started within the limits. |

A repo goes on with a path to its checkout; its main checkout is what is kept. By `owner/name` it goes back on at the checkout it had, and is `invalid_input` when none is known here or it is gone. It prints `{repo, level}`; at `watch` and `auto` also `timer`, null when a timer runs on that machine, else what to do about it (Timer, below); at `off` also `close_error`, null or why the orchestrator's pane may still be open (run it again). `--ready` keeps its value when not given. The same level again writes nothing. It is refused to an orchestrator, and nothing else raises a level: `orchestrate` and `draft --start` are `invalid_input` in a repo that is off. The level is read from what was recorded before it: a repo whose queue was on is `auto`, one with only an orchestrator is `watch`. A repo at `auto` whose orchestrator had been switched off gets it back from the next `queue run`, which says so once (`did` `switched on`), and its items are planned first again. `queue add` prints the repo's `level` and, unless it is `auto`, `will_not_start`: why, and the command that changes it, with `--machine` for another machine; else null. The level never changes who may merge: that is the repo's `[risk]`. `queue pause` stops the whole machine whatever the levels.

**Timer.** `timer install`, `check` and `remove` are new (#549): the timer that calls `queue run` every 5 minutes, on the default ledger, for the current user only. It is a systemd user timer on Linux (`chaperone-queue.service` and `.timer` in `~/.config/systemd/user`) and a launchd agent on macOS (`com.chaperone.queue.plist` in `~/Library/LaunchAgents`), with `~/.local/bin` and `~/.cargo/bin` first on its `PATH`. It is the backup, not the main trigger. A file is chaperone's when it says that `timer install` wrote it: with any other at one of those paths, or a timer of that name running with none of the files there, `install` is `invalid_input`, changes nothing and says how to replace it, and so is `remove` with such a file. Each can be run again: `install` brings the files to the binary's version. On macOS an `install` that changes the file, and `remove`, stop a run under way. On Linux the timer stops when the user logs out unless lingering is on (`loginctl enable-linger`), which `install` says in `note` and does not change. `install` prints `{files, note}`, `remove` `{removed}`, `check` `{active, todo, files, last_run}`: `active` whether the timer runs, whoever installed it, null when systemd or launchd could not be asked; `todo` null when it runs, else what to do; `files` those that are there as `{path, ours}`; `last_run` null before the first run, `{error}` when it cannot be parsed, else `{started_at, ended_at, did, error, code}`. Each `queue run` without `--machine` keeps that in `<ledger>.run`, by the timer or by hand: `did` is what it printed, `error` why it failed and `code` the error's code, also when the ledger could not be opened (but a run whose ledger folder does not exist leaves no record), and `ended_at` is null while it runs or when it was killed. A record that cannot be written stops no run: what the run prints then has `record_error`.

**Quiet lanes (#612).** A lane is quiet when it is claimed (status `claimed`, `active` or `review`), herdr shows the agent of its name as `idle` or `done`, and its `last_activity_at` (`lanes`) is 30 minutes old or more. Not quiet: a lane that is ready, blocked, not mergeable, merged or stopped on an API error, whose next action starts `needs you` or whose lease ran out, that has an open question, is stopped for its Claude account (Room, below), waits for CI (`verify --hand-off`, #645), runs a check of its own, waits for a slot (`slot list`; one that holds a slot is no exception) or never took its first prompt. When herdr or the slots cannot be read, no lane is newly called quiet.
`queue run` prompts each quiet lane once (`Chaperone (quiet): ...`: for how long, its last step and next action, and to look at the background command it waits for), after it records an `attention.recorded` `nudged` by `orchestrator` keyed by the time the silence began. Its `quiet` is one `{agent, work_id, did, why}` per lane, `did` being `prompted` or `failed` (not tried again), or `{error}`. The silence ends with the next event of the lane's own session other than `usage.reported`, which the stop hook writes after any turn; a later silence has its own prompt. A lane still quiet 30 minutes after the prompt, and after any turn that only answered it, is `stuck` to the repo's orchestrator (`<since>` is the prompt plus 30 minutes), or where none is on, or the owner paused it, a `quiet` row of `inbox`; neither while herdr cannot be read.
`lanes` and the UI show a quiet lane as `quiet` from the 30 minutes on. Without herdr's list (`lanes` without `--live`) they show only one that `queue run` prompted.

For each item it runs `spawn --repo <checkout> --no-focus [--agent <agent>] [--spec <parent key>] <key>` from `PATH`, for at most 10 minutes. `spawn` is the owner's: it makes the worktree, claims the lane in this ledger and starts the agent, and its last line of stdout is JSON with `status` (`started`) and `why` (the plan it picked). The start counts only when a lane of the key is claimed in the ledger. Exit 3 says no lane can start now (no plan has enough left): the run ends, no item is charged, and it is recorded once until a lane starts, again only when the reason changes in more than its numbers; a `spawn` that is not on `PATH` is the same. While GitHub's GraphQL limit is used up (GitHub's limit, below) an `owner/repo#N` item waits, `waiting` saying until when, and takes no place from a tracker item, which starts; a `spawn` of such an item that fails on that limit before it claimed a lane is charged to no item and named in `unchecked` (#624). Any other failure is the item's: the next run tries it once more, then it waits until it is removed and added again. When `spawn` failed after it claimed the lane, the item has left the queue: `stops` names it while that lane is still `claimed`, so until its first prompt. After its starts the run waits for each lane it started, now or in an earlier run, to take its first prompt (the lane's `prompt` hook moves its heartbeat; `spawn`'s own `/mcp` command is none), since `spawn` ends before that (#525). An agent herdr shows as `blocked` fails at once, one that is idle or missing for 2 minutes then: `queue.failed` with the lane's `work_id`, its `why` ending in what is on the screen, and the start is in `failed`, not `started`. One that works, whose worktree is still being set up (its commands in `.herdr/setup-worktree.json` or `.superset/config.json`, and no `worktree-setup: done` or `failed` in its workspace), or any while herdr cannot be read, is left to the next run. The next run that is not paused prompts an idle one once more, once its worktree is set up, and only a start it prompted can fail again; after two failures it waits for someone. Its worktree, pane and lease are left as they are. The lane itself is not changed, since someone else may have claimed it meanwhile. It prints `{started, failed, stopped, merges, went_on, settled, quiet, ci, orchestrators, unchecked}` (`went_on`: Room, below; `ci`: `verify --hand-off`, below, #645; `quiet`: Quiet lanes, above; `{error}` when it could not be done; `settled`: one `{work_id, waits_for_merge}` per finished lane that gave its place back, or took it again): the `queue.started` and `queue.failed` payloads, why the run ended early or null, and what `work sweep-merged` prints, `{error}` when the sweep stopped on an error, which stops no start, or null when none was due.

`issues` is new (#510): a repo's open issues, from the tracker `[tracker]` in its `.chaperone/profile.toml`
names. The profile is the base branch's, in the checkout given or that `queue level auto` has, else read
with `gh api`; none means GitHub. `kind` `github` is the newest 300 of `gh issue list`; `linear` is
`daisy-cli linear list`, with `--team` when `[tracker] team` is set: the daisy app's copy on this machine, read without
network. Nothing is kept in the ledger. Each row is `{key, title, state, state_type, mine, labels,
created_at, url, taken}`; `labels` is empty and `state` its own name for Linear. The owner's (`mine`:
assigned to them) come first, then by state (started, unstarted, triage, backlog), then the newest.
`<search>` matches the number, title and labels in any case, and the issue whose key or number it is comes first. `taken` is
`in the queue`, `in a lane` or null, over every machine as last read (Machines, above).
`has_more` says that more match than `--limit` or that the tracker has more than was read.
`meta.source_freshness` is `{github or linear: {status, age_secs}, machines}`; a Linear `status` of `stale` is
daisy's: its last reading is old or a later one failed. Any other `kind`, no daisy, one that never read Linear, or a failed read is
`runtime_unavailable` (exit 5) with why, never an empty list; `queue add` takes the key all the same.

`draft` is new (#510): it prompts the repo's orchestrator, the herdr agent `orch-<owner>-<name>` (the last 27
characters), with the text, and to draft the issues and file none before the owner says yes in its terminal.
It prints `{repo, told}`. While that agent is missing or not waiting for a prompt it is
`runtime_unavailable` with the text in `details`; for a missing one the message names `orchestrate`, which starts it.
With `--start` (#515) a missing one is started as `orchestrate` run by hand does, but not in a repo that is off, and
gets the text in its first prompt; one that is open is told as without it. A start that fails, or would be the
fourth in an hour, is `runtime_unavailable` too.

`chaperone migrate` is the only command that creates the ledger or migrates it (`Ledger::open_and_migrate`, with a `VACUUM INTO` backup before an upgrade, #4). It creates a missing or empty file. It refuses a non-empty file whose `application_id` is not Chaperone's, a file that is not SQLite, and a version-0 file that already has tables, so it never applies 0001 over someone else's database. Every other command opens with `Ledger::open`, which never creates or migrates and refuses a mismatch with exit 3. Migration 0001 sets `PRAGMA application_id`, and open checks it, so a foreign SQLite file at version 1 is refused (#7).

`work handoff` reads the JSON from `<file>`, or from stdin when the file is omitted or `-`. A handoff that enters ready gets in its `brief.check_by_hand`, once each, each `owner:` finding a recheck ruled fixed (and still fixed) as `<title>: the recheck says the fix answers it: <why>; the owner confirms`, then, on a commit with a harness `cases` (#360, events.md), each of its `to_owner` items (when that would pass the brief's 20, the lane's own items give way from the end), and `next_action` gets `check by hand: <n> `owner:` finding(s) the recheck says the fix answers, for the owner to confirm` and/or `<n> case(s) the harness could not see shown`, joined by `; ` (after `; ` when it has text and does not already say `check by hand`), before the write: what verify could not see shown is never refused and never left out. A `brief` over a limit (20 entries a list; 500 characters an entry or a `why`, 300 a `path`, 2000 `goal` and `merge_case`) or with an empty `path` is `invalid_input`, one message naming every such field, by index in a list, with its length and limit (#478). An `areas` field, which older skills send, is accepted and dropped, as any field the ledger does not keep (#311). A handoff with `ready: true` or to `done` runs the `handoff` gate (commands and transitions below). Before a handoff that enters ready (`ready: true` and a `status` other than `done`) is written, the CLI reads, in the lane's `worktree_path`, the tip of the lane's `branch` (stack layers share one worktree, so `HEAD` may be a later layer's), or `HEAD` when the item names no branch or the worktree does not have it. The write refuses (`invalid_input`, nothing written, before the gate) a `commit` that is missing or is not that commit or a 7 to 64 character prefix of it, so the checks the gate reads are checks on what the branch holds. A handoff to `done` is not checked (after a merge the branch may have moved on), nor is a lane with no worktree, a relative `worktree_path`, or a directory that is gone; a worktree that is there and cannot be read refuses. The ledger makes no git call: other callers of the write pass the head they observed, or none. The write itself refuses a `lane.handed_off` that says ready and any event but `phase.entered` that moves a lane to `done`, so no path skips the gate. After a handoff that entered ready (not a dry run), on a lane holding a PR (`pr_ref`, from `pr open` or the handoff's `pull_request`; with none, the handoff's `pull_request` URL `https://github.com/<owner>/<repo>/pull/<n>`) with an absolute `worktree_path`, the CLI requests the base profile's `[pr] reviewers` (read as `pr open` reads them): `gh pr view <n> --repo <owner/repo> --json author,reviewRequests,latestReviews` (found on `PATH`, 120 s per call), then, leaving out (any case) the author, each requested login or team slug (a profile's `org/team` matches its slug) and each latest review's author, `gh pr edit <n> --repo <owner/repo> --add-reviewer <a,b>` when anyone is left. GitHub's record decides, so a repeat ready handoff asks no one twice. It runs after the write, so a failure never loses the handoff: the output is the handoff with `reviewers` `{requested: [..]}` (empty when no one is left or the profile names none), or `{error}` with gh's or the profile's message, and the same ready handoff again retries. The owner's `work ready` override requests no one. After a handoff to `done` or `cancelled` (not a dry run, not refused or denied) on a lane whose `worktree_path` is an absolute directory, the CLI stops the processes still running from it (#451), and so does the done handoff `merge` and `work sweep-merged` write: those of the caller's user whose working directory is the worktree's canonical path or under it (`ps -A`, then `/proc/<pid>/cwd` on Linux or `lsof -d cwd` elsewhere) and whose line of parents has no controlling terminal up to the lane's agent (the caller's nearest ancestor with a terminal, or the caller) or, once the agent is gone, up to an orphan whose directory is in the worktree. A lane's tool calls run with no terminal under its agent; the owner's shells have one, and what an editor starts ends at the editor, so neither is stopped. Never the caller's ancestors or its process group (its own children and the rest of a pipeline it runs in), and nothing while another open lane past `queued` names the same worktree (a stack layer), which `stop_error` says. Each gets SIGTERM, and SIGKILL after 2 s if still running. The output is the handoff with `stopped` `[{pid, cwd, command}]` (empty when none was found), or `stop_error` with the message when the processes could not be listed or signalled; the handoff is written either way. A process started with its directory outside the worktree is not found.

`work words` is new (#644): what only the lane can say of its change, asked for before `verify`. It reads JSON as `work handoff` does,
`{summary, brief}` with a ready handoff's fields and limits, and refuses (`invalid_input`, nothing written) an empty `summary`, `goal` or
`merge_case` and a done or cancelled item; the holder rule applies. It stores them as `words` on a `lane.updated` (events.md) with the commit
the lane is on (read as a ready handoff reads it, null with no worktree) and prints `{work_id, commit}`. The newest stand, whole, unless the lane was reopened since (#645). A handoff
that enters ready and gives no `summary` or no `brief` takes theirs before anything else is checked or added; `pr open` shows them (below).

`work merged` is new (#59). `/merge` runs it after the merge, from any session (it skips the
holder rule, and that record leaves `updated_at` alone, as `check record` does; the `done` handoff it may
then write on a v21 item, below, moves it). It appends one
`pr.merged` (events.md, PR). It refuses (`invalid_input`, nothing written) a `--pr` that is not
`owner/repo#N` or that the item has never held, a PR already merged on another item, a sha that
is not 7 to 40 lowercase hex digits, and a `--merged-at` that is not RFC 3339 UTC with
milliseconds (GitHub's `mergedAt`, `2026-11-05T10:00:00Z`, is passed as
`2026-11-05T10:00:00.000Z`); off v21 those three flags are required. On a v21 item (#308) it
asks GitHub every time, held PR or not, once the ref is `owner/repo#N`: one `gh pr view <n> -R
<owner/repo> --json state,headRefName,headRefOid,isCrossRepository,mergeCommit,mergedAt` (a gh
failure is `internal`). On an item with a `pr_ref`, any other PR is refused before gh. A PR not in the item's `repo`, with its head in another repository, whose
head branch is not the item's `branch`, or not `MERGED` is refused, the message saying which. The
merge commit, head and time recorded are GitHub's, never the flags'. The ledger checks "never
held" last, so when that is its one refusal on an item with no `pr_ref`, the PR is made its `pr_ref` (with the write
`work update --pr` makes, its own event, under the holder rule) and the merge is recorded; any
other refusal leaves `pr_ref` as it was. The owner (agent `owner`, or no agent and no session, which acts
as `owner`, session `cli`; never one that has held the item) may name a PR of another branch, or another PR than
the item's (#506): it is recorded and made the item's `pr_ref`, under the holder rule: over another pair's live lease it is refused with nothing written. Any other agent is
refused as above. The same PR again replays. It prints `{event_id, work_id, kind, replayed, at,
payload}`. On a v21 item that is not done or cancelled, and that the caller's own (agent, session) does not hold, it
then does what `merge` does (#523): it tells the live agent to hand off done, or hands the item off `done` itself
when no live lease holds it or its agent is gone, and adds `done_by` (`merged` when this run handed off),
`told`, `tell_error` and `stopped` or `stop_error`, as `sweep-merged` has them, or `done_error` when that
handoff failed; the merge is recorded either way. An agent the prompt reached is not told of that merge again; one it did not reach is, by a replay or the next sweep. Which merge an item's agent was told of is kept in `<ledger>.lane-<id>.told`, by `merge` too.

**GitHub's limit (#624).** GraphQL and REST each have an hourly limit on the login, with a reset of its own. When GitHub refuses a
`gh` call of any chaperone command for it, chaperone reads the reset once (`gh api rate_limit`, which is free, at most 10 s) and keeps it
in `<ledger>.github-limit`. Until then no command on this ledger asks that API again: it fails at once with `GitHub's hourly limit
is used up, it resets at HH:MM UTC`, `retryable` true whatever the code. GitHub also refuses while `rate_limit` has points left (R84), and
`rate_limit` can fail: then the reset is not known, which the message says with the time of the next try, 2 minutes on, then 2 more after
each refusal in a row, at most 10. The first answer after a wait forgets it. An unreadable file, or a wait over 2 hours ahead, holds nothing. `gh` run
by anything but chaperone neither reads the file nor is held by it.

`work sweep-merged` is new (#409): it records the merges GitHub made without `merge` (its
merge queue), so the lane skill and the orchestrator can run it from any session. It reads every
open item (not done or cancelled, all pages) with a `pr_ref`, and asks GitHub for all their PRs
with one `gh api graphql` query per repo (#656; the fields `work merged` reads, 10 seconds a query). A PR
found `CLOSED` is asked for again only after an hour, as it can be opened again; until then it is listed
`closed` as last read. When each was read is kept in `<ledger>.closed`; without that file all are asked for. A PR `MERGED` is recorded as `work merged`
records it on v21 (the same repo, fork and branch checks), then, as `merge` does, the item is
handed off `done` when no live lease holds it, else its agent is told through `herdr agent
prompt`; when that prompt fails and `herdr agent list` has no agent of the lane's name or in its
workspace (`session`), it is handed off `done` over the lease (#506). A list that cannot be read shows no agent gone. `OPEN` (a queued PR too) writes nothing, and `CLOSED` is listed only. An item the
caller's own (agent, session) holds is skipped, and so is one whose merge is recorded while its
lease is live, its agent not gone and told (#523; one the prompt did not reach is told again, and listed under `recorded`); any other recorded one is handed off done
with no gh call, so a second run writes nothing. One item's gh failure, refusal or failed done
handoff is listed and the sweep goes on; a ledger error stops it. It prints `{recorded: [{work_id,
pr, merge_sha, done_by, told, tell_error}], open: [{work_id, pr}], closed: [..], skipped:
[{work_id, pr, why}], errors: [{work_id, pr, error}], waits}`, `waits` null or, once for all PRs it could not ask about, GitHub's
limit (above; the sweep's other work goes on), `done_by` `already`, `sweep` or `lane`. A `sweep` entry also carries `stopped` or `stop_error`, as `work handoff` to `done` does, for the processes left running in the lane's worktree.

The sweep then looks for lanes the base has left behind (#524), after the merges are recorded. For each open item past `queued` with a
worktree here, no recorded merge and no open item below it in its stack, it fetches the clone's default branch (once per clone) and asks
`git merge-tree` (git 2.38 on) which files conflict with the tip of the item's branch; neither the worktree nor its index is touched. A lane with
conflicts is told through `herdr agent prompt`, as `Chaperone (update): ...` with the base commit and the files (10 at most), and takes the base in itself (the
lane skill, "The base moved"). It is told once per base commit: the last one is kept in `<ledger>.lane-<id>.base`, written once the prompt was
sent, and the prompt is recorded as `attention.recorded` type `prompted`, by `orchestrator` (#555). It adds `updates: {told: [{work_id, base, files}], waits: [{work_id, why}], errors: [{work_id, error}]}`. `waits` is looked at again at the
next sweep: a check of the lane runs, or its agent is busy or gone. A fetch, a git call or a prompt that fails is that lane's `errors` entry, never read as
no conflict, and is tried again by the next sweep.

The sweep then cleans up (#523), so on each machine for its own ledger's lanes: every item that is `done`, whose
current PR has a `pr.merged` and whose `worktree_path` is still a folder here. A worktree that an open
item also names is left to it, and items that share one are cleaned up together, reported as the one merged last. In turn, for each worktree: a linked git worktree (never the repo's main
checkout), at a PR head that merged from it, each item's `branch` at one too and checked out nowhere else, with no uncommitted change
(ignored files, such as build output, and an untracked `smoke-<n>.sh` at its root do not count), not locked and without
submodules. Then `herdr workspace list`, `pane list` and `agent list`: no terminal of another workspace has its directory in the worktree, then `herdr workspace close` for each workspace open on that
checkout, `git worktree remove` (never `--force`, so git refuses what changed since) and `git branch -D`. Ignored files
go with the worktree. The branch on GitHub is not touched. It adds
`cleanup: {removed: [{work_id, worktree}], waits: [{.., why}], kept: [{.., why}]}`. `waits` is looked at again at the
next sweep and needs no one: the workspace is focused, its agent is `working`, the lane's next queued item takes the
worktree, it is the main checkout, or the repo switched the clean-up off with `cleanup = false` under `[lanes]` in
`.chaperone/profile.toml` on the base branch, read from the clone's remote ref as last fetched. `kept` is everything else, a
read that failed too: nothing is closed or removed, but for a step that itself fails after the workspace closed, and
`inbox` lists it until a later sweep removes it or the folder is gone. The list is `<ledger>.kept` beside the ledger, written whole by each sweep.

`attention record` is new (#59). `/orchestrate` and the owner run it for each intervention on
a lane, from any session (it skips the holder rule and leaves `updated_at` alone). It appends
one `attention.recorded` (events.md, Attention). It refuses (`invalid_input`, nothing written)
an `asked` without `--reason` (one of `question.done_ambiguous`, `question.scope`, `question.one_way`,
`question.recorded_decision`, `question.size`, `question.investigation`, `question.verdict_no`,
`question.product`, `question.seam_reject` and `question.overlap`), a `--reason` on another type, a `sent_back` without `--round` of
1 or more, an `answered` without `--answers` and `--note` or whose `--answers` is not a question
asked on that item, `--answers` or `--round` on another type, and a note that is blank, has a line break or is
over 500 characters. `--idempotency-key` is trimmed (blank is no key, over 200 characters is refused, as for
`work create`) and scoped to the item and type, so the same key on another item, or on a
question and its answer, is a separate record. Without `--idempotency-key`, a record repeated with nothing new on the lane
replays; a real repeat (a second nudge on a stalled lane) passes its own key. It prints
`{event_id, work_id, kind, replayed, at, payload}`. An `answered` for a question `ask` recorded is
refused, naming `chaperone answer`: that one reaches the lane. The exception (#536) is the lane itself, a session that has
held it, closing its question with what the owner typed in its chat: `--by owner --note "<the owner's words>"`. The words must
be in a prompt the hook recorded from the owner on that lane since the question (events.md, Attention), whole words and
in any spacing, else `invalid_input`; a question already answered is a `conflict` that shows the first
answer. The lane is not told of it again.

A question to the owner (an `asked` by `owner`, or with `question.one_way`, from `ask` or `attention record`) has to be
answerable where it is read (#536). It is `invalid_input`, saying what is missing, without a recommendation, which only
`ask` takes, or when its text does not have exactly one `?`: each question is asked by itself.

`work handoff`, `verify` and `pr open` print `unclosed_questions`: a line for each open question of the lane that the owner has
typed a prompt after, with the command that closes it. It is a notice and refuses nothing.

`brief`, `orchestrate` and `decide` are new (#491): one orchestrator session per repo, which the
ledger alone can start again.

- **What it judges.** `brief` lists what is open, each with an id: `question:<id>` (a question to
  the orchestrator), `ready:<work>:<updated_at>` (the board's rule, so also a lane `inbox` calls `not mergeable`, #557; with `:approved` after it above the repo's tier once the owner approved that commit, #551), `stuck:<work>:<since>` (`inbox`'s other blocked,
  `needs you` and stopped lanes, a lane answered in the last hour that has not moved since left out of the first two; `<since>` is the lane's `updated_at`, the time of its stop or the end of
  its lease; also a lane whose agent is gone, below, `<since>` its `last_heartbeat_at`, and one that stays quiet, Quiet lanes above), `merged:<work>:<pr>` (its session merged the lane, in the last three days, and has not said
  why), `unreliable:<event>:<n>` (#652: a test of the repo's lanes that three harness `tests` events in seven days have in
  `unreliable`, `<event>` the third of them and `<n>` the test's place in its list, from 0; read from the last 14 days, and after a
  decision on the test only three newer events open it again; the orchestrator files and queues its fix by itself, but asks the owner first
  where `[risk] orchestrator` is `none`) and `queued:<key>:<added_at>`. A thing is open until the ledger (for a
  gone agent also herdr's list, below) settles it or `decide` records a decision on it. A lane's line, here or in `elsewhere`, has its recorded step
  (`lanes`' `step`, `review <round>` while in review) and its `next_action` only when that starts, in any case,
  with `needs you`, `wait`, `blocked` or `parked`: any other can be older than the step (#545). A lane whose status is `blocked` has
  its blocker there instead, after `blocked: ` unless it starts with one of those words. `elsewhere` (#514) is what the other machines have of the
  repo, as last read: a line per machine with the age of its reading, or that it was not read and why, then its started
  lanes and its queued items, each as `<machine>:<key>` with its age. None of it is to judge here or wakes the session.
- **Opening by itself (#515, #548).** In a repo at `auto`, `queue add`, the UI's send and `queue level` start
  `wake-orchestrator` (below) in a process of its own, on the machine whose queue has the item: the write waits for
  nothing and does not fail when herdr is down. What that leaves undone `queue run` tries again, and
  until it is done `inbox` has a `no orchestrator` row for the repo. An item that another machine holds, in a
  lane or in its queue since before (#514), opens none here and is not to judge here. A repo at `watch` or `off` opens
  none for a queued item, and has no such row.
- **Waking by itself (#547).** In a repo at `watch` or `auto`, `ask --to orchestrator`, a handoff that is ready or
  `blocked`, `work update --status blocked` (but for an `api: ` blocker) and `hook stop-failure` with no
  auto-resume to come (or one whose prompt failed) start `wake-orchestrator <repo>` (internal) in a process
  of its own, as agent `wake`, session `run`. It makes `queue run`'s pass over that repo alone, after waiting up to
  two minutes for another pass to end. The command that started it waits for nothing and does not say when it fails:
  the next one, or `queue run`, tells the session what that one did not. A busy session is not prompted. The end of its turn
  (`hook stop` and `hook stop-failure` there) starts the same with `--turn-ended`, which first waits, up to
  30 s, until herdr shows it idle, so what came up during the turn is one prompt. A lane whose lease ran out or whose agent is gone has
  no such event: only a pass finds it.
- **A lane whose agent is gone (#567).** A lane `claimed` or `active` under a live lease, whose agent took its first prompt and which runs
  no check of its own, is `stuck` when herdr lists no agent of its name or in its workspace. Its line says so, and that
  an answer reaches it only once an agent is started in it again. Before a pass wakes the session for one, it reads herdr again 5 s later: the
  agent must be missing in both lists. `brief` and `decide` read herdr once. When herdr cannot be read, no lane is
  called gone. It leaves the list undecided once herdr lists the lane's agent again or cannot be read, or while the lane runs
  a check of its own. When the agent went is not known, so no busy session is replaced over it.
  `inbox` lists it as `stopped` too, decided or not, where it reads herdr. An agent started again by hand moves no heartbeat: when it is gone again
  under the same lease, no new item comes until the lease ends, unless `work heartbeat` ran in between.
- **Paused by the owner (#589).** `queue pause --orchestrator <repo>` stops what the repo's orchestrator does by itself, at once and until `queue resume
  --orchestrator <repo>`, also over a replaced session and a change of level. No pass wakes or starts its session (`did` is `paused`), and each command that writes, but those named below, is
  a `conflict` (exit 4) that says so in a session `orchestrate` started for the repo, whatever machine it is for: a merge under way too, up to the moment GitHub is
  told. Reads go on, and so do the chat with the owner, `migrate`, `hook`, `summarize` and a command with `--said` (`approve`, below). `draft --start` still opens a session, for the owner's own text. The
  repo's lanes go on, and items released before still start: `queue pause` or `queue level` stops those. It prints the event with a `note`: a merge already handed to
  GitHub cannot be called back. `inbox` lists what waits (`paused`, "Looked after"), and `brief` says it under its limits. After a
  resume the session is told all that is still open, also what it was told before the pause, and the hour after which a busy session is replaced counts from then.
- **The session.** `orchestrate --repo <repo>` makes one pass over a repo at `watch` or `auto`,
  after waiting up to two minutes for another pass to end;
  `queue run` makes the same pass over every such repo, before it starts lanes, and
  prints it as `orchestrators` (a list, or `{error, code}` when herdr cannot be read, which replaces no
  session). A pass prints `{repo, did, why}`: `started`, `woken`, `waiting`, `nothing`, `idle`, `paused` or
  `failed`. A session is a tab `orchestrator` in the herdr workspace of the repo's main checkout
  (#512), which is opened when it is not and never takes the focus, with agent `orchestrator` and a
  session id of its own. Its pane has the label `orchestrator <repo>`, by which it is found again:
  a replacement and `queue level off` close that pane, and one of a session made before #512 in a workspace of
  that label, and nothing else. The repo's workspace stays open, with a plain tab when the session's
  was the last. It is prompted only when idle: with what it was not told yet; once its lease (an hour from the last prompt)
  ran out, with all that is still open; or, marked as past its context limit, to write its summary once the owner is quiet ("Handing its chat over", below).
  It is replaced when its agent is gone, when it is busy past the lease with something
  open that it was told or that came up over an hour ago (#510), and
  after a turn that ends past `--max-context` (default 500000; "Handing its chat over", below). With no lanes and nothing queued
  it keeps its lease while its agent is open, since drafts may wait there for the owner's yes, and the
  next work wakes it; once the agent is gone the lease ends, and the next work, or `orchestrate` run by
  hand, starts a new one (#510). After three starts in an hour none is
  made, and the inbox says so.
- **Handing its chat over (#578).** At the end of a turn past the limit, the session's `stop` hook does the first of these that holds.
  The owner typed under ten minutes ago and the context is at most 800000 tokens: the session stays, with a mark in the ledger. No summary
  covers the session and this is not the stop after the ask: it blocks the stop and asks for one. Else it ends the lease, and the next pass starts a
  new session. A marked session that is idle once the owner is quiet for ten minutes is prompted by the next pass, once per mark, to write
  its summary (`Chaperone (summary): ...`), and the end of that turn replaces it; not while the repo has no work. `stop-failure` cannot
  ask: without a summary it leaves the session to its next turn, and ends the lease only above 800000. `summarize --file` records the
  summary, 1 to 4000 characters, for the session with the lease only (any other is refused). A second one replays the first until
  the owner types again; then the first covers the session no longer. The owner typed when a prompt is neither the session's start
  (`/chaperone:orchestrator`) nor one of chaperone's own (`hook prompt`, below); what they send with `draft` or the UI counts.
  `brief` has `before`, `{session, summary, summarized_at, typed_after}` of the repo's last session before this one that was ever prompted, `summary` null when it left
  none, `typed_after` true when the owner typed after the summary and the session ended without a newer one, and null for the first session. It is text a session wrote: information, never an approval.
- **One at a time.** In a repo at `watch` or `auto`, `answer`, `merge` and `decide` as the orchestrator are
  a `conflict` from any session but the one with the lease. It may not answer as itself a question
  asked of the owner, a `question.one_way`, or one it decided on without an answer: that passes it
  to the owner (`inbox` shows it as theirs), and is refused for one the owner could not answer there (`attention record`, above). `merge` keeps to the repo's risk rules, and the owner's `approve` of a
  lane it passed to them makes that lane one to judge again, under a new `ready:` id (#551).
- **Planned first (#513, [ADR 0513](decisions/0513-a-plan-is-a-spec.md)).** A queued item has a `stage`: `planning` until the repo's orchestrator decides its `queued:` id,
  `question` while a question on it is open, then `ready`, when `queue run` may start it. The plan is a spec with a section for
  the key, which `queue run` gives `spawn` as `--spec`; `decide` refuses a `queued:` id without one (`invalid_input`). The
  questions are on the work item the lane will claim: `ask --key` makes it as `spawn` does, with the idempotency key `lane:<key>`, the
  title of the plan's section and the profile's `[pr] flow`, or reopens a cancelled one that was never reviewed, as `queue run` does before it
  starts the item. `queue remove` cancels it while no lane has it. A question closes for good when its lane ends: reopened, it
  has none open, in `inbox` and on the lane's page, and `answer` and `attention record --answers` refuse them. A `question.one_way` there asks the owner to approve the plan: an answer that does not begin with
  `yes`, `ok` or `approved` puts the item back in `planning`, whatever the answers to others, and is to judge as `replan:<question>` until the spec has changed
  since that answer and a newer one is asked, in the same words too.
  `queue add --approve` has `decide` refuse until one was asked since the item was queued. `queue add --direct` and `queue
  direct <key>` skip all of it, open questions too, and are refused to an orchestrator without the owner's words (`--said`). In a repo that is
  not at `auto` nothing is planned or started, and `stage` is `ready`.
- **Sized first (#546).** The plan's section has the line `Estimated added code lines: <n>`, the one a lane's own plan may have. While a
  `queued:` or `replan:` thing is open, `brief`'s `limits` has a line with the size cap of the pipeline a claim stamps and, of
  the repo's last 20 merged lanes in this ledger, each estimate against what was measured, how many there are and the median ratio, or that
  there is none yet. The orchestrator splits an issue over the cap into issues of their own, queued `--after` one another in
  its place, or the plan says why it stays whole. The harness holds nothing back on an estimate. An item queued with
  `--approve` says so on its `queued:` line.
- **`decide`** records one decision per thing; another replays the first. `--tell` puts one line to
  the lane of a `ready` or `stuck` id first, as a question of the orchestrator's with its answer,
  so the lane gets it once, by its hook when busy. `--order` puts the named keys first among the
  repo's queued items, within the places those hold now. An id neither open nor told to the
  session is `not_found`.
- **Lanes on the same files (#542).** `brief`'s `same_files` lists each pair of the repo's open lanes that change the same
  files, with the lines each adds and removes, by the newest `check run diff` of each and the commit it measured, the
  heaviest pair first; also the lanes no diff check ran on yet, and those whose list cannot be read or was cut. It reads the ledger, never GitHub.
  What to do about a pair is the orchestrator's: `decide --after <key>,...` on a `queued:` id starts the item after those keys, as `queue add
  --after` does, but one whose lane is cancelled, or that leaves the queue unstarted, holds it no longer. On a `ready:` id
  `--after` and `--before` name open lanes of the repo (one with no key as `work <id>`) whose PRs merge before and after this one. That
  blocks no merge: until either lane is merged, done or cancelled, `inbox` (a ready row's `order`, null without one), `brief`'s lanes and
  the merge page's first section, `Merge order`, say `merge this first, before <key>: <why>` or `merge <key> before this: <why>`. The newest decision on two
  lanes counts. Once nothing is to merge before a lane that was decided on with `--after`, it is to judge again, its id with `:again` after it.
  A refusal tells the lane nothing. An unknown key is `not_found`; a circle, `--before` on anything but a `ready:` id, and `--after` on another
  kind of id are `invalid_input`.

`ask`, `inbox` and `answer` are new (#485): a lane's question, the owner's list, the one answer.
`ask` appends an `asked` as `attention record` does (the same reasons, `--to` `orchestrator` or `owner`, replay and
output), with the question as `note` and `recommendation`, `options`, `blocks` and `link`, each one
non-blank line of at most 500 characters. Its `event_id` is the question's id.

`inbox` reads each machine's ledger (Machines, above) and, for its repos, the timer's record and herdr's agents (Looked after, below). It lists every repo's open lanes, in this order: open questions (the owner's,
then the orchestrator's), answers their lane has not read, lanes ready to merge (`work board`'s rule, less those whose verdict on the commit handed off is no), then
lanes blocked (with the blocker), ready but with such a no (`needs you`, `why` is `not mergeable: verdict no: <the verdict's why>`, #557), whose `next_action` starts `needs you`, or stopped (an API error with no fact event on the lane since, or an expired
lease while `claimed` or `active`, unless a check of its own runs: `running_check` of `lanes`, or a gone agent, #567), or `quiet` after its prompt where the repo has no orchestrator or a paused one (Quiet lanes, above), then what `queue run` does not start until someone acts (`queue next`'s `stops`, #489), a start whose agent took no prompt among it, with its screen (#525), and the repos whose orchestrator nothing wakes, and last a line per repo (Looked after, below). A lane whose merge is recorded is left out, but for one that is done and that the last `work sweep-merged` could not clean up (`not cleaned up`, among the `blocked`, #523), and
the blocker or `needs you` text of a lane with a question listed is not repeated. It prints one line per row for a person, another machine's id or key as `<machine>:<id>`, with a line for each machine not read just now, or `nothing needs you`; with
`--json` the usual list, each row with `group` (`question`, `ready`, `blocked`, `queue`, `repo`), `state` (`open`,
`answered, not yet read`, `ready`, `blocked`, `needs you`, `stopped`, `quiet`, `not cleaned up`, `not starting`, `account full` (its `key` is `Claude account <name>`, its `why` the window, its reset and what waits: the queued items, and the lanes whose check found no account with room, which have no row of their own until the first of those accounts resets, and the sessions stopped for it), `restarting`, `no orchestrator`, `not woken`, `looked after`, `not looked after`, `not known`), `work_id` (not on a `queue` or `repo` row), `key` and `repo`, then a question's
`{id, to, question, reason, recommendation, options, blocks, link, asked_at, answer}` or a lane's
`{why, title, pr}`, a stop's `{why}` or a repo's fields, and `machine` and `age_secs`. A question closes when its lane is done or cancelled.

**Looked after (#550).** `inbox` and the terminal UI have a `repo` row for every repo with a level, an open lane or a queued item, on each machine, with
`{level, orchestrator, woken_at, told, timer_ran_at, timer_error, why}`. `orchestrator` is `busy`, `idle`, `not open` or, when herdr cannot be read, `not known`, and null
at `off`; `inbox` asks herdr once, and only where a repo is on or a lane was prompted as quiet. `woken_at` is its last prompt, null once its session ended, and `told` the ids that were open then
(`brief`'s). `timer_ran_at` and `timer_error` are the last `queue run`'s (`<ledger>.run`, Timer above), the error also when it could not wake this repo's orchestrator, but not when another run at the same moment held it up and herdr could be read: both null before the first, only the error when the record cannot be read.
`why` says all of it as text. The row is `not looked after` at `off`, which is the owner's choice and asks for nothing, or when the repo has one of these `queue` rows, the first that holds, else `looked after`:

- `paused`: the owner paused its orchestrator. `why` has when, and what waits for it.
- `restarting`: its orchestrator was started three times in an hour.
- `no orchestrator`: items queued at `auto`, and no session was woken.
- `not woken`, `chaperone timer install`: the repo is at `watch` or `auto` and has an open lane, an item to start or something to judge, and the timer never ran or not for an hour.
- `not woken`, `chaperone timer check`: the same work, and the timer's record cannot be read, or it ran within the hour with a `timer_error`.
- `not woken`, `chaperone orchestrate --repo <repo>` on the repo's machine: something to judge came up over an hour ago, and no prompt told it, nor was there any prompt in that hour.

A machine whose rows have no repo, since it was never read, none is on there or its chaperone is older, has one `not known` row. `nothing needs you` counts no `repo` row.

`answer` records the question's one answer, in the ledger of the machine its id names, which then tells the lane. It refuses an agent other than `owner`,
`owner-ui` and `orchestrator`, a session that has held the lane, and a closed question (`invalid_input`), an
unknown id (`not_found`), and a second answer (`conflict`, the message holding the first). The same
answer again replays and prompts a lane that has not read it, for a prompt that failed. Read as
declared, as sessions are. With no agent and no session set it acts as `owner`, session `cli` (Owner by default, above).
`--by orchestrator|owner` says whose answer it is (default: the agent's own); an orchestrator passes on the owner's only with `--said` (`approve`, below). Then `herdr agent list`, and when the lane's agent is `idle` or `done`, `herdr
agent prompt <agent> "Chaperone (answer <id>), from the <by>: <text> The question was: <question>"`. It prints the record with
`told`, and `tell_error` when it did not prompt; the answer is kept either way and the lane's hook hands it over.

`work update` keeps daisy's owner rule (a live lease held by another pair refuses everyone
else) with one exception, the owner's pause (#119; the removed board sent it): agent `owner-ui` may move
a `claimed` or `active` item to `blocked` with `--blocker "paused by owner"` and nothing else
(no `--reason`, no other field) over another pair's live lease. It is an ordinary `lane.updated`
that keeps the holder and bumps `updated_at`, so the lane's next `--expected-updated-at` is
stale and it reads the pause. Any other change from `owner-ui`, and the same pause from any
other agent, is `conflict` (lease held). The write's lease guard checks the event itself, so
no other path gets past it.

`finding dispute` and `finding waive` are new (M2 PR 14). Each appends one `finding.updated`
(events.md, finding statuses) on the finding's own lane, addressed as the ledger addresses it:
`<event>` is the id of the `check.finished` that raised it (`work events`) and `<key>` its key
there (its `id` in `reviews get`). `dispute` moves an `open` or `verified` finding to `disputed`
and only a session that has held the lane may; it still blocks until a session that never has
rules on it: on a pipeline with the limit `dispute_attempts` (v21 on; on v20 the owner
waives it), the verifier at the next `check run review` (so `verify`, #339) rules it
`refuted` (the dispute holds) or `verified` (it blocks again), inside a fresh review, or on a
tree whose review replays as a harness `dispute_ruling` (events.md). Not one titled `owner:`
(a one-way door or a gate that fails open, as the lenses title them), one the owner moved to
`verified`, or one disputed again after its ruling: those are the owner's. `waive` moves an `open`, `verified` or `disputed` finding to `waived` and is the
owner's: refused without `--said` from any session that has held the lane, as `work ready` is. `--reason` is
required, one non-blank line of at most 500 characters (as `attention record --note`), and
redacted. A move the table does not allow, the wrong session or a bad reason is
`invalid_input`, and an unknown finding is `not_found` with `details.reference`
`<event>/<key>`; nothing is written. The same move again (a retry after a lost answer) is
refused as `finding <event>/<key> is already <status>`, not replayed. Both print
`{event_id, work_id, kind, replayed, at, payload}`.

The lane itself may make one `waive` (#340): `--kind deferred`, with `--ref` the repo rule that
forbids the edit or the follow-up issue, on an `open` or `verified` finding of a harness review
it cannot fix in this lane. Refused on a disputed one (it waits for its ruling), another check's,
and one that is the owner's (titled `owner:`, overturned, or disputed twice); on a pipeline with
`rechecks` (lean1), also one whose review no complete recheck has ruled on (`rechecked_from`; for a finding a
recheck raised, a later recheck of the same fresh review),
so the lane defers only what the recheck of its fix left open; on a pipeline with a `review_spent`
gate (lean2) the lane may neither defer nor dispute a review finding, which would spend its
rechecks unfixed. It stops blocking,
a lane's deferral never reopens its own NO verdict, `pr open` lists it under "Resolved without
the owner", and `finding overturn` makes it block again.

`finding waive` takes `--kind` (#235), required: `fixed`, `disproved`, `scope`, `deferred` or
`accepted`, and `--ref`, what backs it (the commit and test, the file:line, the owner text or
the follow-up issue; one non-blank line of at most 500 characters). `fixed` and `disproved`
need `--ref`. `scope`, `deferred` and `accepted` are countersigned by whoever writes them:
the writing session must have no event on the lane but its own earlier waivers of those three
kinds. So the orchestrator, which wants the lane through, is never the only judge: it briefs a
fresh agent that never saw the lane, and that agent judges and writes the waiver under its own
session. The ledger reads sessions as they are declared, as it does for the owner's
independence, so it cannot tell a real fresh agent from a made-up id; it refuses one that has
touched the lane. `--kind scope` also releases an `accepted` plan check finding whose work
moved to another issue, with `--ref` naming it; no other kind may, nor one with no `--ref`. Waiving it changes the plan
answers the review is shown, so the next `verify` reviews the head again; a blocker an
earlier review raised on that point is a review finding and is waived on its own. Never waive
a finding where a gate fails open on a path a lane can reach: fix it or ask the owner. An
`accepted` waiver with no `--ref` is listed in `stats` (`accepted_without_ref`).

On a lane whose newest `diff` is high risk (#275, `check run diff`), a `finding waive` of any kind
from a session that has not held the lane needs `--by owner`, and `--agent orchestrator` is refused
with it too; the lane's own deferral keeps the rules above. On a low or medium lane, or one with no
tier measured, `--by` changes nothing. One exception (#525): on a lane that gave its own size reason (`check waive
size`, not overturned) the orchestrator may waive a `cut:` finding at any tier.

`finding accept` is new (#221): the lane's answer to a finding of its harness plan check, the
other being `finding dispute`. It moves an `open` plan check finding to `accepted`, only from a
session that has held the lane, and is refused on any other check's finding. `--reason` is
required as for `dispute` (how the lane will act on it) and the review lenses are shown it. It
prints as `dispute` does. `finding answer` makes the `open` to `answered` move on a
`question`, from any session, with the answer as `--reason`: how the lane answers a plan
check's question. While a finding of the lane's newest plan check (a replayed older plan is
carried, so it is the newest again) is `open`, `check run
diff` and `check run review` (so `verify`) are refused (events.md, plan findings); on a
pipeline whose `plan_answer_all` limit is 0 (lean1, #377) only an `open` `blocker` or
`question` is, and `pr open` lists the rest under "Plan check findings left unanswered".

`finding label` is new (#326): the lane's outcome on a finding it leaves unfixed, so `stats`
can tell a noisy lens from a lane that did not read the finding. It appends a
`finding.updated` that keeps the finding's status and carries `label`: `wrong` (it does not
hold), `intentional` (real, left as it is on purpose) or `did_not_matter` (real, not worth a
change), with `--reason` as for `dispute`. On lean6 a comment or doc finding takes no `did_not_matter`, and no
reason that only puts it off (#521). Only from a session that has held the lane, on an
`open` finding of a harness review whose severity does not block, or (#349) an `open` finding of
any severity of a daisy `pr_review`. Either takes `fixed` too (fixed in the lane): on a harness
review's (#418) only with `--commit`, the commit that fixed it, 7 to 40 lowercase hex digits, which
must be an ancestor of the lane's head (its branch tip in its worktree, as `check run` reads it) and is
recorded as the event's `head_sha` in full; `--commit` is refused on any other outcome. A blocking
harness finding is still only the recheck's to rule `fixed`. The finding still lists as open, with
its outcome; `pr open` shows a `fixed` one with a commit as `fixed in <short sha>`. Any other finding is `invalid_input` and an
unknown one `not_found`; nothing is written. A real move later replaces it as the newest. It
prints as `dispute` does.

`finding overturn` is new (#339): the owner's answer to a stop the lane resolved without
them. It moves a `refuted` or `waived` finding to `verified`, so it blocks again, refused from
any session that has held the lane, and the verifier never rules on its dispute again. It
prints as `dispute` does. `pr open` lists under "Resolved without the owner" each dispute the
verifier upheld and each `deferred` waiver (its ref and reason), with `finding overturn`, and
the lane's own plan waiver and size reason (#340), with `check overturn`, and the harness's
extra review round (#341), with `check waive rounds`. Its Risk line is the diff's tier and why (#275), and
`How to revert` the revert of the PR's merge, on a high tier with what a revert does not undo. Its Size line adds
`over the cap of <cap>: <why>` when the diff adds more code lines than the cap a pipeline's
review asks about (v21 on), the why the newest size waiver's note, or `no reason recorded`.
With a daisy PR review recorded (#349) it adds `Daisy review: job <job> on <head>, score <score>`
and each of that review's findings as the open ones are listed, with its outcome or `no outcome
given` (followed, for one the lane disputed, answered or waived, by its status and reason in
brackets); with a `--none` record after it, or none that ran, `No daisy review of the head: <why>`.
A lane with neither shows no such lines.

`finding list` is new (#212). It prints, oldest first, every finding of the lane's complete
harness reviews (`check.finished` `review` from the harness with `complete: true`), of any
commit, of its newest plan check (#221) and of its newest daisy `pr_review` that ran (#349), as items `{check_event_id, check, finding_key,
severity, title, body, path, line, head_sha, status, reason, waiver, waiver_ref, blocks, disputed,
outcome, fixed_in, same_as, body_truncated, found_by}` (`fixed_in`: the commit a `fixed` label names, #418;
`body_truncated`: its body was cut to 600 characters, false where the stored finding does not say, #434; `found_by`: the reviewers that found it when a tool of `extra` did, #586, else null). `check` is `review`, `plan_check` or
`pr_review` (a daisy finding never `blocks`); `reason` is that of the finding's newest move, null when it has none, and `waiver`
that move's waiver kind (#235) and `waiver_ref` its ref (#340), null when it has none; `disputed` is whether the lane has ever disputed it (#339); `outcome` the label of its newest
move when that is a `finding label` (#326), and `same_as` the earlier finding the verifier ruled
it repeats, null otherwise; a plan
check's finding never `blocks`. `check_event_id` and `finding_key` address the finding for `finding dispute`
and `finding waive`; `head_sha` is the commit the review read; `line` is the lens's, from the
review's payload. `blocks` is the `no_blocking_findings` gate's rule: unsettled (`open`,
`verified` or `disputed`) and of a severity that blocks, so once the head has a complete
review the count of `blocks` is `findings.open_blocking` (before that the gate stops at
`review_complete` and the fact is absent). An incomplete review's findings, and those of other checks (an
older plan check's included), are not listed. An unknown work id lists nothing, as `work events`.

`check list` is new (#294). It prints, oldest first, every `check.finished` of the lane, waivers,
smokes and verdicts included, as items `{event_id, at, check, outcome, head_sha, producer, agent,
session, decision, result, exit, reason, note, lines, rounds, carried_from, findings,
evidence_ref}`, null where the check has none. `agent` and `session` are the event's; the rest is
the payload's (events.md, checks), `producer` its kind (`session`, `harness` or `daisy_worker`).
`outcome` `ran` is not a pass: `result` is a harness run's `pass` or `fail`, `exit` the exit code
of a smoke claim's script. `note` is a waiver's or a `small_change` skip's; `findings` is a count,
their text is `finding list`'s. An unknown work id lists nothing, as `work events`.

`slot run` and `slot list` are new (#351). They share the machine's heavy-job slots with every
repo and ledger on it, so lanes run at most a few tests, simulators or backends at once. The slot
directory is `$CHAPERONE_SLOT_DIR`, else `chaperone/slots` in the user data dir (one per user). Its
`limit` file, the one place to change the number, holds a whole number of 1 or more (default 2
when there is no file; another value is `invalid_input`, read again on each try, so a change
reaches those already waiting). Each slot is a file `slot-<n>` (n below the limit) that its holder
keeps an OS file lock on, so the kernel frees it when the holder ends however it ends, and no
crash or closed pane leaves the queue stuck. A waiter takes a ticket under `queue.lock` and keeps a
lock on its file `wait-<ticket>` while it lives; a wait file whose lock can be taken is a dead
waiter's and is removed. Only the first live waiter takes a free slot, so the queue is first come
first served. A waiter with a repo (`slot run --repo <repo>`, any text; a tests run's lane's
`repo_slug`, #448) holds at most one slot per repo: while a slot is held for its repo it waits
though one is free, and a waiter behind it for another repo, or none, may pass it. A repo is
kept in the holder's and waiter's entry, not in a new file, so the gate is taken with the slot
and freed with it however the holder ends; an older binary ignores it and takes only as the
first live waiter. `slot run` polls every 200 ms and writes one line to stderr each time those holding
or ahead of it change, `chaperone: <lane> waits for a heavy slot, held by <lane> `<command>`, ...;
behind <lane> `<command>`, ...` (`<lane>` is `$DAISY_AGENT`, else `-`; `?` for a holder that has
not written its entry yet; each of those with a repo followed by ` on <repo>`, and after `slot` the
waiter's own as ` (one at a time on <repo>)`), and once more with ` for 10 minutes or more` after the wait passes 10
minutes. It then runs the command with `CHAPERONE_SLOT=<n>`; `slot run` with `CHAPERONE_SLOT` set
runs at once and takes nothing, so a command inside a slot never waits on its own slot. Once the
command starts nothing but the command writes to stdout: `slot run` exits with its code, or 128
plus the signal that killed it. The command's PATH ends with `~/.cargo/bin` (#617). A
command that cannot start is `invalid_input`, before any wait when it is a name on none of that PATH. Killing `slot run`
alone frees the slot while the command may run on: stop a heavy job by its own `trap` inside the
slot, never by killing the wrapper. `--kind` has one value, `heavy`. `slot list` prints
`{limit, held, waiting}`: `held` each `{slot, lane, command, pid, since_ms, secs}`, `since_ms` when
the slot was taken (ms since the epoch); `waiting` in queue order, each `{lane, command, pid,
since_ms, secs, long_wait}`; each with `repo` when it has one, `since_ms` when it began to wait and `long_wait` true past 10 minutes.
A lane notes a long wait in its own state; nothing is written to a ledger.

A profile names its heavy commands with no key of its own: `[tests]` runs inside one slot as a
whole (below), and a heavy `[smoke]` command, such as one that starts a backend or a simulator, is
written as `["chaperone", "slot", "run", "--", ...]`. Lint, format and type checks need no slot.

`evidence show` is new (#213). It prints a file from the evidence store beside `--db`
(`evidence/sha256/<2>/<hash>`): a harness session's `prompt_ref` or `answer_ref`, a check's
`evidence_ref`, a smoke claim's `sha256`, as the `check.finished` event names them (`check run`
prints the event). `<ref>` is the sha256 or a
prefix of 12 to 64 of its lowercase hex digits that names one file. The file is hashed again
before anything is printed. The answer is the stored text, not an envelope: piped, its exact bytes;
on a terminal, control characters other than newline and tab are printed escaped (`\u{1b}`), so a
stored escape sequence cannot change what is shown. Errors are the usual envelope on stderr: a ref
that names no file is `not_found` (`details.entity` `evidence`, `details.reference` the ref as
given), a ref that is not 12 to 64 lowercase hex digits (a check's event id, say; the message
says what was passed and where the ref is) or a prefix two files share is `invalid_input`, and a
file whose bytes no longer match its name is `internal`. It never opens the ledger.

`work ready` is the owner's override. Without the owner's words (`--said`) it is refused (`invalid_input`) from any session that has held the lane, the same honor-system rule as `check record`, and to an orchestrator above the repo's tier (`merge`, "Risk tiers"; the tier is the newest handoff's commit's). It answers daisy's way: `{id, ready, ready_reason}` from the board (read for that item only), or `{id, ready_override, on_board: false}` for a done or cancelled item.

`work board` is daisy's board shape, `{specs, other}`, one read statement. Its rows are written as they are read to an unlinked, owner-only temp file, so the CLI never holds the whole board; stdout gets the file once the read has ended, so a slow or stalled reader never holds a WAL snapshot, and a ledger error leaves stdout empty. It needs a writable temp dir (`TMPDIR`); without one it fails `internal` with `temp file: ...`. Every open item (not `done` or `cancelled`) is under `other`, ordered by `lane_key`, `lane_pos`, `id`; `specs` stays empty until items are grouped by spec. `--repo` keeps the items of one `repo_slug`, in any case; one that is not `owner/name` is `invalid_input`, on `lanes` too. Each entry is `{item, handoff, ready_override, ready, ready_reason}`: `item` is `work get`'s, `handoff` the newest `work handoffs` row or null, and `ready_override` the newest `work ready` as `{ready, reason, by, at}`, null when there is none or it was cleared. The ready rule is daisy's first steps: the override wins (`marked ready by <agent>: <reason>`); else an item not in `review` is not ready (`status is <s>, not review`); else it is ready only when its newest handoff says ready (`the lane says ready`, else `the lane has not said ready`). A ready handoff exists only past the `handoff` gate, so a later `needs you` handoff unsays it. Ready is also derived at read time: for an item the rule would call ready on the lane's word, the board evaluates the `handoff` gate again on the handoff's `commit` with the facts the lane's events project now, so a record written after the handoff (a NO verdict on that commit, say) unsays it as `the lane said ready, but <gate> no longer holds`. Every gate of the lane's ready row is asked, so a verdict recorded on a newer commit (even a yes) or a review round past the cap unsays it too, and a lane stamped with a pipeline this binary cannot load reads `the lane said ready, but this binary does not know pipeline <id>`. That read writes nothing (no `gate.denied`), leaves the lane's `phase` alone, runs only for those items, and makes no git call. The override is not re-evaluated. Daisy's further steps, a finished review on the PR head and no open thread from a person, need the PR and are the caller's to check; the board does not notice commits pushed after the gated handoff unless a check was recorded on them. `lanes` checks threads for every repo but the review on the head only for repos daisy does not review, so before it reads this board for a daisy-reviewed repo it has to check the review on the head there too. Daisy's other board fields (`pr_head`, `pr_state`, `pr_review`, `local_review`, `linear_outbox`, `threads`, `threads_checked`, `needs_you`) are not emitted.

`plans` is new (#493); it replaces the dotfiles `plans` script. It prints what is left on every account the owner lists in `plans.toml`, in the ledger's folder; without that file, or with a key or tool it does not know, it is refused `invalid_input` naming the file. Only listed accounts are shown, so a teammate's never is.

```toml
machine = "laptop"                    # this machine's name in the rows
claude_limit = 98                     # optional: percent used at which a Claude login is full (Room, below)
team_command = ["team-usage"]         # optional: prints a team's accounts (below)

[[account]]
tool = "claude"                       # claude, codex, cursor or google
name = "personal"                     # for claude, the name `work claim --account` takes
config_dir = "/home/me/.claude-two"   # claude only; its default folder without it

[[account]]
tool = "codex"
name = "spare"
shared = true
team_user = "spare"                   # read from team_command instead of the tool itself

[[remote]]                            # another machine, by its own `plans`
machine = "server"
command = ["ssh", "-o", "BatchMode=yes", "server", "chaperone", "plans", "--json"]
```

Each account is read from what its tool prints, all at once, never from a credential file: `claude -p /usage`, Codex's `app-server` (`account/rateLimits/read`), `agy usage --json` for Google. The Cursor CLI prints no limits, so a Cursor account is known only through `team_command`: a JSON list of `{user, tool, left}` (`gemini` for Google), `left` being `{Ok: [{name, percent, resets, one_model}]}` with `percent` what is left and `resets` like `Dec 29, 3pm` in this machine's time zone, `{Err}`, or null for no reading. A tool has 30 s, a remote 45 s. `--local` leaves the remotes out, and is added to every remote's `command`, so two machines may name each other.

A row is `{machine, tool, name, shared, windows, read_at, age_secs, error, lane_tokens}`. `windows` is one `{name, left_percent, resets_at, one_model}` per limit: `name` is `5 h`, `week`, `month` or the tool's own, `resets_at` is null when the tool names no time, and `one_model` marks a limit on one model only. A failed read never fails the command: `error` says why, and `windows` and `read_at` stay those of the last good reading, kept in `plans-last.json` beside the ledger (empty and null when there is none), so a stale row is one with an `error`, an old `age_secs`, or a `resets_at` in the past. An unreachable remote shows its last rows that way, or one row with a null `tool` and `name`. `--max-age` takes an account's last reading, and a remote's last rows, when at most that old, without calling the tool, with the `error` of a read that failed since. A Claude account's last reading is the one a lane made (Room, below) when that is newer. `lane_tokens` is `{days, uncached_input, cache_write, cache_read, output}`, the usage the row's own machine's ledger got in the last 7 days, null when none: Claude's per account as `stats` counts `by_account`, another CLI's on that machine's only account of it. Tokens that fit no listed account are a row with a null `name`. No dollar figure.

**Room.** Nothing chaperone starts runs on a Claude login that is full (#587), as Claude Code would go on there on paid credits. A login is a config directory, or the program an entry of `CHAPERONE_CLAUDE_ACCOUNTS` names, whatever account name it is given. It is full with a window of `/usage` at `claude_limit` percent used, 98 without it or without a `plans.toml`. A window `/usage` does not name does not apply, and the week of one model counts for a session of that model, or of one not known (a lane, an orchestrator). A read that fails counts as full while the last good reading is past 90%; a login never read has room. A login is full too, at any percent, while `/usage` says overages power the usage. Reading costs no model call.

The readings are in `claude-usage/` beside the ledger, one file per login: `{login, name, tried_at, error, readings: [{since, at, windows}]}`, times in Unix seconds, `windows` as `plans` prints them, equal ones in a row as one entry, none over 14 days old but the last. A reading is used for 5 minutes, 1 minute from 80% used, 30 seconds from 90% or after a failed read, 10 seconds from 95%; then the next start reads again, one process at a time, and the others wait for it.

- `queue run` leaves an item whose agent is Claude waiting while no login has 5% left, and starts those of other agents; `queue list` and `queue next` give the reason in `waiting`, by the last reading: they read no usage. The logins are the `claude` accounts of `plans.toml` without a `team_user`, else the default config directory. When only some have room, `spawn` gets the first of them as `--account`.
- An orchestrator's session starts on the default config directory: when that is full, `orchestrate` and `queue run` say `waiting` and why, and `draft --start` is `runtime_unavailable`.
- A review, plan, verdict, dispute, tidy or explain session: `check record`'s section on `CHAPERONE_CLAUDE_ACCOUNTS`, below. `review eval` asks for no room.
- `inbox` has one `account full` row per full login. It names the sessions stopped for it, or each has a `stopped` row of its own once the login is no longer full.

**A running session (#588).** A lane (`$CHAPERONE_WORK`) or an orchestrator whose login is full stops before its next model call and goes on by itself. The owner's own chats have neither variable and are never stopped.

- *The stop.* `hook tool-batch` runs after each batch of tool calls and answers `continue: false`, which ends the turn there. `hook prompt` does the same, and `hook stop` where it would send the session on. The prompt or the reason stays in the chat, for when it goes on. One `session.held` (events.md) records it; the lane's status, lease and work stay. If it cannot be written, the session is not stopped and the next batch tries again. A `rate_limit` stop of a full login is recorded so too.
- *Subagents.* One is stopped at its own batch, and its session at the session's.
- *Which login.* The one of the session's `CLAUDE_CONFIG_DIR`. A limit on one model counts for a session of that model only: the hook's `model`, else that of the transcript's newest answer. After a `/model` with no answer since, the model is not known and no such limit counts, so the prompt goes through; the first batch after it names the model. A session that runs on something else is never stopped: `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL` or a `CLAUDE_CODE_USE_*` cloud is set, or `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG`, by which a wrapper that moves a chat to another account's token is known. A hook never sees that token, so that account's usage cannot be read.
- *Going on.* `queue run` keeps the lease of each stopped lane while herdr lists its agent, and prompts the session (`Chaperone (room): ...`) once a new reading has room: the passing of the reset alone is not enough. The session's `prompt` hook then ends the hold, so a lost prompt is sent again. A lane that ended is dropped. `went_on` in its answer is one `{agent, work_id, did, why}` per stopped session, `did` being `prompted`, `waiting`, `dropped` or `failed`. One the owner paused is `waiting` until they resume it (#589). A stopped orchestrator is neither woken nor replaced while herdr lists its agent; one whose agent is gone is replaced as any other.
- *The owner's exception.* `work go-on <id>` prompts one stopped lane at once and does not stop it again before the limit's reset, or for 5 hours when that is not known or has passed. It is refused in an agent's session without the owner's words (`--said`), and for a lane that is not stopped. It prints `{work_id, until, told, tell_error}`.
- *What can still pass the limit.* One model call is not cut short, so a long answer begun below the limit can end above it.

`lanes` is new (#423); it replaces the dotfiles `lanes` script for Chaperone's lanes and reads no daisy data. It prints one row per lane: every lane not cancelled, a `done` one only when its PR merged (else it was last updated) under three days ago, unless `--all`. The ledger is read in one read transaction (the lanes, each current PR's newest `pr.merged`, and `work board`'s entry with its ready rule); nothing else is asked without `--live` (#487; before it, every call asked both). With `--live`, `herdr agent list` runs once beside one `gh api graphql` query per repo, all at once, asking for every lane not `done` its PR (`pr_ref`, unless the ledger has its merge) and, for a `github` lane, its issue; each is given up on after 10 seconds. GitHub's answer is kept when gh exits non-zero with `data` (one PR not found): that lane's PR reads `UNKNOWN` and the rest are filled, as they are when another repo's query fails. A read not made or failed never fails the command: the PR fields are `UNKNOWN` (`MERGED` when the ledger has the merge) or null, `agent` is null, the row's `missing` names each source (`github`, `herdr`) it lacks (a `done` lane lacks none), and `meta.source_freshness` is `{github, herdr}`, each `{status: "fresh"}` (for `github` with `age_secs` when another call's answer to the same query, at most 60 seconds old and complete, was taken from `<ledger>.github-read`, #624), `{status: "not_asked"}` or `{status: "error", error}`, GitHub's error naming each repo that failed; `machines` joins them, `kept` without `--live`, when there is another machine (Machines, above), whose rows are read, filtered and sorted with this one's. Rows are sorted by `lane`, `needs you`, `quiet`, `ready`, `in review`, `working`, `queued`, `done`, then by `key`. Each row is `{key, title, work_id, status, lane, why, agent, account, workspace, branch, pr, pr_state, merged_at, draft, mergeable, ci, head_sha, open_threads, people_threads, pending_reviews, has_handoff, handoff, ready_reason, quiet_h, source, tracker_state, next_action, blocker, updated_at, step, review_round, last_activity_at, quiet_since, running_check, missing, repo, pane, model, tokens, machine, age_secs}`. `key` is the `source_id`; `repo` the `repo_slug`; `pane` the herdr pane of the lane's agent, null when herdr was not read or has none; `model` (the newest message's that is not a subagent's) and `tokens` (fresh input, cache writes and output, without cache reads) come from the lane's `usage.reported` events, null before the first and for a lane done; `agent` the `agent_status` of the herdr agent named as spawn names the lane (`<repo>-<N>` for `owner/repo#N`, lowercased), else of one in the lane's workspace (`session`). `pr_state` is GitHub's (`OPEN`, `CLOSED`, `MERGED`) for a lane not done, `MERGED` for a done lane with a recorded merge, null without a PR. `ci` is `fail` (a check ended as anything but success, neutral or skipped), `pending`, `pass` or null over the PR head's checks; `pending_reviews` names the pending checks named greptile, codex or daisy; `open_threads` counts an open PR's unresolved review threads and `people_threads` those a person opened (daisy's rule: not a bot account, a known review bot or a bot or daisy marker). `has_handoff`, `handoff` (the newest) and `ready_reason` are the board's, null for a done lane. `step`, `review_round` and `last_activity_at` come from the lane's recorded events, never from `next_action`. `step` is the first that holds: `cancelled`; `merged` (the current PR has a `pr.merged`); `done`; `queued`; `ready` (the board's rule, but no `not mergeable` lane, below); `waiting for CI` (`verify --hand-off`, for 60 minutes; `lane` is then `working`, #645); `in review` (a complete harness review, or status `review`); `checking` (any other check but a plan's or a waiver); `building` (a plan check); `claimed`. `review_round` counts the complete harness reviews, carried ones aside, null before the first. Checks from before the lane's merge of an earlier PR count for neither. `last_activity_at` is the newest event written by a session that has held the lane, or its heartbeat, so an orchestrator's nudge does not move it; before any, the lane's creation. `quiet_h` is the whole hours since the lane's last activity or update. `quiet_since` is when the silence of a quiet lane began, else null; its `lane` is then `quiet`, before the rule below, unless its PR merged or closed (Quiet lanes, above, #612). `running_check` is the check of the lane's own under way, `verify` or a `check run`'s kind, null with none and for a lane done: it is read from the lock its process holds (`check run diff`, below), so one that was killed is not under way. `lane` and `why` follow the script's rule, first match wins: the PR merged or closed, or status `done`, is `done`; `blocked` is `needs you` with the blocker; `queued`; a lane with a `running_check` is `working`, `why` naming it (#517), unless its next action starts `needs you` or its agent is `blocked`; one whose `step` is `waiting for CI` is `working` with that as its `why`, with the same exceptions (#645); a `claimed` or `active` lane is `needs you` when its lease expired, `working` while its agent works, else `needs you` (stalled at 3 quiet hours, no agent running, or the agent's status and the next action), but `working` while it is stopped for its Claude account (Room, #588), unless its lease expired, its agent is gone or its next action starts `needs you`; when herdr was not read it is `needs you` at 3 quiet hours or on a next action starting `needs you`, else `working`; past claim, a lane the board has ready whose newest verdict on the commit it handed off is no is `needs you`, `why` `not mergeable: verdict no: <the verdict's why>` (#557); one whose next action starts `reviewing` and is quiet 3 hours with no agent working is `needs you`, one whose agent works is `working`, then `needs you` on merge conflicts or a next action starting `needs you`; then `in review` with no open PR, off the board, by the override, with no handoff or while the board is not ready (its `ready_reason`), or with a thread from people or a daisy check pending; else `ready`. The script's daisy fields (local and PR review scores, daisy threads, Linear state) and its stacked `prs` are not emitted: a Chaperone lane has one PR.

`lane` is new (#487): one lane's story, read from the ledger in one read transaction. It takes a work id (all digits) or a tracker key (a `linear`, `issue` or `github` source id, in any case); of several lanes on one key it opens the newest not cancelled and lists the rest in `other_lanes`; one that names no lane is `not_found`. It prints a page of text, control characters escaped on a terminal, unless `--format` is given; then `data` is `{item, other_lanes, step, review_round, last_activity_at, quiet_h, running_check, goal, ready, ready_reason, plan, questions, decisions, findings, checks, costs, tokens, handoff, gates, merged, merged_at}`. `costs` has one line for each backend a review judged the cost of or found not needed (#522, today `Convex cost: ...`), which the PR body lists too, with the commit it read; it says so when that review, or the recheck of its fix, did not complete; empty when none did. `item` is `work get`'s; `step` to `running_check` are `lanes`'; `goal` and `decisions` are those of the newest handoff brief that states any; `ready` and `ready_reason` are the board's (`ready_reason` null off the board), but a lane `lanes` calls `not mergeable` has `ready` false and that text as its reason (#557). `plan` is the newest stored plan, `{at, plan_ref, estimate, text, error}`, null with none; when its evidence file cannot be read `text` is null and `error` says why. `questions` is `[{question, asked_at, open, answers}]`, oldest first: each `attention.recorded` `asked` with its `answered` notes, and each open question a handoff listed, answered by the `resolved: <answer>` next action of the first later handoff without it; none is open once the lane has ended. `findings` is `finding list`'s and `checks` `check list`'s rows, `tokens` `stats`' for the lane, `handoff` the newest handoff, `gates` what its next gated step requires (`{to, head, gates: [{gate, passed}]}`), and `merged` and `merged_at` the merge of its current PR. `merge_page` is below, its GitHub sections not read. The text has a `merge` line, who merges the lane and why, until its merge is recorded.

`lane <lane> --merge` (#519) is the page to read before a merge, as text or as `data`: `{pr, head, merges, sections}`. `head` is the handed-off commit. `merges` is `{by, why}`: `by` is `orchestrator` when the repo's risk rules ("Risk tiers") let one merge the tier last measured on `head`, or the owner approved the PR at `head` (`approve`, #551; never with `[risk] orchestrator` `none`), which `why` then says, else `owner`; it does not say that the lane can merge. `sections` is `[{name, rows: [{mark, text}]}]`, always these, in this order, after a `Merge order` section that is there only while a merge order (#542) names the lane: What changes (the plain-words text of `explain`, below, first), Done when, Review, Findings, Comments and docs, Tests, Required reviews, CI, Comments from people, Other open PRs, Deploy order, Check by hand. `mark` is `ok`, `bad`, `unchecked` (nothing checked it, or a person has to) or `note`; what was not checked has a row that says so. Done when has the plan's cases, each with what shows it; a `test` case is as the plan says. Review names the commit a session read and says when later commits were not reviewed. Required reviews has each `[[review.required]]` lens that applied when `diff` last measured `head`, with the commit it read, never one an `after_review` carry only passed on; one that did not read `head` also refuses `merge`; then the lane's `costs`, each `ok` only when the newest review is of `head`, no code went unread and nothing it raised still blocks. Comments and docs has the count fixed, each one kept with its reason, and what is open or was not checked, of the tidy step and of the reviews' comment and doc findings, which Findings leaves out. CI and Comments from people (unresolved threads a person began, and a review bot's on a doc or a comment) come from one `gh api graphql` call on this machine, 10 s, and Other open PRs (#532: each of the 100 last updated open PRs that changes a file this one changes, of the first 100 files of each, and a row for what was not read) from another; a failed one is said there and the rest still prints. Deploy order has the `order` of each `[[deploy]]` rule that applied when `diff` last measured `head`. With `--machine` the rest is that machine's, and `internal` when its chaperone is older and gives no page. The UI's merge dialog shows the same page, the ledger's part first.

`explain <work id>` (#531) writes the plain-words text that page starts with, about the commit the lane last handed off: what changes for a user, what could go wrong, what is worth a second look, and whether to merge and why. One session of the current pipeline's `explain` check (lean6: no tools, at most `explain_tokens` and `explain_timeout`), whatever pipeline the lane is on, is given the goal, what the page says was checked and the diff, as data. `data` is the `check.finished` `explain` it wrote (events.md), with exit 0 also when no text came of it: `outcome` is then `skipped` and `error` says why, and so does the page, which keeps the lane's last text if it has one. A text about another commit than the one handed off is shown with that commit named. No gate reads any of it. A handoff that enters ready starts `explain <id> --missing` in a process of its own and neither waits for it nor reports it. `--missing` starts no session when the commit has a text and prints `{work_id, head_sha, already: true}`. A second `explain` on the lane waits for the first; it takes none of the lane's run lock, so a `verify` is never refused for it. A lane that has handed off no commit is `invalid_input`. For a lane of another machine, run it there.

`report` is new (#620): one day of every machine in `machines.toml` (#621). The day is `--day`, by default today, from midnight to midnight by this machine's clock; one that is no `YYYY-MM-DD` day or has not begun is `invalid_input`. Each machine reads that day and the seven before it once, from its ledger in one read transaction and from its counts of failed and slow commands (above); the others are told the days as UTC times (`--ends`, internal), so their time zone does not matter. A machine that cannot be read is in `not_read`, `{machine, why}`, and on the page as `NOT READ`, and in no number; that never fails the command. One whose chaperone has no such report says to update it there. It prints one page of text, with at most five rows of each list and how many more there are, unless `--format` is given; then `data` has all of them: `{day, start, end, machines, not_read, counts, times, lanes, silent_lanes, many_rounds, failed_starts, ended_orchestrators, extra_reviewers, refused, slow_commands, commands_note}`, `start` and `end` in UTC, `machines` those read, this one first. Each row but those of the last three lists has its `machine`; on the page another machine's lane is `<machine>:<key>`. A number nothing recorded is null, on the page `not known`, never 0.

- `counts` has how many rows each list has. `counts`, each of `times` and each row of `extra_reviewers`, `refused` and `slow_commands` have `compared`: per number `{day_before, week_median, week_days, worse}`. `week_median` is over the seven days before that day, without the days on which no lane merged; `week_days` is how many of them are known, and under three it is null, on the page `too few`. A row an earlier day does not have counts as 0 there, its times as not known. Commands are compared only with days on which the same machines counted for the whole day. The page has it as `45m (30m, 20m)`: the day, the day before, the median.
- `worse`, on the page `! WORSE`, is a number at least a quarter above both (or the one that is known), and by at least 5 minutes for a time, 5 seconds for a slowest command, 5 for how often a command was refused or slow, and 1 for any other count. `lanes`, the number of reviewers, their `runs`, `findings` and `confirmed`, and `total_ms` are never `worse`.
- `lanes` has each lane whose PRs are all merged, the last one that day: `{work_id, key, repo, title}` and, in minutes, `queue_min` (from the `queue.added` of the item its first claim took to that claim), `building_min` (from the claim to the start of the first check of a `verify`), `verify_to_ready_min` (from there to the first ready handoff with its PR), `ready_to_merged_min` (from there to the merge, `stats`' `ready_to_merge_h`) and `longest_silence_min` (before that handoff). `times` has for each of the five `{known, median, worst, worst_lane}` over the lanes of all machines where it is known. A ready lane that is not merged is in neither.
- A silence is the time in which a lane's own sessions recorded nothing while it was at work. Not counted: the time a check of its own ran, it was held for its Claude account, a question of its was open, or it was ready, blocked, queued or over. What another session records on the lane, a nudge say, does not end it. `silent_lanes` has the longest of each lane, merged or not, that was 30 minutes or more: `{minutes, since, still}` with the lane's fields. It is measured up to the end of the day, or to now, and `still` says that it was not over by then, so one that goes on for days is in the report of each.
- `many_rounds` has each lane with 3 or more `review_rounds` (complete reviews, over all the PRs the lane has had) or `send_back_rounds` by the end of the day, one of them on it.
- `failed_starts` and `ended_orchestrators` are the day's `queue.failed` and `orchestrator.ended` (events.md) with their `at`. `extra_reviewers` has per reviewer, over the machines, `{reviewer, runs, answered, unanswered, findings, confirmed, median_min, worst_min}`, as `stats` counts them.
- `refused` has `{command, reason, code, count}` and `slow_commands` `{command, count, longest_ms, total_ms}` of the commands that took 1 second or more, summed over the machines, the most and the longest first. Both are null when no machine counted anything by the end of the day or could read its file, and `commands_note` says which, or that the counts begin within the day, with more than one machine read per machine.

`stats` is new (#89). It prints [R11](research/r11-observability-cost-metrics.md)'s numbers for a cohort of lanes, read from the log in one statement (the cohort's events in lane order, each lane folded once), then one query per lane for its spec as it stood at the claim (`planned_size`); nothing is stored, so every total is a sum over what these read. The cohort is the lanes with a `pr.merged` whose `merged_at` is at or after `--merged-since` (`YYYY-MM-DD`, read as 00:00 UTC, or RFC 3339 UTC with milliseconds; anything else is `invalid_input`), or the `--work` ids (repeat the flag; a repeated id counts once, an unknown one is `not_found`). An empty cohort is `lanes: 0` with null medians. `data` is `{cohort, lanes}`. With `--scan-reverts` it first records each revert of a cohort lane's merged PR found on its repo's default branch (events.md "Escapes"; through `gh api`, so it needs `gh` signed in, and it is a write: `--agent`/`--session`), then prints the numbers with `reverts` known. `pipeline history --scan-reverts` does the same over every merged lane (of `--repo` when given). `escape record` (#276) writes one `escape.recorded` on the lane that merged `--pr` and answers the record as `attention record` does; a PR no lane merged is `invalid_input`, and the same `--pr` and `--fix` again replay. `--revert` records a revert, as the scan does, for one it cannot see or one that reached production.

Each lane is `{id, title, kind, pipeline_id, claimed_at, merged_at, claim_to_merge_h, ready_to_merge_h, questions_open_at_merge, escapes, with_pr, merged, rating, tokens, timing, peak_context, attention, waivers, accepted_without_ref, send_back_rounds, plan_check, quality_gate, cases, size_waiver (the newest owner size waiver's `lines` and `head_sha`, null without one or after its overturn; a lane's own size reason raises nothing and is not one), over_cap (a counted harness review of the lane has `over_cap`), cut_findings (the design_tests lens's findings titled `cut:` on those reviews), size_estimate (`{estimate, measured}`: the newest `estimate` a plan check stated (an owner's plan waiver states none), as held at the lane's first harness `diff`, and that diff's `code_lines`; null when either is missing), planned_size (`{estimate, measured}` (#546): the `Estimated added code lines:` of the lane's section in its spec, as it stood at the lane's newest claim, and the newest harness `diff`'s `code_lines`, null before one; null when that section states none), merge_verdict, verdict_on_head, code_lines_after_review (the newest `after_review` carry's `code_lines_after_review`, null without one), base_merge_rounds (its complete rechecks with `base_merge`, carries aside, which no limit counts; the cohort has their sum and `lanes_with_base_merge_round`, #365), head_reviewed, flat_rounds, reraised_findings, verified_findings, verified_findings_after_handoff, extra_reviewers, unreliable_tests, commits_after_handoff, sources}`:

- `claimed_at` is the first `lane.claimed` (a reopened lane keeps it, so its wait counts), `merged_at` the latest `pr.merged.merged_at`, and `claim_to_merge_h` the hours between them, only when every PR the lane held (`pr.opened` or a `changed.pr_ref.to`) has merged (`merged`).
- `escapes` lists the lane's `escape.recorded` as `{fix, revert, reached_prod}`, in log order (events.md "Escapes").
- `ready_to_merge_h` is, summed over the lane's merged PRs, the hours from the first ready point while the lane held that PR (a handoff with `ready: true`, or a `lane.ready_overridden` with `ready: true`) to its `merged_at`; null until `merged`, or when no merged PR had a ready point. `questions_open_at_merge` is the count of `open_questions` on the newest handoff before the lane's newest `pr.merged`, null until `merged`; `pr open` lists the newest handoff's under "Open questions at merge". `rating` is the owner's newest `work rate` of the lane, `unrated` with none, null until `merged`.
- `tokens` is `{total, steps, by_account, by_cli}`, null when the lane has no usage event. `by_account` has the same counts per Claude account (#455): each usage event counts for the account it names (a review session's, #456), else the account `work get` would have shown when it was appended (`unknown` while none was named), so a takeover on another account splits the lane's tokens at it. A Codex session's usage (`cli` `codex`, transcript or harness lens) and an agy run's (`cli` `agy`, #457) are spent on no Claude account: they count in `total`, `steps` and `by_cli` only. `by_cli` has the same counts per the event's `cli` (`unknown` for an event that names none). `steps` is keyed by step: `parent` (the lane's own agent), `subagent`, `side` (a `usage record` run), and for a harness session its `lens` (`plan`, `correctness`, `design_tests`, `intent`, `codex`, a required lens's name, `verifier`, `extra_check`, `verdict`; `harness` for one with no lens). Each, and `total` over them, has the four token counts `uncached_input` (fresh input, as `usage get` counts it), `cache_write`, `cache_read` and `output`, summed skipping nulls as `usage get` does (a count no session of the step reported, as Codex's `cache_write`, is null, never 0), and `sessions`, the step's distinct sessions (a subagent's `agent_id`, else `session_id`). No dollar figure. `peak_context` is the largest parent `input_total`.
- `timing` is `{<step>: {runs, total_ms, median_ms}}`, null when no event of the lane carries a time: each harness `check.finished` that is not carried (a carried one ran no session) adds its `elapsed_ms` under its `check`, each of its `lenses` rows its `verifier` row and its `extra_check` row the row's `elapsed_ms` under its `lens`, and its `checkout_ms` under `checkout`. Events from before these fields add nothing.
- `attention` counts `attention.recorded` by `type`, plus `waived`: each `finding.updated` to `waived` and each `check waive` (a `check.finished` with `reason: waived`), the owner's decisions; `send_back_rounds` is the highest `sent_back` round.
- `waivers` counts the lane's `finding.updated` to `waived` by `waiver.kind` (`none` for one written before waivers had kinds), so a waived finding that later escapes shows which kind failed; `accepted_without_ref` lists each `accepted` waiver with no `ref` as `<event>/<key>`, for the owner.
- `plan_check` and `quality_gate` are the latest `check.finished` of that check: `{outcome, head_sha, findings}` when it ran, `{outcome, head_sha, reason}` when skipped, null when absent.
- `cases` (#363) is `{test, run, hand, missing, would_meet, to_owner, sent_back}`, null when the lane has no harness `cases` event (events.md): from the newest one, its cases by `shown` and the lengths of its `would_meet` and `to_owner` (at most 20); `sent_back` counts the lane's `cases` events that sent it back.
- `merge_verdict` is the latest `merge_verdict` that ran, `{decision, head_sha}`, null when none ran, so a missing verdict reads apart from a NO or a YES on an older head.
- `verdict_on_head` is true when, for every merged PR, the latest `merge_verdict` that ran on its merged head (the gate's rule: the shorter sha, at least 7 hex, is a prefix of the longer) said yes; null until every PR the lane held has merged (a stack lane with a layer still open is null, not true).
- The review numbers read `check.finished` `local_review` and `pr_review` that ran (R11's `review.finished` and `finding.recorded`, events.md "Replaced names"). `head_reviewed`: every merged head has a local review on it (null until every PR has merged, as `verdict_on_head`). `flat_rounds`: adjacent local scores, recorded after the lane's first PR and ordered by daisy's job id, where the later is not higher. `reraised_findings`: verified findings grouped by trimmed lowercased title, the distinct jobs in each group minus one, summed, plus each finding a counted harness review wrote with `same_as` (the verifier ruled it a repeat of an earlier one). `verified_findings`: findings (by `finding_key`, once each) whose latest record in job order is verified. `verified_findings_after_handoff`: those whose latest record is on a review recorded after the first real handoff (one whose `next_action` does not start with `reviewing`, else the earliest; all of them when there is no handoff). The time is when Chaperone recorded the review, since daisy's finish time is not stored, so a review recorded late counts as after.
- The harness's `review` counts as a review too: only a complete one from the harness producer, as `findings.open_blocking` reads them, and a carried one only when the review it names counts (its findings stay that one's). Its finding is verified while its latest `finding.updated` move, by anyone, in log order, is `verified` (a `refuted` clears it; `disputed`, `fixed` and `waived` keep it). It counts for `head_reviewed` as a local review does, and for `reraised_findings` each harness review is its own job. Its `flat_rounds`: a complete, not carried harness review on another commit than the one before it that finds again every verified `finding_key` of that one (which had at least one).
- On a lane stamped with a schema 2 pipeline (by the stamped id whatever its hash: a prompt edit moves the hash; `v20`, no longer embedded, still counts as one), the handoff of `verified_findings_after_handoff` is the ready point instead, since its first handoff is at planning: the first harness `merge_verdict` that said yes, else the first `pr.opened`.
- `extra_reviewers` (#586) is `{<reviewer>: {runs, skipped, answered, findings, confirmed, dropped, tokens}}` over the lane's reviews with an `extra`, `{}` without one: the times it was listed and not skipped, the times it was skipped (#614), the times it answered, its findings and those of them confirmed and dropped (the rest are `unconfirmed`), and its `usage` summed under the tool's own names, which differ between tools and may count a token under two. One that found what another did is confirmed too. The cohort has their sum, and `resting` (`skipped, no answer in its last 3 runs, tried again after <time>`) on one that is skipped on this machine now, absent otherwise.
- `unreliable_tests` (#652) is `{<name>: <times>}`, `{}` without one: how many of the lane's harness `tests` events have the test in `unreliable` (events.md), its name on one line and cut to 200 characters. The cohort has their sum. The PR body (after `Tests: left to CI`) and the merge page's Tests section name the lane's, each with its commits, at most 20 and then how many more.
- `commits_after_handoff` is always null: it is a git count (events.md, PR), not a ledger read.
- `sources` names where the numbers came from: `reviews`, the checks its reviews came from (`local_review`, `pr_review`, `review`), and `ready_point`, which point the after-handoff count used (`handoff`, `verdict`, `pr_opened`, or null with none). `tokens.steps` is keyed by its step.

`cohort` has `lanes`, `with_pr`, `merged`, `too_few_lanes` (under 25: flagged, not scored), `claim_to_merge_h_median`, `ready_to_merge_h_median`, `questions_open_at_merge` (summed) and `lanes_with_questions_open_at_merge`, `days_since_merge` (days since the cohort's newest merge, two decimals, null with none), `lanes_too_young` (merged lanes whose last merge is under R11's `escape_days`, 14 days, old: their escapes are not known yet), `escapes` and `reverts` (each `{count, per_merged_pr, reached_prod, lanes}` over the merged lanes at least 14 days past their last merge, the known ones: `count` and `reached_prod` their records with `revert` false or true, `per_merged_pr` that count over the known lanes' merged PRs, two decimals, `lanes` the known lanes with one; null with no known lane, and `reverts` also null unless the call passed `--scan-reverts`, with `missing` saying which), `tokens` (the lanes' `{total, steps, by_account, by_cli}` summed per step, per account and per cli, null with no usage; a message recorded on two lanes of the cohort, which usage's worktree match allows, counts on each), `timing` (the lanes' runs merged per step, in the same shape), `attention` (summed per type; a `rated` is not attention), `ratings` (merged lanes by their `rating`: `clean`, `rework`, `bad` and `unrated`), `waivers` (summed per kind), `accepted_without_ref` (every lane's, as `{work_id, finding}`), R11's first five (`lanes_with_usage` (lanes with a parent `input_total`), `peak_context_median`, `context_tokens_per_merged_pr_median` (parent `input_total` over the PR count, merged lanes with usage), `lanes_peak_over_500k`; `lanes_reviewed` (lanes with a recorded review: the coverage of row 2's sums), `flat_rounds`, `reraised_findings`; `lanes_head_reviewed`; `lanes_with_commits_after_handoff`, `verified_findings`, `verified_findings_after_handoff`; `lanes_plan_checked`, `plan_check_skipped` and `quality_gate_skipped` (counts by reason), `lanes_quality_gated`, `lanes_verdict_on_head`, the last two over lanes with a PR as R11 defines, `lanes_with_cases` (lanes whose `cases` is not null), `cases` (their `{test, run, hand, missing}` summed), `cases_to_owner` (their `to_owner` summed) and `lanes_cases_sent_back`, `lanes_size_waived` (lanes the owner raised the size cap for, to compare their rounds and escapes), `lanes_over_cap` and `lanes_with_cut_finding` (lanes reviewed past the cap, and those of them with a `cut:` finding), `lanes_estimated` and `lanes_over_estimate` (lanes with a `size_estimate`, and those of them whose measured lines are past 1.5 times the estimate), `planned_sizes` (`{lanes, over_cap, measured_per_estimate_median}` over the lanes whose `planned_size` has both numbers: how many, how many of them have `over_cap`, and the median of measured over estimate, two decimals, an estimate of 0 aside, null with none)), `finding_outcomes`, `extra_reviewers` and `missing`. `finding_outcomes` counts, per lens (a confirmed extra finding's is the reviewer that found it; `none` when a finding names none), each finding of a counted, not carried harness `review` on a merged lane (`merged`) by outcome, from its newest `finding.updated` (#279): `fixed` (status `fixed`, or waived `fixed`), `wrong` (`refuted`, a dispute the verifier upheld included (#339), or waived `disproved`), `intentional` (waived `accepted`, `scope` or `deferred`: real, deliberately not changed in the PR), `did_not_matter` (ruled `unproven` by the verifier and not settled since) and `unlabelled` (anything else: a waiver written before waivers had kinds, an answered question, or any finding still unsettled when it merged, since the verifier rules `fixed` only on blocking ones). A finding whose newest move is the lane's `finding label` (#326) counts under its label instead. A `same_as` repeat is left out; `reraised_findings` counts it. A key a later round raises again counts once, as its newest copy, the one `pr open` lists. A merged lane's newest daisy `pr_review` that ran (#349) adds each of
its findings under `daisy`, by its `finding label` (`fixed` included), else `unlabelled`. Every lens lists all five, so its false-alarm rate is `wrong` plus `did_not_matter` over their sum, and `unlabelled` shows how much is unknown. Nothing is guessed: a finding gone in a later round is not read as fixed. A median is over the non-null lane values, rounded to two decimals, and null when there are none. `missing` maps each cohort number printed as null because nothing records its input (by its cohort name; the lane fields of the same rows are null for the same reason) to what it needs: `lanes_with_commits_after_handoff` always, the three token numbers of row 1 when no lane in the cohort has a parent `input_total` (`lanes_peak_over_500k` is then null, not 0), and every review number when no lane in the cohort has a recorded review (with one, a lane without a review counts as unreviewed, not unknown). `sources` counts the lanes per review check (`reviews`) and per ready point (`ready_point`).

`pipeline current` (#106) prints `{id, hash, claimable}`: the pipeline a new claim stamps by default (`lean6`, #483), and in `claimable` the `{id, hash}` of each embedded document a first claim may stamp with `work claim --pipeline` (`v21` and `lean1` to `lean6`). Skills read the version from here rather than naming one, so a lane's stamp and its skill cannot disagree.

`pipeline limits` prints `{pipeline: {id, hash}, limits}`: the `[limits]` table of the lane's stamped pipeline with `--work` (a lane with no stamp this binary loads is `invalid_input`), else of `pipeline current`'s; `{}` when the table is empty.

`pipeline history` (#112) prints each version of the pipeline changelog with the lanes that ran on it, so the pipeline's own performance can be shown (the UI's Pipeline page, `lane-stats`). It reads `<dotfiles>/claude/pipeline-changelog.md` (`--dotfiles`, default `~/dotfiles`; `~/.claude/pipeline-changelog.md` links to it): every heading that starts `## v` and a digit must be `## v<N> <YYYY-MM-DDTHH:MMZ>` (UTC), optionally followed by ` (ledger only)`, N and the time rising in file order, else `invalid_input` naming the line, as is a missing file; a time that has that shape but is not a real one (`2026-13-40T25:61Z`) is `invalid_input` naming its version; a version's `entry` is the text under its heading, up to the next `## ` heading. Lanes are every lane not cancelled (`--repo` keeps one repo's, any case), read as `stats` does (one statement for the events, one query per lane for its spec), after one query per version that checks its time is real, all in one read transaction; each lane's review rounds are then projected from its events (one projection per lane). A lane's version is the `(ledger only)` version its `pipeline_id` names, else the first `pipeline vN` (as words; `pipeline v17.1` names v17) a handoff summary names, in log order, unless that one is `(ledger only)`, else the version whose time is at or before the lane's first `lane.claimed` (`manual` before the first version), as `lane-stats` assigns them; a `(ledger only)` version is never assigned by a stamp or a claim time (#401); so an open lane can move at its first handoff. A lane never claimed and never stamped ran no pipeline and is left out. `data` is `{versions}`, one row per changelog version (newest first, a version with no lanes too), then any stamped version the changelog lacks, then `manual` when it has lanes: `{version, started_at, entry, engine_ids, lane_ids, version_from: {pipeline_id, stamp, claim}, lanes_review_rounds, review_rounds_median, cohort}`. `started_at` and `entry` are null for a version not in the changelog. `engine_ids` are the distinct engine documents its lanes were claimed under (`work get`'s `pipeline_id`, such as v17.1 next to changelog v17). `cohort` is `stats --work <lane_ids>`'s `cohort`, so its `claim_to_merge_h_median` is the per-version median and its `attention.sent_back` the version's send-backs. `review_rounds_median` is the median of the engine's `review.local_rounds` (the count the gates read) over the `lanes_review_rounds` lanes with at least one local round (a local review that ran or a `review_round` check; a daisy PR review alone is not one), null when none had one; a lane never reviewed is left out rather than counted as 0.

`doctor` with no `--skills` (#525) checks each repo at `watch` or `auto` for what would stop its first lane, with this session's `PATH` and home. A finding's `kind` is `login` (`gh auth status` or `claude auth status` fails; once for the machine, `file` null), `checkout` (its folder is gone), `trust` (`.claude.json` in `$CLAUDE_CONFIG_DIR`, else the home folder, has no `hasTrustDialogAccepted` for the checkout or a folder above it), `profile` (the base branch's profile has no `[tests]` that loads, or a `[smoke]` that does not) or `tool` (a command of those tables starts no executable, past `env` and its assignments, or names a subcommand that `cargo --list` lacks). What cannot be read is a finding. No findings: `data` is `{repos}`, each repo's checkout.

`doctor --skills` (#106) checks skill and script files against this binary, so a skill that drifts from the CLI fails before a lane runs it. It never opens the ledger. `--skills` takes directories (read recursively, hidden entries skipped) or files: `.md`, `.sh`, `.py`, and extensionless scripts with a shell or python shebang (only their first 128 bytes are read to tell). A call is the binary's argv after `$L`, `"$L"`, `$chaperone`, `"$chaperone"`, or the word `chaperone` followed by a command (after a space, `/` or `(`); in Markdown only in fenced blocks and code spans (which may wrap within a paragraph), never prose; shell lines join `\` continuations and skip comments; a word stops at `|`, `;`, `&`, `)`, a backtick or a redirect. In Python, a call is a run of string literals whose first is a chaperone command, on a line that names `ledger` or `chaperone` (`[ledger, "work", "get", id]`, `cli(ledger, ["work", ...])`, `daisy("work", "list", cli=ledger)`). A placeholder (`<id>`, `"$PR"`, `$(...)`, an f-string, any other expression) stands for any value. Each call goes through this binary's own parser; an unknown command, flag or value is a finding, and so, in a fenced block or a shell file (whole commands), is a missing required argument or a value that does not parse (`--limit lots`); a missing argument or bad number in a code span or a Python list (either may be a fragment), or in a call with a word that may expand to several (`"$@"`, `$*`, `"${a[@]}"`, an unquoted `$x`), and a placeholder's refusal are not. `--flag=<placeholder>` keeps its flag, so the rest of the call is still checked. `--status` of `work update` and `work list`, and `--reason` of `check record` for its `--check`, are checked against the ledger's lists, as `--flag value` or `--flag=value`. A fenced `json` block with a `changed_files` key is a handoff: each key, nested ones too, must be a field the ledger keeps (it drops the rest). In `.md` files, every `pipeline vX` and `Pipeline version: **vX**` must name one of `pipeline current`'s `claimable` ids. A path with no such file, no call in any file, or an unreadable file is a finding too, so a wrong path never passes. With `--repo <checkout>` it also compares the commit this binary was built from (`build`, embedded at build time, empty outside a git checkout) with the repo's `origin/main` on `crates`, `pipelines`, `Cargo.toml` and `Cargo.lock`, so a docs-only merge does not flag it; it does not fetch. It runs only on a checkout that holds the root commit of the history the binary was built from (embedded with `build`): on another project's repo it is skipped and `origin_main` is null. No findings: `data` is `{pipeline: {id, hash}, build, invocations, files: [{path, invocations}], origin_main?}`. Any finding: `drift` (exit 1).

Lease: `--lease-secs` defaults to 900, minimum 30, maximum 86400. Claiming a `done` or
`cancelled` item is `invalid_input`.

`--pipeline <id>` names the pipeline a lane's first claim stamps, one of `pipeline current`'s
`claimable`: the default (`lean6`, the same as no flag), or `v21` or `lean1` to `lean5`, which stay selectable:
recorded on `lane.claimed` as the default stamp is. An older id (`v20`, `v19`) or one not embedded is
`invalid_input`, and so is `--pipeline` on a renewal, a takeover, or a claim of a lane already
stamped. `v19` and `v20` are no longer embedded (#367). On a lane stamped with a schema 2
pipeline, `check record` refuses `plan_check` and `merge_verdict` (events.md, producer):
the harness runs them (`check run plan`, `check run verdict`); `check waive plan` and a smoke
claim stay.

`--source-text-file <file>` hands in the issue's own text at a lane's first claim, for a
tracker the harness cannot read (Linear, a local issue store, plain text). The file is JSON
`{"title": "...", "body": "..."}`, the shape `gh issue view --json title,body` prints: a
non-empty title, a string body, no other key, at most 64 KiB of UTF-8. It is stored on
`lane.claimed` as `source_text` with `from: caller`, redacted as every payload is, and the
lane's reviews are shown it as they are a gh read (fenced, the owner's words, data). A
`github` lane still reads its issue with `gh` (`from: harness`) and uses the file only when
that read fails. A bad file, or the flag on a lane already claimed (a renewal, a takeover, a
later claim), is `invalid_input` before any write. A spawner
supplies it by running the lane's first claim itself, as the lane would, before the lane
starts, with the lane's own `DAISY_AGENT` and `DAISY_SESSION`:

```
chaperone work claim <id> --worktree <worktree> --branch <branch> --lease-secs 86400 --source-text-file <file>
```

The lane then finds itself claimed already and goes on. `work get` adds `issue_text`, which a
lane has: `harness`, `caller`, `error` (gh could not read it and nothing was handed in) or
null (none stored), so a lane without issue text is visible.

`work claim --account` (#455) names the Claude account the lane runs on, `work` or `personal`;
any other name is refused before anything is written. It goes in the claim's payload as
`account` (no column). `work get` (so `work board` and `lanes` too) shows `account`: the newest
`lane.claimed` or `lane.taken_over`'s, or a `lane.renewed`'s since that named one; null when it
named none, so a renewal without `--account` keeps it and a takeover without one clears it.

`work claim` (#641) also writes `.claude/settings.local.json` in the worktree it is given, so that each Claude
session started there, on any account, has only Chaperone's plugin and the tool servers, plugins and skills the
repo ships. The user's other sessions do not read it, and nothing under a Claude config dir is changed. What a
lane keeps of the user's own is in `[claude]` of `.chaperone/profile.toml` on the base branch, each key optional:

```toml
[claude]
mcp_servers = ["sentry"]         # by the name `claude mcp list` shows
plugins = ["name@marketplace"]   # as in `enabledPlugins`
skills = ["merge"]               # by the folder's name; a claude.ai one is `anthropic-skills:<name>`
bundled_skills = true            # the skills Claude Code ships with; false when unset
```

The owner of a machine adds to that list there, for lanes of one repo or of all, without a change to the repo:
the same keys, in `plans.toml` in the ledger's folder (`plans`, above; the file needs its `machine` line):

```toml
[lane_tools."*"]                 # lanes of every repo
skills = ["merge"]

[lane_tools."owner/name"]        # this repo's lanes too
mcp_servers = ["puppeteer"]
```

A lane keeps what any of them names. A binary from before `lane_tools` refuses a `plans.toml` that has it, so update
the machine first.

A key the owner set or changed in the file is kept. What an earlier claim put there (kept in the worktree's git
dir as `chaperone-lane-settings.json`) is written anew by each claim, so a lane gets a tool added to
`plans.toml`, or to the profile once that is merged and fetched, at its next claim and in the session after it. The skills and plugins switched off are those found
at the claim in `~/.claude`, `$CLAUDE_CONFIG_DIR` and each `config_dir` of `plans.toml`. The path is added to the
clone's `info/exclude`. A file that cannot be written never refuses the claim: `settings_warning` in its output
says why, and the lane then loads all the user has. That is so when the path is not a linked worktree (the user's
own sessions would read the file), git tracks the file, it is behind a symlink, or the profile or a settings file
does not load. A spawner claims before it starts the agent, so a lane it started, from the queue or by hand, and one moved to
another account have the file from their first call. An open session keeps what
it started with, so one that makes the first claim itself (a person typed `/chaperone:lane` with no spawner) asks
to be started again before it does any work.

Claude Code sets what cannot be kept by name: a claude.ai connector, and a server that a plugin brings (the
plugin's skills and hooks load). A server Claude Code itself adds, or one the user's own `allowedMcpServers`
names, still loads. Codex and Cursor have no such file, so their lanes start with all the user has.

Switching a lane's account (#456) is that renewal: `work claim <id> --account <other>` as the
holder writes one `lane.renewed` naming it, and `stats` files the lane's later tokens under it.
`work get` also shows `cli_session_id`, the Claude session the lane's newest `rate_limit` stop
left (`hook stop-failure`), for `claude --resume` on the other account; null until one.
A review (`review pr` too), plan, verdict, dispute, tidy or explain session (not `review eval`) started with
`CHAPERONE_CLAUDE_ACCOUNTS` set runs on one of the accounts it lists. An entry is `name=path`, comma
separated with no spaces, the name of lowercase letters, digits and dashes and listed once, the path
absolute: a directory is a config dir, given to `claude` as `CLAUDE_CONFIG_DIR`; an executable file
(#571) is a program run in place of `claude`, with the arguments, stdin and environment `claude` would
get. The machine's owner writes that program and it signs in as the account, so Chaperone never sees a
key; it must pass every argument on, as they carry the session's tools, sandbox and limits. The own
login is listed as the path `command -v claude` prints. As `work=/home/me/.claude-work,team=/opt/bin/claude-team`.
Any other entry is refused before any session starts, by its place and name, never its path. The
session runs on the first account that is not busy: no lane on a live
lease runs on it (the `account` `work get` shows) and no lane stopped on `rate_limit` on it
with no lane claimed or renewed onto it since (the stop does not say whether the 5-hour or the
weekly limit ran out, so only a move back says it reset), so it neither spends a building lane's limit nor runs
on a spent one; with every account busy it keeps the caller's. Its usage names that `account`
(events.md, harness usage).

A session that ends because its account is used up starts again from the beginning on the next listed
account (#571), with the same prompt, arguments and token limit and a timeout of its own: the other free ones in the order
listed, then the busy ones, each at most once. Only the CLI's own failure that says so counts (a session,
weekly, model or spend limit, a budget or credit balance with nothing left, as
https://code.claude.com/docs/en/errors words them under "Usage limits"); a passing 429, a timeout, the token limit or a bad
answer is handled as without a list, and so is a list of one. A runner's Codex fallback is asked only once every account is used
up. When no session answers, its error is `every listed Claude account is used up (<names>); the last one
said: <text>`: `verify`'s `stopped` has it, and the lane gets one `stopped` attention that `inbox` shows
until the lane's next fact (an `explain` session stops no lane). The next session starts on the first account again.

Before each session its account is asked for room (Room, under `plans`), the caller's own login too when no list is set: a full one is
passed over as a used-up one is, with no session started. When a session that only Claude answers has no account with room as the run
begins, the run is refused `invalid_input` before any session: `every listed Claude account is used up (<name>: <window and
reset>; ...); nothing ran: run it again after <time>`. No result is recorded and no attempt counts; `verify` says it in `stopped`, and
the lane gets the same `stopped` attention.

`check record` is new (#16, next to `reviews record`). The recorder passes its own
`--session`. The write is refused when that session is any session that has held the
lane (events.md, producer), except a `smoke` on a lane stamped `v20`, which is only the lane's
claim there and may come from the lane's own session. `--head` is 7 to
40 lowercase hex digits. `--reason` is required with `skipped` and must be one the check allows
(events.md). `--decision` is required for `merge_verdict` and refused for every other
check. `--findings <n>` is required for a `plan_check` or `quality_gate` that ran and
refused elsewhere. `--note <text>` (#406) goes with a `smoke` skipped for `small_change` only and
is required there: one non-blank line of at most 500 characters saying why the last passing smoke
still shows the change. The CLI then refuses (`invalid_input`) a lane whose pipeline has no
`[limits]` `smoke_skip_lines` (20 on lean3 to lean6; "the lane's pipeline takes no smoke skip"), a lane
with no commit whose smoke passed ("a skip never stands for the lane's first smoke: run one"), and
a skip whose code lines added plus removed from that commit to `--head` (as `check run diff`
counts code, test files included) are at or past the limit, naming both; else the skip carries
`small_change` `{from, code_lines, note}` (events.md). `--evidence <file>` (repeat for up to 12) goes with `smoke` only: the files
the smoke wrote or showed, the claim of the session recording it, never the harness's. Each is
read by the CLI by R13's rules: a relative path is read from the lane's worktree root, its real
path (links resolved) must be inside the worktree and not under `.git` or `.chaperone` there,
and it must be a regular file of at most 1 MiB of UTF-8 text with no NUL byte (the type is
checked before the file is opened, so a FIFO is refused, not waited on; this guards against
accidents, not a lane that swaps the file between the check and the open). Every rule is checked
first: the check and the count, then each file is read and named, then the record is tried and
rolled back (so a session that held the lane, or any other refusal, stops here); only then is
each file stored in the evidence store (redacted, its last 256 KiB), before the event that
carries `evidence_files` commits. A refusal is `invalid_input` and writes no event and no file.
`--run <script>` (#225) goes with a `smoke` that ran only, never with `--evidence`: the script
is read by the same rules, then, after the trial record (which carries the run as if it passed),
the CLI runs `bash -- <script>` in the worktree's root as `check run` runs a command (stdin empty,
the session's and git's repository variables removed, the end of each stream kept, a 30-minute
deadline). The script's text, `$ ["bash", "--", "<script>"]`, its stderr and stdout, then
`exit <code>` (`null`, and `(timed out)` at the deadline, when it has no code) is the claim's
evidence file, named by the script's path, and the payload carries `run: {argv, exit}`. A run
that exits non-zero is recorded too, and claims nothing (`smoke.claimed` needs `exit` 0); a
script that cannot start writes nothing. On a lane stamped `v20`, a session `smoke` that ran
without `run` is refused at the write (`invalid_input`), so a claim's evidence is what its
command printed and how it exited, never a script the lane names as evidence. The output is part
of the payload's hash, so a run claim replays only when its output is the same.
(A write that fails only between the trial and the real record, such as a lane claimed in that
moment, leaves its content-addressed files in the store.) It prints `{event_id, work_id, kind, replayed, at, payload}`.

`check run diff` is a check the binary runs itself rather than one a session reports
(events.md, producer `harness`). It first takes the lane's run lock: a file
`<ledger>.lane-<id>.lock` beside the ledger, locked as `migrate` locks its own but without
waiting, so a second `check run` on the lane while one runs is `conflict` (exit 4) and writes
nothing. The lock goes when the command ends, however it ends. The lock file itself stays next
to the ledger, one per lane, and is never removed (removing it would race the next run). `verify`
and `check run` also hold a lock on `<ledger>.lane-<id>.check`, which names the check for `lanes`;
a read tries only that one, so it never makes a run `conflict`. Then it
reads the lane's `worktree_path`, `branch` and `base_sha`, and in the worktree the commit the
lane is on (the tip of its `branch`, else `HEAD`, as a ready handoff reads it, within 5 s), then
that commit's numstat against the merge base (committed files only, no renames; the bases are
read as remote-tracking refs, so a local branch named `origin/main` is never taken for one) and
its tree, those two within one 10 s deadline. A stack's layer is measured against the layer
below: when the lane's `branch` is on origin, `gh api` of
`repos/<repo_slug>/pulls?state=open&head=<owner>:<branch>`, the head percent-encoded (REST, which costs no GraphQL points, #656; in the worktree, within 120 s) names its PR's base, and a base other than `main` or `master` is the
base, as `refs/remotes/origin/<base>`; a gh call that fails is `internal`, and such a base this
clone has not fetched is refused naming `git fetch origin <base>`. A branch not on origin makes
no gh call. With no open PR, the layer below is the lane's stack parent in the ledger (the
nearest lower `lane_pos` on its spec and lane key, not done or cancelled, with a branch), as
`refs/remotes/origin/<its branch>`, refused naming `git fetch origin <branch>` while this clone
does not have it; with none, the nearest commit of `git rev-list <head>` not on the base that is
the tip of another branch on origin for which the same call names a PR
(no gh call when no such tip exists). The review prompt names that branch, with the tracker
key of the ledger's lane on it in the same repo, as the layer below. A lane with no worktree, a relative or missing
one, a git call that fails or times out (not marked retryable yet), a numstat past 16 MiB and
a base profile that is a link or no file, is not TOML (with or without `[diff]`) or whose
`[diff]`, `[size]`, `[assets]`, `[test_changes]`, `[risk]`, `[[companions]]`, `[[deploy]]`, `[[review.required]]`, `[review] extra` or `[review] test_bar` does not load (a required lens
needs a `name` with no space or `:`, a non-empty `when` and a prompt; a `[[deploy]]` rule (#532) a non-empty `when` and an `order`, one line in the owner's words that the merge page and `merge` warn with when the change touches a file `when` names; a `test_bar` must be text; `[risk] orchestrator` is `none`, `low` or `medium`) are `invalid_input` and
write nothing. So is a
commit that breaks a companion rule of the base profile: each `[[companions]]` has a `name`
(no space or `:`), `when` and `needs` (non-empty glob lists), and a commit that changes a file
`when` names must change one `needs` names. The refusal names each broken rule, the file that
triggered it and the files it needs. A lane commit (merge base to the lane's commit) whose
message has the trailer `No-companion: <name> <why>`, the why not empty, waives that rule, so a change that truly
needs no doc edit says so in its history; git's log is read for it only when a rule is broken, and a log past 1 MiB refuses rather than
read as no waiver.
A binary older than the table ignores it. So is a commit that weakens a test its merge base
already had, while a file it does so in has no reason (#272). In the Rust and TypeScript or
JavaScript files it changes: a test removed (a `#[test]` function, also one no longer marked as
a test, or an `it(...)` or `test(...)`; one of the same name added elsewhere is a move), an
assertion removed or changed (an `assert`-named macro, or a call of `expect` or `assert`, in a
test, a helper or other code), a skip added (`#[ignore]`; `.skip`, `.todo`, `.skipIf`, `.runIf`,
`.fails`, `.failing`, `.fixme`, `xit`, `xtest`, `xdescribe`; `.only`, `fit` and `fdescribe`, which
skip the rest). In any language: a snapshot file
changed or deleted, one `**/*.snap`, `**/__snapshots__/**` or a glob in `[test_changes]
snapshots` of the base profile names. Other
languages' tests are not read. The refusal names each (the first 30); a lane commit's trailer
`Test-change: <path> <why>`, the path as the refusal prints it and the why not empty, gives a
file's reason, which the event and the PR body then show. It does not lower the count. A diff of
those files past 16 MiB or a trailer log past 1 MiB refuses. A binary older than `[test_changes]`
ignores it. The event's `risk` is the commit's tier (#275), from the base profile's `[risk]`:
`low` and `high`, glob lists, and `orchestrator`, all optional. The first that holds decides: a
file under `.github/workflows/` or `.chaperone/` is high, whatever the profile says; so is one
`high` names; so is a test change but `assertion_changed` or `snapshot_changed`, which make it
medium; a file `low` does not name makes it medium, and so does a commit that changes no file; else it is low.
With no `[risk]` nothing is low. The lane never sets it: its own edit of the profile is not read
and is itself high. A binary older than `[risk]` ignores it. The per-file list goes to the
evidence store before the one `check.finished` that names it is written. It prints what
`check record` prints.

Every `check run`, so every step of `verify` and `pr open`, and a smoke skip
(`check record --reason small_change`) first compares the clone's base with the forge's (#262),
since the lane can move a ref in its own clone. `gh api graphql`, run outside the worktree on the
item's `repo_slug`, names the default branch and its commit, tried three times over about 10 s, but once when GitHub's limit is used up.
When the first of `origin/HEAD`, `origin/main`, `origin/master` this clone has is at another
commit, or it has none, the harness runs `git fetch origin <default branch>` once in the worktree
and compares again. Still different, or no answer from the forge, is `invalid_input` naming both
commits or the failure, and nothing is written: run it again once the ref or the network is
right. A base that matched is read at that commit until the command ends, wherever its ref moves
meanwhile. A stack's layer has the branch below it compared the same way. An item with no `repo_slug` is not compared: its base is whatever the
clone's ref says, and gh takes the repo from the worktree. The harness's git calls ignore the clone's replace refs and `info/grafts`,
which would fake the history a merge base is found in. The lane runs as the same user, so a `gh` or a binary it replaced on its own
`PATH` is outside what this catches.

`check run tests` takes the same lock and reads the commit the same way, then the `[tests]`
table of `.chaperone/profile.toml` on the base branch (the first of `origin/HEAD`,
`origin/main`, `origin/master` as remote-tracking refs, read at one commit, which the event
records), never the lane's copy. The table: `commands`, a list of argv arrays run in order with
no shell;
`target_dir`, optional, the name of a variable (`[A-Z_][A-Z0-9_]*`, not `PATH` or `HOME`; for
cargo `CARGO_TARGET_DIR`) the harness sets to `targets/lane-<id>` beside the ledger, the lane's
own build directory, never shared with another lane, whose builds would replace the binaries its
tests run; and `timeout_secs`, optional, 1 to 86400, default 1800, for the checkout, every
command and the checks after them together; `changed`, optional, one argv the run uses in place
of `commands` (a repo whose full suite runs in its merge queue): it runs with `CHAPERONE_BASE`,
the merge base of the lane's commit with the base `diff` uses (a stack's layer's too),
`CHAPERONE_HEAD`, the lane's commit, and `CHAPERONE_CHANGED`, the path of a file in the
checkout's `.git` naming the changed paths, one per line, as `diff` lists them. That merge base
joins the run key, so a moved base runs again. `changed` is refused in any table but `[tests]`,
and an empty argv is refused. Unknown keys in `[tests]` are refused. No profile,
no `[tests]`, no command or a bad key is `invalid_input` and writes nothing. A result already
stored under its key (events.md) is printed with `replayed` true and nothing runs.

A profile may have a `[rerun]` table beside `[tests]` (#651; a table of its own, so a binary that
predates it still loads the profile): `command`, an argv that starts with the whole argv of one of the
`[tests]` commands (or `changed`), and `failed`, how the line of a failed test reads in that command's
output, `*` for any text and `{name}` for the test's name (nextest: `* [*] (*) * {name}`). When that
command exits non-zero, the names are read from the last 4 MiB of each output stream and `command`
runs once, in the same checkout and before the same deadline, with each name added as an argument of
its own (no shell). If it passes, the run goes on to the next command and the event names those tests
in `unreliable`; if not, the run failed. Nothing runs again when no name was read (a build that
failed), when an output stream was longer than that, on a timeout or a signal, or when one of the
failed tests may be the lane's: its diff from the merge base changed a line of that test or of anything
in its file but another test (in a Rust file with a `#[cfg(test)]` module, in that module), or no
Rust, TypeScript or JavaScript file of the commit is seen to define it. But for a timeout or a signal,
the evidence then says why. The command must run every test whatever fails (`--no-fail-fast`): the
second run covers only the tests the first one named. A `[rerun]` that does not load, whose `command`
starts with none of the commands or whose `failed` has no `{name}` is `invalid_input`, as a bad
`[tests]` is; `check run smoke` does not read it.

Else every run starts from a fresh repository the harness owns at `checkouts/lane-<id>` beside
the ledger: whatever is there (a killed run's) is deleted first, then `git init` with hooks off
(`core.hooksPath=/dev/null`), the lane's commit fetched by sha from the lane's repository
(`git fetch --no-tags <path> <sha>`: no remote, no other ref), and checked out detached. The
whole directory is deleted again when the run ends, however it ends, and no git state is kept
between runs, as a test command can write the repository's `.git` (config, sparse checkout,
excludes) and so change what a later run would check out. One that cannot be deleted refuses
the next run. So the lane's hooks, config, filters, excludes and replace refs never reach the
checkout, and the lane's repository is only read. Every git call the harness makes sets
`GIT_NO_REPLACE_OBJECTS=1` and drops `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT` and the
`GIT_CONFIG_KEY_<n>`/`GIT_CONFIG_VALUE_<n>` variables, whose config would beat the repository's
own (the user's global config is still read). The build directory `targets/lane-<id>` is kept
between runs for speed: it is a cache an earlier commit's build could have written, a trade-off
under the same-user trust model. It and a leftover `checkouts/lane-<id>` (exactly `lane-<digits>`, a
directory, never a symlink) are removed once the lane is done or cancelled, or its current PR has a `pr.merged` whatever its
status, or for an id the ledger does not have, under that lane's run lock, skipping a lane whose lock is held: at the start of every
`check run` and `verify` (whatever is not removed is left for the next), or now with `check prune`,
which writes nothing to the ledger and prints `{removed: [path], skipped: [{path, why}]}`.

Each command runs in the checkout with stdin empty and the environment less the session's
variables, the ones that point git at another repository and the config variables above, in
its own process group: at the deadline SIGTERM, then the group killed 2 s later, and when the
command exits its group is killed too, so a process it left in its own group neither holds its
output nor outlives it (one it moved to another group or session is not reached). Only the last
16 KiB of each output stream is kept, and the run stops at the first command that fails (one whose
`[rerun]` passed did not). If all pass, the checkout's `HEAD` must still be the commit, and `git status --porcelain
--untracked-files=normal --ignored` must show no tracked change and no new untracked file or
directory; new ignored entries (a whole ignored directory counts once) are counted, not failed,
and a listing past 1 MiB is not read and fails. These checks target accidental writes; an index
flag such as `assume-unchanged` hides a change from them. A failing command, a command killed by
a signal, a moved `HEAD`, a dirty tree, a cut listing and a timeout are a `check.finished` with
`result` `fail`; a command that cannot start, or a checkout that cannot be made (git's own
message is kept), writes nothing.

Each command runs as `nice -n 10 <argv>`, so the repo's commands run at low priority; the event
and evidence name the repo's argv. A program that is not a file with an exec bit (a path from
the checkout, else a name on `PATH`) is a command that cannot start; one that passes that check
and still fails to exec under nice (such as a script whose interpreter is missing) is nice's exit,
126 or 127, recorded as a failed run.

A `check run tests` (and the tests step of `verify`) that has to run takes one of the machine's
heavy slots (`slot run`, above) first, after the replay check and before its timeout starts, so the
wait is not timed, one at a time on the lane's `repo_slug` (none: no repo, as before), and writes
the same waiting lines (its lane the actor's agent, its command `check run tests --work <id>`),
before any error envelope. Its commands run with `CHAPERONE_SLOT`
set to that slot, so a command in the profile wrapped in `slot run` runs at once. Inside a slot
already (`CHAPERONE_SLOT` set) it takes none and passes that slot on. The slot is released once
the commands and the checks after them end, before the event is written; the event's `slot` has
`slots` (the limit) and `wait_ms`, and `inherited` (the slot it ran inside, with `wait_ms` 0) when
it took none. The commit under test is the one read before the wait, so a lane that commits while
waiting has its earlier commit tested and recorded. A replay and `check run smoke` take no slot.

`check run smoke` is `check run tests` on the base profile's `[smoke]` table, which has the
same keys and rules as `[tests]` but `changed`, recorded as check `smoke` with the harness producer (events.md).
A profile with no `[smoke]` is refused (`invalid_input`, nothing written), never a pass: whether
a lane needs a smoke is a gate's to say, not this command's. The lane's stamped pipeline must
define the `verdict` check (v20 on); a lane on v19 is refused (`invalid_input`, nothing
written, the message says the lane records smoke with `check record`), as a harness `smoke`
would meet v19's `smoke_recorded` from the lane's own session. The lane's own account of its smoke stays a session's `check record
--check smoke`, with its evidence files.

`check run review` takes the same lock and reads the commit the same way. The lane's stamped
pipeline must name the review's checks, each with a runner (`[runners]`: the CLI, model,
tools, `tokens_limit` (Claude only), timeout and an optional `fallback`, another runner with none of its own) and a prompt file: `review_correctness`, `review_design_tests`,
`review_intent` and `review_codex` (the lenses) and `review_verifier`; a Claude runner must
name a model and a `tokens_limit`; and `[limits]` must hold `review_attempts`, 1 or more. v19 names none, so
a lane on it is refused (`invalid_input`, nothing written) and keeps recording reviews with
`check record` and `reviews record`. Each `[[review.required]]` lens of the base profile
(`name`, `when` globs, `prompt`, the repo's own question) whose `when` names a changed file is
one more lens on the `review_correctness` runner, never skipped for size, its row in `lenses`
under its name, so the review is not complete until it has run; a name that is a pipeline
lens's or `verifier`, or is given twice, is `invalid_input`, nothing written. With any, the
review's `<profile>` below is the sha256 of the pipeline's hash and each lens's name and
prompt digest, so a review from before the rule replays or carries nothing; with none it is the
pipeline's hash. On a pipeline with the `review_convex` check (lean6, #522) the harness adds one more
lens by itself, `convex`, a name no `[[review.required]]` may take: what the change does to Convex
performance and cost, before against after. It runs when a `package.json` at the commit names the
`convex` package and the change touches a source file (JavaScript, TypeScript, Vue or Svelte, no test and
nothing under `_generated/`) that is under a `convex/` folder, or whose text at the commit imports a path
naming `convex` or `_generated/api` or `_generated/server`, or passes `api.` or `internal.` to a query, mutation,
action or subscription call. In a repo that uses Convex any other change gets a `skipped` row saying "not
needed"; a repo that does not gets no row. It is folded into `<profile>` as a required lens is, it is
shown the smoke, and its answer (events.md, `cost`) is refused without `documents` and `compared`; a
`worse` row that no blocking finding names the function of has a `risk` raised from it. It does not run again on a
fix: the recheck is told its bar. A fix that is the first to touch Convex gets it, as any lens no review has run. Then it writes the rulings a crash left unwritten on the
lane's newest review, and a complete review already stored under its key (events.md;
`<profile>` is the hash above) is printed with `replayed` true and nothing runs, unless a `[[review.required]]` lens did not read
that commit (a lane from before #532), which then runs alone. A
complete review by this pipeline on another commit of the same tree (an amend that kept the
tree), or whose diff against its merge base has the same `patch_id` (a clean merge or rebase
onto a newer base; events.md), is carried to this commit, `carried_from` (and `carried_by`
`patch_id` for the second) and no findings of its own (events.md), and no session starts:
the lenses would only word their findings anew. The `patch_id` is read in the lane's
worktree before anything runs (a diff or patch-id git cannot give is refused, `invalid_input`,
nothing written), three lines of context and submodule pointer changes shown whatever its diff
config or `GIT_DIFF_OPTS`, and any change to the lane's diff, whitespace or a file mode
included, gives a new one. A commit whose only change since the lane's newest complete review is a merge of the base with no
conflict and no edit (its `--remerge-diff` is empty, read in the harness's checkout, where no merge driver of the lane's clone runs) keeps that review's `patch_id`, though the base changed the lines around the lane's (#524). A commit that already has it
replays it, so flipping between commits of a tree appends nothing after the first carry. Else,
on a pipeline whose `[limits]` holds `review_rounds` (v21: 3, 1 or more), a lane that already
has that many fresh reviews (complete harness reviews numbered `round`, not carried; one from
before the limit has no `round` and does not count; an incomplete one never counts, as it
leaves nothing to fix and `review_attempts` bounds it), or the newest `rounds_waiver`'s (the owner's or the harness's below)
`rounds`, is refused (`invalid_input`, naming the limit, "needs you", and `check waive
rounds`): two fix rounds, then the owner decides. Once per lane the harness grants one fresh
review more by itself instead (#341), when the limit is the pipeline's (no `rounds_waiver`, the
owner's or an earlier grant, sets it: the owner's limit is theirs) and the fresh review before the newest raised a blocking
finding and none of its findings still blocks (each ruled `fixed` or `refuted`, or `waived`,
deferred included): a harness `rounds_waiver` with `rounds` the limit plus one and `note`
"round <n> settled every blocking finding of round <n-1>", written only once the tree's
`review_attempts` refusal below has passed. `verify` stopping on findings that still
block at that limit adds "the lane is at its review_rounds limit of <n> fresh reviews: needs
you", or, when that grant is due, "... and has one more by itself: <note>". On a pipeline that
reviews with one decides-the-merge session (lean1, lean2) the lane at its limit is never refused: while
it has had fewer complete rechecks than `[limits] rechecks` (lean1 1, lean2 2) and its newest fresh review left
a blocking finding a fix can settle (open or verified), the commit gets a recheck (below);
a `[[review.required]]` lens reads every commit that may merge (#532): on one no complete review covers it runs again, on the whole change, beside a due recheck, else (or when the commit's stored review left it out) alone, as does the `convex` lens
when no complete review of the lane has run it. Alone it is a review with `verdict_from`, which keeps the newest review's decision and counts against no limit; while a finding of such a lens blocks, the verdict copied from a review is a no;
otherwise the newest complete harness review is carried to it (`carried_by` `after_review`, no
session, its `verifier` row without rulings) with `code_lines_after_review`, the code lines added
and removed to this one from the commit a session last reviewed (the newest complete harness review
that is neither an `after_review` carry nor one with `verdict_from`) as `diff` counts code, after a merge of the base only in the
files the lane changes or changed at that commit; null when that commit is not an ancestor (after a rebase).
`verify`'s note there says, on lean2, "fix what holds and verify, which rechecks the fix (<used> of
<n> rechecks used)" before each recheck; on lean1 "one fix, then one recheck of it (rechecks)" before the recheck, and
after it "the recheck left them open: defer each ..." or, when every blocking finding is titled
`owner:` or disputed, "the recheck left them open, each titled `owner:` or disputed: the owner's,
needs you". The recheck is one session on the `recheck_lean` check, shown only the files of the
change, the diff since the reviewed commit (the whole change after a rebase, or a merge of the
base with any other commit or an edit outside its conflicts, as git's `--remerge-diff` shows it
(git 2.35 on; before it every merge counts); when a merge of the base is the only change since,
the diff of only the files the lane changes or changed at that commit, `base_merge` true on the event, and the recheck counts against no
`rechecks` limit, #365) and that review's findings that block and are not disputed; it rules each `fixed` or
`open` and decides yes or no, and a key not offered, one ruled twice, a blank why or no decision
is no answer. With `[limits] recheck_findings` (lean4 to lean6) it is also shown the smoke and may raise
`blocker` and `risk` findings on the fix (events.md, `review`): the next recheck is offered them
beside the fresh review's, a recheck is due while any of them blocks, and after the last one
they stay open for the owner, as the fresh review's do. With `[limits] extra_rechecks` (lean6, 1), once the
rechecks are used, a new commit gets that many more by itself while a finding blocks (#525), and one more for each
`check waive recheck`: it is shown the smoke and told to rule on the findings it is offered and raise none, one whose fix breaks something else as `open`. A no from it that leaves none open stays a no (`no_stands` on the review). No such recheck starts
on a commit a session already judged, or for what only a review of that same commit raised. A review with `verdict_from` judges no commit: it uses no recheck, a recheck owed there still runs, neither's attempts count against the other's `review_attempts`, and it keeps `no_stands`. Else a tree that already has
`review_attempts` reviews by this pipeline, complete or not (an `after_review` carry is none), is refused (`invalid_input`,
naming the limit and `chaperone check waive review --work <id> --reason <why>`): a lens that
fails every time would otherwise make each rerun pay for the others again, so the owner grants
more on the commit (counted after its newest `attempts_waiver`), waives the findings, or the lane
pushes a commit that changes the tree.

Extra reviewers (#585, [ADR 0585](decisions/0585-extra-reviewers.md)) are other tools, `cursor-agent` and `agy`, that
review beside the lenses on a lane's first full review. The base profile lists them (`[review] extra = ["agy"]`, an empty
list for none), else the machine does (`CHAPERONE_EXTRA_REVIEWERS=cursor-agent,agy`); another name is `invalid_input`.
None is listed by default: **the change and what it is for go to the model of each listed tool**. They get 180 s once the
lenses are done, then are killed. Each runs inside `bwrap`, the checkout read-only, with its own login, no variable of the
caller, and rules that refuse it a shell, writes and the web. One with no `bwrap` (macOS), no login or not on `PATH` is
not run. One that gave no answer in its last three runs on this machine's ledger, over all its repos and whatever the reason,
is skipped for a day after the last of them (#614), then tried once: an answer ends it, another miss skips it for a day more.
`verify`'s review step and the event show `extra` (events.md): who answered, why one did not, which was skipped, and what each
found. `pr open` names those that did not answer or were skipped in one line of the body. None of it blocks by itself (#586, [ADR 0586](decisions/0586-extra-check.md)): one session, `extra_check`, on the
verifier's runner or a lean pipeline's own reviewer's, checks the 5 most severe findings of each reviewer against the
code, in what is left of 300 s after the lenses (a verifier's own time not counted). One it verifies is `confirmed`: a finding of the review like any other,
which blocks by its severity, with who found it in `found_by`. The same bug found twice, by two of them or by the main
review too, is stored once and names each. One it refutes or cannot prove is `dropped`, kept in `extra` with the reason.
One it did not rule on, all of them when it gave no answer (`extra_check` says why), stays `unconfirmed`. It does not
run when they found nothing, or when a lens or the verifier failed.

A session, the verifier's on a dispute included, starts only on a commit the harness does not
already know cannot pass (#176): with no harness `diff` on the commit, `uncounted_files` over 0
where the pipeline has the `no_uncounted_files` gate, or a newest harness `smoke` or `tests` on
the commit that failed, the run is refused (`invalid_input`, naming what failed, nothing
written beyond the leftover rulings and a due extra round), and `verify` stops at `review` with
it. Tests that never ran do not refuse, as `verify` runs them after the review, nor do failed
ones that ready does not need: on a pipeline with no `tests_or_no_code` gate (v21, lean1, lean2),
or on a commit that changes no code or has a pass carried to it. There is no override: a new commit, or a later run of that check that passes, lifts it.

Else it asks `--version` of each CLI a session on this diff uses (`claude`,
`codex`; a lens skipped for size, below, uses none), the first of that name on `PATH`, run by its full path, reads the commit's files as
`diff` does and their merge base in the lane's worktree, makes a fresh checkout as `tests`
does (removed when the command ends), and reads `git diff <merge base> <commit>` there,
where the lane's git config does not reach. The reviewed commit's own `.gitattributes` still
applies: a file a rule such as `-diff` hides has no text in the diff, and the event counts
such files in `uncounted_files`, but for assets (`[assets] globs`, as `diff` names them in
`asset_files`), which the file list marks `asset` for the lenses to judge by name. A CLI that cannot start (on the first account; a
later one, once an earlier account is used up, leaves its session not run with `Claude account <name> did not start`,
and the review is still recorded), a checkout that cannot be made and
a diff past 16 MiB are `invalid_input` and write nothing beyond those leftover rulings, except a
CLI that only sessions whose runner names a `fallback` on another CLI use (v20: `codex`): those
sessions are answered by the fallback, and the row says so (events.md, `review`).

A lens whose `[limits]` holds `<lens>_min_code_lines` (v20: `codex_min_code_lines`, 200)
is skipped when the harness `diff` on the commit counts fewer code plus test lines (`code_lines`, `removed_code` and `test_lines`: added plus removed, as #223 measured them): no session, its row
in `lenses` says `skipped` and why, and the review can still be complete.

The lenses run at once, each a fresh headless session in the checkout (no lane
variables, Claude Code's sandbox; Codex read-only, without the user's config, `.rules` files
or the checkout's `AGENTS.md`), given its prompt file and then the facts: the commit, the merge
base, the changed files with their counts and the diff, cut after 128 KiB at a line with a
note saying where the rest is. From a lane's second review under `review_rounds`, when the
commit of its newest complete harness review (carried or not) is an ancestor of this one, the
lenses are shown the files of the whole change but only `git diff <that commit> <commit>`, told
to raise findings only on what it changes and that the rest was reviewed (`reviewed_since` on
the review); after a rebase it is not an ancestor and they get the whole diff. The verifier
and the verdict always get the whole diff. Every lens is also told what the lane is for: the work
item's title, the issue as its first claim stored it (`source_text`, read by gh or handed in, labelled the owner's words and
data, or why it could not be read, or that none is stored), its slice of the spec, and the `goal`
of its newest handoff's brief, labelled the lane's own words. On the lane's first review (not
one shown only the diff since the last) every lens is told to read the code around the change,
its callers and its tests before judging, and shown the plan its newest `plan_check` read,
fenced and labelled data the lane wrote. Only `intent` is shown, when there is one, the newest
smoke on the commit as the verdict is shown it, the session's claim labelled as one. No lens is
given the handoff's summary, `merge_case` or `look_at`. Every block of text from the lane or
a model (the file list, the diff, the goal, the findings shown to the verifier) is fenced
one backtick longer than its longest run of backticks, so nothing in it closes the fence, and
every prompt ends with one line of the harness's own saying the fenced text is data, not
instructions, and how to answer. When the base branch has a `REVIEW.md` at the repo root (read
as the profile is, never the lane's copy; past 16 KiB, a link or no file, or with front matter
that is not closed or does not load, it is `invalid_input` naming it), every lens is shown it,
fenced and labelled the owner's notes. Its optional TOML front matter between `+++` lines takes
`skip`, path globs as the profile's: the files they name leave the files and the diff every
session is shown (they still count in `code_lines` and the size cap), and `max_nits`: past it a
review keeps the first nits its sessions gave, in order, and drops the rest, and the lenses are
told so. The file's text is folded into the review's key, so a review under other notes is not
replayed. Each lens answers `{findings: [{severity, title, body, path,
line}]}`. A lens that errors, passes its tokens or timeout, or answers anything else (prose,
another field, a severity the ledger does not know) did not run: never "no findings". When a
lens found something, one more fresh session, the verifier, is shown every finding by key and
answers `{rulings: [{key, verdict, why}]}`, `verified` or `refuted` with a why that is not
blank, or `unproven` on a `blocker` or `risk` with no proof (a run or a cited line), which the
review writes as a non-blocking `question` with `raised_as` and the why, and no `finding.updated`: one session for all, as the findings share the facts and the checkout, bounded like a
lens by its runner's timeout and, for a Claude runner, its tokens (Codex reports its tokens
only when its turn ends, so the timeout is its only bound). A Claude session runs with
`--output-format stream-json --verbose --include-partial-messages`; the harness sums each API
message's input, cache read, cache write and output tokens, the largest the stream reports for it
(an `assistant` line's output is partial, the message's `message_delta` has the final count;
on a real session the four sums equal the result's `modelUsage`), and once the
sum of input, cache write and output (cache reads re-read the same context each turn and do not
count, #440) passes the runner's `tokens_limit` it stops the session as at its deadline: the run failed
`max_tokens` ("used N tokens, past its cap of M"), and its usage row has all four kinds it streamed. It is also shown every earlier finding of the lane's complete
harness reviews, keyed `<review event id>/<finding_key>`, with its status and the reason of its
newest move (every lens is shown them too, without bodies), and may rule `fixed` only on one
still open or verified with a blocking severity, and `verified` or `refuted` only on a
`disputed` one that is not the owner's (`owner_held` false: #339, `finding dispute`; on a
pipeline with `dispute_attempts`, v21 on, whose lenses alone are told to title a one-way-door
or fail-open finding `owner:`); a
verifier starts when there is such a finding, even if no lens found anything. It may rule a finding of this review `same`, with
`same_as` an earlier key that still blocks, as `findings.open_blocking` counts it (the
verifier is shown which do), or one of a blocking severity the owner `waived`: the review writes it as a non-blocking `question` with
`raised_as` and `same_as`, and no `finding.updated`, as the earlier finding keeps the point's
standing. Never against a refuted, fixed or non-blocking earlier one, so a lens that now proves
that point has it judged afresh.
One that fails, or rules on a key it was not shown, with a verdict that key does not take or
twice, or gives a blank why, rules on nothing, and every finding stays open (still blocking). Each
session's prompt and whole answer are stored first, as two evidence files.

It then writes, in this order: one `usage.reported` per session that left a session id
(events.md, Usage), one `check.finished` (check `review`: the lens table, the verifier,
`complete`, the findings), and one `finding.updated` per ruling on a finding still open (for
`fixed`, open or verified, with this commit as `head_sha`; for a dispute, still disputed, with
the verifier's why as `reason`; an earlier finding moved after the review's event is left for a
new ruling), carrying the review's harness producer, so the verifier rules whichever session started the
run (finding statuses). It is the second command that appends more than one event, after
`usage report`, each event in its own transaction. A crash leaves whole events: usage rows
without a review are what those sessions cost, and stay; a review whose rulings are missing
is finished by the next `check run review` on the lane before any review is replayed, carried
or run (only the merge base and `patch_id` are read first), with no session started. A review that is not `complete` runs again on the same tree, up to
`review_attempts`. It prints the `check.finished` as `check record` does.

`check run verdict` takes the same lock and reads the commit the same way. The lane's stamped
pipeline must name a `verdict` check with a runner and a prompt file (a Claude runner naming a
model); v19 does not, so a lane on it is refused (`invalid_input`, nothing written) and
keeps recording verdicts with `check record`. `[limits]` must hold `verdict_attempts`, 1
or more. The verdict runs only on a clean commit, so a NO can be neither bought nor caused by
running it early: the commit must have a harness `diff`, a newest harness `tests` that passed
(only on a pipeline with a `tests_passed` gate, v20; from v21 the repo's CI runs tests, no local
run is needed and the verdict is shown `tests: null`), a newest harness `review` that is `complete` (carried counts; a newer incomplete one uncovers an
older complete one) under the key `check run review` derives from the base profile now (the
pipeline's hash folded with the required lenses the change touches), so a review run while the
clone's base ref named another profile, the ref since restored, is not one, and, when the
base profile declares `[smoke]` (read as `tests` reads `[tests]`), a newest harness `smoke` that passed. Otherwise it
is refused, naming what is missing or failed, and nothing is written. Blocking findings do not
stop it: they are shown, and the verdict may say no. A verdict that ran, yes or no, stands for
(lane, tree, pipeline): on this commit it replays, on another commit with this tree it is
carried with this commit's fact ids (events.md, the key), and nothing runs. It also stands for
its diff's `patch_id` (read in the worktree as `check run review` reads it, refused the same
way): on a commit of another tree whose diff has it (a rebase onto a newer base that kept the
lane's patch), it is carried the same way, `carried_by` `patch_id`, when the commit's complete
review is the one the verdict read or a carry of it; a fresh review there means a fresh verdict. A NO is reopened
only by a waive or a refutation recorded after it, or by changing the code; nothing else the
harness shows reopens it, as the base and its profile come from the lane's own clone. Else a
tree whose verdict sessions gave no answer `verdict_attempts` times by this pipeline is refused
(`invalid_input`, naming the limit): the owner decides. Else it asks `--version`
of the runner's CLI, reads the change and makes a checkout as `review` does, and starts one
fresh session there, given its prompt file, what the lane is for (as every lens is
told), the change (as every lens is shown it) and the harness's results as JSON: the key fields
of the newest `diff`, `tests` and complete `review` on the commit, the findings on the lane
that still block, from every review (labelled so, with a disputed one read `open`: the dispute
is the lane's word), and the newest smoke on the commit: whether the profile declares one, the
harness's `check run smoke` when it does and, labelled a claim the harness did not check, a session's `check record --check smoke` on the commit (or a
short form of it) with its `run` and the last 4 KiB of each evidence file; each fenced, then the harness's
closing line. It is told nothing else the lane
wrote: no summary, `merge_case` or `look_at`. It answers `{decision, why, proven,
not_proven}`, `decision` `yes` or `no` and a why that is not blank. It writes a
`usage.reported` for the session, then one `merge_verdict` with the harness producer: `ran`
with the decision, or `skipped` with `reason` `no_answer` when the session errored, stopped or
answered anything else, never a default yes or no. A verdict stands for its tree: the same
tree and pipeline replay it, so a NO is reopened only by a waive or a refutation recorded
after it, or by changing the code, which is deliberate. It prints the `check.finished` as `check record` does.

`check run plan --file <plan>` takes the same lock and reads the commit the same way. `--file` is
required here and refused on every other check. The lane's stamped pipeline must name a `plan`
check with a runner and a prompt, and `[limits]` must hold `plan_attempts`, 1 or more (none
before v20, so a lane on v19 is refused and keeps `check record`), but for a schema 2 pipeline
with no `plan` check (lean2), where it stores the plan with no session (`plan_check` `skipped`,
`reason` `no_session`, events.md) after the same checks, and a commit with code is refused
without naming a waiver. The commit must change
no code file against its base, as `diff` counts code (any file a `[diff] code` glob of the base
branch's profile names, or not under `docs/`, ending in `.md` or named by a `[diff] not_code`
glob, with or without counted
lines): the plan is attacked before code exists, so a commit with code is refused
(`invalid_input`, giving the count of code files and lines, the first three paths and the
owner's waiver), and a base profile `diff` refuses is refused here too. The base profile's `[cases] catalogue` (a list of strings) goes in the session's prompt with the plan's cases as the harness read them (`plan_check` in events.md). With no profile or no `[cases]` there, the catalogue is that of the TOML file `CHAPERONE_PROFILE` names (#363), the owner's own, for a repo shared with a team: the repo's replaces it, never merges with it, and only `[cases]` is read from it. Unset or empty, or a file with no `[cases]`, is none. Set, it must be an absolute path to a regular file of at most 1 MiB whose TOML and `[cases]` load, or the plan check is refused (`invalid_input`, naming the path), also when the repo has its own `[cases]`. The lane's own shell can set the variable, which is fine only because the catalogue asks questions and gates nothing. A `[cases]` that does not load, in either, is refused here only: no other command reads it. The plan file must be a
regular file (a link to one is followed; the type is checked before it is opened, so a FIFO is
refused, against accidents rather than a lane swapping the file in between) of at most 64 KiB of
UTF-8 text that is not blank; it may sit outside the worktree, where agents keep their plans.
All of these write nothing. The plan is named as the evidence store keeps it, redacted, and
that text is what the session is sent; a plan check that ran on the same tree, pipeline and
plan replays while it is the lane's newest, else is carried as a new `ran` naming it
(`carried_from`, events.md), and one whose sessions gave no answer `plan_attempts` times there is refused (the
owner can waive the check). Neither stores the plan, which is written to the store only when a
session runs on it. Else one fresh session in the harness's checkout of the commit (no diff is
read) is given its prompt, what the lane is for (as every review lens), the plan, fenced, and the
commit and merge base, and answers `{findings: [...]}`
as a review lens does. It writes a `usage.reported` for the session, then one `plan_check` with
the harness producer (events.md): `ran` with the findings, or `skipped` with `reason`
`no_answer`, never "no findings". It prints the `check.finished` as `check record` does.

`check waive plan` is the way past the plan check for a lane that coded before its plan
was attacked: the owner's, or the lane's own (#340) when the check cannot run now. The lane's stamped pipeline must name a `plan` check (else `invalid_input`: a lane
on v19 records a skipped plan check with `check record`, and a waiver there would fail its
gate). It reads the commit the lane is on as `check run` does and appends one `plan_check`
`skipped` with `reason` `waived` and `note` the `--reason` (one non-blank line of at most 500
characters, redacted at write), producer `session`. From a session that has held the lane it is
refused unless the head's harness `diff` changes code (`commit.changes_code`; with no diff on the
head, refused: run `check run diff`) or the head's newest plan has had `plan_attempts` `skipped`
`no_answer` plan checks, and refused once the owner has overturned a plan waiver (`check overturn plan`).
The same waiver again replays (keyed as `check
record`, on the payload as stored). It waives the plan check only, and gates nothing by itself:
a gate reads it as `plan_check.reason` `waived`. It prints what `check record` prints.

`check waive size --lines <n>` is the owner's escape from the size cap for a lane whose change
only makes sense whole. It reads the lane's commit the same way and appends one `size_waiver`
`ran` with `lines` `<n>` (above 0) and `note` the `--reason`, producer `session`; the same waiver
again replays. From a session that has held the lane `--lines` is refused: the lane's own `check
waive size --reason <r>` (#340) records why its change is past the cap, a `size_waiver` with no
`lines` that lifts no gate, which `pr open` shows; from anyone else `--lines` is required. A lane
may not record one once the owner has overturned its size waiver (`check overturn size`).
`--lines` is refused with `plan` (`invalid_input`). It raises that lane's limit alone, for every commit:
It is projected as `commit.size_waived`, which no embedded pipeline gates on since v20 left (#367).
Uncounted files still refuse. A pipeline with no `code_lines_at_most` gate (v21 on) needs none: past the cap its review asks
what to cut (`over_cap` on the review, docs/events.md).

`check overturn plan|size --work <id> --reason <r>` is new (#340): the owner's answer to a plan
waiver or size reason the lane wrote itself. It appends one `plan_check` or `size_waiver`
`skipped` with `reason` `overturned` and `note` the `--reason`, producer `session`, refused from
any session that has held the lane, and refused when the lane's newest `plan_check` or `size_waiver` is no waiver (nothing to overturn). The lane's own plan waiver counts the `no_answer` plan sessions of the head's newest plan (its `plan_ref`), as the plan run's limit is per tree and plan. A plan overturn fails `plan_or_no_code` again
(`plan_check.reason` is `overturned`); a size overturn drops an earlier `--lines` raise, so
v20's `code_lines_at_most` applies again. After either the lane may not waive that check again.
It prints what `check record` prints.

`check waive rounds --rounds <n>` is the owner's raise of the cap on fresh reviews
(`review_rounds`, v21: 3) for one lane, after reconsidering its approach. It appends one
`rounds_waiver` the same way (`rounds` `<n>`, above 0), refused from any session that has held
the lane; the newest one, the owner's or the harness's extra round, is that lane's limit, in place of the pipeline's. `--rounds` is
required with `rounds` and refused with `plan` and `size`, as `--lines` is refused with `rounds`.

`check waive` or `check overturn` without `--said` is refused to an orchestrator above the repo's tier on the commit the lane is
on (`merge`, "Risk tiers"), but `check waive size` on a lane that gave its own size reason (#525). With the owner's words (`--said`, #577) either is the owner's.
`pr open` lists what the orchestrator accepted, with its reason, under "Resolved without the owner".

`check waive recheck` (#525, lean6) grants one more recheck of what still blocks, once the lane's rechecks, the one
that runs by itself and any earlier grant are used. It appends one `recheck_waiver` the same way (no field but
`note`), refused from any session that has held the lane, while rechecks are left and when no finding blocks. The
orchestrator grants one per lane; another is the owner's.

`check waive review` is the owner's grant of more review sessions on the commit the lane is on
(#440), for a head whose reviews used `review_attempts` without finishing. It appends one
`attempts_waiver` the same way (no field but `note`), refused from any session that has held the
lane; the `review_attempts` refusal counts that commit's reviews after its newest one, so the
lane gets the pipeline's `review_attempts` again there and on no other commit. The same
`--reason` again on the same commit replays the first; `--lines` and `--rounds` are refused with it.

On v21 and lean2 to lean6 (#390; not lean1, #377) the ready row also needs `pr_review_labelled` (#349), last: `pr_review.unlabelled`, the
findings of the lane's newest daisy `pr_review` that ran (by job) still `open` with no
`finding label`, is 0. It is 0 with no such review, so a lane whose repo has daisy off, or whose
review never ran (daisy down, failed, timed out: `reviews record --none`), is never held by it.

lean2's ready row has no `plan_or_no_code`, and takes `fixed_or_spent` (`no_blocking_findings`, or
`review_spent`: `review.spent`, events.md) in place of `no_blocking_findings` and `yes_or_spent`
in place of `verdict_is_yes`, so a lane out of rechecks is ready with its no on the head; its
done row needs `stamp_ok` and `done_verdict`. lean3's (and lean4's to lean6's) ready row is lean2's plus
`tests_or_no_code` (`commit.changes_code` false, or `tests.passed` or `tests.carried`, events.md),
and its `smoke_ok` also takes `smoke_carried` (`smoke.carried`) or `smoke_skipped`
(`smoke.skipped`, under its limit `smoke_skip_lines` = 20), #406.

On v21 `done_verdict` is also met by `pr_merged`: the lane's current PR has a `pr.merged`
(`pr.merged`), so after an owner merge with no verdict on the head the lane still hands off done.
That `phase.entered` carries `merged_without_verdict: true` (events.md, Engine).

`verify --work <id> [--smoke <script>]` is what a lane runs in the background: `check run diff`,
`smoke` (only where the base profile declares `[smoke]` and the commit has no `smoke.from`, which
`diff` decides; it takes no slot, as `check run smoke`), `review`, `tests`
(only on a pipeline with a `tests_or_no_code` gate, lean3 to lean6, and only on a commit that changes code
with no `tests.carried`) and `verdict` on the lane's commit, in that order, each exactly as that command runs it (the
same events and keys, so a step on the same tree replays and starts no session). It takes the
lane's run lock once for every step, so a second `verify` or `check run` on the lane meanwhile is
`conflict` (exit 4) and writes nothing. With `--smoke` it first records the lane's smoke claim on the commit the lane is on, as
`check record --check smoke --outcome ran --run <script>` does (the same events and refusals),
as a `smoke` step; a claim whose script did not exit 0 stops verify there ("the smoke script
exited <exit>: it claims nothing", `<exit>` null when it was killed), as does a refusal, and no other step runs.
On a pipeline with the `tidy_comments` and `tidy_docs` checks (lean6, #483, #521) `tidy` (events.md) comes before all of it, the
smoke claim too, on every commit. Its sessions run in at most `[limits] tidy_passes` (2) passes: the first there, on the whole change;
the second after a review that leaves nothing blocking and no comment or doc finding open, only on the comments no pass has ruled on and the diff the docs
session has not read (none when only comments changed). Verify stops there while an item of any pass is open (`stopped` gets `items`, each
`{kind, path, line, end, text, why, was, copies}`): the lane fixes it, or keeps it with a trailer
`Tidy-kept: <path>:<line> <why>`, whose why may not put the work off ("later", "follow-up", "out of scope"). What is added
after the last pass is listed for the owner. A session with no answer stops nothing; the row's `no_answer` names it. There, a
review that leaves nothing blocking also stops, with `nits`, while a comment or doc finding of the lane's reviews (a `comment` finding, a nit or
convention on a Markdown or `docs/` file, or any daisy PR review finding on one) has no outcome: `finding label` `fixed`, or `wrong` or `intentional` with a
reason that puts nothing off. The commit that fixes them carries the review (`after_review`), with no session but one of each `[[review.required]]` lens, and the tests and the
smoke when it changes only comments and docs. A comment is told from code in Rust, Python, TOML and `.ts` files (not JSX); a Rust doc
comment, which macros read, one a tool acts on, and any file that cannot be read for certain count as code. It stops at the first step that is refused
`invalid_input` (nothing more written; on lean3 to lean6 a base profile with no `[tests]` is one), whose
`tests` or `smoke` did not pass ("tests failed: <argv> exited <n>; its output: chaperone evidence show <ref>",
"smoke failed: ..." for the smoke,
the argv as JSON, the last command run (the run stops at the first that fails, and at its `[rerun]` when that fails too); "did not exit
(timed out or killed)" for no exit; "the commands changed the checkout" when the last command exited
0; `<ref>` the run's `evidence_ref` (#425)), whose `review` is not
complete or leaves blocking findings as the gate counts them (`findings.open_blocking`, complete
harness reviews only, so a plan check's finding does not stop it; the verdict does not run), or
whose verdict is not yes. On a pipeline with a `review_spent` gate (lean2) a lane whose reviews are
spent (`review.spent`, events.md) goes on to the verdict with findings still blocking, and a no
there says "the verdict is not yes; the lane's reviews are spent: open the PR and hand off ready,
which lists what is still open", and "or first fix what holds: one more fix is still rechecked" while a new commit would get a recheck. When the review was only carried to the commit, the `verdict` row has `not_judged` and the
why ends "nobody judged <commit>: this repeats the verdict on <the commit a session last read>" (#525), or "nobody judged <commit> but its required reviews: the rest repeats ..." after a review with `verdict_from`. A no whose review raised blocking findings that are all waived, refuted or fixed since, with none left blocking on the lane, is recorded yes there (but not with `no_stands`), its why naming each (events.md, `merge_verdict`). On a pipeline with the limit `send_backs` (v21) a last step follows a
yes: `cases` (events.md), written only when the plan named cases or the verdict named items a
user or production would meet (`would_meet`). It stops, with a why that names each and says to
print a line that is just `case <id>` in a smoke recorded with `--run` (no commit needed) and verify again, when a
`run` case has no such line or `would_meet` is not empty (on a lean pipeline, whose verdict is
copied from the review, only the first: its `would_meet` goes to the owner at once, #363), once per lane (`send_backs`); after
that it passes and lists what is still not shown in its row's `to_owner`. Before each step after `diff` it reads the commit the lane is on again,
and stops if the lane moved off the commit `diff` measured. Any other refusal (a lane that does
not exist is `not_found`) or error is the command's, with its exit code, as for `check run`.
The plan is not a step: the plan check runs before code. Like `usage report` it appends more than one event, each
step's in its own transactions, and none of its own but with `--hand-off`. It prints `{work_id, steps, stopped,
elapsed_ms, pr_rounds, unclosed_questions, words, hand_off}`, `hand_off` null but as below, `words` null once the lane has stored its words (`work words`), else what to
run (a lane with none is verified all the same), `pr_rounds` on a pipeline with `[limits] rechecks` and a lane that has
opened a PR `rounds since pr open <n> of <rechecks>` (`n` the distinct heads `pr open` pushed after
the one it opened the PR on, less those pushed `--ci-fix` or whose only change since the last push
is a merge of the base branch), followed from the cap on by `; at the cap: hand off ready with what
is open listed`, else null (#388):
`steps` is `{check, head, event_id, replayed, passed, elapsed_ms}` per step that wrote or replayed (`head`
the commit it ran on), plus `carried_from` and `carried_by` when the step's event carried
another commit's result (`carried_by` `patch_id` for a rebase that kept the patch; absent for
an amend that kept the tree), which say why no session ran, `to_owner` on a `cases` step, and
`unreliable` on a `tests` step whose failed tests passed on their second run, their names (#651). A
`tests` step skipped for `tests.carried` is still a row, `{check, head, carried_from, passed: true}`
with no event, `carried_from` the passing tests commit whose result it reused (#449). `stopped` is null when every step passed, else `{check, why}`: the
refusal's message, why the step did not pass, or `the lane moved from <sha> to <sha>`. A
`review` stop with findings still blocking adds `findings`, those the gate counts (`finding
list`'s with `check` `review` and `blocks`), oldest first, each `{event, key, severity, title,
body, path, line, found_by, why}` (`found_by` as `finding list` has it, `why` the why of the newest ruling on it, the verifier's or a recheck's, else the reason of
its newest move, else null: a lean review's own finding has only its body), at
most 20, and `more`, the count of the rest, when there are more, and `nits` (above, each
`{event, key, title, body, path, line}`), every comment or doc finding of the lane still without an outcome, when there are some.
A step's `elapsed_ms` is its event's own (events.md, `producer`) when it wrote one, plus that
event's `checkout_ms` when the step built the harness's checkout, and for a replay the
milliseconds this `verify` spent on it; the top-level `elapsed_ms` is the whole round's.

`pr open --work <id>` opens the lane's PR under the lane's run lock (a second run is
`conflict`). It refuses (`invalid_input`, nothing pushed, gh not called) a worktree without the
lane's branch, with any change or untracked file, or not at that branch's tip; a lane with no PR
whose `work update` the ledger would refuse (a dry run); a lane that moves while it runs; a
`check run diff` past the pipeline's `[limits] code_lines` (the number `code_lines_at_most`
reads; added code lines) unless the owner's size waiver covers it (`commit.size_waived`) or the
pipeline has no `code_lines_at_most` gate (v21 on, whose review asks what to cut instead), with an uncounted file (an asset is none) or missing a count (no limit, no refusal); a base that is no
`origin/` branch; and `check run tests` that did not pass. Diff and tests run as `check run`
runs them, so a pass on the same tree replays. A lane with no PR first asks `gh pr list --head
<branch>` for an open one a run opened and never recorded. Then `git push origin
<head>:refs/heads/<branch>`, and `gh` (found on `PATH`, run in the worktree, 120 s per call,
the body on stdin): `gh pr create --base <base> --head <branch> --title <t> --body-file -
[--draft]` (the title defaults to the item's), or for a held or listed PR a REST `PATCH` of
`repos/<owner/repo>/pulls/<n>` with the body and, when given, the title (`gh pr edit` spends GraphQL
points, so it runs only when the assignee is set, #656). The body is ledger facts and the lane's stored words (`work words`): their
goal, summary and `Decisions:`, the commit they were written at when it is not the head, and their `check_by_hand` first under `Check by
hand:`; with none stored, the newest handoff's goal or the title. Then the tracker key, for a GitHub lane (`source_id` `owner/repo#N`) `Closes
#N` when the PR is in the issue's repo, else (another repo, or no PR yet) `Closes
owner/repo#N`, the diff's code lines and files (and how many are assets, when any), the test commands that
passed on the head, the plan check's outcome, from the head's newest `cases` each `to_owner` item and then each
`owner:` finding a recheck ruled fixed (as `work handoff` words it) under `Check by
hand:` (nothing without one), the head's verdict as `Verdict: <decision>: <why>` when it is not
yes (its why alone when copied past the review, `after_review`), the head's smoke (the harness's result, a
session's claim and its evidence file count), the lane's tokens as `stats` totals them (fresh
input, cache write, cache read and output, `unknown` for a kind no CLI reported, and the session
count; `none recorded` with no usage), and, as open, the findings of every complete harness
review of the lane, whichever round raised them (#326), that still block, under `Blocking findings
still open:`, then those open, verified or disputed that do not block (on lean6 not the comment and doc findings, which the `Comments and docs` line counts as fixed or lists with the reason each was kept): severity, title, path and line, then the lane's outcome and reason (`finding
label`), or `no outcome given` for one with none, a verified or disputed one followed by its
status and newest reason in brackets when that move gave one. Each key shows once, its newest copy deciding (a lens raises the same
point again under the same key, so a settled newer copy settles it), and a verifier `same_as`
repeat is left out. A PR new to the lane is `pr.opened` with
`head_sha` the head, as `work update --pr` records it; a push to a PR the lane holds is
`lane.updated` with `head_sha` the head (#388), and `reason` `ci fix` with `--ci-fix` (the push
only fixes a red CI) or `base merge` when the head's only change since the last push is a merge of
the base branch, which `pr open` reads from the commits (#365). A gh failure is `internal`. It prints
`{work_id, pr, head, created, steps, pr_rounds, unclosed_questions}`, `steps` as `verify`'s without `elapsed_ms` and
`checkout_ms`, and `pr_rounds` and `unclosed_questions` as `verify`'s.

`verify --hand-off` (#645) takes a green lane to ready with no turn of its session. It is refused before any step when no timer
runs on this machine (`timer check`). Once every step passed it removes the `--smoke` script if git does not track it (its text
is in the claim's evidence), runs `pr open` (with `--title` and `--ci-fix`) and records on a `lane.updated` that the head waits
for CI (`ci_wait`, events.md). `hand_off` is then `{did: "waits for CI", pr, created}`, or `{did: "nothing", why}` when
the head already waits, or was handed off ready and the lane is still in `review` (moved out of it, the head waits again). A refusal is in `stopped`, its `check` `words` (none are stored) or `pr open` (a `blocked` lane hands off `active` first).
Each `queue run` looks once at each such lane, with one GitHub query per repo, and prints `ci`, `{work_id, pr, did, why}` each
(or `{error}`), `did` being:
- `handed off`: GitHub says that head merges with the base, and every check and workflow run on it passed (a cancelled run
  counts only by its checks) or the PR has had no check for 10 minutes
  (`next_action` then says so). It is `work handoff` as the lane's own session, through every gate, with the stored words.
- `woken`: a check or workflow run failed, the base conflicts, the PR was closed, the ready handoff was refused, or it is not done 60 minutes after
  the push. The wait's end is recorded, then the lane's agent is prompted once (`Chaperone (ci): ...`) with the reason and
  the last lines of the failed job's log. While herdr lists no agent of its name, or one that shows a dialog, it `waits`; a prompt that fails
  starts the wait again.
- `ended`: the lane's branch has moved on. Any handoff, a release, a cancel, a merge or the prompt that the base moved
  (`Chaperone (update)`) ends the wait too.
- `waits`: anything else, also when GitHub could not be read; `failed`: an error, tried again at the next run.

A repo's PR rules are the `[pr]` table of the base profile (read as `check run tests` reads it, never the
worktree): `title` (a template), `types`, `head`, `assignee` and `reviewers`, beside `flow`,
`create`, `address`, `merge` and `stack`, which are accepted and not read. Another key, a `title`
without exactly one `{text}`, with a second `{type}` or `{key}`, any other brace, or naming
`{type}` with no `types`, is `invalid_input`. A title fits the template when `{key}` is the
item's `source_key` exactly, `{type}` one of `types`, `{text}` non-empty with no space at either
end, and the rest literal. With `title` or `head` set, a lane with no `source_key` is refused;
with `title` set, a `--title` that does not fit is refused, and so is no `--title` while the lane
has no PR recorded (a type is never guessed), all right after the clean-worktree check, before
any gh call or push. A lane holding a PR and passing no `--title` reads it with `gh pr view <n>
--repo <owner/repo> --json title --jq .title` and is refused unless it fits, else it is kept.
The `head` lines, `{key}` filled, then a blank line, lead the body on every rewrite. When the
lane has no PR recorded, the create gains `--assignee <assignee>` and the edit of a listed PR
`--add-assignee`, when set; an edit of a PR the lane holds sets none. `pr open` never requests
`reviewers`: requesting a review notifies, so the ready handoff does (`work handoff`). Its
`git status` gets 120 s, the push's limit (a large repo under load passed 10 s). With none of
these keys, the gh calls and the body are as above.

`merge --work <id> [--head <sha>] [--rating clean|rework|bad]` is the owner's merge of the lane's PR (its `pr_ref`). It refuses (`invalid_input`, #532) an open PR while a `[[review.required]]` lens that applied when `diff` last measured the handoff head did not read that commit (or one with the same tree or patch), naming each and the commit it did read, or when no `diff` measured which apply. It reads an open PR's review threads last before it merges (one `gh api graphql` call for each 100) and refuses while one a person began is unresolved, on a pipeline with the tidy checks (lean6) while a review bot's on a doc or a comment is, and when they cannot be read, all of them included. `--despite-threads <why>`, refused for an orchestrator, merges over people's threads (never a bot's, nor ones that cannot be read) and keeps the reason as a `threads_waiver`. `--head` is the head the owner confirms, the full sha or a prefix of at least 7 hex characters; it defaults to the newest
handoff's commit. It refuses (`invalid_input`, no `gh pr merge`) a session or an agent that has
claimed or taken over the lane, a lane with no PR, a verdict that is not YES or not on the handoff
head, a `--head` that is not 7 to 40 hex characters (it says to give the full sha), a handoff head that `--head` is not a prefix of (both shas in full), a lane that is not ready (unless its merge is
recorded), and a PR that GitHub (`gh pr view`) has at another head, closed, or open though
recorded as merged. Then `gh pr merge <n> -R <owner/repo> --squash --delete-branch
--match-head-commit <head>` (found on `PATH`, run in the temp dir, 30 s per call, never `--admin`
or `--auto`), and `pr.merged` as `work merged` records it. On a repo with a merge queue
(`gh api graphql`'s `isMergeQueueEnabled` for the PR, asked before the merge; an answer other
than true or false is `internal`, with no merge) it runs no `gh pr merge`, which needs the repo to
allow auto-merge, but the GraphQL mutation `enqueuePullRequest` with `expectedHeadOid` the head (never
`jump`), or nothing when the PR is in the queue already (`isInMergeQueue`). GitHub's refusal, a head
that moved included, is `internal` in GitHub's words. A PR GitHub then still has open at that head is queued: it prints `merge_sha` null
and `done_by` `queued`, records nothing, tells no lane and rates nothing (`rating` null); `work
sweep-merged` or a later `merge` records the merge the queue makes. A PR GitHub has merged at that head is
only recorded, so a second run merges nothing. When the lane's lease is not live it then hands
off `done` itself. A gh failure, or a done handoff the ledger refuses after the merge is
recorded, is `internal`. When the lease is live it instead tells the lane's recorded agent to
hand off done, or, when that agent is gone (`work sweep-merged`'s rule), hands off `done` itself:
`herdr agent prompt <agent> <text>` (found on `PATH`, 30 s), the text naming the PR, the merge commit and the item's `source_key` (else
`work <id>`). Best effort: a prompt that fails is reported, never an error after the merge. It
prints `{work_id, pr, merge_sha, done_by, told, tell_error, rating, warnings}`: `warnings` has the merge page's Other open PRs and Deploy order rows that ask for a look, a failed read included, each a line that starts with the section's name, and is empty when the PR was merged already; `done_by` is `merge` (this run
handed off done), `already` (the lane was done) or `lane` (its lease is live and its agent not gone, so the lane hands
off done itself, and a run after the lease lapses finishes it); `told` is true when the prompt
reached the agent, and `tell_error` says why it did not (else null). `--rating` then rates the
lane as `work rate` does, and `rating` echoes it (else null). With `done_by` `merge` the output also carries `stopped` or `stop_error`, as `work handoff` to `done` does.

Risk tiers (#275): an orchestrator merges only up to the tier the base profile's `[risk]
orchestrator` names, `low` (the default) or `medium`; above it, high included, only a commit the owner
approved with `approve` (#551). `none` (#519) leaves
every tier to the owner: an orchestrator's merge, and what else is held to this limit, is refused with
`lane <id>: the repo's profile leaves every merge to the owner: only the owner merges it`. A binary
before it refuses such a profile. The tier and that
limit are the `risk` of the newest harness `diff` on the handoff head, as `check run diff` stored
them. `merge` runs that diff first for an orchestrator, under the lane's run lock (a `check run diff`
that refuses, its worktree gone say, refuses the merge, and so does a branch tip that is not the
handoff head), so a `[risk]` tightened on the base after the
lane was verified holds; the waivers read it as last measured. A head with none is medium with the limit `low`, so not measured never reads as low. Above
it, `lane <id> is <tier> risk (<why>): only the owner merges it, or approves <sha> for you, ...` with the `approve`
command is `invalid_input`, unless the owner approved that commit (below), just before the
merge call: a merge GitHub already made is still recorded, as `work merged` and `work
sweep-merged` record one at any tier. `--by orchestrator|owner` says who the caller acts as,
default `owner`, and `--agent orchestrator` is the orchestrator whatever `--by` says. It is read as
declared, as sessions are: a guard for honest agents, not proof of who is asking. `check waive`,
`check overturn` and `work ready` take the same `--by` and the same limit. A required lens
(`[[review.required]]`) holds at every tier.

An orchestrator's merge, at any tier it may merge, also needs CI: every check on the PR head
(`gh pr view --json headRefOid,statusCheckRollup`) and every workflow run of that head (`gh api
repos/<repo>/actions/runs?head_sha=<head>`, each run at its latest attempt) finished and passed, a
neutral or skipped one counting as passed, as on GitHub. The runs are read too because one that fails
to start, waits for approval or has jobs still behind `needs` has no check to show for it. Else it is
`invalid_input` naming each that is not, with its state: `<pr> has checks that have not passed: <name>
(<state>), workflow <name> (<state>): rerun it, or the owner merges, with` and the `chaperone merge --work <id>` command. A PR head with
no checks at all, a repo without CI or a push whose checks are not queued yet, is refused as its own
case: `<pr> has no checks on its head, ...: only the owner merges it, with` and that command. A gh call that fails, an answer
that is not about that head, or more than the 100 runs one call lists is `internal`, with no merge.
The owner's own merge reads no CI; one on their words in a chat (`--said`) reads it as an orchestrator's does.

`approve --work <id> [--head <sha>]` (#551) is the owner's yes to that merge: one `merge.approved` (events.md) with the
lane's PR and the full sha of the commit it handed off, printed as `check record` prints its event. The repo's orchestrator then merges
exactly that commit at any tier, and every other refusal stays: a verdict that is not yes, CI, a thread, a moved head.
A commit handed off later needs its own. It is `invalid_input` with a `--head` that is not the handoff's, on a lane with no
PR or handoff commit, on a merged PR, and where `[risk] orchestrator` is `none`, which an approval does not open.
Without `--said` it is refused with `DAISY_AGENT`, `DAISY_SESSION`, `CHAPERONE_WORK` or `CHAPERONE_ORCHESTRATOR` set, and with no
terminal on its input (a machine asked over ssh goes by the check where it was typed).

**The owner's yes in chat (`--said "<words>"`, #577, #631, [ADR 0577](decisions/0577-the-owners-yes-in-chat.md)).** Every command that is refused in an agent's
session as the owner's takes the owner's words as they typed them in that session: `approve`, `merge`, `answer`, `check waive|overturn`,
`finding waive|accept|answer|dispute|overturn`, `work ready|rate|merged|go-on`, `queue level|direct|limit`, `queue add --direct|--approve` and
`queue pause|resume --orchestrator`. One table in the CLI (`OWNERS`, `said.rs`) gives a command the flag and keeps it from an agent without words, unless its own rules let one run it (`open_to_agents`). Found and
accepted, the command runs as `owner`, session `cli`, with every other check as it is, and each event it writes has them as `said` (events.md). Else it is
`invalid_input`, says why, and nothing is written.
- They are looked up, as whole words, in the transcript of `CLAUDE_CODE_SESSION_ID` (under `CLAUDE_CONFIG_DIR`, else `~/.claude`), in the newest message a
  person typed that has them (a later prompt of chaperone's with the same words does not hide it). A tool's result, a pasted block, a prompt that starts as chaperone's or an orchestrator's do, and one that follows
  a `herdr` call that sends text within 3 s (`herdr-server.log` beside `HERDR_SOCKET_PATH`, which does not name the pane) is not the owner's. With no transcript,
  or no log that reaches back to the message, chaperone cannot tell and refuses; outside herdr, only a session chaperone started needs the log.
- What the message means is the agent's to read: chaperone does not judge the wording.
- The message is newer than what it approves: the first handoff of the merge's commit, the question, the lane of a waiver and the last waiver of the same check on it (at any limit), the queued item
  of `queue direct`, the last pause or resume of the orchestrator, the check that raised a finding and the last move of it, the last overturn of what `check waive` waives, the waiver of
  `check overturn`, the commit of `work ready` and the last override, the merge of `work rate` and the last rating, the lane of `work merged`, the stop of
  `work go-on`, the last change of that `queue limit`. `queue level` and `queue add` approve nothing that was there before, so any message of the session may do. One typed while the
  agent worked has the time it was typed; when the transcript leaves that unsure, it is refused.
- One message may approve several things. The same `approve` or `answer` again replays, as without `--said`.
- An answer to a `question.one_way` takes a second message, typed after the agent wrote again.
- With `--machine`, or an id on another machine, it is refused: that machine cannot read this chat. Run it in a session there.
- The gates stay. `merge` with words reads the PR's CI, as an orchestrator's does: a red check, a missing verdict or a moved head still refuses.
  `merge --despite-threads` also needs words typed after each unresolved thread of a person was opened.
- On a finding, words count as the owner's from any session: they accept or dispute one, and countersign a waiver.

Without `--said`, in a session with `CHAPERONE_WORK` or `CHAPERONE_ORCHESTRATOR` set and to agent `orchestrator`, `work go-on` and those `queue` commands but
`queue limit` are refused, also for another machine; so is `finding waive --by owner` in such a session, and `answer --by owner` to agent `orchestrator`.
The others go on without words where their own rules let an agent run them (`queue limit` and `finding answer` always do), and a refusal about
who asks says in such a session how to pass the words.

In a session with `CHAPERONE_ORCHESTRATOR` set, `merge` is the orchestrator's whatever `--agent`, `--session` or `--by`
say, and with `CHAPERONE_WORK` set it is refused, on every lane (#551), without `--said`. In a session with neither, such as one the owner
opened, `merge` goes by the names it is given, as above. All of this guards honest agents: a process that unsets those
variables or makes itself a terminal is not stopped.

`work rate <id> clean|rework|bad [--note <line>]` (#369) is the owner's rating of a merged lane:
one `attention.recorded` with `type: rated` (events.md "Attention"), printed as `attention
record` prints its record. Refused (`invalid_input`): a session or an agent that has claimed or
taken over the lane, a lane with no `pr.merged`, a note that is not one line of at most 500
characters. Each rating appends; the newest stands.

`install` writes the Claude Code plugin embedded in the binary (every file git tracks under the
repo's `plugin/`, listed by `build.rs`, executable ones mode 0755) as a one-plugin marketplace named `chaperone` in
`<data dir>/chaperone/marketplace/`: `.claude-plugin/marketplace.json` and the plugin under
`chaperone/`, whose `plugin.json` gets the version `<binary version>+<7-char sha>`. It writes
a fresh tree beside the directory and renames it into place, so a file the binary no longer
embeds goes and a session never reads a half-written plugin. Then `claude plugin
marketplace add <dir>` and `claude plugin install chaperone@chaperone --scope user` (`claude`
found on `PATH`, 120 s per call); a non-zero exit is `internal`. Both pass when already done,
and Claude Code loads a plugin from a local marketplace in place, so a second run is the
update. `uninstall` runs `claude plugin uninstall chaperone@chaperone --scope user` and
`claude plugin marketplace remove chaperone`, whose exit is reported and never an error (they
exit 1 when nothing is installed), then deletes the directory. Neither reads the ledger or
Claude Code's settings. They print `{dir, plugin, version, ran}` (`uninstall` without
`version`), `ran` one `{args, exit, output}` per call, `output` its stderr or else its stdout.

`hook <event>` is the plugin's Claude Code hook (`plugin/hooks/hooks.json`, run through
`chaperone-hook.sh`, which is silent without `$CHAPERONE_WORK` or `$CHAPERONE_ORCHESTRATOR`, without `chaperone` on `PATH` and
when the binary fails, so it is what keeps a hook silent). With `$CHAPERONE_ORCHESTRATOR` (a repo; the
session `orchestrate` started) only five events do anything: `tool-batch` (Room, above), `pre-bash` denies `gh pr merge`, `prompt` records when the owner typed, and `stop` and `stop-failure`, when
the transcript's newest answer (not Claude Code's own `<synthetic>` messages, as after an API error) leaves more than `max_context` tokens in context, may ask for a summary or end the session's lease ("Handing its chat over", above), then, unless it asked, start `wake-orchestrator` (above, "Waking by itself"). Else the lane is the open lane the hook's
agent and session hold that they claimed last, else `$CHAPERONE_WORK` (the item the session
started on, #387); when `$CHAPERONE_WORK` is not a number, or the lane is unknown, done, cancelled or on a pipeline before schema 2 (v20),
it prints nothing (but `stop` on a done lane, below, and the `continue: false` of `tool-batch` and `prompt` on a full login, whatever the lane's state) and exits 0, as on most errors. It prints the hook's own JSON, not an envelope,
and opens the ledger read-only for every event but `stop-failure` and `prompt` (and `stop`'s usage write, an answer's `read`, below, and the `session.held` of any that stops a session on a full login, Room above). `session-start` prints `additionalContext`: the lane's id, title,
status, pipeline, branch, head, PR, the ready gates not passing yet (as the lane page reads them)
and the lane's commands, then each answer (`chaperone answer`) the lane (unless this session lost it to another's claim), or another open lane this agent and session hold, has not read. `stop` blocks with those too, `stop_hook_active` or not. Each is first marked `read` (events.md, Attention), so it is handed over once; one that cannot be marked (a busy ledger, `DAISY_CLI_READONLY=1`) waits for the next hook. `pre-bash` splits a Bash `tool_input.command` at `&&`, `||`, `;`, `|`, newlines,
`$(`, parentheses and backticks, drops each part's leading `VAR=value` words, and denies a part
that starts `gh pr merge` or `chaperone work ready` with `--yes` and no `--said` later in it, naming the command to
run instead. To a part that starts `chaperone verify` on a lane with no stored words (`work words`) it adds `additionalContext`, the
command that stores them, and denies nothing. A lane may open or edit its PR with gh when `pr open` will not; it records the PR in its ready handoff's
`pull_request`. `stop` also blocks once (never with `stop_hook_active`) when the newest handoff is ready and
the branch tip, read as a ready handoff reads it, is not its commit. It blocks once too (#547) when the newest handoff is not ready and the lane needs someone (its `next_action` starts with `needs you`, or that handoff is `blocked` with neither a blocker nor a `next_action`) while no question of the lane is open or was answered after the lane's `updated_at`, and names the `ask` command to run. On a done lane it blocks once, naming the first `queued` item on the lane's spec and lane key by `lane_pos` (none for a lane with no lane key), and tells the agent to branch fresh off the base and invoke `chaperone:lane` for it (#393: spawn prompts a lane with several keys for its first only). After printing its answer, `stop` records the lane session's tokens, every turn, so the lane never has to: `usage report --work <lane>`'s write, on its own writable open, reading only the folder of the hook's `transcript_path` (that session's project folder, its sessions matched by first `cwd` as always, and their subagents), since reading every transcript under `~/.claude` can pass the hook's timeout. It waits at most 5 s for it (a busy ledger is left, with whole events written, and the next turn adds the rest). Without a `transcript_path` it records nothing, any error is ignored, and with `DAISY_CLI_READONLY=1` it skips this write and stays a read. `stop-failure` records
`attention.recorded` type `stopped`, by `orchestrator`, its note the hook's `error`, as
`$DAISY_AGENT` and `$DAISY_SESSION`; a repeat with no other event on the lane since (a prompt or an
answer counts) replays. After a `server_error` (Claude Code's kind for a 5xx, a 529 overloaded and
a network failure such as ENOTFOUND or ECONNRESET) or `overloaded`, on a lane this agent and
session hold on an active lease, it resumes the lane (#415; any other stop wakes the repo's orchestrator, #547), at most twice per streak: the
`nudged` attentions, less the prompts of a quiet lane (#612), since the lane's newest fact event (a gate's, as the derived attention key
reads it, less a `lane.updated` that sets or lifts an `api: ` blocker) are the streak, and a fact starts a new one. It never waits: it starts `chaperone hook
resume` detached (its own process group, stdin, stdout and stderr null) with the streak in
`$CHAPERONE_RESUME`, which sleeps 60 s for the first resume and 180 s for the second
(`$CHAPERONE_RESUME_WAIT` seconds for both, for tests and smokes), then does nothing unless the
lane is still held on an active lease with the same streak. Else it records `attention.recorded`
type `nudged`, by `orchestrator`, note `auto-resume <n>/2 after <error>`, keyed by the fact and
`n` (a replay prompts nothing), then runs `herdr agent prompt <agent> "Chaperone (auto-resume
<n>/2): your turn ended on <error>. Carry on where you left off."`, as `merge` prompts a lane.
A `rate_limit` stop with a `session_id` in the hook's input, on a lane this agent and session
hold, first writes `lane.updated` with `changed.cli_session_id` when the id is new, so the lane
keeps the session to resume on another account (#456). A `rate_limit` stop of a full login is also held, and `queue run` prompts that session once there is room (Room, above). Every other kind (another `rate_limit`, `authentication_failed`, `billing_error`, `invalid_request`,
`unknown`, ...) is never resumed. `resume` is hidden from `--help`. `prompt` (Claude Code's `UserPromptSubmit`) records a prompt typed
into the lane, by herdr or by hand, as `attention.recorded` type `prompted`, its note the
prompt's first line, control characters (a pasted tab) as spaces, cut to 500 characters, its `body` the whole prompt the same way, cut at a word to 4000, by `orchestrator` when the prompt starts with
`Orchestrator` (the orchestrate skill's prefix; a best guess), else `owner`. It skips a prompt
that is a slash command (a first word starting with `/` and holding no other `/`: the spawner's
`/chaperone:lane`, not a pasted path) or starts with `Owner (` or `Owner check (` (an owner's
answer or send-back, which records its own attention, and `merge`'s notice) or `<task-notification>` (Claude Code's notice that a background task ended) or `Chaperone (` (the
auto-resume or the prompt of a quiet lane, recorded as `nudged`, or an answer, which it marks `read`). Any prompt, a skipped one too, first lifts the blocker of a lane this agent and session hold when it starts with `api: ` (the
dotfiles' `lane-failure.py` sets it when a turn ends on an API error), as one `lane.updated`: `blocker` null and, on a `blocked`
lane, `status` `active` and `next_action` the newest handoff's (null with none). Every other blocker stays (#504). On a lane still `claimed` any but `/mcp` also moves the heartbeat, which tells `queue run` that the agent started (#525). The attention is a raw count of prompts: an orchestrator prompt the orchestrate skill also records
(`nudged`, `sent_back`, `answered`, `revived`) is counted under both types, by design. Each prompt is its own record (keyed by the lane and the time it was written), so the same text typed twice counts twice.
Both are writes, so `DAISY_CLI_READONLY=1` refuses them as any other.

`reviews record` reads `daisy-cli reviews get <job>`. The CLI's only other calls into
daisy are `issues`' and the terminal UI's `daisy-cli linear list` (#510), and `daisy-cli linear get`, by which `queue add` and
the UI's send read a tracker issue's title and text (#610). With `--none <why>` (#349) it calls nothing: it appends one `check.finished` `pr_review`
`skipped` with no job and `reason` the why (one line, as `--reason`), on the head of the lane's
worktree, keyed `review:<work>:none:<head>`, so a second record on that head replays the first. It changes no `daisy_review.state`. The reviewer's tokens are daisy's:
no lane count (`usage`, `stats`, the PR body's Tokens) includes them. A job that is not done (`data.done` false, status `queued` or `running`) appends
`check.requested`. A done job with status `reviewed` or `posted` appends `check.finished`
`ran` with `producer {kind: daisy_worker, job}`. A done job with status `failed` or
`cancelled` appends `check.finished` `skipped` with `reason` that status. It projects
`daisy_review.state` as `failed`, which `daisy_review_settled` rejects (a review that
never ran is a blocker, not a skip, R10), and adds no local round. M1's `handoff` does
not read `daisy_review_settled` (only the three stamps below), so this fact matters from
the first pipeline that requires it. `reviews get --wait` does not
block on a job that is only requested, so lanes keep `daisy-cli reviews get --wait` for
waiting. `reviews get` and `jobs get`
answer from what was recorded, in daisy's shape (the job's `check.finished`, else its
`check.requested`). Their keys are daisy's. Daisy's free text (`summary`, `impact`,
`intent_note`, `verdict_reason`, `error`, `report_path`, `worktree_path`) is not stored and
reads as null, and so does what only daisy knows in `jobs get` (cost, tokens, `job_dir`,
`round`). In `jobs get`, `work_id` is the lane the job is recorded on, `started_at` is when
Chaperone first recorded the job, and `finished_at` is when it recorded the finish (null
before), not daisy's times.
Findings come from the stored payload, and each one's `outcome` is its row's status, null
while `open`. `reviews record` prints the `reviews get` answer.

`reviews record` refuses (`invalid_input`, nothing written): a view whose `job_id` is not
`--job`, a view with no `done` or `status`, a done job with a status other than
`reviewed`, `posted`, `failed` or `cancelled`, a job recorded on another lane, a job whose repo, branch or PR is not the lane's (below), a finding with
no id, severity or title, and findings whose ids repeat.
A job's repo, branch or PR is not the lane's when its `repo` is not the lane's `repo_slug`, a local job's
`branch` is not the lane's `branch`, or a PR job's `pr_ref` is not the lane's `pr_ref`. Each is
checked only where the lane has it; `repo` and `pr_ref` ignore case. Daisy
is found at `/Applications/daisy.app/Contents/MacOS/daisy-cli`
([R15](research/r15-migration.md)), or at `CHAPERONE_DAISY_CLI`, and given 30 s. Its exit
5 (`runtime_unavailable`) and its `not_found` pass through. Any other failure, a timeout or output that is not daisy's envelope
is `internal`, with what daisy said in `details`, so daisy's exit codes never take
Chaperone's meanings.
`CHAPERONE_DAISY_CLI` is trusted like `--session` (an honor system until adapters): whoever
runs `reviews record` can point it at any program.

## `review eval`

`review eval` scores the reviewer on a checked-in set of past changes (`evals/review.toml`,
or `--set`): each `[[entry]]` names `repo`, `base` (scored from `git merge-base base head`, which the
row names as `merge_base` when it is not `base`), `head`, `goal`, optionally `body` (the
issue's text, shown after the goal fenced as the owner's words, as a lane's issue is) and,
when it has bugs the review must find, `bug = {paths, words, what}` or a list of them, and
optionally `known`, a list of the same shape for real leftovers a review may find, and
`noise`, a list of the same shape for findings a lane judged wrong or not mattering (an older
binary refuses a set that has `known`, `noise`, `body` or a `bug` list). For each entry the
lenses of the pipeline `--pipeline` names (default: the one a claim stamps, `pipeline current`;
an id this binary lacks, or one that cannot review, is refused), and the `[[review.required]]` lenses the clone's base profile requires of the change, run in a fresh checkout of `head` fetched from
`<--repos>/<repo name>` (`--repos` relative to the caller's directory; `checkouts/eval-<pid>-<name>` beside the ledger, removed after),
with the entry's goal (and `body`) for every lens, no smoke, plan or earlier findings, and lenses
skipped for size as a lane's are; then the verifier on what they found. On lean1 the one
session reviews with no verifier, so every finding of a blocking severity stands. A finding stands
when its severity blocks and the verifier did not rule it `refuted` or `unproven`. A
standing finding one of the entry's `known` matches (as `bug` matches) is listed under
`known` with that one's `what` and not scored. The rest decide the run: `hit` (a standing
finding on one of a bug's `paths` whose title or body has one of its `words`, any case, for
any of the entry's bugs), `miss`,
`false_alarm` (a clean entry with a standing finding), `convention` (a clean entry whose
standing findings are all the `design_tests` lens's), `clean`, `skipped` (no clone, a
commit the clone lacks, or no merge base) or `error` (a session did not run; an agent binary
missing at its spawn is tried once more after 2 s, as for every harness session). Each entry is reviewed `--runs`
times (default 1) in one checkout. `data` is `{pipeline: {id, hash}, runs, entries: [{name,
run, outcome, why?, merge_base?, findings, known, bug, found, noise, standing, fallbacks, tokens}], per_entry: {name: {outcome: k}},
totals, tokens, score, mean, unused_known}`: a row per entry per run (`run` from 1, `bug` the `what` of each of the
entry's bugs, `[]` for a clean one, `found` how many of them a finding matched, `noise` how many
of the rest of the standing findings a `noise` matches, `standing` every standing finding, `fallbacks` the sessions another engine answered, a lane review's
`fallback_from`, `tokens` what that run's sessions used: `uncached_input`, `cache_write`,
`cache_read` and `output` summed over its lens, fallback and verifier sessions, null when none
reported it (Codex reports no `cache_write`), and `sessions`; a `skipped` row has none),
top-level `tokens` the same summed over every row, `per_entry` each entry's outcomes as k of `runs` and its `fallbacks` when
any, `totals` over every row with `fallbacks` summed, and
`bugs`, `found`, `noise` and `standing` summed over the rows reviewed (not `skipped` or
`error`), `score`
hit plus clean over the rows scored (`convention`, `skipped` and `error` are not), and
`mean` the score of one run, (hit + clean) / rows scored x entries not skipped, to two
decimals; `unused_known` lists `{name, what}` for each `known` that matched in no run of an
entry with a run that was reviewed (not `error`), so a matcher worded out of date shows. It never opens the ledger; prompts and
answers go to the evidence store beside it. `--only` with no such entry is refused
(`invalid_input`), as is a set that does not parse, a `bug`, `known` or `noise` with no `paths` or no `words`, two entries with one name or two `known` of an entry
with one `what`, or a CLI the pipeline uses that cannot
start.

## `review pr`

`review pr <owner/repo#N>` (#488) runs the review of the pipeline a claim stamps (`pipeline
current`) on a pull request's head, with no lane. It runs in a clone of the repo: the current
directory's `origin` remote must end in `owner/repo` (any case), else it is refused
(`invalid_input`). One `gh api graphql` call reads the pull request. The change is the diff from the
merge base of its head with its base: on a merged one the first parent of its merge commit, else
its base branch's tip. Both commits are fetched into the clone by sha, and the clone's default branch is
checked against GitHub and fetched when behind, as for a lane, since the profile and `REVIEW.md`
are read from it. A pull request that changes nothing its base lacks is refused.

Each session gets what a lane's review session does (the same prompt, tools, limits and read-only
checkout, `checkouts/pr-<pid>` beside the ledger, removed after; the repo's test bar, review notes,
required lenses, assets and size cap), but no plan, cases, smoke or earlier findings: it is told no
lane made the change, so that they are missing is no finding. What the change is for is the text
of the issues the pull request closes (at most 10), fenced as the owner's words, then its own title
and body, fenced as its author's claims. `--reviewer codex` runs every session on Codex, on its default
model, instead of the pipeline's runner.

It prints text: the decision and why, each finding whole, what was proven and not, and the
tokens. `--json` prints `data` as `{pr, title, base, head, pipeline: {id, hash}, decision, why,
proven, not_proven, would_meet, findings: [{finding_key, lens, severity, kind, title, body, path,
line, raised_as?}], diff_cut, sessions: [{lens, cli, model, version, prompt_ref, answer_ref,
elapsed_ms, tokens}], tokens}`, nothing cut (a lane's review keeps 600 characters of a body),
`tokens` as `review eval`'s. It posts nothing and creates no lane: all it writes is one `usage.reported`
per session (events.md, Usage) and each prompt and answer in the evidence store. A session that
did not run is an error (`internal`) that names it, after that usage is written, never a review
with no findings.

## Commands and transitions

Each command is one transaction that appends one event (events.md, write rules).

| Command | Transition | Event |
| --- | --- | --- |
| `work handoff` with `ready: true`, or with status `done` | `handoff` (gated) | `phase.entered`, or `gate.denied` |
| `work update --status done` | `handoff` (gated) | `phase.entered`, or `gate.denied` |
| `work handoff`, any other (a `needs you` or progress handoff) | ungated | `lane.handed_off` |
| `work update --status queued` from `done` or `cancelled` | ungated | `lane.reopened` |
| `work update --status cancelled`, `work cancel` | ungated | `lane.cancelled` |
| `work update`, any other change | ungated | `lane.updated`, or `pr.opened` when the PR goes from null to set |
| `work claim`, `release`, `ready` | ungated | the matching `lane.*` kind |
| `finding dispute`, `finding waive`, `finding accept`, `finding answer`, `finding label`, `finding overturn` | ungated | `finding.updated` |
| `work heartbeat` | none | none |
| `migrate` | none | none (schema only) |

A gated command on a lane with no stamp (never claimed) is denied with gate `stamp_ok` and fact path `lane.pipeline_hash`. It is never ungated and never falls back to the latest pipeline. A gated command whose route has no matching transition is denied the same way, never passed.

`handoff` is the M1 gated transition. Its requires list is per route in
`pipelines/v19.toml` (#105). A handoff with `ready: true` on
`code_pr` or `direct` needs a `plan_check`, a `quality_gate`, a `merge_verdict` with
decision `yes` on the handed-off sha, and from v19: on a `code` lane a `smoke` and a
`kept_tests` check recorded (ran, or skipped with an allowed reason; denied as
`smoke_ok`, `kept_tests_ok`), and at most 3 review rounds, `local_review`s that ran plus
`review_round`s (denied as `rounds_at_most`). These v19 gates are on ready only: the
done handoff below is unchanged, so they do not bind a lane that goes to done, nor a
`no_pr` code lane, which has no ready row. No gate reads CI. The handed-off sha is
`handoff.commit`, or for `update --status done` the commit of the lane's latest
handoff. The two shas match when the shorter, at least 7 hex characters, is a prefix of
the longer, whichever side it is on. A
handoff to `done` or `update --status done`, on every route, needs the plan check and
quality gate (a lane that changes no code may skip them with an allowed reason), and on
a `code` lane the same YES verdict on the handed-off sha; a `docs`, `measure` or
`investigation` lane needs no verdict and no `commit`. A `code` lane without that verdict
is denied as `done_verdict`. A handoff with `ready: true` on `investigation` or `no_pr` is always
denied: an investigation hands off `needs you`, never ready (R7). `phase.entered.to` is `done` for a handoff to `done`
or `update --status done`, else `ready`, and `phase.entered.status` is the status the
command asked for, not R7's mapping from `to`. Ready comes from a
handoff's `ready` (or the owner's `work ready` override), so a handoff cannot mark a lane
ready without passing this gate. There is no `next_action` fallback for ready (events.md,
folded rows). A `needs you` handoff is not gated, so it always reaches the owner. A
missing fact fails closed. The route comes from `work create`'s `--kind` and `--pr-flow`
(events.md, lane facts). The
denial exits 1 with `gate_denied`, names the failing gate id on stderr, and leaves the
lane where it was.

**Pipeline v20** (`pipelines/v20.toml`, for lanes already stamped with it) gates the same two `handoff` rows on harness facts only (events.md,
facts for pipeline v20), each about the handed-off commit. It has no other transition:
the write runs only `handoff`, so v19's other 20 rows could never run. The ready row's
gates, in the order a denial names the first that fails:

| Gate | Holds when | Facts a denial lists |
| --- | --- | --- |
| `stamp_ok` | the lane is stamped `v20` | `pipeline.id` |
| `no_uncounted_files` | a harness `diff` on the commit has no file git counts no lines of, but assets (`asset_files`) | `commit.uncounted_files` |
| `code_lines_at_most` | to v20 only: that diff adds at most 400 code lines (removed lines and test lines, `[size] tests`, not counted), or at most the owner's `check waive size --lines` for the lane | `commit.code_lines`, `commit.size_waived` |
| `tests_passed` | to v20 only: the newest harness `tests` on the commit passed. v21 leaves the repo's tests to its CI, so `verify` and `pr open` run none | `tests.passed` |
| `review_complete` | a complete harness review covers the commit (one carried to it from a commit with the same tree or `patch_id` counts) | `review.complete` |
| `no_blocking_findings` | no complete harness review on the lane, of any tree, has a finding open, verified or disputed of severity `blocker`, `risk` or another blocking one; refuted, waived, fixed and answered findings, incomplete and session reviews' and the plan check's never count | `findings.open_blocking` |
| `plan_or_no_code` | the diff changes no code, or the plan check ran (`check run plan`, before code) or the owner waived it (`check waive plan`) | `commit.changes_code`, `plan_check.outcome`, `plan_check.reason` |
| `smoke_or_no_code` | the diff changes no code, or the newest harness smoke on the commit passed, or the harness ran none there and a session's smoke claim on it ran with evidence (and, when it carries a `run`, exited 0) | `commit.changes_code`, `smoke.passed`, `smoke.claimed` |
| `verdict_is_yes` | the newest harness verdict says `yes` | `verdict.decision` |
| `verdict_on_head` | that verdict is on the commit (a carried verdict is on the amend it was carried to) | `verdict.sha`, `commit.sha` |

The done row (every route) needs `stamp_ok`, `plan_or_no_code` and `done_verdict`: the
diff changes no code, or a harness `yes` on the commit (`commit.changes_code`,
`verdict.decision`, `verdict.sha`, `commit.sha`). Whether a lane changes code is the
harness diff's word, not its declared kind, so every v20 lane needs a harness `diff` on
the commit to be ready or done, and a docs lane whose diff touches code climbs the full
row. Ready is derived on the board as for v19: a later fact that breaks a gate (a newer
`no` verdict, a newer failing run) takes ready back with no write.

`usage report` is new (#59). It reads the transcripts that started in the lane's
`worktree_path` and appends one `usage.reported` per provider message the lane does not
have (events.md, Usage). `/ship` is to run it after each handoff once lanes run on Chaperone, and anyone may run it on demand.
It skips the holder rule, as `check record` does. `--claude-dir` defaults to
`$CLAUDE_CONFIG_DIR`, else `~/.claude` when it exists. `--codex-dir` defaults to `$CODEX_HOME`,
else `~/.codex` when it exists. A folder from a flag or a variable is used as given. It
refuses (`invalid_input`, nothing written) a lane with no `worktree_path` or one that is not an
absolute folder below `/` (which would match every transcript or none), a folder that does
not exist, and a run with no folder at all. Entries in `projects` that are not folders are
skipped. A file or folder it cannot read is `internal`, naming the path, and the report
writes nothing. It prints `{work_id, written, existing, pending, sessions}`.
`sessions` lists each matched transcript as `{cli, session_id, agent_id, messages, pending,
unknown}`, with ids and counts only.

`usage record` is new (#457). It records one run of another CLI (only `agy`) from its JSON
result file, as events.md "Recorded runs" says, and prints `{work_id, written}`: `written`
is false when that conversation was already recorded, which writes nothing. An unreadable or
non-JSON file, or a result it refuses, is `invalid_input`; an unknown work id `not_found`.

`usage get` prints `{work_id, known, totals, sources}`. `totals` is keyed by `source`
(`parent`, `subagent`, `harness` for the sessions `check run review` starts, and `side` for
`usage record` runs), and `sources` has one row per transcript, harness session or recorded
run (`source`, `cli`, `session_id`, `agent_id`,
`agent_type`, `description`, `models`). Both carry `messages`, `peak_input_total` and the
sums of `uncached_input` (fresh input: `input_total` less `cache_read` where the input includes
the cache, as Codex's does, so a Codex event recorded before #217 counts right), `cache_read`,
`cache_write`, `output`, `reasoning`, `input_total` and `output_total`. No dollar figure: an old
event's `cost_usd` is not read. A sum skips the messages where that field is null, and is
null when every message has it null. `known` is false when the lane has no usage event.

Where these numbers differ from `lane-stats`:

- `lane-stats`' `context_tokens` is the sum of `input_total`, but it counts a missing key as 0.
  Here a message with a missing key has a null `input_total`, which the sum skips.
- A message still streaming at the end of a transcript is counted by `lane-stats` and is
  pending here until it stops or the transcript has been idle for 10 minutes.
- `lane-stats` counts a message id once per transcript. Here it counts once per lane, so a
  resumed or forked session that copies earlier messages adds them once, and a lane total
  can be lower than `lane-stats`. Which transcript row a copied message lands on follows
  the scan order.
- `lane-stats` splits a session evenly between stack lanes that share a worktree. Here each
  message goes to the lane claimed at its time (events.md, Usage).
- `lane-stats` also matches old daisy items by branch name when they have no worktree path.
  Here a lane without `worktree_path` is refused.
- `lane-stats` reads Claude only. Codex rollouts are counted here, with Codex subagents
  under `subagent`.

## What lane-stats reads

These fields keep their daisy names and meaning:

- `work events`: `action` and `at` per item. `action` is daisy's word (`create`, `claim`,
  `renew`, `takeover`, `update`, `reopen`, `cancel`, `release`, `handoff`,
  `ready_override`), mapped from the event kind (`pr.opened` is `update`, `phase.entered`
  is the command's). `gate.denied`, `check.*`, `finding.updated`, `usage.reported`, `pr.merged` and `attention.recorded` are not lane actions
  and do not appear in `work events`.
- `work handoffs`: `created_at` and `handoff.next_action`.

## Not in M1

- `reviews stats`: deferred to a follow-up before the skill switch.
- `reviews local`, `reviews pr`, `reviews run`, `reviews wait`: lanes keep calling
  `daisy-cli` for these. The worker stays in daisy.
- `jobs list`, `jobs events`, `capabilities`, `doctor`, `schema`.
- Daisy's personal hub (`issues`, `notes`, `inbox`, `settings`, `chat`, the mirrors,
  `memory`, `context`, `search`): never.
- No id floor, no router, no `linear_outbox`. Ids are plain integers. `source` and
  `--repo` are stored as given, and `linear_state` is always `null`.
