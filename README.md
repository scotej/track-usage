<div align="center">

<img src="assets/logo.svg" width="88" height="88" alt="">

# track-usage

**A status line for Claude Code that keeps your limits, your burn rate<br>and your spend in view, in your own currency.**

[![Tests](https://img.shields.io/github/actions/workflow/status/scotej/track-usage/ci.yml?branch=main&style=flat-square&label=tests)](https://github.com/scotej/track-usage/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/scotej/track-usage?style=flat-square&color=39c5cf)](https://github.com/scotej/track-usage/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-57ab5a?style=flat-square)](LICENSE)
![macOS and Linux](https://img.shields.io/badge/macOS%20%C2%B7%20Linux-arm64%20%C2%B7%20x64-8b949e?style=flat-square)
![Built with Rust](https://img.shields.io/badge/built%20with-Rust-c69026?style=flat-square&logo=rust&logoColor=white)

[Install](#install) · [Control panel](#the-control-panel) · [What it shows](#what-it-shows) · [How it works](#how-it-works)

</div>

<p align="center">
  <img src="assets/statusline.svg" width="100%" alt="Two status lines. The default reads: ~/projects/atlas, ctx 47%, 5h 38% left, limit in about 51 minutes, resets in 2h00m, 7d 79% left, burn $40 an hour, $0.42. The second is customised, with different panels in Australian dollars.">
</p>

Claude Code will tell you how much of your plan is left if you stop and ask it.
track-usage keeps the answer at the bottom of the screen instead: what's left of
the 5-hour and weekly limits, when they reset, roughly when you'd run out at the
pace you're going, and what the work is costing per hour and per session.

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
everything is wired up.

## What it shows

| Panel | Looks like | What it tells you |
| --- | --- | --- |
| `dir` | `~/projects/atlas` | The folder Claude Code is working in: the full path, the last two folders, or just the name. |
| `context` | `ctx 47%` | How much of the context window is left. |
| `5h` | `5h 38% left · limit ~51m (2h00m)` | Your 5-hour limit: what's left, when you'd hit it at this pace, and the time until it resets. Reads `safe` when the reset comes first. |
| `7d` | `7d 79% left (3d11h)` | Your weekly limit and its reset. It only adds a warning if you're on pace to run out early. |
| `burn` | `burn A$60/hr` | What all your open sessions together are costing per hour. |
| `cost` | `A$0.64` | What this session has cost so far. |
| `model` | `Opus` | The model in use. Off by default. |
| `spend` | `today A$41.39` | The total across every session for today, the last 7 days or the last 30. Off by default. |

Percentages go from green to yellow to red as they run down, and you can flip
them to show what's used rather than what's left. Panels with nothing to say
stay out of the way: on an API key there are no plan limits, so `5h` and `7d`
simply don't appear. On a narrow terminal the line sheds detail, first the long
path and then the reset countdowns, rather than being cut off mid-word.

Costs can be shown in any currency with a published exchange rate. The common
ones get their proper symbol (`A$`, `€`, `¥`); the rest are written with their
code, like `CHF 12.40`.

## How it works

Each time Claude Code redraws its status line it runs `track-usage statusline`
and pipes in a small piece of JSON: the session's running cost, the official
rate-limit percentages, the context window and so on. Most of the line is that
payload, tidied up.

The parts that need a memory come from a small ledger kept in
`~/.local/state/track-usage`. Every render notes the session's cost and the
5-hour percentage. Add up how those costs have moved across all your sessions
and you have a burn rate and a daily total. Look at how the percentage has
climbed over the last hour and you have a time-to-limit estimate. Nothing reads
your transcripts, and there's no price table to go stale, because the dollar
figures are Claude Code's own.

The ledger also keeps your open sessions in step. A session only learns the
current limits when it talks to the API, so one that's been sitting idle would
otherwise go on showing numbers from an hour ago. Each status line shows the
newest reading any of your sessions has had.

A render costs a couple of milliseconds of CPU and never waits on anything.
The only network request track-usage ever makes is for exchange rates, and only
if you've chosen a currency other than US dollars: twice a day, in the
background, from the open endpoint of
[Exchange Rate API](https://www.exchangerate-api.com).

A few things worth knowing:

- Cost figures are Claude Code's estimates at API list prices. On a
  subscription they show how hard you're leaning on the plan, not what you'll
  be billed.
- Burn rate and spend count what track-usage has seen. They start from the
  moment you install it, and sessions that never draw a status line (headless
  runs, for instance) aren't included.
- The time-to-limit estimate is a straight line through the last hour of
  usage. Bursty work makes it jumpy. Treat it as a trend.

## Uninstalling

```sh
track-usage uninstall
```

This restores whatever status line you had before, and removes the settings,
the ledger and the binary itself.

## Contributing

Bug reports and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md)
covers building, testing, and the handful of rules the code lives by.

## License

[MIT](LICENSE). track-usage is an independent project. It isn't affiliated with
or endorsed by Anthropic.
