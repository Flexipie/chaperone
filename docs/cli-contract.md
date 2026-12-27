# CLI contract

What a caller of the `chaperone` binary relies on and its `--help` does not say in one place. It has no
prose per command: what a command does and refuses is there, and why is a comment beside the code. The size
is capped by a test (#633). The events each command writes are in [events.md](events.md).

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
| `--dry-run` | Validates and prints what would be written. Writes nothing. |

- Every write takes `--agent` and `--session` but `migrate`, `hook`, `draft` and `approve`. On `queue add`, `--agent` is the
  lane's CLI and `--actor-agent` the caller.
- `--dry-run` is on the writes of `queue` (but `run`), `spec` and `finding`, and on `work create`, `claim`, `update`,
  `heartbeat`, `cancel`, `handoff`, `words` and `ready`.
- Hidden from help, still working: `check overturn`, `check prune`, `work heartbeat`, `work ready`, `work sweep-merged`,
  `work events`, `work board`, `summarize`, `queue run`, `spec list`, `review eval`, `review pr`, `explain`,
  `pipeline`, `hook`, `usage report`, and `--agent`, `--session` and `--dry-run`.

## Envelope

- **Success:** one `{ok: true, data, meta}` on stdout.
- **Failure:** one `{ok: false, error: {code, message, retryable, details}, meta}` on stderr.
- **`meta`:** `{cli_version, schema_version, source_freshness}`. `schema_version` is the ledger's `PRAGMA user_version`.
  `source_freshness` is null but on `lanes`, `bots list`, `issues`, and `inbox` and `queue list` when they read another machine.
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
| 5 | `runtime_unavailable` | Passed through from `daisy-cli reviews get`, a write to another machine that did not answer, a `bots` command whose own command failed, `issues` with no list to read, or `draft` with no orchestrator waiting. |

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

`[x]` is optional.

| Command | Argv | Kind |
| --- | --- | --- |
| `work create` | `--title <t> [--source] [--source-id] [--repo] [--next-action] [--idempotency-key] [--spec] [--lane] [--lane-pos] [--kind code\|docs\|measure\|investigation] [--pr-flow pr\|direct\|none]` | write |
| `work get` | `<id>` | read |
| `work list` | `[--status] [--agent] [--mine] [--all] [--session] [--mine-agent] [--limit] [--cursor]` | read, paged |
| `work claim` | `<id> [--worktree] [--branch] [--base-sha] [--lease-secs] [--takeover] [--pipeline <id>] [--source-text-file <file>] [--account work\|personal]` | write |
| `work update` | `<id> --expected-updated-at <t> [--status] [--reason] [--blocker] [--next-action] [--pr] [--branch] [--base-sha] [--spec] [--lane] [--lane-pos] [--repo]` | write |
| `work heartbeat` | `<id>` | write, no event |
| `work cancel` | `<id> [--reason] [--expected-updated-at]` | destructive |
| `work handoff` | `<id> [<file>] [--stdin]` | write; a ready or done one may call gh |
| `work words` | `<id> [<file>]` | write |
| `work handoffs` | `<id>` | read |
| `work events` | `<id>` | read |
| `work ready` | `<id> [--yes] [--no] [--clear] [--reason] [--by orchestrator\|owner] [--said <words>\|--asked <question id>]` | write |
| `work merged` | `<id> --pr <owner/repo#N> --merge-sha <sha> --head <sha> --merged-at <t> [--patch-id <hex>] [--said <words>\|--asked <question id>]` | write |
| `work sweep-merged` | | write |
| `work go-on` | `<id> [--said <words>\|--asked <question id>]` | write |
| `work rate` | `<id> clean\|rework\|bad [--note <one line>] [--said <words>\|--asked <question id>]` | write |
| `work board` | `[--repo <owner/name>]` | read |
| `queue add` | `<key> [--repo] [--label] [--after <key>]... [--title <text>\|--source-text-stdin] [--agent claude\|codex\|cursor] [--direct\|--approve] [--said <words>\|--asked <question id>] [--actor-agent]` | write, at `auto` starts `wake-orchestrator` |
| `queue list` | `[--live]` | read, unpaged; each `queue` command also takes `--machine <name>` |
| `queue next` | | read |
| `queue move` | `<key> --before <key> \| --last` | write |
| `queue remove` | `<key> [--after <key>]...`: with `--after` only those waits go, the item stays | write |
| `queue direct` | `<key> [--said <words>\|--asked <question id>]` | write |
| `queue limit` | `<lanes> [--repo] [--said <words>\|--asked <question id>]` | write |
| `queue level` | `off\|watch\|auto <owner/name or checkout> [--ready <PRs>] [--said <words>\|--asked <question id>]` | write, starts `wake-orchestrator`; at `off` calls herdr |
| `queue pause`, `queue resume` | `[--orchestrator <owner/name or checkout> [--said <words>\|--asked <question id>]]` | write; `resume --orchestrator` starts `wake-orchestrator` |
| `bots list` | `[--live]` | read, unpaged; calls the command in `bots.toml` ([bots.md](bots.md)), and gh for what the ledgers do not know; each `bots` command also takes `--machine <name>` |
| `bots run`, `bots pause`, `bots resume` | `<id> [--said <words>\|--asked <question id>]` | write; calls that command |
| `queue run` | | write, calls spawn, herdr and gh (hands off lanes that wait for CI, reruns known flakes, and jobs that never got a machine there and on ready lanes) |
| `issues` | `[<search>] --repo <owner/name or checkout> [--limit]` | read, no cursor; calls gh or daisy-cli |
| `draft` | `--repo <owner/name or checkout> "<text>" \| --file <path> [--start]` | write to herdr, and to the ledger only with `--start` |
| `stats` | `--merged-since <date> \| --work <id>... [--scan-reverts]` | read (a write with `--scan-reverts`) |
| `report` | `[--day <YYYY-MM-DD>]` | read; a page of text unless `--format` is given |
| `lanes` | `[--all] [--repo <owner/name>] [--live\|--merge-queue]` | read, unpaged; the ledger alone without either; lines with `--merge-queue` and no `--format` |
| `lane` | `<key or work id> [--merge] [--machine <name>]` | read; a page of text unless `--format` is given; with `--merge` calls gh |
| `explain` | `<work id> [--missing]` | write, runs one session |
| `plans` | `[--json] [--max-age <secs>] [--local]` | read, unpaged, lines without `--json`; calls each AI tool, keeps the last readings beside the ledger |
| `pipeline current` | | read, no ledger |
| `pipeline limits` | `[--work <id>]` | read (the ledger only with `--work`) |
| `doctor` | | read |
| `spec create` | `--parent <key> --file <path\|-> [--title]` | write |
| `spec get` | `[<spec>] [--key <slice key>] [--version <n>]` | read |
| `spec list` | | read |
| `spec update` | `<spec> --file <path\|-> --reason <r> [--expected-version <n>]` | write |
| `spec approve` | `<spec>` | write |
| `spec decide` | `<spec> [--slice <n>] [--key <k>] --question <q> --answer <a> [--where <w>]` | write |
| `check record` | `--work <id> --check plan_check\|merge_verdict\|smoke --head <sha> --outcome ran\|skipped [--reason <r>] [--decision yes\|no] [--findings <n>] [--evidence <file>]... [--run <script>] [--note <text>]` (waivers are `check waive`'s and `merge`'s) | write |
| `check run` | `diff\|tests\|review\|verdict\|plan\|smoke\|fits --work <id> [--file <plan>] [--again]` | write |
| `check waive` | `size --work <id> [--lines <n>] --reason <r>` (a lane on `lean6` or `lean7` only), `rounds --work <id> --rounds <n> --reason <r>`, `review --work <id> --reason <r>`, `recheck --work <id> --reason <r>`, `second-review --work <id> --reason <r>`; each also takes `[--by orchestrator\|owner] [--said <words>\|--asked <question id>]` | write |
| `check overturn` | `size --work <id> --reason <r> [--by orchestrator\|owner] [--said <words>\|--asked <question id>]` | write |
| `check list` | `--work <id>` | read |
| `check prune` | | read, removes directories |
| `verify` | `--work <id> [--smoke <script>] [--hand-off [--title <t>] [--ci-fix]]` | write; with `--hand-off` pushes, calls gh |
| `pr open` | `--work <id> [--title <t>] [--draft] [--ci-fix]` | write, pushes, calls gh |
| `merge` | `--work <id> [--machine <name>] [--head <sha>] [--despite-threads <why>] [--by orchestrator\|owner] [--said <words>\|--asked <question id>]` | write, calls gh and herdr |
| `approve` | `--work <id> [--machine <name>] [--head <sha>]`, in a terminal, or with `--said <words>\|--asked <question id>` | write |
| `reviews record` | `--work <id> (--job <daisy job id> \| --none <why>)` | write |
| `review eval` | `--repos <dir> [--set <file>] [--only <name>] [--runs <n>] [--extra] [--pipeline <id>]` | read, runs review sessions |
| `review pr` | `<owner/repo#N> [--json]`, run in a clone of the repo; text without `--json` | write (its sessions' usage), runs review sessions, calls gh |
| `usage report` | `--work <id> [--claude-dir <dir>] [--codex-dir <dir>]` | write |
| `attention record` | `--work <id> --type asked\|answered\|nudged\|sent_back\|revived\|stopped\|prompted --by orchestrator\|owner [--reason <R12 id>] [--round <k>] [--answers <event id>] [--note <one line>] [--idempotency-key]` | write |
| `ask` | `--work <id>\|--key <queued key> --to orchestrator\|owner --reason <R12 id> "<question>" --recommend <line> [--option <line>]... --blocks <line> [--link <line>] [-- <command>]` | write |
| `inbox` | `[--json] [--live]` | read, unpaged, lines without `--json`; asks GitHub for the merge queue state of lanes in review |
| `answer` | `<question id> "<text>" [--by orchestrator\|owner] [--said <words>\|--asked <question id>\|--why <reason>]` | write, calls herdr |
| `overrule` | `<choice id> "<what to do instead>" [--said <words>\|--asked <question id>]` | write, calls herdr, starts `wake-orchestrator` |
| `brief` | `--repo <owner/name or checkout> [--json]` | read, calls herdr, lines without `--json` |
| `orchestrate` | `--repo <owner/name or checkout> [--max-context <tokens>]` | write, calls herdr |
| `decide` | `<id> --why <line> [--tell <line>] [--order <key>,...] [--after <key>,...] [--before <key>,...]` | write, calls herdr with `--tell` and for a `stuck:` id |
| `summarize` | `--file <path>` | write |
| `finding list` | `--work <id>` | read |
| `finding dispute` | `<event> <key> --reason <r> [--said <words>\|--asked <question id>]` | write |
| `finding waive` | `<event> <key> --reason <r> --kind <kind> [--ref <ref>] [--by orchestrator\|owner] [--said <words>\|--asked <question id>]` | write |
| `finding answer` | `<event> <key> --reason <r> [--said <words>\|--asked <question id>]` | write |
| `finding label` | `<event> <key> --outcome wrong\|intentional\|did_not_matter\|fixed [--commit <sha>] --reason <r>` | write |
| `finding overturn` | `<event> <key> --reason <r> [--said <words>\|--asked <question id>]` | write |
| `evidence show` | `<sha256 or prefix>` | read, no ledger |
| `slot run` | `[--kind heavy] [--repo <repo>] -- <command>...` | reads and writes the session's lane, if it has one (in a smoke only the lane's repo is known, from `$CHAPERONE_SLOT_REPO`); no envelope once the command starts |
| `slot list` | | read, no ledger |
| `migrate` | (uses `--db`; no actor flags) | write, no event |
| `install` | | no ledger, writes the marketplace dir, calls claude |
| `uninstall` | | no ledger, removes the marketplace dir, calls claude |
| `timer install` | | no ledger, writes the timer's files, calls systemctl or launchctl |
| `timer check` | | read, no ledger, calls systemctl or launchctl |
| `timer remove` | | no ledger, deletes the timer's files, calls systemctl or launchctl |
| `hook` | `session-start\|resume\|pre-bash\|tool-batch\|stop\|stop-failure\|prompt` (stdin: the hook's JSON) | read; `stop-failure`, `resume` and `prompt` write, as do `session-start` and `stop` that hand over an answer, and any that stops a session for its account |
| `reread-machines`, `wake-orchestrator` | | internal: other commands start them as processes of their own |

## Values

| Where | Values |
| --- | --- |
| `work list --status`, `work update --status` | the statuses above |
| `work create --source` | `linear`, `github`, `note`, `issue`, `manual` |
| `ask --reason`, `attention record --reason` | `question.done_ambiguous`, `question.scope`, `question.one_way`, `question.recorded_decision`, `question.size`, `question.investigation`, `question.verdict_no`, `question.product`, `question.seam_reject`, `question.overlap` |
| `finding waive --kind` | `fixed`, `disproved` (both need `--ref`), `scope`, `deferred`, `accepted` |
| a finding's severity | `blocker`, `risk`, `convention`, `question`, `nit`, `improvement`; the first two block, and so does any other word |
| `check record --reason` with `skipped` | `plan_check`: `measure`, `investigation`, `docs`, `tests`; `smoke`: `nothing_runs`, `attempt_failed`, `small_change` |

## Who may run what

This guards honest agents: names and sessions are read as declared, and a process that unsets the variables is not stopped.

- **The owner by default.** With no agent and no session given, `answer`, `overrule`, `merge`, `orchestrate`, `draft --start`,
  `work merged`, `work go-on`, the `bots` writes and the `queue` writes but `queue run` act as `owner`, session `cli`. With only one of the
  two, or with `CHAPERONE_WORK` or `CHAPERONE_ORCHESTRATOR` set, they are refused. So are they over ssh (`SSH_CONNECTION`)
  with no terminal on their input, as `invalid_input` before anything is written or sent (#682, #691), unless `--said` or
  `--asked` found the owner's words or another machine's chaperone makes the call (`CHAPERONE_LOCAL`).
- **The owner's yes.** The commands with `--said` in the table are the owner's, whole or in part. An agent runs one on their
  yes: `--said` with their words as typed in its chat ([ADR 0577](decisions/0577-the-owners-yes-in-chat.md)), or `--asked`
  with the question that had the command. It then runs as `owner`, with every gate as it is. For another machine only
  `answer <machine>:<id> --said` does: the words are checked here, and that machine
  compares them with its question.

| Command | Without the owner's yes |
| --- | --- |
| `work update`, `work handoff` and the other writes of a held lane | the pair with its live lease, else `conflict` |
| `finding dispute`, `finding label`, `check waive size` with no `--lines` | only a session that has held the lane |
| the other `check waive` and `check overturn`, `work ready` | never a session that has held the lane; an orchestrator up to the repo's tier (`check waive size` on a lane that gave its own size reason: any tier) |
| `check waive recheck` | never a session that has held the lane; an orchestrator once per lane, at any tier |
| `finding waive` | never a session that has held the lane; an orchestrator below high risk, but no `owner:` finding; from lean7 on a risk by no one but the owner or that orchestrator (a `cut:` finding whose size the lane gave its reason for: any) |
| `finding overturn`, `work rate` | never a session that has held the lane |
| `merge` | never a lane; an orchestrator up to the repo's tier, or a commit the owner approved, with every CI check passed |
| `approve` | the owner, in a terminal |
| `answer` | never a session that has held the lane; an orchestrator, but not on a `question.one_way`, and with `--why` on another question to the owner |
| `decide` | the repo's orchestrator |
| `finding answer`, `queue limit` | any agent |
| `overrule`, `work go-on`, `bots run`, `bots pause`, `bots resume`, `queue level`, `queue direct`, `queue add --direct` or `--approve`, `queue pause` and `resume` with `--orchestrator` | no lane and no orchestrator |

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
- **Not known:** a base that cannot be read, one that moved with code during the proof, and a build that was stopped are
  refused too.
- **No `[fits]` in the base's profile, or a lane with no worktree:** merged, with a `fits: ...` line in `warnings` that says
  the PR is not proven to build with the base.
