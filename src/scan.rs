//! Reading Claude Code's transcripts to see what was actually used.
//!
//! Claude Code writes every exchange to a JSONL file under
//! `~/.claude/projects`. Each reply from the API carries its token counts,
//! and those counts are the ground truth for cost: they cover subagents,
//! background workflows and sessions that never drew a status line, and
//! they're there from before track-usage was installed.
//!
//! Getting a correct total out of them takes a few rules that a quick
//! "sum the tokens" misses:
//!
//! - A reply is written once per content block, so most requests appear
//!   several times. Each is counted once, by message id and request id. A
//!   resumed or forked session replays earlier requests into a new file, so
//!   the memory of what's been counted spans every file.
//! - A request can contain several model calls ("iterations"), such as an
//!   advisor consulted mid-reply. Those run on their own model at their own
//!   price and are not included in the request's headline token counts.
//! - Cache writes cost more when they're kept for an hour than for five
//!   minutes, and the two are recorded separately.
//!
//! The scan runs in a detached process, never in a render. It reads only what
//! was appended since last time, and keeps token counts per day and model
//! rather than dollars, so history outlives Claude Code's own transcript
//! cleanup and is re-priced whenever the price table changes.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use memchr::memmem;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::background;
use crate::paths::Paths;
use crate::prices::{Table, Tokens};
use crate::timefmt;
use crate::util;

/// The hidden subcommand a background scan runs under.
pub const COMMAND: &str = "__scan";

/// While a session is spending, look at its transcript at most this often.
const BUSY_GAP: i64 = 15;
/// Even when this session is quiet, check for work done elsewhere this often.
const IDLE_GAP: i64 = 300;
/// Between full sweeps, a scan only reads the session that asked for it.
const SWEEP_GAP: i64 = 120;
/// Per-minute usage is kept a little longer than the longest burn window.
const RECENT_WINDOW: i64 = 65 * 60;
/// Burn is averaged over at least this long, so one reply can't spike it.
const BURN_MIN_SPAN: i64 = 5 * 60;
const DAYS_KEPT: i64 = 400;
/// How many days a render needs: enough for the 30-day spend panel.
const SUMMARY_DAYS: i64 = 35;
const SESSION_KEPT: i64 = 3 * 86_400;
/// Read positions are only remembered for files that changed recently. An
/// older file that grows again is simply re-read; nothing is counted twice.
const POSITION_KEPT: i64 = 2 * 86_400;
/// Counted requests are remembered this long, which is twice as long as
/// Claude Code keeps transcripts by default.
const SEEN_DAYS: i64 = 60;
const SEEN_RECORD: usize = 12;
/// The layout of the scanner's own state, which holds the long-term history.
/// A file with any other version is discarded and rebuilt from the
/// transcripts, and those only go back a month. So don't change this without
/// also teaching `State::load` to carry the old `days` forward.
const STATE_VERSION: u64 = 2;
/// The layout of the summary a render reads. It's rewritten by every scan, so
/// this one is free to change.
const SUMMARY_VERSION: u64 = 2;

// ----- what a render reads -----

/// The scanner's results, cut down to what a render needs: dollars already
/// worked out, so a render has only a handful of numbers to add up.
#[derive(Debug, Default, PartialEq)]
pub struct Usage {
    pub scanned_at: i64,
    /// Spend per local calendar day.
    days: BTreeMap<String, Figure>,
    /// Spend per minute for the last hour or so.
    recent: Vec<(i64, Figure)>,
}

/// A dollar figure, and whether some of the usage behind it had no price.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Figure {
    pub usd: f64,
    /// True when part of the usage was on a model missing from the price
    /// table, so the real figure is higher.
    pub partial: bool,
}

impl Figure {
    fn add(&mut self, other: &Figure) {
        self.usd += other.usd;
        self.partial |= other.partial;
    }

    fn to_json(self) -> Value {
        json!([self.usd, self.partial])
    }

