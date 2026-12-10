# Changelog

Notable changes to track-usage, newest first.

## [0.1.1] - 2026-12-10

- `track-usage set` and `reset` now say that the line they echo back uses
  sample numbers, so it isn't mistaken for real usage.
- When replacing an existing status line, the new entry in `settings.json` is
  written in the usual order (`type`, `command`, then the rest).
- A reading of a rate-limit window that has already ended no longer feeds the
  time-to-limit trend.
- The install guide for agents is clearer about using the full path until
  `~/.local/bin` is on the PATH.

## [0.1.0] - 2026-12-10

The first release.

- A status line for Claude Code with eight panels: working directory, model,
  context left, the 5-hour and weekly limits with their reset countdowns, burn
  rate, session cost, and spend over today, the last 7 days or the last 30.
- A time-to-limit estimate for the 5-hour window from the trend of the official
  usage percentage, and a warning on the weekly limit when you're on pace to
  run out before it resets.
- Burn rate and spend across every open session, from a local ledger of the
  costs Claude Code reports. No transcripts are read and there's no price table.
- Limits that stay current in idle sessions: every open session shows the
  newest reading any of them has received.
- Costs in any currency with a published exchange rate, fetched in the
  background at most twice a day. In US dollars there are no network requests.
- A control panel (`track-usage`) for switching panels on and off, reordering
  them and changing settings, with a live preview. The same settings are
  available to scripts through `track-usage set`.
- `track-usage install` and `uninstall`, which change only the `statusLine`
  key in Claude Code's settings and restore whatever was there before.
- A one-line installer with checksum verification, and prebuilt binaries for
  macOS and Linux on arm64 and x86_64.

[0.1.1]: https://github.com/scotej/track-usage/releases/tag/v0.1.1
[0.1.0]: https://github.com/scotej/track-usage/releases/tag/v0.1.0
