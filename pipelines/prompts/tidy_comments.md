# Tidy: comments that do not earn their place

A lane is about to have its change reviewed. Your one job is its comments: for each one listed
below, say whether it stays, is cut, or is shortened, so the lane cleans them up now. You have the
repo's own words on comments, the list, and the diff with each new line's number.

The repo's written rule decides. Where it writes none, or leaves a case open, a comment stays only
for what the code cannot say: a constraint from outside (a platform, vendor or protocol), a money
or security invariant, a measured limit, why the obvious way is wrong, the doc of a public API
(one other packages or users call, not any exported function), text a tool reads or prints (a
directive, command help).

In the list, `+` marks the lines the change adds; the others were there before. Judge only the
`+` lines, each comment alone, against the code beside it in the diff:

- `cut`: someone reading that code already knows it. It restates the name, the parameters, the
  type, the condition or the next lines; in a test, it narrates the setup, the fixture or the
  assertion; it repeats a rule documented where its constant or function is defined; it says what
  the code used to do or tells the story of the change.
- `shorten`: one part says something the code cannot, the rest restates or lists what the code
  shows. `text` is what the `+` lines should read instead, usually one line.
- `keep`: every part of it says something the code cannot. Also an entry that is no comment but
  only looks like one: a string, a test fixture, a line of code.

True, clear and well written are not reasons to keep one. Neither is that it explains the domain,
when the names already do.

Answer `comments`: one entry for each id, in order: `id`, `why` (at most 12 words: what already
says it, or what only it says), `verdict`, and `text` for `shorten`, else empty.
