//! The JSON that Claude Code pipes into a status line command.
//!
//! Parsing is deliberately forgiving. Fields come and go between Claude Code
//! versions, some are null early in a session, and a status line that crashes
//! on odd input just goes blank. So anything missing or malformed becomes
//! `None` and that panel is skipped.

use serde_json::Value;

use crate::timefmt;

/// One rate-limit window: how much is used, and when it resets.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window {
    pub used: f64,
    pub resets_at: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct Payload {
    pub dir: Option<String>,
    pub model: Option<String>,
    /// Context window remaining, 0 to 100.
    pub context_left: Option<f64>,
    pub five_hour: Option<Window>,
    pub weekly: Option<Window>,
    pub cost_usd: Option<f64>,
    pub session: Option<String>,
    /// Where Claude Code is writing this session's transcript.
    pub transcript: Option<String>,
}

impl Payload {
    pub fn parse(bytes: &[u8]) -> Payload {
        let root: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
        let context_left = percent(dig(&root, &["context_window", "remaining_percentage"]))
            .or_else(|| {
                percent(dig(&root, &["context_window", "used_percentage"])).map(|u| 100.0 - u)
            })
            .map(|p| p.clamp(0.0, 100.0));
        Payload {
            dir: text(dig(&root, &["workspace", "current_dir"]))
                .or_else(|| text(dig(&root, &["cwd"]))),
            model: text(dig(&root, &["model", "display_name"]))
                .or_else(|| text(dig(&root, &["model", "id"]))),
            context_left,
            five_hour: window(dig(&root, &["rate_limits", "five_hour"])),
            weekly: window(dig(&root, &["rate_limits", "seven_day"])),
            cost_usd: number(dig(&root, &["cost", "total_cost_usd"])).filter(|c| *c >= 0.0),
            session: text(dig(&root, &["session_id"])).filter(|s| is_safe_id(s)),
            transcript: text(dig(&root, &["transcript_path"])),
        }
    }
}

fn dig<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = root;
    for key in path {
        cur = cur.get(key)?;
    }
    (!cur.is_null()).then_some(cur)
}

/// A finite number. Numeric strings count too, since some payload fields have
/// arrived quoted in the past.
fn number(v: Option<&Value>) -> Option<f64> {
    let f = match v? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    (f.is_finite() && f.abs() < 1e15).then_some(f)
}

fn percent(v: Option<&Value>) -> Option<f64> {
    number(v).filter(|p| *p >= 0.0)
}

fn text(v: Option<&Value>) -> Option<String> {
    v?.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

/// Epoch seconds from a number, a numeric string, or an ISO 8601 timestamp.
fn epoch(v: Option<&Value>) -> Option<i64> {
    if let Some(n) = number(v) {
        // Tolerate milliseconds, should a future version switch units.
        let secs = if n > 1e11 { n / 1000.0 } else { n };
        return Some(secs as i64);
    }
    timefmt::parse_iso(v?.as_str()?.trim())
}

fn window(v: Option<&Value>) -> Option<Window> {
    let v = v?;
    Some(Window {
        used: percent(v.get("used_percentage"))?,
        resets_at: epoch(v.get("resets_at")),
    })
}

/// Session ids are UUIDs today. Whatever they become, only accept something
/// short and plain before using it as a key.
fn is_safe_id(s: &str) -> bool {
    s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_normal_payload() {
        let p = Payload::parse(
            br#"{
              "session_id": "0b3c1f5e-8a47-4d0e-9a51-1f1f6a2a7c11",
              "model": {"id": "claude-x", "display_name": "Opus"},
              "workspace": {"current_dir": "/work/app"},
              "cost": {"total_cost_usd": 0.42, "total_duration_ms": 45000},
              "context_window": {"used_percentage": 53, "remaining_percentage": 47},
              "rate_limits": {
                "five_hour": {"used_percentage": 62.3, "resets_at": 1738425600},
                "seven_day": {"used_percentage": 21, "resets_at": "2025-02-06T16:00:00Z"}
              }
            }"#,
        );
        assert_eq!(p.dir.as_deref(), Some("/work/app"));
        assert_eq!(p.model.as_deref(), Some("Opus"));
        assert_eq!(p.context_left, Some(47.0));
        assert_eq!(p.cost_usd, Some(0.42));
        let five = p.five_hour.unwrap();
        assert_eq!((five.used, five.resets_at), (62.3, Some(1_738_425_600)));
        assert_eq!(p.weekly.unwrap().resets_at, Some(1_738_857_600));
        assert!(p.session.is_some());
    }

    #[test]
    fn missing_null_and_garbage_become_none() {
        for raw in ["", "{}", "null", "[1,2]", "not json", r#"{"cost":null}"#] {
            let p = Payload::parse(raw.as_bytes());
            assert!(
                p.dir.is_none() && p.cost_usd.is_none() && p.five_hour.is_none(),
                "{raw}"
            );
        }
        let p = Payload::parse(
            br#"{"workspace":{"current_dir":""},"cwd":"/fallback",
                 "context_window":{"remaining_percentage":null},
                 "session_id":"../../etc/passwd"}"#,
        );
        assert_eq!(p.dir.as_deref(), Some("/fallback"));
        assert!(p.context_left.is_none());
        assert!(p.session.is_none());
    }

    #[test]
    fn numeric_strings_are_accepted_and_nonsense_is_not() {
        let p = Payload::parse(
            br#"{"cost":{"total_cost_usd":"0.42"},
                 "rate_limits":{"five_hour":{"used_percentage":"62.3","resets_at":"1738425600"}}}"#,
        );
        assert_eq!(p.cost_usd, Some(0.42));
        assert_eq!(p.five_hour.unwrap().resets_at, Some(1_738_425_600));

        for bad in ["\"nan\"", "\"inf\"", "1e309", "1e100", "-1", "true", "[]"] {
            let raw = format!(
                r#"{{"context_window":{{"remaining_percentage":{bad}}},
                    "rate_limits":{{"five_hour":{{"used_percentage":{bad}}}}}}}"#
            );
            let p = Payload::parse(raw.as_bytes());
            assert!(p.five_hour.is_none(), "{bad}");
            assert!(p.context_left.is_none(), "{bad}");
        }
    }

    #[test]
    fn context_falls_back_to_used_percentage() {
        let p = Payload::parse(br#"{"context_window":{"used_percentage":30}}"#);
        assert_eq!(p.context_left, Some(70.0));
    }
}
