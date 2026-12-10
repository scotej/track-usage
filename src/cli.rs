//! Command-line entry points, and the words they print.

use std::io::IsTerminal;

use crate::config::{BurnWindow, Config, Limits, Panel, PathStyle, Period, Separator};
use crate::install::{self, Hook, Installed, Removed};
use crate::paths::Paths;
use crate::rates;
use crate::render::{self, View};
use crate::{doctor, statusline, tui, util};
use crate::{prices, report, scan};

const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn run(args: &[String]) -> i32 {
    let rest: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    match args.first().map(String::as_str) {
        None => bare(),
        Some("statusline") => statusline::run(),
        Some("install") => install_command(),
        Some("uninstall") => uninstall_command(),
        Some("set") => set_command(&rest),
        Some("get") => get_command(&rest),
        Some("reset") => reset_command(),
        Some("preview") => preview_command(&rest),
        Some("doctor") => doctor::run(),
        Some("report") => report::run(&rest),
        Some("help" | "-h" | "--help") => {
            print!("{}", help());
            0
        }
        Some("version" | "-V" | "--version") => {
            println!("track-usage {VERSION}");
            0
        }
        Some(rates::REFRESH_COMMAND) => {
            let _ = rates::refresh(&Paths::detect());
            0
        }
        Some(prices::REFRESH_COMMAND) => {
            let _ = prices::refresh(&Paths::detect());
            0
        }
        Some(scan::COMMAND) => scan::run(&Paths::detect(), rest.first().copied()),
        Some(tui::FRAME_COMMAND) => tui::print_frame(&rest),
        Some(other) => {
            eprintln!("track-usage doesn't have a \"{other}\" command. Try: track-usage help");
            2
        }
    }
}

/// `track-usage` on its own opens the control panel. Without a terminal to
/// draw on (a script, an agent's shell) it says where things stand instead,
/// so nothing ever sits waiting for keys that won't come.
fn bare() -> i32 {
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        return tui::run();
    }
    let paths = Paths::detect();
    let config = Config::load(&paths.config_file());
    println!("track-usage {VERSION}\n");
    match install::current_hook(&paths) {
        Hook::Ours(_) => println!("Installed as your Claude Code status line."),
        _ => println!("Not hooked into Claude Code yet. Run: track-usage install"),
    }
    println!();
    print_settings(&config);
    println!("\nThe control panel needs a terminal. From a script, change settings with");
    println!("`track-usage set <setting> <value>`, and see `track-usage help` for the rest.");
    0
}

fn help() -> String {
    let panels: Vec<_> = Panel::ALL.iter().map(|p| p.id()).collect();
    format!(
        "\
track-usage {VERSION}
A status line for Claude Code: your limits, burn rate and spend, in your own currency.

Usage:
  track-usage                      open the control panel
  track-usage install              make it your Claude Code status line
  track-usage uninstall            remove it and put back what was there before
  track-usage set <setting> <value>
  track-usage get [setting]
  track-usage reset                go back to the default settings
  track-usage preview              print a sample line using your settings
  track-usage report [days]        what you've spent, by day and by model
  track-usage doctor               check that everything is wired up

Settings:
  panels         which panels to show, in order, comma-separated:
                 {panels}
  currency       any currency code, like USD, AUD or EUR
  limits         {limits}
  spend-period   {period}
  burn-window    {burn}  (minutes)
  path           {path}
  separator      {separator}
  price-updates  on | off  (fetch current model prices about once a day)

Examples:
  track-usage set currency AUD
  track-usage set panels dir,model,context,5h,7d,spend

https://github.com/scotej/track-usage
",
        panels = panels.join(", "),
        limits = Limits::ids(),
        period = Period::ids(),
        burn = BurnWindow::ids(),
        path = PathStyle::ids(),
        separator = Separator::ids(),
    )
}

fn install_command() -> i32 {
    let paths = Paths::detect();
    let style = Style::for_stdout();
    match install::install(&paths) {
        Ok(Installed::AlreadyThere) => {
            println!("track-usage is already your Claude Code status line. Nothing to change.");
        }
        Ok(Installed::Repointed) => {
            println!("Your Claude Code status line now points at this copy of track-usage.");
        }
        Ok(outcome) => {
            println!(
                "{} track-usage is now your Claude Code status line.",
                style.green("✓")
            );
            if let Installed::Replaced(previous) = outcome {
                println!("\nIt replaced: {previous}");
                println!("That's saved, and `track-usage uninstall` puts it back.");
            }
            println!("\nIt shows up in Claude Code within a few seconds. If it doesn't, start a new session.");
            println!("Run `track-usage` to choose your panels, their order and your currency.");
        }
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    }
    0
}

