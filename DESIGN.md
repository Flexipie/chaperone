# The look of the terminal UI

`chaperone` with no command. Home (#753) has this look first; the next pages follow it. The colours, the marks with
a meaning, the large digits and the dots are in `crates/chaperone-cli/src/tui/theme.rs`.

![Home, 120 columns, dark](docs/design/home-120-dark.svg)

- **One look.** The owner sees whether anything needs them before they read a word. What counts is large, what explains
  it is one short grey line. Details are a key away, on their own page.
- **Space, not boxes.** A part starts with its name in bold in a thin line (`Ui::part`), and what else there is to say at
  the end of that line. On a screen of 32 lines or more an empty line is between the parts. Only a dialog has a border.
- **Colour never says it alone.** Yellow: it needs the owner. Green: done, or went without them. Blue: at work, or
  selected. Red: wrong. Each has a symbol or a shape of its own too: `■` and `□`, `●` `◐` `○`, `?` `✓` `!`.
- **The terminal's own 16 colours,** so its theme holds, light or dark. Words are not coloured. Grey is a shade between
  the terminal's text and its background, and plain text where the background is not known, as under mosh.
- **What is wrong gets words.** What is fine gets one grey line. What was not read is never shown as none, zero or fine:
  it says so, with the age of what is shown.
- **Large digits** are three lines of half blocks, only for the few numbers a page is about.
- **From 80 columns and 24 lines up.** A text too long ends in `…`, a list too long says how many more there are and which
  key shows them. An issue's number is never cut.
- **Every key has its click,** and both are the same act in the code.
- **A key acts on what is drawn.** An item stays in its place when a new reading comes; when it is gone, the key does
  nothing and says so. No read holds up a key: each runs in a thread of its own.

A PR that changes a page shows it at 80, 120 and 170 columns, light and dark, with made-up data, as `docs/design/` has it.