    fn from_json(value: &Value) -> Option<Figure> {
        let items = value.as_array()?;
        Some(Figure {
            usd: items
                .first()?
                .as_f64()
                .filter(|usd| usd.is_finite() && *usd >= 0.0)?,
            partial: items.get(1)?.as_bool()?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spend {
    /// Dollars per hour across everything, or `None` when nothing was used
    /// inside the burn window.
    pub burn_per_hour: Option<Figure>,
    pub today: Figure,
    pub week: Figure,
    pub month: Figure,
}

impl Usage {
    pub fn load(paths: &Paths) -> Usage {
        let Some(value) = util::read(&paths.usage_file())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(|value| value.get("version").and_then(Value::as_u64) == Some(SUMMARY_VERSION))
        else {
            return Usage::default();
        };
        let mut usage = Usage {
            scanned_at: value.get("scanned_at").and_then(Value::as_i64).unwrap_or(0),
            ..Usage::default()
        };
        if let Some(days) = value.get("days").and_then(Value::as_object) {
            for (day, figure) in days {
                if let Some(figure) = Figure::from_json(figure) {
                    usage.days.insert(day.clone(), figure);
                }
            }
        }
        if let Some(recent) = value.get("recent").and_then(Value::as_array) {
            for item in recent {
                let minute = item.get(0).and_then(Value::as_i64);
                let figure = item.get(1).and_then(Figure::from_json);
                if let (Some(minute), Some(figure)) = (minute, figure) {
                    usage.recent.push((minute, figure));
                }
            }
        }
        usage
    }

    /// Adds up what a render shows. `today` is the local day number.
    pub fn spend(&self, now: i64, today: i64, burn_window_min: i64) -> Spend {
        let window = burn_window_min * 60;
        let mut burn = Figure::default();
        let mut first: Option<i64> = None;
        for (minute, figure) in &self.recent {
            if *minute > now - window && *minute <= now {
                burn.add(figure);
                first = Some(first.map_or(*minute, |f| f.min(*minute)));
            }
        }
        let burn_per_hour = first
            .filter(|_| burn.usd > 0.0 || burn.partial)
            .map(|first| {
                // Averaged over the time since usage picked up, so a burst
                // after a quiet spell shows its real pace rather than being
                // diluted across the whole window.
                let span = (now - first).clamp(BURN_MIN_SPAN.min(window), window);
                Figure {
                    usd: burn.usd * 3600.0 / span as f64,
                    partial: burn.partial,
                }
            });

        let over = |days: i64| {
            let mut figure = Figure::default();
            for back in 0..days {
                if let Some(day) = self.days.get(&timefmt::day_key(today - back)) {
                    figure.add(day);
                }
            }
            figure
        };

        Spend {
            burn_per_hour,
            today: over(1),
            week: over(7),
            month: over(30),
        }
    }
}

/// Starts a background scan if one is due. Called from a render; never waits.
///
/// `spent` says this session's cost has just moved, which is the cue that its
/// transcript has something new. `transcript` is the path Claude Code gave us
/// for it, so the scan can go straight there.
pub fn request_if_due(paths: &Paths, now: i64, spent: bool, transcript: Option<&str>) {
    let due = match util::age(&paths.usage_file(), now) {
        None => true,
        Some(age) => (spent && age >= BUSY_GAP) || age >= IDLE_GAP,
    };
    let just_tried =
        util::age(&paths.scan_attempt(), now).is_some_and(|age| (0..BUSY_GAP).contains(&age));
    if !due || just_tried {
        return;
    }
    // Stamped here, not by the scan, so a burst of renders starts one scan.
    util::touch(&paths.scan_attempt());
    match transcript {
        Some(path) => background::spawn(COMMAND, &[path]),
        None => background::spawn(COMMAND, &[]),
    }
}

// ----- the scan itself -----

/// Everything the scanner knows, kept between runs.
#[derive(Debug, Default, PartialEq)]
struct State {
    scanned_at: i64,
    last_sweep: i64,
    /// How many requests in the seen file are committed. Anything past this
    /// was written by a scan that didn't finish, and is ignored.
    seen_len: u64,
    /// How far into each transcript we've read.
    positions: BTreeMap<String, u64>,
    days: BTreeMap<String, BTreeMap<String, Tokens>>,
    recent: BTreeMap<(i64, String), Tokens>,
    sessions: BTreeMap<String, Session>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    /// When the session last used anything.
    pub last: i64,
    pub models: BTreeMap<String, Tokens>,
}

impl State {
    fn load(path: &Path) -> State {
        let Some(value) =
            util::read(path).and_then(|text| serde_json::from_str::<Value>(&text).ok())
        else {
            return State::default();
        };
        if value.get("version").and_then(Value::as_u64) != Some(STATE_VERSION) {
            return State::default();
        }
        let int = |name: &str| value.get(name).and_then(Value::as_i64).unwrap_or(0);
        let mut state = State {
            scanned_at: int("scanned_at"),
            last_sweep: int("last_sweep"),
            seen_len: value.get("seen_len").and_then(Value::as_u64).unwrap_or(0),
            days: days_from(value.get("days")),
            ..State::default()
        };
        if let Some(positions) = value.get("positions").and_then(Value::as_object) {
            for (path, offset) in positions {
                if let Some(offset) = offset.as_u64() {
                    state.positions.insert(path.clone(), offset);
                }
            }
        }
        for (minute, key, tokens) in recent_from(value.get("recent")) {
            state.recent.insert((minute, key), tokens);
        }
        if let Some(sessions) = value.get("sessions").and_then(Value::as_object) {
            for (id, session) in sessions {
                state.sessions.insert(
                    id.clone(),
                    Session {
                        last: session.get("last").and_then(Value::as_i64).unwrap_or(0),
                        models: models_from(session.get("models")),
                    },
                );
            }
        }
        state
    }

    fn recent_json(&self) -> Vec<Value> {
        self.recent
            .iter()
            .map(|((minute, key), tokens)| json!([minute, key, tokens.to_json()]))
            .collect()
    }

    fn to_json(&self) -> String {
        let sessions: Map<String, Value> = self
            .sessions
            .iter()
            .map(|(id, s)| {
                (
                    id.clone(),
                    json!({ "last": s.last, "models": models_json(&s.models) }),
                )
            })
            .collect();
        json!({
            "version": STATE_VERSION,
            "scanned_at": self.scanned_at,
            "last_sweep": self.last_sweep,
            "seen_len": self.seen_len,
            "positions": self.positions,
            "days": days_json(self.days.iter()),
            "recent": self.recent_json(),
            "sessions": sessions,
        })
        .to_string()
    }

    /// What a render needs, as its own small file: the same usage, priced
    /// with the table as it stands now. Every scan rewrites it, so a newer
    /// table re-prices everything on record without a transcript being re-read.
    fn summary_json(&self, table: &Table, today: i64) -> String {
        let oldest = timefmt::day_key(today - SUMMARY_DAYS);
        let days: Map<String, Value> = self
            .days
            .range(oldest..)
            .map(|(day, models)| (day.clone(), price(table, models).to_json()))
            .collect();
        let mut minutes: BTreeMap<i64, Figure> = BTreeMap::new();
        for ((minute, key), tokens) in &self.recent {
            let one = BTreeMap::from([(key.clone(), *tokens)]);
            minutes.entry(*minute).or_default().add(&price(table, &one));
        }
        let recent: Vec<Value> = minutes
            .iter()
            .map(|(minute, figure)| json!([minute, figure.to_json()]))
            .collect();
        json!({
            "version": SUMMARY_VERSION,
            "scanned_at": self.scanned_at,
            "prices": table.updated,
            "days": days,
            "recent": recent,
        })
        .to_string()
    }

    fn add(&mut self, key: String, tokens: Tokens, at: i64, session: Option<&str>, now: i64) {
        let day = timefmt::day_key(timefmt::local_day(at));
        self.days
            .entry(day)
            .or_default()
            .entry(key.clone())
            .or_default()
            .add(&tokens);
        if at > now - RECENT_WINDOW && at <= now + 60 {
            self.recent
                .entry((at - at.rem_euclid(60), key.clone()))
                .or_default()
                .add(&tokens);
        }
        if let Some(id) = session.filter(|_| at > now - SESSION_KEPT) {
            let entry = self.sessions.entry(id.to_string()).or_default();
            entry.last = entry.last.max(at);
            entry.models.entry(key).or_default().add(&tokens);
        }
    }

    fn prune(&mut self, now: i64, today: i64) {
        self.recent
            .retain(|(minute, _), _| *minute > now - RECENT_WINDOW);
        self.sessions.retain(|_, s| s.last > now - SESSION_KEPT);
        let oldest = timefmt::day_key(today - DAYS_KEPT);
        self.days.retain(|day, _| *day >= oldest);
        self.positions.retain(|path, _| {
            util::age(Path::new(path), now).is_some_and(|age| age < POSITION_KEPT)
        });
    }
}

/// Runs one scan. `hint` is the transcript of the session that asked.
pub fn run(paths: &Paths, hint: Option<&str>) -> i32 {
    let Some(_lock) = util::try_lock(&paths.scan_lock()) else {
        return 0;
    };
    let now = util::now();
    let today = timefmt::local_day(now);
    let table = Table::load(paths);
    let mut state = State::load(&paths.scan_file());
    // Most scans find nothing new. The record of counted requests is the
    // biggest thing we keep, so it's only read once there's a line to check.
    let mut seen = Lazy {
        path: paths.seen_file(),
        committed: state.seen_len,
        today: now.div_euclid(86_400),
        loaded: None,
    };

    let roots = paths.transcript_roots();
    let hinted = hint.and_then(|path| session_files(Path::new(path), &roots));
    let sweep = hinted.is_none() || state.last_sweep == 0 || now - state.last_sweep >= SWEEP_GAP;
    {
        let mut scanner = Scanner {
            table: &table,
            state: &mut state,
            seen: &mut seen,
            finder: memmem::Finder::new(b"\"usage\":"),
            now,
        };
        if sweep {
            // Anything untouched since the last sweep has nothing new in it.
            let since = scanner.state.last_sweep;
            let mut files = Vec::new();
            for root in &roots {
                walk(root, 0, &mut files);
            }
            for file in files {
                let changed = fs::metadata(&file)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                    .is_none_or(|m| m.as_secs() as i64 >= since - 2);
                if changed {
                    scanner.read(&file);
                }
            }
        } else {
            for file in hinted.unwrap_or_default() {
                scanner.read(&file);
            }
        }
    }

    state.scanned_at = now;
    if sweep {
        state.last_sweep = now;
    }
    state.prune(now, today);
    // The order matters. Requests are appended to the seen file first, but
    // only count once the state naming the new length is in place. A scan
    // that dies in between leaves the old state, which re-reads those lines
    // and counts them properly next time.
    if let Some(seen) = seen.loaded.as_mut() {
        let Ok(seen_len) = seen.commit() else {
            return 1;
        };
        state.seen_len = seen_len;
    }
    if util::write_atomic(&paths.scan_file(), state.to_json().as_bytes(), 0o600).is_err() {
        return 1;
    }
    let _ = util::write_atomic(
        &paths.usage_file(),
        state.summary_json(&table, today).as_bytes(),
        0o600,
    );
    util::sweep_stale_tmp(&paths.state_dir, now);
    0
}

/// Everything on record, for reports and for `doctor`.
pub struct Snapshot {
    /// How many distinct API requests have been counted.
    pub requests: u64,
    /// Tokens per local calendar day, oldest first.
    pub days: BTreeMap<String, BTreeMap<String, Tokens>>,
    /// What each recent session has used, for comparing with the cost Claude
    /// Code itself reported.
    pub sessions: BTreeMap<String, Session>,
}

pub fn snapshot(paths: &Paths) -> Snapshot {
    let state = State::load(&paths.scan_file());
    Snapshot {
        requests: state.seen_len,
        days: state.days,
        sessions: state.sessions,
    }
}

/// What a set of per-model token counts costs.
pub fn price(table: &Table, models: &BTreeMap<String, Tokens>) -> Figure {
    let mut figure = Figure::default();
    for (key, tokens) in models {
        match table.cost(key, tokens) {
            Some(cost) => figure.usd += cost,
            None => figure.partial |= !tokens.is_zero(),
        }
    }
    figure
}

struct Scanner<'a> {
    table: &'a Table,
    state: &'a mut State,
    seen: &'a mut Lazy,
    finder: memmem::Finder<'static>,
    now: i64,
}

impl Scanner<'_> {
    /// Reads whatever has been appended to one transcript since last time.
    fn read(&mut self, path: &Path) {
        let Ok(size) = fs::metadata(path).map(|m| m.len()) else {
            return;
        };
        let name = path.to_string_lossy().into_owned();
        let mut offset = self.state.positions.get(&name).copied().unwrap_or(0);
        if size < offset {
            // Shorter than where we got to: it was rewritten, so start again.
            offset = 0;
        }
        if size == offset {
            return;
        }
        let Ok(mut file) = File::open(path) else {
            return;
        };
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return;
        }
        let mut reader = BufReader::with_capacity(1 << 20, file);
        let mut line = Vec::with_capacity(1 << 16);
        let mut previous = 0u64;
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                // No newline yet: Claude Code is still writing this line.
                Ok(_) if line.last() != Some(&b'\n') => break,
                Ok(read) => {
                    let at = offset;
                    offset += read as u64;
                    if self.finder.find(&line).is_some() {
                        self.record(&line, &name, at, &mut previous);
                    }
                }
            }
        }
        self.state.positions.insert(name, offset);
    }

    /// Counts one transcript line, if it's a request we haven't counted.
    fn record(&mut self, line: &[u8], file: &str, at: u64, previous: &mut u64) {
        let Some(request) = Request::parse(line) else {
            return;
        };
        // A request with no ids can't be recognised elsewhere, so its place
        // in its own file stands in for them.
        let id = match (&request.message_id, &request.request_id) {
            (None, None) => fnv(&[file.as_bytes(), &at.to_le_bytes()]),
            (message, request) => fnv(&[
                message.as_deref().unwrap_or("").as_bytes(),
                request.as_deref().unwrap_or("").as_bytes(),
            ]),
        };
        // Repeats nearly always sit right after the original.
        if id == *previous {
            return;
        }
        *previous = id;
        let at = request.at.unwrap_or(self.now);
        if !self.seen.get().insert(id, at.div_euclid(86_400)) {
            return;
        }
        for (model, tokens, is_reply) in &request.calls {
            if tokens.is_zero() {
                continue;
            }
            let key = self.table.key(
                model,
                tokens.prompt(),
                request.fast && *is_reply,
                request.us_only,
            );
            self.state
                .add(key, *tokens, at, request.session.as_deref(), self.now);
        }
    }
}

