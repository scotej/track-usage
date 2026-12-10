//! Drives the real control panel through a pseudo-terminal: actual key
//! bytes in, actual escape sequences out, and the config file checked on disk.

mod common;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;

struct Panel {
    child: Child,
    master: File,
    output: Arc<Mutex<Vec<u8>>>,
}

impl Panel {
    fn open(sandbox: &Sandbox, columns: u16, rows: u16) -> Panel {
        let (mut master, mut slave) = (0, 0);
        let mut size = libc::winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty fills in the two descriptors, which we then own.
        let (master, slave) = unsafe {
            let rc = libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                // A raw pointer, because the parameter is `*mut` on macOS and
                // `*const` on Linux.
                &raw mut size,
            );
            assert_eq!(rc, 0, "openpty failed");
            // Keep both ends out of the other tests' child processes.
            libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
            (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
        };
        let child = sandbox
            .command(&[])
            .env_remove("NO_COLOR")
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave))
            .spawn()
            .unwrap();

        // Keep draining the terminal, or the panel blocks once its buffer fills.
        let output = Arc::new(Mutex::new(Vec::new()));
        let (sink, mut reader) = (output.clone(), master.try_clone().unwrap());
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&chunk[..n]);
            }
        });
        let panel = Panel {
            child,
            master,
            output,
        };
        panel.wait_for_text("Panels");
        panel
    }

    fn screen(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    fn wait_for_text(&self, expected: &str) {
        wait_for(&format!("{expected:?} on screen"), || {
            self.screen().contains(expected)
        });
    }

    fn press(&mut self, keys: &str) {
        self.master.write_all(keys.as_bytes()).unwrap();
        // Let the panel take the key before the next one, as typing would.
        std::thread::sleep(Duration::from_millis(60));
    }

    /// Whether the terminal is back in ordinary line mode.
    fn terminal_is_cooked(&self) -> bool {
        // SAFETY: termios is plain data and the descriptor is open.
        unsafe {
            let mut termios: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(self.master.as_raw_fd(), &mut termios), 0);
            termios.c_lflag & libc::ICANON != 0 && termios.c_lflag & libc::ECHO != 0
        }
    }

    /// Waits for the panel to exit and hand the terminal back.
    fn wait_for_exit(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline, "the panel didn't exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Leaving the alternate screen is the last thing it draws.
        self.wait_for_text("\x1b[?1049l");
        assert!(self.terminal_is_cooked(), "terminal left in raw mode");
    }

    fn quit(&mut self) {
        self.press("q");
        self.wait_for_exit();
    }
}

fn config(sandbox: &Sandbox) -> String {
    fs::read_to_string(sandbox.config_file()).unwrap_or_default()
}

const SHIFT_DOWN: &str = "\x1b[1;2B";
const UP: &str = "\x1b[A";
const DOWN: &str = "\x1b[B";
const RIGHT: &str = "\x1b[C";

#[test]
fn hiding_a_panel_changes_the_next_render() {
    let sandbox = Sandbox::new();
    let before = sandbox.render(&payload(SESSION_A, 0.42, 62.0));
    assert!(before.contains("ctx 47%"), "{before}");

    let mut panel = Panel::open(&sandbox, 120, 40);
    assert!(!panel.terminal_is_cooked());
    // Down to Context, space to hide it.
    panel.press(DOWN);
    panel.press(" ");
    wait_for("the change to be saved", || {
        sandbox.config_file().exists() && !config(&sandbox).contains("context")
    });
    panel.wait_for_text("Saved");
    panel.quit();

    // It used the alternate screen, put the terminal back, and said goodbye.
    assert!(panel.screen().contains("\x1b[?1049h"));
    panel.wait_for_text("Saved. Claude Code picks up the change on its next refresh.\r\n");

    let after = sandbox.render(&payload(SESSION_A, 0.42, 62.0));
    assert_eq!(
        after,
        "/work/demo | 5h 38% left (2h00m) | 7d 78.8% left (3d11h) | $0.42"
    );
}

#[test]
fn reordering_and_cycling_settings() {
    let sandbox = Sandbox::new();
    let mut panel = Panel::open(&sandbox, 100, 30);
    // Up from the top wraps to Separator, the last setting. Right makes it a
    // dot. Up again is Path; right makes that "short".
    panel.press(UP);
    panel.press(RIGHT);
    panel.press(UP);
    panel.press(RIGHT);
    // Two downs wrap back to Directory, which then goes to the end of the
    // visible panels.
    panel.press(DOWN);
    panel.press(DOWN);
    for _ in 0..5 {
        panel.press(SHIFT_DOWN);
    }
    wait_for("the changes to be saved", || {
        sandbox.ok(&["get", "panels"]) == "context,5h,7d,burn,cost,dir\n"
    });
    panel.quit();

    assert_eq!(sandbox.ok(&["get", "separator"]), "dot\n");
    assert_eq!(sandbox.ok(&["get", "path"]), "short\n");
    let line = sandbox.render(&payload(SESSION_A, 0.42, 62.0));
    assert_eq!(
        line,
        "ctx 47% · 5h 38% left (2h00m) · 7d 78.8% left (3d11h) · $0.42 · /work/demo"
    );
}

#[test]
fn choosing_a_currency_fetches_its_rate() {
    let sandbox = Sandbox::new();
    sandbox.stub_rates();
    let mut panel = Panel::open(&sandbox, 100, 30);
    // Up wraps to the last setting; five more reach Currency, the first.
    for _ in 0..6 {
        panel.press(UP);
    }
    panel.press("\r");
    panel.wait_for_text("type to search");
    for key in ["a", "u", "d"] {
        panel.press(key);
    }
    panel.wait_for_text("Australian dollar");
    panel.press("\r");
    wait_for("the currency to be saved", || {
        config(&sandbox).contains("AUD")
    });
    // The panel notices it has no rate and goes to get one.
    wait_for("the rate to be fetched", || {
        sandbox.state("rates.json").exists()
    });
    panel.wait_for_text("A$0.63");
    panel.quit();

    let line = sandbox.render(&payload(SESSION_A, 2.0, 62.0));
    assert!(line.ends_with("A$3.00"), "{line}");
    assert_eq!(sandbox.curl_calls(), 1);
}

#[test]
fn quitting_without_changes_is_silent() {
    let sandbox = Sandbox::new();
    let mut panel = Panel::open(&sandbox, 80, 24);
    panel.quit();
    // Give any parting words time to arrive before checking there were none.
    std::thread::sleep(Duration::from_millis(200));
    assert!(!panel.screen().contains("Saved."));
    assert!(!sandbox.config_file().exists());
}

#[test]
fn ctrl_c_leaves_cleanly() {
    let sandbox = Sandbox::new();
    let mut panel = Panel::open(&sandbox, 80, 24);
    panel.press("\x03");
    panel.wait_for_exit();
}
