//! Shared scaffolding for the end-to-end tests.
//!
//! Every test runs the real binary inside its own throwaway home directory,
//! so nothing touches the developer's actual Claude Code settings, and with a
//! stub `curl` first on the PATH, so nothing touches the network either.

#![allow(dead_code)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

pub const BIN: &str = env!("CARGO_BIN_EXE_track-usage");
pub const SESSION_A: &str = "11111111-1111-4111-8111-111111111111";
pub const SESSION_B: &str = "22222222-2222-4222-8222-222222222222";

pub struct Sandbox {
    pub home: PathBuf,
}

impl Sandbox {
    pub fn new() -> Sandbox {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "track-usage-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        // macOS temp dirs sit behind a symlink; resolve it so paths compare equal.
        let sandbox = Sandbox {
            home: fs::canonicalize(dir).unwrap(),
        };
        // By default any attempt to reach the network is recorded and fails.
        sandbox.install_curl();
        sandbox
    }

    /// Installs a stand-in for `curl`. It logs each call, then answers from
    /// files in the sandbox: `stub-rates.json` for the exchange-rate service
    /// and `stub-prices.json` for the price table. With no such file the
    /// request fails, as it would offline. `stub-delay` makes it slow.
    fn install_curl(&self) {
        let script = r#"#!/bin/sh
echo "$@" >> "$HOME/curl.log"
for url in "$@"; do :; done
[ -f "$HOME/stub-delay" ] && sleep 1
case "$url" in
    *prices.json) answer="$HOME/stub-prices.json" ;;
    *) answer="$HOME/stub-rates.json" ;;
