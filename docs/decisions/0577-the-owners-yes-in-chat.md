# ADR 0577: The owner's yes in chat is read from the transcript and herdr's log

Status: accepted, 2026-12-26  
Evidence: issue [#577](https://github.com/Flexipie/chaperone/issues/577)

## Context

An agent the owner said yes to should run the owner's command itself. The agent passes the owner's words, so chaperone has to
find out by itself that the owner typed them there. Claude Code's transcript marks tool results and
injected text, but it marks text herdr types into the pane as typed by a person, the same as the owner's keys.

## Decision

- The words are looked up in the session's transcript, and the time of their message in herdr's server log, which has a line for each API
  call. The log names neither the pane nor the text, so time is all there is to match on: in the log and transcripts of 2026-12-25, text sent by `agent.prompt`
  shows in the transcript 0.3 to 1.1 s after its line. A message within 3 s after a call that sends text is refused, and so is one the log does not reach back to.
- Chaperone checks only what a machine can know: a person typed the message, in this session, after the thing it approves came to be. The agent reads
  what it means. Owners answer "yes for both" or "1 yes 2 yes 3 not yet", with typos, and one message may approve several things.
- A one-way question takes two messages, with a text of the agent's between them. The owner's answer to a question with the command
  (#632) may be the first yes, and a second such question, asked after that answer, takes the place of both messages.
- The words go on the events the command writes, in the same transaction.
- One table says which commands take words (#631): a row gives a command `--said` and keeps it from an agent without words. Words make an act the
  owner's; they pass no gate, so a merge on words still needs green CI, which the owner's own `chaperone merge` in a terminal does not read.

## Alternatives considered

- **Chaperone's `prompt` hook records what is typed.** It gets the same text with no sign of who sent it, and an orchestrator's session records none.
- **Chaperone records what it sends itself.** Another agent's own `herdr agent prompt` would still pass for the owner.
- **Word lists decide whether the message is a yes to that one thing.** Built first: it refused most of what an owner types, and still let some redirects through.
- **A model judges whether the message approves.** It costs a session per yes, and the text it reads can argue with it.
- **An `owner.approved` event before the command.** A command refused after it would have used up the yes, and a crash between the two leaves an
  approval of something that was not done.

## Consequences

- It guards honest agents, as `merge` does: one that edits its transcript, its environment or herdr's log is not stopped.
- It rests on two formats chaperone does not own. When either changes, the words are not found or not dated, and the command is refused.
- An agent that misreads a message records an approval the owner did not give; the record has their words and the message's id to check it by.
- An owner's yes within 3 s after any agent was prompted has to be typed again. Sent text that takes longer than that to show would pass for theirs.
- Only Claude Code sessions have a transcript it reads.
