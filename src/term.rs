//! Just enough terminal control for the control panel: raw mode, the window
//! size, and reading keys. Written against libc directly so the panel doesn't
//! pull a TUI framework into a binary that mostly prints one line.

use std::io::Write;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    /// Up or down with a modifier held, which the panel uses for reordering.
    MoveUp,
    MoveDown,
    Enter,
    Space,
    Esc,
    Backspace,
    Char(char),
    /// Ctrl-C, Ctrl-D, or the terminal going away.
    Quit,
    /// Nothing was pressed before the timeout.
    Tick,
    Other,
}

const ENTER_SCREEN: &str = "\x1b[?1049h\x1b[?25l";
const LEAVE_SCREEN: &str = "\x1b[?25h\x1b[?1049l";

static ORIGINAL: OnceLock<libc::termios> = OnceLock::new();

/// Puts the terminal in raw mode on the alternate screen, and puts it back
/// when dropped.
pub struct RawMode;

impl RawMode {
    pub fn enter() -> Option<RawMode> {
        // SAFETY: termios is a plain C struct that is valid when zeroed, and
        // fd 0 is checked by tcgetattr itself.
        let original = unsafe {
            let mut termios: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut termios) != 0 {
                return None;
            }
            termios
        };
        let mut raw = original;
        raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::ISIG | libc::IEXTEN);
        raw.c_iflag &= !(libc::IXON | libc::ICRNL | libc::BRKINT | libc::INPCK | libc::ISTRIP);
        raw.c_cc[libc::VMIN] = 0;
        raw.c_cc[libc::VTIME] = 0;
        // SAFETY: `raw` is a valid termios derived from the current one.
        if unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &raw) } != 0 {
            return None;
        }
        let _ = ORIGINAL.set(original);
        // A panic must not leave someone's shell in raw mode on a blank screen.
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            previous(info);
        }));
        emit(ENTER_SCREEN);
        Some(RawMode)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        restore();
    }
}

fn restore() {
    emit(LEAVE_SCREEN);
    if let Some(original) = ORIGINAL.get() {
        // SAFETY: `original` is the termios we read from this same fd.
        unsafe {
            libc::tcsetattr(0, libc::TCSAFLUSH, original);
        }
    }
}

fn emit(sequence: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(sequence.as_bytes());
    let _ = out.flush();
}

/// Draws a whole frame in one write, so there's no flicker between lines.
pub fn draw(lines: &[String]) {
    // 2026 is "synchronised output": terminals that know it show the frame
    // all at once, and the rest ignore it.
    let mut frame = String::from("\x1b[?2026h\x1b[H");
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            frame.push_str("\r\n");
        }
        frame.push_str(line);
        frame.push_str("\x1b[K");
    }
    frame.push_str("\x1b[J\x1b[?2026l");
    emit(&frame);
}

/// Terminal size as (columns, rows).
pub fn size() -> (usize, usize) {
    // SAFETY: winsize is a plain C struct, and ioctl only writes into it.
    let ws = unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) != 0 {
            return (80, 24);
        }
        ws
    };
    if ws.ws_col == 0 || ws.ws_row == 0 {
        (80, 24)
    } else {
        (usize::from(ws.ws_col), usize::from(ws.ws_row))
    }
}

/// Where key bytes come from. A trait so the parser can be tested without a
/// terminal.
pub trait Input {
    /// Waits up to `timeout_ms` for a byte to be ready.
    fn ready(&mut self, timeout_ms: i32) -> bool;
    fn byte(&mut self) -> Option<u8>;
}

pub struct Stdin;

impl Input for Stdin {
    fn ready(&mut self, timeout_ms: i32) -> bool {
        let mut fd = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, and the count says so.
        unsafe { libc::poll(&mut fd, 1, timeout_ms) > 0 }
    }

    fn byte(&mut self) -> Option<u8> {
        let mut byte = 0u8;
        // SAFETY: reads at most one byte into a one-byte buffer.
        let read = unsafe { libc::read(0, (&mut byte as *mut u8).cast(), 1) };
        (read == 1).then_some(byte)
    }
}

