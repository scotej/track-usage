//! `track-usage doctor`: a quick check that everything is wired up.

use std::path::{Path, PathBuf};

use crate::cli::Style;
use crate::config::Config;
use crate::install::{self, Hook};
use crate::ledger;
use crate::paths::Paths;
use crate::prices::Table;
use crate::rates;
use crate::scan;
use crate::timefmt;
use crate::util;

enum Level {
    Ok,
    Warn,
    Fail,
}

pub fn run() -> i32 {
    let paths = Paths::detect();
    let style = Style::for_stdout();
    let now = util::now();
    let mut checks: Vec<(Level, String)> = Vec::new();

    checks.push(match install::current_hook(&paths) {
        Hook::Ours(command) => match program_of(&command, &paths.home) {
            Some(program) if !program.is_file() => (
                Level::Fail,
                format!(
                    "Claude Code is set to run {command}, but that file is missing. Run: track-usage install"
                ),
            ),
            _ => (Level::Ok, format!("Claude Code runs {command}")),
        },
        Hook::Other(command) => (
            Level::Fail,
            format!("Claude Code is using a different status line ({command}). Run: track-usage install"),
        ),
        Hook::Missing => (
            Level::Fail,
            "Claude Code has no status line set. Run: track-usage install".to_string(),
        ),
        Hook::Unreadable => (
            Level::Fail,
            format!("{} isn't valid JSON", paths.pretty(&paths.settings_file())),
        ),
    });

    let config_file = paths.config_file();
    let config = Config::load(&config_file);
    checks.push(match util::read(&config_file) {
        None => (Level::Ok, "Using the default settings".to_string()),
        Some(text)
            if serde_json::from_str::<serde_json::Value>(&text).is_ok_and(|v| v.is_object()) =>
        {
            (
                Level::Ok,
                format!("Settings at {}", paths.pretty(&config_file)),
            )
        }
        Some(_) => (
            Level::Warn,
            format!(
                "{} couldn't be read, so the defaults are in use. Run: track-usage reset",
                paths.pretty(&config_file)
            ),
        ),
    });

    if util::try_lock(&paths.state_dir.join("doctor.lock")).is_none() {
        checks.push((
            Level::Fail,
            format!(
                "Can't write to {}, so burn rate and spend won't work",
                paths.pretty(&paths.state_dir)
            ),
        ));
    } else {
        let _ = std::fs::remove_file(paths.state_dir.join("doctor.lock"));
        // Bring the transcript scan up to date first, so what follows
        // describes now rather than whenever a session last rendered.
        scan::run(&paths, None);
        checks.extend(usage_checks(&paths, &config, now));
    }

    if config.currency == "USD" {
        checks.push((
            Level::Ok,
            "Showing US dollars, no conversion needed".to_string(),
        ));
    } else {
        let code = &config.currency;
        let cached = rates::load(&paths).and_then(|r| r.get(code));
        checks.push(match cached {
            Some(rate) => {
                let age = util::age(&paths.rates_file(), now).unwrap_or(0);
                (
                    Level::Ok,
                    format!(
                        "{code} at {rate} to the dollar, updated {}",
                        timefmt::ago(age)
                    ),
                )
            }
            None if !on_path("curl") => (
                Level::Fail,
                format!("curl isn't installed, so there's no way to fetch a rate for {code}"),
            ),
            None => (
                Level::Warn,
                format!("No rate for {code} yet. Amounts stay in dollars until one is fetched"),
            ),
        });
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let listed = std::env::var_os("PATH")
                .is_some_and(|path| std::env::split_paths(&path).any(|entry| entry == dir));
            if !listed {
                checks.push((
                    Level::Warn,
                    format!(
                        "{} isn't on your PATH. The status line still works, but you'll need the full path to run track-usage",
                        paths.pretty(dir)
                    ),
                ));
            }
        }
    }

    println!("track-usage {}\n", env!("CARGO_PKG_VERSION"));
    let mut failed = 0;
    let mut warned = 0;
    for (level, message) in &checks {
        let mark = match level {
            Level::Ok => style.green("✓"),
            Level::Warn => {
                warned += 1;
                style.yellow("!")
            }
            Level::Fail => {
                failed += 1;
                style.red("✗")
            }
        };
        println!("  {mark} {message}");
    }
    println!();
    match (failed, warned) {
        (0, 0) => println!("Everything looks good."),
        (0, _) => println!("Working, with something to look at above."),
        _ => println!("Something needs fixing above."),
    }
    i32::from(failed > 0)
}

