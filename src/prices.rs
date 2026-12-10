//! What tokens cost.
//!
//! Claude Code's transcripts record how many tokens each request used, but
//! not what they cost. This is the other half: a small table of Claude model
//! prices, in US dollars per million tokens.
//!
//! A copy is built into the binary, so there's always something to price
//! with. A newer one is fetched from this project's repository about once a
//! day, where a scheduled job keeps it in step with Anthropic's published
//! prices. A fetched table is only used if it passes the same checks as the
//! built-in one, and is at least as recent.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::background;
use crate::paths::Paths;
use crate::util;

/// Where the current table is published.
pub const SOURCE_URL: &str =
    "https://raw.githubusercontent.com/scotej/track-usage/main/prices.json";
pub const REFRESH_COMMAND: &str = "__refresh-prices";

const EMBEDDED: &str = include_str!("../prices.json");
/// Look for a newer table this often.
const MAX_AGE: i64 = 24 * 3600;
/// After a failed fetch, wait this long before trying again.
const RETRY_AFTER: i64 = 3600;
/// A real table is a few kilobytes. Anything much bigger isn't one.
const MAX_BYTES: usize = 256 * 1024;
/// Dollars per million tokens. Far above anything real; catches unit mix-ups.
const CEILING: f64 = 10_000.0;

/// How many tokens of each separately billed kind, plus web searches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub cache_read: u64,
    pub searches: u64,
}

impl Tokens {
    pub fn add(&mut self, other: &Tokens) {
        self.input += other.input;
        self.output += other.output;
        self.cache_write_5m += other.cache_write_5m;
        self.cache_write_1h += other.cache_write_1h;
        self.cache_read += other.cache_read;
        self.searches += other.searches;
    }

    pub fn is_zero(&self) -> bool {
        *self == Tokens::default()
    }

    /// Everything sent to the model, cached or not. This is the number a
    /// long-context threshold is compared with.
    pub fn prompt(&self) -> u64 {
        self.input + self.cache_write_5m + self.cache_write_1h + self.cache_read
    }

    pub fn total(&self) -> u64 {
        self.prompt() + self.output
    }

    pub fn to_json(self) -> Value {
        json!([
            self.input,
            self.output,
            self.cache_write_5m,
            self.cache_write_1h,
            self.cache_read,
            self.searches
        ])
    }

    pub fn from_json(value: &Value) -> Option<Tokens> {
        let items = value.as_array()?;
        let at = |i: usize| items.get(i).and_then(Value::as_u64).unwrap_or(0);
        (items.len() >= 5).then(|| Tokens {
            input: at(0),
            output: at(1),
            cache_write_5m: at(2),
            cache_write_1h: at(3),
            cache_read: at(4),
            searches: at(5),
        })
    }
}

/// Dollars per million tokens of each kind.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rates {
    input: f64,
    output: f64,
    cache_write_5m: f64,
    cache_write_1h: f64,
    cache_read: f64,
}

impl Rates {
    fn cost(&self, tokens: &Tokens) -> f64 {
        (tokens.input as f64 * self.input
            + tokens.output as f64 * self.output
            + tokens.cache_write_5m as f64 * self.cache_write_5m
            + tokens.cache_write_1h as f64 * self.cache_write_1h
            + tokens.cache_read as f64 * self.cache_read)
            / 1e6
    }