/// One API request as a transcript records it.
#[derive(Debug, Default, PartialEq)]
struct Request {
    message_id: Option<String>,
    request_id: Option<String>,
    session: Option<String>,
    at: Option<i64>,
    fast: bool,
    us_only: bool,
    /// Each model call inside the request: the model, what it used, and
    /// whether it was the reply itself rather than a helper such as an advisor.
    calls: Vec<(String, Tokens, bool)>,
}

#[derive(Deserialize)]
struct RawLine<'a> {
    #[serde(borrow, default)]
    message: Option<RawMessage<'a>>,
    #[serde(borrow, default, rename = "requestId")]
    request_id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow, default, rename = "sessionId")]
    session_id: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct RawMessage<'a> {
    #[serde(borrow, default)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    model: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    usage: Option<RawUsage<'a>>,
}

#[derive(Deserialize)]
struct RawUsage<'a> {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation: Option<RawCacheWrites>,
    #[serde(borrow, default)]
    iterations: Option<Vec<RawIteration<'a>>>,
    #[serde(borrow, default)]
    speed: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    inference_geo: Option<Cow<'a, str>>,
    #[serde(default)]
    server_tool_use: Option<RawServerTools>,
}

#[derive(Deserialize)]
struct RawIteration<'a> {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation: Option<RawCacheWrites>,
    #[serde(borrow, default)]
    model: Option<Cow<'a, str>>,
    #[serde(borrow, default, rename = "type")]
    kind: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct RawCacheWrites {
    #[serde(default)]
    ephemeral_5m_input_tokens: Option<u64>,
    #[serde(default)]
    ephemeral_1h_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct RawServerTools {
    #[serde(default)]
    web_search_requests: Option<u64>,
}

/// The token counts on a usage block, before deciding how the cache writes
/// divide between the five-minute and one-hour prices.
#[derive(Clone, Copy, Default, PartialEq)]
struct Counts {
    input: u64,
    output: u64,
    written: u64,
    read: u64,
    /// Cache writes as (five-minute, one-hour), when the block says.
    split: Option<(u64, u64)>,
}

impl Counts {
    fn new(
        input: Option<u64>,
        output: Option<u64>,
        written: Option<u64>,
        read: Option<u64>,
        split: &Option<RawCacheWrites>,
    ) -> Counts {
        Counts {
            input: input.unwrap_or(0),
            output: output.unwrap_or(0),
            written: written.unwrap_or(0),
            read: read.unwrap_or(0),
            split: split.as_ref().map(|s| {
                (
                    s.ephemeral_5m_input_tokens.unwrap_or(0),
                    s.ephemeral_1h_input_tokens.unwrap_or(0),
                )
            }),
        }
    }

    fn totals(&self) -> (u64, u64, u64, u64) {
        (self.input, self.output, self.written, self.read)
    }

    fn tokens(&self) -> Tokens {
        // The split is only believed when it accounts for every token
        // written. Otherwise the cheaper five-minute price is assumed.
        let (five_minute, one_hour) = self
            .split
            .filter(|(five, hour)| five + hour == self.written)
            .unwrap_or((self.written, 0));
        Tokens {
            input: self.input,
            output: self.output,
            cache_write_5m: five_minute,
            cache_write_1h: one_hour,
            cache_read: self.read,
            searches: 0,
        }
    }
}

impl RawIteration<'_> {
    fn counts(&self) -> Counts {
        Counts::new(
            self.input_tokens,
            self.output_tokens,
            self.cache_creation_input_tokens,
            self.cache_read_input_tokens,
            &self.cache_creation,
        )
    }

    /// Part of the reply itself, as opposed to a helper such as an advisor.
    fn is_reply(&self) -> bool {
        self.kind.as_deref().is_none_or(|kind| kind == "message")
    }
}