/// Reads one key, or `Key::Tick` if nothing arrives within `timeout_ms`.
pub fn read_key(input: &mut impl Input, timeout_ms: i32) -> Key {
    if !input.ready(timeout_ms) {
        return Key::Tick;
    }
    // Readable but empty means the terminal has gone.
    let Some(byte) = input.byte() else {
        return Key::Quit;
    };
    match byte {
        0x1b => escape(input),
        b'\r' | b'\n' => Key::Enter,
        b' ' => Key::Space,
        0x7f | 0x08 => Key::Backspace,
        0x03 | 0x04 => Key::Quit,
        0x21..=0x7e => Key::Char(byte as char),
        0xc0..=0xf7 => utf8(input, byte),
        _ => Key::Other,
    }
}

/// An escape on its own is the Esc key. Followed quickly by more bytes it's
/// the start of a sequence, such as an arrow.
fn escape(input: &mut impl Input) -> Key {
    if !input.ready(30) {
        return Key::Esc;
    }
    match input.byte() {
        Some(b'[') => {
            let mut params = String::new();
            loop {
                match input.ready(30).then(|| input.byte()).flatten() {
                    Some(b) if (0x40..=0x7e).contains(&b) => {
                        let modified = params.contains(';');
                        return match b {
                            b'A' if modified => Key::MoveUp,
                            b'B' if modified => Key::MoveDown,
                            b'A' => Key::Up,
                            b'B' => Key::Down,
                            b'C' => Key::Right,
                            b'D' => Key::Left,
                            _ => Key::Other,
                        };
                    }
                    Some(b) if params.len() < 16 => params.push(b as char),
                    _ => return Key::Other,
                }
            }
        }
        Some(b'O') => match input.ready(30).then(|| input.byte()).flatten() {
            Some(b'A') => Key::Up,
            Some(b'B') => Key::Down,
            Some(b'C') => Key::Right,
            Some(b'D') => Key::Left,
            _ => Key::Other,
        },
        Some(0x1b) | None => Key::Esc,
        Some(_) => Key::Other,
    }
}

fn utf8(input: &mut impl Input, first: u8) -> Key {
    let extra = match first {
        0xc0..=0xdf => 1,
        0xe0..=0xef => 2,
        _ => 3,
    };
    let mut bytes = vec![first];
    for _ in 0..extra {
        match input.ready(30).then(|| input.byte()).flatten() {
            Some(b) => bytes.push(b),
            None => return Key::Other,
        }
    }
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| s.chars().next())
        .map_or(Key::Other, Key::Char)
}

#[cfg(test)]
pub mod testing {
    use super::Input;
    use std::collections::VecDeque;

    /// Canned key bytes for tests.
    pub struct Script(pub VecDeque<u8>);

    impl Script {
        pub fn new(bytes: &[u8]) -> Script {
            Script(bytes.iter().copied().collect())
        }
    }

    impl Input for Script {
        fn ready(&mut self, _timeout_ms: i32) -> bool {
            !self.0.is_empty()
        }
        fn byte(&mut self) -> Option<u8> {
            self.0.pop_front()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Script;
    use super::*;

    fn keys(bytes: &[u8]) -> Vec<Key> {
        let mut script = Script::new(bytes);
        let mut out = Vec::new();
        loop {
            match read_key(&mut script, 0) {
                Key::Tick => return out,
                key => out.push(key),
            }
        }
    }

    #[test]
    fn plain_keys() {
        assert_eq!(
            keys(b"q \r\x7fK\x03"),
            [
                Key::Char('q'),
                Key::Space,
                Key::Enter,
                Key::Backspace,
                Key::Char('K'),
                Key::Quit
            ]
        );
        assert_eq!(keys("é€".as_bytes()), [Key::Char('é'), Key::Char('€')]);
    }

    #[test]
    fn arrows_and_modified_arrows() {
        assert_eq!(
            keys(b"\x1b[A\x1b[B\x1b[C\x1b[D"),
            [Key::Up, Key::Down, Key::Right, Key::Left]
        );
        assert_eq!(keys(b"\x1bOA\x1bOB"), [Key::Up, Key::Down]);
        assert_eq!(
            keys(b"\x1b[1;2A\x1b[1;2B\x1b[1;5A"),
            [Key::MoveUp, Key::MoveDown, Key::MoveUp]
        );
    }

    #[test]
    fn escape_alone_and_unknown_sequences() {
        assert_eq!(keys(b"\x1b"), [Key::Esc]);
        assert_eq!(keys(b"\x1b[3~x"), [Key::Other, Key::Char('x')]);
        assert_eq!(keys(b"\x1b[200~"), [Key::Other]);
    }
}
