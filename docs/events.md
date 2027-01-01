# Event schema

Version **0**. The integration contract ([cli-contract.md](cli-contract.md)) shares this number.
[CONTRIBUTING.md](../CONTRIBUTING.md) "Versions" says what bumps it.

## Envelope

One row in `events`. The log is the truth, and every other table is a fold of it.

| Field | Type | Rule |
| --- | --- | --- |
| `id` | integer | Log order. Assigned by the write, never reused. |
| `kind` | text | One of the M1 kinds below. A reserved kind is refused. |
| `lane_id` | integer, nullable | Null for `spec.*`, `queue.*`, `orchestrator.*`, `session.held`, `bot.asked`, `decision.*`, `dossier.noted`, `backlog.prioritised`, the `usage.reported` of a review no lane ran and the `full_send.switched` of a queued issue. |
| `spec_id` | integer, nullable | On `spec.*`, and on `lane.created` with `--spec`. |
| `actor` | `{agent, session}` | From `--agent` and `--session`, or `DAISY_AGENT` and `DAISY_SESSION`. |
| `idempotency_key` | text, nullable, unique | The same key and kind returns the stored event. A key of another kind is `invalid_input`. |
| `at` | RFC 3339 UTC, ms | Read under the write lock, and always later than the newest event's. |
| `payload` | JSON object | Typed per kind, below. |

## Write rules

- One event and its fold commit in one transaction, or neither does.
- A command that writes several events commits each by itself, so a crash leaves whole events.
- A refusal writes nothing. A gate denial writes one `gate.denied`, and the same denial again replays it.
- A replay returns the stored event, even when the new payload differs.
- These kinds change no lane column and leave the lane's `updated_at`: `gate.denied`, `check.*`,
  `finding.updated`, `lane.ready_overridden`, `usage.reported`, `pr.merged`, `merge.approved`,
  `escape.recorded`, `attention.recorded`, `full_send.switched`, and a `lane.updated` with `slot_run`.
- A heartbeat writes no event. `lease_expires_at` and `last_heartbeat_at` are outside the fold.
- Secrets in prose fields are stored as `[redacted:<kind>]`, and `redactions` is their count. A
  secret in any other field, a key or the actor is `invalid_input`.
- Texts a check stored are files beside the ledger, `evidence/sha256/<first two hex>/<hash>`. An
  event holds only the hash.
- A kind this binary does not know is an error on read, never skipped.

## The owner's words

An event of a command an agent ran on the owner's yes has `said`:

| Field | Meaning |
| --- | --- |
| `words` | What the owner typed, or their answer |
| `act` | The one thing approved |
| `typed_at` | When they typed or answered it |
| `agent`, `session` | Who it was given through |
| `message`, `chat` | From a chat: the message's id and the agent CLI's session id |
| `machine` | From another machine: which checked the words; `chat`, `agent`, `session`, `question` and `typed_at` are its |
| `question`, `from` | From an answer: its question, and `terminal` or `ui` |

## M1 kinds

### Spec

