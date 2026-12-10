//! The ledger: a small local record of what Claude Code has told us.
//!
//! Every render carries the session's running cost and the official usage
//! percentages. On their own those are single numbers. Remembered over time,
//! across every open session, they become the things worth showing: how fast
//! money is going out, how much went today, and how long until the limit at
//! the current pace.
//!
//! It also evens out what the sessions know. Each one only hears about the
//! rate limits when it talks to the API, so an idle session goes on reporting
//! whatever was true an hour ago. The ledger keeps the newest reading from
//! any of them, and every status line shows that.
//!
//! Nothing here reads transcripts or prices tokens. The dollar figures are
//! Claude Code's own, so there's no price table to fall out of date.
//!
//! Many sessions render at once, so the file is only ever replaced whole,
//! under a lock that is never waited on. A render that finds the lock busy
//! works from what it read and leaves the saving to the next one: the last
//! seen cost hasn't moved, so nothing is lost.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Map, Value};

use crate::paths::Paths;
use crate::payload::Window;
use crate::timefmt;
use crate::util;

/// Spend events are kept a little longer than the longest burn window.
const EVENT_RETENTION: i64 = 65 * 60;
/// The time-to-limit estimate looks at the last hour of 5-hour usage.
const TREND_WINDOW: i64 = 60 * 60;
/// It needs at least this much history before it says anything.
const TREND_MIN_SPAN: i64 = 3 * 60;
/// A changed percentage is sampled at most this often...
const TREND_SAMPLE_GAP: i64 = 15;
/// ...and an unchanged one this often, to show we were still watching.
const TREND_HEARTBEAT: i64 = 60;
/// Spend events this close together are merged.
const EVENT_MERGE_GAP: i64 = 15;
/// Burn is averaged over at least this long, so one response can't spike it.
const BURN_MIN_SPAN: i64 = 5 * 60;
const DAYS_KEPT: i64 = 62;
const SESSION_RETENTION: i64 = 30 * 86_400;
/// A session first seen this young has its whole cost counted as new spend.
const FRESH_SESSION_MS: f64 = 5.0 * 60.0 * 1000.0;
/// Two readings are of the same rate-limit window if their reset times are
/// this close.
const SAME_WINDOW: i64 = 60;
/// Usage only climbs within a window. A fresh reading this far below what we
/// have is a real correction; anything closer is two sessions racing.
const REAL_DROP: f64 = 2.0;

/// What one render observed.
pub struct Seen<'a> {
    pub session: Option<&'a str>,
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<f64>,
    pub five_hour: Option<&'a Window>,
    pub weekly: Option<&'a Window>,
    pub now: i64,
}

/// What the ledger can say after an observation. All money is in USD.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    /// Spend per hour across every session, or `None` when nothing was spent
    /// inside the burn window.
    pub burn_per_hour: Option<f64>,
    pub spent_today: f64,
    pub spent_week: f64,
    pub spent_month: f64,
    /// Minutes until the 5-hour limit at the recent pace.
    pub eta_minutes: Option<i64>,
    /// The newest reading of each limit from any session. `None` when this
    /// session's payload didn't carry that limit at all.
    pub five_hour: Option<Window>,
    pub weekly: Option<Window>,
}

/// The newest reading we have of one rate-limit window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Known {
    used: f64,
    resets_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ledger {
    /// Session id to (last seen cost, when).
    sessions: BTreeMap<String, (f64, i64)>,
    /// Recent spend as (when, how much).
    events: Vec<(i64, f64)>,
    /// Spend per local calendar day, keyed `YYYY-MM-DD`.
    days: BTreeMap<String, f64>,
    /// Recent 5-hour usage as (when, percent used).
    trend: Vec<(i64, f64)>,
    five_hour: Option<Known>,
    weekly: Option<Known>,
}