impl Request {
    /// Reads a transcript line. `None` for anything that isn't an API reply
    /// with usage on it, which is most lines.
    fn parse(line: &[u8]) -> Option<Request> {
        let raw: RawLine = serde_json::from_slice(line).ok()?;
        let message = raw.message?;
        let usage = message.usage?;
        let model = message.model.as_deref().unwrap_or("").to_string();
        let headline = Counts::new(
            usage.input_tokens,
            usage.output_tokens,
            usage.cache_creation_input_tokens,
            usage.cache_read_input_tokens,
            &usage.cache_creation,
        );
        let iterations = usage.iterations.unwrap_or_default();

        // A request can be several model calls in a row. When the calls that
        // make up the reply add up to the headline figures, they are the
        // better record: each has its own cache-write split (the headline's
        // is often only the first call's), and each is its own prompt for
        // long-context pricing. If they don't add up, the headline stands.
        let mut sum = Counts::default();
        for it in iterations.iter().filter(|it| it.is_reply()) {
            let counts = it.counts();
            sum.input += counts.input;
            sum.output += counts.output;
            sum.written += counts.written;
            sum.read += counts.read;
        }
        let mut calls: Vec<(String, Tokens, bool)> = if sum.totals() == headline.totals() {
            iterations
                .iter()
                .filter(|it| it.is_reply())
                .map(|it| {
                    let model = it.model.as_deref().unwrap_or(&model).to_string();
                    (model, it.counts().tokens(), true)
                })
                .collect()
        } else {
            Vec::new()
        };
        if calls.is_empty() {
            calls.push((model, headline.tokens(), true));
        }
        // Helpers consulted mid-reply, such as an advisor, run on their own
        // model and are billed on top: their tokens are not in the headline.
        for it in iterations.iter().filter(|it| !it.is_reply()) {
            if let Some(helper) = it.model.as_deref().filter(|m| !m.is_empty()) {
                calls.push((helper.to_string(), it.counts().tokens(), false));
            }
        }
        calls[0].1.searches = usage
            .server_tool_use
            .and_then(|tools| tools.web_search_requests)
            .unwrap_or(0);

        Some(Request {
            message_id: message.id.map(Cow::into_owned),
            request_id: raw.request_id.map(Cow::into_owned),
            session: raw.session_id.map(Cow::into_owned),
            at: raw.timestamp.as_deref().and_then(timefmt::parse_iso),
            fast: usage.speed.as_deref() == Some("fast"),
            us_only: usage.inference_geo.as_deref() == Some("us"),
            calls,
        })
    }
}

/// The record of counted requests, read from disk the first time it's needed.
struct Lazy {
    path: PathBuf,
    committed: u64,
    today: i64,
    loaded: Option<Seen>,
}

impl Lazy {
    fn get(&mut self) -> &mut Seen {
        self.loaded
            .get_or_insert_with(|| Seen::open(&self.path, self.committed, self.today))
    }
}

