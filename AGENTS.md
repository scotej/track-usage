# Notes for agents

**Asked to install track-usage for someone?** Follow [INSTALL.md](INSTALL.md).
It's written for you: non-interactive steps, each with a check.

**Asked to change the code?** Read [CONTRIBUTING.md](CONTRIBUTING.md) first.
The section called "The rules the code lives by" is not optional, and two
things in particular catch agents out:

- Never run the binary against the real home directory while testing. It
  writes a ledger and can rewrite `~/.claude/settings.json`. Set `HOME` to a
  scratch directory, the way the tests in `tests/common/mod.rs` do.
- `track-usage` with no arguments opens a full-screen panel and needs a real
  terminal. From a tool shell, use `track-usage get`, `set` and `preview`, or
  `track-usage __frame 100x30` to print one frame of the panel as text.

Before you call a change done, run `cargo fmt`, `cargo clippy --all-targets --
-D warnings` and `cargo test`. If you touched `install.sh`, run
`sh scripts/test-install.sh` as well.
