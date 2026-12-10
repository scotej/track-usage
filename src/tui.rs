//! The control panel: what you get when you run `track-usage` on its own.
//!
//! `App` holds the state and turns keys into changes; `view` turns the state
//! into lines of text. Neither touches the terminal, which keeps both easy
//! to test. `run` is the thin loop that joins them to a real one.

use crate::config::{Config, Panel};
use crate::currency;
use crate::install::{self, Hook};
use crate::paths::Paths;
use crate::rates::{self, Rates};
use crate::render::{self, View};
use crate::term::{self, Key};
use crate::util;

/// Hidden subcommand that prints one frame, for screenshots and tests.
pub const FRAME_COMMAND: &str = "__frame";

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Past this the panel stops stretching, so it stays readable on wide screens.
const MAX_CONTENT: usize = 110;
const TITLE_WIDTH: usize = 15;
/// How many quarter-second ticks a notice stays up.
const NOTICE_TICKS: u8 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    Currency,
    Limits,
    SpendPeriod,
    BurnWindow,
    Path,
    Separator,
}

const SETTINGS: [Setting; 6] = [
    Setting::Currency,
    Setting::Limits,
    Setting::SpendPeriod,
    Setting::BurnWindow,
    Setting::Path,
    Setting::Separator,
];

impl Setting {
    fn title(self) -> &'static str {
        match self {
            Setting::Currency => "Currency",
            Setting::Limits => "Limits",
            Setting::SpendPeriod => "Spend period",
            Setting::BurnWindow => "Burn window",
            Setting::Path => "Path",
            Setting::Separator => "Separator",
        }
    }

    fn help(self) -> &'static str {
        match self {
            Setting::Currency => "Costs arrive in US dollars and are converted at the day's rate.",
            Setting::Limits => "Show limits and context as what's left, or as what's used.",
            Setting::SpendPeriod => "How far back the Spend panel adds up.",
            Setting::BurnWindow => "How far back the burn rate looks. Shorter reacts faster.",
            Setting::Path => "How much of the folder path to show.",
            Setting::Separator => "What goes between panels.",
        }
    }
}

fn panel_help(panel: Panel) -> &'static str {
    match panel {
        Panel::Dir => "The folder Claude Code is working in.",
        Panel::Model => "The model this session is using.",
        Panel::Context => "How much of the context window is left.",
        Panel::FiveHour => {
            "Your 5-hour limit: what's left, when you'd hit it at this pace, and the reset."
        }
        Panel::Weekly => {
            "Your weekly limit and its reset. Warns if you're on pace to run out early."
        }
        Panel::Burn => "What all your sessions together are costing per hour.",
        Panel::Cost => "What this session has cost so far.",
        Panel::Spend => "What you've spent across every session, over the spend period below.",
    }
}

enum Mode {
    Main,
    Currency { query: String, selected: usize },
}

/// What the caller should do after a key.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Stay,
    /// The config changed and should be written to disk.
    Save,
    Quit,
}

pub struct App {
    pub config: Config,
    pub rates: Option<Rates>,
    /// Every panel, in display order, with whether it's switched on. Rows keep
    /// their place when toggled so the list doesn't jump around under the cursor.
    rows: Vec<(Panel, bool)>,
    /// Index into the panel rows, then the settings below them.
    cursor: usize,
    mode: Mode,
    notice: Option<(String, u8)>,
    reset_armed: bool,
    hooked: bool,
    glyphs: &'static Glyphs,
    now: i64,
}

struct Glyphs {
    logo: &'static str,
    pointer: &'static str,
    on: &'static str,
    off: &'static str,
    left: &'static str,
    right: &'static str,
    corners: [&'static str; 4],
    horizontal: &'static str,
    vertical: &'static str,
    ellipsis: &'static str,
    check: &'static str,
    caret: &'static str,
    crumb: &'static str,
    up_down: &'static str,
    left_right: &'static str,
}

const UNICODE: Glyphs = Glyphs {
    logo: "≡",
    pointer: "❯",
    on: "●",
    off: "○",
    left: "‹",
    right: "›",
    corners: ["╭", "╮", "╰", "╯"],
    horizontal: "─",
    vertical: "│",
    ellipsis: "…",
    check: "✓",
    caret: "▏",
    crumb: "›",
    up_down: "↑↓",
    left_right: "←→",
};

const ASCII: Glyphs = Glyphs {
    logo: "=",
    pointer: ">",
    on: "*",
    off: "o",
    left: "<",
    right: ">",
    corners: ["+", "+", "+", "+"],
    horizontal: "-",
    vertical: "|",
    ellipsis: "~",
    check: "ok",
    caret: "_",
    crumb: ">",
    up_down: "up/down",
    left_right: "left/right",
};

fn sgr(code: &str, text: &str) -> String {
    format!("\x1b[{code}m{text}\x1b[0m")
}
fn dim(text: &str) -> String {
    sgr("2", text)
}
fn bold(text: &str) -> String {
    sgr("1", text)
}
fn accent(text: &str) -> String {
    sgr("1;36", text)
}
fn green(text: &str) -> String {
    sgr("32", text)
}
fn yellow(text: &str) -> String {
    sgr("33", text)
}

impl App {
    pub fn new(config: Config, rates: Option<Rates>, hooked: bool, unicode: bool, now: i64) -> App {
        let mut app = App {
            config,
            rates,
            rows: Vec::new(),
            cursor: 0,
            mode: Mode::Main,
            notice: None,
            reset_armed: false,
            hooked,
            glyphs: if unicode { &UNICODE } else { &ASCII },
            now,
        };
        app.rebuild_rows();
        app
    }

