//! `track-usage report`: what the transcripts add up to, day by day.

use std::collections::BTreeMap;

use crate::config::Config;
use crate::currency::Money;
use crate::paths::Paths;
use crate::prices::{Table, Tokens};
use crate::rates;
use crate::scan::{self, Figure};
use crate::{timefmt, util};

const DEFAULT_DAYS: i64 = 7;
const MOST_DAYS: i64 = 400;

pub fn run(args: &[&str]) -> i32 {
    let days = match args.first() {
        None => DEFAULT_DAYS,
        Some(text) => match text.parse::<i64>() {
            Ok(days) if (1..=MOST_DAYS).contains(&days) => days,
            _ => {
                eprintln!("Usage: track-usage report [days]\nFor example: track-usage report 30");
                return 2;
            }
        },
    };
    let paths = Paths::detect();
    // Catch up on anything written since the last render before adding up.
    scan::run(&paths, None);
    let config = Config::load(&paths.config_file());
    let table = Table::load(&paths);
    let snapshot = scan::snapshot(&paths);

    // Show the user's currency if we already have a rate for it. A report
    // never goes to the network for one.
    let rate = rates::load(&paths)
        .and_then(|r| r.get(&config.currency))
        .filter(|_| config.currency != "USD");
    let (money, rate) = match rate {
        Some(rate) => (Money::new(&config.currency), rate),
        None => (Money::new("USD"), 1.0),
    };

    let today = timefmt::local_day(util::now());
    let oldest = timefmt::day_key(today - (days - 1));
    let mut rows: Vec<Row> = Vec::new();
    let mut by_model: BTreeMap<String, Tokens> = BTreeMap::new();
    for (day, models) in snapshot.days.range(oldest..) {
        let mut tokens = Tokens::default();
        for (key, used) in models {
            tokens.add(used);
            by_model.entry(key.clone()).or_default().add(used);
        }
        rows.push(Row {
            label: day.clone(),
            tokens: tokens.total(),
            cost: scan::price(&table, models),
        });
    }
    if rows.is_empty() {
        println!("Nothing in your Claude Code transcripts for the last {days} days.");
        return 0;
    }

    let total = Row {
        label: if days == 1 {
            "today".to_string()
        } else {
            format!("{days} days")
        },
        tokens: rows.iter().map(|r| r.tokens).sum(),
        cost: Figure {
            usd: rows.iter().map(|r| r.cost.usd).sum(),
            partial: rows.iter().any(|r| r.cost.partial),
        },
    };
    let mut models: Vec<Row> = by_model
        .iter()
        .map(|(key, tokens)| Row {
            label: key.clone(),
            tokens: tokens.total(),
            cost: scan::price(&table, &BTreeMap::from([(key.clone(), *tokens)])),
        })
        .collect();
    models.sort_by(|a, b| {
        b.cost
            .usd
            .total_cmp(&a.cost.usd)
            .then(b.tokens.cmp(&a.tokens))
    });

    let amount = |cost: &Figure| {
        let text = money.amount(cost.usd * rate);
        if cost.partial {
            format!("{text}+")
        } else {
            text
        }
    };
    let width = rows
        .iter()
        .chain(&models)
        .chain([&total])
        .map(|r| r.label.len())
        .max()
        .unwrap_or(10)
        .max(10);
    let line = |row: &Row, extra: &str| {
        println!(
            "  {:<width$}  {:>8}  {:>12}{extra}",
            row.label,
            short(row.tokens),
            amount(&row.cost)
        );
    };

    println!("Spend from your Claude Code transcripts, at list prices\n");
    println!("  {:<width$}  {:>8}  {:>12}", "day", "tokens", "cost");
    for row in &rows {
        line(row, "");
    }
    if rows.len() > 1 {
        line(&total, "");
    }
    println!("\n  {:<width$}  {:>8}  {:>12}", "model", "tokens", "cost");
    for row in &models {
        let share = if total.cost.usd > 0.0 {
            format!("  {:>3.0}%", row.cost.usd / total.cost.usd * 100.0)
        } else {
            String::new()
        };
        line(row, &share);
    }
    if total.cost.partial {
        println!("\n+ Some usage is on a model with no price yet, so it isn't in the totals.");
    }
    0
}

struct Row {
    label: String,
    tokens: u64,
    cost: Figure,
}

/// A token count short enough for a column: `412.3M`, `2.1B`, `870`.
fn short(tokens: u64) -> String {
    let n = tokens as f64;
    match tokens {
        t if t >= 1_000_000_000 => format!("{:.1}B", n / 1e9),
        t if t >= 1_000_000 => format!("{:.1}M", n / 1e6),
        t if t >= 1_000 => format!("{:.1}K", n / 1e3),
        t => t.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::short;

    #[test]
    fn token_counts_stay_short() {
        assert_eq!(short(870), "870");
        assert_eq!(short(23_400), "23.4K");
        assert_eq!(short(412_300_000), "412.3M");
        assert_eq!(short(2_100_000_000), "2.1B");
    }
}
