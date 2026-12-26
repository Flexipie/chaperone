# ADR 0585: Extra reviewers run in bwrap, beside the pipeline's lenses

Status: accepted, 2026-12-25  
Evidence: issue [#585](https://github.com/Flexipie/chaperone/issues/585); real runs of `cursor-agent` 2026.12.23 and
`agy` inside `bwrap` 0.9.0 on a made-up sample, 2026-12-25

## Context

A second opinion from another tool's model is worth having only if it cannot hurt: it may not write, run commands, read
secrets, hold `verify` up or change its verdict. The tools' own read-only modes were tried first:

- `cursor-agent --mode ask` still offers a shell, web fetch, web search and subagents. Deny rules in its
  `cli-config.json` refused each of them, a subagent's shell too. Its `--sandbox enabled` does not start inside `bwrap`.
- `agy` under deny rules still searched the web. As a custom agent whose `tools` is `[read_file]`, it had no shell,
  write, search or subagent tool. A path that is not in its allow list is refused, and that ends its answer.
- Both run the hooks of the folder they start in (`.cursor/hooks.json`, `.agents/hooks.json`), so a pull request could
  run commands in its own review. Started in an empty folder, neither did.
- Both report tokens. How a used-up account reads was not seen; it is a failure like any other, shown in the tool's words.

## Decision

- Each tool runs in `bwrap` with its rules written by Chaperone, started in an empty folder, the checkout read-only at
  `/repo`. Where `bwrap` does not work the tool is not run, and the result says so.
- They are no lenses: no pipeline, hash or gate knows them. What they find is in the review event's own `extra`, never in
  `findings`, so it cannot block, whatever severity it claims. Since [ADR 0586](0586-extra-check.md) one the harness's
  own reviewer confirms is a finding too.
- They get 180 s after the main review, on a lane's first full review only.
- `agy` runs at `--effort low` (#614, below).
- One with no answer in its last three runs on a machine is skipped there for a day, then tried once (#614). An error at the
  start counts as no answer. What a stopped one printed is kept as evidence.

## Why `agy` did not answer (#614)

It answered none of its first six real reviews, each stopped after 290 to 339 s. Run on 2026-12-26 (`agy` 1.6.4) with the
harness's own command on two merged diffs of this repo, it neither hung nor waited for a login or a permission: at its default
effort it goes on reading files and thinking, up to 126 s in one turn.

| Diff | Where | Effort | Answer |
| --- | --- | --- | --- |
| #611, 106 KB | `bwrap` | default | none in 600 s (25 turns, 59 files read) |
| #611, 106 KB | no `bwrap` | default | none in 420 s |
| #611, 106 KB | `bwrap` | medium | 296 s, and none in 240 s on a second run |
| #611, 106 KB | `bwrap` | low | 94 s, 71 s |
| #611, 106 KB | no `bwrap` | low | 104 s |
| #608, 44 KB | `bwrap` | low | 69 s |

Low is the only effort that fits the wait. How much it finds beside the default is not measured.

## Alternatives considered

- **Lenses of the pipeline.** A lens that fails makes the review incomplete, which is what an extra one must never do.
- **Findings in `findings`, marked unconfirmed.** Every gate, count and page that reads the table would need to leave
  them out, and one that forgot would block a lane.
- **The tool's own read-only mode alone.** See above: it does not hold.

## Consequences

- `bwrap` cannot allow one host alone. No network but the model's rests on the tool having no shell and no web tool, so
  a new tool, or a big update of one, needs the same tries again before it is listed in `extra.rs`.
- `/etc`, `/usr` and `/opt` are readable inside, with the caller's rights.
- A login that is renewed inside the sandbox is not written back.
