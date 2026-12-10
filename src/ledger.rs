//! The ledger: what the open sessions have told us about your limits.
//!
//! Every render carries the official usage percentages as that session last
//! heard them. Two things come from remembering them:
//!
//! - A time-to-limit estimate, from how the 5-hour percentage has climbed
//!   over the last hour.
//! - Limits that are current everywhere. A session only learns the numbers
//!   when it talks to the API, so an idle one goes on reporting whatever was
//!   true an hour ago. The ledger keeps the newest reading from any session,
//!   and every status line shows that.
//!
//! It also notes the cost Claude Code reports for each session. That figure
//! isn't used for burn rate or spend (those come from the transcripts, see
//! `scan.rs`), but its movement is how we know a session has just heard from
//! the API, and it's what `doctor` checks the transcript estimates against.
//!
//! Many sessions render at once, so the file is only ever replaced whole,
//! under a lock that is never waited on. A render that finds the lock busy
//! works from what it read and leaves the saving to the next one.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Map, Value};

use crate::paths::Paths;
use crate::payload::Window;
use crate::util;

/// The time-to-limit estimate looks at the last hour of 5-hour usage.
const TREND_WINDOW: i64 = 60 * 60;
/// It needs at least this much history before it says anything.
const TREND_MIN_SPAN: i64 = 3 * 60;
/// A changed percentage is sampled at most this often...
const TREND_SAMPLE_GAP: i64 = 15;
/// ...and an unchanged one this often, to show we were still watching.
const TREND_HEARTBEAT: i64 = 60;
const SESSION_RETENTION: i64 = 30 * 86_400;
/// Two readings are of the same rate-limit window if their reset times are
/// this close.
const SAME_WINDOW: i64 = 60;
/// Usage only climbs within a window. A fresh reading this far below what we
/// have is a real correction; anything closer is two sessions racing.
const REAL_DROP: f64 = 2.0;
const VERSION: u64 = 2;

/// What one render observed.
pub struct Seen<'a> {
    pub session: Option<&'a str>,
    pub cost_usd: Option<f64>,
    pub five_hour: Option<&'a Window>,
    pub weekly: Option<&'a Window>,
    pub now: i64,
}

/// What the ledger can say after an observation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Observed {
    /// Minutes until the 5-hour limit at the recent pace.
    pub eta_minutes: Option<i64>,
    /// The newest reading of each limit from any session. `None` when this
    /// session's payload didn't carry that limit at all.
    pub five_hour: Option<Window>,
    pub weekly: Option<Window>,
    /// This session's cost has moved since we last saw it: it has just had a
    /// reply from the API, so its transcript has something new in it.
    pub spent: bool,
}

/// The newest reading we have of one rate-limit window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Known {
    used: f64,
    resets_at: i64,
    /// Usage has gone down at some point in this window, which happens when
    /// it's reset early. Sessions that haven't heard from the API since still
    /// carry the old, higher number, so from now on only a fresh reading may
    /// move it.
    lowered: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ledger {
    /// Session id to (the cost Claude Code last reported, when).
    sessions: BTreeMap<String, (f64, i64)>,
    /// Recent 5-hour usage as (when, percent used).
    trend: Vec<(i64, f64)>,
    five_hour: Option<Known>,
    weekly: Option<Known>,
}

/// Records an observation and returns what follows from it. This is the only
/// thing the render path calls here, and it never blocks.
pub fn observe(paths: &Paths, seen: &Seen) -> Observed {
    let lock = util::try_lock(&paths.ledger_lock());
    let file = paths.ledger_file();
    let mut ledger = Ledger::load(&file);
    let (observed, changed) = ledger.apply(seen);
    if changed && lock.is_some() {
        ledger
            .sessions
            .retain(|_, (_, when)| *when >= seen.now - SESSION_RETENTION);
        let _ = util::write_atomic(&file, ledger.to_json().as_bytes(), 0o600);
    }
    observed
}

/// The cost Claude Code last reported for each session, and when.
pub fn reported(paths: &Paths) -> BTreeMap<String, (f64, i64)> {
    Ledger::load(&paths.ledger_file()).sessions
}

/// One limit after folding a session's reading into the shared one.
#[derive(Default)]
struct Merged {
    /// What to show.
    window: Option<Window>,
    /// The shared record changed and should be saved.
    changed: bool,
    /// A new window began, so the old trend no longer applies.
    rolled: bool,
    /// The reading describes a window that has already ended.
    expired: bool,
}

