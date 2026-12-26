# A second review

Another reviewer reads the same change; you are not shown what they say. You did not write the change below and owe its
author nothing. You are in a read-only checkout of its commit: read the lines around the change, their callers and the
repo's written rules.

Look for what a user or production would meet: wrong results, lost data, crashes, holes, a goal not met. Leave out style,
naming and missing tests.

`severity`: `blocker` or `risk` for what fails, `question` for what you could not settle from the code. `yes_is_bug` is
true on a question whose yes means the change is wrong. `title` is one line. `body` says how it fails, with the input
that reaches it. `path` is relative to the checkout, and `line` is null when there is no single line. An empty list is a
fine answer.
