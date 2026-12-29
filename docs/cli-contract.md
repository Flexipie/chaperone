# CLI contract

What a caller of the `chaperone` binary relies on and its `--help` does not say. Here is what every command
shares; what is one command's own is in [cli-contract/](cli-contract), one file per command group (#717). What a
command does, takes and refuses is in its `--help`, and why is a comment beside the code. The size is capped by a
test (#633). The events each command writes are in [events.md](events.md).

Flags follow the binary's `0.y.z` and payloads the contract number, 0 for now ([CONTRIBUTING.md](../CONTRIBUTING.md)
"Versions"). The argv, the envelope and the exit codes are those of `daisy-cli` 0.2.0
([ADR 0003](decisions/0003-chaperone-replaces-daisy.md)).

## Global flags and actor

| Flag or env | Rule |
| --- | --- |
| `--db <PATH>` | The ledger file. Default: `chaperone/ledger.db` in the user data dir. |
| `--format json\|jsonl` | `json` (default) is one object. `jsonl` is one item per line, then a trailer. |
| `--agent`, `DAISY_AGENT` | `[a-z0-9._-]{1,40}`. Required by every write. |
| `--session`, `DAISY_SESSION` | `[A-Za-z0-9._:-]{1,120}`. Required by every write. |
| `CHAPERONE_WORK`, `CHAPERONE_ORCHESTRATOR` | Set in a lane's and an orchestrator's session, which are never the owner by default (Who may run what, below). |
| `CHAPERONE_LOCAL=1` | Reads no other machine. Set for the chaperone that is run over ssh. |
| `SSH_CONNECTION` | With it set, a command that acts as the owner by default is refused with no name and no terminal (Who may run what, below). |
| `DAISY_CLI_READONLY=1` | Refuses every command that is not a read, `--dry-run` included (`read_only`). |
| `--dry-run` | On the writes marked with it. Validates and prints what would be written. Writes nothing. |

- Every write takes `--agent` and `--session` but those marked "No actor", which have neither flag. On `queue add` the first
  is `--actor-agent`.

## Envelope

- **Success:** one `{ok: true, data, meta}` on stdout.
- **Failure:** one `{ok: false, error: {code, message, retryable, details}, meta}` on stderr.
- **`meta`:** `{cli_version, schema_version, source_freshness}`. `schema_version` is the ledger's `PRAGMA user_version`.
  `source_freshness` is null but on the commands marked with it, `inbox`, `queue list`, `decision list` and `stats --daily`
  only when they read another machine.
- Text output (`lane`, `report` and the like without `--format` or `--json`) and `--help` are for people and are not part
  of the contract. Nor is the terminal UI that `chaperone` opens with no command.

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
| `drift` | 1 | `findings` | `doctor` only: each finding as `{file, line, kind, message}`. `line` is null, and `file` too for a login. |

## Lists

`{items, next_cursor, has_more}`. `--limit` is 1 to 500, default 50. `--cursor` takes the opaque `next_cursor` of the same
command. In `jsonl` the trailer is the only line with an `ok` key, and carries `meta.page`.

A lane's start and tokens, null when unknown, in `lanes` and `lane`:

- `started_at` is its first claim, which a takeover, a renewal or a reopen does not move. `lane` also has
  `taken_over_at` and `reopened_at`, the newest of each.
- `lanes` has `new_tokens` (fresh input, cache writes and output; `tokens` is the same number under its older name),
  `cache_read_tokens` (input read from cache) and `total_tokens` (both). Chaperone's own review
  sessions are in all of them, the extra reviewers (`CHAPERONE_EXTRA_REVIEWERS`) in none. They are null for a done or
  cancelled lane.

## Statuses

`queued`, `claimed`, `active`, `blocked`, `review`, `done`, `cancelled`. Ready is not a status (events.md, "Folded rows").

