# r747: what naming the unread rule files costs a lane

December 2026, for #747. How many tokens does a lane use more when it is told which of the repo's rule
files match its files, and reads them?

Taken out again in #830: nothing showed that it helps, and agents get fewer rules and more trust.

## What Claude Code loads by itself

Read in 349 transcripts of Claude Code 2.1.358 on one machine. It writes there what it puts in the
context: `instructions` (the files loaded at the start, and again after a compaction) and `nested_memory`
(a nested `CLAUDE.md` with what it imports, or a rule file, when a `Read` or a `Bash` command such as
`cat` opens a file it is for). Both
hold the file's text, as a tool's answer does, so chaperone compares the lines of a rule file with what the
session was shown: read is nine in ten of them. A command's words are not used: a `cd`, a heredoc or a
failed read makes them say the wrong file.

## How

15 past lanes of a private repo with some 80 rule files, replayed with this change's build in a clone at
the lane's base: the plan names the files the lane's last commit changed, and the transcript is the
lane's own, cut before its first check of the diff or `verify`. "After" is not measured on a lane that
was told, it is worked out: the text plus the size of the files it says to read first, at 4 bytes a
token, read from cache again on each turn of the lane, as if it was told on its first.

## Result

| Per lane | median | highest |
| --- | --- | --- |
| Matching files not read by then | 10 | 34 |
| The text, bytes | 873 | 3,004 |
| The text and the files to read, tokens | 9,516 | 16,546 |
| New tokens before | 1.19M | 3.83M |
| New tokens added | 0.8% | 1.5% |
| Tokens read from cache before | 20.8M | 44.4M |
| Tokens read from cache added, at most | 3.8% | 7.4% |

- No lane had read all that match: each of the 15 went to its first check with some unread.
- A lane that does not read them gets the text again at each check of its plan or diff.
- One file can be large (up to 37 KB there): the first file past the 32 KiB is still named to read, the
  ones after it only by name.
- A repo with no rule files gets no text, so nothing is added.