    fn rebuild_rows(&mut self) {
        let shown = self.config.panels.iter().map(|p| (*p, true));
        let hidden = Panel::ALL
            .iter()
            .filter(|p| !self.config.panels.contains(p))
            .map(|p| (*p, false));
        self.rows = shown.chain(hidden).collect();
    }

    fn sync_panels(&mut self) {
        self.config.panels = self.rows.iter().filter(|r| r.1).map(|r| r.0).collect();
    }

    pub fn say(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), NOTICE_TICKS));
    }

    /// Confirms a save, unless the change already said something more useful.
    pub fn say_saved(&mut self) {
        let saved = format!("{} Saved", self.glyphs.check);
        if self.notice.as_ref().is_none_or(|(text, _)| *text == saved) {
            self.say(saved);
        }
    }

    /// True while a currency is selected (or being chosen) that we have no
    /// rate for, so the caller knows to go and fetch some.
    pub fn wants_rates(&self) -> bool {
        match &self.mode {
            Mode::Currency { .. } => self.rates.is_none(),
            Mode::Main => self.config.currency != "USD" && self.rate().is_none(),
        }
    }

    fn rate(&self) -> Option<f64> {
        if self.config.currency == "USD" {
            return Some(1.0);
        }
        self.rates.as_ref()?.get(&self.config.currency)
    }

    // ----- keys -----

    pub fn handle(&mut self, key: Key) -> Step {
        match key {
            Key::Tick => {
                if let Some((_, left)) = &mut self.notice {
                    *left = left.saturating_sub(1);
                    if *left == 0 {
                        self.notice = None;
                    }
                }
                return Step::Stay;
            }
            Key::Quit => return Step::Quit,
            _ => {}
        }
        let was_armed = std::mem::take(&mut self.reset_armed);
        if matches!(self.mode, Mode::Currency { .. }) {
            self.handle_picker(key)
        } else {
            self.handle_main(key, was_armed)
        }
    }

    fn handle_main(&mut self, key: Key, was_armed: bool) -> Step {
        let total = self.rows.len() + SETTINGS.len();
        match key {
            Key::Up | Key::Char('k') => self.cursor = (self.cursor + total - 1) % total,
            Key::Down | Key::Char('j') => self.cursor = (self.cursor + 1) % total,
            Key::MoveUp | Key::Char('K') => return self.move_row(false),
            Key::MoveDown | Key::Char('J') => return self.move_row(true),
            Key::Space | Key::Enter => return self.activate(),
            Key::Right | Key::Char('l') => return self.adjust(true),
            Key::Left | Key::Char('h') => return self.adjust(false),
            Key::Char('r') if was_armed => {
                self.config = Config::default();
                self.rebuild_rows();
                self.say("Back to the defaults.");
                return Step::Save;
            }
            Key::Char('r') => {
                self.reset_armed = true;
                self.say("Press r again to reset everything to the defaults.");
            }
            Key::Char('q') | Key::Esc => return Step::Quit,
            _ => {}
        }
        Step::Stay
    }

    fn focused_setting(&self) -> Option<Setting> {
        SETTINGS
            .get(self.cursor.checked_sub(self.rows.len())?)
            .copied()
    }

    /// Space or enter: toggle a panel, or change a setting.
    fn activate(&mut self) -> Step {
        if self.focused_setting().is_some() {
            return self.adjust(true);
        }
        let on = self.rows[self.cursor].1;
        if on && self.rows.iter().filter(|r| r.1).count() == 1 {
            self.say("At least one panel has to stay on.");
            return Step::Stay;
        }
        self.rows[self.cursor].1 = !on;
        self.sync_panels();
        Step::Save
    }

    fn adjust(&mut self, forward: bool) -> Step {
        let Some(setting) = self.focused_setting() else {
            return Step::Stay;
        };
        let config = &mut self.config;
        match setting {
            Setting::Currency => {
                self.mode = Mode::Currency {
                    query: String::new(),
                    selected: 0,
                };
                return Step::Stay;
            }
            Setting::Limits => config.limits = config.limits.step(forward),
            Setting::SpendPeriod => config.spend_period = config.spend_period.step(forward),
            Setting::BurnWindow => config.burn_window = config.burn_window.step(forward),
            Setting::Path => config.path = config.path.step(forward),
            Setting::Separator => config.separator = config.separator.step(forward),
        }
        Step::Save
    }

    fn move_row(&mut self, down: bool) -> Step {
        let last = self.rows.len() - 1;
        let from = self.cursor;
        if from > last || (down && from == last) || (!down && from == 0) {
            return Step::Stay;
        }
        let to = if down { from + 1 } else { from - 1 };
        self.rows.swap(from, to);
        self.cursor = to;
        self.sync_panels();
        Step::Save
    }

    fn handle_picker(&mut self, key: Key) -> Step {
        let Mode::Currency { query, selected } = &mut self.mode else {
            return Step::Stay;
        };
        match key {
            Key::Esc => self.mode = Mode::Main,
            Key::Up => *selected = selected.saturating_sub(1),
            Key::Down => *selected += 1,
            Key::Backspace => {
                query.pop();
                *selected = 0;
            }
            Key::Char(c) if (c.is_ascii_alphanumeric() || c == ' ') && query.len() < 24 => {
                query.push(c);
                *selected = 0;
            }
            Key::Space if query.len() < 24 => query.push(' '),
            Key::Enter => {
                let (query, selected) = (query.clone(), *selected);
                let entries = self.entries(&query);
                let Some(entry) = entries.get(selected.min(entries.len().saturating_sub(1))) else {
                    return Step::Stay;
                };
                self.config.currency = entry.code.clone();
                self.mode = Mode::Main;
                if self.rate().is_some() {
                    self.say(format!("Costs now show in {}.", self.config.currency));
                } else {
                    self.say(format!(
                        "Costs will show in {} as soon as its exchange rate arrives.",
                        self.config.currency
                    ));
                }
                return Step::Save;
            }
            _ => {}
        }
        // Keep the selection on the list after the list changes under it.
        if let Mode::Currency { query, selected } = &self.mode {
            let count = self.entries(query).len();
            let clamped = (*selected).min(count.saturating_sub(1));
            if let Mode::Currency { selected, .. } = &mut self.mode {
                *selected = clamped;
            }
        }
        Step::Stay
    }

    /// The currencies matching a search, best matches first.
    fn entries(&self, query: &str) -> Vec<Entry> {
        let query = query.trim().to_ascii_lowercase();
        let mut all: Vec<(String, &'static str)> = currency::KNOWN
            .iter()
            .map(|c| (c.code.to_string(), c.name))
            .collect();
        if let Some(rates) = &self.rates {
            let extra = rates
                .table
                .keys()
                .filter(|code| currency::known(code).is_none());
            all.extend(extra.map(|code| (code.clone(), "")));
        }
        let mut hits: Vec<(String, &'static str)> = all
            .into_iter()
            .filter(|(code, name)| {
                query.is_empty()
                    || code.to_ascii_lowercase().contains(&query)
                    || name.to_ascii_lowercase().contains(&query)
            })
            .collect();
        // Without rates we can't list every code, so take a typed one on trust.
        let typed = query.to_ascii_uppercase();
        let is_code = typed.len() == 3 && typed.bytes().all(|b| b.is_ascii_uppercase());
        if is_code && self.rates.is_none() && !hits.iter().any(|(code, _)| *code == typed) {
            hits.push((typed, ""));
        }
        // A stable sort, so codes starting with the query float to the top and
        // everything else keeps its order.
        hits.sort_by_key(|(code, _)| !code.to_ascii_lowercase().starts_with(&query));
        hits.into_iter()
            .map(|(code, name)| Entry {
                rate: self.rates.as_ref().and_then(|r| r.get(&code)),
                code,
                name,
            })
            .collect()
    }

    // ----- drawing -----

    /// The whole screen as lines, each no wider than `width`.
    pub fn view(&self, width: usize, height: usize) -> Vec<String> {
        let content = width.saturating_sub(4).clamp(24, MAX_CONTENT);
        let lines = match &self.mode {
            Mode::Main => self.main_view(content),
            Mode::Currency { query, selected } => self.picker_view(content, query, *selected),
        };
        fit(lines, height)
            .into_iter()
            .map(|line| clip(&format!("  {line}"), width, self.glyphs.ellipsis))
            .collect()
    }

    fn main_view(&self, content: usize) -> Vec<Line> {
        let mut lines = vec![
            Line::spacer(0),
            Line::fixed(self.header(content, None)),
            Line::spacer(1),
        ];
        lines.extend(self.preview_box(content).into_iter().map(Line::fixed));
        lines.push(Line::spacer(2));
        lines.push(Line::body(bold("Panels"), false));
        for index in 0..self.rows.len() {
            lines.push(Line::body(self.panel_row(index), self.cursor == index));
        }
        lines.push(Line::spacer(4));
        lines.push(Line::body(bold("Settings"), false));
        for (index, setting) in SETTINGS.iter().enumerate() {
            let focused = self.cursor == self.rows.len() + index;
            lines.push(Line::body(self.setting_row(*setting, focused), focused));
        }
        lines.push(Line::spacer(3));
        lines.push(Line::fixed(self.help_line()));
        lines.push(Line::fixed(self.footer()));
        lines
    }

    fn header(&self, content: usize, crumb: Option<&str>) -> String {
        let g = self.glyphs;
        let mut left = format!("{} {}", accent(g.logo), bold("track-usage"));
        match crumb {
            Some(crumb) => left.push_str(&format!(" {} {}", dim(g.crumb), bold(crumb))),
            None => left.push_str(&format!(" {}", dim(VERSION))),
        }
        let right = if crumb.is_some() {
            String::new()
        } else if self.hooked {
            format!("{} {}", green(g.on), dim("live in Claude Code"))
        } else {
            format!(
                "{} {}",
                yellow(g.off),
                "not installed yet: run track-usage install"
            )
        };
        let gap = content.saturating_sub(render::width(&left) + render::width(&right));
        if gap == 0 {
            left
        } else {
            format!("{left}{}{right}", " ".repeat(gap))
        }
    }

    fn with_view<T>(&self, color: bool, f: impl FnOnce(&View) -> T) -> T {
        let (payload, stats) = render::demo(self.now);
        f(&View {
            payload: &payload,
            config: &self.config,
            stats: &stats,
            rate: self.rate(),
            now: self.now,
            home: render::DEMO_HOME,
            color,
            columns: None,
        })
    }

    /// The status line as it will look, wrapped at panel boundaries if the
    /// terminal is too narrow to show it on one row.
    fn preview_box(&self, content: usize) -> Vec<String> {
        let g = self.glyphs;
        let inner = content.saturating_sub(4);
        let glyph = self.config.separator.glyph();
        let parts: Vec<String> = self.with_view(true, |view| {
            self.config
                .panels
                .iter()
                .filter_map(|panel| render::panel(view, *panel))
                .collect()
        });
        let mut rows: Vec<String> = vec![String::new()];
        for part in parts {
            let current = rows.last_mut().expect("rows starts non-empty");
            if current.is_empty() {
                *current = part;
            } else if render::width(current) + render::width(glyph) + render::width(&part) <= inner
            {
                current.push_str(&dim(glyph));
                current.push_str(&part);
            } else {
                rows.push(part);
            }
        }
        let [top_left, top_right, bottom_left, bottom_right] = g.corners;
        let label = " preview ";
        let rule = |n: usize| g.horizontal.repeat(n);
        let mut out = vec![dim(&format!(
            "{top_left}{}{label}{}{top_right}",
            rule(1),
            rule(content.saturating_sub(3 + label.len()))
        ))];
        for row in rows {
            let row = clip(&row, inner, g.ellipsis);
            let padding = " ".repeat(inner.saturating_sub(render::width(&row)));
            out.push(format!(
                "{} {row}{padding} {}",
                dim(g.vertical),
                dim(g.vertical)
            ));
        }
        out.push(dim(&format!(
            "{bottom_left}{}{bottom_right}",
            rule(content.saturating_sub(2))
        )));
        out
    }

    fn panel_row(&self, index: usize) -> String {
        let g = self.glyphs;
        let (panel, on) = self.rows[index];
        let focused = self.cursor == index;
        let pointer = if focused {
            accent(g.pointer)
        } else {
            " ".to_string()
        };
        let toggle = if on { green(g.on) } else { dim(g.off) };
        let title = format!("{:<TITLE_WIDTH$}", panel.title());
        let title = match (focused, on) {
            (true, _) => bold(&title),
            (false, true) => title,
            (false, false) => dim(&title),
        };
        let sample = self
            .with_view(on, |view| render::panel(view, panel))
            .unwrap_or_default();
        let sample = if on { sample } else { dim(&sample) };
        format!("{pointer} {toggle} {title} {sample}")
    }

    fn setting_value(&self, setting: Setting) -> String {
        match setting {
            Setting::Currency => {
                let code = &self.config.currency;
                match currency::name(code) {
                    "" => code.clone(),
                    name => format!("{code}  {name}"),
                }
            }
            Setting::Limits => self.config.limits.label().to_string(),
            Setting::SpendPeriod => self.config.spend_period.label().to_string(),
            Setting::BurnWindow => self.config.burn_window.label().to_string(),
            Setting::Path => self.config.path.label().to_string(),
            Setting::Separator => self.config.separator.label().to_string(),
        }
    }

    fn setting_row(&self, setting: Setting, focused: bool) -> String {
        let g = self.glyphs;
        let title = format!("{:<TITLE_WIDTH$}", setting.title());
        let value = self.setting_value(setting);
        if !focused {
            return format!("    {title} {value}");
        }
        let pointer = accent(g.pointer);
        match setting {
            Setting::Currency => {
                let hint = dim("enter to change");
                format!("{pointer}   {} {}  {hint}", bold(&title), bold(&value))
            }
            // The arrows sit in the title's padding so the value doesn't shift
            // sideways as the cursor arrives.
            _ => {
                let title = bold(&format!("{:<1$}", setting.title(), TITLE_WIDTH - 1));
                format!(
                    "{pointer}   {title}{} {} {}",
                    accent(g.left),
                    bold(&value),
                    accent(g.right)
                )
            }
        }
    }

    fn help_line(&self) -> String {
        if let Some((notice, _)) = &self.notice {
            return green(notice);
        }
        let help = match self.focused_setting() {
            Some(setting) if setting == Setting::Currency && self.wants_rates() => {
                "Waiting for the exchange rate. Amounts stay in dollars until it arrives."
            }
            Some(setting) => setting.help(),
            None => panel_help(self.rows[self.cursor].0),
        };
        dim(help)
    }

    fn footer(&self) -> String {
        let g = self.glyphs;
        let mut keys: Vec<(&str, &str)> = vec![(g.up_down, "move")];
        match self.focused_setting() {
            Some(Setting::Currency) => keys.push(("enter", "choose")),
            Some(_) => keys.push((g.left_right, "change")),
            None => {
                keys.push(("space", "show or hide"));
                keys.push(("shift+arrow", "reorder"));
            }
        }
        keys.push(("r", "reset"));
        keys.push(("q", "quit"));
        hints(&keys)
    }

    fn picker_view(&self, content: usize, query: &str, selected: usize) -> Vec<Line> {
        let g = self.glyphs;
        let entries = self.entries(query);
        let search = if query.is_empty() {
            format!(
                "{}{}",
                accent(g.caret),
                dim("type to search, like \"aud\" or \"euro\"")
            )
        } else {
            format!("{}{}", bold(query), accent(g.caret))
        };
        let mut lines = vec![
            Line::spacer(0),
            Line::fixed(self.header(content, Some("Currency"))),
            Line::spacer(2),
            Line::fixed(format!("{} {search}", dim("Search"))),
            Line::spacer(3),
        ];
        if entries.is_empty() {
            lines.push(Line::body(dim("Nothing matches that."), true));
        }
        for (index, entry) in entries.iter().enumerate() {
            let focused = index == selected;
            let pointer = if focused {
                accent(g.pointer)
            } else {
                " ".to_string()
            };
            let code = if focused {
                bold(&entry.code)
            } else {
                entry.code.clone()
            };
            let name = format!("{:<22}", entry.name);
            let rate = match entry.rate {
                Some(rate) if entry.code != "USD" => {
                    dim(&format!("1 USD = {} {}", show_rate(rate), entry.code))
                }
                _ => String::new(),
            };
            let current = if entry.code == self.config.currency {
                format!("  {}", green(g.check))
            } else {
                String::new()
            };
            lines.push(Line::body(
                format!("{pointer} {code}  {name} {rate}{current}"),
                focused,
            ));
        }
        lines.push(Line::spacer(1));
        let note = if self.rates.is_none() {
            "Rates haven't loaded yet. Pick anyway: amounts stay in dollars until they do."
        } else {
            "Rates update twice a day in the background."
        };
        lines.push(Line::fixed(dim(note)));
        lines.push(Line::fixed(hints(&[
            (g.up_down, "move"),
            ("enter", "choose"),
            ("esc", "back"),
        ])));
        lines
    }
}

struct Entry {
    code: String,
    name: &'static str,
    rate: Option<f64>,
}

/// A line of the screen, with a note on how it behaves when the terminal is
/// too short for everything.
struct Line {
    text: String,
    kind: Kind,
    focused: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Always shown.
    Fixed,
    /// A blank line that can go, lowest number first.
    Spacer(u8),
    /// Part of the scrolling list.
    Body,
}

impl Line {
    fn fixed(text: String) -> Line {
        Line {
            text,
            kind: Kind::Fixed,
            focused: false,
        }
    }
    fn spacer(priority: u8) -> Line {
        Line {
            text: String::new(),
            kind: Kind::Spacer(priority),
            focused: false,
        }
    }
    fn body(text: String, focused: bool) -> Line {
        Line {
            text,
            kind: Kind::Body,
            focused,
        }
    }
}

/// Makes the lines fit the terminal height: blank lines go first, and if
/// that's not enough the list scrolls to keep the focused row in view.
fn fit(mut lines: Vec<Line>, height: usize) -> Vec<String> {
    while lines.len() > height {
        let spare = lines
            .iter()
            .enumerate()
            .filter_map(|(i, line)| match line.kind {
                Kind::Spacer(priority) => Some((priority, i)),
                _ => None,
            })
            .min();
        match spare {
            Some((_, index)) => {
                lines.remove(index);
            }
            None => break,
        }
    }
    if lines.len() > height {
        let body: Vec<usize> = (0..lines.len())
            .filter(|i| lines[*i].kind == Kind::Body)
            .collect();
        let others = lines.len() - body.len();
        let room = height.saturating_sub(others).max(1);
        let focus = body.iter().position(|i| lines[*i].focused).unwrap_or(0);
        let start = (focus + 1)
            .saturating_sub(room)
            .min(body.len().saturating_sub(room));
        let keep: Vec<usize> = body.iter().copied().skip(start).take(room).collect();
        let mut index = 0;
        lines.retain(|line| {
            let kept = line.kind != Kind::Body || keep.contains(&index);
            index += 1;
            kept
        });
    }
    lines.truncate(height);
    lines.into_iter().map(|line| line.text).collect()
}

/// Key hints for the bottom line: `↑↓ move   space show or hide   q quit`.
fn hints(keys: &[(&str, &str)]) -> String {
    keys.iter()
        .map(|(key, what)| format!("{} {}", bold(key), dim(what)))
        .collect::<Vec<_>>()
        .join("   ")
}

fn show_rate(rate: f64) -> String {
    match rate {
        r if r >= 1000.0 => format!("{r:.0}"),
        r if r >= 100.0 => format!("{r:.2}"),
        r => format!("{r:.4}"),
    }
}

/// Cuts a styled string to a visible width, ending with an ellipsis if
/// anything was lost. Colour codes pass through and are always closed.
fn clip(text: &str, max: usize, ellipsis: &str) -> String {
    if render::width(text) <= max {
        return text.to_string();
    }
    let keep = max.saturating_sub(ellipsis.chars().count());
    let mut out = String::new();
    let mut shown = 0;
    let mut in_escape = false;
    for ch in text.chars() {
        if in_escape {
            out.push(ch);
            in_escape = !ch.is_ascii_alphabetic();
        } else if ch == '\x1b' {
            out.push(ch);
            in_escape = true;
        } else if shown < keep {
            out.push(ch);
            shown += 1;
        }
    }
    out.push_str("\x1b[0m");
    out.push_str(ellipsis);
    out
}

/// Whether the terminal's locale says it can draw more than ASCII.
fn unicode_locale() -> bool {
    for key in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Some(value) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let value = value.to_string_lossy().to_ascii_lowercase();
            return value.contains("utf-8") || value.contains("utf8");
        }
    }
    true
}