| Kind | Command | Payload |
| --- | --- | --- |
| `spec.created` | `spec create` | `parent_key`, `title`, `version` (1), `body` |
| `spec.revised` | `spec update`, `spec decide` | `version`, `body`, `reason`, optional `title` (the body's first `# ` heading), and from `decide` `decision {slice, key, question, answer, where, date}` |
| `spec.approved` | `spec approve` | `version` |

### Lane

A lane is a work item. `changed` is `{column: {from, to}}`, the lane columns the event sets.

| Kind | Command | Payload |
| --- | --- | --- |
| `lane.created` | `work create`, `ask --key` | `title`, `source`, `source_id`, `repo`, `next_action`, `lane_key`, `lane_pos`, `kind`, `pr_flow` |
| `lane.claimed` | `work claim` | `lease_secs`, `lease_expires_at`, `changed`, optional `account`; where it took the issue out of the queue `full_send` (that item's `full_send.switched` when it was on, else null); on the first claim the stamp `pipeline_id`, `pipeline_hash`, `route`, and optional `source_text`: `{title, body, from}`, from gh also `author` and `created_at` (`harness`: read by gh, as is one with no `from`; `caller`: `--source-text-file`; `chaperone`: a bot's task) or `{error}` |
| `lane.renewed` | `work claim` by the holder | `lease_secs`, `lease_expires_at`, optional `account`, `changed` |
| `lane.taken_over` | `work claim` | `from {agent, session}`, `reason` (`lease expired` with `expired_at`, or `forced` with `live_until`), `lease_secs`, `lease_expires_at`, optional `account`, `changed` |
| `lane.updated` | `work update`, `work words`, `work captures`, `pr open`, `verify --hand-off`, `queue run`, `hook`, `slot run` | `changed`, optional `reason`, `head_sha` (the commit `pr open` pushed; `reason` is then `ci fix` or `base merge` when it was only that), `words {summary, brief, commit}` (`work words` only), `captures {at, shows, commit, branch, files, reason}` (`work captures` only: `inbox --help`), `ci_wait` (the head whose CI `queue run` waits for, with `from`, the newest event when its `verify` began, or with `reason` when it cannot end green and no agent could be told, or with `from` and `reran`, the names of the known flakes `queue run` reruns on it, once per head; null when the wait ended, with its `reason`), `slot_run {wait_ms, run_ms}` (`slot run` only, once its command ended), `no_machine {head, jobs}` (jobs GitHub cancelled there before any machine took them, which `queue run` reran; with `ci_wait` and `from` on a lane that waits for CI; it leaves `updated_at`), `main_ci {commit, pr, red}` (on a merged commit, once its workflow runs on the base branch are over: the names of the jobs that failed; from an hour after the merge also while a run is open, each later event then with only the jobs not named before; it leaves `updated_at`) |
| `lane.reopened` | `work update --status queued`, `queue run`, `ask --key` | `changed`, `reason` |
| `lane.cancelled` | `work cancel`, `queue remove`, `hook` | `changed`, `reason` |
| `lane.released` | none since #635 | `changed` (holder cleared, `claimed` to `queued`) |
| `lane.handed_off` | `work handoff` | `handoff_id` (this event's id), `handoff` (`summary`, `status`, `changed_files`, `verification`, `smoke`, `blockers`, `open_questions`, `next_action`, `commit`, `pull_request`, `ready`, `brief`; before #311 maybe `areas`), `changed` |
| `lane.ready_overridden` | `work ready` | `ready` (`true`, `false`, or `null` for `--clear`), `reason` |

### Engine

| Kind | Written when | Payload |
| --- | --- | --- |
| `phase.entered` | A gated command passes: a ready or done `work handoff`, `work update --status done`, the done a recorded merge writes | `transition`, `from`, `to`, `status`, `head_sha`, `changed`, for a handoff `handoff_id` and `handoff`, optional `reason`, `merged_without_verdict` (`true`: done by its merge, with no yes on the head) and `past_lease` (the session whose live lease a merged lane's done was written over, its agent gone) |
| `gate.denied` | A gated command fails | `transition`, `gate` (the first that failed), `fact_paths` (what it read), `head_sha` |

### Checks

| Kind | Command | Payload |
| --- | --- | --- |
| `check.requested` | `reviews record`, job not done | `check` (`local_review` or `pr_review`), `job`, `head_sha`, `review {status, phase, source, pr_ref, branch, repo}` |
| `check.finished` | `check record`, `check run`, `check waive`, `check overturn`, `verify`, `pr open`, `explain`, `reviews record`, a ready `work handoff` `queue run` (a `tests` pass read from CI) and `suite record` (a suite another machine ran) | `check`, `outcome`, `head_sha`, `producer`, optional `evidence_ref`, and the check's own fields (next section) |
| `finding.updated` | `finding dispute`, `waive`, `answer`, `overturn`, `label`; a recheck in `check run review` | `check_event_id`, `finding_key`, `status`, `reason`, `head_sha` (the commit that fixes it, with `fixed`), `waiver {kind, ref}` (with `waived`; `kind` is `fixed`, `disproved`, `scope`, `deferred` or `accepted`), `label` (`wrong`, `intentional`, `did_not_matter` or `fixed`; `status` is then unchanged; `wrong` on a risk that blocks is the lane's proof, which a recheck rules on), `producer` (a recheck's ruling), `full_send` (an orchestrator's waiver while it was on, as on `pr.merged`), `unread_fix` |

A finding starts `open`. `open`, `verified` and `disputed` are unsettled. "Lane" is a session that has
held the lane, "independent" one that never has, and the owner's words count as either.

| From | To | Who |
| --- | --- | --- |
| `open` | `answered` | anyone, on severity `question` only |
| `open`, `verified` | `fixed` | independent, or the harness's recheck |
| `open` | `refuted` | also the harness's recheck, that ruled it `disproved` |
| `open`, `disputed` | `verified`, `refuted` | independent |
| `open`, `verified` | `disputed` | lane, never on a harness `review`'s finding |
| `open`, `verified`, `disputed` | `waived` | independent |
| `refuted`, `waived` | `verified` | independent (`finding overturn`) |

An event of a pipeline that is gone can also hold `accepted` or `deferred`.

### PR

| Kind | Command | Payload |
| --- | --- | --- |
| `pr.opened` | `pr open`, or `work update --pr` when the lane had none | `pr`, `head_sha` (the commit it was opened on, else the latest handoff's, else absent), `changed`, optional `reason` |
| `pr.merged` | `work merged`, `merge`, `work sweep-merged`, `queue run` | `pr`, `merge_sha`, `head_sha` (the PR head that merged), `merged_at` (the forge's time; `at` is when it was recorded), `patch_id` (nullable), `full_send` (when it was on: the switch's `event`, `by` and `at`), `standing` (its `standing_merge`) |
| `merge.approved` | `approve`, or `a` in the UI's merge dialog; `check run diff`, `verify`, `pr open` and an orchestrator's `merge`, which carry one to a later commit | `pr`, `head_sha` (the full sha approved: no other commit), `from` (on a carried one, whose actor measured the commit: the owner's approval's `event`, its `head_sha` and `tier` then) |

An approval is carried only when each commit since is a merge of the repo's default branch that adds no line of its own and keeps
every line of each side of a conflict, in any order. It holds no longer once a choice is overruled after the owner's yes, and a
carried one not at a tier above `from.tier`.

A handoff can set the PR first: then its `changed.pr_ref.from` is null and there is no `pr.opened`.

### Escapes

| Kind | Command | Payload |
| --- | --- | --- |
| `escape.recorded` | `stats --scan-reverts` | `pr` (the merged PR that broke it), `fix` (the PR or commit that fixed it), `note` (a scanned revert's commit subject), `reached_prod`, `revert` (a scan writes false and true; an older event, recorded by hand, can hold either) |

### Attention

| Kind | Command | Payload |
| --- | --- | --- |
| `attention.recorded` | `attention record`, `ask`, `close`, `withdraw`, a command on a yes, `answer`, `step`, `decide --tell`, `overrule`, `hook`, `work rate`, `work sweep-merged`, `queue run`, `check run`, `verify` | `type`, `by` (who handled it, or who an `asked` or `stopped` goes to: `orchestrator`, `owner`, `lane` or `harness`), optional `note` (one line), and the fields below |

| Type | What happened | Its fields |
| --- | --- | --- |
| `asked` | A question | `reason` (a `question.*` id), and from `ask` `recommendation`, `options`, `blocks`, optional `checked`, `link`, `act` (what a yes lets an agent run) |
| `answered` | Its answer; the first stands | `answers` (the `asked`), and from `answer` `to_lane`, optional `why` (a choice for the owner), `from` (`terminal` or `ui`); from a lane's chat `prompt` (the `prompted` with the words); `yes` (which it passes on) |
| `closed` | By its asker | `answers` |
| `yes`, `withdrawn` | A yes in a chat or from another machine; taken back | `act`, `whole` (a one-way's second); one kept for a machine that cannot be called: `for` (that machine), `command`; one fetched: `kept` (its id there) |
| `used` | A yes ran its command | `answers`, `agent`, `session` |
| `told` | `decide --tell` told a lane | `about` (the wake line), `to_lane` (true), `why`, or `changes_nothing` |
| `read` | Its answer reached the lane | `answers` |
| `prompted` | A prompt reached the lane | `body` (`hook prompt` only: one line, at most 4000 characters) |
| `nudged`, `revived` | The lane was told to go on, or started again | on a quiet lane's nudge, `pid` (of the command that runs) |
| `sent_back` | The lane was sent back | `round` |
| `stopped` | A turn ended on an API error, or no Claude account is left | |
| `rated` | The owner's rating of a merged lane; the newest stands | `rating` (`clean`, `rework` or `bad`) |
| `step` | The owner on a step after a merge; the first stands | `pr`, `what`, `answer` (`done` or `not_needed`) |
| `settled`, `resumed` | A finished lane did as told, or works again | `after` (the event it was told by, or the `settled`), `commit` (the branch's head) |

Those of `ask --repo` have `repo`, no lane; of a yes, neither.

### No longer used

| Kind | Until | Payload |
| --- | --- | --- |
| `dossier.noted` | #311 | `key`, `note`, `links`, `supersedes` |
| `backlog.prioritised` | #309 | `repo`, `order`, `after` |

### Queue

`repo` is absent where it is the whole machine.

| Kind | Command | Payload |
| --- | --- | --- |
| `queue.added` | `queue add`, `bots run`, `queue run` | `key` (`owner/repo#N`, a tracker key, or a bot run's, [bots.md](bots.md)), `repo`, `label`, `agent`, `after` (the keys it waits for), optional `source_text {title, body}`, optional `url` (a tracker's), optional `cause {why, when, link}` (why the work exists; the last two can be null), a bot's `token_limit` |
| `queue.moved` | `queue move` | `key`, `before` (null for the end) |
| `queue.removed` | `queue remove` | `key` |
| `queue.unafter` | `queue remove --after` | `key`, `after` (the keys it no longer waits for) |
| `queue.limited` | `queue limit` | `lanes`, `repo` |
| `queue.switched` | `queue level`, `queue pause`, `queue resume` | `on` (false is a pause), `repo`; for a repo at `auto` also `path` and `ready_cap` |
| `queue.started` | `queue run` | `key`, `repo`, `work_id`, `why` |
| `queue.marked` | `queue add --direct`, `queue add --approve`, `queue direct` | `key`, `repo`, `added_at` (of the item it marks), `mark` (`direct` or `approve`) |
| `full_send.switched` | `queue full-send`, `queue add --full-send` | `key` (a lane without one: its id), `repo`, `on`; for a queued issue `added_at` (of the item). The newest counts. A lane also has what its `lane.claimed` carries, until `lane.reopened`, `pr.merged` or its end |
| `queue.failed` | `queue run` | `why`; for one item `key`, `repo`, `work_id` (null when no lane was claimed). Without `key`, nothing can start |

### Orchestrator

| Kind | Command | Payload |
| --- | --- | --- |
| `orchestrator.switched` | `queue level`, `orchestrate`, `queue run`, `draft --start` | `repo`, `on`; when on also `path`, `max_context` and `default_context` (absent before #578, when it was 150,000). The two equal: the owner passed none |
| `orchestrator.started` | `orchestrate`, `queue run`, `wake-orchestrator`, `draft --start` | `repo`, `session` (the new one), `replaces` (the one that held the lease, or null), `why` |
| `orchestrator.woken` | as `orchestrator.started` | `repo`, `session`, `told` (the ids open at the prompt) |
| `orchestrator.ended` | `orchestrate`, `queue run`, `wake-orchestrator`, `hook stop`, `hook stop-failure` | `repo`, `session`, `why` |
| `orchestrator.prompted` | `hook prompt` | `repo`, `session`: the owner typed into it |
| `orchestrator.outgrown` | `hook stop`, `hook stop-failure` | `repo`, `session`: past `max_context`, but kept for its chat |
| `orchestrator.summarized` | `summarize` | `repo`, `session`, `summary` |
| `orchestrator.paused` | `queue pause --orchestrator`, `queue resume --orchestrator` | `repo`, `on` (false is a resume); the newest stands |
| `orchestrator.decided` | `decide` | `repo`, `session`, `about` (the id `brief` shows), `why`, `order` (queued keys put first), `start_after` (keys), `merge_before` and `merge_after` (work ids whose PRs merge after and before the ready lane's) |
| `orchestrator.overruled` | `overrule` | `repo`, `choice` (the event id of the answer or the waiver), `what` (the choice), `note` (what to do instead), `question` (the `asked` that tells the lane, or null). A choice's `idempotency_key` starts `full_send:waived:` or `attention:choice:` |

A repo's level is `auto` when its `queue.switched` is on, else `watch` when its
`orchestrator.switched` is, else `off`.

### Sessions

| Kind | Command | Payload |
| --- | --- | --- |
| `session.held` | `hook tool-batch`, `hook prompt`, `hook stop`, `hook stop-failure`, `queue run`, `work go-on` | `on` (true: stopped, its Claude login is full; false: it went on, or is over), `session`, `agent`, `work` (null for an orchestrator), `login`, `account`, `config_dir` (null: the default), `model`, `why`, `resets_at`, `until` (`work go-on` only: not stopped again before then) |

A session's newest one stands.

### Bots and decisions

| Kind | Command | Payload |
| --- | --- | --- |
| `bot.asked` | `bots pause`, `bots resume` | `bot` (its id), `act` (`pause` or `resume`) |
| `decision.recorded` | `decision add`, `decision replace` | `repo` (absent: all), `what`, `why`, `replaces` (an id). No approval |
| `decision.withdrawn` | `decision withdraw` | `repo`, `decision` (an id) |

A bot's newest one stands.

### Usage

| Kind | Command | Payload |
| --- | --- | --- |
| `usage.reported` | `hook stop`, `check run review`, `verify`, `explain`, `review pr` | `message_id`, `source`, `origin`, `cli`, `session_id`, `model`, `uncached_input`, `cache_read`, `cache_write`, `output`, `reasoning`, `input_includes_cache`, `output_includes_reasoning`, `input_total`, `output_total`, `raw` (the CLI's own counts), and the source's fields below |

A count the CLI did not give is null, never 0.

| Source | One event per | Its fields |
| --- | --- | --- |
| `parent` | Message of the lane's own session (`origin` `transcript`) | |
| `subagent` | Message of a subagent (`origin` `transcript`) | `agent_id`, `agent_type`, `description` |
| `harness` | Session the harness ran (`origin` `harness`) | `phase` (`review`, `tidy` or `explain`; on old lanes also `plan` or `verdict`), `lens`, optional `account`, `pr` (`review pr` only, with no lane) |
| `side` | Run of another CLI (`origin` `record`), none since #635 | |

Codex events before #217 count the
cache in `uncached_input`.

## `check.finished` payloads

| `producer` | Who | Checks |
| --- | --- | --- |
| `{kind: "session", agent, session}` | `check record`, `check waive`, `check overturn`, `merge --despite-threads`; not a session that has held the lane, but for its own `smoke` and size reason | `smoke` (the claim), `size_waiver`, `rounds_waiver`, `attempts_waiver`, `recheck_waiver`, `second_review_waiver`, `threads_waiver`, `standing_merge`; `plan_check` and `merge_verdict` only on a lane with no pipeline |
| `{kind: "harness", bin, version}` | This binary, whoever starts it; `version` ends in `+<commit>` on a build from git | `diff`, `tests`, `smoke`, `review`, `merge_verdict`, `plan`, `cases`, `tidy`, `explain`, `fits`, `high_risk_review` |
| `{kind: "daisy_worker", job}` | `reviews record --job` | `local_review`, `pr_review` |
| none | `reviews record --none` | `pr_review` |

Below, "claim" is a session's `smoke`, "daisy" both daisy reviews, any other check the harness's.

`high_risk_review` (#736) is the review a ready high-risk lane gets by itself, on top of its `review`s. It has a `review`'s
fields but `round`, `patch_id`, `extra` and the carries, and its findings settle as a `review`'s do. `lenses` is `[]` with no
`verifier` when the lane changed nothing since: no session ran.

| Field | On | Meaning |
| --- | --- | --- |
| `check`, `head_sha` | all | The check's name, the commit it is about |
| `outcome` | all | `ran` or `skipped` |
| `redactions`, `said` | all | Set by the write: secrets redacted; the owner's words |
| `reason` | skipped | claim: `nothing_runs`, `attempt_failed`, `small_change`. `plan_check`: a session's `measure`, `investigation`, `docs`, `tests`. `size_waiver`: `overturned`. `tidy`, `explain`: `no_answer`. `tests`, `smoke`, `fits`: `machine` (this one can run none of it; no `result`). daisy: `failed`, `cancelled`, or the `--none` line |
| `tree` | harness | The commit's tree; can be empty on a failed `explain` |
| `machine` | harness, claim with `run` | `{name, system}` it ran on: the name in `machines.toml` (`local` without one), `linux` or `macos`. None on a pass read from CI and before #726 |
| `elapsed_ms` | harness | From the start of the run to the write |
| `checkout_ms` | `tests`, `smoke`, `fits`, `review`, `tidy` | Of that, the fresh checkout; not on a carried review |
| `profile` | `diff`, `tests`, `smoke`, `fits`, `review`, `merge_verdict`, `plan` | The base profile's sha256 (plus `diff`'s measures and stack base, a `changed` run's merge base, `fits`' `base`, or a digest of `not_run`); on the last three the pipeline's hash (`review` folds in the required lenses) |
| `profile_base` | `diff`, `tests`, `smoke`, `fits` | `{ref, commit}` the profile was read at |
| `evidence_ref` | `diff`, `tests`, `smoke`, `fits` | The file list, a JSON object per line; or the git status, then each command's output |
| `base` | `diff`, `review`, `explain`, `fits` | `diff`: the ref measured against, else `base_sha`; `fits`: the base's commit on GitHub, merged with `head_sha`; the others: the merge base |
| `diff_cut` | `review`, `tidy`, `explain` | Sessions saw only the first 128 KiB |
| `uncounted_files`, `asset_files` | `diff`, `review` | Files git counts no lines of: but the `[assets]` ones, and those |
| `files`, `added`, `removed` | `diff` | Totals over every file |
| `code_lines`, `removed_code` | `diff` | Lines added, and removed, in code files but tests; before #292 `code_lines` was their sum |
| `test_lines` | `diff` | Added plus removed in `[size] tests` files |
| `changes_code` | `diff` | A code file changed, tests included |
| `files_truncated` | `diff` | Only the list's end was kept |
| `tests_carried_from`, `smoke_carried_from` | `diff` | The earlier commit whose pass stands: code changed since only in comments (for smoke, or in tests) |
| `ui_files`, `captures_carried_from` | `diff` | With `[ui]`: their count; the commit whose captures still show them |
| `smoke_failed_before` | `diff` | The newest commit before the lane's work whose smoke ran to the end and failed |
| `tests_left_to_ci` | `diff` | `{from, jobs}` on a clean merge of the base alone, in a lane that changes nothing in `.github/`, `.config/` or `[ci] config`, and not on a Mac that runs a suite of `[tests]`: the commit before it, whose tests passed, and the `[ci] tests` jobs that must pass here |
| `test_changes`, `test_changes_list`, `test_changes_truncated` | `diff` | To the base's tests: the count, the first 30 `{kind, path, line, name, reason}`, whether more |
| `risk` | `diff` | `{tier, why, orchestrator}`: the tier, why, the highest an orchestrator acts on; with `[standing_merge]`, `standing.one_way`, an owner's path |
| `required_reviews`, `deploy_order` | `diff` | The `[[review.required]]` names and `[[deploy]]` orders it calls for |
| `result` | `tests`, `smoke`, `cases`, `fits` | `pass` or `fail`; on `cases`, `fail` when sent back; on `fits` also `conflict`, with no command run. A `fits` result stands for its `head_sha` and `base` (a `fail` until `--again`), unless its last command's `exit` is null |
| `commands` | `tests`, `smoke`, `fits` | `{argv, exit, ms}` of each that ran, reruns included; `exit` null when killed or timed out |
| `suites` | `tests`, `smoke`, `fits` | The names of the suites that ran or began to; absent with none. A failed `tests` or `smoke` with one stands on its commit until a run that has it |
| `not_run` | `tests`, `smoke`, `fits` | `{name, why, needs}` (`needs` as the profile has it; none before #727) of each `[[tests.suites]]` (`[[smoke.suites]]`, `[[fits.suites]]`) this machine cannot run; absent with none. `result` is about the rest only |
| `only_suites` | `tests` | `true` on a result another machine wrote back of its one `suites` entry (#727): `machine` is that one, `profile` the base profile's sha256 there. A pass leaves the `result` of the rest as it is, a `fail` fails the commit's tests. One per commit and suite |
| `timed_out`, `output_truncated` | `tests`, `smoke`, `fits` | Past `timeout_secs`; some output not kept |
| `dirty`, `head_moved`, `status_cut`, `ignored_files` | `tests`, `smoke`, `fits` | The checkout after it: the first three fail the run, the last is a count; null after a failed command |
| `scope`, `changed_base` | `tests` | `full`, or `changed` with the merge base given to `[tests] changed` |
| `ci` | `tests` | `{pr, jobs}` on a pass read from the PR's CI, not run here: no `commands`, `profile` or `evidence_ref` |
| `unreliable` | `tests` | Tests that failed, then passed when run once more |
| `slot` | `tests`, `fits` | `{slots, wait_ms, inherited?}`: the limit, the wait, the slot it already ran in |
| `run` | claim | `{argv, exit, script}` of `--run`; `exit` null when killed or timed out; `script` the sha256 of the script's text, as stored |
| `evidence_files` | claim | `{path, sha256, bytes, truncated, redactions}` each |
| `small_change` | claim | `{from, code_lines, note}`: the last commit whose smoke passed, the code lines since, why it still holds |
| `note` | waivers | The reason, one line |
| `one_way` | `high_risk_review` | Per step no revert undoes, `no`, `yes` or `not_sure`; `unchanged`: nothing new |
| `lines` | `size_waiver` | The raised `code_lines` limit; none on the lane's own reason, which lifts no gate |
| `rounds` | `rounds_waiver` | The raised `review_rounds` limit |
| `threads` | `threads_waiver` | Unresolved threads of people it merged over |
| `plan_ref`, `estimate` | `plan` | The stored plan; the size it states, null for none |
| `cases` | `plan`, `cases` | `{id, how, why?}`, `how` `test`, `run` or `hand`; `cases` adds `shown`: `how`, or `missing` when no smoke printed `case <id>` |
| `would_meet` | `cases`, `merge_verdict` | Not proven, and a user would meet it |
| `to_owner`, `sent_back` | `cases` | What the owner checks; whether a missing case stopped `verify` (to `lean7`) |
| `decision` | `merge_verdict` | `yes` or `no` |
| `why` | `fits` | The last 40 lines of the failed command's stderr, then of its stdout, or the files in conflict; else none |
| `why`, `why_truncated`, `proven`, `not_proven` | `merge_verdict` | The review's words: `why` cut to 600 characters, each list to 20 items of 500 |
| `from_review`, `after_review` | `merge_verdict` | The review it copies; whether that review judged only an earlier commit |
| `facts`, `facts_sha256`, `smoke_declared` | `merge_verdict` | Ids of the `diff` and `review` read; digest of what they said; the base profile has `[smoke]` |
| `items` | `tidy` | None on `lean9`. This pass's: `{kind, path, line, end, text, why, was, copies, trailers}`, `kind` `cut`, `shorten` or `stale` |
| `open`, `kept`, `fixed` | `tidy` | Every pass's items now: still to do, kept (with the reason, `kept`), and a count |
| `cut`, `commit` | `tidy` | Not on `lean6`: this pass's items the harness took out, in no `open`; the commit it made of them on top of `head_sha`, absent with none. A `verify` on either commit replays the event |
| `seen`, `comments_seen` | `tidy` | Digests of the comments this pass ruled on; the count |
| `unread`, `docs_unread` | `tidy` | Comments no pass read, `<path>:<line>`; whether the docs pass missed some |
| `sessions` | `tidy` | Session rows, `[]` when none ran |
| `session` | `explain` | Its session row, when one ran |
| `text`, `error` | `explain` | `{changes, risks, look_at, merge, why}`, no gate reads it; or why there is none |
| `lenses` | `review` | A session row per lens: `lean`, the required ones, `convex`; `[]` on a recheck with no late lens |
| `verifier` | `review` | The recheck's session row with `rulings` `{key, verdict, why}` (`fixed`, `disproved` or `open`; left out when carried); null without one |
| `complete` | `review` | Every needed session but extra reviewers answered |
| `stack` | `review` | The layer below it read against, or null |
| `verdict` | `review` | `decision` to `would_meet`, as on `merge_verdict` |
| `findings` | `review`, daisy | `finding_key`, `severity`, `title`, `body` (4,000 characters; daisy's 600), `body_truncated`, `path`, `line`; below. A count on a session's `plan_check` |
| `findings[]`: `lens`, `kind` | `review` | Who raised it; what a `lean` one is about: `behaviour`, `proof`, `rule`, `test`, `comment` |
| `findings[]`: `raised_as`, `outside_fix`, `found_by`, `out_of_date` | `review` | The severity the harness changed (`question`: its yes is a bug, so now a `risk`); true on a recheck's outside the fix (from lean7 on: the change); all who found it, when an extra reviewer did; the code now, for a line in a `no_edit` file |
| `findings[]`: `lenses`, `verified` | daisy | As daisy gives them |
| `round` | `review`, `local_review` | The lane's number for it; on a `review`, only a fresh one |
| `reviewed_since`, `base_merge` | `review` | The commit the shown diff starts at; true when only a base merge came since |
| `diff_bytes`, `over_cap` | `review` | Size of the diff shown; `{code_lines, cap}` when past the cap |
| `patch_id` | `review` | Id of the lane's own diff; the same carries the review. A base merge, clean or in conflict only in the base profile's `[generated]`, keeps it |
| `rechecked_from`, `no_stands` | `review` | The fresh review whose findings it rules on; true when its no outlives settling them |
| `proof` | `review` | The `finding.updated` of the newest `wrong` label on a risk its recheck was shown |
| `verdict_from` | `review` | Only late or required lenses ran, or the stand-in a high-risk change still owed (`lenses` empty): the review whose `verdict` it keeps |
| `carried_from`, `carried_by` | `review` | No session ran: the event whose findings and rulings count; `patch_id` or `after_review` (absent on the same tree) |
| `code_lines_after_review` | `review` | Code lines changed since a session read the change; null after a rebase |
| `extra` | `review` | None when the main session did not answer. A row per extra reviewer: `reviewer`, `model` (when its command names one), `ran`, `error`, `first_error` (of a try before this one), `skipped`, `since`, `elapsed_ms`, `answer_ref`, `timed_out`, `usage`, `not_checked`, `findings` (each with `found_by`, `reason`, `status` `unconfirmed`, `confirmed` or `dropped`, and `same_as` on one that held but repeats an earlier finding, that one's `<event>/<key>`: not stored again, `dropped` when that one is waived, `confirmed` when it still blocks). On a high-risk change none of them answered on, also `claude`, with the fields of its session row |
| `extra_check` | `review` | The session row of the check of those findings |
| `job`, `review` | daisy | Daisy's job id; its `status`, `phase`, `source`, `pr_ref`, `branch`, `repo` |
| `score`, `verdict` | daisy | Daisy's, when it ran |
| `pr` | `pr_review` | The PR, when it ran |

| Session row field | Meaning |
| --- | --- |
| `lens`, `ran`, `findings` | Its name; whether it gave a valid answer; a count (of rulings on a recheck; none on `explain`) |
| `error`, `skipped` | Why it did not answer; why it was not needed (such a row has no more) |
| `bin`, `version`, `runner`, `model`, `effort` | What ran |
| `prompt_sha256`, `prompt_ref`, `answer_ref`, `evidence_truncated` | The pipeline's prompt; evidence of what was sent and answered; whether one was cut |
| `tokens`, `elapsed_ms`, `files_read_outside_diff` | Its tokens (`cost_usd` before #337), time, and files read beyond the change |
| `used_up` | `{account, error, answer_ref}` of each full account tried before |
| `cost` | `convex` only: `{documents, compared}` |

Old events only: `unread_fix` and `full_send` on waivers (before #882), `quality_gate`, `kept_tests` and `review_round` (sessions, #635), `dispute_ruling`, a harness `plan_check` (since #650 `plan`, with its fields; it was `skipped` for `no_session`), a waived or overturned one, and the fields of the pipelines gone with #647 and #648.

## Folded rows

| Table | Rule |
| --- | --- |
| `lanes` | One row per lane. `status` is one of the wire statuses, `phase` the `to` of the newest `phase.entered`, `head_event_id` the newest event of any kind. One item per `(spec_id, lane_key, lane_pos)`. |
| `specs`, `spec_versions` | A spec's head, and each version's body. |
| `spec_keys` | The slice keys of each spec's head version. |
| `gate_results` | One row per `(lane_id, gate, head_sha)`: the newest `check.finished`. `gate` is its `check`, `status` its `outcome`. |
| `findings` | One row per `(check_event_id, finding_key)`, with the status of its newest `finding.updated`. |
| `queue_items` | One row per queued key. `lane.claimed` takes out the item of the lane's `source_id`. |
| `queue_limits` | One row per limit. `repo` is empty for the machine. |
| `queue_repos` | One row per repo at `auto`. |
| `queue_stops` | `paused` (a pause of the machine) and `start` (nothing can start, until the next `queue.started`). |
| `orchestrators` | One row per repo at `watch` or `auto`. `session` is null between two sessions. |

A handoff is a `lane.handed_off`, or a `phase.entered` that carries `handoff`.

## Reserved

The write refuses these kinds.

| Kind | From |
| --- | --- |
| `session.started`, `turn.finished`, `session.exited`, `tool.started`, `tool.finished`, `permission.denied` | [R4](research/r4-agent-cli-integration.md) |
| `agent.stalled`, `agent.blocked`, `agent.killed` | [R8](research/r8-process-terminal-runtime.md) |
| `reservation.written`, `intent.granted`, `intent.denied`, `path.released`, `seam.published`, `seam.acked`, `seam.rejected`, `message.sent`, `stack.rebased`, `stack.layer_opened` | [R9](research/r9-coordination-between-lanes.md) |
| `evidence.recorded`, `escape.judged`, `price.published`, `pr.commit`, `pr.threads_observed`, `issue.opened`, `guard.blocked` | [R11](research/r11-observability-cost-metrics.md) |
| `question.opened` | [R12](research/r12-interfaces-and-attention.md) |
| `human.merge_yes` | [R10](research/r10-verification-review-layer.md) |

Reserved `check.finished` values, from R10: `verification`, `commit_classified`, `ci_snapshot`,
`threads_snapshot`, `pr_snapshot`, `brief`, `decision_list`.

## Replaced names

The research uses the old ones.

| Old name | Now |
| --- | --- |
| `gate.recorded` | `check.finished`, folded into `gate_results` |
| `review.finished` | `check.finished` with `check` `local_review` or `pr_review` |
| `finding.opened`, `finding.recorded` | `findings[]` on `check.finished`, then `finding.updated` |
| `lane.status_changed` | `lane.updated` (`changed.status`), or `phase.entered` on a gated move |
| `diff_measured` | `check.finished` with `check` `diff` |
| `handoff.recorded` | `lane.handed_off`, or `phase.entered` on a gated handoff |
