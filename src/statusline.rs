//! `track-usage statusline`: what Claude Code runs on every refresh.
//!
//! Read the payload, note what it says in the ledger, print one line, exit.
//! It always exits 0 and never writes to stderr, because Claude Code blanks
//! the status line otherwise.

use std::io::{IsTerminal, Read, Write};

use crate::config::Config;
use crate::ledger::{self, Seen};
use crate::paths::Paths;
use crate::payload::Payload;
use crate::rates;
use crate::render::{self, View};
use crate::util;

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
    let payload = Payload::parse(&input);
    let now = util::now();

    let stats = ledger::observe(
        &paths,
        &Seen {
            session: payload.session.as_deref(),
            cost_usd: payload.cost_usd,
            duration_ms: payload.duration_ms,
            five_hour_used: payload.five_hour.as_ref().map(|w| w.used),
            now,
        },
        config.burn_window.minutes(),
    );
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