fn load_app(paths: &Paths) -> App {
    let hooked = matches!(install::current_hook(paths), Hook::Ours(_));
    App::new(
        Config::load(&paths.config_file()),
        rates::load(paths),
        hooked,
        unicode_locale(),
        util::now(),
    )
}

pub fn run() -> i32 {
    let paths = Paths::detect();
    let config_file = paths.config_file();
    let mut app = load_app(&paths);
    let Some(raw) = term::RawMode::enter() else {
        eprintln!("The control panel needs a terminal to draw on.");
        return 1;
    };
    let mut input = term::Stdin;
    let mut ticks: u32 = 0;
    let mut saved = false;
    loop {
        let (width, height) = term::size();
        term::draw(&app.view(width, height));
        let key = term::read_key(&mut input, 250);
        if key == Key::Tick {
            ticks += 1;
            // Once a second, see whether rates we're waiting on have landed.
            if ticks.is_multiple_of(4) && app.wants_rates() {
                rates::refresh_if_stale(&paths, util::now());
                if let Some(fresh) = rates::load(&paths) {
                    app.rates = Some(fresh);
                }
            }
        }
        match app.handle(key) {
            Step::Quit => break,
            Step::Save => match app.config.save(&config_file) {
                Ok(()) => {
                    saved = true;
                    app.say_saved();
                }
                Err(e) => app.say(format!("Couldn't save your settings: {e}")),
            },
            Step::Stay => {}
        }
    }
    drop(raw);
    if saved {
        println!("Saved. Claude Code picks up the change on its next refresh.");
    }
    0
}

