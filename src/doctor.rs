//! `track-usage doctor`: a quick check that everything is wired up.

use std::path::{Path, PathBuf};

use crate::cli::Style;
use crate::config::Config;
use crate::currency::Money;
use crate::install::{self, Hook};
use crate::ledger;
use crate::paths::Paths;
use crate::rates;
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

    checks.push(
        if util::try_lock(&paths.state_dir.join("doctor.lock")).is_some() {
            let _ = std::fs::remove_file(paths.state_dir.join("doctor.lock"));
            let (stats, sessions) = ledger::peek(&paths, now, config.burn_window.minutes());
            let spent = Money::new("USD").amount(stats.spent_today);
            let noun = if sessions == 1 { "session" } else { "sessions" };
            (
                Level::Ok,
                format!("Tracking {sessions} {noun}, {spent} spent today"),
            )
        } else {
            (
                Level::Fail,
                format!(
                    "Can't write to {}, so burn rate and spend won't work",
                    paths.pretty(&paths.state_dir)
                ),
            )
        },
    );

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
