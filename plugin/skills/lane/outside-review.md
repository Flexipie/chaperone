# The outside PR review

For a base profile whose `[review]` has `daisy = true`, on a machine with `/Applications/daisy.app/Contents/MacOS/daisy-cli`. With
no such file, skip this.

Once verify's `hand_off` says it waits for CI on a new push, in the background:
`daisy-cli reviews wait --pr <owner/repo#N> --timeout-secs 1200`. A push that only fixes this review's findings waits for no new one.
- `done` true, status `reviewed` or `posted`: `chaperone reviews record --work <N> --job <job_id>`.
- Exit 5, status `failed` or `cancelled`, or `done` false at the timeout: `chaperone reviews record --work <N> --none "<why, and the
  job if one>"`.

Every finding needs an outcome before ready; `chaperone finding list --work <N>` shows each one's event and key. Fix each a user or
production would meet (hand off `active`, commit, 5, 6), then `chaperone finding label <event> <key> --outcome fixed --commit <sha> --reason
"<one line>"`. Any other gets `wrong`, `intentional` or `did_not_matter`. Once the rounds are spent, each still open gets
`intentional` with the reason `fix rounds spent`, but never one on a comment or doc: fix it, or say why it is wrong. Then
`pr open` again, so that the body shows them. The orchestrator does not send these findings back.
