# `spec`

`spec create`: write, `--dry-run`.

`spec get`: read.

`spec list`: read. Hidden.

`spec update`: write, `--dry-run`.

`spec approve`: write, `--dry-run`.

`spec decide`: write, `--dry-run`. In the body, an `A:` in the question is written `A\:` (one that has
backslashes gets one more), as the first ` A:` of the line starts the answer. `decisions` in `spec get` has it
as given. A decision written into the body by hand needs the same.
