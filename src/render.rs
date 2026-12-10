//! Turning what we know into the one line Claude Code shows.
//!
//! Everything here is a pure function of its inputs, which is what lets the
//! control panel draw a live preview with the same code.

use crate::config::{Config, Limits, Panel, PathStyle, Period};
use crate::currency::Money;
use crate::paths::tilde;
use crate::payload::{Payload, Window};
use crate::scan::Figure;
use crate::timefmt::countdown;

const DIM: &str = "2";
const CYAN: &str = "36";
const MAGENTA: &str = "35";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const RED: &str = "31";

const WEEK: i64 = 7 * 86_400;

/// The figures that come from memory rather than from this one payload.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    /// Dollars per hour across every session, from the transcripts.
    pub burn_per_hour: Option<Figure>,
    pub spent_today: Figure,
    pub spent_week: Figure,
    pub spent_month: Figure,
    /// Minutes until the 5-hour limit at the recent pace.
    pub eta_minutes: Option<i64>,
}

pub struct View<'a> {
    pub payload: &'a Payload,
    pub config: &'a Config,
    pub stats: &'a Stats,
    /// Units of the chosen currency per dollar, or `None` if we don't have a
    /// rate yet, in which case amounts stay in dollars.
    pub rate: Option<f64>,
    pub now: i64,
    pub home: &'a str,
    pub color: bool,
    /// Terminal width, when Claude Code tells us. The line is tightened to fit.
    pub columns: Option<usize>,
}

/// How much detail to give up when the terminal is narrow.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Squeeze {
    None,
    ShortPath,
    FolderName,
    NoCountdowns,
}

pub fn line(view: &View) -> String {
    let steps = [
        Squeeze::None,
        Squeeze::ShortPath,
        Squeeze::FolderName,
        Squeeze::NoCountdowns,
    ];
    let mut out = String::new();
    for squeeze in steps {
        out = line_at(view, squeeze);
        // Claude Code asks for a few columns of breathing room.
        let fits = view.columns.is_none_or(|cols| width(&out) + 4 <= cols);
        if fits {
            break;
        }
    }
    out
}

fn line_at(view: &View, squeeze: Squeeze) -> String {
    let separator = paint(view.color, DIM, view.config.separator.glyph());
    view.config
        .panels
        .iter()
        .filter_map(|panel| render_panel(view, *panel, squeeze))
        .collect::<Vec<_>>()
        .join(&separator)
}

/// One panel on its own, or `None` when there's nothing to show for it.
pub fn panel(view: &View, panel: Panel) -> Option<String> {
    render_panel(view, panel, Squeeze::None)
}

