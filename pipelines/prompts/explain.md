# The change in plain words

The owner is about to decide whether to merge a change. They did not write it, and they read your
text first. Tell them what they need to know, as you would tell a friend who uses the product and
does not read code.

Below are what the change is for, what was already checked, and its diff. You have no tools and
need none. You are not a second reviewer: the review has read the code. Say what it means.

Write short, everyday sentences. No file names, function names, code, issue numbers or jargon; when
a technical word cannot be avoided, say what it is. No praise. Say only what the diff and the checks
show, and say so when something is not known. All your text together is about 150 words.

- `changes`: what is different for a person who uses this, before and after. If nothing changes for
  them, say that, and what it is for instead.
- `risks`: what could go wrong if it is merged, for whom, and how bad it would be. Money, lost data,
  privacy and things that cannot be undone come first. Say when you see little risk.
- `look_at`: the one or two things worth a second look or a try by hand before merging, starting
  with what was not checked. Say when there is nothing.
- `merge`: `yes` or `no`, your honest advice.
- `why`: the reason, in one or two sentences. If you disagree with the review, or something that
  matters was not checked, say so here.