/// Folds one session's view of a rate-limit window into the shared record.
/// `fresh` means the session has just heard back from the API, so its numbers
/// are the newest there are. Otherwise it may be repeating old news, and it's
/// only believed when it says usage is higher than we knew.
fn merge(known: &mut Option<Known>, seen: Option<&Window>, fresh: bool, now: i64) -> Merged {
    let mut merged = Merged::default();
    let before = *known;
    // A window that has ended says nothing about the next one.
    if known.is_some_and(|k| k.resets_at <= now) {
        *known = None;
        merged.changed = true;
    }
    let Some(seen) = seen else {
        return merged;
    };
    merged.window = Some(seen.clone());
    // Without a reset time there's no telling which window a reading belongs
    // to, so it's shown as given and kept out of the shared record.
    let Some(resets_at) = seen.resets_at else {
        return merged;
    };
    if resets_at <= now {
        // Old news about a window that's over. Shown as given, but it mustn't
        // steer the trend for the window we're in now.
        merged.expired = true;
        return merged;
    }
    let adopt = match known {
        None => true,
        // A later reset time: a new window has begun.
        Some(k) if resets_at > k.resets_at + SAME_WINDOW => true,
        // An earlier one: a view of a window that's already over.
        Some(k) if resets_at < k.resets_at - SAME_WINDOW => fresh,
        Some(k) if k.lowered => fresh && (seen.used > k.used || seen.used < k.used - REAL_DROP),
        Some(k) => seen.used > k.used || (fresh && seen.used < k.used - REAL_DROP),
    };
    if adopt {
        let lowered = known.is_some_and(|k| {
            (resets_at - k.resets_at).abs() <= SAME_WINDOW && (k.lowered || seen.used < k.used)
        });
        let reading = Known {
            used: seen.used,
            resets_at,
            lowered,
        };
        merged.changed |= *known != Some(reading);
        merged.rolled = before.is_some_and(|b| (resets_at - b.resets_at).abs() > SAME_WINDOW);
        *known = Some(reading);
    }
    if let Some(k) = known {
        merged.window = Some(Window {
            used: k.used,
            resets_at: Some(k.resets_at),
        });
    }
    merged
}

impl Ledger {
    pub fn load(path: &Path) -> Ledger {
        util::read(path)
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .map(|value| Ledger::from_value(&value))
            .unwrap_or_default()
    }

