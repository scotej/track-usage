<div align="center">

<img src="assets/logo.svg" width="88" height="88" alt="">

# track-usage

**A status line for Claude Code that keeps your limits, your burn rate<br>and your spend in view, in your own currency.**

[![Tests](https://img.shields.io/github/actions/workflow/status/scotej/track-usage/ci.yml?branch=main&style=flat-square&label=tests)](https://github.com/scotej/track-usage/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/scotej/track-usage?style=flat-square&color=39c5cf)](https://github.com/scotej/track-usage/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-57ab5a?style=flat-square)](LICENSE)
![macOS and Linux](https://img.shields.io/badge/macOS%20%C2%B7%20Linux-arm64%20%C2%B7%20x64-8b949e?style=flat-square)
![Built with Rust](https://img.shields.io/badge/built%20with-Rust-c69026?style=flat-square&logo=rust&logoColor=white)

[Install](#install) · [Control panel](#the-control-panel) · [What it shows](#what-it-shows) · [Reports](#reports) · [How it works](#how-it-works)

</div>

<p align="center">
  <img src="assets/statusline.svg" width="100%" alt="Two status lines. The default reads: ~/projects/atlas, ctx 47%, 5h 38% left, limit in about 51 minutes, resets in 2h00m, 7d 79% left, burn $40 an hour, $0.42. The second is customised, with different panels in Australian dollars.">
</p>

Claude Code will tell you how much of your plan is left if you stop and ask it.
track-usage keeps the answer at the bottom of the screen instead: what's left of
the 5-hour and weekly limits, when they reset, roughly when you'd run out at the
pace you're going, and what the work is costing per hour and per session.

The money side is worked out from Claude Code's own transcripts, so it covers
everything: subagents, background runs, sessions you never looked at, and the
weeks before you installed it. Model prices stay current on their own.

It's one small binary. There's no Node, Python or jq to install, nothing left
running in the background, and your usage never leaves your machine.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/scotej/track-usage/main/install.sh | sh
```

That fetches the build for your machine into `~/.local/bin`, checks it against
the release checksum, and points Claude Code's status line at it. The line
appears within a few seconds, or in your next session at the latest. If you
already had a status line, it's kept, and `track-usage uninstall` puts it back
exactly as it was. Run the same command again whenever you want to update.

It runs on macOS and Linux, on Intel and ARM. There's no native Windows build yet.

### Or have your agent do it

Paste this into Claude Code, or whichever coding agent you use:

```text
Install track-usage for me. The steps are at
https://raw.githubusercontent.com/scotej/track-usage/main/INSTALL.md
```

[INSTALL.md](INSTALL.md) is written for agents. Every step runs without
prompts, is safe to repeat, and ends with a check that says whether it worked.

<details>
<summary>Other ways to install</summary>

<br>

With a Rust toolchain:

```sh
cargo install --git https://github.com/scotej/track-usage
track-usage install
```

To pin a release or choose where the binary goes:

```sh
curl -fsSL https://raw.githubusercontent.com/scotej/track-usage/main/install.sh \
  | TRACK_USAGE_VERSION=v0.1.0 TRACK_USAGE_BIN_DIR="$HOME/bin" sh
```

Or take a binary from the [releases page](https://github.com/scotej/track-usage/releases),
put it wherever you like, and run `track-usage install` once.

</details>

## The control panel

Run `track-usage` on its own to open it.

<p align="center">
  <img src="assets/panel.svg" width="760" alt="The control panel: a live preview of the status line, a list of panels that can be switched on and off and reordered, and settings for currency, limits, spend period, burn window, path and separator.">
</p>

Arrow keys move around. Space shows or hides a panel, and shift with an arrow
moves it up or down the order. The settings underneath change with the left and
right arrows, and enter on Currency opens a searchable list. Everything saves
as you go and reaches Claude Code on its next refresh, so you can leave a
session open beside the panel and watch the line change.

Anything the panel does can be done from a command too, which is what scripts
and agents use:

```sh
track-usage set currency AUD
track-usage set panels dir,model,context,5h,7d,spend
track-usage set limits used
track-usage get
```

`track-usage help` lists every setting, and `track-usage doctor` checks that
everything is wired up, including whether its cost estimates still agree with
Claude Code's own.

## What it shows

| Panel | Looks like | What it tells you |
| --- | --- | --- |
| `dir` | `~/projects/atlas` | The folder Claude Code is working in: the full path, the last two folders, or just the name. |
| `context` | `ctx 47%` | How much of the context window is left. |
| `5h` | `5h 38% left · limit ~51m (2h00m)` | Your 5-hour limit: what's left, when you'd hit it at this pace, and the time until it resets. Reads `safe` when the reset comes first. |
| `7d` | `7d 79% left (3d11h)` | Your weekly limit and its reset. It only adds a warning if you're on pace to run out early. |
| `burn` | `burn A$60/hr` | What everything you're running is costing per hour, subagents and background work included. |
| `cost` | `A$0.64` | What this session has cost so far, by Claude Code's own count. |
| `model` | `Opus` | The model in use. Off by default. |
| `spend` | `today A$41.39` | The total across everything for today, the last 7 days or the last 30. Off by default. |

Percentages go from green to yellow to red as they run down, and you can flip
them to show what's used rather than what's left. Panels with nothing to say
stay out of the way: on an API key there are no plan limits, so `5h` and `7d`
simply don't appear. On a narrow terminal the line sheds detail, first the long
path and then the reset countdowns, rather than being cut off mid-word.

Costs can be shown in any currency with a published exchange rate. The common
ones get their proper symbol (`A$`, `€`, `¥`); the rest are written with their
code, like `CHF 12.40`.

## Reports

The same numbers are there to look back over:

```console
$ track-usage report 3
Spend from your Claude Code transcripts, at list prices

  day                  tokens          cost
  2026-12-08           212.4M        $96.18
  2026-12-09            88.0M        $41.75
  2026-12-10           143.9M        $63.02
  3 days               444.3M       $200.95

  model                tokens          cost
  claude-opus-5-5      301.2M       $118.40   59%
  claude-mythos-5-2     61.7M        $70.31   35%
  claude-sonnet-5-5     80.5M        $12.19    6%
  claude-haiku-5-5     900.1K         $0.05    0%
```

`track-usage report 30` looks back a month. Daily totals are kept for over a
year, well past the 30 days Claude Code keeps its transcripts.

## How it works

Three things feed the line.

**What Claude Code says.** Each time it redraws the status line it runs
`track-usage statusline` and pipes in a little JSON: the official rate-limit
percentages, the context window, the session's cost. Limits, context and
session cost come straight from that. A small ledger remembers the 5-hour
percentage over the last hour, which is where the time-to-limit estimate comes
from, and keeps your open sessions in step with each other: an idle session
would otherwise go on showing limits from its last reply, an hour ago.

**What the transcripts say.** Claude Code writes every exchange to a file
under `~/.claude/projects`, with the token counts for each reply. Burn rate,
spend and reports are added up from those, by a scan that runs off to the
side and only reads what's new. It takes some care to get a true total: each
reply is written several times and must be counted once; subagents write
their own files; and a reply can include calls to other models, such as an
advisor, that are billed on top at their own price and left out of the reply's
headline figures. On real sessions the result lands within a percent or two of
the cost Claude Code works out for itself. `track-usage doctor` runs that
comparison on your own sessions.

**What things cost.** Token counts become dollars through a small table of
Claude model prices. A copy is built in. A scheduled job in this repository
reads Anthropic's published prices every day, checks them against a second
independent list, and publishes nothing the two disagree on. Installed copies
pick the table up within a day, so a model released next month is priced
without you updating anything. Until a new model has a price its usage is left out and the
figure is marked with a `+`, rather than guessed at.

A render costs a few milliseconds of CPU and never waits on anything:
not on the scan, and not on the network. There are two kinds of request, both
made in the background and neither carrying anything about you. One fetches
that price table from this repository, about once a day. The other fetches
exchange rates from [Exchange Rate API](https://www.exchangerate-api.com),
twice a day, and only if you've chosen a currency other than US dollars.
`track-usage set price-updates off` stops the first.

A few things worth knowing:

- Costs are at Anthropic's list prices. On a subscription they show how hard
  you're leaning on the plan, not what you'll be billed.
- The time-to-limit estimate is a straight line through the last hour of
  usage. Bursty work makes it jumpy. Treat it as a trend.
- Everything is read and kept on your machine. Only token counts are stored,
  never what was said.

## Uninstalling

```sh
track-usage uninstall
```

This restores whatever status line you had before, and removes the settings,
everything it has recorded and the binary itself.

## Contributing

Bug reports and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md)
covers building, testing, and the handful of rules the code lives by.

## Thanks

To [ccusage](https://github.com/ccusage/ccusage), which worked out many of the
quirks in Claude Code's transcripts first, and against whose rules this
project's own reader was checked. And to [LiteLLM](https://github.com/BerriAI/litellm)
for maintaining the price list that serves as the second opinion.

## License

[MIT](LICENSE). track-usage is an independent project. It isn't affiliated with
or endorsed by Anthropic.
