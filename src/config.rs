//! User settings: which panels to show, in what order, and how.
//!
//! The file is plain JSON at `~/.config/track-usage/config.json`. Loading is
//! field by field, so one bad value falls back to its default instead of
//! taking the whole status line down with it.

use std::path::Path;

use serde_json::{json, Value};

use crate::util;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Dir,
    Model,
    Context,
    FiveHour,
    Weekly,
    Burn,
    Cost,
    Spend,
}

impl Panel {
    pub const ALL: [Panel; 8] = [
        Panel::Dir,
        Panel::Model,
        Panel::Context,
        Panel::FiveHour,
        Panel::Weekly,
        Panel::Burn,
        Panel::Cost,
        Panel::Spend,
    ];

    pub const DEFAULT: [Panel; 6] = [
        Panel::Dir,
        Panel::Context,
        Panel::FiveHour,
        Panel::Weekly,
        Panel::Burn,
        Panel::Cost,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Panel::Dir => "dir",
            Panel::Model => "model",
            Panel::Context => "context",
            Panel::FiveHour => "5h",
            Panel::Weekly => "7d",
            Panel::Burn => "burn",
            Panel::Cost => "cost",
            Panel::Spend => "spend",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Panel::Dir => "Directory",
            Panel::Model => "Model",
            Panel::Context => "Context",
            Panel::FiveHour => "5-hour limit",
            Panel::Weekly => "Weekly limit",
            Panel::Burn => "Burn rate",
            Panel::Cost => "Session cost",
            Panel::Spend => "Spend",
        }
    }

    pub fn parse(s: &str) -> Option<Panel> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "dir" | "path" | "directory" | "cwd" => Panel::Dir,
            "model" => Panel::Model,
            "context" | "ctx" => Panel::Context,
            "5h" | "five_hour" | "five-hour" | "session" => Panel::FiveHour,
            "7d" | "seven_day" | "seven-day" | "weekly" | "week" => Panel::Weekly,
            "burn" => Panel::Burn,
            "cost" => Panel::Cost,
            "spend" | "today" => Panel::Spend,
            _ => return None,
        })
    }
}

/// A setting with a small fixed set of values that the control panel cycles
/// through.
macro_rules! choice {
    ($(#[$doc:meta])* $name:ident { $($variant:ident => $id:literal, $label:literal;)+ }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            pub fn id(self) -> &'static str { match self { $($name::$variant => $id),+ } }
            pub fn label(self) -> &'static str { match self { $($name::$variant => $label),+ } }
            pub fn parse(s: &str) -> Option<$name> {
                let s = s.trim().to_ascii_lowercase();
                Self::ALL.iter().copied().find(|v| v.id() == s)
            }
            /// The neighbouring value, wrapping around at either end.
            pub fn step(self, forward: bool) -> $name {
                let all = Self::ALL;
                let at = all.iter().position(|v| *v == self).unwrap_or(0);
                let next = if forward { at + 1 } else { at + all.len() - 1 };
                all[next % all.len()]
            }
            pub fn ids() -> String {
                Self::ALL.iter().map(|v| v.id()).collect::<Vec<_>>().join(" | ")
            }
        }
    };
}

choice! {
    /// Whether limits read as what's left or what's used.
    Limits {
        Left => "left", "% left";
        Used => "used", "% used";
    }
}

choice! {
    /// How far back the spend panel looks.
    Period {
        Today => "today", "today";
        Week => "week", "last 7 days";
        Month => "month", "last 30 days";
    }
}

choice! {
    /// How far back the burn rate looks.
    BurnWindow {
        Quarter => "15", "15 min";
        Half => "30", "30 min";
        Hour => "60", "1 hour";
    }
}

choice! {
    /// How much of the working directory to show.
    PathStyle {
        Full => "full", "full path";
        Short => "short", "last two folders";
        Name => "name", "folder name";
    }
}

choice! {
    Separator {
        Pipe => "pipe", "|";
        Dot => "dot", "·";
        Slash => "slash", "/";
        Space => "space", "space";
    }
}

impl BurnWindow {
    pub fn minutes(self) -> i64 {
        match self {
            BurnWindow::Quarter => 15,
            BurnWindow::Half => 30,
            BurnWindow::Hour => 60,
        }
    }
}