/// The requests already counted, so nothing is counted twice.
///
/// Kept as a flat file of fixed-size records (a 64-bit hash of the ids and
/// the day it was seen). It only ever grows by appending, apart from the
/// occasional rewrite to drop requests too old to turn up again.
struct Seen {
    path: PathBuf,
    known: HashSet<u64>,
    committed: u64,
    fresh: Vec<(u64, u32)>,
}

impl Seen {
    fn open(path: &Path, committed: u64, today: i64) -> Seen {
        let mut bytes = Vec::new();
        if let Ok(mut file) = File::open(path) {
            let _ = file.read_to_end(&mut bytes);
        }
        let usable = (bytes.len() / SEEN_RECORD).min(committed as usize);
        let record = |i: usize| {
            let at = i * SEEN_RECORD;
            let hash = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or_default());
            let day = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap_or_default());
            (hash, day)
        };
        let oldest = (today - SEEN_DAYS).max(0) as u32;
        let expired = (0..usable).filter(|i| record(*i).1 < oldest).count();
        let mut seen = Seen {
            path: path.to_path_buf(),
            known: HashSet::with_capacity(usable + 1024),
            committed: usable as u64,
            fresh: Vec::new(),
        };
        if expired > 20_000 {
            // Worth tidying. Everything current is carried over as if new,
            // and the next commit rewrites the file from the start.
            seen.committed = 0;
            for i in 0..usable {
                let (hash, day) = record(i);
                if day >= oldest && seen.known.insert(hash) {
                    seen.fresh.push((hash, day));
                }
            }
        } else {
            seen.known.extend((0..usable).map(|i| record(i).0));
        }
        seen
    }

    /// Notes a request. False if it was already known.
    fn insert(&mut self, hash: u64, day: i64) -> bool {
        if !self.known.insert(hash) {
            return false;
        }
        self.fresh.push((hash, day.max(0) as u32));
        true
    }

    /// Appends the new requests and returns the committed count to store.
    fn commit(&mut self) -> std::io::Result<u64> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.path)?;
        // Cut off anything an unfinished scan left past the committed length.
        file.set_len(self.committed * SEEN_RECORD as u64)?;
        file.seek(SeekFrom::End(0))?;
        let mut bytes = Vec::with_capacity(self.fresh.len() * SEEN_RECORD);
        for (hash, day) in &self.fresh {
            bytes.extend_from_slice(&hash.to_le_bytes());
            bytes.extend_from_slice(&day.to_le_bytes());
        }
        file.write_all(&bytes)?;
        self.committed += self.fresh.len() as u64;
        self.fresh.clear();
        Ok(self.committed)
    }
}

/// Every transcript under a directory. Subagents and workflows nest a few
/// levels down inside their session's folder.
fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            walk(&path, depth + 1, out);
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            out.push(path);
        }
    }
}

/// The files belonging to one session: its transcript, and everything in the
/// folder beside it where its subagents write. `None` unless the path really
/// is a transcript under one of the roots, since it arrives from outside.
fn session_files(transcript: &Path, roots: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let inside = roots.iter().any(|root| transcript.starts_with(root));
    if !inside || transcript.extension().is_none_or(|e| e != "jsonl") {
        return None;
    }
    let mut files = vec![transcript.to_path_buf()];
    walk(&transcript.with_extension(""), 0, &mut files);
    Some(files)
}

