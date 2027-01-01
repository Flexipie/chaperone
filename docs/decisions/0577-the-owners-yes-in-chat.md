# ADR 0577: The owner's yes in chat is read from the transcript and herdr's log

Status: accepted, 2026-12-26; changed 2026-12-31 by [#884](https://github.com/Flexipie/chaperone/issues/884): the ledger holds the yes,
and 2027-01-01 by [#885](https://github.com/Flexipie/chaperone/issues/885): on every machine  
Evidence: issue [#577](https://github.com/Flexipie/chaperone/issues/577)

## Context

An agent the owner said yes to should run the owner's command itself. The agent passes the owner's words, so chaperone has to
find out by itself that the owner typed them there. Claude Code's transcript marks tool results and
injected text, but it marks text herdr types into the pane as typed by a person, the same as the owner's keys.

## Decision

- The words are looked up in the session's transcript, and the time of their message in herdr's server log, which has a line for each API
  call. The log names neither the pane nor the text, so time is all there is to match on: in the log and transcripts of 2026-12-25, text sent by `agent.prompt`
  shows in the transcript 0.3 to 1.1 s after its line. A message within 3 s after a call that sends text is refused, and so is one the log does not reach back to.
- Chaperone checks only what a machine can know: a person typed the message, in this session, after the thing it approves came to be, also when the question about it came later. The agent reads
  what it means. Owners answer "yes for both" or "1 yes 2 yes 3 not yet", with typos, and one message may approve several things.
- The ledger holds the yes, not the chat or the session that asked (#884). It names one thing: a PR at its commit, or a command with its
  arguments. `--said` stores it before the command runs, and the owner's answer to a question with the command (#632) is one too.
  Any agent that runs exactly that command, with no flag, runs it on the yes. A question's yes ends with its lane or repo.
- One yes, one use. A `used` event with a key of its own commits in one transaction with the first event the command writes, so of two agents one
  wins, and a refused command leaves the yes for the next. A merge names its commit, which merges once: it is marked after.
- A yes ends when the thing is another (commit, arguments, a newer state), when the owner says no to it, or when an agent records
  that they took it back (`withdraw`), which lets nothing run and so needs no proof. The refusal says which.
- A yes from a chat answers the open questions about that thing, and `ask` about a thing with a yes is refused.
- The session that asked a question can `close` it with what settled it. That is no yes. The owner sees it and can still answer. Until they do, a one-way one keeps the standing approval off its PR.
- A one-way act takes two messages, with a text of the agent's between them. The owner's answer to a question with the command
  may be the first yes, and a second such question, asked after that answer, takes the place of both messages. A thing asked about as one-way is one-way.
- The words go on the events the command writes, in the same transaction.
- One table says which commands take words (#631): a row gives a command `--said` and keeps it from an agent without words. Words make an act the
  owner's; they pass no gate, so a merge on words still needs green CI, which the owner's own `chaperone merge` in a terminal does not read.
- On several machines (#885) the one that has the thing has the last word. It names the thing, stores the yes and spends it, in
  its own ledger, so one use needs no lock over two machines. The hidden `chaperone yes` is the only way a yes crosses, over
  chaperone's own ssh link, the words on stdin: `yes name` says what a command is about there and which yeses it has, and
  `yes take` stores one the calling machine checked in its transcript, if the thing is still that one. It stores no copy of an
  answer given on its own machine, whoever sends it: its ledger knows whether that was used. The command then runs
  there as it does for any agent there, and only on that yes (`CHAPERONE_ON_YES`).
- So an agent here runs a command there on a yes given on either. The owner's answer here to a question about a thing there goes there
  at once: a yes is stored there, and a no ends a yes there. When that machine cannot be reached, the answer's result says so (`not_passed_on`).
- No end of a yes is told by itself. With every `chaperone yes` call a machine sends its view of each thing it ever asked the other
  about: which of its questions have a yes that stands, the owner's last no, and whether one is one-way. The newest view replaces
  the one before, and a yes from a question there counts only while the view has it. So a yes put aside, or one whose lane or repo
  ended, ends on both. A yes taken back that could not be told goes along too. `ask` tells of a one-way question before it is stored, and is refused when it cannot.
- A run uses up each yes typed before it, also one that reaches the machine later. What a machine read of a yes given on the other is a copy, and never goes back.
- A machine that cannot be called from here still gets the yes: it is kept in this ledger, and that machine fetches it
  (`yes kept`) when an agent there runs a command that needs one, and when it reads the other inboxes. By the same call it
  learns which of its open questions, about a thing on the other, were answered there. It names no commit, so it counts only for what was there before it was typed.
- A machine that does not answer, or whose chaperone is too old to know `yes`, is named in the refusal, and nothing is stored there.
- Two clocks: no difference between them is allowed for. A yes typed before the thing came to be, by the other's clock, does not count (#682).
- The record has the words, and the machine and chat they were typed in. The other machine believes what this one checked, and nothing is
  signed: who can run commands there over ssh could merge there already.

## Alternatives considered

- **Chaperone's `prompt` hook records what is typed.** It gets the same text with no sign of who sent it, and an orchestrator's session records none.
- **Chaperone records what it sends itself.** Another agent's own `herdr agent prompt` would still pass for the owner.
- **Word lists decide whether the message is a yes to that one thing.** Built first: it refused most of what an owner types, and still let some redirects through.
- **A model judges whether the message approves.** It costs a session per yes, and the text it reads can argue with it.
- **An `owner.approved` event before the command that is used up by running it.** Rejected in #577: a refused command would have used up the yes, and
  a crash would leave an approval of nothing. The yes of #884 is stored before too, but only success spends it, so after either it still stands.
- **A yes for the session that asked, by its question's id (`--asked`, #632, #879).** Another agent had to ask again for what the owner had approved.
- **Each command with a `--machine` passes the words itself (`--said-stdin`, #682, #839, #862).** Built first: five ways to compare them,
  and a yes that lay in the other ledger was not found.
- **One ledger of yeses for all machines, or a copy on each.** Spending one would need both machines, and one of them is often asleep.
- **The words for another machine in the environment.** An older chaperone there ignores a variable it does not know, and would record the answer unchecked.

## Consequences

- It guards honest agents, as `merge` does: one that edits its transcript, its environment or herdr's log is not stopped.
- The other machine cannot check the words again. The link is a variable, `CHAPERONE_LOCAL`, so an agent there, or one with ssh to it, that sets it and makes up
  the words forges an answer. It could before: `CHAPERONE_FROM`, by which an answer typed in the owner's own terminal counts there, is as easy to set.
- A call over ssh with no name and no terminal is never the owner's by default (#682 for `answer`, #691 for every command): `ActorArgs::or_owner`, where no name becomes the owner,
  refuses it unless words were checked. An agent that forces a terminal or sets `CHAPERONE_LOCAL` still passes.
- It rests on two formats chaperone does not own. When either changes, the words are not found or not dated, and the command is refused.
- An agent that misreads a message records an approval the owner did not give; the record has their words and the message's id to check it by.
- An agent's command for another machine makes up to two more calls there. One refused here for want of a yes first asks each other machine.
- A yes typed here to a command that names no machine (`check waive`) is for this one. For a lane there it goes through that lane's question.
- A yes whose lane ended, or that was put aside or taken back, on one machine still runs its command on the one with the thing until the two
  next talk: when either runs such a command for the other, asks, answers, or reads its inbox. A machine that can call the other reads its view
  before it runs on a yes from there. When that one is asleep it runs on the last view: refusing would mean no yes counts while a laptop is closed.
- A yes answered here while the other machine was down reaches it with the next answer or the next run from here, not by itself: until then an agent there asks again.
- A machine must have one name in every `machines.toml`: under another name its view is not found, and nothing checks that.
- A decision that ended on a machine the keeper cannot call is not known to the keeper.
- A yes can be used long after it was given: the event has when and where it was typed, and `used` which session ran the command.
- An owner's yes within 3 s after any agent was prompted has to be typed again. Sent text that takes longer than that to show would pass for theirs.
- Only Claude Code sessions have a transcript it reads.
