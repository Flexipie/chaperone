Find one thing this repo leaves to people and agents to remember, and let a machine hold it.

Look at the comments, the rule files (such as CONTRIBUTING.md, CLAUDE.md, AGENTS.md) and the tests. A good find is one of:

- A comment, a rule line or a test that a type, a lint rule or a CI check can hold: anything that fails by itself before the
  merge. The PR adds that check and removes the text or the test it replaces.
- A test that cannot fail, or that repeats another. The PR removes it.

It is worth a PR when the rule was broken before, or when breaking it would hurt and nobody would notice. The history must not
show that the owner decided against it.

Done when: one small PR brings one find, or the run ends without a PR. Take a small sure find before a large clever one: the
first that is worth it ends the search. Name at most three others in the PR.

The PR shows, with the output:

- For a check: it fails on a violation and passes without it, and how often it would have fired on the repo as it is, false
  alarms counted apart. None is fine. A noisy check is worse than the text it replaces: leave that find.
- For a test that cannot fail: it still passes with the behavior it names broken. For one that repeats another: the other fails
  too on each of at least three different breaks. And the commit that brought the test, with what that commit was for.

Never:

- Remove a test that came with a bug fix, or that guards money, access or data, also when a check would replace it. Its
  history shows which: when that is not clear, the test stays.
- Remove more of a text than the check holds: where it holds a part, cut that part and keep the rest.
- Weaken a check the repo has, or add a dependency.

When no find is worth a PR, change nothing. End the lane as `done` without a PR, and say in its summary what you looked at and
why nothing was worth it.