fn render_panel(view: &View, panel: Panel, squeeze: Squeeze) -> Option<String> {
    let color = view.color;
    let payload = view.payload;
    match panel {
        Panel::Dir => {
            let style = match (view.config.path, squeeze) {
                (PathStyle::Name, _) => PathStyle::Name,
                (_, s) if s >= Squeeze::FolderName => PathStyle::Name,
                (PathStyle::Short, _) => PathStyle::Short,
                (_, s) if s >= Squeeze::ShortPath => PathStyle::Short,
                _ => PathStyle::Full,
            };
            let dir = shape_path(payload.dir.as_deref()?, view.home, style);
            Some(paint(color, CYAN, &dir))
        }
        Panel::Model => payload.model.clone(),
        Panel::Context => {
            let left = payload.context_left?;
            let text = match view.config.limits {
                Limits::Left => format!("{}%", left.round()),
                Limits::Used => format!("{}% used", (100.0 - left).round()),
            };
            Some(format!(
                "{} {}",
                paint(color, DIM, "ctx"),
                paint(color, level(left), &text)
            ))
        }
        Panel::FiveHour => {
            let window = payload.five_hour.as_ref()?;
            let eta = view.stats.eta_minutes.map(|minutes| {
                let until_reset = window.resets_at.map(|at| (at - view.now) / 60);
                if until_reset.is_some_and(|reset| minutes >= reset) {
                    // At this pace the window resets before the limit arrives.
                    paint(color, &bold(GREEN), "safe")
                } else {
                    let tone = match minutes {
                        m if m >= 120 => GREEN,
                        m if m >= 30 => YELLOW,
                        _ => RED,
                    };
                    paint(
                        color,
                        &bold(tone),
                        &format!("limit ~{}", countdown(minutes * 60)),
                    )
                }
            });
            Some(limit(view, "5h", window, eta, squeeze))
        }
        Panel::Weekly => {
            let window = payload.weekly.as_ref()?;
            let eta = weekly_eta(window, view.now).map(|secs| {
                let tone = if secs >= 2 * 86_400 { YELLOW } else { RED };
                paint(color, &bold(tone), &format!("limit ~{}", countdown(secs)))
            });
            Some(limit(view, "7d", window, eta, squeeze))
        }
        Panel::Burn => {
            let burn = view
                .stats
                .burn_per_hour
                .filter(|b| b.usd >= 0.005 || b.partial)?;
            let (money, rate) = money(view);
            let mut text = money.per_hour(burn.usd * rate);
            if burn.partial {
                text = text.replace("/hr", "+/hr");
            }
            Some(format!("{} {text}", paint(color, DIM, "burn")))
        }
        Panel::Cost => {
            let cost = payload.cost_usd?;
            let (money, rate) = money(view);
            Some(paint(color, MAGENTA, &money.amount(cost * rate)))
        }
        Panel::Spend => {
            let (label, spent) = match view.config.spend_period {
                Period::Today => ("today", view.stats.spent_today),
                Period::Week => ("week", view.stats.spent_week),
                Period::Month => ("month", view.stats.spent_month),
            };
            let (money, rate) = money(view);
            // A plus sign says some usage was on a model we have no price
            // for yet, so the true figure is higher.
            let more = if spent.partial { "+" } else { "" };
            Some(format!(
                "{} {}{more}",
                paint(color, DIM, label),
                money.amount(spent.usd * rate)
            ))
        }
    }
}

/// A rate-limit panel: `5h 38% left · limit ~51m (2h00m)`.
fn limit(
    view: &View,
    label: &str,
    window: &Window,
    eta: Option<String>,
    squeeze: Squeeze,
) -> String {
    let color = view.color;
    // Usage isn't capped upstream, and "-5% left" helps nobody.
    let left = (100.0 - window.used).clamp(0.0, 100.0);
    let figure = match view.config.limits {
        Limits::Left => format!("{}% left", percent(left)),
        Limits::Used => format!("{}% used", percent(100.0 - left)),
    };
    let mut out = format!(
        "{} {}",
        paint(color, DIM, label),
        paint(color, level(left), &figure)
    );
    if let Some(eta) = eta {
        out.push_str(&format!("{} {eta}", paint(color, DIM, " ·")));
    }
    if squeeze < Squeeze::NoCountdowns {
        if let Some(resets_at) = window.resets_at {
            let reset = format!("({})", countdown(resets_at - view.now));
            out.push_str(&format!(" {}", paint(color, DIM, &reset)));
        }
    }
    out
}

/// Seconds until the weekly limit at this week's average pace, but only when
/// that comes before the reset. Staying quiet otherwise keeps the line short.
fn weekly_eta(window: &Window, now: i64) -> Option<i64> {
    let until_reset = window.resets_at? - now;
    let elapsed = WEEK - until_reset;
    // A day in, the average means something. Before that it's mostly noise.
    if until_reset <= 0 || elapsed < 86_400 || window.used <= 0.0 || window.used >= 100.0 {
        return None;
    }
    let eta = (100.0 - window.used) * elapsed as f64 / window.used;
    (eta < until_reset as f64).then_some(eta as i64)
}

fn money(view: &View) -> (Money, f64) {
    match view.rate {
        Some(rate) => (Money::new(&view.config.currency), rate),
        None => (Money::new("USD"), 1.0),
    }
}

fn shape_path(dir: &str, home: &str, style: PathStyle) -> String {
    let full = tilde(dir, home);
    let parts: Vec<&str> = full.split('/').filter(|p| !p.is_empty()).collect();
    match style {
        PathStyle::Full => full,
        PathStyle::Name => parts.last().map_or(full.clone(), |p| p.to_string()),
        PathStyle::Short if parts.len() > 2 => parts[parts.len() - 2..].join("/"),
        PathStyle::Short => full,
    }
}

/// Green with room to spare, yellow when it's getting tight, red near the end.
fn level(left: f64) -> &'static str {
    match left.round() as i64 {
        l if l >= 50 => GREEN,
        l if l >= 20 => YELLOW,
        _ => RED,
    }
}