fn fnv(parts: &[&[u8]]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.iter().chain(&[0u8]) {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn models_from(value: Option<&Value>) -> BTreeMap<String, Tokens> {
    value
        .and_then(Value::as_object)
        .map(|models| {
            models
                .iter()
                .filter_map(|(key, tokens)| Some((key.clone(), Tokens::from_json(tokens)?)))
                .collect()
        })
        .unwrap_or_default()
}

fn models_json(models: &BTreeMap<String, Tokens>) -> Value {
    Value::Object(
        models
            .iter()
            .map(|(key, tokens)| (key.clone(), tokens.to_json()))
            .collect(),
    )
}

fn days_from(value: Option<&Value>) -> BTreeMap<String, BTreeMap<String, Tokens>> {
    value
        .and_then(Value::as_object)
        .map(|days| {
            days.iter()
                .map(|(day, models)| (day.clone(), models_from(Some(models))))
                .collect()
        })
        .unwrap_or_default()
}

fn days_json<'a>(days: impl Iterator<Item = (&'a String, &'a BTreeMap<String, Tokens>)>) -> Value {
    Value::Object(
        days.map(|(day, models)| (day.clone(), models_json(models)))
            .collect(),
    )
}

fn recent_from(value: Option<&Value>) -> Vec<(i64, String, Tokens)> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let item = item.as_array()?;
                    Some((
                        item.first()?.as_i64()?,
                        item.get(1)?.as_str()?.to_string(),
                        Tokens::from_json(item.get(2)?)?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn table() -> Table {
        Table::embedded()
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

    /// A reply as Claude Code writes it, with whatever goes in `usage`.
    fn line(message_id: &str, request_id: &str, model: &str, usage: &str) -> String {
        format!(
            r#"{{"parentUuid":"p","isSidechain":false,"message":{{"model":"{model}","id":"{message_id}","type":"message","role":"assistant","content":[{{"type":"text","text":"a \"usage\": lookalike"}}],"usage":{usage}}},"requestId":"{request_id}","type":"assistant","timestamp":"2027-01-15T08:00:00.000Z","sessionId":"s1"}}"#
        )
    }

    fn parse(usage: &str) -> Request {
        Request::parse(line("msg_1", "req_1", "claude-opus-5-5", usage).as_bytes()).unwrap()
    }

    #[test]
    fn reads_an_ordinary_reply() {
        let request = parse(
            r#"{"input_tokens":2,"cache_creation_input_tokens":300,"cache_read_input_tokens":4000,"output_tokens":50,
                "cache_creation":{"ephemeral_1h_input_tokens":300,"ephemeral_5m_input_tokens":0},
                "server_tool_use":{"web_search_requests":2,"web_fetch_requests":0},
                "service_tier":"standard","speed":"standard","inference_geo":"global",
                "iterations":[{"input_tokens":2,"output_tokens":50,"cache_read_input_tokens":4000,"cache_creation_input_tokens":300,
                               "cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":300},"type":"message"}]}"#,
        );
        assert_eq!(request.message_id.as_deref(), Some("msg_1"));
        assert_eq!(request.request_id.as_deref(), Some("req_1"));
        assert_eq!(request.session.as_deref(), Some("s1"));
        assert_eq!(request.at, Some(1_800_000_000));
        assert!(!request.fast && !request.us_only);
        let expected = Tokens {
            searches: 2,
            ..tokens(2, 50, 0, 300, 4000)
        };
        assert_eq!(
            request.calls,
            [("claude-opus-5-5".to_string(), expected, true)]
        );
    }

    #[test]
    fn an_advisor_is_billed_on_top_at_its_own_price() {
        // The headline counts cover the two halves of the reply and nothing
        // of the advisor in between, and its cache-write split is only the
        // first half's. This is the shape real transcripts have.
        let request = parse(
            r#"{"input_tokens":4,"output_tokens":1600,"cache_creation_input_tokens":3500,"cache_read_input_tokens":245000,
                "cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":2000},
                "iterations":[
                  {"type":"message","input_tokens":2,"output_tokens":1000,"cache_creation_input_tokens":2000,"cache_read_input_tokens":120000,
                   "cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":2000}},
                  {"type":"advisor_message","model":"claude-mythos-5-2","input_tokens":120000,"output_tokens":20000,
                   "cache_creation_input_tokens":0,"cache_read_input_tokens":0},
                  {"type":"message","input_tokens":2,"output_tokens":600,"cache_creation_input_tokens":1500,"cache_read_input_tokens":125000,
                   "cache_creation":{"ephemeral_5m_input_tokens":1500,"ephemeral_1h_input_tokens":0}}]}"#,
        );
        assert_eq!(
            request.calls,
            [
                (
                    "claude-opus-5-5".to_string(),
                    tokens(2, 1000, 0, 2000, 120_000),
                    true
                ),
                (
                    "claude-opus-5-5".to_string(),
                    tokens(2, 600, 1500, 0, 125_000),
                    true
                ),
                (
                    "claude-mythos-5-2".to_string(),
                    tokens(120_000, 20_000, 0, 0, 0),
                    false
                ),
            ]
        );
        // Worth getting right: the advisor is most of this request's cost.
        let t = table();
        let cost: f64 = request
            .calls
            .iter()
            .map(|(model, used, _)| t.cost(model, used).unwrap())
            .sum();
        let advisor = t.cost("claude-mythos-5-2", &request.calls[2].1).unwrap();
        assert!((advisor - 1.76).abs() < 1e-9, "{advisor}");
        assert!((cost - 1.864_516).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn the_headline_stands_when_the_iterations_do_not_add_up() {
        let request = parse(
            r#"{"input_tokens":10,"output_tokens":100,"cache_creation_input_tokens":50,"cache_read_input_tokens":1000,
                "cache_creation":{"ephemeral_5m_input_tokens":50,"ephemeral_1h_input_tokens":0},
                "iterations":[{"type":"message","input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":0},
                              {"type":"advisor_message","model":"claude-mythos-5-2","input_tokens":7,"output_tokens":3},
                              {"type":"something_new","input_tokens":999,"output_tokens":999}]}"#,
        );
        assert_eq!(
            request.calls,
            [
                (
                    "claude-opus-5-5".to_string(),
                    tokens(10, 100, 50, 0, 1000),
                    true
                ),
                (
                    "claude-mythos-5-2".to_string(),
                    tokens(7, 3, 0, 0, 0),
                    false
                ),
            ]
        );
    }

    #[test]
    fn cache_writes_default_to_the_cheaper_price() {
        for usage in [
            // No split at all.
            r#"{"input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":500}"#,
            // A split that doesn't account for what was written.
            r#"{"input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":500,"cache_creation":{"ephemeral_1h_input_tokens":20}}"#,
            r#"{"input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":500,"cache_creation":{}}"#,
        ] {
            assert_eq!(parse(usage).calls[0].1, tokens(1, 1, 500, 0, 0), "{usage}");
        }
    }

    #[test]
    fn speed_and_region_are_noted() {
        let request =
            parse(r#"{"input_tokens":1,"output_tokens":1,"speed":"fast","inference_geo":"us"}"#);
        assert!(request.fast && request.us_only);
    }

    #[test]
    fn everything_else_is_passed_over() {
        let not_replies = [
            r#"{"type":"user","message":{"role":"user","content":"what is my \"usage\": today?"},"timestamp":"2027-01-15T08:00:00Z"}"#,
            r#"{"type":"user","message":{"role":"user","content":[]},"toolUseResult":{"usage":{"input_tokens":5,"output_tokens":5}}}"#,
            r#"{"type":"attachment","attachment":{"usage":{"input_tokens":5}}}"#,
            r#"{"type":"assistant","message":{"model":"m","usage":null}}"#,
            r#"{"type":"system","message":"plain text with usage"}"#,
            "not json at all \"usage\":",
            "",
        ];
        for raw in not_replies {
            assert_eq!(Request::parse(raw.as_bytes()), None, "{raw}");
        }
        // A reply with odd but harmless values is still read.
        let odd = Request::parse(
            br#"{"message":{"id":null,"model":null,"usage":{"input_tokens":null,"output_tokens":7}},"timestamp":"garbage"}"#,
        )
        .unwrap();
        assert_eq!(odd.calls, [(String::new(), tokens(0, 7, 0, 0, 0), true)]);
        assert_eq!((odd.message_id, odd.at), (None, None));
    }

    /// A scanner over an in-memory state, for exercising `record`.
    fn record_all(state: &mut State, seen: &mut Lazy, lines: &[(&str, &str)]) {
        let table = table();
        let mut scanner = Scanner {
            table: &table,
            state,
            seen,
            finder: memmem::Finder::new(b"\"usage\":"),
            now: NOW + 600,
        };
        let mut previous = 0;
        let mut last_file = "";
        for (at, (file, raw)) in lines.iter().enumerate() {
            if *file != last_file {
                previous = 0;
                last_file = file;
            }
            scanner.record(raw.as_bytes(), file, at as u64, &mut previous);
        }
    }

    fn seen_in(dir: &Path) -> Lazy {
        Lazy {
            path: dir.join("seen.bin"),
            committed: 0,
            today: NOW / 86_400,
            loaded: None,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("track-usage-scan-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const SIMPLE: &str = r#"{"input_tokens":1000,"output_tokens":100}"#;

    #[test]
    fn each_request_is_counted_once() {
        let dir = scratch("once");
        let (mut state, mut seen) = (State::default(), seen_in(&dir));
        let a = line("msg_a", "req_a", "claude-opus-5-5", SIMPLE);
        let b = line("msg_b", "req_b", "claude-opus-5-5", SIMPLE);
        let no_request_id = a
            .replace(r#""requestId":"req_a","#, "")
            .replace("msg_a", "msg_c");
        let no_ids = r#"{"message":{"model":"claude-opus-5-5","usage":{"input_tokens":1000,"output_tokens":100}},"timestamp":"2027-01-15T08:00:00Z"}"#;
        record_all(
            &mut state,
            &mut seen,
            &[
                // One reply, written once per content block.
                ("main.jsonl", &a),
                ("main.jsonl", &a),
                ("main.jsonl", &a),
                ("main.jsonl", &b),
                // The same requests replayed into a resumed session's file.
                ("resumed.jsonl", &a),
                ("resumed.jsonl", &b),
                // Old-style records with ids missing still count, once each.
                ("main.jsonl", &no_request_id),
                ("main.jsonl", &no_request_id),
                ("main.jsonl", no_ids),
                ("other.jsonl", no_ids),
            ],
        );
        let day = &state.days["2027-01-15"];
        // a, b, the one without a request id, and the two id-less lines,
        // which are different requests because they sit in different files.
        assert_eq!(day["claude-opus-5-5"], tokens(5000, 500, 0, 0, 0));
        assert_eq!(seen.get().fresh.len(), 5);
    }

    #[test]
    fn tokens_land_in_the_right_buckets() {
        let dir = scratch("buckets");
        let (mut state, mut seen) = (State::default(), seen_in(&dir));
        let big = r#"{"input_tokens":150000,"output_tokens":10}"#;
        let fast = r#"{"input_tokens":10,"output_tokens":10,"speed":"fast"}"#;
        record_all(
            &mut state,
            &mut seen,
            &[
                ("f", &line("m1", "r1", "claude-haiku-5-5", SIMPLE)),
                ("f", &line("m2", "r2", "claude-haiku-5-5", big)),
                ("f", &line("m3", "r3", "claude-opus-5-5", fast)),
                ("f", &line("m4", "r4", "claude-brand-new-9", SIMPLE)),
                (
                    "f",
                    &line(
                        "m5",
                        "r5",
                        "<synthetic>",
                        r#"{"input_tokens":0,"output_tokens":0}"#,
                    ),
                ),
            ],
        );
        let day = &state.days["2027-01-15"];
        let keys: Vec<&str> = day.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "claude-brand-new-9",
                "claude-haiku-5-5",
                "claude-haiku-5-5+long",
                "claude-opus-5-5+fast"
            ]
        );
        // The same tokens also sit in the last hour's minutes and under their session.
        assert_eq!(state.recent.len(), 4);
        assert_eq!(state.sessions["s1"].models.len(), 4);
        assert_eq!(state.sessions["s1"].last, NOW);
    }

    #[test]
    fn seen_requests_survive_a_restart_but_unfinished_scans_do_not() {
        let dir = scratch("seen");
        let path = dir.join("seen.bin");
        let today = NOW / 86_400;
        let mut seen = Seen::open(&path, 0, today);
        assert!(seen.insert(1, today) && seen.insert(2, today) && !seen.insert(1, today));
        assert_eq!(seen.commit().unwrap(), 2);

        // A scan that appended but died before saving its state: the state
        // still says two, so the third request is forgotten and re-read.
        let mut crashed = Seen::open(&path, 2, today);
        crashed.insert(3, today);
        crashed.commit().unwrap();
        let mut seen = Seen::open(&path, 2, today);
        assert!(!seen.insert(1, today) && !seen.insert(2, today));
        assert!(seen.insert(3, today));
        assert_eq!(seen.commit().unwrap(), 3);
        assert_eq!(fs::metadata(&path).unwrap().len(), 3 * SEEN_RECORD as u64);

        // A state that claims more than the file holds is not trusted either.
        assert_eq!(Seen::open(&path, 99, today).committed, 3);
    }

    #[test]
    fn old_requests_are_eventually_forgotten() {
        let dir = scratch("expire");
        let path = dir.join("seen.bin");
        let today = NOW / 86_400;
        let mut seen = Seen::open(&path, 0, today);
        for hash in 0..25_000u64 {
            seen.insert(hash, today - 200);
        }
        seen.insert(999_999, today);
        let len = seen.commit().unwrap();
        // Enough has expired to be worth rewriting the file without it.
        let mut seen = Seen::open(&path, len, today);
        assert_eq!(seen.commit().unwrap(), 1);
        assert_eq!(fs::metadata(&path).unwrap().len(), SEEN_RECORD as u64);
        let mut seen = Seen::open(&path, 1, today);
        assert!(!seen.insert(999_999, today));
    }

    #[test]
    fn state_survives_a_round_trip() {
        let dir = scratch("state");
        let (mut state, mut seen) = (State::default(), seen_in(&dir));
        record_all(
            &mut state,
            &mut seen,
            &[("f", &line("m1", "r1", "claude-opus-5-5", SIMPLE))],
        );
        state.positions.insert("/some/file.jsonl".to_string(), 1234);
        state.scanned_at = NOW;
        state.last_sweep = NOW - 5;
        state.seen_len = 1;
        let file = dir.join("scan.json");
        fs::write(&file, state.to_json()).unwrap();
        assert_eq!(State::load(&file), state);
        // A file from a different version, or a broken one, starts afresh.
        fs::write(
            &file,
            state
                .to_json()
                .replace(&format!("\"version\":{STATE_VERSION}"), "\"version\":99"),
        )
        .unwrap();
        assert_eq!(State::load(&file), State::default());
        fs::write(&file, "{").unwrap();
        assert_eq!(State::load(&file), State::default());
    }

    /// Runs lines through a scan and reads back the summary a render would.
    fn summarise(name: &str, lines: &[String], table: &Table, now: i64) -> Usage {
        let dir = scratch(name);
        let (mut state, mut seen) = (State::default(), seen_in(&dir));
        let mut scanner = Scanner {
            table,
            state: &mut state,
            seen: &mut seen,
            finder: memmem::Finder::new(b"\"usage\":"),
            now,
        };
        let mut previous = 0;
        for (at, raw) in lines.iter().enumerate() {
            scanner.record(raw.as_bytes(), "f", at as u64, &mut previous);
        }
        state.scanned_at = now;
        let file = dir.join("usage.json");
        fs::write(&file, state.summary_json(table, timefmt::local_day(now))).unwrap();
        let paths_like = util::read(&file).unwrap();
        let value: Value = serde_json::from_str(&paths_like).unwrap();
        assert_eq!(value["version"].as_u64(), Some(SUMMARY_VERSION));
        // Load it the way a render does, through the file.
        let mut usage = Usage {
            scanned_at: now,
            ..Usage::default()
        };
        for (day, figure) in value["days"].as_object().unwrap() {
            usage
                .days
                .insert(day.clone(), Figure::from_json(figure).unwrap());
        }
        for item in value["recent"].as_array().unwrap() {
            usage.recent.push((
                item[0].as_i64().unwrap(),
                Figure::from_json(&item[1]).unwrap(),
            ));
        }
        usage
    }

    /// A reply at a given moment: `output` tokens out on some model.
    fn at(id: &str, model: &str, when: i64, output: u64) -> String {
        line(
            id,
            id,
            model,
            &format!(r#"{{"input_tokens":0,"output_tokens":{output}}}"#),
        )
        .replace("2027-01-15T08:00:00.000Z", &stamp(when))
    }

    fn stamp(epoch: i64) -> String {
        let (y, m, d) = timefmt::civil_from_days(epoch.div_euclid(86_400));
        let secs = epoch.rem_euclid(86_400);
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
            secs / 3600,
            secs % 3600 / 60,
            secs % 60
        )
    }

    #[test]
    fn burn_is_the_recent_pace() {
        // NOW is on a minute boundary, so these land in tidy buckets. A
        // million tokens out on Opus 5.5 is $20.
        let lines = [
            at("a", "claude-opus-5-5", NOW - 1200, 1_000_000),
            at("b", "claude-opus-5-5", NOW - 60, 1_000_000),
        ];
        let usage = summarise("burn", &lines, &table(), NOW);
        let today = timefmt::local_day(NOW);
        // $40 over the twenty minutes since usage started: $120 an hour.
        let burn = usage.spend(NOW, today, 30).burn_per_hour.unwrap();
        assert!((burn.usd - 120.0).abs() < 1e-6 && !burn.partial, "{burn:?}");
        // A narrower window only sees the later one, averaged over five
        // minutes so a single reply can't spike it: $240 an hour.
        let burn = usage.spend(NOW, today, 15).burn_per_hour.unwrap();
        assert!((burn.usd - 240.0).abs() < 1e-6, "{burn:?}");
        // Once it has all aged out of the window there is no burn to show.
        assert_eq!(usage.spend(NOW + 3600, today, 30).burn_per_hour, None);
    }

    #[test]
    fn spend_adds_up_by_day_and_flags_what_it_cannot_price() {
        let day = 86_400;
        // A million out on Opus 5.5 is $20, on Sonnet 5.5 is $10.
        let lines = [
            at("a", "claude-opus-5-5", NOW, 1_000_000),
            at("b", "claude-sonnet-5-5", NOW, 1_000_000),
            at("c", "claude-opus-5-5", NOW - 3 * day, 1_000_000),
            at("d", "claude-brand-new-9", NOW - 6 * day, 1_000_000),
            at("e", "claude-opus-5-5", NOW - 20 * day, 1_000_000),
            at("f", "claude-opus-5-5", NOW - 34 * day, 1_000_000),
        ];
        // Whole days apart, so this holds in any timezone.
        let usage = summarise("days", &lines, &table(), NOW);
        let spend = usage.spend(NOW, timefmt::local_day(NOW), 30);
        assert_eq!(
            spend.today,
            Figure {
                usd: 30.0,
                partial: false
            }
        );
        // The unknown model is in the week: its cost is missing, and says so.
        assert_eq!(
            spend.week,
            Figure {
                usd: 50.0,
                partial: true
            }
        );
        assert_eq!(
            spend.month,
            Figure {
                usd: 70.0,
                partial: true
            }
        );
        // Everything from today is also the last half hour's burn.
        assert!((spend.burn_per_hour.unwrap().usd - 360.0).abs() < 1e-6);
    }

    #[test]
    fn a_new_price_table_reprices_what_is_on_record() {
        let lines = [
            at("a", "claude-opus-5-5", NOW, 1_000_000),
            at("b", "claude-brand-new-9", NOW, 1_000_000),
        ];
        let today = timefmt::local_day(NOW);
        let before = summarise("reprice-1", &lines, &table(), NOW).spend(NOW, today, 30);
        assert_eq!(
            before.today,
            Figure {
                usd: 20.0,
                partial: true
            }
        );

        let mut newer: Value = serde_json::from_str(include_str!("../prices.json")).unwrap();
        newer["models"]["claude-brand-new-9"] = newer["models"]["claude-sonnet-5-5"].clone();
        let newer = Table::parse(&newer.to_string()).unwrap();
        let after = summarise("reprice-2", &lines, &newer, NOW).spend(NOW, today, 30);
        assert_eq!(
            after.today,
            Figure {
                usd: 30.0,
                partial: false
            }
        );
    }

    #[test]
    fn only_real_transcripts_are_taken_as_hints() {
        let root = scratch("hint").join("projects");
        let session = root.join("proj").join("abc");
        fs::create_dir_all(session.join("subagents").join("workflows").join("wf_1")).unwrap();
        let transcript = root.join("proj").join("abc.jsonl");
        for file in [
            transcript.clone(),
            session.join("subagents").join("agent-1.jsonl"),
            session
                .join("subagents")
                .join("workflows")
                .join("wf_1")
                .join("agent-2.jsonl"),
            session.join("subagents").join("notes.txt"),
        ] {
            fs::write(file, "").unwrap();
        }
        let roots = [root.clone()];
        let files = session_files(&transcript, &roots).unwrap();
        assert_eq!(files.len(), 3, "{files:?}");
        assert_eq!(session_files(Path::new("/etc/passwd"), &roots), None);
        assert_eq!(
            session_files(&root.join("proj").join("abc.txt"), &roots),
            None
        );
        assert_eq!(
            session_files(Path::new("/elsewhere/abc.jsonl"), &roots),
            None
        );
    }
}