/// What the transcripts and the price table have to say for themselves.
fn usage_checks(paths: &Paths, config: &Config, now: i64) -> Vec<(Level, String)> {
    let mut checks = Vec::new();
    let table = Table::load(paths);
    let snapshot = scan::snapshot(paths);
    let (money, rate) = rates::display(paths, &config.currency);

    let today = timefmt::day_key(timefmt::local_day(now));
    let spent_today = snapshot
        .days
        .get(&today)
        .map(|models| scan::price(&table, models))
        .unwrap_or_default();
    checks.push((
        Level::Ok,
        match snapshot.requests {
            0 => "No Claude Code transcripts found yet, so there's nothing to add up".to_string(),
            n => format!(
                "Read {n} requests from your transcripts, {} spent today",
                money.amount(spent_today.usd * rate)
            ),
        },
    ));

    let built_in = Table::embedded().updated;
    let origin = if table.updated > built_in {
        "fetched"
    } else {
        "built in"
    };
    let updates = if config.price_updates {
        ""
    } else {
        ". Price updates are switched off"
    };
    checks.push((
        Level::Ok,
        format!(
            "Prices for {} models, last changed {} ({origin}){updates}",
            table.len(),
            table.updated
        ),
    ));

    // Models seen in the last 30 days that the table has no price for.
    let oldest = timefmt::day_key(timefmt::local_day(now) - 30);
    let mut unpriced: Vec<&str> = snapshot
        .days
        .range(oldest..)
        .flat_map(|(_, models)| models.iter())
        .filter(|(key, tokens)| !tokens.is_zero() && !table.knows(key))
        .map(|(key, _)| key.as_str())
        .collect();
    unpriced.sort_unstable();
    unpriced.dedup();
    if !unpriced.is_empty() {
        checks.push((
            Level::Warn,
            format!(
                "No price yet for {}. That usage is left out of the totals, which show a + until the price table catches up",
                unpriced.join(", ")
            ),
        ));
    }

    // Claude Code works out a cost for each session itself. Where we have
    // both figures for the same finished stretch of work, they should agree.
    // If they drift apart, the price table is the first suspect.
    let mut worst: f64 = 0.0;
    let mut compared = 0;
    for (id, (reported, when)) in ledger::reported(paths) {
        let Some(session) = snapshot.sessions.get(&id) else {
            continue;
        };
        let estimate = scan::price(&table, &session.models);
        let settled = session.last <= when + 60;
        if reported >= 1.0 && settled && !estimate.partial {
            worst = worst.max((estimate.usd / reported - 1.0).abs());
            compared += 1;
        }
    }
    if compared > 0 {
        let noun = if compared == 1 { "session" } else { "sessions" };
        let percent = (worst * 1000.0).round() / 10.0;
        checks.push(if worst <= 0.05 {
            (
                Level::Ok,
                format!("Estimates are within {percent}% of Claude Code's own figures ({compared} {noun})"),
            )
        } else {
            (
                Level::Warn,
                format!(
                    "Estimates differ from Claude Code's own figures by up to {percent}% ({compared} {noun}). The price table may be out of date"
                ),
            )
        });
    }
    checks
}

/// The program path inside a hook command like `~/.local/bin/track-usage statusline`.
fn program_of(command: &str, home: &Path) -> Option<PathBuf> {
    let program = command.trim().strip_suffix("statusline")?.trim();
    let program = program
        .strip_prefix('\'')
        .and_then(|p| p.strip_suffix('\''))
        .unwrap_or(program);
    if let Some(rest) = program.strip_prefix("~/") {
        return Some(home.join(rest));
    }
    program.starts_with('/').then(|| PathBuf::from(program))
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_program_in_a_hook_command() {
        let home = Path::new("/home/sam");
        let program = |command: &str| program_of(command, home);
        assert_eq!(
            program("~/.local/bin/track-usage statusline"),
            Some(PathBuf::from("/home/sam/.local/bin/track-usage"))
        );
        assert_eq!(
            program("'/opt/my tools/track-usage' statusline"),
            Some(PathBuf::from("/opt/my tools/track-usage"))
        );
        assert_eq!(program("track-usage statusline"), None);
    }
}