impl Separator {
    pub fn glyph(self) -> &'static str {
        match self {
            Separator::Pipe => " | ",
            Separator::Dot => " · ",
            Separator::Slash => " / ",
            Separator::Space => "  ",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// The panels to show, in display order.
    pub panels: Vec<Panel>,
    /// ISO 4217 code. Costs arrive in USD and are converted to this.
    pub currency: String,
    pub limits: Limits,
    pub spend_period: Period,
    pub burn_window: BurnWindow,
    pub path: PathStyle,
    pub separator: Separator,
    /// Whether to fetch the current model price table about once a day.
    pub price_updates: bool,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            panels: Panel::DEFAULT.to_vec(),
            currency: "USD".to_string(),
            limits: Limits::Left,
            spend_period: Period::Today,
            burn_window: BurnWindow::Half,
            path: PathStyle::Full,
            separator: Separator::Pipe,
            price_updates: true,
        }
    }
}

/// The settings `track-usage set` understands, with what each accepts.
pub const KEYS: [&str; 8] = [
    "panels",
    "currency",
    "limits",
    "spend-period",
    "burn-window",
    "path",
    "separator",
    "price-updates",
];

impl Config {
    pub fn load(path: &Path) -> Config {
        util::read(path)
            .map(|text| Config::from_json(&text))
            .unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Config {
        let mut cfg = Config::default();
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) else {
            return cfg;
        };
        if let Some(list) = map.get("panels").and_then(Value::as_array) {
            let mut panels = Vec::new();
            for panel in list
                .iter()
                .filter_map(Value::as_str)
                .filter_map(Panel::parse)
            {
                if !panels.contains(&panel) {
                    panels.push(panel);
                }
            }
            cfg.panels = panels;
        }
        let field = |key: &str| -> Option<String> {
            match map.get(key)? {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            }
        };
        if let Some(code) = field("currency").and_then(|c| normalize_currency(&c)) {
            cfg.currency = code;
        }
        if let Some(v) = field("limits").and_then(|s| Limits::parse(&s)) {
            cfg.limits = v;
        }
        if let Some(v) = field("spend_period").and_then(|s| Period::parse(&s)) {
            cfg.spend_period = v;
        }
        if let Some(v) = field("burn_window").and_then(|s| BurnWindow::parse(&s)) {
            cfg.burn_window = v;
        }
        if let Some(v) = field("path").and_then(|s| PathStyle::parse(&s)) {
            cfg.path = v;
        }
        if let Some(v) = field("separator").and_then(|s| Separator::parse(&s)) {
            cfg.separator = v;
        }
        if let Some(v) = map.get("price_updates").and_then(Value::as_bool) {
            cfg.price_updates = v;
        }
        cfg
    }

    pub fn to_json(&self) -> String {
        let value = json!({
            "panels": self.panels.iter().map(|p| p.id()).collect::<Vec<_>>(),
            "currency": self.currency,
            "limits": self.limits.id(),
            "spend_period": self.spend_period.id(),
            "burn_window": self.burn_window.minutes(),
            "path": self.path.id(),
            "separator": self.separator.id(),
            "price_updates": self.price_updates,
        });
        let mut text = serde_json::to_string_pretty(&value).unwrap_or_default();
        text.push('\n');
        text
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        util::write_atomic(path, self.to_json().as_bytes(), 0o644)
    }

    /// The current value of a setting, as `track-usage get` prints it.
    pub fn get(&self, key: &str) -> Option<String> {
        Some(match canonical_key(key)? {
            "panels" => self
                .panels
                .iter()
                .map(|p| p.id())
                .collect::<Vec<_>>()
                .join(","),
            "currency" => self.currency.clone(),
            "limits" => self.limits.id().to_string(),
            "spend-period" => self.spend_period.id().to_string(),
            "burn-window" => self.burn_window.id().to_string(),
            "path" => self.path.id().to_string(),
            "separator" => self.separator.id().to_string(),
            "price-updates" => on_off(self.price_updates).to_string(),
            _ => return None,
        })
    }

