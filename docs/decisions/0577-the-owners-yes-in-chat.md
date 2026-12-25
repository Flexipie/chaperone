# ADR 0577: The owner's yes in chat is read from the transcript and herdr's log

Status: accepted, 2026-12-26  
Evidence: issue [#577](https://github.com/Flexipie/chaperone/issues/577)

## Context

An agent the owner said yes to should run the owner's command itself. The agent passes the owner's words, so chaperone has to
find out by itself that the owner typed them there, and what they approve. Claude Code's transcript marks tool results and
injected text, but it marks text herdr types into the pane as typed by a person, the same as the owner's keys.

## Decision

- The words are looked up in the session's transcript, and the time of their message in herdr's server log, which has a line for each API
  call. In the log and transcripts of 2026-12-25, text sent by `agent.prompt` shows in the transcript 0.3 to 1.1 s after that line. A message within 10 s
  after a call that sends text to any pane is refused, and so is one the log does not reach back to.
- The message itself, or the agent's question it answers, names the thing, the act and a merge's commit. Only words on a short list may stand beside
  what is named, in the message and in the question: one with any other word is refused and the agent asks again, which costs the owner one word.
- The words go on the events the command writes, in the same transaction that checks their message was not used before.

## Alternatives considered

- **Chaperone's `prompt` hook records what is typed.** It gets the same text with no sign of who sent it, and an orchestrator's session records none.
- **Chaperone records what it sends itself.** Another agent's own `herdr agent prompt` would still pass for the owner.
- **A model judges whether the message approves.** It costs a session per yes, and the text it reads can argue with it.
- **An `owner.approved` event before the command.** A command refused after it would have used up the yes, and a crash between the two leaves an
  approval of something that was not done.

## Consequences

- It guards honest agents, as `merge` does: one that edits its transcript, its environment or herdr's log is not stopped.
- It rests on two formats chaperone does not own. When either changes, the words are not found or not dated, and the command is refused.
- An owner's yes within 10 s after any agent was prompted has to be typed again.
- Only Claude Code sessions have a transcript it reads.