/// Records an observation and returns the resulting stats. This is the only
/// thing the render path calls, and it never blocks.
pub fn observe(paths: &Paths, seen: &Seen, burn_window_min: i64) -> Stats {
    let today = timefmt::local_day(seen.now);
    let lock = util::try_lock(&paths.ledger_lock());
    let file = paths.ledger_file();
    let mut ledger = Ledger::load(&file);
    let applied = ledger.apply(seen, today);
    if applied.change != Change::None && lock.is_some() {
        ledger.prune(seen.now, today);
        let _ = util::write_atomic(&file, ledger.to_json().as_bytes(), 0o600);
        if applied.change == Change::NewSession {
            util::sweep_stale_tmp(&paths.state_dir, seen.now);
        }
    }
    Stats {
        five_hour: applied.five_hour,
        weekly: applied.weekly,
        ..ledger.stats(seen.now, today, burn_window_min, applied.trend_used)
    }
}

/// Reads the stats without recording anything. For `doctor` and the panel.
pub fn peek(paths: &Paths, now: i64, burn_window_min: i64) -> (Stats, usize) {
    let ledger = Ledger::load(&paths.ledger_file());
    let stats = ledger.stats(now, timefmt::local_day(now), burn_window_min, None);
    (stats, ledger.sessions.len())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    None,
    Updated,
    NewSession,
}