    /// Changes one setting. The error is written for a person to read.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let Some(key) = canonical_key(key) else {
            return Err(format!(
                "There's no setting called \"{key}\". The settings are: {}.",
                KEYS.join(", ")
            ));
        };
        let expected =
            |options: String| format!("\"{value}\" isn't a value for {key}. Use {options}.");
        match key {
            "panels" => {
                let mut panels = Vec::new();
                for name in value.split([',', ' ']).filter(|s| !s.is_empty()) {
                    let panel = Panel::parse(name).ok_or_else(|| {
                        let ids: Vec<_> = Panel::ALL.iter().map(|p| p.id()).collect();
                        format!(
                            "\"{name}\" isn't a panel. The panels are: {}.",
                            ids.join(", ")
                        )
                    })?;
                    if !panels.contains(&panel) {
                        panels.push(panel);
                    }
                }
                if panels.is_empty() {
                    return Err(
                        "Give at least one panel, like: dir,context,5h,7d,burn,cost.".into(),
                    );
                }
                self.panels = panels;
            }
            "currency" => {
                self.currency = normalize_currency(value).ok_or_else(|| {
                    format!("\"{value}\" doesn't look like a currency code. Use three letters, like AUD or EUR.")
                })?;
            }
            "limits" => {
                self.limits = Limits::parse(value).ok_or_else(|| expected(Limits::ids()))?
            }
            "spend-period" => {
                self.spend_period = Period::parse(value).ok_or_else(|| expected(Period::ids()))?
            }
            "burn-window" => {
                self.burn_window =
                    BurnWindow::parse(value).ok_or_else(|| expected(BurnWindow::ids()))?
            }
            "path" => {
                self.path = PathStyle::parse(value).ok_or_else(|| expected(PathStyle::ids()))?
            }
            "separator" => {
                self.separator =
                    Separator::parse(value).ok_or_else(|| expected(Separator::ids()))?
            }
            "price-updates" => {
                self.price_updates = match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "yes" => true,
                    "off" | "false" | "no" => false,
                    _ => return Err(expected("on | off".to_string())),
                }
            }
            _ => unreachable!("canonical_key only returns known keys"),
        }
        Ok(())
    }
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

fn canonical_key(key: &str) -> Option<&'static str> {
    let wanted = key.trim().to_ascii_lowercase().replace('_', "-");
    KEYS.iter().copied().find(|k| *k == wanted)
}

/// `aud` becomes `AUD`; anything that isn't three letters is rejected.
pub fn normalize_currency(code: &str) -> Option<String> {
    let code = code.trim();
    (code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| code.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_json() {
        let mut cfg = Config::default();
        cfg.set("panels", "cost, 5h,ctx").unwrap();
        cfg.set("currency", "aud").unwrap();
        cfg.set("spend_period", "week").unwrap();
        cfg.set("burn-window", "60").unwrap();
        cfg.set("separator", "dot").unwrap();
        assert_eq!(cfg.panels, [Panel::Cost, Panel::FiveHour, Panel::Context]);
        assert_eq!(Config::from_json(&cfg.to_json()), cfg);
    }

    #[test]
    fn bad_fields_fall_back_one_at_a_time() {
        let cfg = Config::from_json(
            r#"{"panels":["cost","nope","cost",7,"dir"],"currency":"dollars",
                "limits":"used","burn_window":"soon","path":42,"extra":true}"#,
        );
        assert_eq!(cfg.panels, [Panel::Cost, Panel::Dir]);
        assert_eq!(cfg.currency, "USD");
        assert_eq!(cfg.limits, Limits::Used);
        assert_eq!(cfg.burn_window, BurnWindow::Half);
        assert_eq!(cfg.path, PathStyle::Full);
        assert_eq!(Config::from_json("not json"), Config::default());
        assert_eq!(Config::from_json("[]"), Config::default());
    }

    #[test]
    fn set_explains_what_went_wrong() {
        let mut cfg = Config::default();
        assert!(cfg
            .set("colour", "blue")
            .unwrap_err()
            .contains("no setting"));
        assert!(cfg
            .set("limits", "some")
            .unwrap_err()
            .contains("left | used"));
        assert!(cfg
            .set("panels", "dir,clock")
            .unwrap_err()
            .contains("clock"));
        assert!(cfg.set("panels", " , ").is_err());
        assert!(cfg.set("currency", "A$").is_err());
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn choices_cycle_in_both_directions() {
        assert_eq!(Period::Today.step(true), Period::Week);
        assert_eq!(Period::Today.step(false), Period::Month);
        assert_eq!(Limits::Used.step(true), Limits::Left);
    }
}