esac
[ -f "$answer" ] || exit 7
cat "$answer"
"#;
        let draft = self.home.join("bin/curl.draft");
        fs::write(&draft, script).unwrap();
        fs::set_permissions(&draft, fs::Permissions::from_mode(0o755)).unwrap();
        place_executable(&draft, &self.home.join("bin/curl"));
        fs::remove_file(draft).unwrap();
    }

    /// Makes the exchange-rate service answer.
    pub fn stub_rates(&self) {
        let mut rates = serde_json::Map::new();
        for (code, rate) in [("USD", 1.0), ("AUD", 1.5), ("EUR", 0.9), ("JPY", 150.0)] {
            rates.insert(code.to_string(), json!(rate));
        }
        for a in b'A'..=b'Z' {
            rates.insert(format!("Q{0}{0}", a as char), json!(2.0));
        }
        let body = json!({ "result": "success", "rates": rates });
        fs::write(self.home.join("stub-rates.json"), body.to_string()).unwrap();
    }

    /// The same, but slow to answer. For tests that check what a render shows
    /// while a fetch is still on its way, which must not depend on who wins
    /// a race on a busy machine.
    pub fn stub_slow_rates(&self) {
        fs::write(self.home.join("stub-delay"), "").unwrap();
        self.stub_rates();
    }

    /// Makes the published price table answer with this text.
    pub fn stub_prices(&self, table: &str) {
        fs::write(self.home.join("stub-prices.json"), table).unwrap();
    }

    fn calls_to(&self, what: &str) -> usize {
        fs::read_to_string(self.home.join("curl.log"))
            .map(|log| log.lines().filter(|line| line.contains(what)).count())
            .unwrap_or(0)
    }

    /// How many times the exchange-rate service was asked.
    pub fn curl_calls(&self) -> usize {
        self.calls_to("er-api.com")
    }

    /// How many times the price table was asked for.
    pub fn price_fetches(&self) -> usize {
        self.calls_to("prices.json")
    }

    /// Every network request of any kind.
    pub fn network_calls(&self) -> usize {
        self.calls_to("")
    }

    /// The transcript Claude Code would write for a session.
    pub fn transcript(&self, session: &str) -> PathBuf {
        self.home
            .join(".claude/projects/-work-demo")
            .join(format!("{session}.jsonl"))
    }

    /// A transcript one of that session's subagents would write.
    pub fn subagent(&self, session: &str, name: &str) -> PathBuf {
        self.home
            .join(".claude/projects/-work-demo")
            .join(session)
            .join("subagents")
            .join(format!("agent-{name}.jsonl"))
    }

    /// Appends lines to a transcript, the way Claude Code does.
    pub fn append(&self, path: &Path, lines: &[String]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
    }

    /// Runs a transcript scan and waits for it, instead of leaving it to the
    /// background.
    pub fn scan(&self) {
        self.ok(&["__scan"]);
    }

    pub fn command_for(&self, program: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .env("HOME", &self.home)
            .env("TZ", "UTC")
            .env("PATH", format!("{}:/bin", self.home.join("bin").display()))
            .env("NO_COLOR", "1")
            .current_dir(&self.home);
        command
    }

    pub fn command(&self, args: &[&str]) -> Command {
        self.command_for(Path::new(BIN), args)
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args)
            .stdin(Stdio::null())
            .output()
            .expect("the binary runs")
    }

    /// Runs a command and returns its stdout, insisting that it succeeded.
    pub fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{args:?} failed: {}{}",
            text(&output.stdout),
            text(&output.stderr)
        );
        text(&output.stdout)
    }

    /// Feeds a payload to `track-usage statusline` and returns the line.
    pub fn render(&self, payload: &Value) -> String {
        self.render_with(&payload.to_string(), &[])
    }

    pub fn render_with(&self, raw: &str, env: &[(&str, &str)]) -> String {
        let mut command = self.command(&["statusline"]);
        for (key, value) in env {
            command.env(key, value);
        }
        feed(command, raw)
    }

    pub fn state(&self, name: &str) -> PathBuf {
        self.home.join(".local/state/track-usage").join(name)
    }

    pub fn config_file(&self) -> PathBuf {
        self.home.join(".config/track-usage/config.json")
    }

    pub fn settings_file(&self) -> PathBuf {
        self.home.join(".claude/settings.json")
    }

    pub fn write(&self, path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    pub fn ledger(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.state("ledger.json")).unwrap()).unwrap()
    }

    /// A copy of the binary inside the sandbox, the way an installed one sits
    /// in a real home directory.
    pub fn installed_binary(&self) -> PathBuf {
        let path = self.home.join(".local/bin/track-usage");
        if !path.exists() {
            place_executable(Path::new(BIN), &path);
        }
        path
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

/// Puts an executable in place by way of `cp`, rather than writing it from
/// this process. Tests run on several threads, and on Linux a file can't be
/// executed while anything holds it open for writing. If another thread forks
/// while our write handle is open, its child briefly holds that handle too,
/// and running the file straight afterwards fails with "text file busy". A
/// file written by `cp` has no such heir.
pub fn place_executable(from: &Path, to: &Path) {
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    let status = Command::new("/bin/cp").arg(from).arg(to).status().unwrap();
    assert!(status.success(), "couldn't copy {from:?} to {to:?}");
}

/// Runs a command with `input` on stdin, the way Claude Code runs a status
/// line. It must exit 0 and stay silent on stderr, or Claude Code shows nothing.
pub fn feed(mut command: Command, input: &str) -> String {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary runs");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "status line exited non-zero");
    assert_eq!(text(&output.stderr), "", "status line wrote to stderr");
    text(&output.stdout).trim_end_matches('\n').to_string()
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// An ISO 8601 timestamp, as transcripts carry them.
pub fn iso(epoch: i64) -> String {
    let (days, secs) = (epoch.div_euclid(86_400), epoch.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// One API reply as a transcript records it. `id` names the request (reuse it
/// to write the same reply twice), and `usage` is the usage object itself.
pub fn reply(id: &str, session: &str, model: &str, at: i64, usage: Value) -> String {
    json!({
        "parentUuid": "00000000-0000-4000-8000-000000000000",
        "isSidechain": false,
        "message": {
            "model": model,
            "id": format!("msg_{id}"),
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "text", "text": "Some words, and a \"usage\": lookalike." }],
            "usage": usage,
        },
        "requestId": format!("req_{id}"),
        "type": "assistant",
        "timestamp": iso(at),
        "sessionId": session,
    })
    .to_string()
}

/// A plain reply: this many input and output tokens, nothing cached.
pub fn simple(id: &str, session: &str, model: &str, at: i64, input: u64, output: u64) -> String {
    reply(
        id,
        session,
        model,
        at,
        json!({ "input_tokens": input, "output_tokens": output, "speed": "standard" }),
    )
}

/// A payload shaped like the ones Claude Code sends.
pub fn payload(session: &str, cost: f64, used: f64) -> Value {
    let now = now();
    json!({
        "session_id": session,
        "model": { "id": "claude-test", "display_name": "Opus" },
        "workspace": { "current_dir": "/work/demo" },
        "transcript_path": format!("/nowhere/{session}.jsonl"),
        "cost": { "total_cost_usd": cost, "total_duration_ms": 3_600_000 },
        "context_window": { "remaining_percentage": 47 },
        "rate_limits": {
            // Half a minute of slack, so a slow test run still reads "2h00m".
            "five_hour": { "used_percentage": used, "resets_at": now + 7230 },
            "seven_day": { "used_percentage": 21.2, "resets_at": now + 300_000 },
        },
    })
}

/// Makes a file look as if it was last written `seconds` ago.
pub fn age(path: &Path, seconds: u64) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(seconds))
        .unwrap();
}

/// Waits for something a background process is expected to do.
pub fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}
