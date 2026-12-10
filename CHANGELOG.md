# Changelog

Notable changes to track-usage, newest first.

## [0.2.2] - 2026-12-10

- When a limit was reset early, the status line no longer flips between the
  old and new figures. Open sessions that hadn't heard from the API since the
  reset kept reporting the old number, and it was believed because it was
  higher. Now only a session that has just had a reply can move a limit that
  has gone down.
- Idle sessions were sometimes taken for busy ones because their cost was
  compared at more precision than the ledger keeps. That let their stale
  numbers through, and set off transcript scans that weren't needed.

## [0.2.1] - 2026-12-10

- `track-usage doctor` shows today's spend in your own currency, like
  everything else does.

## [0.2.0] - 2026-12-10

Burn rate and spend are now worked out from Claude Code's transcripts instead
of from what each open session happened to report.

- They cover everything: subagents, background workflows, sessions that never
  drew a status line, and usage from before track-usage was installed.
- Requests are counted once however many times a transcript repeats them, and
  calls made inside a reply, such as an advisor's, are priced at their own
  model's rate. On real sessions the result is within a percent or two of
  Claude Code's own figure.
- `track-usage report [days]` shows spend by day and by model. Daily totals
  are kept for over a year.
- Model prices come from a small table that keeps itself current. A scheduled
  job checks Anthropic's published prices daily against a second source, and
  installed copies fetch the result about once a day.
  `track-usage set price-updates off` turns that off.
- A model with no price yet is left out and the figure marked with a `+`.
- `track-usage doctor` compares the estimates with the cost Claude Code
  reports for your sessions, and warns if they drift apart.
- Amounts of a thousand or more are written with a separator: `$1,234.50`.

The session cost panel still shows Claude Code's own figure.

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

[0.2.1]: https://github.com/scotej/track-usage/releases/tag/v0.2.1
[0.2.0]: https://github.com/scotej/track-usage/releases/tag/v0.2.0
[0.1.1]: https://github.com/scotej/track-usage/releases/tag/v0.1.1
[0.1.0]: https://github.com/scotej/track-usage/releases/tag/v0.1.0