fn uninstall_command() -> i32 {
    let paths = Paths::detect();
    match install::unhook(&paths) {
        Ok(Removed::Restored(previous)) => {
            println!("Your previous status line is back: {previous}")
        }
        Ok(Removed::Cleared) => println!("Removed the status line from Claude Code."),
        Ok(Removed::NotOurs) => {
            println!("Claude Code wasn't using track-usage, so its settings were left alone.");
        }
        Err(message) => {
            eprintln!("{message}");
            eprintln!("\nNothing was removed.");
            return 1;
        }
    }
    for dir in [&paths.config_dir, &paths.state_dir] {
        // Only ever delete a directory that is unmistakably ours.
        if dir.file_name().is_some_and(|name| name == "track-usage") {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
    println!("Removed its settings and tracked data.");
    if let Ok(exe) = std::env::current_exe() {
        match std::fs::remove_file(&exe) {
            Ok(()) => println!("Removed {}.", paths.pretty(&exe)),
            Err(_) => println!(
                "Couldn't remove {}. You can delete it yourself.",
                paths.pretty(&exe)
            ),
        }
    }
    0
}

fn set_command(rest: &[&str]) -> i32 {
    let Some((key, values)) = rest.split_first().filter(|(_, values)| !values.is_empty()) else {
        eprintln!(
            "Usage: track-usage set <setting> <value>\nFor example: track-usage set currency AUD"
        );
        return 2;
    };
    let paths = Paths::detect();
    let file = paths.config_file();
    let mut config = Config::load(&file);
    let before = config.clone();
    if let Err(message) = config.set(key, &values.join(" ")) {
        eprintln!("{message}");
        return 2;
    }

    let mut note = String::new();
    if config.currency != before.currency && config.currency != "USD" {
        // Get the rate now rather than leaving the line in dollars until the
        // next background refresh. It also catches codes nobody publishes.
        let code = &config.currency;
        let rate = match rates::load(&paths).and_then(|r| r.get(code)) {
            Some(rate) => Ok(Some(rate)),
            None => rates::refresh(&paths).map(|r| r.get(code)),
        };
        match rate {
            Ok(Some(rate)) => note = format!("1 USD = {rate} {code}"),
            Ok(None) => {
                eprintln!(
                    "There's no exchange rate published for {code}, so the currency is still {}.",
                    before.currency
                );
                return 2;
            }
            Err(reason) => {
                note = format!("{reason}; amounts stay in dollars until a rate arrives");
            }
        }
    }

    if let Err(e) = config.save(&file) {
        eprintln!("Couldn't save {}: {e}", paths.pretty(&file));
        return 1;
    }
    let key = key.to_ascii_lowercase().replace('_', "-");
    let value = config.get(&key).unwrap_or_default();
    if note.is_empty() {
        println!("{key} = {value}");
    } else {
        println!("{key} = {value}  ({note})");
    }
    print_sample(&paths, &config);
    0
}

fn get_command(rest: &[&str]) -> i32 {
    let config = Config::load(&Paths::detect().config_file());
    match rest.first() {
        None => print_settings(&config),
        Some(key) => match config.get(key) {
            Some(value) => println!("{value}"),
            None => {
                eprintln!(
                    "There's no setting called \"{key}\". The settings are: {}.",
                    crate::config::KEYS.join(", ")
                );
                return 2;
            }
        },
    }
    0
}

fn reset_command() -> i32 {
    let paths = Paths::detect();
    let _ = std::fs::remove_file(paths.config_file());
    println!("Settings are back to the defaults.");
    print_sample(&paths, &Config::default());
    0
}

fn preview_command(rest: &[&str]) -> i32 {
    let paths = Paths::detect();
    let config = Config::load(&paths.config_file());
    let color = if rest.contains(&"--color") {
        true
    } else if rest.contains(&"--no-color") {
        false
    } else {
        Style::for_stdout().color
    };
    println!("{}", sample_line(&paths, &config, color));
    0
}

/// Shows what a change did. The numbers are the built-in sample, so say so:
/// nobody should mistake them for their own usage.
fn print_sample(paths: &Paths, config: &Config) {
    let line = sample_line(paths, config, Style::for_stdout().color);
    println!("\nThe line now looks like this (sample numbers, not your usage):\n\n  {line}");
}

fn print_settings(config: &Config) {
    for key in crate::config::KEYS {
        println!("{key:<13} {}", config.get(key).unwrap_or_default());
    }
}

/// The status line as it would look with these settings, using sample data.
pub fn sample_line(paths: &Paths, config: &Config, color: bool) -> String {
    let now = util::now();
    let (payload, stats) = render::demo(now);
    let rate = rates::load(paths).and_then(|r| r.get(&config.currency));
    let rate = if config.currency == "USD" {
        Some(1.0)
    } else {
        rate
    };
    render::line(&View {
        payload: &payload,
        config,
        stats: &stats,
        rate,
        now,
        home: render::DEMO_HOME,
        color,
        columns: None,
    })
}

/// Colour for the things we print ourselves, used only when a person is
/// looking: never into a pipe, and never when NO_COLOR is set.
pub struct Style {
    pub color: bool,
}

impl Style {
    pub fn for_stdout() -> Style {
        let wanted = std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
        Style {
            color: wanted && std::io::stdout().is_terminal(),
        }
    }

    fn paint(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }
    pub fn green(&self, text: &str) -> String {
        self.paint("32", text)
    }
    pub fn yellow(&self, text: &str) -> String {
        self.paint("33", text)
    }
    pub fn red(&self, text: &str) -> String {
        self.paint("31", text)
    }
}
