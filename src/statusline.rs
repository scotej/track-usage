//! `track-usage statusline`: what Claude Code runs on every refresh.
//!
//! Read the payload, note what it says about your limits, add what the last
//! transcript scan found, print one line, exit.
//! It always exits 0 and never writes to stderr, because Claude Code blanks
//! the status line otherwise.

use std::io::{IsTerminal, Read, Write};

use crate::config::{Config, Panel};
use crate::ledger::{self, Seen};
use crate::paths::Paths;
use crate::payload::Payload;
use crate::prices;
use crate::rates;
use crate::render::{self, Stats, View};
use crate::scan::{self, Usage};
use crate::{timefmt, util};

/// The payload is a few kilobytes. Refuse to slurp something absurd.
const MAX_INPUT: u64 = 1 << 20;

pub fn run() -> i32 {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        println!(
            "This is the command Claude Code runs, and it expects Claude Code's JSON on stdin."
        );
        println!("To see a sample line, run: track-usage preview");
        return 0;
    }
    let mut input = Vec::new();
    let _ = stdin.lock().take(MAX_INPUT).read_to_end(&mut input);

    let paths = Paths::detect();
    let config = Config::load(&paths.config_file());
    let mut payload = Payload::parse(&input);
    let now = util::now();

    let observed = ledger::observe(
        &paths,
        &Seen {
            session: payload.session.as_deref(),
            cost_usd: payload.cost_usd,
            five_hour: payload.five_hour.as_ref(),
            weekly: payload.weekly.as_ref(),
            now,
        },
    );
    // Show the newest limits any session has reported, not only this one's.
    if observed.five_hour.is_some() {
        payload.five_hour = observed.five_hour.clone();
    }
    if observed.weekly.is_some() {
        payload.weekly = observed.weekly.clone();
    }

    // Burn rate and spend come from the transcripts. Reading and pricing them
    // is left to a background scan; this render adds up what the last one
    // found. None of it happens unless one of those panels is actually on.
    let mut stats = Stats {
        eta_minutes: observed.eta_minutes,
        ..Stats::default()
    };
    let wants_spend = config
        .panels
        .iter()
        .any(|p| matches!(p, Panel::Burn | Panel::Spend));
    if wants_spend {
        scan::request_if_due(&paths, now, observed.spent, payload.transcript.as_deref());
        if config.price_updates {
            prices::refresh_if_stale(&paths, now);
        }
        let spend =
            Usage::load(&paths).spend(now, timefmt::local_day(now), config.burn_window.minutes());
        stats.burn_per_hour = spend.burn_per_hour;
        stats.spent_today = spend.today;
        stats.spent_week = spend.week;
        stats.spent_month = spend.month;
    }
    let rate = rates::lookup(&paths, &config.currency, now);

    let line = render::line(&View {
        payload: &payload,
        config: &config,
        stats: &stats,
        rate,
        now,
        home: &paths.home.to_string_lossy(),
        color: std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
        columns: std::env::var("COLUMNS")
            .ok()
            .and_then(|c| c.trim().parse::<usize>().ok())
            .filter(|c| *c >= 40),
    });
    let _ = writeln!(std::io::stdout().lock(), "{line}");
    0
}
