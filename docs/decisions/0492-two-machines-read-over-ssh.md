# ADR 0492: Two machines, read over ssh, never synced

Status: accepted, 2026-12-24  
Evidence: issues [#484](https://github.com/Flexipie/chaperone/issues/484) (the design) and [#492](https://github.com/Flexipie/chaperone/issues/492)

## Context

Lanes run on the owner's laptop and on a server the team shares. Each has a ledger, and their ids collide. A shell script
read the server's lanes, and answering a question there took ssh by hand.

## Decision

Each machine owns its ledger. The laptop runs the server's own `chaperone` over ssh, for reads and for writes, and shows both
machines' rows with the machine's name. The server never connects out. The last rows read are kept in a file beside the
laptop's ledger, never in it. A list shows those at once, with their age, and leaves a process behind that takes the next
reading; `--live` waits for one. A write to a server that
does not answer fails, and is not queued for later.

`machines.toml` on the laptop names the machines and the ones a repo may run on. A repo it leaves out runs on the
laptop alone, so a personal repo cannot land on the shared server by mistake.

## Alternatives considered

- **One shared or synced ledger.** The write rules (leases, one answer per question, gates) hold inside one SQLite
  transaction. Over two copies they need a consensus protocol, or lanes stop when the link does.
- **A server process with an API.** A port, its credentials and a daemon, for what ssh and the CLI's JSON already do.
- **Queue an answer until the server is back.** The question may be answered or closed by then, and the owner would have
  been told it was taken.
- **The machine list in the repo's profile.** The profile is shared with a team, and the names are the owner's own.

## Consequences

- A list never waits for the server. `inbox` waits for GitHub, 10 s at most, when a lane is in review and no answer from
  the last minute is kept (#719), and `lanes --live` and `lanes --merge-queue` wait for it too; any other opens as fast as
  the laptop's ledger alone. Its server rows are as old as the last call that read them, so the first list after a quiet
  night shows last evening's, says so, and the next one is new.
- `--live` waits up to 20 s. `CHAPERONE_LOCAL=1` reads the laptop alone.
- The two binaries may differ in version. A command the server's does not have counts as a failed read, with its message.
- Rows from the server are data: they are printed, never run here. What goes back to it is what the owner picked: an id,
  a commit, or the pane or workspace of a lane, each quoted.
- A lane there is merged by the server's own `merge` (#511), so the rules hold in one ledger. When the link drops midway
  the laptop does not know the outcome and says so; the same merge again records what GitHub has.
- A suite only a Mac can run (#727) goes the same way: the server shows it on its ready lanes, the laptop's timer offers to
  run it, and the server picks among the machines that offered and takes the result, both over the laptop's ssh. The laptop
  runs no word the server sends: a repo its `machines.toml` names, a whole commit id, and the commands of the base branch as
  GitHub has it. It does run the PR's code as the owner with no sandbox, as a lane there does. The result is taken only from
  another machine's call (`CHAPERONE_LOCAL`) as the owner, never from a session that has held the lane. Whoever has the
  owner's account on the server can still write one, as they can write the ledger.
- The captures of a UI change (#896) go that way too, with two differences. The server's lane is not ready yet: the laptop runs its
  commit before the review, as waiting for it would cost the time the review takes. And the ask carries words of the lane, which
  screen to open: the laptop checks that they are lines, and gives them to the base branch's command in a file, as data.
- A bot on the server may compare the lanes of both (#895): while one that does is on there, the laptop's timer sends its numbers, to a file beside the
  server's ledger. Of a repo that may not run there it sends no name and no text.
- A decision of the owner's (#839) is kept by one machine: one for a repo by the first other machine the repo may run on, one
  for all repos by the first `[[remote]]`, any other by the laptop. The laptop shows the server's with its own; the server
  shows only what it keeps, so one made on the laptop before #839, or before its repo was given to the server, is not seen
  there until it is recorded again: a `replace` of one is refused and says so. An agent's words for a new one are compared with
  what ended on every machine the laptop reads, so on the owner's yes it is refused while one does not answer. With two servers neither sees what the other keeps.
- The server holds no key to the laptop. Whoever can write the owner's files on the server can change what its rows say.