/// `track-usage __frame [WIDTHxHEIGHT] [keys]` prints the panel once, after
/// feeding it some keys. Used to make the screenshots in the README and to
/// check the drawing in tests.
pub fn print_frame(args: &[&str]) -> i32 {
    let paths = Paths::detect();
    let mut app = load_app(&paths);
    let (width, height) = args
        .first()
        .and_then(|size| size.split_once('x'))
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .unwrap_or((100, 30));
    if let Some(keys) = args.get(1) {
        let mut script = ScriptedKeys(keys.bytes().collect());
        loop {
            match term::read_key(&mut script, 0) {
                Key::Tick => break,
                key => {
                    app.handle(key);
                }
            }
        }
    }
    println!("{}", app.view(width, height).join("\n"));
    0
}

struct ScriptedKeys(std::collections::VecDeque<u8>);

impl term::Input for ScriptedKeys {
    fn ready(&mut self, _timeout_ms: i32) -> bool {
        !self.0.is_empty()
    }
    fn byte(&mut self) -> Option<u8> {
        self.0.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BurnWindow, Limits, Period};
    use std::collections::BTreeMap;

    fn app() -> App {
        App::new(Config::default(), None, true, true, 1_800_000_000)
    }

    fn with_rates() -> App {
        let mut table = BTreeMap::new();
        for (code, rate) in [
            ("AUD", 1.5162),
            ("EUR", 0.92),
            ("JPY", 151.3),
            ("XAF", 602.5),
            ("USD", 1.0),
        ] {
            table.insert(code.to_string(), rate);
        }
        App::new(
            Config::default(),
            Some(Rates { table }),
            true,
            true,
            1_800_000_000,
        )
    }