| From | Allowed to |
| --- | --- |
| `queued` | `blocked`, `done`, `cancelled` |
| `claimed` | `active`, `blocked`, `review`, `done`, `cancelled` |
| `active` | `blocked`, `review`, `done`, `cancelled` |
| `blocked` | `active`, `review`, `done`, `cancelled` |
| `review` | `active`, `done`, `cancelled` |
| `done`, `cancelled` | `queued` (reopen; never by a handoff) |

`work claim` moves `queued` to `claimed`. Moving to `blocked` needs `--blocker` or `--reason`.

## Machines

Each machine has its own ledger and nothing is synced ([ADR 0492](decisions/0492-two-machines-read-over-ssh.md)).
`machines.toml`, beside the ledger on the one machine that connects out, names them (`chaperone inbox --help` has its
keys); without it this machine is `local`. A remote's rows are its last reading, with `machine` and `age_secs`, but with
`--live`. `--machine <name>`, or an id `<machine>:<id>`, runs the command on that machine's own ledger, by its own gates.

## Commands

Each has a paragraph of its own in [cli-contract/](cli-contract), with a blank line around it, so that two lanes that change
different commands do not conflict. A test compares them with the binary's commands. The marks:

- **read, write, destructive:** what `DAISY_CLI_READONLY` goes by. `paged` is as in Lists.
- **Hidden:** not in its group's help, still working with a `--help` of its own. So are `--agent`, `--session` and `--dry-run`.
- **The owner by default, the owner's yes, tier:** Who may run what, below.

## Who may run what

This guards honest agents: names and sessions are read as declared, and a process that unsets the variables is not stopped.

- **The owner by default.** With no agent and no session given, a command marked so acts as `owner`, session `cli`. With only
  one of the two, or with `CHAPERONE_WORK` or `CHAPERONE_ORCHESTRATOR` set, it is refused. So is it over ssh (`SSH_CONNECTION`)
  with no terminal on its input, as `invalid_input` before anything is written or sent (#682, #691), unless `--said` or
  `--asked` found the owner's words or another machine's chaperone makes the call (`CHAPERONE_LOCAL`).
- **The owner's yes.** The commands with `--said` in their help are the owner's, whole or in part. An agent runs one on their
  yes: `--said` with their words as typed in its chat ([ADR 0577](decisions/0577-the-owners-yes-in-chat.md)), or `--asked`
  with the question that had the command, unless the first word of the answer is "no". It then runs as `owner`, with every gate as it is. For another machine only
  `answer <machine>:<id> --said`, `merge` and `approve` with `--machine <name> --said`, and a `decision` it keeps do: the words
  are checked here, and that machine compares them with its question, the commit its lane handed off or its decisions.
- **A held lane.** `work update`, `work handoff` and its other writes take the pair with its live lease, else `conflict`.

The repo's tier is `[risk] orchestrator` in the base branch's `.chaperone/profile.toml`: `none`, `low` (the default) or
`medium`. What a lane needs to be ready or done is in its pipeline, `pipelines/<id>.toml`.

## A merge whose base moved

A PR's checks ran on the base of that time. When the base moved since, `merge` first runs `check run fits` on the PR's head
and the base as it is now, then asks every gate again; it can take as long as a wait for a slot and a build. It says so in
one line on stderr, before the envelope.

- **Nothing is run** when the PR's `pull_request` runs tested the base as it is now and the jobs `[ci] tests`
  names passed in them (not for a PR that changes what decides those jobs), when what moved or what the PR
  changes is no code by `[diff]` of the base's profile, or when the repo has a merge queue, which tests the two itself.
- **They do not fit:** `invalid_input` with the first errors. The lane's agent is told once for the two commits; nobody else
  has to act.
- **Not known:** a base that cannot be read, one that moved with code during the proof, a build that was stopped, and a
  machine that can run none of `[fits]` are refused too. One that can run some of its suites judges by those.
- **No `[fits]` in the base's profile, or a lane with no worktree:** merged, with a `fits: ...` line in `warnings` that says
  the PR is not proven to build with the base.