    fn from_value(value: &Value) -> Ledger {
        let mut ledger = Ledger::default();
        if let Some(sessions) = value.get("sessions").and_then(Value::as_object) {
            for (id, entry) in sessions {
                if let Some((cost, when)) = pair(entry) {
                    ledger.sessions.insert(id.clone(), (cost, when as i64));
                }
            }
        }
        ledger.trend = value
            .get("trend")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(pair)
                    .map(|(t, x)| (t as i64, x))
                    .collect()
            })
            .unwrap_or_default();
        let limit = |name: &str| {
            let entry = value.get("limits")?.get(name)?;
            let (used, resets_at) = pair(entry)?;
            Some(Known {
                used,
                resets_at: resets_at as i64,
                lowered: entry.get(2).and_then(Value::as_u64) == Some(1),
            })
        };
        ledger.five_hour = limit("five_hour");
        ledger.weekly = limit("seven_day");
        ledger
    }

    pub fn to_json(&self) -> String {
        let sessions: Map<String, Value> = self
            .sessions
            .iter()
            .map(|(id, (cost, when))| (id.clone(), json!([micro(*cost), when])))
            .collect();
        let trend: Vec<Value> = self.trend.iter().map(|(t, x)| json!([t, x])).collect();
        let mut limits = Map::new();
        for (name, known) in [("five_hour", self.five_hour), ("seven_day", self.weekly)] {
            if let Some(known) = known {
                // The third entry is left off unless it's set, so older
                // versions, which read only the first two, still load it.
                let entry = if known.lowered {
                    json!([known.used, known.resets_at, 1])
                } else {
                    json!([known.used, known.resets_at])
                };
                limits.insert(name.to_string(), entry);
            }
        }
        json!({
            "version": VERSION,
            "sessions": sessions,
            "trend": trend,
            "limits": limits,
        })
        .to_string()
    }

    /// Takes in one observation. Returns what to show, and whether anything
    /// changed that's worth saving.
    fn apply(&mut self, seen: &Seen) -> (Observed, bool) {
        let mut changed = false;
        let mut spent = false;
        let now = seen.now;

        if let (Some(id), Some(cost)) = (seen.session, seen.cost_usd) {
            // Compare at the precision the file keeps. Otherwise a cost that
            // was rounded down on saving looks like new spend on every render,
            // and an idle session's old numbers get taken as fresh.
            let cost = micro(cost);
            match self.sessions.get_mut(id) {
                Some(entry) => {
                    // Cost only moves when the API answers. A counter that
                    // went back to zero and climbed again counts too.
                    spent = cost > entry.0 || (cost > 0.0 && cost <= entry.0 * 0.5);
                    if cost != entry.0 || now - entry.1 >= 86_400 {
                        *entry = (cost, now);
                        changed = true;
                    }
                }
                None => {
                    self.sessions.insert(id.to_string(), (cost, now));
                    changed = true;
                }
            }
        }

        // The moment a session's cost moves is also the moment it learns the
        // current limits, so its reading is the newest there is.
        let five_hour = merge(&mut self.five_hour, seen.five_hour, spent, now);
        let weekly = merge(&mut self.weekly, seen.weekly, spent, now);
        changed |= five_hour.changed || weekly.changed;
        if five_hour.rolled {
            self.trend.clear();
        }

        let trend_used = five_hour
            .window
            .as_ref()
            .filter(|_| !five_hour.expired)
            .map(|w| w.used);
        if let Some(used) = trend_used {
            self.trend
                .retain(|(t, _)| *t >= now - TREND_WINDOW && *t <= now);
            // The percentage only falls when the window rolls over, and the
            // old slope means nothing in the new one.
            if self.trend.last().is_some_and(|(_, last)| used < last - 0.5) {
                self.trend.clear();
            }
            let due = match self.trend.last() {
                None => true,
                Some((t, last)) => {
                    let gap = now - t;
                    (used != *last && gap >= TREND_SAMPLE_GAP) || gap >= TREND_HEARTBEAT
                }
            };
            if due {
                self.trend.push((now, used));
                changed = true;
            }
        }

        let observed = Observed {
            eta_minutes: trend_used.and_then(|used| self.eta(now, used)),
            five_hour: five_hour.window,
            weekly: weekly.window,
            spent,
        };
        (observed, changed)
    }

    /// Minutes until the 5-hour limit, from a straight line through the
    /// oldest sample in the last hour and now.
    fn eta(&self, now: i64, used: f64) -> Option<i64> {
        let (first_at, first_used) = *self
            .trend
            .iter()
            .find(|(t, _)| *t >= now - TREND_WINDOW && *t <= now)?;
        let minutes = (now - first_at) as f64 / 60.0;
        let climbed = used - first_used;
        if now - first_at < TREND_MIN_SPAN || climbed <= 0.01 || used >= 100.0 {
            return None;
        }
        let eta = ((100.0 - used) * minutes / climbed).round();
        (eta.is_finite() && eta < 1e9).then_some(eta as i64)
    }
}

