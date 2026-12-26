# Event schema

Version **0**, 2026-11-03. The event schema and the integration contract share this
number ([CONTRIBUTING.md](../CONTRIBUTING.md) "Versions"). A removed or renamed kind or
field bumps it. A new nullable field does not. Kind and field names become one-way once
a real ledger exists (after the first demo). Until then it stays at 0 (owner decision
2026-11-23): the removals of #310 and #311 (the board, `impact`, `overlap`, `dossier`, the
handoff's `areas`, the board's `overlaps`) did not bump it.

This file is the source the `EventKind` enum is checked against (the drift test, #5).
The CLI that writes these events is [cli-contract.md](cli-contract.md). Evidence:
[R5](research/r5-state-and-storage.md) (log and fold), [R7](research/r7-process-engine.md)
(engine), [R10](research/r10-verification-review-layer.md) (checks).
[ADR 0003](decisions/0003-chaperone-replaces-daisy.md) is why daisy reads none of this.

## Envelope

One row in `events`. The log is the truth. Every other table is a fold of it. The ledger file carries `PRAGMA user_version` (migrations) and a `PRAGMA application_id` set in 0001 (#7). Open checks both and refuses a mismatch ([cli-contract.md](cli-contract.md) exit 3).

| Field | Type | Rule |
| --- | --- | --- |
| `id` | integer | Log order. Assigned by the write, never reused. |
| `kind` | text | One of the M1 kinds below. A reserved kind is refused. |
| `lane_id` | integer, nullable | Null for spec events, `dossier.noted`, `backlog.prioritised`, `queue.*` and the `usage.reported` of a review no lane ran (`review pr`). |
| `spec_id` | integer, nullable | Null for a lane created without `--spec`. |
| `actor` | `{agent, session, tool}` | From `--agent` / `--session` (or `DAISY_AGENT` / `DAISY_SESSION`). `tool` is always `chaperone`. |
| `idempotency_key` | text, nullable, unique | The same key returns the existing row and appends nothing (by key and kind, never the payload). A key already used by another kind is `invalid_input`. |
| `at` | RFC 3339 UTC, ms | Passed in, or for a CLI command read once the write lock is held and moved to 1 ms past the newest event's `at` when the clock is not later (two commits in one millisecond, or a wall clock that stepped back). So clock-timed events are strictly ordered by `at`, each lane's `updated_at` only goes up, and a write between a read and its `--expected-updated-at` always shows. After a wall clock that ran ahead, `at` stays ahead of it until the clock catches up, and a lease's expiry is counted from `at`, so it reads live for that much longer. The `spec` commands read the clock under the lock too. |
| `payload` | JSON object | Typed per kind, below. |

## Write rules

These rules keep every write small, single and fail-closed.

- **One command, one event, one transaction.** Each command appends exactly one event and
  folds it inside one `BEGIN IMMEDIATE` transaction. A crash leaves the event and its
  fold both there or both absent. The exceptions are `usage report`, `check run review`,
  `check run verdict`, `check run plan`, `explain`, `verify`, `queue add` with a mark (`queue.added`, then `queue.marked`) and
  `ask --key` (`lane.created` when there is none, `lane.reopened` when it was cancelled, then the `asked`)
  and `queue remove` (`queue.removed`, then a `lane.cancelled` for the work item no lane claimed).
  `usage report` appends one `usage.reported` per message the lane lacks, each in its own
  transaction, so a crash leaves whole events, and the next report adds the rest. `check run
  review` appends a `usage.reported` per session it started, then one `check.finished`, then
  one `finding.updated` per verifier ruling, each in its own transaction; the next run writes
  rulings a crash left out before anything else (cli-contract.md). `check run verdict`, `check run
  plan` and `explain` append a `usage.reported` for their session, then one `check.finished`. `verify` runs
  `check run diff`, `tests`, `review` and `verdict` in turn and writes only what they write, but on
  lean6 first a `usage.reported` per tidy session it started and one `check.finished` (`tidy`).
- **Refusals.** A validation or CAS refusal writes nothing. A gate denial appends one
  `gate.denied` and nothing else. Its key is
  `deny:<lane_id>:<transition>:<to>:<gate>:<head_sha, or - for none>:<id of the lane's latest event that is not a gate.denied, usage.reported, pr.merged or attention.recorded>`,
  so a retry of the same target and commit with no new facts replays the same denial instead of appending again, and the same command on another commit appends its own. A
  replayed denial still exits 1 with `gate_denied`.
- **Lane commands other than `work ready` bump `updated_at`.** `gate.denied`, `check.*`,
  `finding.updated`, `lane.ready_overridden`, `usage.reported`, `pr.merged`, `merge.approved`, `escape.recorded` and `attention.recorded` do not touch the lane row's `updated_at`, so a subagent
  recording a check never makes the lane's next `--expected-updated-at` stale.
- **Replays.** A retry with the same key and kind returns the stored event, even if the new
  payload differs. `work create` stores its `--idempotency-key` as `create:<key>` and shows it without the prefix, so a
  caller's key can never take a derived key below and block that write; a create stored under the bare key by an older
  binary still replays under it, and a key that itself starts with `create:` is `invalid_input`. Commands that take no `--idempotency-key` derive one: `check record`
  and `check waive` use `check:` plus the sha256 of the lane id, its canonical payload as the write stores it (redacted) and the id of the lane's newest
  `check.finished` for that check with a different payload (so a retry replays unless another session recorded the same check since, and a
  result that flips back, such as no, yes, no, appends), and `reviews record` uses
  `review:<lane_id>:<job>:requested` or `review:<lane_id>:<job>:finished`. A job already
  recorded on another lane is `invalid_input`. `work merged` uses `merged:<lane_id>:<pr>`
  (the PR lowercased), and a PR already merged on another lane is `invalid_input`.
  `check run` uses `run:<lane_id>:<check>:<head_sha>:<profile>:<attempt>`: `<head_sha>` is the
  measured commit, `<profile>` the sha256 of the profile the check ran by (`-` for `diff`, which
  reads none; the pipeline's hash for `review`, folded with the base profile's required lenses when any apply; for `smoke` the profile's, as `tests`), and `<attempt>` is the id of the lane's newest `check.finished` for that check
  that is not a pass on this commit and profile (0 for none; a `diff` has no `result`, so it
  counts as a pass; a `review` that is not `complete` counts as no pass). So a run on the same
  commit replays, a `tests` run that failed or a `review` a lens or the verifier missed runs
  again (flaky tests, a fixed machine, an API error), a new commit appends even when its tree is the same (an amend
  that only rewords), and a lane that comes back to an earlier commit after another appends, as
  `check record`'s flip back does. `tests` looks its key up before it runs anything. A
  `review` is the exception to "a new commit appends": a complete review by the same
  pipeline on another commit of the same tree (an amend that kept the tree) or with the same
  `patch_id` (a clean merge or rebase onto a newer base, the lane's own diff unchanged; a clean merge
  keeps the reviewed commit's id whatever lines it moved around that diff, #524) is
  carried, not run again, as the verdict is below, under `run:<lane_id>:review:<tree>:<pipeline
  hash>:carried:<attempt>`, and `review_attempts` counts the reviews of a tree (since the
  commit's newest `attempts_waiver`).
  `check run verdict` holds for a tree whatever the commit: it uses
  `run:<lane_id>:merge_verdict:<tree>:<pipeline hash>:<facts_sha256>:<attempt>`, `<attempt>` the
  id of the lane's newest `merge_verdict` (0 for none). A verdict that ran, yes or no, stands
  for (lane, tree, pipeline hash): before it runs, the lane's newest harness `merge_verdict`
  that ran on the same tree and pipeline is looked up. On the same commit it replays; on
  another commit (an amend that kept the tree) it is carried: a new event on this commit with
  the same decision, this commit's `facts` and `carried_from` (key `...:carried:<attempt>`), so
  `verdict.sha` is the new head, and no session starts. A verdict also stands for its diff's
  `patch_id` (the review's key): on a commit of another tree with that `patch_id` (a rebase
  that kept the lane's patch) it is carried the same way, plus `carried_by` `patch_id`, when the
  commit's complete review has the session the verdict read (`carried_from`, else its id);
  otherwise a session runs. A commit that already has the event
  saying it replays that one, so flipping between commits of a tree appends nothing after the
  first carry. The facts digest is on the event as information only and decides nothing. A NO is
  reopened only by a waive or a refutation recorded after it, or by changing the code: one
  `finding.updated` to `waived` or `refuted`, with an event id greater than the newest verdict
  that ran on the tree, of a finding raised before the session that decided it. A session that
  has held the lane makes neither move, and a finding raised later (another tree's review) does
  not count. Then one new session may run, and its result stands in turn. A YES is never
  reopened, with one exception, which reopens a NO too (#360): a `cases` that sent the lane
  back, recorded after the session that decided, and a `smoke` on the commit recorded after
  that send-back. `send_backs` caps the send-backs per lane, so a lane buys at most that one
  session, which decides on the new smoke. A skipped verdict (no answer) is not looked up, so the next run starts a session,
  until `verdict_attempts` of them on one (lane, tree, pipeline), whatever the facts; past
  that the run is refused and the owner decides. `check run review` carries the same way: a
  complete review of the tree, or of the same `patch_id`, by the pipeline, which each
  `[[review.required]]` lens read (#532; else those lenses run), replayed on a commit that
  has it, else carried. A review with `verdict_from` has the first form's key with `:required` after it.
  `check run plan` is keyed the same way, as
  `run:<lane_id>:plan_check:<tree>:<pipeline hash>:<plan_ref>:<attempt>`: the same plan text on
  the same tree and pipeline replays while its plan check is the lane's newest, else is carried
  (`...:carried:<attempt>`, after a newer plan check or the owner's waiver, so its findings
  are the lane's to answer again), a changed plan runs, and `plan_attempts` sessions with
  no answer on one plan are the most it runs.
  `attention record` scopes its `--idempotency-key` to the lane and type (`attention:<lane_id>:<type>:<key>`);
  without one it uses `attention:` plus the
  sha256 of the lane id, its canonical payload and the id of the lane's newest event that is
  not a `gate.denied`, `usage.reported`, `pr.merged` or `attention.recorded` (the anchor the
  denial key uses; for a `question.one_way` on a `queued` item its newest `answered`, when later), so a retry replays and the same record after new lane activity appends.
- **Small payloads.** No secrets (redacted at write, [R13](research/r13-security-and-trust.md)),
  no blobs. Evidence files sit beside the ledger at `evidence/sha256/<first two hex>/<hash>`
  (the directories 0700, each file 0600), and the payload carries only the hash
  (`evidence_ref`). The hash is the sha256 of the bytes stored: a text is redacted, then cut
  to its last 256 KiB, then hashed, so the raw bytes are never stored (a cut cannot leave
  the end of a secret whose start it removed) and a retry names the same file. A file is
  written and synced before the event that names it commits, and a read hashes it again:
  one that no longer matches its name is an error. Spec bodies are capped at 256 KiB, handoff
  summaries at 4000 characters, and finding bodies at daisy's 600 characters. Over a
  cap is `invalid_input`.
- **Redaction.** The write redacts before it appends, so the log never holds a
  pre-redaction copy and a retry replays the redacted bytes. Strings under a prose key
  (`title`, `body`, `summary`, `reason`, `note`, `command`, `what`, `shows`, `showed`,
  `error`, `evidence`, `blocker`, `blockers`, `open_questions`, `next_action`, `goal`,
  `merge_case`, `decisions`, `description`, `check_by_hand`, `why`, `proven`, `not_proven`, `verdict`,
  `shape`, `message`, `question`, `answer`, `where`, `would_meet`, `to_owner`, at any depth) have R13's patterns
  replaced with `[redacted:<kind>]` (`private_key`, `github_token`, `aws_key`,
  `slack_token`, `gitlab_token`, `bearer`, `api_key`, `url_credentials`,
  `assignment`), and the payload gets `redactions`,
  the count. `changed.<column>.to` counts as `<column>`; `.from`, the value compared with
  the row, is left as sent. A match in any other string is an identifier of the wrong
  type, and a match in an object key is a bad key: both are `invalid_input`, naming the
  key, not the value. `redactions` is the write's to set.
  The actor's `agent` and `session` and the idempotency key are columns, stored as
  they are, so one that matches a pattern is refused the same way (`invalid_input`,
  naming the kind, never the value) before the key is looked up.
- **File mode.** A read-write open makes the ledger and its `-wal` and `-shm` 0600
  (owner only) before it writes, and fails if it cannot; backups are created 0600.
  A read-only open changes no mode.
- **Heartbeat writes no event.** It touches only `last_heartbeat_at` and
  `lease_expires_at` on the lane row. Those two columns are outside the fold:
  `rebuild()` copies their live values from the old row and folds everything else from
  the log, and the rebuild property compares every column except these two.
- **One event folds status.** A gated move folds status through `phase.entered`. An
  ungated move folds it through the command's own event (`lane.updated`, and so on).
  Status is never folded twice by one command.

## The owner's words

An event of a command an agent ran on the owner's yes in its chat (`--said`, #577) has actor `owner`, session `cli`, and `said` in its payload:
`words`, `act` (the one thing approved), `message` (the transcript's id of the message they are in), `typed_at`, `agent` and `session` (who it was
given through) and `chat` (the agent CLI's session id).

## M1 kinds

### Spec

| Kind | Command | Payload |
| --- | --- | --- |
| `spec.created` | `spec create` | `parent_key`, `title`, `version` (1), `body` |
| `spec.revised` | `spec update`, `spec decide` | `version`, `body`, `reason`, optional `title` (the body's first `# ` heading; folded into `specs.title` when present), optional `decision {slice, key, question, answer, where, date}` (set by `decide`) |
| `spec.approved` | `spec approve` | `version` |

A spec's `parent_key` is unique ignoring case; a second `spec.created` for it is
`invalid_input` naming the existing spec. The write fills in a missing `version` (the
next one for `spec.revised`, the head for `spec.approved`); a given `version` that is not
that one is `conflict` (exit 4), the `--expected-version` check.

### Lane

A lane is a work item. `work events` shows the daisy action in the second column, so
`lane-stats` reads the ledger unchanged. Every kind that changes a lane column other
than the lease and the stamp carries `changed {field: {from, to}}`, which is how
`rebuild()` reproduces the row. `lane.renewed` carries the lease, `lane.claimed` the
stamp's top-level fields, and `lane.ready_overridden` changes no column.

| Kind | Action | Payload |
| --- | --- | --- |
| `lane.created` | `create` | `title`, `source`, `source_id`, `repo` (given, or inherited: cli-contract.md `work create`), `next_action`, `spec_id`, `lane_key`, `lane_pos`, `kind`, `pr_flow` |
| `lane.claimed` | `claim` | `lease_secs`, `lease_expires_at`, optional `account` (`work` or `personal`, `work claim --account`, #455), `pipeline_id`, `pipeline_hash`, `route`, `changed` (holder, `queued` to `claimed`, `repo_slug` from the queue item when the lane has none, and any `--worktree` as `worktree_path`, `--branch`, `--base-sha`), and on a first claim with issue text `source_text`, redacted as prose: for a `github` lane `{title, body, from: "harness"}` as `gh issue view` read the issue `source_id` names, else `--source-text-file`'s `{title, body, from: "caller"}`, else `{error}` when gh could not read it (the claim still writes); for any other source the file's text or nothing. A `{title, body}` with no `from` (claims before #347) is a gh read |
| `lane.renewed` | `renew` | `lease_secs`, `lease_expires_at`, optional `account`, optional `changed` (`worktree_path`, `branch`, `base_sha`) |
| `lane.taken_over` | `takeover` | `from {agent, session}`, `reason` (`lease expired` or `forced`), `expired_at` or `live_until`, `lease_secs`, `lease_expires_at`, optional `account`, `changed` |
| `lane.updated` | `update` | `changed` (`repo_slug` only from null, #385; `cli_session_id` from `hook stop-failure` on `rate_limit`, #456; `blocker` to null only from `hook prompt`, which lifts an `api: ` one, #504), `words` (from `work words` only, with no `changed`: `{summary, brief, commit}`, a handoff's `summary` and `brief` and the commit the lane was on; the newest stand, #644), optional `reason`, `head_sha` (the commit `pr open` pushed to a PR the lane already holds, #388; `reason` `ci fix` when pushed `--ci-fix`, `base merge` when the head's only change since the last other head `pr open` pushed is a merge of the base branch that changes nothing outside its conflicts, #365) |
| `lane.reopened` | `reopen` | `changed` (status `done` or `cancelled` to `queued`), `reason` |
| `lane.cancelled` | `cancel` | `changed`, `reason` |
| `lane.released` | `release` | `changed` (holder cleared; status `claimed` to `queued`, any other status kept) |
| `lane.handed_off` | `handoff` | `handoff_id` (the id of its own event, set by the write on any lane event that carries `handoff`), `handoff` (daisy's `HandoffInput`: `summary`, `status`, `changed_files`, `verification`, `smoke`, `blockers`, `open_questions`, `next_action`, `commit`, `pull_request`, `ready`, `brief`; handoffs written before #311 may also hold `areas`, which nothing reads), `changed` |
| `lane.ready_overridden` | `ready_override` | `ready` (`true`, `false`, or `null` for `--clear`), `reason` |

The stamp (`pipeline_id`, `pipeline_hash`, `route`) is written once, on the first
`lane.claimed`, by the write itself: the default pipeline (`pipeline current`, `lean6`) and
the route from the lane's kind and flow (lane facts below). A first claim may carry
`pipeline_id` naming one of `pipeline current`'s `claimable` (`work claim --pipeline`: `v21`,
`lean1` to `lean6`); the write stamps that one, with its hash, and refuses any
other id, older or unknown (`invalid_input`), and a `pipeline_id` on a claim of a lane
already stamped. `v19` and `v20` are no longer embedded (#367): a lane stamped with one is
`pipeline_unknown` to any gated command, as `v17` is. Any
other event that carries a stamp field is `invalid_input`. A takeover keeps it. A claim, renewal or takeover on a lane
stamped with an id this binary has no document for is refused (`pipeline_unknown`) and
writes nothing. A lane's document is found by its id alone: the stamped hash is the record
of the document at claim, and an in-place edit of a prompt does not strand the lane.

`worktree_path` and `branch` are frozen once the lane has a harness check (`producer.kind`
`harness`): a claim, renewal, takeover or update that changes a set one, or clears it, is
`invalid_input` and writes nothing, so a later run reads the folder and branch the earlier one
did. One not set yet may be set once (a lane checked before it named a branch). One that names
the same value, a trailing slash aside, still writes.

### Engine

| Kind | Written when | Payload |
| --- | --- | --- |
| `phase.entered` | A gated command passes (`work handoff` with `ready: true` or to `done`, `work update --status done`) | `transition`, `from`, `to`, `status`, `head_sha`, plus the command's fields: `changed`, and `handoff_id` and `handoff` for a handoff; and `merged_without_verdict` `true` on a done that passed on its pipeline's `pr_merged` gate while its `verdict_yes_on_head` did not hold (v21 on), so stats can count merges that had no verdict; and `past_lease`, the session whose live lease a merged lane's done was written over because its agent no longer runs (#506): the write refuses it on a lane whose current PR has no `pr.merged` |
| `gate.denied` | A gated command fails | `transition`, `gate` (the first failing gate id), `fact_paths` (what that gate read), `head_sha` |

`work events` shows `phase.entered` with the command's action (`handoff` or `update`).

### Checks

| Kind | Command | Payload |
| --- | --- | --- |
| `check.requested` | `reviews record`, job not done (`data.done` false) | `check` (`local_review` or `pr_review`), `job`, `head_sha`, `review` |
| `check.finished` | `check record`, `check run`, `check waive`, `verify` (through `check run`), `reviews record` (job finished) | `check`, `outcome`, `head_sha`, `producer`, the check's fields below, optional `evidence_ref` |
| `finding.updated` | `finding dispute`, `finding waive`, `finding accept`, `finding answer`, `finding label`; the other moves are core's (`Ledger::finding_update`) for the harness | `check_event_id`, `finding_key`, `status`, `reason` (required to dispute, waive or accept, and given by `finding answer`; one non-blank line of at most 500 characters, as `attention record --note`), `head_sha` (required for `fixed`: the commit that fixes it, 7 to 40 lowercase hex digits), `waiver` (required to waive, refused on any other move: `{kind, ref}`, `kind` one of `fixed`, `disproved`, `scope`, `deferred`, `accepted`; `ref` one non-blank line of at most 500 characters, required for `fixed` and `disproved` and to release an `accepted` finding; a `scope`, `deferred` or `accepted` waiver is refused from a session with any event on the lane but its own waivers of those kinds, except the lane's own `deferred` (#340), which needs `ref`), `label` (only on the lane's `finding label`, #326: `wrong`, `intentional`, `did_not_matter` or `fixed` (#349, #418), with `status` the finding's own and `reason` required; a `fixed` label on a harness review's finding needs `head_sha`, the commit that fixed it, and no other label carries one; finding statuses, below) |

**Finding statuses.** A finding is folded `open`. Each `finding.updated` makes one of these
moves, checked by the write; any other move, another status, or the same status again
(`finding <event>/<key> is already <status>`) is `invalid_input`, an unknown finding is
`not_found` with reference `<event>/<key>`, and nothing is written. `fixed` and `answered`
are final; `refuted` and `waived` are final but for the owner's overturn (#339); `accepted`
is final but for a `scope` waiver. "Lane" is a session that has held the lane (a
`lane.claimed` or `lane.taken_over`); "independent" is one that never has: the verifier,
or the owner (the rule `work ready` uses). A move that carries `said` (the owner's words, #631) is the
owner's from any session: it may also dispute or accept, and needs no countersign. The lane disputes a finding, or accepts a harness
plan check's (refused on any other check's finding), so it never settles a review's, but for
one move (#340): it may waive an `open` or `verified` harness review finding as `deferred`, with
a `ref`, when the finding is not the owner's (below). A `finding.updated` carrying `label` is no move (#326):
the lane's outcome on an `open` harness review finding whose severity does not block, from a
session that has held the lane, with a `reason`; its `status` is the finding's own (`open`), so
the finding stays unsettled and blocks nothing. Any other carrying `label` is `invalid_input`. A `finding.updated` whose `producer.kind` is `harness` is the
verifier's ruling inside `check run review` (in a review, or a `dispute_ruling`): the binary
ran the verifier, so it may make the `verified`, `refuted` and `fixed` moves whatever session
started the run (usually the lane's own, in the background), never from `refuted` or
`waived`, and only on a finding whose `check.finished` is itself a harness `review`. Its
ruling on a dispute carries `reason`, its why on one line, cut to 500 characters. It is
refused on a disputed finding that is the owner's: titled `owner:` (a one-way door or a gate
that fails open, as every lens of a pipeline with `dispute_attempts` is told to title one), moved to `verified` by a non-harness
session (an overturn), or disputed more than once.
It makes no other move from a session that has held the lane, and none on another check's
finding. Only that code path sets the producer; no command takes it as input.

| From | To | Who |
| --- | --- | --- |
| `open` | `answered` | anyone, and only when the severity is `question` |
| `open`, `verified` | `fixed` | independent (the verifier confirms the fix on `head_sha`) |
| `open`, `disputed` | `verified`, `refuted` | independent |
| `open`, `verified` | `disputed` | lane |
| `open`, `verified`, `disputed` | `waived` | independent (the owner, or for `scope`, `deferred` and `accepted` a session fresh to the lane, `waiver` above) |
| `open` | `accepted` | lane, and only on a finding of a harness `plan_check` |
| `accepted` | `waived` | independent, and only with `waiver.kind` `scope` and a `ref` (the issue the work moved to) |
| `refuted`, `waived` | `verified` | independent, never the harness (the owner's overturn, `finding overturn`: it blocks again) |

There is no `disputed` to `fixed`: a lane that concedes a disputed finding fixes it and
waits for the verifier to rule. `open`, `verified` and `disputed` are unsettled.

**Plan findings.** The findings of the lane's newest `plan_check` (any outcome, so the owner's
waiver or a later run with no answer, which raise none, release older ones; a carried one's are
those of the check it names, `carried_from`) are the lane's to
answer before its code is checked: `accepted`, `disputed` (declined, with its reason) or, for a
question, `answered`. While one is `open`, `check run diff` and `check run review` (so `verify`)
are refused, naming each `<event>/<key>` and title and the commands that answer it. Every review
lens (not the verifier) is shown them with their status and the reason of their newest move, and
told that an `accepted` one the diff does not address is a `blocker`, and that a `disputed` one
is not raised again unless the finding says why its reason is wrong. A stored review is reused only
while those answers stand (`plan_answers`), and covers its commit (`review.complete`, the
review the merge verdict reads) only under them. A plan check's finding never
blocks: no gate counts it and `Ledger::blocking_findings`, which the merge verdict reads, leaves
it out.

A requested review with no finish projects the fact `daisy_review.state` as `running`, never `absent`, and `reviews get` reports it running.

### PR

| Kind | Command | Payload |
| --- | --- | --- |
| `pr.opened` | `work update --pr` or `pr open` when the PR goes from null to set | `pr`, `head_sha` (the commit `pr open` opened it on, else the latest handoff's `commit`, null if none), `changed` |
| `pr.merged` | `work merged` | `pr`, `merge_sha`, `head_sha` (the PR head that merged), `merged_at` (the forge's merge time; R11's `at`, kept apart from the envelope `at`, which is when it was recorded), `patch_id` (nullable) |
| `merge.approved` | `approve`, or `a` in the UI's merge dialog | `pr`, `head_sha` (the commit handed off, the full sha) |

It is that update's one event, in place of `lane.updated`, and `work events` shows it as `update`. When the PR first arrives in
a handoff, the handoff's event carries `changed.pr_ref` from null, and the fact
`pr.opened_at` is the `at` of whichever event first set the PR.

`pr.merged` names one PR the lane has held (a `pr.opened` or any `changed.pr_ref.to` on its
events), spelled as the lane held it, so a lane with several PRs records each merge. It changes no column but
`head_event_id`, and is not a lane action in `work events`. Only v21's `pr_merged` gate reads it,
through the fact `pr.merged` (true when the lane's current PR has one); on v21 `work merged`
takes it from GitHub (cli-contract.md). The ready and
handoff numbers are read from the log, never stored on it. Commits after the handoff are
`git rev-list --count <handoff commit>..<head_sha>`. The handoff is R11's first real one (its `next_action` does not start
with `reviewing`; if every one is a progress note, the earliest stands in) among the lane's
handoffs while it held this PR: from the event that set `pr_ref` to it (`pr.opened` or a
`changed.pr_ref.to`) until the next `pr_ref` change or this `pr.merged`, whichever is first.
So each PR of a lane is measured from its own handoffs, even when a later PR was opened
before an earlier one merged. When the owner made it ready, it is the newest
`lane.ready_overridden` with `ready: true` in that window. Ready to merge (`stats`'
`ready_to_merge_h`, #276) is `merged_at` minus the first ready point in the same window: a
handoff with `ready: true` or a `lane.ready_overridden` with `ready: true`, whichever is first
(from v20 the first real handoff is at planning, not ready).

The `--merged-since` cohort finds merges on the partial index `events_merged` (migration 0006, ledger v6),
`json_extract(payload_json, '$.merged_at') WHERE kind = 'pr.merged'`.

`merge.approved` (#551) is the owner's yes to the merge of one PR at one commit, always by agent `owner`, session `cli`.
`merge` reads it when the repo's orchestrator merges above its risk tier: only one with the PR's exact head counts, so a
new commit needs its own. Keyed `approved:<lane_id>:<pr>:<head_sha>`, the PR lowercased, so the same one again replays; after an overruled choice on the lane `:<event id>` of the `asked` that took it there follows, so that the owner can approve the commit again (#590). It
changes no column but `head_event_id`, and is not a lane action in `work events`.

### Escapes

| Kind | Command | Payload |
| --- | --- | --- |
| `escape.recorded` | `escape record`, or `stats --scan-reverts` / `pipeline history --scan-reverts` for a revert | `pr` (the merged PR that caused it, as the lane that merged it held it), `fix` (the PR or commit that fixed it, lowercased), `note` (one line of at most 500 characters, redacted at write; a scanned revert's is its commit subject), `reached_prod` (bool), `revert` (bool: the scan's, or `escape record --revert`) |

A later fix of what a lane's merged PR broke (#276), on the lane whose `pr.merged` names `pr`; a PR
no lane merged is refused. Keyed `escape:<pr>:<fix>`, a revert `revert:<pr>:<fix>`, so the same record again (a second
scan) replays, and a manual record of the same fix does not hide the scan's revert. It changes no column but `head_event_id`, is not a lane action in `work events`, and no
gate reads it; `stats` counts it. The scan reads each merged PR's repo's default branch through
`gh api` since the repo's oldest merge, and a commit reverts a merge when its message has
`This reverts commit <merge_sha>`, a line `Reverts <owner/repo>#N` or a subject `Revert "... (#N)"`; a
merge already holding a revert record is not recorded again. A manual record is an escape unless it passes
`--revert` (a revert the scan cannot see, or one that reached production). Ledger v7 (migration 0007) adds no schema: it only makes a v6 binary
refuse a ledger that may hold this kind. R11's `escape.judged` (a person's verdict on an
escape lead) stays reserved.


### Attention

| Kind | Command | Payload |
| --- | --- | --- |
| `attention.recorded` | `attention record`, `ask`, `answer`, `work sweep-merged`, `queue run` | `type` (`asked`, `answered`, `nudged` (also `hook stop-failure`'s auto-resume and `queue run`'s prompt to a quiet lane (#612), by `orchestrator`), `sent_back`, `revived`, `stopped`: the lane's turn ended on an API error, from `hook stop-failure`, or a harness session of its found every listed Claude account used up, from the `check run` or `verify` that ran it, its `note` that sentence (#571); `prompted`: a prompt typed into the lane, from `hook prompt`, or `work sweep-merged`'s that its branch no longer merges (#555); `rated`: the owner's rating of a merged lane, from `work rate` or `merge --rating`; `read`: an answer reached the lane, from its hooks; `settled`: a finished lane is done with what it was told, its head still the commit it handed off, and `resumed`: after that its branch moved or its agent works again, both from `queue run` (#628)), `by` (`lane` for `read`, `harness` for `settled` and `resumed`, else `orchestrator` or `owner`: who handled it; for `asked` and `stopped`, who it goes to), `reason` (`asked` only: one of R12's question ids, below), `round` (`sent_back` only, 1 or more), `answers` (`answered` and `read`: the event id of the `asked`, on the same lane), `after` (`settled` and `resumed`: the event id of what it was told, or of the `settled`), `commit` (the same two: the branch's head), `recommendation`, `options`, `blocks`, `link` (`asked` from `ask` only), `to_lane` (`answered` from `answer` only, true: its lane is told by prompt or hook), `why` (`answered` from `answer --why` only: the orchestrator's reason, which makes the answer a choice made for the owner; its key starts `attention:choice:` (#590)), `prompt` (`answered` by a lane from its chat only: the event id of the `prompted` whose text holds the answer's words), `body` (`prompted` from `hook prompt` only: the whole prompt on one line, cut at a word to 4000 characters, redacted at write), `note` (one non-blank line of at most 500 characters as sent, redacted at write; the answer itself for `answered`), `rating` (`rated` only, with `by: owner`: `clean`, `rework` or `bad`) |

One intervention on a lane by the orchestrator or the owner, or a stop (`stopped`) that needs one;
`settled` and `resumed` are neither, only `queue run`'s record of whether a finished lane holds a place. It changes no column but
`head_event_id`, is not a lane action in `work events`, and no gate reads it. Time to an
answer is the `answered` event's `at` minus its question's. The owner's attention is the
events with `by: owner`. A question from `ask` takes one R12 answer, the first: `chaperone answer`'s, or
the lane's own `answered` when the owner typed it in the lane's chat (#536). That one is refused unless its
`note` is in the `body` of a `prompted` `by: owner` later than the question on the same lane, in whole words. No
command writes a `body`, so a `prompted` from `attention record` proves nothing. What the hook
cannot tell apart, a prompt another session types into the lane's terminal without the `Orchestrator` prefix,
counts as the owner's. A `read` is written once per question; `stats` counts neither it nor a `settled` or `resumed`. A `rated` (#369) is refused from a session or agent that has
claimed or taken over the lane and on a lane with no `pr.merged`; each appends and the newest
stands. It is a type, not a kind, so an older binary reads it with no ledger migration (its
`stats` counts it under `attention`; this one shows it as the lane's `rating` instead).
`question.opened` stays reserved for R12's question lifecycle; an
`asked` carries the question's reason id.

### Dossier

| Kind | Command | Payload |
| --- | --- | --- |
| `dossier.noted` | none now: `dossier note` wrote it until #311; old events stay readable | `key` (`normalize_key`'s form, lowercased), `note` (at most 600 characters as sent, redacted at write), `links` (at most 5 `{kind, ref}`: `issue`, `pr`, `adr`, `doc` or `commit` with an identifier of that kind, at most 300 characters, never redacted; left out when none), `supersedes` (the event id of an earlier note on the same key; left out when none) |

An agent-only note on an issue key ([ADR 0007](decisions/0007-issue-dossier.md)). `lane_id` and
`spec_id` are null: it folds nothing, never changes a lane's `updated_at` and is never a gate
anchor. The write path refuses new ones; nothing reads it now. The partial index
`events_dossier` (migration 0004), `json_extract(payload_json, '$.key') WHERE kind =
'dossier.noted'`, stays with the schema.

### Backlog

| Kind | Command | Payload |
| --- | --- | --- |
| `backlog.prioritised` | none now: the removed board's Backlog tab wrote it (#309); old events stay readable | `repo` (`owner/repo`, lowercased), `order` (at most 500 distinct issue keys of that repo, `owner/repo#N` lowercased, first first), `after` (the event id of the repo's newest `backlog.prioritised` the order was built from, or null when it had none) |

The owner's order of a repo's open issues (#119). `lane_id` and `spec_id` are null: it folds
nothing, never changes a lane's `updated_at` and is never a gate anchor. The newest one on a
repo stood; the write path refuses new ones (#311) and nothing reads it now. The partial index `events_backlog` (migration 0005, ledger v5),
`json_extract(payload_json, '$.repo') WHERE kind = 'backlog.prioritised'`.

### Queue

| Kind | Command | Payload |
| --- | --- | --- |
| `queue.added` | `queue add` | `key` (`owner/repo#N`, or a tracker key, uppercase), `repo`, `label` and `agent` (`claude`, `codex` or `cursor`), each null when not given, `after` (the keys it waits for), and since #610 `source_text` for a tracker key whose title was read: `{title, body}`, no `body` when only the title was given |
| `queue.moved` | `queue move` | `key`, `before` (the key it now precedes, or null for the end) |
| `queue.removed` | `queue remove` | `key` |
| `queue.unafter` | `queue remove --after` | `key`, `after` (the keys it no longer waits for) (#613) |
| `queue.limited` | `queue limit` | `lanes`, `repo` (absent for the whole machine) |
| `queue.switched` | `queue level`, `queue pause`, `queue resume` | `on`, `repo` (absent for the whole machine: pause is `on` false, resume `on` true); a repo at `auto` also `path` (its checkout) and `ready_cap` |
| `queue.started` | `queue run` | `key`, `repo`, `work_id` (the lane that was claimed), `why` (it was next, how many lanes worked, not counting those that wait for their merge, and the plan `spawn` picked) |
| `queue.marked` | `queue add --direct`, `queue add --approve`, `queue direct` | `key`, `repo`, `added_at` (of the item it marks), `mark`: `direct` (to a lane with no plan) or `approve` (only once the owner approved the plan) |
| `queue.failed` | `queue run` | `why`; for an item's failed start `key`, `repo` and `work_id` (the lane, when `spawn` had claimed it, else null), also after its `queue.started` when the agent took no prompt (#525: `why` ends with its screen); without `key`, nothing can start now |

The machine's one list of what to work on next, over all repos (#486, migration 0008, ledger
v8). `lane_id` and `spec_id` are null. They fold into `queue_items` and `queue_limits`, and a
`lane.claimed` takes the item whose key is the lane's `source_id` out. Since #489 (migration 0009,
ledger v9) `queue.switched` folds into `queue_repos` (a repo) and the `paused` row of `queue_stops`
(the machine), and `queue.failed` into the item's `failed` and `error` or, without a `key`, the
`start` row of `queue_stops`, which is written once per reason and goes with the next `queue.started`.
`queue.unafter` (#613) takes its keys out of the item's `after_json`, whoever put them there, and changes nothing else; the
write refuses a key the item does not wait for.
`queue.marked` (#513) folds into nothing: it is keyed `queue:<mark>:<key>:<added_at>` and read by that key, so it holds for
the item as it was queued then. The write refuses it from an orchestrator.

### Orchestrator

| Kind | Command | Payload |
| --- | --- | --- |
| `orchestrator.switched` | `queue level`, `orchestrate --max-context`, `queue run` and `draft --start` (for a repo at `auto` that lacks one) | `repo`, `on`; when on also `path` (its checkout) `max_context` (tokens) and, since #578, `default_context` (what `max_context` is when the owner passes none, in the binary that wrote it) |
| `orchestrator.started` | `orchestrate`, `queue run`, `wake-orchestrator`, `draft --start` | `repo`, `session` (the new one), `replaces` (the session that held the lease, or null), `why` |
| `orchestrator.woken` | `orchestrate`, `queue run`, `wake-orchestrator`, `draft --start` | `repo`, `session`, `told` (the ids open when it was prompted) |
| `orchestrator.ended` | `orchestrate`, `queue run`, `wake-orchestrator`, `hook stop`, `hook stop-failure` | `repo`, `session`, `why` (the repo has no work, or the context passed `max_context`) |
| `orchestrator.prompted` | `hook prompt` | `repo`, `session`: the owner typed into it. When, never what (#578) |
| `orchestrator.outgrown` | `hook stop`, `hook stop-failure` | `repo`, `session`: a turn ended past `max_context`, and the session stayed for the chat it was in (#578) |
| `orchestrator.summarized` | `summarize` | `repo`, `session`, `summary` (what it tells the repo's next session of its chat with the owner: at most 4000 characters, several lines) (#578) |
| `orchestrator.paused` | `queue pause --orchestrator`, `queue resume --orchestrator` | `repo`, `on`: true when the owner paused its orchestrator, false when they let it go on (#589) |
| `orchestrator.decided` | `decide` | `repo`, `session`, `about` (the id `brief` shows), `why`, `order` (the queued keys put first, or empty), and since #542 `start_after` (the keys a queued item starts after), `merge_before` and `merge_after` (the work ids whose PRs merge after and before the ready lane's); each may be empty |
| `orchestrator.overruled` | `overrule` | `repo`, `choice` (the event id of the answer), `what` (the choice, as it was), `note` (the owner's words for what to do instead), `question` (the `asked` whose answer takes them to the lane, null when no lane was left) (#590) |

A repo's level (#548) is these two switches read together: `auto` when its `queue.switched` is on, else `watch` when its
`orchestrator.switched` is, else `off`. `queue level` writes the orchestrator's first on the way up and the queue's first on
the way down, so a write cut short is never `auto`.

The one orchestrator session of each repo (#491, migration 0010, ledger v10). `lane_id` and
`spec_id` are null. They fold into `orchestrators`; `orchestrator.started` and
`orchestrator.woken` start its lease of one hour again. The write refuses a start unless
`replaces` still holds the lease, and every other kind but `orchestrator.switched`, `orchestrator.paused` and `orchestrator.overruled` from a
session that does not. `orchestrator.decided` is keyed `decided:<about>`, so a thing has one
decision, and reorders `queue_items` within the places the repo's items hold. `start_after` is
added to the item's `after_json`; the write refuses a key that is neither queued nor on a lane that
was not cancelled, and a circle. `merge_before` and `merge_after` fold into nothing: an order is read from the events of the
open lanes, the newest decision on a pair of lanes counts, and it ends when either is merged, done
or cancelled. The write refuses one that would have a lane merge before itself.

A `max_context` equal to its event's `default_context` was not passed by the owner, and the limit is then the binary's own default
(500,000). An event with no `default_context` is from when that was 150,000, so 150,000 there counts as not passed.
`orchestrator.prompted`, `orchestrator.outgrown` and `orchestrator.summarized` fold into nothing. They are keyed
`<kind>:<session>:<time>` and read by that key. For a summary the time is that of the session's newest `orchestrator.prompted`, or
nothing, so there is one until the owner types again. An older binary that rebuilds a ledger with them fails, as on any new kind.

`orchestrator.paused` folds into nothing too: it is keyed `orchestrator.paused:<repo, lowercased>:<time>:<on>`, and the newest of a repo counts, whatever its
level was since. While that is `on`, the write refuses every event and heartbeat of a session that `orchestrator.started` names for the repo, the one with the
lease or an earlier one, but `orchestrator.prompted`, `orchestrator.outgrown`, `orchestrator.summarized` and `session.held`, and the record of a merge GitHub made for it already. It refuses a pause of a repo that is off or
paused already, and a resume of one that is not paused.

`orchestrator.overruled` folds into nothing: it is keyed `overruled:<choice>:<sha256 of the words>` and read by that key. The write takes it from the owner alone, whoever
holds the lease and also for a repo that is off, and refuses a second one on a choice with other words.

### Sessions

| Kind | Command | Payload |
| --- | --- | --- |
| `session.held` | `hook tool-batch`, `hook prompt`, `hook stop`, `hook stop-failure`, `queue run`, `work go-on` | `on` (true: the session stopped as its Claude login is full; false: it went on, or is over), `session`, `agent` (its name in herdr), `work` (null for an orchestrator), `login` (which reading it is), `account` (its name then), `config_dir` (null: the default one), `model` (null when not known), `why`, `resets_at`, `until` (from `work go-on` only: it is not stopped again before then) (#588) |

It names no lane, so it is no fact of one, and folds into nothing. It is keyed `session.held:<session>:<time>`, and a session's newest one stands.

### Usage

| Kind | Command | Payload |
| --- | --- | --- |
| `usage.reported` | `usage report` | One provider message, in [R11](research/r11-observability-cost-metrics.md)'s fields: `message_id`, `source` (`parent` or `subagent`), `model`, `uncached_input`, `cache_read`, `cache_write`, `output`, `reasoning`, `input_includes_cache`, `output_includes_reasoning`, `input_total`, `output_total`, `raw` (the CLI's usage object, counts only: R13's allowlist, strings and Claude's `costUSD` dropped; events from before #337 also carry `cost_usd`, which nothing reads). A lane on a schema 2 pipeline reports its own session's without asking: the plugin's `stop` hook runs it every turn (cli-contract.md, `hook`). Plus `origin` (`transcript` in M1; the R4 adapters write the same kind later), `cli` (`claude` or `codex`), `session_id`, and for a subagent `agent_id`, `agent_type` and `description` |

The key is `usage:<lane_id>:<message_id>`, so a message is recorded once per lane, and a report
that finds nothing new writes nothing. The write refuses a `usage.reported` without a
`message_id`. A missing count is null, never 0. It folds nothing but `head_event_id`, it is
not a lane action in `work events`, and no gate reads it. Totals are sums over these
events (`usage get`), never a stored counter. Message text never enters the payload.

- **Claude Code.** The transcripts whose first `cwd` is the lane's `worktree_path` or a folder
  under it, under `<claude dir>/projects/*/<session>.jsonl`, and their subagents under
  `<session>/subagents/agent-<id>.jsonl` with `agent_type` and `description` from the sibling
  `.meta.json`. A response is one line per content block, and earlier lines can carry partial
  usage, so the last line of a message id counts. A message is recorded once a line of it
  has a `stop_reason`, a later message has begun, or the transcript has not been written for
  10 minutes (an interrupt or a killed subagent never writes a stop). Until then it is
  pending, and the next report records it. `input_includes_cache` is false and `input_total` is
  `uncached_input + cache_read + cache_write` (null if any is null). `output_includes_reasoning`
  is true, because Anthropic counts thinking inside `output_tokens`.
- **Codex.** The rollouts under `<codex home>/sessions/**/rollout-*.jsonl` whose `session_meta`
  `cwd` matches. Each `token_usage_record` is one response (`message_id` is its
  `response_id`), with the model from the latest `turn_context`. `input_tokens` already holds
  the cached count. In local records `total_tokens` is input plus output, and input is never
  below cached. So `input_includes_cache` is true, `input_total` is `input_tokens`,
  `uncached_input` is `input_tokens - cached_input_tokens` (null if either is null), and
  `cache_read` is `cached_input_tokens`. A rollout with no
  `token_usage_record` (older Codex) is reported as `unknown` and writes nothing. A rollout
  whose `session_meta.source` has `subagent` is a subagent: `session_id` is its
  `parent_thread_id`, `agent_id` its own id, `agent_type` the spawn's `agent_role` and
  `description` its `agent_nickname`.
- **Harness sessions.** A headless session the harness starts (`check run review`'s lenses
  and verifier, `check run verdict`'s and `check run plan`'s session) is one `usage.reported` with `source` and `origin` `harness`, `message_id`
  `run:<session_id>` (so the key is `usage:<lane_id>:run:<session_id>`), the session's
  `session_id`, `raw`
  (the CLI's usage object, counts only; no dollar figure: events from before #337 carry a `cost_usd` nothing reads), and labels saying what ran it: `phase` (`review`, `verdict`, `plan`, `tidy` or `explain`),
  `lens`, `cli` and `model` (the runner's), and for a Claude run started with
  `CHAPERONE_CLAUDE_ACCOUNTS` its `account` (#456). A session moved to another account because one was used up (#571) writes one event per try that ran a session (none for one passed over for lack of room, #587),
  each with the account that ran it; a try whose CLI named no session gets a `session_id` of the harness's own (`chaperone-run-...`). The token fields are R11's, read as the transcripts
  are: for Claude from the result's `modelUsage`, each count summed over its models (null when
  a model lacks it: unknown, never 0), for Codex from `turn.completed`'s `usage`. A
  session that left no id (it never started, or Codex printed no `thread.started`) writes none.
- **A review with no lane.** `review pr` (#488) writes the same event for each of its sessions
  with a null `lane_id`, `phase` `review` and the pull request as `pr` (`owner/repo#N`), under the
  key `usage:pr:run:<session_id>`. It folds nothing, and no lane's `usage get` or `stats` counts
  it. The write refuses a `usage.reported` with no lane and no `pr`.
- **Recorded runs.** `usage record` (#457) writes one `usage.reported` for a run of another
  CLI that a wrapper started on the lane's behalf, from the run's JSON result: `source` `side`,
  `origin` `record`, `cli` (only `agy`), `model` (the wrapper's; agy's result names none),
  `session_id` the result's `conversation_id`, `message_id` `<cli>:<conversation_id>` (so the
  key is `usage:<lane_id>:agy:<conversation_id>` and the same run again appends nothing), and
  `raw` the result's `usage` object. Nothing else of the result is kept, so the response text
  never reaches the log. A missing lane, a missing `conversation_id` or `usage` object, or a
  `usage` value that is not a non-negative integer is refused and writes nothing. agy's
  `input_tokens` leaves out the cache read and thinking is inside `output_tokens`, so
  `uncached_input` is `input_tokens`, `cache_read` `cache_read_tokens`, `cache_write` null
  (agy reports none), `reasoning` `thinking_tokens`, `input_includes_cache` false,
  `input_total` input plus cache read and `output_total` `output_tokens`.
- **Cursor** and other CLIs are not read. Their lanes have no usage events, so `usage get`
  says `known: false`, never a guessed zero.

Usage is matched by worktree path, so a worktree nested under another lane's also counts
those sessions. That is lane-stats' rule, kept on purpose. Lanes that share one path (a redo,
or items one session works in turn) split its messages by claim (#387): a message is the lane's
whose newest `lane.claimed` or `lane.taken_over` is at or before the message's first
transcript line, and a message before every claim, or with no timestamp, is the first claimed
lane's. A path with one lane keeps every message.

## `check.finished` payloads

`producer` says who ran the check:

- `{kind: "session", agent, session}`: a fresh subagent, through `check record`. The
  write is refused (`invalid_input`, nothing written) when `producer.session` equals the
  session of anyone who has held the lane (every `lane.claimed` and `lane.taken_over`), except
  a `smoke` on a schema 2 lane (`v20`): there it is only the lane's claim, so the lane's own
  session records it. A subagent that
  inherits `DAISY_SESSION` is refused, so it fails closed until it passes its own
  `--session`. This is an honor system until adapters own sessions
  ([R4](research/r4-agent-cli-integration.md)).
- `{kind: "daisy_worker", job}`: daisy's review worker, through `reviews record`. The
  session rule does not apply, whoever runs the command. The job is checkable with
  `daisy-cli reviews get <job>`.
- `{kind: "harness", bin, version}`: this binary, through `check run`, which measured
  the result itself: `bin` is the executable's path and `version` the package version, plus
  `+<commit>` when it was built in a git checkout. The session rule does not apply. Only
  `check run` writes this producer. On a lane stamped with a schema 2 pipeline (`v20`), the
  write refuses (`invalid_input`, nothing written) a `diff`, `tests`, `review`,
  `merge_verdict`, `plan_check`, `dispute_ruling` or `cases` from any other producer, so `check record` cannot write
  them there; the one exception is the owner's plan waiver (`plan_check` `skipped`, `reason`
  `waived`). A session's `smoke` stays writable there as the lane's claim, told apart by its
  producer, and is refused when it carries `result`, the harness's field. `reviews record`
  writes daisy's `local_review` and `pr_review`, which no v20 gate reads. A v19 lane
  keeps every producer as before. A harness
  check named like a session check (`merge_verdict`, `plan_check`, `smoke`) is the binary's too, so the session rule
  does not apply to it either. Every harness record also carries `elapsed_ms`: the
  milliseconds from the start of its `check run` to its write, checkout and sessions included
  (a carried record its own carry's, a `dispute_ruling` from the start of the `check run
  review` it ran in). One whose run built the harness's fresh checkout (`tests`, `smoke`,
  `plan_check`, `review`, `dispute_ruling`, `merge_verdict`; never a carried one) carries
  `checkout_ms` too, that part of `elapsed_ms`. Both are absent on events from before them,
  and no run key reads them.

| Check | Producer | Fields (after `check`, `outcome`, `head_sha`, `producer`) |
| --- | --- | --- |
| `dispute_ruling` | harness | `ran` only (#339). `check run review` on a commit whose review replays, when the lane has a disputed finding the verifier may rule (not the owner's, finding statuses): the verifier alone, shown the change as in a review and those findings as earlier ones. `tree`, `profile` (as the review's), `disputes` (the `<review event id>/<finding_key>` of each), `verifier` (the review's verifier row, its `rulings` `verified` or `refuted` on them) and `complete` (the verifier answered). Keyed as a review's run plus the disputed keys, so a rerun replays it and applies what a crash left; a commit gets `dispute_attempts` (the pipeline's limit; a pipeline without it, v20, records none and leaves every dispute to the owner) that are not complete, then `check run review` is refused for the owner to rule. Its rulings follow as `finding.updated`, and a ruling moves a finding only when nothing moved it after the ruling's event. |
| `rounds_waiver` | session, harness | `ran` only, through `check waive rounds` (the owner's, refused from any session that has held the lane): `rounds` (the lane's raised `review_rounds` limit on fresh reviews, an integer above 0, refused otherwise, so `check record` cannot write one) and `note`, the owner's one line, redacted. The harness writes one at most once per lane, from `check run review` at the pipeline's limit when no `rounds_waiver` sets the lane's (#341): `rounds` the limit plus one, `note` "round <n> settled every blocking finding of round <n-1>" (cli-contract.md), plus the review's `tree` and `profile`. `head_sha` is the commit the lane was on; the newest waiver is the lane's limit for every commit. |
| `attempts_waiver` | session | `ran` only, through `check waive review` (#440, the owner's, refused from any session that has held the lane): `note`, the owner's one line, redacted. `check run review` counts the reviews of `head_sha`'s tree against `review_attempts` only after the newest one on that `head_sha`. |
| `recheck_waiver` | session | `ran` only, through `check waive recheck` (#525, lean6; the owner's, or the orchestrator's once a lane, refused from any session that has held the lane): `note`, the reason, redacted. Each allows one recheck more than `[limits] rechecks` and `extra_rechecks`. |
| `threads_waiver` | session | `ran` only, written by `merge --despite-threads <why>` (#532, the owner's, refused for an orchestrator and from any session that has held the lane) just before it merges: `note`, the reason, one line, redacted, and `threads`, how many of the PR's review threads a person began were unresolved. It opens nothing by itself: a later `merge` needs the flag again. |
| `size_waiver` | session | `ran`, through `check waive size`: `lines` (the lane's raised `code_lines` limit, an integer above 0, refused otherwise, so `check record` cannot write one) and `note`, the owner's one line, redacted; from a session that has held the lane (#340) no `lines` (refused with them) and `note` its reason for being past the cap, which lifts no gate. `skipped` with `reason` `overturned` and `note`, through `check overturn size` (refused from a session that has held the lane): drops the raise, and the lane may not record another. `head_sha` is the commit the lane was on; the newest waiver holds for every commit of the lane. |
| `plan_check` | session | `ran`: `findings` (count). `skipped`: `reason` `measure`, `investigation`, `docs` or `tests`; or, through `check waive plan`, `reason` `waived` with `note`, one line, redacted: the owner's, or the lane's own (#340) only when the head's harness `diff` changes code or the head's newest plan (its `plan_ref`) has had `plan_attempts` `no_answer` plan checks; or, through `check overturn plan` (refused from a session that has held the lane), `reason` `overturned` with `note`, after which `plan_ok` fails and the lane may not waive again. |
| `plan_check` | harness | `check run plan`, before any code. `ran` with `findings[]` in the harness `review`'s shape (keys `plan-<first 12 hex of sha256(path, NUL, title)>`, title and body cut the same way), folded into `findings` like a review's, or `skipped` with `reason` `no_answer` and no findings (never "no findings"). Both carry `tree`, `profile` (the lane's pipeline hash), `base` (the merge base), `plan_ref` (the evidence hash of the plan text as stored, redacted, which is the text the session was sent) and `session` (the lens row for lens `plan`, as the verdict's). Both also carry `estimate`: the number on the plan's first line that starts `Estimated added code lines:` (past list, heading and bold marks, thousands separators dropped), null when none states one, which is never refused. Both also carry `cases`: each line of the plan that starts `case <id> (<how>)` (past list, heading and bold marks), as `{id, how}` with `how` `test`, `run` or `hand` and a `hand` case's `why` (the text after `hand:` up to the first `)`); a line with another `how`, or a `hand` with no reason, is not read; `[]` for none (a plan check recorded before this has no `cases`). The session's prompt lists the cases read and the base profile's `[cases] catalogue`, or, when it has none, that of the file `CHAPERONE_PROFILE` names (#363; none when both are absent); on v21 (`plan.v21.md`) the session is asked which catalogue cases apply and are missing. Where the cap is a review question (`code_lines`, v21 on), an estimate past it adds an "Over the size cap" section to the session's prompt asking for one `risk` titled `split: <the slices>` or `keep: <why>`; when no `risk` of the answer has a title whose part before the first `:` is `split`, `keep`, `keep whole` or `keep as one` (any case, bold marks aside), the harness adds its own `risk` `split or keep: the plan estimates <n> added code lines, past the cap of <cap>` (path `plan`), so the lane answers it before coding. A plan check recorded before this was read replays as it was, without the question. On a schema 2 pipeline that names no `plan` check (lean2) `check run plan` starts no session: it stores the plan and writes `skipped` with `reason` `no_session`, `plan_ref`, `estimate` and `cases`, no `session` and no findings, which the review and `cases` read as a plan check's; each run appends one. The same plan on the same tree and pipeline starts no session: while the plan check it ran is the lane's newest it replays; after a newer one it is carried, a new `ran` with the original's fields, `carried_from` (the event whose session ran), no `findings[]` of its own and key `...:carried:<attempt>`, so it is the newest again and its findings are the lane's to answer. |
| `quality_gate` | session | `ran`: `findings` (count). `skipped`: `reason` `no_code` or `tests`. |
| `merge_verdict` | session | `ran` only. `decision` `yes` or `no`. The verdict sha is `head_sha`, from `--head`, never the model's prose. |
| `merge_verdict` | harness | `check run verdict`, only on a clean commit (a harness `diff`, a newest `tests` that passed, a newest harness `review` that is complete, carried or not, whose `plan_answers` are the current ones and whose `profile` is the key `check run review` derives from the base profile now, and, when the base profile declares `[smoke]`, a newest harness `smoke` that passed). `ran` with `decision` `yes` or `no`, `why` (cut to 600 characters), `why_truncated` (whether a cut, the harness's own after a prefix included, dropped any of it; absent before #434), `proven`, `not_proven` and `would_meet` (the `not_proven` items a user or production would meet, optional in the answer, `[]` without; at most 20 items, each cut to 500), or `skipped` with `reason` `no_answer` (the session errored, stopped past its tokens or timeout, or answered outside the schema) and no decision, which no fact reads. Both carry `tree`, `profile` (the lane's pipeline hash), `base` (the merge base shown), `diff_cut`, `facts` (the ids of the harness `diff`, `tests` and complete `review` events read, all on `head_sha`, a carried verdict's too), `facts_sha256` (the sha256 of the canonical JSON of the results the session was shown: those events' key fields, the lane's blocking findings once each with a disputed one read `open`, and, when the base profile declares `[smoke]`, the newest harness `smoke` on the commit, nothing that names the commit and not the session's smoke claim or the `cases` (on a pipeline with `send_backs`, as the harness `cases` reads them) it was also shown, kept as information, not a reason for a new session but the one exception above; a carried verdict keeps the deciding session's), `smoke_declared` (the base profile has a `[smoke]` table, so the verdict needed a harness smoke result), `session` (the review's lens row for lens `verdict`, without `findings`: `ran`, `error`, `bin`, `version`, `runner`, `model`, `prompt_sha256`, `prompt_ref`, `answer_ref`, `evidence_truncated`, `elapsed_ms`, `tokens`) and `patch_id` (as the review's; absent on events from before it and for a diff that has none). A carried verdict copies them and adds `carried_from`, the id of the event whose session decided, and `carried_by` `patch_id` when that event's tree was another. On a pipeline with no verdict check whose review decides (lean1) no session runs: the verdict copies the `verdict` of the complete review on `head_sha` it read, with `from_review` (that review's event id), `after_review` (that review was carried `after_review`, or has `verdict_from`) and no `session` or `base`, keyed by the run key, that review's id and `facts_sha256`. On an `after_review` carry it keeps the carried review's decision, with a `why` that starts `Reviewed at <commit>, which said <decision>; commits after it are not rechecked`, on one with `verdict_from` (#532) `...; only the required reviews read the commits after it`. A yes is recorded `no`, its `why` starting `A required review still blocks: <titles>`, while a finding of a lens of that review beside the lean one blocks. On a pipeline with a `review_spent` gate (lean2) a copied `no` is recorded `yes` when the fresh review it came from (a recheck's `rechecked_from`, else a carry's `carried_from`) raised a blocking finding, each one is now `waived` (any kind but `accepted`), `refuted` or `fixed`, and the lane has no blocking finding left (an earlier round's included); its `why` then starts `The review said no; every blocking finding it raised is settled since: ` and names each as `"<title>" waived (<kind>)` or `"<title>" <status>`. A no with no blocking finding, or with one still blocking on the lane, stays `no`, and so does one whose review has `no_stands` (#525: a last recheck on lean6 that ruled every finding it was offered `fixed` and still said no). Settling a finding changes the blocking findings `facts_sha256` hashes, so a stored no on the commit does not replay. (Events from before #374 may carry `overrides`, a `no` turned `yes` after one fix.) |
| `tidy` | harness | `verify`'s tidy step on a pipeline with the `tidy_comments` and `tidy_docs` checks (lean6, #483), one for each commit it ran on and one more when a second pass ran there. `ran`, or `skipped` with `reason` `no_answer` when a session gave none, with what the other listed. `items`: what this pass listed, each `{kind, path, line, end, text, why, was, copies}`, `kind` `cut` or `shorten` (a comment with lines the change adds, `line` to `end`; `text` the shorter one) or `stale` (a line of a doc, agent rule or doc comment the change made false; `text` what is true now), `was` the lines as they stood, trimmed, and `copies` how often the file held them; a `stale` item's line is the one nearest to the named line that holds the session's quote (`why`), when one does; an item whose lines are not in the checkout, or that an earlier pass listed, is dropped. Where each item of every pass stands on the commit (#521): `open` (`tidy.open` counts it), `kept` (each with `kept`, the reason of its `Tidy-kept` trailer) and `fixed` (a count: each copy gone from the file settles one listed line, one with no kept reason first). `seen`: a digest of each comment this pass ruled on, `comments_seen` their count. `unread`: `<path>:<line>` of each comment no pass has ruled on; `docs_unread`: the docs session has not read all of the change. `sessions` (a lens row each, `[]` on a commit with no pass), `diff_cut` (as the `review`'s), `tree`. |
| `explain` | harness | `chaperone explain`, which a ready handoff starts (#531): the merge page's plain-words text about `head_sha`; no gate reads it. `ran` with `text` `{changes, risks, look_at, merge, why}` (`merge` `yes` or `no`, advice only; the others one line each, cut to 600 characters), or `skipped` with `reason` `no_answer` and `error` (why there is no text, cut to 500). `tree`, `base`, `diff_cut` (as the `review`'s) and `session` (the lens row for lens `explain`, as the verdict's) are there when a session ran; when none could start, `tree` may be empty. Each run appends one. |
| `cases` | harness | `ran` only (#360), the last step of `verify` after a yes verdict, on a pipeline with the limit `send_backs` (v21; none on v20). Not written when the lane's newest `plan_check` has no `cases` and the verdict's `would_meet` is empty. `cases`: the plan check's, each with `shown`: `test` and `hand` as named, a `run` case `run` when a line of a smoke's output on the commit, trimmed and lowercased, is exactly `case <id>` (`case <id>: FAILED` shows nothing), else `missing`. The output read is the newest harness `smoke`'s evidence and, of every session `smoke` on the commit whose `run` exited 0, its run's output after the last line naming its own argv (the script's text before it never shows a case); a claim without `run` shows nothing, and evidence the store cannot read stops verify. `would_meet` (the verdict's), `to_owner` (each `hand` case with its why, each `missing` one and each `would_meet` item, at most 20, each cut to 500, filled whether sent back or not), `sent_back` (something is missing, or would be met on a pipeline whose verdict is its own session (on a lean one it is copied from the review and no new smoke reopens it, so the item goes straight to the owner, #363), and fewer than `send_backs` earlier `cases` of the lane sent it back) and `result` `fail` when sent back, else `pass`; `tree`. Keyed by the run key plus a digest of those fields, so the same reads replay and a new smoke appends. A ready `work handoff` on the commit (the worktree's, else the handoff's `commit`) adds each `to_owner` item to `brief.check_by_hand` and names them in `next_action`, never refused for them. |
| `smoke` | session | `ran`, or `skipped` with `reason` `nothing_runs`, `attempt_failed` or `small_change` (#406). A `small_change` skip carries `small_change` `{from, code_lines, note}` (`check record --note`, cli-contract.md): the lane's newest commit whose smoke passed (its harness smoke, where the base profile declares `[smoke]`), the code lines added plus removed from it to `head_sha` (test files too) and the lane's reason, redacted with the payload; no other skip carries it. Optional `evidence_files` (`check record --evidence`, at most 12): `path` (inside the lane's worktree), `sha256` (the evidence file as stored), `bytes` (as read), `truncated`, `redactions`. `run` (`check record --run`): `argv` (`bash`, `--` and the script) and `exit` (null when killed or timed out); its evidence file, the only one, is the script, the command, its output and exit code. On a v20 lane a claim that `ran` must carry `run`. The recording session's claim, not the harness's. |
| `kept_tests` | session | `ran`, or `skipped` with `reason` `none` (kept tests: none). |
| `review_round` | session | `ran` only. One review round daisy did not run (a review agent's, `ship-wait round`). It adds a round and nothing else: no `review.local_head`, no findings, no `daisy_review.state`. |
| `local_review` | daisy_worker | `job`, `round`, `score`, `verdict`, `findings[]` of `finding_key`, `severity` (`blocker`, `convention`, `risk`, `nit`, `question`), `path`, `line`, `title`, `body` (cut to 600 characters), `verified`, `lenses`, `body_truncated` (true when daisy cut the body or chaperone did; daisy's missing value is false, #434); `review` |
| `diff` | harness | `ran` only. `tree` (the commit's tree), `base` (the first of `origin/HEAD`, `origin/main`, `origin/master` that this clone has as a remote-tracking ref, never a local branch of that name, else the claimed `base_sha`; a stack's layer, whose open PR is based on another branch, `refs/remotes/origin/<that branch>`, and before its PR, its ledger stack parent's or the nearest open PR's branch below it: cli-contract.md, `check run`), `files`, `added`, `removed`, `code_lines` (lines added over code files but test files; before #292 added plus removed, which older records keep), `removed_code` (lines removed over the same files, measured and never gated; absent on older records), `test_lines` (added plus removed over the code files a glob in `[size] tests` of the base branch's profile names, which the size cap leaves out; a table of its own, so a binary before it still loads the profile), `changes_code` (some changed file is code, a test file included), `uncounted_files` (changed files git gave no line counts for: binary, or text an attributes rule such as `-diff` hides; they add nothing to the line totals, so a size gate should not trust them while this is above 0; assets aside), `tests_carried_from` (only on a pipeline with a `tests_or_no_code` gate, lean3: the lane's newest commit whose newest harness `tests` passed, when it is not this one and `git diff --name-only` from it to this one names no code file but ones where only comments changed (#521); absent when there is none, or the diff fails or is cut), `smoke_carried_from` (only on a pipeline with a `smoke_carried` gate, lean3, #406: the lane's newest commit whose smoke passed, as `smoke.carried` reads it (its harness smoke, where the base profile declares `[smoke]`), when it is not this one and `git diff --name-only` from it to this one names no code file but test files, `[size] tests`, and ones where only comments changed; absent as `tests_carried_from` is), `asset_files` (changed files, deleted ones too, git gave no line counts for that a glob in `[assets] globs` of the base branch's profile names and whose blob, read with no attributes, is binary by git's own test, a NUL in its first 8000 bytes, at the commit or at the merge base when deleted; none when the diff changes any `.gitattributes`, and 0 with no `[assets]`, a table of its own as `[size]` is; absent on events from before it), `files_truncated` (the evidence kept only the end of the list), `test_changes` (#272: how many changes the commit makes to tests the merge base already had; absent on events from before it), `test_changes_list` (the first 30, by path and line, each `{kind, path, line, name, reason}`: `kind` is `test_removed`, `assertion_removed` (no assert line added in the same hunk), `assertion_changed`, `skip_added` or `snapshot_changed`; `line` is the merge base's, the commit's for a `skip_added`, null for a snapshot; `name` the function, or the title of the test or group, it is in, null when not known; `reason` the lane's own words from the file's `Test-change` trailer, cut at 500 characters, which prove nothing; cli-contract.md, `check run`), `test_changes_truncated` (there were more than 30), `risk` (#275: `{tier, why, orchestrator}`: `tier` `low`, `medium` or `high`, `why` the first path and rule that decided it, `orchestrator` the highest tier an orchestrator may merge or waive, `none` (#519), `low` or `medium`, both by the base profile's `[risk]`; absent on events from before it, which `merge` and the waivers read as medium with `orchestrator` `low`; cli-contract.md, `check run`), `required_reviews` (#519: the names of the base profile's `[[review.required]]` lenses whose `when` names a changed file; absent on events from before it), `deploy_order` (#532: the `order` of each `[[deploy]]` rule of the base profile whose `when` names a changed file; absent on events from before it). A file is code when a glob in `[diff] code` of the base branch's `.chaperone/profile.toml` names it, otherwise any file not under `docs/`, not ending in `.md` and not named by a glob in `[diff] not_code` (#406; a binary before it refuses a profile that has it); `profile` is the profile's sha256 followed by `+added+tc1+risk1+req1+dep1` (`added+tc1+risk1+req1+dep1` alone without a profile), then `+<base>` for a stack's layer, the measure, so a changed profile measures again and so does a record from before `code_lines` counted added lines only (its `profile` the bare sha256, or none) or from before `test_changes` (no `+tc1`) or `risk` (no `+risk1`) or `required_reviews` (no `+req1`) or `deploy_order` (no `+dep1`), and `profile_base` where it was read, as `tests` has it. `evidence_ref`: the per-file list, one JSON object `{path, added, removed}` per line, plus `asset` true on an asset's, so a list cut to its end still reads line by line once a partial first line is skipped. |
| `tests` | harness | `ran` only, pass or fail. `tree`, `profile` (sha256 of the base branch's profile text, followed by `+<merge base>` when `scope` is `changed`), `scope` (`changed`, the profile's `[tests] changed` ran in place of `commands`, or `full`; absent on events from before #450), `changed_base` (with `scope` `changed`: the merge base sha the command was given), `profile_base` (`ref`, the base it was read from such as `origin/main`, and `commit`, where that ref pointed in the lane's clone: the forge's commit when the item has a `repo_slug` (#262: cli-contract.md, `check run`), else unchecked, as the lane can move the ref), `result` (`pass` or `fail`), `commands` (those that ran, in order: `argv`, `exit` (null when killed, by a signal or the deadline), `ms`; a failure stops the rest, but one whose `[rerun]`, the row after it with the failed tests' names in its `argv`, passed), `unreliable` (the names of the tests that failed on `head_sha` and then passed when run once more by themselves, `[]` for none; absent on `smoke` and on events from before #651), `timed_out` (the run passed `timeout_secs`: a fail, as the tests did not pass on that tree), `slot` (`slots`, the machine's heavy-slot limit (before #351, the test slots shared by runs on this ledger), `wait_ms`, how long the run waited for one before its timeout started, and `inherited`, the slot of a run that ran inside one already and took none, its `wait_ms` 0; absent on events from before it and on `smoke`). After commands that all passed (each null when not checked): `head_moved` (the checkout's `HEAD` is no longer the commit under test, as when a test committed: a fail), `dirty` (`git status --porcelain --untracked-files=normal --ignored` showed a tracked change or a new untracked file or directory: a fail), `ignored_files` (new entries the commit's ignore rules match, such as build output inside the checkout, a whole ignored directory counting once: counted and listed in the evidence, not a failure), `status_cut` (the listing passed 1 MiB, so it was not read: a fail). These target accidental writes; an index flag such as `assume-unchanged` hides a change from them. `output_truncated`: some command's stdout or stderr kept only its last 16 KiB or was not read to its end (a process that left the command's group held the pipe past the deadline), or the evidence kept only its last 256 KiB. `evidence_ref`: the status listing, then each command's argv and the end of its stderr and stdout. |
| `smoke` | harness | `check run smoke`: the base profile's `[smoke]` commands, with the fields of `tests` above (`result` pass or fail, `commands`, `timed_out`, the checks after, `profile`, `profile_base`). It sets `smoke.recorded` as any smoke does, pass or fail (a skipped one already did), so `check run smoke` runs only on a lane whose pipeline defines `verdict` (v20 on): on v19 the lane's own session could otherwise meet `smoke_recorded`, which needs a session that never held the lane. |
| `review` | harness | `ran` only. `tree`, `profile` (the hash of the lane's pipeline, whose `review_*` checks name the prompts, models and token limits, folded with the base profile's `[[review.required]]` lenses when the change touches a file one names, and with the `convex` lens when it touches Convex: cli-contract.md, `check run review`), `base` (the merge base the lenses were shown), `round` (on a pipeline with `review_rounds`, v21 on: the lane's fresh reviews before this one plus one; a complete one not carried is a fresh review, and the cap counts those), `reviewed_since` (from a lane's second review under `review_rounds`: the commit of its newest complete harness review, an ancestor of `head_sha`; the lenses were shown only the diff since it, the verifier the whole change), `diff_bytes` (of the diff the lenses were shown), `diff_cut` (the diff passed 128 KiB, so each prompt carried its first whole lines and said where the rest is), `uncounted_files` (changed files git gave no line counts for, as `diff` counts them: binary, or hidden by the commit's own attributes rule such as `-diff`, so no lens saw their text; assets, as `diff` names them, are not counted: the file list each lens is shown marks them `asset`, to judge by name), `asset_files` (their count, as `diff` has it; absent on events from before it), `over_cap` (`{code_lines, cap}`, only on a pipeline with no `code_lines_at_most` gate (v21 on) whose `diff` on the commit adds more code lines than `[limits] code_lines`: the design_tests lens and the verifier were shown a section asking what could be cut or split, each a `risk` titled `cut: ...`, or one `question` titled `size stands: ...` with why the change is needed whole; on a pipeline with `[limits] recheck_findings` (lean4, lean5) the lean session is not asked that question), `lenses` (one row per lens, `correctness`, `design_tests`, `intent`, `codex`, then each required lens by its `name`, its `prompt_sha256` that of the prompt it was given: `lens`, `ran`, `error` when it did not run (cut to 500 characters), `findings` (count), `tokens` when the session started (`uncached_input`, `cache_write`, `cache_read`, `output` of its run, a count the CLI does not report null, as Codex's `cache_write`; rows from before #337 have `cost_usd` instead), `bin` (the agent's path, found on `PATH`) and `version` (its `--version` line), `runner`, `model`, `effort` (the runner's `--effort`, null when it sets none; absent on rows from before #432), `prompt_sha256` (the pipeline's prompt file), `prompt_ref` (the prompt the session was given) and `answer_ref` (the CLI's whole answer), each its own evidence file, and `evidence_truncated` (the store kept only the end of one of them), `elapsed_ms` (the session's milliseconds, its fallback's included; absent on rows from before it), and `files_read_outside_diff` when the session left a run (the distinct files of the checkout it read that the change does not touch: a Claude session's `Read` `file_path`s and `Grep` `path`s that name a file, a Codex session's command words that name one; absent on rows from before #334), and `cost` on a `convex` row that ran (#522: `{documents, compared}`, the repo's own documents it followed, and for each function, cron or subscription `{function, path, line, before, after, result, numbers}`, `result` `better`, `same`, `worse` or `justified`, `numbers` `measured` when the smoke showed them, else `estimate`); a lens whose runner names a `fallback` (v20: `codex_lens` to `codex_fallback`, Claude on `claude-sonnet-5-5`) and whose CLI could not start, exited non-zero or reported a failed turn (never a timeout) is answered by the fallback: its row's `runner`, `model`, `effort`, `bin` and `version` are the fallback's, plus `fallback_from` (the runner that was down), `fallback_error` (its error, cut to 500 characters) and `fallback_answer_ref` (the down runner's whole answer, empty when it left none), and its cost is a usage row too; a session moved off used-up accounts (#571) has `used_up`, each earlier try's `{account, error, answer_ref}` in order (`account` null for a login the list does not name; one passed over for lack of room, #587, has the window and its reset as `error` and started no session), and `bin` is the account's name when the account is a program; when the fallback fails as well the lens did not run; a lens the pipeline skips for size (its `<lens>_min_code_lines` limit is more than the harness `diff`'s `code_lines` plus `removed_code` (0 when absent) plus `test_lines` on the commit, which has no `uncounted_files`) has only `lens`, `ran` false and `skipped` (why), no `findings` count, and no usage or evidence: it started no session, so it neither found nothing nor makes the review incomplete), as has the `convex` row of a change that touches no Convex in a repo that uses it (#522: `skipped` starts `not needed`; a repo that does not use Convex has no row), `verifier` (the same row for the verifier, `lens` `verifier` and `findings` its count of rulings, plus `rulings` when it ran: `key`, `verdict` `verified`, `refuted`, `unproven` (a `blocker` or `risk` with no proof: no run and no cited line, or a problem the base already has that the change neither copies nor newly reaches) or `same` (with `same_as`, the `<review event id>/<finding_key>` of an earlier finding it repeats, one that still blocks, as `findings.open_blocking` counts it, or one of a blocking severity that was `waived`, by the owner or a fresh agent) on this review's finding, or `fixed` on an earlier review's, or `verified` or `refuted` on an earlier `disputed` one that is not the owner's (#339), keyed `<review event id>/<finding_key>`, `why` (never blank; cut to 600 characters); null when no lens found anything and the lane had no earlier finding it may rule `fixed` or dispute it may rule, so no session was started), `complete` (every lens not skipped ran, and the verifier ran or had nothing to rule on), `patch_id` (the sha256 of `git patch-id --verbatim` on `git diff --binary <merge base> <commit>` and of that diff's `diff --git`, mode and new or deleted file header lines: three lines of context and submodule pointers whatever the lane's diff config or `GIT_DIFF_OPTS`: the lane's own diff, whitespace and file modes counted, hunk line numbers not; absent for an empty diff or one past 16 MiB), `plan_answers` (the sha256 of the plan findings and answers the lenses were shown, absent when there were none; a review is replayed or carried only under the same value, so a changed answer reviews the commit again), `findings[]` (every finding of the lenses that ran: `finding_key` `<lens>-<first 12 hex of sha256(path, NUL, title)>`, then `-2`, `-3` for a repeat in one answer by its place, so a finding the lens words with the same path and title on another run keeps its key, and one it rewords gets a new one; `severity` one of `blocker`, `risk`, `convention`, `question`, `nit`, `improvement`; `title` (cut to 500 characters), `body` (cut to 600; the evidence has both whole), `body_truncated` (whether that cut dropped any of it; absent on events from before #434), `path`, `line`, `lens`; a finding ruled `unproven` is written as a `question`, with `raised_as` (its lens's severity) and `unproven` (the verifier's why), so it never blocks; one ruled `same` is written as a `question` too, with `raised_as` and `same_as`, as the earlier finding keeps the point's standing). Every lens is shown the lane's earlier findings of complete harness reviews with their status, the reason of their newest move and whether each still blocks, and told not to raise a `waived` or still blocking one again unless the commit makes it new or the finding says why its reason is wrong, nor to list a `waived` one under `not_proven` or `would_meet` or answer `no` for it (any other may be raised again with proof), and the verifier is shown them with their bodies; they are not in `plan_answers`, so a rerun on the same commit replays. A lens that errors, passes its tokens, times out or answers outside the schema (prose, a field or severity it does not know) did not run: it never reads as no findings. The verifier's rulings follow as `finding.updated` (finding statuses, above), except `unproven` and `same`, which move no status. A review carried to an amend that kept the tree, or to a commit whose diff has the original's `patch_id` (the key, above), has the original's fields, `verifier` the original's row without `rulings` (null only when the original's was, no lens having found anything), plus `carried_from` (the event whose sessions ran), `carried_by` `patch_id` when the original's tree was another, and no `findings[]`. A reader follows `carried_from` for its findings and rulings: they stay the original's rows and moves, so none is counted twice; the `lenses` rows still give the counts. On a pipeline that names the check `review_lean` (lean1, #368) one session, lens `lean`, reviews (beside any required lens), `verifier` is null, and its answer's decision is kept as `verdict` (`decision`, `why`, `proven`, `not_proven`, `would_meet`, cut as a `merge_verdict`'s); an answer without one did not run. Each of its findings has `kind` (`behaviour`, `proof`, `rule`, `test` or `comment`; an answer with a finding without one did not run), and one of kind `test` at a blocking severity is written `improvement`, of kind `comment` `nit`, with `raised_as` the session's severity. It runs only after the commit's smoke (a harness `smoke` that passed when the base profile declares `[smoke]`, else the lane's claim) when the commit changes code. Past its `review_rounds` it is never refused: up to `[limits] rechecks` times (lean1 once, lean2 twice), when its fresh review left a blocking finding that is open or verified, the fix gets a recheck, a `review` with `rechecked_from` (that fresh review's event id), `reviewed_since`, `base_merge` true (absent otherwise, #365) when the head's only change since that commit is a merge of the base branch that changes nothing outside its conflicts (the recheck was then shown the diff since it of only the files the lane changes or changed at that commit, and no `rechecks` limit counts it), no `round` (not a fresh review), empty `lenses`, no `findings` (on a pipeline with `[limits] recheck_findings`, lean4 (#435) and lean5: the recheck was also shown the smoke and its `findings`, lens `recheck`, each a `blocker` or `risk` on the fix; one whose `path` and `line` are not a line the diff it was shown adds (with `base_merge`, a line the lane adds to its base) is written a `question` with `raised_as` and `outside_fix` true, so it never blocks; a blocker kept as one makes the decision `no`, its `why` starting `It raised a blocker in the fix: <title>. `; a later recheck of the same fresh review is offered them with that review's, and one is due while either still blocks), `verdict` the recheck's decision, and `verifier` the recheck session's row (`lens` `recheck`, usage labelled so) with `rulings` `fixed` (moved as the verifier's, on this commit) or `open` (moves nothing) on `<review event id>/<finding_key>` of that review's findings that block and are not disputed; a finding it leaves out stays open. Else, when a `[[review.required]]` lens applies, or a lens beside the lean one never ran on the lane (#532), only those run, on the whole change: a `review` with their `lenses` rows and `findings`, `verdict_from` (the event of the newest review of the change itself, whose `verdict` it keeps), `rechecked_from` as a recheck's, so a recheck answers what they raise, `code_lines_after_review` (below), a null `verifier` and no `round`; no `rechecks` limit counts it. Else the lane's newest complete harness review is carried to the new commit with `carried_by` `after_review`, its `verifier` row without `rulings`, and `code_lines_after_review` (code lines added and removed since the commit a session last reviewed (the newest complete harness review that is neither an `after_review` carry nor one with `verdict_from`), as `diff` counts code, after a merge of the base only in the files the lane changes or changed at that commit; null after a rebase). `extra` (#585; absent when none is listed or the review is not the lane's first full one, and never carried): one row per listed reviewer from another tool, one never started too (`ran` false, `error` `not run: ...`), `{reviewer, ran, error?, elapsed_ms, answer_ref?, timed_out?, usage, findings}`. `error` says why one did not answer or was not run; `answer_ref` is what it printed, with its stderr when it was stopped or failed; `timed_out` true (absent otherwise) says it was stopped at the end of its wait; one that rests (#614) was not started and has only `reviewer`, `ran` false, `skipped` (why, and until when), `since` (its last miss), `usage` null and `findings` empty; `usage` is the tokens as the tool reports them, null when it reports none; each finding has `found_by` and `status`: `unconfirmed`, or as the check of them ruled (#586) `confirmed` or `dropped`, with its `reason`; `not_checked` counts those past the 5 most severe, which it was not given. Only a confirmed one is in `findings` too, `lens` its reviewer and `found_by` the list of all who found it; one that repeats another finding of the review is not added, but its reviewer joins that one's `found_by` (which then starts with that one's own lens), and that one takes its severity, with `raised_as` its own, when only the repeat's blocks. No table, gate or count reads the rest. `extra_check` (absent when the check did not run) is its session's row, as the verifier's without `rulings`, `lens` `extra_check`, its usage labelled so; one with `ran` false leaves the review complete. |
| `pr_review` | daisy_worker | Same as `local_review`, without `round`, plus `pr`. |
| `local_review`, `pr_review` (job `failed` or `cancelled`) | daisy_worker | `skipped`, `reason` `failed` or `cancelled`, `job`. `review`. No score or findings. It sets no `review.local_head`, adds no round, and projects `daisy_review.state` as `failed`, which no gate accepts. |
| `pr_review` (`reviews record --none`, #349) | none | `skipped`, `reason` the lane's one line, no `job`, `head_sha` the worktree's head. No score or findings; `daisy_review.state` does not read it. |

`job` is daisy's job id as a JSON integer. `round` is the lane's review rounds including this one
(`review.local_rounds`: `ran` local reviews and `review_round` checks), not daisy's round, so `jobs get` reports `round` null. `review` holds daisy's scalars only (`status`, `phase`,
`source`, `pr_ref`, `branch`, `repo`), for `reviews get` and `jobs get`; daisy's free text
is not stored.

Finding bodies are untrusted text. They are stored, and they never satisfy a gate. R10's
richer fields (smoke cases with evidence hashes, kept-test items with bars, verdict
reasons) are reserved for a `--file` input after M1.

## Folded rows

| Table | M1 rule |
| --- | --- |
| `lanes` | `status` is a wire status only (`queued`, `claimed`, `active`, `blocked`, `review`, `done`, `cancelled`). There is no `ready` status. Ready is the `work ready` override, which wins over every handoff until `--clear`; else a lane not in `review` is not ready; else the latest handoff's `ready` field, with no `next_action` fallback (daisy's `lane_says_ready` falls back; M1 does not). `work board` applies it (cli-contract.md). The columns are daisy's `work get` fields (`title`, `source`, `source_id`, `source_key`, `repo_slug`, `next_action`, `blocker`, `pr_ref`, `branch`, `base_sha`, `worktree_path`, `agent`, `session`, `claimed_at`, `lease_secs`, `lease_expires_at`, `last_heartbeat_at`, `spec_id`, `lane_key`, `lane_pos`, `status`, `created_at`, `updated_at`) plus `kind`, `pr_flow`, `phase`, `pipeline_id`, `pipeline_hash`, `route` and `head_event_id`. `id` is the lane id, `idempotency_key` comes from `lane.created` (less the `create:` it is stored under), `lease_state` is computed at read time, and `linear_outbox` and `repo_id` are always null. `phase` is null until the first `phase.entered`, then its `to`; M1's `handoff` has no `from` constraint. `head_event_id` is the id of the lane's latest event of any kind. `spec_id`, `lane_key` and the pipeline columns are nullable until set. One item per `(spec_id, lane_key, lane_pos)` slot (a null `lane_pos` is one slot), so a stack's layers share a lane. `events.idempotency_key` is nullable. |
| `gate_results` | One row per `(lane_id, gate, head_sha)`, where column `gate` holds the `check.finished` payload's `check` (named `gate` because `CHECK` is an SQL keyword). `status` is `ran` or `skipped`. The latest `check.finished` on that key wins. |
| `findings` | One row per `(check_event_id, finding_key)`. `status` is one of the finding statuses (checks, above). `Ledger::blocking_findings` reads a lane's unsettled findings, a plan check's aside, from every round whose severity is not `nit`, `improvement`, `question` or `convention` (compared exactly, so an unknown or misspelt severity blocks; `convention` may block under a stricter profile later). This is not `review.previous_round_closed`, which reads every severity but only the newest round. Pipeline v20 reads neither: its `findings.open_blocking` counts the same findings of the lane's complete harness reviews only (facts for pipeline v20, below), so an earlier tree's unsettled blocker still blocks ready, and an incomplete run's, a session review's and a plan check's do not. |
| `spec_keys` | Since ledger v3. One row per `(spec_id, key)`: the slice keys of the spec's head version, as the spec parser reads them, replaced on every `spec.created` and `spec.revised`. Keys match in any ASCII case (`COLLATE NOCASE`), so two sections naming one key in different cases are one row. `spec get --key` without `--spec` reads it. |
| `queue_items`, `queue_limits` | Since ledger v8 (Queue, above). One row per queued key, and one per repo with a limit (`repo` empty for the machine). Both match in any ASCII case. |
| `queue_repos`, `queue_stops` | Since ledger v9 (Queue, above). One row per repo at `auto`, and at most a `paused` and a `start` row. |
| `orchestrators` | Since ledger v10 (Orchestrator, above). One row per repo at `watch` or `auto`. `session` is null between two sessions, `woken_at` until the session's first prompt. |
| handoffs | A handoff is a `lane.handed_off`, or a `phase.entered` that carries `handoff`. `work handoffs`, "the latest handoff" (ready, `pr.opened.head_sha`, the `update --status done` commit) and lane-stats read both. |

R5's `passed | failed`, `declined` and `ready` values, its NOT NULL `spec_id` and `pipeline_version`, and its `findings.review_event_id` name are replaced by the ones above.

**Lane facts in M1.** `lane.kind` and `pr.flow` come from `work create --kind` (`code`, `docs`, `measure` or `investigation`; default `code`, so a lane that says nothing fails closed) and `--pr-flow` (`pr`, `direct` or `none`; default `pr`), stored on `lane.created`. The route is chosen once, at the first claim, by R7's rule: `investigation` if the kind is `investigation`, else `no_pr` if the flow is `none`, else `direct` if the flow is `direct`, else `code_pr`. The first claim also stamps the default pipeline (`lean6`), or `v21` or `lean1` to `lean5` when it names one; a lane keeps the stamp it has. `v17`, `v17.1`, `v19` and `v20` are no longer embedded: a lane stamped with one still lists, shows its handoffs and counts in `stats`, and any gated command on it is `pipeline_unknown`. `lane.changes_code` is true exactly when the kind is `code`: the declared kind, which a schema 1 pipeline reads; a schema 2 pipeline reads the harness diff's `commit.changes_code` instead. Skip reasons are checked by list membership: when `changes_code` is false, any reason the check lists is accepted, and when it is true, `skipped` fails the gate. So a `docs`, `measure` or `investigation` lane may skip its plan check and quality gate with an allowed reason, and a `code` lane may not. No M1 input marks a lane test-only, so a test-only lane is `code` and runs both checks; the `tests` reason waits for that input.

**Facts in M1.** The projection reads the lane row's stamp and kind and the lane's
events, never prose. `commit.sha` is the head the gated command names (the handoff's
`commit`, or for `update --status done` the latest handoff's), never a stored one.
`plan_check.*` and `quality_gate.outcome`/`reason` come from the latest `check.finished`
of that check, and `verdict.*` from the latest `merge_verdict` that ran, a session's or the
harness's (a skipped harness verdict is none).
`quality_gate.at` is the `at` of the first quality gate with the latest one's outcome
and reason, so recording the same result again after the PR does not fail
`quality_gate_before_pr`, and a skip before the PR does not time a gate that ran after
it. `smoke.recorded` and `kept_tests.recorded` are true once any such check is recorded.
`review.local_rounds` counts `ran` local reviews and `review_round` checks, so the cap
binds only rounds that were recorded; `review.local_head` is the newest
one's sha, and `review.previous_round_closed` holds when that newest round has no
unsettled finding of any severity (so a dispute never closes it; no transition that runs
today reads it). `daisy_review.state` is `running` while a requested job (or a request with no
job) has no finish, else the latest finished review's (`finished`, or `failed` when
skipped), else `absent`. A finish recorded after a newer job's finish of the same check
closes its request and counts its round, but leaves the state, head and newest round on
the newer job (daisy's job ids only go up). Facts whose producer is reserved stay absent, so a gate that
reads one denies: `kept_tests.bar_ok`, `verification.unexplained_failures`,
`brief.oversize`, `review.code_changed_since`, `diff.code_lines`, `ci.state` (no v19
gate reads it: CI is shown, never a gate),
`threads.human_open`, `pr.is_draft`, `pr.conflicting`, `human.merge_yes`,
`handoff.decisions`.

**Facts for pipeline v20.** Each is about the commit handed off (`commit.sha`, which may be
a short form of the harness's whole sha) and is set only when there is one. Each reads only
`check.finished` events whose producer is the harness, except `smoke.claimed`, which reads
the session's claim and is told apart from a harness smoke by its producer. No v19
gate reads one, so that pipeline means what it did. `commit.code_lines`,
`commit.removed_code`, `commit.test_changes`, `commit.test_lines`, `commit.uncounted_files` and
`commit.changes_code` are the newest harness `diff`'s `code_lines`, `removed_code`,
`test_changes`, `test_lines`, `uncounted_files` and `changes_code` on the commit, absent
without one: measured, where `lane.changes_code` is the declared kind. `commit.size_waived` is
true when the lane's newest session `size_waiver` has `lines` at least `commit.code_lines`,
false without one or under it, absent without a harness `diff` on the commit.
`tests.passed` and `smoke.passed` are true when the newest harness `tests` or `smoke` on the
commit has `result` `pass`, false for `fail`, absent without one. `tests.carried` (lean3's
`tests_ok` takes it in place of `tests.passed`) is true when the newest harness `diff` on the
commit has a `tests_carried_from` whose newest harness `tests` passed, false otherwise, set with a
commit. `smoke.claimed` is true
when the newest session smoke on the commit `ran` with at least one evidence file and, when
it carries a `run`, `run.exit` 0. A commit's smoke passed when its newest harness smoke
passed, or it has none and its newest session smoke is a claim as `smoke.claimed` reads it.
`smoke.carried` (lean3's `smoke_ok`, #406) is true when the newest harness `diff` on the commit
has a `smoke_carried_from` whose smoke passed, the commit has no harness smoke and its newest
session smoke is not a run that failed. `smoke.skipped` is true when the newest session smoke on
the commit is a `small_change` skip whose `from` smoke passed and whose `code_lines` is under the
pipeline's limit `smoke_skip_lines` (false with no limit), and the commit has no harness smoke.
Both are false otherwise, set with a commit. `smoke.from` is the carried smoke's commit, else the
skip's `from`, absent when neither holds: the lean review's smoke prerequisite, a verdict's
`[smoke]` prerequisite and a `run` case's `shown` (`cases`) read that commit's smoke in place of
the commit's own. A carried or skipped smoke never passes a commit, so it is never a source.
`review.complete` is true when a complete harness review covers the commit: the newest one
on the commit, complete (a newer one that is not, as when a required lens did not run, uncovers
an older one), or a carried one (`carried_from`), read as the review it names, whose
`plan_answers` are the digest of the plan findings and answers that stand now.
`review.event_id` is that review's event (the original of a carried one), absent without one.
`findings.open_blocking` counts the findings of every complete harness review on the lane
that still block, as `blocking_findings` reads them (open, verified or disputed, and not
`nit`, `improvement`, `question` or `convention`), so another tree's blocker blocks until it
is ruled fixed, refuted or waived. It is absent while no review covers the commit, and
findings of an incomplete run, a session's review or the plan check never count.
`review.spent` (only on a pipeline with a `review_spent` gate, lean2 to lean6) is true once the lane gets no more reviews of its whole change (a new commit still runs each `[[review.required]]` lens, and one that never ran): its fresh reviews are at
`review_rounds` (or a `rounds_waiver`'s raise), no extra round is due and no recheck is (none
left, or the newest fresh review left no blocking finding a fix can settle), so a new commit
only carries its newest review; on lean6 a recheck past `rechecks` (`extra_rechecks`, or a `recheck_waiver`'s) is due only
while no session has judged the commit (#525); set with a commit, absent on other pipelines. lean2's ready
row takes it in place of `no_blocking_findings` and a `yes`. `pr.merged` is
true when the lane's current PR (`pr_ref`) has a `pr.merged`, as the lane page reads it, so a lane
that took another PR since reads false; it is set with or without a commit.
`tidy.open` (#521, lean6's `tidy_done`) counts the `open` items of the newest harness `tidy` on the commit, absent with none.
`findings.open_wording` (lean6's `wording_settled`; only on a pipeline with the limit `tidy_passes`) counts the comment and doc findings
of the lane's complete harness reviews and its newest daisy PR review that are open with no outcome.
`pr_review.unlabelled` (#349, v21's `pr_review_labelled`; lean1 has no such gate, #377) counts the findings of the lane's
newest daisy `pr_review` that ran (by `job`) still `open` with no `finding label`, 0 without
such a review; it reads daisy's event, not the harness's, and is set with or without a commit. Plan checks and verdicts get no new fact:
on a lane stamped with a schema 2 pipeline the projection reads only the harness's
`plan_check` and `merge_verdict`, and the owner's plan waiver, into `plan_check.*` and
`verdict.*`, whenever the event was written (a session's from before the claim, or an older
binary's, reads as none).

## Reserved

Named so nothing else takes the name. The write refuses these kinds in M1.

| Kind | From | Why not M1 |
| --- | --- | --- |
| `session.started`, `turn.finished`, `session.exited`, `tool.started`, `tool.finished`, `permission.denied` | [R4](research/r4-agent-cli-integration.md) v0 lifecycle | No adapter in M1. M1's `usage.reported` comes from transcripts. |
| `agent.stalled`, `agent.blocked`, `agent.killed` | [R8](research/r8-process-terminal-runtime.md) | Needs `chaperone supervise`. |
| `reservation.written`, `intent.granted`, `intent.denied`, `path.released`, `seam.published`, `seam.acked`, `seam.rejected`, `message.sent`, `stack.rebased`, `stack.layer_opened` | [R9](research/r9-coordination-between-lanes.md) | Coordination is Phase 3. |
| `evidence.recorded`, `escape.judged`, `price.published`, `pr.commit`, `pr.threads_observed`, `issue.opened`, `guard.blocked` | [R11](research/r11-observability-cost-metrics.md) | Metrics stay in `lane-stats` for M1. |
| `question.opened` | [R12](research/r12-interfaces-and-attention.md) | R12's question lifecycle is later; M1 records a question as `attention.recorded` with `type: asked`. Its reason ids (`question.done_ambiguous`, `question.scope`, `question.one_way`, `question.recorded_decision`, `question.size`, `question.investigation`, `question.verdict_no`, `question.product`, `question.seam_reject`, `question.overlap`) are payload values, not kinds. |
| `human.merge_yes` | [R10](research/r10-verification-review-layer.md) | Needs a user-attributed adapter. M1's done is the `handoff` transition. |

Reserved `check.finished` values. No M1 command produces them, so they are not
accepted yet:

| Check | R10 record |
| --- | --- |
| `verification` | `/ship` step 1 command list |
| `commit_classified` | `commit.classified`, host classifier |
| `ci_snapshot`, `threads_snapshot`, `pr_snapshot` | `ci.snapshot`, `threads.snapshot`, `pr.snapshot` |
| `brief`, `decision_list` | Lane-written brief and investigation list |

Not event kinds, though research spells them with a dot:

- MCP tools: `lane.read`, `lane.message`, `evidence.attach`. R9's agent calls
  `intent.submit`, `seam.publish`, `seam.ack` and `seam.reject` produce the reserved
  `seam.*` and `intent.*` events above.
- R9 inbox message types (carried by `message.sent`): `seam.revised`, `base.moved`,
  `dependency.cleared`, `overlap.needs_human`.
- Fact paths (`plan_check.outcome`, `verdict.sha`, `commit.sha`, `smoke.recorded`, ...)
  and table columns (`gate_results.evidence_ref`). Facts are R7's fact bundle.

## Replaced names

| Old name | Where | Now |
| --- | --- | --- |
| `gate.recorded` | R5, R11, ROADMAP | `check.finished`, folded into `gate_results` |
| `review.finished` | R11 | `check.finished` with `check` `local_review` or `pr_review` |
| `finding.opened`, `finding.recorded` | R5, R11 | `findings[]` on `check.finished`, then `finding.updated` |
| `lane.status_changed` | R5, R11 | `lane.updated` (`changed.status`), or `phase.entered` on a gated move |
| `diff_measured` | R10 | `check.finished` with `check` `diff` (`check run diff`) |
| `handoff.recorded` | R11 | `lane.handed_off`, or `phase.entered` on a gated handoff |
