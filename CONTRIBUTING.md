# Contributing

Thanks for taking a look. Bug reports, ideas and pull requests are all welcome.
For anything bigger than a small fix, open an issue first so we can agree on
the shape of it before you spend the time.

## Getting set up

You need a recent stable Rust and nothing else.

```sh
cargo test                          # unit tests, plus end-to-end tests of the real binary
cargo clippy --all-targets -- -D warnings
cargo fmt
sh scripts/test-install.sh          # runs install.sh against a local build
```

The end-to-end tests run the binary inside a throwaway home directory with a
fake `curl` on the PATH, so they never touch your real Claude Code settings or
the network. When you try things by hand, do the same: set `HOME` to a scratch
directory first, or you'll be writing to your own ledger.

To see a change in the status line without Claude Code, pipe a payload in:

```sh
cargo build
echo '{"cost":{"total_cost_usd":0.42},"context_window":{"remaining_percentage":47}}' \
  | HOME=/tmp/scratch ./target/debug/track-usage statusline
```

## How the code is laid out

| File | What lives there |
| --- | --- |
| `src/statusline.rs` | The command Claude Code runs. Read, record, print, exit. |
| `src/payload.rs` | Forgiving parser for the JSON Claude Code sends. |
| `src/ledger.rs` | The remembered state: burn rate, spend, time-to-limit. |
| `src/render.rs` | Turns everything into the one line. Pure functions. |
| `src/rates.rs` | Exchange rates, fetched in the background. |
| `src/install.rs` | Editing `settings.json` without disturbing it. |
| `src/tui.rs`, `src/term.rs` | The control panel and the bit of terminal handling it needs. |
| `tests/` | End-to-end tests, including one that drives the panel through a pty. |

## The rules the code lives by

These are what make it pleasant to have at the bottom of your screen all day.
A change that breaks one needs a very good reason.

**A render never blocks and never fails.** It runs every few seconds in every
open session. It exits 0 with no output on stderr, whatever it's fed, because
Claude Code blanks the status line otherwise. Locks are tried, never waited
on. Files are replaced whole, by rename.

**A render never touches the network.** Exchange rates are fetched by a
separate, detached run of the binary. In US dollars there are no network
requests at all.

**One thread, no daemon.** Nothing keeps running when Claude Code isn't. Please
don't add an async runtime, a thread pool, or a dependency that brings one.

**Don't guess at money.** Cost figures come from Claude Code. There is
deliberately no table of model prices in here to drift out of date.

**Leave people's files as you found them.** `settings.json` belongs to the
user. We change one key, keep the rest byte for byte, and can always put the
old value back.

## Pictures in the README

They're generated from the binary's real output:

```sh
cargo build --release && python3 scripts/screenshots.py
```

Run that if your change affects how the line or the panel looks.

## Releasing

Bump the version in `Cargo.toml`, add a section to `CHANGELOG.md`, and push a
tag like `v0.2.0`. The release workflow builds the four binaries, publishes
them, and then installs from the new release on Linux and macOS runners to
prove the one-line installer still works.
