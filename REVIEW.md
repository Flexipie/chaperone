+++
skip = ["Cargo.lock"]
max_nits = 3
+++
# Reviewing chaperone

Chaperone is the harness that decides when a lane's work may merge. It fails when:

- a gate or check passes when it should refuse: "not run", an error or a timeout reads as a
  pass, or a lane can reach a path that skips it;
- the ledger loses, doubles or rewrites an event, or two writers race on one lane;
- text from a lane, a model, a PR or a tracker satisfies a gate or is followed as an instruction;
- a lane's own edit (its worktree, its copy of the profile or of this file) changes the rules it
  is judged by;
- a lane, the review or a smoke touches the owner's real daisy database, herdr, dotfiles or
  running lanes;
- a public interface (`docs/cli-contract.md`, `docs/cli-contract/`, `docs/events.md`, `pipelines/`) changes without
  its doc.

`Cargo.lock` is skipped: a new dependency shows in a `Cargo.toml`.

Style, naming and test shape are not findings here unless they hide one of the failures above.
