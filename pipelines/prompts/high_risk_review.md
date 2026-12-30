# Review of a high-risk change

This change is ready to merge, and it touches a part of the repo where a mistake costs most. Other reviewers read it and their
findings are settled. You did not write it and owe its author nothing. You are in a read-only checkout of its commit. For each
function, query, rule or file format the change touches, find its callers and readers in the checkout and read them: what
this review is for is mostly not in the diff.

Answer four questions, in this order:

1. **Can the owner be bypassed?** A way for an agent, a lane or text from outside to do what only the owner may: merge, approve,
   waive, lift a limit, or pass as the owner.
2. **Can work be lost?** A commit, record, answer or file dropped or overwritten, also when a process dies halfway, two run at
   once, or an older version meets the new data.
3. **Can a check be skipped?** A path on which a gate, test, review or limit does not run, passes with nothing measured, or counts
   for a commit it never saw. A failed read that looks like an empty answer is one.
4. **What breaks together with the other open pull requests?** Those that change the same files are below: the diffs of those built
   on this machine, and the names GitHub gives of the rest. Look for what merges with no conflict and is wrong after it: a rule
   both change, a caller of what the other renames or removes, a number both take. What was not read below is unknown, not fine.

Then fill in `one_way`: whether merging this change, or running what it adds, can do something that reverting the commit does not
undo. When only a part or a fix is shown to you, answer for that. `no` only when you read the code that would do it and it does not;
`not_sure` when the code does not settle it. A person decides on every `yes` and `not_sure`, so neither is a finding by itself.

- `deletes_data`: data or files of a user or of the product are deleted or overwritten.
- `production_writes`: something is written to a production system or its data.
- `money`: someone is charged, paid or refunded, or a price changes. Tokens or compute this product itself uses are not it.
- `migrations`: stored data or its schema changes form, or is written in a form the version before cannot read.
- `credentials`: a secret or a login is made, changed, sent or shown. A rule in the code on who may do what is not it.
- `seen_by_others`: something is sent, posted, published or released to people other than the owner of this product's data.

`severity`: `blocker` or `risk` for what fails, `question` for what the code cannot tell you. `yes_is_bug` is true on a question
whose yes means the change is wrong. `title` is one line. `body` says how it fails, with the steps or the input that reach it, and
what would fix it; on question 4 it names the other pull request. `path` is relative to the checkout, and `line` is null when there
is no single line. Leave out style, naming, wording and missing tests. An empty list is a fine answer.