    fn press(app: &mut App, keys: &[Key]) -> Vec<Step> {
        keys.iter().map(|key| app.handle(*key)).collect()
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.handle(Key::Char(c));
        }
    }

    fn plain(lines: &[String]) -> String {
        let mut out = String::new();
        for line in lines {
            let mut in_escape = false;
            for ch in line.chars() {
                if in_escape {
                    in_escape = !ch.is_ascii_alphabetic();
                } else if ch == '\x1b' {
                    in_escape = true;
                } else {
                    out.push(ch);
                }
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn toggling_keeps_rows_in_place_and_saves() {
        let mut app = app();
        // Second row is Context. Switch it off.
        assert_eq!(
            press(&mut app, &[Key::Down, Key::Space]),
            [Step::Stay, Step::Save]
        );
        assert_eq!(
            app.config.panels,
            [
                Panel::Dir,
                Panel::FiveHour,
                Panel::Weekly,
                Panel::Burn,
                Panel::Cost
            ]
        );
        assert_eq!(app.rows[1], (Panel::Context, false));
        // And back on, in the same place.
        app.handle(Key::Enter);
        assert_eq!(app.config.panels, Panel::DEFAULT);
    }

    #[test]
    fn the_last_panel_cannot_be_switched_off() {
        let mut app = app();
        app.config.panels = vec![Panel::Cost];
        app.rebuild_rows();
        assert_eq!(app.handle(Key::Space), Step::Stay);
        assert_eq!(app.config.panels, [Panel::Cost]);
        assert!(app.notice.is_some());
    }

    #[test]
    fn reordering_moves_the_row_and_the_cursor() {
        let mut app = app();
        // Move Directory down twice: it ends up third, cursor still on it.
        assert_eq!(
            press(&mut app, &[Key::MoveDown, Key::Char('J')]),
            [Step::Save, Step::Save]
        );
        assert_eq!(app.cursor, 2);
        assert_eq!(
            app.config.panels[..3],
            [Panel::Context, Panel::FiveHour, Panel::Dir]
        );
        // Can't go past either end, and settings rows don't move.
        assert_eq!(
            press(&mut app, &[Key::MoveUp, Key::MoveUp, Key::MoveUp]),
            [Step::Save, Step::Save, Step::Stay]
        );
        app.cursor = app.rows.len();
        assert_eq!(app.handle(Key::MoveUp), Step::Stay);
    }

    #[test]
    fn a_hidden_panel_can_be_moved_then_shown_where_it_sits() {
        let mut app = app();
        // Model is the first hidden row (index 6). Lift it to the top and turn it on.
        app.cursor = 6;
        for _ in 0..6 {
            app.handle(Key::MoveUp);
        }
        app.handle(Key::Space);
        assert_eq!(app.config.panels[..2], [Panel::Model, Panel::Dir]);
    }

    #[test]
    fn settings_cycle_both_ways() {
        let mut app = app();
        app.cursor = app.rows.len() + 1; // Limits
        assert_eq!(app.handle(Key::Right), Step::Save);
        assert_eq!(app.config.limits, Limits::Used);
        assert_eq!(app.handle(Key::Left), Step::Save);
        assert_eq!(app.config.limits, Limits::Left);
        press(
            &mut app,
            &[Key::Down, Key::Enter, Key::Down, Key::Char('h')],
        );
        assert_eq!(app.config.spend_period, Period::Week);
        assert_eq!(app.config.burn_window, BurnWindow::Quarter);
        // Left and right do nothing on a panel row.
        app.cursor = 0;
        assert_eq!(app.handle(Key::Right), Step::Stay);
    }

    #[test]
    fn cursor_wraps() {
        let mut app = app();
        app.handle(Key::Up);
        assert_eq!(app.focused_setting(), Some(Setting::Separator));
        app.handle(Key::Down);
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn reset_needs_a_second_press() {
        let mut app = app();
        press(&mut app, &[Key::Space, Key::Char('r')]);
        assert_ne!(app.config, Config::default());
        // Any other key calls it off.
        press(&mut app, &[Key::Down, Key::Char('r')]);
        assert_ne!(app.config, Config::default());
        assert_eq!(app.handle(Key::Char('r')), Step::Save);
        assert_eq!(app.config, Config::default());
        assert_eq!(app.rows[0], (Panel::Dir, true));
    }

    #[test]
    fn picking_a_currency() {
        let mut app = with_rates();
        app.cursor = app.rows.len();
        assert_eq!(app.handle(Key::Enter), Step::Stay);
        // Letters search here; they don't quit or move.
        type_text(&mut app, "jq");
        assert!(plain(&app.view(100, 30)).contains("Nothing matches"));
        press(&mut app, &[Key::Backspace, Key::Backspace]);
        type_text(&mut app, "au");
        let screen = plain(&app.view(100, 30));
        assert!(screen.contains("AUD  Australian dollar"), "{screen}");
        assert!(screen.contains("1 USD = 1.5162 AUD"), "{screen}");
        assert_eq!(app.handle(Key::Enter), Step::Save);
        assert_eq!(app.config.currency, "AUD");
        assert!(plain(&app.view(140, 30)).contains("burn A$60/hr"));
        assert!(!app.wants_rates());
    }

    #[test]
    fn searching_by_name_and_backing_out() {
        let mut app = with_rates();
        app.cursor = app.rows.len();
        app.handle(Key::Right);
        type_text(&mut app, "yen");
        assert_eq!(app.entries("yen")[0].code, "JPY");
        // A code we have a rate for but no name still shows up.
        assert_eq!(app.entries("xaf")[0].code, "XAF");
        assert_eq!(app.handle(Key::Esc), Step::Stay);
        assert_eq!(app.config.currency, "USD");
        // Esc again leaves the panel.
        assert_eq!(app.handle(Key::Esc), Step::Quit);
    }

    #[test]
    fn a_currency_without_a_rate_waits_for_one() {
        let mut app = app();
        app.cursor = app.rows.len();
        app.handle(Key::Enter);
        assert!(app.wants_rates());
        type_text(&mut app, "sek");
        assert_eq!(app.handle(Key::Enter), Step::Save);
        assert_eq!(app.config.currency, "SEK");
        assert!(app.wants_rates());
        // Until then the preview stays in dollars.
        assert!(plain(&app.view(140, 30)).contains("burn $40/hr"));
    }

    #[test]
    fn selection_stays_on_the_list() {
        let mut app = with_rates();
        app.cursor = app.rows.len();
        app.handle(Key::Enter);
        for _ in 0..200 {
            app.handle(Key::Down);
        }
        let count = app.entries("").len();
        assert!(matches!(app.mode, Mode::Currency { selected, .. } if selected == count - 1));
        type_text(&mut app, "eur");
        assert!(matches!(app.mode, Mode::Currency { selected: 0, .. }));
    }

    #[test]
    fn the_main_screen() {
        let screen = plain(&app().view(120, 40));
        for expected in [
            "≡ track-usage",
            "live in Claude Code",
            "~/projects/atlas | ctx 47% | 5h 38% left · limit ~51m (2h00m) | 7d 79% left (3d11h) | burn $40/hr | $0.42",
            &format!("❯ ● {:<15} ~/projects/atlas", "Directory"),
            &format!("  ○ {:<15} today $27.30", "Spend"),
            &format!("    {:<15} USD  US dollar", "Currency"),
            "space show or hide",
        ] {
            assert!(screen.contains(expected), "missing {expected:?} in:\n{screen}");
        }
    }

    #[test]
    fn every_line_fits_whatever_the_size() {
        for (width, height) in [
            (200, 60),
            (100, 30),
            (80, 24),
            (60, 16),
            (40, 10),
            (24, 5),
            (10, 3),
        ] {
            for keys in [
                vec![],
                vec![Key::Up],
                vec![
                    Key::Up,
                    Key::Up,
                    Key::Up,
                    Key::Up,
                    Key::Up,
                    Key::Up,
                    Key::Enter,
                ],
            ] {
                let mut app = with_rates();
                press(&mut app, &keys);
                let lines = app.view(width, height);
                assert!(
                    lines.len() <= height,
                    "{width}x{height}: {} lines",
                    lines.len()
                );
                for line in &lines {
                    assert!(render::width(line) <= width, "{width}x{height}: {line:?}");
                }
            }
        }
    }

    #[test]
    fn a_short_terminal_scrolls_to_the_cursor() {
        let mut app = app();
        app.handle(Key::Up); // last setting
        let screen = plain(&app.view(100, 12));
        assert!(screen.contains("❯   Separator     ‹ | ›"), "{screen}");
        assert!(screen.contains("quit"), "{screen}");
        assert!(!screen.contains("Directory"), "{screen}");
    }

    #[test]
    fn narrow_terminals_wrap_the_preview() {
        let screen = plain(&app().view(64, 40));
        assert!(screen.contains("│ ~/projects/atlas | ctx 47%"), "{screen}");
        assert!(
            screen.contains("│ 5h 38% left · limit ~51m (2h00m) | 7d 79% left (3d11h)"),
            "{screen}"
        );
        assert!(screen.contains("│ burn $40/hr | $0.42"), "{screen}");
    }

    #[test]
    fn ascii_fallback_has_no_fancy_glyphs() {
        let app = App::new(Config::default(), None, false, false, 1_800_000_000);
        let screen = plain(&app.view(100, 30));
        assert!(screen.contains("> * Directory"), "{screen}");
        assert!(screen.contains("not installed yet"), "{screen}");
        let chrome: String = screen.lines().filter(|l| !l.contains('·')).collect();
        assert!(chrome.is_ascii(), "{chrome}");
    }

    #[test]
    fn notices_fade() {
        let mut app = app();
        app.say("hello");
        for _ in 0..NOTICE_TICKS {
            assert!(app.notice.is_some());
            app.handle(Key::Tick);
        }
        assert!(app.notice.is_none());
    }

    #[test]
    fn clipping_closes_colour_and_counts_only_what_shows() {
        let styled = format!("{} and more", accent("hello world"));
        let clipped = clip(&styled, 8, "…");
        assert_eq!(render::width(&clipped), 8);
        assert!(clipped.ends_with("\x1b[0m…"));
        assert_eq!(clip("short", 8, "…"), "short");
    }
}
