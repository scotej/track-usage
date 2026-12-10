# Installing track-usage, for coding agents

If someone has asked you to install track-usage, this page is for you. It's
meant to be followed top to bottom. Every command here runs without prompts
and is safe to run more than once.

track-usage is a status line for Claude Code. It runs on macOS and Linux
(arm64 and x86_64). There's no native Windows build.

## 1. Install it

```sh
curl -fsSL https://raw.githubusercontent.com/scotej/track-usage/main/install.sh | sh
```

No sudo is needed. The script is short, so read it first if you or the person
would like to: it's the URL above. It:

- downloads the binary for this machine to `~/.local/bin/track-usage` and
  verifies its checksum
- sets `statusLine` in `~/.claude/settings.json` (or in `$CLAUDE_CONFIG_DIR`
  if that's set) to run it, refreshing every 15 seconds, and leaves every
  other setting untouched
- saves any status line that was already there, so it can be restored later

Don't edit `settings.json` yourself. If you ever need to redo the hook, run
`~/.local/bin/track-usage install`.

## 2. Check that it worked

```sh
~/.local/bin/track-usage doctor
```

It exits 0 when everything is wired up, and each line it prints starts with
`✓`. A line starting with `!` is a warning, not a failure. The usual one says
`~/.local/bin` isn't on the PATH. The status line works regardless, but the
person will want to run `track-usage` by name, so pass on the line the
installer printed for adding it. Until that's done, write
`~/.local/bin/track-usage` wherever this page says `track-usage`.

## 3. Ask about currency

Costs show in US dollars by default. Once it's installed, ask the person which
currency they'd like, then set it by its three-letter code:

```sh
~/.local/bin/track-usage set currency AUD
```

The command prints the exchange rate it found and what the line now looks
like. The numbers in that line are built-in samples, not the person's usage.
If they're happy with dollars, skip this.

## 4. Tell them what happened

Let them know that:

- the status line appears in Claude Code within a few seconds, or in the next
  session they start
- running `track-usage` in their own terminal opens a control panel where they
  can choose panels, reorder them and change the currency
- if there was a status line before, it was saved, and `track-usage uninstall`
  brings it back

## Changing settings for them

The control panel needs a real terminal, so from your shell use `set`. Running
`track-usage` with no arguments there prints the current settings rather than
opening anything.

| Setting | Values |
| --- | --- |
| `panels` | comma-separated, in display order: `dir`, `model`, `context`, `5h`, `7d`, `burn`, `cost`, `spend` |
| `currency` | any currency code, such as `USD`, `EUR`, `AUD`, `JPY` |
| `limits` | `left` or `used` |
| `spend-period` | `today`, `week` or `month` |
| `burn-window` | `15`, `30` or `60` (minutes) |
| `path` | `full`, `short` or `name` |
| `separator` | `pipe`, `dot`, `slash` or `space` |
| `price-updates` | `on` or `off`: whether to fetch current model prices about once a day |

```sh
track-usage set panels dir,context,5h,7d,burn,cost
track-usage get            # show every setting
track-usage preview        # print a sample line with the current settings
track-usage report 7       # spend by day and by model, from their transcripts
track-usage reset          # back to the defaults
```

A bad value exits with status 2 and a message saying what is accepted. Nothing
is changed when that happens. Settings are kept in
`~/.config/track-usage/config.json`, but use the commands rather than editing
the file.

## If something goes wrong

**The installer says `settings.json` isn't valid JSON.** It has left the file
alone. Show the person the problem, fix the JSON with their say-so, then run
`~/.local/bin/track-usage install`.

**There's no build for this machine.** With a Rust toolchain you can build it:

```sh
cargo install --git https://github.com/scotej/track-usage
track-usage install
```

**The download fails.** The installer needs to reach `github.com`. To use a
specific release, set `TRACK_USAGE_VERSION=v0.1.0`. To put the binary somewhere
other than `~/.local/bin`, set `TRACK_USAGE_BIN_DIR`.

**Amounts are still in dollars after choosing another currency.** The exchange
rate hasn't been fetched yet, which needs `curl` and a network connection.
`track-usage doctor` says whether a rate is cached.

## Removing it

```sh
track-usage uninstall
```

This restores the previous status line if there was one, then deletes the
settings, everything it has recorded and the binary.
