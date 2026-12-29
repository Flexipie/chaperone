Turn one written rule of this repo into a check that a machine runs.

Look at the comments, the rule files (such as CONTRIBUTING.md, CLAUDE.md, AGENTS.md) and the tests for a rule that a type, a
lint rule or a CI check could hold. Choose the one that is broken or repeated most often and is cheap to check.

Done when: one small PR adds that check and removes the text or the test it replaces. The PR shows the check failing on a
violation and passing without it.

- One rule, one PR. Leave the rest, and name what else you saw in the PR.
- Never remove a test that came with a bug fix, or that guards money, access or data.
- Add no dependency.
- When no rule is worth a check, change nothing: say what you looked at and why, and end without a PR.
