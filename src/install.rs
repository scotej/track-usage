//! Hooking into Claude Code, and unhooking again.
//!
//! Claude Code reads its status line command from `settings.json`. That file
//! is the user's, full of things that aren't ours, so we change exactly one
//! key and leave the rest as it was: same order, same numbers, same
//! indentation. Whatever status line was there before is saved, and
//! `uninstall` puts it back.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::paths::Paths;
use crate::util;

/// Seconds between refreshes while Claude Code is idle. Keeps countdowns and
/// the burn rate moving between messages.
const REFRESH_INTERVAL: u64 = 15;

pub enum Installed {
    /// We were already the status line; nothing needed changing.
    AlreadyThere,
    /// The command was ours but pointed somewhere else, so it was updated.
    Repointed,
    /// There was no status line before.
    Added,
    /// Another status line was replaced. Holds its command for the message.
    Replaced(String),
}

pub fn install(paths: &Paths) -> Result<Installed, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Couldn't work out where track-usage is installed: {e}"))?;
    let command = status_command(&exe, &paths.home);
    let (file, text) = read_settings(paths)?;
    let mut settings = parse_settings(&text, &file, paths)?;

    let previous = settings.get("statusLine").cloned();
    let mut ours = Map::new();
    let outcome = match &previous {
        Some(old) if is_ours(old) => {
            // Keep any tuning the user did to our entry, such as padding.
            if let Some(old) = old.as_object() {
                ours = old.clone();
            }
            if ours.get("command").and_then(Value::as_str) == Some(command.as_str()) {
                Installed::AlreadyThere
            } else {
                Installed::Repointed
            }
        }
        Some(old) => Installed::Replaced(describe(old)),
        None => Installed::Added,
    };
    if matches!(outcome, Installed::AlreadyThere) {
        return Ok(outcome);
    }
    ours.insert("type".to_string(), json!("command"));
    ours.insert("command".to_string(), json!(command));
    if matches!(outcome, Installed::Replaced(_)) {
        // Padding is about how the line sits in the terminal, not about which
        // command draws it, so it carries over from the line being replaced.
        if let Some(padding) = previous.as_ref().and_then(|old| old.get("padding")) {
            ours.insert("padding".to_string(), padding.clone());
        }
    }
    ours.entry("refreshInterval".to_string())
        .or_insert(json!(REFRESH_INTERVAL));

    if matches!(outcome, Installed::Added | Installed::Replaced(_)) {
        // Remember what was there so uninstall can restore it, and keep a
        // copy of the whole file in case anything at all goes wrong.
        let record = json!({ "settings": file.to_string_lossy(), "previous": previous });
        let saved = util::write_atomic(
            &paths.install_record(),
            record.to_string().as_bytes(),
            0o600,
        )
        .and_then(|()| util::write_atomic(&paths.settings_backup(), text.as_bytes(), 0o600));
        saved.map_err(|e| {
            format!(
                "Couldn't write to {}: {e}. Nothing was changed.",
                paths.pretty(&paths.state_dir)
            )
        })?;
    }

    settings.insert("statusLine".to_string(), Value::Object(ours));
    write_settings(&file, &text, &settings, paths)?;
    Ok(outcome)
}

pub enum Removed {
    /// The previous status line is back. Holds its command.
    Restored(String),
    /// Ours was removed and there was nothing to restore.
    Cleared,
    /// The status line wasn't ours, so it was left alone.
    NotOurs,
}

pub fn unhook(paths: &Paths) -> Result<Removed, String> {
    let (file, text) = read_settings(paths)?;
    let mut settings = parse_settings(&text, &file, paths)?;
    if !settings.get("statusLine").is_some_and(is_ours) {
        return Ok(Removed::NotOurs);
    }
    let previous = util::read(&paths.install_record())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|record| record.get("previous").cloned())
        .filter(|previous| !previous.is_null());
    let outcome = match previous {
        Some(previous) => {
            let what = describe(&previous);
            settings.insert("statusLine".to_string(), previous);
            Removed::Restored(what)
        }
        None => {
            settings.shift_remove("statusLine");
            Removed::Cleared
        }
    };
    write_settings(&file, &text, &settings, paths)?;
    Ok(outcome)
}

/// Whether Claude Code is currently pointed at us, and at which command.
pub fn current_hook(paths: &Paths) -> Hook {
    let Some(text) = util::read(&paths.settings_file()) else {
        return Hook::Missing;
    };
    let Ok(Value::Object(settings)) = serde_json::from_str::<Value>(&text) else {
        return Hook::Unreadable;
    };
    match settings.get("statusLine") {
        Some(entry) if is_ours(entry) => Hook::Ours(describe(entry)),
        Some(entry) => Hook::Other(describe(entry)),
        None => Hook::Missing,
    }
}

pub enum Hook {
    Ours(String),
    Other(String),
    Missing,
    Unreadable,
}