/// Money is stored to a millionth of a dollar, which keeps the file short.
fn micro(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

fn pair(v: &Value) -> Option<(f64, f64)> {
    let items = v.as_array()?;
    let a = items.first()?.as_f64()?;
    let b = items.get(1)?.as_f64()?;
    (a.is_finite() && b.is_finite()).then_some((a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000;

    fn seen<'a>(session: &'a str, cost: f64, now: i64) -> Seen<'a> {
        Seen {
            session: Some(session),
            cost_usd: Some(cost),
            five_hour: None,
            weekly: None,
            now,
        }
    }

    /// One session's view of the limits at a moment in time.
    fn reading(
        ledger: &mut Ledger,
        session: &str,
        cost: f64,
        used: f64,
        resets_at: i64,
        now: i64,
    ) -> (Observed, bool) {
        let window = Window {
            used,
            resets_at: Some(resets_at),
        };
        let mut s = seen(session, cost, now);
        s.five_hour = Some(&window);
        s.weekly = Some(&window);
        ledger.apply(&s)
    }

    fn shown(result: &(Observed, bool)) -> f64 {
        result.0.five_hour.as_ref().unwrap().used
    }

    #[test]
    fn notices_when_a_session_has_just_spent() {
        let mut ledger = Ledger::default();
        // First sight is only a starting point.
        assert!(!ledger.apply(&seen("a", 12.0, T0)).0.spent);
        assert!(ledger.apply(&seen("a", 12.5, T0 + 10)).0.spent);
        // Nothing new: no spend, and nothing to save.
        let (observed, changed) = ledger.apply(&seen("a", 12.5, T0 + 20));
        assert!(!observed.spent && !changed);
        // A tiny step back is noise. A counter back near zero has been reset.
        assert!(!ledger.apply(&seen("a", 12.49, T0 + 30)).0.spent);
        assert!(ledger.apply(&seen("a", 0.25, T0 + 40)).0.spent);
        assert_eq!(ledger.sessions["a"], (0.25, T0 + 40));
    }

    #[test]
    fn a_saved_cost_is_not_mistaken_for_new_spend() {
        let mut ledger = Ledger::default();
        // Claude Code reports more decimals than the file keeps, and this one
        // rounds down when it's saved.
        let cost = 333.951_597_4;
        ledger.apply(&seen("a", cost, T0));
        let mut back = Ledger::from_value(&serde_json::from_str(&ledger.to_json()).unwrap());
        let (observed, changed) = back.apply(&seen("a", cost, T0 + 10));
        assert!(!observed.spent && !changed);
    }

    #[test]
    fn eta_follows_the_recent_slope() {
        let mut ledger = Ledger::default();
        let mut look = |used: f64, now: i64| {
            let window = Window {
                used,
                resets_at: None,
            };
            let mut s = seen("a", 0.0, now);
            s.five_hour = Some(&window);
            ledger.apply(&s).0.eta_minutes
        };
        assert_eq!(look(40.0, T0), None);
        // Too little history to trust yet.
        assert_eq!(look(41.0, T0 + 120), None);
        // Ten points in five minutes leaves 25 minutes for the remaining fifty.
        assert_eq!(look(50.0, T0 + 300), Some(25));
        // An hour on, the old samples have aged out and usage is flat: no ETA.
        assert_eq!(look(50.0, T0 + 4000), None);
        assert_eq!(look(50.0, T0 + 4300), None);
        // A full window has none either.
        assert_eq!(look(100.0, T0 + 4400), None);
        // The window rolled over: forget the old slope.
        assert_eq!(look(2.0, T0 + 4500), None);
        assert_eq!(ledger.trend.len(), 1);
    }

    #[test]
    fn an_idle_session_shows_what_the_busy_one_learned() {
        let mut ledger = Ledger::default();
        let reset = T0 + 9000;
        reading(&mut ledger, "busy", 1.0, 40.0, reset, T0);
        reading(&mut ledger, "idle", 5.0, 40.0, reset, T0);
        // The busy session keeps working and its usage climbs...
        reading(&mut ledger, "busy", 2.0, 55.0, reset, T0 + 300);
        // ...while the idle one still carries the number from its last reply.
        let idle = reading(&mut ledger, "idle", 5.0, 40.0, reset + 2, T0 + 310);
        assert_eq!(shown(&idle), 55.0);
        assert_eq!(idle.0.weekly.as_ref().unwrap().used, 55.0);
        assert!(!idle.1, "a stale reading is nothing to save");
        // Its stale number didn't disturb the trend either: fifteen points in
        // five minutes, forty-five to go.
        assert_eq!(idle.0.eta_minutes, Some(16));
    }

    #[test]
    fn a_session_that_just_heard_from_the_api_is_believed() {
        let mut ledger = Ledger::default();
        let reset = T0 + 9000;
        reading(&mut ledger, "a", 1.0, 60.0, reset, T0);
        // No new spend, lower number: old news.
        assert_eq!(
            shown(&reading(&mut ledger, "a", 1.0, 50.0, reset, T0 + 10)),
            60.0
        );
        // New spend and a number a hair lower: two sessions racing, keep ours.
        reading(&mut ledger, "b", 1.0, 61.0, reset, T0 + 20);
        assert_eq!(
            shown(&reading(&mut ledger, "a", 1.5, 60.0, reset, T0 + 30)),
            61.0
        );
        // Anyone reporting more is believed.
        assert_eq!(
            shown(&reading(&mut ledger, "b", 1.0, 70.0, reset, T0 + 40)),
            70.0
        );
        // New spend and a clearly lower number: usage really was adjusted.
        assert_eq!(
            shown(&reading(&mut ledger, "a", 2.0, 50.0, reset, T0 + 50)),
            50.0
        );
    }

    #[test]
    fn an_early_reset_is_not_undone_by_sessions_that_missed_it() {
        let mut ledger = Ledger::default();
        let reset = T0 + 86_400;
        // The week is nearly gone when it's reset early. The reset time stays.
        reading(&mut ledger, "busy", 1.0, 97.0, reset, T0);
        reading(&mut ledger, "idle", 5.0, 97.0, reset, T0);
        assert_eq!(
            shown(&reading(&mut ledger, "busy", 2.0, 3.0, reset, T0 + 60)),
            3.0
        );
        // The idle session hasn't heard from the API since, so it still says
        // 97. That used to win, and the line flipped between the two.
        let idle = reading(&mut ledger, "idle", 5.0, 97.0, reset, T0 + 70);
        assert_eq!(shown(&idle), 3.0);
        assert!(!idle.1, "a stale reading is nothing to save");
        // Fresh readings still move it, up as usual...
        assert_eq!(
            shown(&reading(&mut ledger, "busy", 3.0, 4.0, reset, T0 + 120)),
            4.0
        );
        // ...without letting the old number back in.
        assert_eq!(
            shown(&reading(&mut ledger, "idle", 5.0, 97.0, reset, T0 + 130)),
            4.0
        );
        // Once the idle session hears back, it knows too.
        assert_eq!(
            shown(&reading(&mut ledger, "idle", 6.0, 5.0, reset, T0 + 140)),
            5.0
        );
        // Every render is its own process, so this has to survive a save.
        let back = Ledger::from_value(&serde_json::from_str(&ledger.to_json()).unwrap());
        assert_eq!(back.weekly, ledger.weekly);
        assert!(back.weekly.unwrap().lowered);
        // The next window starts with a clean slate.
        reading(&mut ledger, "busy", 4.0, 1.0, reset + 7 * 86_400, T0 + 200);
        assert!(!ledger.weekly.unwrap().lowered);
        assert_eq!(
            shown(&reading(
                &mut ledger,
                "idle",
                6.0,
                2.0,
                reset + 7 * 86_400,
                T0 + 210
            )),
            2.0
        );
    }

    #[test]
    fn a_new_window_replaces_the_old_and_restarts_the_trend() {
        let mut ledger = Ledger::default();
        let reset = T0 + 600;
        reading(&mut ledger, "a", 1.0, 80.0, reset, T0);
        reading(&mut ledger, "a", 2.0, 90.0, reset, T0 + 300);
        assert_eq!(ledger.trend.len(), 2);
        // After the reset another session reports from the new window.
        let next = reading(&mut ledger, "b", 1.0, 3.0, reset + 18_000, T0 + 700);
        assert_eq!(shown(&next), 3.0);
        assert_eq!(ledger.trend, vec![(T0 + 700, 3.0)]);
        // A straggler still describing the old window is shown as it stands,
        // and changes nothing.
        let straggler = reading(&mut ledger, "a", 2.0, 90.0, reset, T0 + 710);
        assert_eq!(shown(&straggler), 90.0);
        assert_eq!(straggler.0.eta_minutes, None);
        assert_eq!(ledger.five_hour.unwrap().used, 3.0);
        assert_eq!(ledger.trend, vec![(T0 + 700, 3.0)]);
    }

    #[test]
    fn nothing_is_invented_for_a_session_without_limits() {
        let mut ledger = Ledger::default();
        reading(&mut ledger, "plan", 1.0, 60.0, T0 + 9000, T0);
        let api_key = ledger.apply(&seen("key", 1.0, T0 + 10)).0;
        assert!(api_key.five_hour.is_none() && api_key.weekly.is_none());
    }

    #[test]
    fn a_finished_window_is_forgotten() {
        let mut ledger = Ledger::default();
        reading(&mut ledger, "a", 1.0, 60.0, T0 + 100, T0);
        reading(&mut ledger, "a", 1.0, 60.0, T0 + 100, T0 + 200);
        assert!(ledger.five_hour.is_none());
    }

    #[test]
    fn trend_sampling_is_bounded() {
        let mut ledger = Ledger::default();
        let mut look = |used: f64, now: i64| {
            let window = Window {
                used,
                resets_at: None,
            };
            let mut s = seen("a", 0.0, now);
            s.five_hour = Some(&window);
            ledger.apply(&s).1
        };
        assert!(look(10.0, T0));
        assert!(!look(10.4, T0 + 5));
        assert!(look(10.4, T0 + 20));
        assert!(!look(10.4, T0 + 50));
        assert!(look(10.4, T0 + 80));
    }

    #[test]
    fn survives_a_round_trip_and_ignores_junk() {
        let mut ledger = Ledger::default();
        reading(&mut ledger, "a", 1.123_456_789, 12.5, T0 + 9000, T0);
        let back = Ledger::from_value(&serde_json::from_str(&ledger.to_json()).unwrap());
        assert_eq!(back.sessions["a"], (1.123_457, T0));
        assert_eq!(back.trend, ledger.trend);
        assert_eq!(back.five_hour, ledger.five_hour);
        assert_eq!(back.weekly.unwrap().resets_at, T0 + 9000);

        let junk = serde_json::from_str(
            r#"{"sessions":{"a":"x","b":[1]},"trend":[[1],"no",[2,"3"]],"limits":7,"days":{"old":1}}"#,
        )
        .unwrap();
        assert_eq!(Ledger::from_value(&junk), Ledger::default());
    }
}