/// One decimal when the source has one, none when it doesn't. Claude Code
/// mostly sends whole numbers, and a forced `.0` would suggest precision
/// that isn't there.
fn percent(value: f64) -> String {
    let text = format!("{value:.1}");
    text.strip_suffix(".0").map(str::to_string).unwrap_or(text)
}

fn bold(tone: &str) -> String {
    format!("1;{tone}")
}

fn paint(color: bool, code: &str, text: &str) -> String {
    if color {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// Visible width of a string, ignoring colour codes.
pub fn width(text: &str) -> usize {
    let mut count = 0;
    let mut in_escape = false;
    for ch in text.chars() {
        if in_escape {
            in_escape = !ch.is_ascii_alphabetic();
        } else if ch == '\x1b' {
            in_escape = true;
        } else {
            count += 1;
        }
    }
    count
}

/// Sample data for `track-usage preview` and the control panel, so every
/// panel has something to show whatever account the user is on.
pub fn demo(now: i64) -> (Payload, Stats) {
    let payload = Payload {
        dir: Some("/demo/projects/atlas".to_string()),
        model: Some("Opus".to_string()),
        context_left: Some(47.0),
        five_hour: Some(Window {
            used: 62.0,
            resets_at: Some(now + 2 * 3600 + 30),
        }),
        weekly: Some(Window {
            used: 21.0,
            resets_at: Some(now + 3 * 86_400 + 11 * 3600 + 30),
        }),
        cost_usd: Some(0.42),
        session: None,
        transcript: None,
    };
    let whole = |usd: f64| Figure {
        usd,
        partial: false,
    };
    let stats = Stats {
        burn_per_hour: Some(whole(39.6)),
        spent_today: whole(27.3),
        spent_week: whole(148.9),
        spent_month: whole(512.4),
        eta_minutes: Some(51),
    };
    (payload, stats)
}

/// The home directory that goes with [`demo`].
pub const DEMO_HOME: &str = "/demo";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BurnWindow, Separator};

    const NOW: i64 = 1_800_000_000;

    fn plain(config: &Config, payload: &Payload, stats: &Stats, rate: Option<f64>) -> String {
        line(&View {
            payload,
            config,
            stats,
            rate,
            now: NOW,
            home: DEMO_HOME,
            color: false,
            columns: None,
        })
    }

    #[test]
    fn the_default_line() {
        let (payload, stats) = demo(NOW);
        assert_eq!(
            plain(&Config::default(), &payload, &stats, Some(1.0)),
            "~/projects/atlas | ctx 47% | 5h 38% left · limit ~51m (2h00m) | 7d 79% left (3d11h) | burn $40/hr | $0.42"
        );
    }

    #[test]
    fn everything_switched_around() {
        let (payload, stats) = demo(NOW);
        let config = Config {
            panels: vec![
                Panel::Model,
                Panel::Spend,
                Panel::Weekly,
                Panel::Context,
                Panel::Dir,
            ],
            currency: "AUD".to_string(),
            limits: Limits::Used,
            spend_period: Period::Week,
            burn_window: BurnWindow::Hour,
            path: PathStyle::Name,
            separator: Separator::Dot,
            price_updates: true,
        };
        assert_eq!(
            plain(&config, &payload, &stats, Some(1.5)),
            "Opus · week A$223.35 · 7d 21% used (3d11h) · ctx 53% used · atlas"
        );
    }

    #[test]
    fn falls_back_to_dollars_without_a_rate() {
        let (payload, stats) = demo(NOW);
        let config = Config {
            currency: "AUD".to_string(),
            ..Config::default()
        };
        assert!(plain(&config, &payload, &stats, None).ends_with("burn $40/hr | $0.42"));
        assert!(plain(&config, &payload, &stats, Some(1.5)).ends_with("burn A$59/hr | A$0.63"));
    }

    #[test]
    fn a_plus_marks_figures_missing_some_usage() {
        let (payload, mut stats) = demo(NOW);
        let config = Config {
            panels: vec![Panel::Burn, Panel::Spend],
            ..Config::default()
        };
        stats.burn_per_hour = Some(Figure {
            usd: 39.6,
            partial: true,
        });
        stats.spent_today.partial = true;
        assert_eq!(
            plain(&config, &payload, &stats, Some(1.0)),
            "burn $40+/hr | today $27.30+"
        );
        // Usage with no price at all still shows, as a bare lower bound.
        stats.burn_per_hour = Some(Figure {
            usd: 0.0,
            partial: true,
        });
        assert!(plain(&config, &payload, &stats, Some(1.0)).starts_with("burn $0.0+/hr"));
    }

    #[test]
    fn panels_without_data_disappear() {
        let stats = Stats::default();
        let payload = Payload::default();
        assert_eq!(plain(&Config::default(), &payload, &stats, Some(1.0)), "");
        let payload = Payload {
            cost_usd: Some(1.0),
            context_left: Some(9.4),
            ..Payload::default()
        };
        assert_eq!(
            plain(&Config::default(), &payload, &stats, Some(1.0)),
            "ctx 9% | $1.00"
        );
    }

    #[test]
    fn limits_keep_a_decimal_only_when_given_one() {
        let (mut payload, mut stats) = demo(NOW);
        stats.eta_minutes = None;
        payload.five_hour = Some(Window {
            used: 62.3,
            resets_at: None,
        });
        payload.weekly = Some(Window {
            used: 130.0,
            resets_at: Some(NOW - 5),
        });
        let out = plain(&Config::default(), &payload, &stats, Some(1.0));
        assert!(out.contains("5h 37.7% left |"), "{out}");
        assert!(out.contains("7d 0% left (0m)"), "{out}");
    }

    #[test]
    fn safe_when_the_window_resets_first() {
        let (mut payload, mut stats) = demo(NOW);
        stats.eta_minutes = Some(125);
        assert!(plain(&Config::default(), &payload, &stats, Some(1.0)).contains("· safe (2h00m)"));
        payload.five_hour = Some(Window {
            used: 62.0,
            resets_at: Some(NOW + 4 * 3600),
        });
        assert!(plain(&Config::default(), &payload, &stats, Some(1.0))
            .contains("· limit ~2h05m (4h00m)"));
    }

    #[test]
    fn weekly_pace_only_speaks_up_when_it_matters() {
        let at = |used: f64, days_left: i64| {
            weekly_eta(
                &Window {
                    used,
                    resets_at: Some(NOW + days_left * 86_400),
                },
                NOW,
            )
        };
        // 60% gone with four days left: three days in at 20% a day, two to go.
        assert_eq!(at(60.0, 4), Some(2 * 86_400));
        // On track to make it to the reset.
        assert_eq!(at(30.0, 4), None);
        // Too early in the week to call.
        assert_eq!(at(20.0, 7), None);
        assert_eq!(at(100.0, 2), None);
    }

    #[test]
    fn tightens_up_for_narrow_terminals() {
        let (payload, stats) = demo(NOW);
        let config = Config::default();
        let fit = |columns: usize| {
            line(&View {
                payload: &payload,
                config: &config,
                stats: &stats,
                rate: Some(1.0),
                now: NOW,
                home: DEMO_HOME,
                color: true,
                columns: Some(columns),
            })
        };
        assert!(fit(200).contains("~/projects/atlas"));
        let short = fit(107);
        assert!(
            short.contains("projects/atlas") && !short.contains("~/"),
            "{short}"
        );
        let name = fit(98);
        assert!(
            name.contains("atlas") && !name.contains("projects"),
            "{name}"
        );
        let bare = fit(90);
        assert!(
            !bare.contains("(2h00m)") && bare.contains("limit ~51m"),
            "{bare}"
        );
        // Colour codes never count towards the width.
        assert_eq!(width(&fit(200)), 105);
    }

    #[test]
    fn path_shapes() {
        assert_eq!(shape_path("/demo", "/demo", PathStyle::Full), "~");
        assert_eq!(shape_path("/demo", "/demo", PathStyle::Name), "~");
        assert_eq!(shape_path("/demo/a", "/demo", PathStyle::Short), "~/a");
        assert_eq!(shape_path("/demo/a/b/c", "/demo", PathStyle::Short), "b/c");
        assert_eq!(
            shape_path("/srv/www/site", "/demo", PathStyle::Name),
            "site"
        );
        assert_eq!(shape_path("/", "/demo", PathStyle::Name), "/");
    }
}