/// The result of recording one observation.
struct Applied {
    change: Change,
    five_hour: Option<Window>,
    weekly: Option<Window>,
    /// The 5-hour usage to estimate from, when the reading is a current one.
    trend_used: Option<f64>,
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
        Some(k) => seen.used > k.used || (fresh && seen.used < k.used - REAL_DROP),
    };
    if adopt {
        let reading = Known {
            used: seen.used,
            resets_at,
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
        if let Some(days) = value.get("days").and_then(Value::as_object) {
            for (day, spent) in days {
                if let Some(spent) = spent.as_f64().filter(|s| s.is_finite() && *s >= 0.0) {
                    ledger.days.insert(day.clone(), spent);
                }
            }
        }
        ledger.events = series(value.get("events"));
        ledger.trend = series(value.get("trend"));
        let limit = |name: &str| {
            let (used, resets_at) = pair(value.get("limits")?.get(name)?)?;
            Some(Known {
                used,
                resets_at: resets_at as i64,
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
        let days: Map<String, Value> = self
            .days
            .iter()
            .map(|(day, spent)| (day.clone(), json!(micro(*spent))))
            .collect();
        let list = |items: &[(i64, f64)]| -> Vec<Value> {
            items.iter().map(|(t, x)| json!([t, micro(*x)])).collect()
        };
        let mut limits = Map::new();
        for (name, known) in [("five_hour", self.five_hour), ("seven_day", self.weekly)] {
            if let Some(known) = known {
                limits.insert(name.to_string(), json!([known.used, known.resets_at]));
            }
        }
        json!({
            "version": 1,
            "sessions": sessions,
            "days": days,
            "events": list(&self.events),
            "trend": list(&self.trend),
            "limits": limits,
        })
        .to_string()
    }

    fn apply(&mut self, seen: &Seen, today: i64) -> Applied {
        let mut change = Change::None;
        let mut spent = 0.0;
        let now = seen.now;

        if let (Some(id), Some(cost)) = (seen.session, seen.cost_usd) {
            spent = match self.sessions.get_mut(id) {
                Some(entry) => {
                    let last = entry.0;
                    let spent = if cost >= last {
                        cost - last
                    } else if cost <= last * 0.5 {
                        // The counter went back to zero and has been climbing
                        // since, so everything on it now is new.
                        cost
                    } else {
                        // A small step backwards is noise, not a reset.
                        0.0
                    };
                    if cost != last || now - entry.1 >= 86_400 {
                        *entry = (cost, now);
                        change = Change::Updated;
                    }
                    spent
                }
                None => {
                    self.sessions.insert(id.to_string(), (cost, now));
                    change = Change::NewSession;
                    // A session that began minutes ago spent all of its cost
                    // just now. An older one (resumed, or already running when
                    // we were installed) is only a starting point.
                    let fresh = seen.duration_ms.is_some_and(|ms| ms <= FRESH_SESSION_MS);
                    if fresh {
                        cost
                    } else {
                        0.0
                    }
                }
            };
            if spent > 0.0 {
                *self.days.entry(timefmt::day_key(today)).or_insert(0.0) += spent;
                match self.events.last_mut() {
                    Some(last) if now >= last.0 && now - last.0 < EVENT_MERGE_GAP => {
                        last.1 += spent
                    }
                    _ => self.events.push((now, spent)),
                }
            }
        }

        // Cost only moves when the API answers, and that's also the moment a
        // session learns the current limits.
        let fresh = spent > 0.0;
        let five_hour = merge(&mut self.five_hour, seen.five_hour, fresh, now);
        let weekly = merge(&mut self.weekly, seen.weekly, fresh, now);
        if (five_hour.changed || weekly.changed) && change == Change::None {
            change = Change::Updated;
        }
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
                if change == Change::None {
                    change = Change::Updated;
                }
            }
        }

        Applied {
            change,
            five_hour: five_hour.window,
            weekly: weekly.window,
            trend_used,
        }
    }

    fn prune(&mut self, now: i64, today: i64) {
        self.events
            .retain(|(t, _)| *t > now - EVENT_RETENTION && *t <= now + 60);
        self.sessions
            .retain(|_, (_, seen)| *seen >= now - SESSION_RETENTION);
        let oldest = timefmt::day_key(today - DAYS_KEPT);
        self.days.retain(|day, _| *day >= oldest);
    }

    pub fn stats(
        &self,
        now: i64,
        today: i64,
        burn_window_min: i64,
        five_hour_used: Option<f64>,
    ) -> Stats {
        let window = burn_window_min * 60;
        let recent: Vec<&(i64, f64)> = self
            .events
            .iter()
            .filter(|(t, _)| *t > now - window && *t <= now)
            .collect();
        let spent: f64 = recent.iter().map(|(_, x)| x).sum();
        let burn_per_hour = recent.first().filter(|_| spent > 0.0).map(|(first, _)| {
            // Average over the time since spending picked up, so a burst after
            // a quiet spell shows its real pace instead of being diluted across
            // the whole window.
            let span = (now - first).clamp(BURN_MIN_SPAN.min(window), window);
            spent * 3600.0 / span as f64
        });

        let over = |days: i64| -> f64 {
            (0..days)
                .filter_map(|back| self.days.get(&timefmt::day_key(today - back)))
                .sum()
        };

        let eta_minutes = five_hour_used.and_then(|used| {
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
        });

        Stats {
            burn_per_hour,
            spent_today: over(1),
            spent_week: over(7),
            spent_month: over(30),
            eta_minutes,
            five_hour: None,
            weekly: None,
        }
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

fn series(v: Option<&Value>) -> Vec<(i64, f64)> {
    v.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(pair)
                .map(|(t, x)| (t as i64, x))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000;
    const DAY: i64 = 20_833; // local day number is passed in, so any value works

    fn seen<'a>(session: &'a str, cost: f64, now: i64) -> Seen<'a> {
        Seen {
            session: Some(session),
            cost_usd: Some(cost),
            duration_ms: Some(3_600_000.0),
            five_hour: None,
            weekly: None,
            now,
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn first_sight_of_an_old_session_is_only_a_baseline() {
        let mut ledger = Ledger::default();
        assert_eq!(
            ledger.apply(&seen("a", 12.0, T0), DAY).change,
            Change::NewSession
        );
        let stats = ledger.stats(T0, DAY, 30, None);
        assert_eq!(stats.burn_per_hour, None);
        assert_eq!(stats.spent_today, 0.0);
    }

    #[test]
    fn a_fresh_session_counts_from_zero() {
        let mut ledger = Ledger::default();
        let mut first = seen("a", 0.30, T0);
        first.duration_ms = Some(40_000.0);
        ledger.apply(&first, DAY);
        assert!(close(ledger.stats(T0, DAY, 30, None).spent_today, 0.30));
    }

    #[test]
    fn spend_adds_up_across_sessions() {
        let mut ledger = Ledger::default();
        ledger.apply(&seen("a", 1.0, T0), DAY);
        ledger.apply(&seen("b", 5.0, T0), DAY);
        ledger.apply(&seen("a", 1.5, T0 + 600), DAY);
        ledger.apply(&seen("b", 6.5, T0 + 1200), DAY);
        // No change, so nothing to save.
        assert_eq!(
            ledger.apply(&seen("b", 6.5, T0 + 1210), DAY).change,
            Change::None
        );

        let stats = ledger.stats(T0 + 1800, DAY, 30, None);
        assert!(close(stats.spent_today, 2.0));
        // $2 over the 20 minutes since spending started is $6 an hour.
        assert!(close(stats.burn_per_hour.unwrap(), 6.0));
        // A 15-minute window only catches the second event.
        let narrow = ledger.stats(T0 + 1800, DAY, 15, None);
        assert!(close(narrow.burn_per_hour.unwrap(), 1.5 * 3600.0 / 600.0));
        // Half an hour later it has all aged out.
        assert_eq!(ledger.stats(T0 + 3700, DAY, 30, None).burn_per_hour, None);
    }

    #[test]
    fn one_response_cannot_spike_the_burn_rate() {
        let mut ledger = Ledger::default();
        ledger.apply(&seen("a", 1.0, T0), DAY);
        ledger.apply(&seen("a", 2.0, T0 + 10), DAY);
        // $1 a few seconds ago is averaged over five minutes, not ten seconds.
        let stats = ledger.stats(T0 + 12, DAY, 30, None);
        assert!(close(stats.burn_per_hour.unwrap(), 12.0));
    }

    #[test]
    fn a_reset_counter_starts_a_new_tally() {
        let mut ledger = Ledger::default();
        ledger.apply(&seen("a", 10.0, T0), DAY);
        ledger.apply(&seen("a", 0.25, T0 + 60), DAY);
        assert!(close(
            ledger.stats(T0 + 60, DAY, 30, None).spent_today,
            0.25
        ));
        ledger.apply(&seen("a", 0.75, T0 + 120), DAY);
        assert!(close(
            ledger.stats(T0 + 120, DAY, 30, None).spent_today,
            0.75
        ));
        // A tiny step back is treated as noise and never double counts.
        ledger.apply(&seen("a", 0.74, T0 + 180), DAY);
        ledger.apply(&seen("a", 0.80, T0 + 240), DAY);
        assert!(close(
            ledger.stats(T0 + 240, DAY, 30, None).spent_today,
            0.81
        ));
    }

    #[test]
    fn daily_totals_roll_into_week_and_month() {
        let mut ledger = Ledger::default();
        ledger.apply(&seen("a", 0.0, T0), DAY - 40);
        ledger.apply(&seen("a", 1.0, T0 + 1), DAY - 40);
        ledger.apply(&seen("a", 3.0, T0 + 2), DAY - 10);
        ledger.apply(&seen("a", 7.0, T0 + 3), DAY - 6);
        ledger.apply(&seen("a", 15.0, T0 + 4), DAY);
        let stats = ledger.stats(T0 + 5, DAY, 30, None);
        assert!(close(stats.spent_today, 8.0));
        assert!(close(stats.spent_week, 12.0));
        assert!(close(stats.spent_month, 14.0));
        ledger.prune(T0 + 5, DAY + 30);
        assert_eq!(ledger.days.len(), 3);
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
            ledger.apply(&s, DAY);
            ledger.stats(now, DAY, 30, Some(used)).eta_minutes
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

    /// One session's view of the 5-hour limit at a moment in time.
    fn reading(
        ledger: &mut Ledger,
        session: &str,
        cost: f64,
        used: f64,
        resets_at: i64,
        now: i64,
    ) -> Applied {
        let window = Window {
            used,
            resets_at: Some(resets_at),
        };
        let mut s = seen(session, cost, now);
        s.five_hour = Some(&window);
        s.weekly = Some(&window);
        ledger.apply(&s, DAY)
    }

    fn shown(applied: &Applied) -> f64 {
        applied.five_hour.as_ref().unwrap().used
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
        assert_eq!(idle.weekly.unwrap().used, 55.0);
        assert_eq!(idle.change, Change::None);
        // Its stale number didn't disturb the trend either: fifteen points in
        // five minutes, forty-five to go.
        assert_eq!(
            ledger.stats(T0 + 310, DAY, 30, Some(55.0)).eta_minutes,
            Some(16)
        );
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
        // New spend and a clearly lower number: usage really was adjusted.
        assert_eq!(
            shown(&reading(&mut ledger, "a", 1.5, 50.0, reset, T0 + 20)),
            50.0
        );
        // New spend and a number a hair lower: two sessions racing, keep ours.
        reading(&mut ledger, "b", 1.0, 51.0, reset, T0 + 30);
        assert_eq!(
            shown(&reading(&mut ledger, "a", 2.0, 50.0, reset, T0 + 40)),
            51.0
        );
        // Anyone reporting more is always believed.
        assert_eq!(
            shown(&reading(&mut ledger, "b", 1.0, 70.0, reset, T0 + 50)),
            70.0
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
        // A straggler still describing the old window is corrected.
        let straggler = reading(&mut ledger, "a", 2.0, 90.0, reset, T0 + 710);
        assert_eq!(shown(&straggler), 90.0);
        assert_eq!(ledger.five_hour.unwrap().used, 3.0);
    }

    #[test]
    fn nothing_is_invented_for_a_session_without_limits() {
        let mut ledger = Ledger::default();
        reading(&mut ledger, "plan", 1.0, 60.0, T0 + 9000, T0);
        let api_key = ledger.apply(&seen("key", 1.0, T0 + 10), DAY);
        assert!(api_key.five_hour.is_none() && api_key.weekly.is_none());
    }

    #[test]
    fn a_finished_window_is_forgotten() {
        let mut ledger = Ledger::default();
        reading(&mut ledger, "a", 1.0, 60.0, T0 + 100, T0);
        let trend = ledger.trend.clone();
        // Past the reset, an old reading is shown as given, but it isn't kept
        // and it doesn't feed the trend.
        let late = reading(&mut ledger, "a", 1.0, 75.0, T0 + 100, T0 + 200);
        assert_eq!(shown(&late), 75.0);
        assert_eq!(late.trend_used, None);
        assert!(ledger.five_hour.is_none());
        assert_eq!(ledger.trend, trend);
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
            ledger.apply(&s, DAY).change
        };
        assert_ne!(look(10.0, T0), Change::None);
        assert_eq!(look(10.4, T0 + 5), Change::None);
        assert_eq!(look(10.4, T0 + 20), Change::Updated);
        assert_eq!(look(10.4, T0 + 50), Change::None);
        assert_eq!(look(10.4, T0 + 80), Change::Updated);
    }

    #[test]
    fn survives_a_round_trip_and_ignores_junk() {
        let mut ledger = Ledger::default();
        let window = Window {
            used: 12.5,
            resets_at: Some(T0 + 9000),
        };
        let mut s = seen("a", 1.0, T0);
        s.five_hour = Some(&window);
        s.weekly = Some(&window);
        ledger.apply(&s, DAY);
        ledger.apply(&seen("a", 1.123_456_789, T0 + 30), DAY);
        let back = Ledger::from_value(&serde_json::from_str(&ledger.to_json()).unwrap());
        assert_eq!(back.sessions["a"], (1.123_457, T0 + 30));
        assert_eq!(back.trend, ledger.trend);
        assert_eq!(back.events.len(), 1);
        assert_eq!(back.five_hour, ledger.five_hour);
        assert_eq!(back.weekly.unwrap().resets_at, T0 + 9000);

        let junk = serde_json::from_str(
            r#"{"sessions":{"a":"x","b":[1]},"events":[[1],"no",[2,"3"]],"days":7}"#,
        )
        .unwrap();
        assert_eq!(Ledger::from_value(&junk), Ledger::default());
    }

    #[test]
    fn prune_drops_what_is_too_old_to_matter() {
        let mut ledger = Ledger::default();
        ledger.apply(&seen("old", 1.0, T0 - SESSION_RETENTION - 10), DAY);
        ledger.apply(&seen("a", 1.0, T0 - 7200), DAY);
        ledger.apply(&seen("a", 2.0, T0 - 7100), DAY);
        ledger.apply(&seen("a", 3.0, T0 - 60), DAY);
        ledger.prune(T0, DAY);
        assert_eq!(ledger.sessions.len(), 1);
        assert_eq!(ledger.events, vec![(T0 - 60, 1.0)]);
    }
}
