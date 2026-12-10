//! Exchange rates, for showing costs in a currency other than US dollars.
//!
//! Only used when a non-USD currency is selected. Rates are fetched at most
//! twice a day by a detached copy of this binary, so a render never waits on
//! the network: it uses whatever is cached, or plain dollars until the first
//! fetch lands. (The one other thing fetched is the price table; see
//! `prices.rs`.)

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::background;
use crate::currency::Money;
use crate::paths::Paths;
use crate::util;

/// Free, keyless daily rates for 160-odd currencies.
/// Rates by Exchange Rate API: https://www.exchangerate-api.com
pub const SOURCE_URL: &str = "https://open.er-api.com/v6/latest/USD";

/// Refresh when the cache is older than this.
const MAX_AGE: i64 = 12 * 3600;
/// After a failed fetch, wait this long before trying again.
const RETRY_AFTER: i64 = 15 * 60;

/// The hidden subcommand a background refresh runs under.
pub const REFRESH_COMMAND: &str = "__refresh-rates";

pub struct Rates {
    /// Units of each currency per US dollar.
    pub table: BTreeMap<String, f64>,
}

impl Rates {
    pub fn get(&self, code: &str) -> Option<f64> {
        if code == "USD" {
            return Some(1.0);
        }
        self.table.get(code).copied()
    }
}

/// How to show a dollar amount to this user: in their currency if we already
/// have a rate for it, otherwise in dollars. Never goes to the network.
pub fn display(paths: &Paths, currency: &str) -> (Money, f64) {
    let rate = load(paths)
        .and_then(|r| r.get(currency))
        .filter(|_| currency != "USD");
    match rate {
        Some(rate) => (Money::new(currency), rate),
        None => (Money::new("USD"), 1.0),
    }
}

pub fn load(paths: &Paths) -> Option<Rates> {
    let value: Value = serde_json::from_str(&util::read(&paths.rates_file())?).ok()?;
    let table = parse_table(value.get("rates")?)?;
    Some(Rates { table })
}

/// The rate for a currency, from the cache. Kicks off a background refresh if
/// the cache is missing or old, but never waits for it.
pub fn lookup(paths: &Paths, code: &str, now: i64) -> Option<f64> {
    if code == "USD" {
        return Some(1.0);
    }
    refresh_if_stale(paths, now);
    load(paths)?.get(code)
}

pub fn refresh_if_stale(paths: &Paths, now: i64) {
    background::run_if_stale(
        REFRESH_COMMAND,
        &paths.rates_file(),
        &paths.rates_attempt(),
        now,
        MAX_AGE,
        RETRY_AFTER,
    );
}

/// Fetches fresh rates and caches them. Runs in the background refresh, and
/// directly when someone picks a currency and we want the rate right away.
pub fn refresh(paths: &Paths) -> Result<Rates, String> {
    let _lock = util::try_lock(&paths.rates_lock())
        .ok_or_else(|| "another refresh is already running".to_string())?;
    util::touch(&paths.rates_attempt());
    let body = background::fetch(SOURCE_URL)
        .map_err(|reason| format!("{reason}, so exchange rates can't be fetched"))?;
    let table = parse_response(&body)
        .ok_or_else(|| "the exchange-rate service sent something unexpected".to_string())?;
    let body = json!({
        "source": SOURCE_URL,
        "fetched": util::now(),
        "rates": table,
    });
    util::write_atomic(&paths.rates_file(), body.to_string().as_bytes(), 0o644)
        .map_err(|e| format!("couldn't save exchange rates: {e}"))?;
    Ok(Rates { table })
}

fn parse_response(body: &[u8]) -> Option<BTreeMap<String, f64>> {
    let value: Value = serde_json::from_slice(body).ok()?;
    if value.get("result").and_then(Value::as_str) != Some("success") {
        return None;
    }
    let table = parse_table(value.get("rates")?)?;
    // A real response has well over a hundred currencies. Anything tiny is an
    // error page that happened to parse.
    (table.len() >= 20).then_some(table)
}

fn parse_table(rates: &Value) -> Option<BTreeMap<String, f64>> {
    let table: BTreeMap<String, f64> = rates
        .as_object()?
        .iter()
        .filter(|(code, _)| code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()))
        .filter_map(|(code, rate)| {
            let rate = rate.as_f64().filter(|r| r.is_finite() && *r > 0.0)?;
            Some((code.clone(), rate))
        })
        .collect();
    (!table.is_empty()).then_some(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_real_looking_response() {
        let mut rates = String::from(
            r#"{"result":"success","rates":{"USD":1,"AUD":1.5162,"bad":2,"NEG":-1,"TXT":"x""#,
        );
        for i in 0..26u8 {
            rates.push_str(&format!(
                r#","Z{}{}":{}.5"#,
                (b'A' + i) as char,
                (b'A' + i) as char,
                i + 1
            ));
        }
        rates.push_str("}}");
        let table = parse_response(rates.as_bytes()).unwrap();
        assert_eq!(table["AUD"], 1.5162);
        assert!(
            !table.contains_key("bad") && !table.contains_key("NEG") && !table.contains_key("TXT")
        );
    }

    #[test]
    fn rejects_errors_and_stubs() {
        assert!(parse_response(br#"{"result":"error","error-type":"quota-reached"}"#).is_none());
        assert!(parse_response(br#"{"result":"success","rates":{"USD":1,"AUD":1.5}}"#).is_none());
        assert!(parse_response(b"<html>502</html>").is_none());
    }
}
