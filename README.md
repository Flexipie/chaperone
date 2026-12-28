# Chaperone (product name; repo still `harness`)

A local harness and orchestrator for running many coding agents at once: Claude Code,
Codex, Cursor and whatever comes next, each in its own lane, with the process they
follow enforced in code instead of hoped for in prompts.

Public name **Chaperone** ([ADR 0005](docs/decisions/0005-chaperone-name.md)).
**herdr** stays where you start and talk to agents; **Chaperone** is the background ledger,
gates, and lane coordination.

The Rust workspace and CI are in place (`crates/chaperone-core`, `crates/chaperone-cli`,
`crates/chaperone-fake`); the ledger and gates are being built in
milestone 1. To build and test, see [CONTRIBUTING.md](CONTRIBUTING.md) "Setup".

`chaperone` with no command opens a terminal UI (#490): the inbox of what needs you, every running lane by repo,
a lane's page, the queue, what is left on each AI account, and the PRs in GitHub's merge queues, over every machine in `machines.toml`. You answer
questions, merge, send and order work, and turn full send on or off there; `?` lists the keys. The desktop board stays removed (#309).

Planning artifacts:

- **[docs/ROADMAP.md](docs/ROADMAP.md)** — locked phases, stack, M1 metrics, herdr vs Chaperone
- [docs/VISION.md](docs/VISION.md) — goals and non-goals
- [docs/RESEARCH.md](docs/RESEARCH.md) — R1–R15 questions and links
- [docs/research/](docs/research/) — evidence notes
- [docs/decisions/](docs/decisions/) — ADRs (0001 name and license, 0002 architecture + roadmap, 0005 Chaperone name)

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for
inclusion in this work by you, as defined in the Apache-2.0 license, shall be dual
licensed as above, without any additional terms or conditions.
