//! Formatting money in the user's own currency.
//!
//! Claude Code reports cost in US dollars. We keep a small table of the
//! currencies people are most likely to pick, so they get a proper symbol and
//! the right number of decimals. Any other ISO code still works: it's shown
//! with the code in front, like `CHF 12.40`.

pub struct Currency {
    pub code: &'static str,
    pub symbol: &'static str,
    pub decimals: usize,
    pub name: &'static str,
}

const fn cur(
    code: &'static str,
    symbol: &'static str,
    decimals: usize,
    name: &'static str,
) -> Currency {
    Currency {
        code,
        symbol,
        decimals,
        name,
    }
}

/// Roughly ordered by how often each is likely to be chosen, since this is
/// also the order of the currency picker.
pub const KNOWN: &[Currency] = &[
    cur("USD", "$", 2, "US dollar"),
    cur("EUR", "€", 2, "Euro"),
    cur("GBP", "£", 2, "British pound"),
    cur("AUD", "A$", 2, "Australian dollar"),
    cur("CAD", "C$", 2, "Canadian dollar"),
    cur("NZD", "NZ$", 2, "New Zealand dollar"),
    cur("JPY", "¥", 0, "Japanese yen"),
    cur("CNY", "CN¥", 2, "Chinese yuan"),
    cur("INR", "₹", 2, "Indian rupee"),
    cur("KRW", "₩", 0, "South Korean won"),
    cur("SGD", "S$", 2, "Singapore dollar"),
    cur("HKD", "HK$", 2, "Hong Kong dollar"),
    cur("TWD", "NT$", 2, "New Taiwan dollar"),
    cur("CHF", "CHF ", 2, "Swiss franc"),
    cur("SEK", "SEK ", 2, "Swedish krona"),
    cur("NOK", "NOK ", 2, "Norwegian krone"),
    cur("DKK", "DKK ", 2, "Danish krone"),
    cur("PLN", "PLN ", 2, "Polish zloty"),
    cur("CZK", "CZK ", 2, "Czech koruna"),
    cur("HUF", "HUF ", 0, "Hungarian forint"),
    cur("RON", "RON ", 2, "Romanian leu"),
    cur("BRL", "R$", 2, "Brazilian real"),
    cur("MXN", "MX$", 2, "Mexican peso"),
    cur("ARS", "ARS ", 2, "Argentine peso"),
    cur("CLP", "CLP ", 0, "Chilean peso"),
    cur("COP", "COP ", 0, "Colombian peso"),
    cur("ZAR", "R", 2, "South African rand"),
    cur("TRY", "₺", 2, "Turkish lira"),
    cur("ILS", "₪", 2, "Israeli shekel"),
    cur("AED", "AED ", 2, "UAE dirham"),
    cur("SAR", "SAR ", 2, "Saudi riyal"),
    cur("THB", "฿", 2, "Thai baht"),
    cur("MYR", "RM", 2, "Malaysian ringgit"),
    cur("IDR", "Rp", 0, "Indonesian rupiah"),
    cur("PHP", "₱", 2, "Philippine peso"),
    cur("VND", "₫", 0, "Vietnamese dong"),
    cur("PKR", "PKR ", 2, "Pakistani rupee"),
    cur("BDT", "BDT ", 2, "Bangladeshi taka"),
    cur("NGN", "₦", 2, "Nigerian naira"),
    cur("EGP", "EGP ", 2, "Egyptian pound"),
    cur("KES", "KES ", 2, "Kenyan shilling"),
    cur("UAH", "₴", 2, "Ukrainian hryvnia"),
];

pub fn known(code: &str) -> Option<&'static Currency> {
    KNOWN.iter().find(|c| c.code == code)
}

/// The display name for a code, or an empty string for ones we don't list.
pub fn name(code: &str) -> &'static str {
    known(code).map_or("", |c| c.name)
}

/// How an amount is written in one currency.
pub struct Money {
    symbol: String,
    decimals: usize,
}

impl Money {
    pub fn new(code: &str) -> Money {
        match known(code) {
            Some(c) => Money {
                symbol: c.symbol.to_string(),
                decimals: c.decimals,
            },
            None => Money {
                symbol: format!("{code} "),
                decimals: 2,
            },
        }
    }

    /// An amount, like `A$0.60` or `¥12,340`.
    pub fn amount(&self, value: f64) -> String {
        format!("{}{}", self.symbol, grouped(value, self.decimals))
    }

    /// An hourly rate, like `A$60/hr`. Whole units are enough once the number
    /// is big; below ten we keep one decimal so a slow burn doesn't read as zero.
    pub fn per_hour(&self, value: f64) -> String {
        let decimals = if self.decimals == 0 || value >= 9.95 {
            0
        } else {
            1
        };
        format!("{}{}/hr", self.symbol, grouped(value, decimals))
    }
}

/// Fixed decimals, with thousands separators.
fn grouped(value: f64, decimals: usize) -> String {
    let text = format!("{:.*}", decimals, value.max(0.0));
    let (whole, fraction) = match text.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (text.as_str(), None),
    };
    let mut out = String::with_capacity(text.len() + 4);
    if whole.len() >= 4 {
        for (i, digit) in whole.chars().enumerate() {
            if i > 0 && (whole.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(digit);
        }
    } else {
        out.push_str(whole);
    }
    if let Some(fraction) = fraction {
        out.push('.');
        out.push_str(fraction);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts() {
        assert_eq!(Money::new("USD").amount(0.6), "$0.60");
        assert_eq!(Money::new("AUD").amount(1234.5), "A$1,234.50");
        assert_eq!(Money::new("AUD").amount(999.5), "A$999.50");
        assert_eq!(Money::new("AUD").amount(12345.678), "A$12,345.68");
        assert_eq!(Money::new("JPY").amount(1234567.2), "¥1,234,567");
        assert_eq!(Money::new("CHF").amount(12.4), "CHF 12.40");
        assert_eq!(Money::new("XYZ").amount(3.0), "XYZ 3.00");
        assert_eq!(Money::new("USD").amount(-1.0), "$0.00");
    }

    #[test]
    fn hourly_rates() {
        assert_eq!(Money::new("AUD").per_hour(60.4), "A$60/hr");
        assert_eq!(Money::new("USD").per_hour(4.24), "$4.2/hr");
        assert_eq!(Money::new("USD").per_hour(9.96), "$10/hr");
        assert_eq!(Money::new("JPY").per_hour(9120.0), "¥9,120/hr");
        assert_eq!(Money::new("IDR").per_hour(652_000.0), "Rp652,000/hr");
    }

    #[test]
    fn codes_are_unique_and_well_formed() {
        for (i, c) in KNOWN.iter().enumerate() {
            assert!(c.code.len() == 3 && c.code.bytes().all(|b| b.is_ascii_uppercase()));
            assert!(
                KNOWN[..i].iter().all(|other| other.code != c.code),
                "{}",
                c.code
            );
        }
    }
}