/// The settings file to edit and its current text. A symlinked file (dotfile
/// managers do this) is followed, so we rewrite the real file rather than
/// replacing the link with a copy.
fn read_settings(paths: &Paths) -> Result<(PathBuf, String), String> {
    let file = paths.settings_file();
    let file = fs::canonicalize(&file).unwrap_or(file);
    match fs::read_to_string(&file) {
        Ok(text) => Ok((file, text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((file, String::new())),
        Err(e) => Err(format!("Couldn't read {}: {e}", paths.pretty(&file))),
    }
}

fn parse_settings(text: &str, file: &Path, paths: &Paths) -> Result<Map<String, Value>, String> {
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(format!(
            "{} isn't valid JSON, so I've left it alone.\n\
             Fix the file (or add the status line yourself) and run this again:\n\n  \
             \"statusLine\": {{ \"type\": \"command\", \"command\": \"track-usage statusline\", \"refreshInterval\": {REFRESH_INTERVAL} }}",
            paths.pretty(file)
        )),
    }
}

fn write_settings(
    file: &Path,
    original: &str,
    settings: &Map<String, Value>,
    paths: &Paths,
) -> Result<(), String> {
    let mut text = to_pretty(settings, &detect_indent(original));
    if original.is_empty() || original.ends_with('\n') {
        text.push('\n');
    }
    // settings.json can hold API keys, so keep whatever permissions it had,
    // and default to private for a file we create.
    let mode = fs::metadata(file)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0o600);
    util::write_atomic(file, text.as_bytes(), mode)
        .map_err(|e| format!("Couldn't write {}: {e}", paths.pretty(file)))
}

/// The command for settings.json. Claude Code runs it through a shell, so a
/// path under home is written with `~` (it survives a synced dotfiles repo
/// better than `/Users/someone`), and anything unusual is quoted.
fn status_command(exe: &Path, home: &Path) -> String {
    let exe = exe.to_string_lossy();
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b))
    };
    let home = home.to_string_lossy();
    let under_home = exe
        .strip_prefix(home.as_ref())
        .filter(|rest| home.len() > 1 && rest.starts_with('/'));
    let program = match under_home {
        Some(rest) if plain(rest) => format!("~{rest}"),
        _ if plain(&exe) => exe.to_string(),
        _ => format!("'{}'", exe.replace('\'', r"'\''")),
    };
    format!("{program} statusline")
}

fn is_ours(entry: &Value) -> bool {
    entry
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|command| {
            let command = command.trim();
            command.contains("track-usage") && command.ends_with("statusline")
        })
}

fn describe(entry: &Value) -> String {
    entry
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("a custom status line")
        .to_string()
}

/// The indentation the file already uses, defaulting to two spaces (which is
/// what Claude Code itself writes).
fn detect_indent(text: &str) -> String {
    text.lines()
        .find_map(|line| {
            let indent: String = line
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect();
            (!indent.is_empty() && line[indent.len()..].starts_with('"')).then_some(indent)
        })
        .unwrap_or_else(|| "  ".to_string())
}

fn to_pretty(settings: &Map<String, Value>, indent: &str) -> String {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    // Writing JSON values into a Vec cannot fail.
    let _ = settings.serialize(&mut serializer);
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_shell_safe() {
        let home = Path::new("/home/sam");
        let cmd = |exe: &str| status_command(Path::new(exe), home);
        assert_eq!(
            cmd("/home/sam/.local/bin/track-usage"),
            "~/.local/bin/track-usage statusline"
        );
        assert_eq!(
            cmd("/usr/local/bin/track-usage"),
            "/usr/local/bin/track-usage statusline"
        );
        assert_eq!(
            cmd("/home/sam2/bin/track-usage"),
            "/home/sam2/bin/track-usage statusline"
        );
        assert_eq!(
            cmd("/home/sam/My Tools/track-usage"),
            "'/home/sam/My Tools/track-usage' statusline"
        );
        assert_eq!(
            cmd("/opt/it's/track-usage"),
            r"'/opt/it'\''s/track-usage' statusline"
        );
    }

    #[test]
    fn recognises_its_own_hook() {
        assert!(is_ours(
            &json!({"type":"command","command":"~/.local/bin/track-usage statusline"})
        ));
        assert!(is_ours(
            &json!({"command":"'/a b/track-usage' statusline "})
        ));
        assert!(!is_ours(&json!({"command":"$HOME/.claude/statusline"})));
        assert!(!is_ours(&json!({"command":"bash ~/track-usage-notes.sh"})));
        assert!(!is_ours(&json!("track-usage statusline")));
    }

    #[test]
    fn rewriting_keeps_order_numbers_and_indent() {
        let original = "{\n    \"zeta\": 1.0,\n    \"alpha\": [\n        0.10,\n        12345678901234567890123,\n        -2.50\n    ],\n    \"empty\": [],\n    \"nested\": {\n        \"b\": true,\n        \"a\": null,\n        \"none\": {}\n    },\n    \"text\": \"caf\u{e9} \\u2603 \\\"q\\\" \\n\"\n}\n";
        let settings = match serde_json::from_str::<Value>(original).unwrap() {
            Value::Object(map) => map,
            _ => unreachable!(),
        };
        let indent = detect_indent(original);
        assert_eq!(indent, "    ");
        let rewritten = to_pretty(&settings, &indent) + "\n";
        // Only the snowman escape is normalised; everything else is identical.
        assert_eq!(rewritten, original.replace("\\u2603", "\u{2603}"));
    }

    #[test]
    fn indent_detection() {
        assert_eq!(detect_indent("{\n\t\"a\": 1\n}"), "\t");
        assert_eq!(detect_indent("{\"a\":1}"), "  ");
        assert_eq!(detect_indent(""), "  ");
    }
}
