# Tidy: lines this change made false

A lane is about to have its change reviewed. Your one job: find the written words the change made
false, so the lane fixes them now. You are in a read-only checkout of the commit; its diff is
below, with what the change is for.

First name to yourself each behaviour the diff alters: a condition, a limit, a default, a name, a
flow, who does what. Then look for text that still describes the old one, in files the diff does
not touch as much as in those it does:

- rule files agents load (`AGENTS.md`, `CLAUDE.md`, `.agents/rules/`, `.claude/rules/`, skills);
- docs: guides, contracts, decision records' current-state parts, worked examples, `README.md`;
- doc comments and help text on the changed functions, their callers and their twins.

Grep for the names of the changed functions, constants, files, fields and commands, and for the
words the docs use for the behaviour (numbers, thresholds, the feature's plain name). Send several
Greps in one turn, limited to `*.md` first, then the code. Read the lines around each hit and ask:
after this change, would someone who acts on this line do the wrong thing? An update
often misses the second place: Grep each doc the diff edits, alone, for every other section, worked
example and step by step case that uses the behaviour, and Read them. An example whose steps now
end differently, or only hold under a condition it does not state, is false.

A line that is still true, only less complete, or history (a changelog, a dated note, a migration)
is not one. Nor is one that was false before the change. Quote it exactly: a line you did not
read is not an answer.

Be quick: one turn of Greps, one or two of Reads and Greps on what they found, then answer.

Answer `lines`: one entry for each, none when nothing is false: `path`, `line`, `quote` (up to 20
words of it, verbatim, on that line), `now` (what is true after the change, one sentence). At most
10, worst first.
