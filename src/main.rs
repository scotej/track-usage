//! track-usage: a status line for Claude Code.
//!
//! One small binary. Claude Code runs `track-usage statusline` on each
//! refresh; you run `track-usage` to open the control panel.

mod background;
mod cli;
mod config;
mod currency;
mod doctor;
mod install;
mod ledger;
mod paths;
mod payload;
mod prices;
mod rates;
mod render;
mod report;
mod scan;
mod statusline;
mod term;
mod timefmt;
mod tui;
mod util;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(cli::run(&args));
}