    fn parse(value: &Value) -> Option<Rates> {
        let field = |name: &str| {
            value
                .get(name)?
                .as_f64()
                .filter(|p| p.is_finite() && (0.0..=CEILING).contains(p))
        };
        let rates = Rates {
            input: field("input")?,
            output: field("output")?,
            cache_write_5m: field("cache_write_5m")?,
            cache_write_1h: field("cache_write_1h")?,
            cache_read: field("cache_read")?,
        };
        (rates.input > 0.0 && rates.output > 0.0).then_some(rates)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Model {
    base: Rates,
    /// Requests with a prompt longer than this many tokens pay these instead.
    long: Option<(u64, Rates)>,
    /// What fast mode multiplies every price by, where it's offered.
    fast: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    /// The day the table was last changed, as `YYYY-MM-DD`.
    pub updated: String,
    models: BTreeMap<String, Model>,
    /// Dollars per thousand web searches.
    web_search: f64,
    /// What US-only inference multiplies every price by.
    us_inference: f64,
}

/// The markers a usage key can carry after the model id, as in
/// `claude-haiku-5-5+long`. Token counts are stored per key, so each
/// differently priced kind of request keeps its own tally.
const LONG: &str = "long";
const FAST: &str = "fast";
const US: &str = "us";

impl Table {
    /// The table compiled into this binary.
    pub fn embedded() -> Table {
        Table::parse(EMBEDDED).expect("the built-in price table is valid")
    }

    /// The newest valid table we have: a fetched one if it's good and at
    /// least as recent as the built-in one, otherwise the built-in one.
    pub fn load(paths: &Paths) -> Table {
        let embedded = Table::embedded();
        util::read(&paths.prices_file())
            .and_then(|text| Table::parse(&text))
            .filter(|fetched| fetched.updated >= embedded.updated)
            .unwrap_or(embedded)
    }

    /// Reads a table, rejecting anything that doesn't look exactly like one.
    /// The file can come over the network, so nothing in it is taken on trust.
    pub fn parse(text: &str) -> Option<Table> {
        if text.len() > MAX_BYTES {
            return None;
        }
        let root: Value = serde_json::from_str(text).ok()?;
        let updated = root.get("updated")?.as_str()?;
        let is_date = updated.len() == 10
            && updated.bytes().enumerate().all(|(i, b)| {
                if i == 4 || i == 7 {
                    b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            });
        if !is_date {
            return None;
        }
        let mut models = BTreeMap::new();
        for (id, entry) in root.get("models")?.as_object()? {
            if !is_model_id(id) {
                return None;
            }
            let long = match entry.get("long") {
                None => None,
                Some(long) => {
                    let above = long.get("above")?.as_u64().filter(|a| *a >= 1000)?;
                    Some((above, Rates::parse(long)?))
                }
            };
            let fast = match entry.get("fast") {
                None => None,
                Some(fast) => Some(fast.as_f64().filter(|m| (1.0..=20.0).contains(m))?),
            };
            models.insert(
                id.clone(),
                Model {
                    base: Rates::parse(entry)?,
                    long,
                    fast,
                },
            );
        }
        if models.is_empty() || models.len() > 1000 {
            return None;
        }
        let number = |name: &str, default: f64, most: f64| match root.get(name) {
            None => Some(default),
            Some(value) => value.as_f64().filter(|v| (0.0..=most).contains(v)),
        };
        Some(Table {
            updated: updated.to_string(),
            models,
            web_search: number("web_search", 10.0, 1000.0)?,
            us_inference: number("us_inference", 1.1, 10.0)?,
        })
    }

    /// The key a request's tokens are tallied under: the model, plus a marker
    /// for each thing about the request that changes its price.
    pub fn key(&self, model: &str, prompt_tokens: u64, fast: bool, us_only: bool) -> String {
        let mut key = model.to_string();
        let long = self
            .find(model)
            .and_then(|m| m.long)
            .is_some_and(|(above, _)| prompt_tokens > above);
        for (wanted, marker) in [(long, LONG), (fast, FAST), (us_only, US)] {
            if wanted {
                key.push('+');
                key.push_str(marker);
            }
        }
        key
    }

    /// What some tokens cost, or `None` if we have no price for that key.
    /// Unknown models are never guessed at from their neighbours: a wrong
    /// number that looks right is worse than an honest gap.
    pub fn cost(&self, key: &str, tokens: &Tokens) -> Option<f64> {
        let mut parts = key.split('+');
        let model = self.find(parts.next()?)?;
        let mut rates = model.base;
        let mut multiplier = 1.0;
        for marker in parts {
            match marker {
                LONG => rates = model.long?.1,
                FAST => multiplier *= model.fast?,
                US => multiplier *= self.us_inference,
                _ => return None,
            }
        }
        let searches = tokens.searches as f64 * self.web_search / 1000.0;
        Some(rates.cost(tokens) * multiplier + searches)
    }

    pub fn knows(&self, key: &str) -> bool {
        self.cost(key, &Tokens::default()).is_some()
    }

    pub fn len(&self) -> usize {
        self.models.len()
    }

    /// Finds a model by the name a transcript gives it. Transcripts usually
    /// use the plain id, but can carry a dated snapshot
    /// (`claude-haiku-4-5-20251001`) or a cloud provider's spelling
    /// (`us.anthropic.claude-opus-5-5-v1:0`).
    fn find(&self, name: &str) -> Option<&Model> {
        if let Some(model) = self.models.get(name) {
            return Some(model);
        }
        let name = &name[name.find("claude-")?..];
        let name = name.split(['@', ':', '[']).next()?;
        let mut name = name.to_string();
        // Peel off a version suffix and a snapshot date, in either order.
        for _ in 0..2 {
            if let Some(model) = self.models.get(&name) {
                return Some(model);
            }
            let (head, tail) = name.rsplit_once('-')?;
            let dated = tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit());
            let versioned = tail.len() >= 2
                && tail.starts_with('v')
                && tail[1..].bytes().all(|b| b.is_ascii_digit());
            if !(dated || versioned) {
                return None;
            }
            name = head.to_string();
        }
        self.models.get(&name)
    }
}

fn is_model_id(id: &str) -> bool {
    id.starts_with("claude-")
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
}

/// Starts a background fetch if the table we have is getting old. Never waits.
pub fn refresh_if_stale(paths: &Paths, now: i64) {
    background::run_if_stale(
        REFRESH_COMMAND,
        &paths.prices_file(),
        &paths.prices_attempt(),
        now,
        MAX_AGE,
        RETRY_AFTER,
    );
}

/// Fetches the published table and keeps it if it's valid. Runs in the
/// background refresh.
pub fn refresh(paths: &Paths) -> Result<Table, String> {
    let _lock = util::try_lock(&paths.prices_lock())
        .ok_or_else(|| "another refresh is already running".to_string())?;
    util::touch(&paths.prices_attempt());
    let body = background::fetch(SOURCE_URL)?;
    let text = String::from_utf8(body).map_err(|_| "the price table wasn't text".to_string())?;
    let table =
        Table::parse(&text).ok_or_else(|| "the price table didn't pass its checks".to_string())?;
    util::write_atomic(&paths.prices_file(), text.as_bytes(), 0o644)
        .map_err(|e| format!("couldn't save the price table: {e}"))?;
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "updated": "2026-12-10",
        "web_search": 10,
        "models": {
            "claude-opus-5-5": {"input": 4, "output": 20, "cache_write_5m": 5, "cache_write_1h": 8, "cache_read": 0.2, "fast": 2},
            "claude-haiku-5-5": {"input": 0.1, "output": 0.5, "cache_write_5m": 0.125, "cache_write_1h": 0.2, "cache_read": 0.01,
                "long": {"above": 100000, "input": 0.5, "output": 2.5, "cache_write_5m": 0.625, "cache_write_1h": 1, "cache_read": 0.05}},
            "claude-haiku-4-5": {"input": 1, "output": 5, "cache_write_5m": 1.25, "cache_write_1h": 2, "cache_read": 0.1}
        }
    }"#;

    fn table() -> Table {
        Table::parse(SAMPLE).unwrap()
    }

    fn tokens(input: u64, output: u64, w5: u64, w1: u64, read: u64) -> Tokens {
        Tokens {
            input,
            output,
            cache_write_5m: w5,
            cache_write_1h: w1,
            cache_read: read,
            searches: 0,
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn the_built_in_table_is_valid_and_covers_current_models() {
        let table = Table::embedded();
        for model in [
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-mythos-5-2",
        ] {
            assert!(table.knows(model), "{model}");
        }
        assert!(table.len() >= 10);
    }

    #[test]
    fn prices_each_kind_of_token() {
        let t = table();
        // A million of each: 4 + 20 + 5 + 8 + 0.2.
        let cost = t.cost(
            "claude-opus-5-5",
            &tokens(1_000_000, 1_000_000, 1_000_000, 1_000_000, 1_000_000),
        );
        assert!(close(cost.unwrap(), 37.2));
        let searches = Tokens {
            searches: 250,
            ..Tokens::default()
        };
        assert!(close(t.cost("claude-opus-5-5", &searches).unwrap(), 2.5));
    }

    #[test]
    fn markers_change_the_price() {
        let t = table();
        let used = tokens(1_000_000, 100_000, 0, 0, 0);
        assert!(close(t.cost("claude-opus-5-5", &used).unwrap(), 6.0));
        assert!(close(t.cost("claude-opus-5-5+fast", &used).unwrap(), 12.0));
        assert!(close(
            t.cost("claude-opus-5-5+fast+us", &used).unwrap(),
            13.2
        ));
        assert!(close(t.cost("claude-haiku-5-5", &used).unwrap(), 0.15));
        assert!(close(t.cost("claude-haiku-5-5+long", &used).unwrap(), 0.75));
        // A marker the model has no price for leaves the usage unpriced.
        assert_eq!(t.cost("claude-haiku-5-5+fast", &used), None);
        assert_eq!(t.cost("claude-opus-5-5+long", &used), None);
        assert_eq!(t.cost("claude-opus-5-5+mystery", &used), None);
    }

    #[test]
    fn keys_note_what_makes_a_request_dearer() {
        let t = table();
        assert_eq!(
            t.key("claude-opus-5-5", 900_000, false, false),
            "claude-opus-5-5"
        );
        assert_eq!(
            t.key("claude-haiku-5-5", 100_000, false, false),
            "claude-haiku-5-5"
        );
        assert_eq!(
            t.key("claude-haiku-5-5", 100_001, false, false),
            "claude-haiku-5-5+long"
        );
        assert_eq!(
            t.key("claude-haiku-5-5", 100_001, true, true),
            "claude-haiku-5-5+long+fast+us"
        );
        assert_eq!(t.key("claude-new-9", 5, true, false), "claude-new-9+fast");
    }

    #[test]
    fn finds_models_under_their_other_names() {
        let t = table();
        for name in [
            "claude-haiku-4-5",
            "claude-haiku-4-5-20251001",
            "us.anthropic.claude-haiku-4-5-20251001-v1:0",
            "claude-haiku-4-5@20251001",
            "claude-haiku-4-5[1m]",
            "anthropic/claude-haiku-4-5",
        ] {
            assert!(t.knows(name), "{name}");
        }
        for name in [
            "claude-haiku-4",
            "claude-haiku-4-5-turbo",
            "gpt-9",
            "<synthetic>",
            "",
        ] {
            assert!(!t.knows(name), "{name}");
        }
    }

    #[test]
    fn a_table_that_looks_wrong_is_refused() {
        let good = |edit: &dyn Fn(&mut Value)| {
            let mut value: Value = serde_json::from_str(SAMPLE).unwrap();
            edit(&mut value);
            Table::parse(&value.to_string()).is_some()
        };
        assert!(good(&|_| {}));
        assert!(!good(&|v| v["updated"] = json!("yesterday")));
        assert!(!good(&|v| v["models"] = json!({})));
        assert!(!good(
            &|v| v["models"]["claude-opus-5-5"]["input"] = json!(-1)
        ));
        assert!(!good(
            &|v| v["models"]["claude-opus-5-5"]["output"] = json!(0)
        ));
        assert!(!good(
            &|v| v["models"]["claude-opus-5-5"]["input"] = json!(4_000_000)
        ));
        assert!(!good(
            &|v| v["models"]["claude-opus-5-5"]["cache_read"] = json!("cheap")
        ));
        assert!(!good(
            &|v| v["models"]["claude-opus-5-5"]["fast"] = json!(500)
        ));
        assert!(!good(
            &|v| v["models"]["claude-haiku-5-5"]["long"]["above"] = json!(0)
        ));
        assert!(!good(
            &|v| v["models"]["rm -rf"] = v["models"]["claude-opus-5-5"].clone()
        ));
        assert!(!good(&|v| v["web_search"] = json!(1e9)));
        assert!(Table::parse("not json").is_none());
        assert!(Table::parse(&"x".repeat(MAX_BYTES + 1)).is_none());
    }

    #[test]
    fn tokens_survive_a_round_trip() {
        let used = Tokens {
            searches: 3,
            ..tokens(1, 2, 3, 4, 5)
        };
        assert_eq!(Tokens::from_json(&used.to_json()), Some(used));
        // An older five-number form reads as no searches.
        assert_eq!(
            Tokens::from_json(&json!([1, 2, 3, 4, 5])),
            Some(tokens(1, 2, 3, 4, 5))
        );
        assert_eq!(Tokens::from_json(&json!([1, 2])), None);
        assert_eq!(used.prompt(), 13);
        assert_eq!(used.total(), 15);
    }
}
