//! End-to-end tests for `track-usage install` and `uninstall`, run against
//! a copy of the binary inside a throwaway home directory.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use common::*;
use serde_json::{json, Value};

/// A settings file with the kinds of things real ones have in them.
const SETTINGS: &str = r#"{
  "model": "opus",
  "env": {
    "SOME_TOKEN": "s3cret",
    "TIMEOUT": "30"
  },
  "permissions": {
    "allow": [
      "Bash(git status)",
      "Read(~/notes/**)"
    ],
    "deny": []
  },
  "cleanupPeriodDays": 30,
  "ratio": 0.50,
  "note": "café ☕ \"quoted\"",
  "enabledPlugins": {}
}
"#;

fn run(sandbox: &Sandbox, args: &[&str]) -> Output {
    let binary = sandbox.installed_binary();
    sandbox
        .command_for(&binary, args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn settings(sandbox: &Sandbox) -> Value {
    serde_json::from_str(&fs::read_to_string(sandbox.settings_file()).unwrap()).unwrap()
}

#[test]
fn installs_into_a_home_with_no_claude_settings() {
    let sandbox = Sandbox::new();
    let output = run(&sandbox, &["install"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("now your Claude Code status line"));
    assert_eq!(
        settings(&sandbox),
        json!({ "statusLine": {
            "type": "command",
            "command": "~/.local/bin/track-usage statusline",
            "refreshInterval": 15
        }})
    );
    // A file we created may hold secrets later, so it starts out private.
    let mode = fs::metadata(sandbox.settings_file())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn the_installed_command_works_the_way_claude_code_runs_it() {
    let sandbox = Sandbox::new();
    run(&sandbox, &["install"]);
    let command = settings(&sandbox)["statusLine"]["command"]
        .as_str()
        .unwrap()
        .to_string();
    // Claude Code hands the command to a shell with the payload on stdin.
    let mut shell = Command::new("/bin/sh");
    shell
        .args(["-c", &command])
        .env_clear()
        .env("HOME", &sandbox.home)
        .env("PATH", "/bin")
        .env("NO_COLOR", "1");
    let line = feed(shell, &payload(SESSION_A, 0.42, 62.0).to_string());
    assert!(
        line.starts_with("/work/demo | ctx 47% | 5h 38% left"),
        "{line}"
    );
}

#[test]
fn changes_only_its_own_key() {
    let sandbox = Sandbox::new();
    sandbox.write(&sandbox.settings_file(), SETTINGS);
    fs::set_permissions(sandbox.settings_file(), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(run(&sandbox, &["install"]).status.success());

    let after = fs::read_to_string(sandbox.settings_file()).unwrap();
    let added = "  \"enabledPlugins\": {},\n  \"statusLine\": {\n    \"type\": \"command\",\n    \"command\": \"~/.local/bin/track-usage statusline\",\n    \"refreshInterval\": 15\n  }\n}\n";
    let expected = SETTINGS.replace("  \"enabledPlugins\": {}\n}\n", added);
    assert_eq!(after, expected);
    let mode = fs::metadata(sandbox.settings_file())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o644);

    // Installing again is a no-op.
    let again = run(&sandbox, &["install"]);
    assert!(text(&again.stdout).contains("already"));
    assert_eq!(
        fs::read_to_string(sandbox.settings_file()).unwrap(),
        expected
    );

    // And uninstalling leaves the file exactly as we found it.
    assert!(run(&sandbox, &["uninstall"]).status.success());
    assert_eq!(
        fs::read_to_string(sandbox.settings_file()).unwrap(),
        SETTINGS
    );
}

#[test]
fn replaces_an_existing_status_line_and_puts_it_back() {
    let sandbox = Sandbox::new();
    let original = "{\n    \"statusLine\": {\n        \"type\": \"command\",\n        \"command\": \"$HOME/.claude/statusline\",\n        \"padding\": 2,\n        \"refreshInterval\": 5\n    },\n    \"theme\": \"dark\"\n}";
    sandbox.write(&sandbox.settings_file(), original);

    let output = run(&sandbox, &["install"]);
    assert!(text(&output.stdout).contains("It replaced: $HOME/.claude/statusline"));
    let installed = fs::read_to_string(sandbox.settings_file()).unwrap();
    // Same four-space indent, same position, padding carried over, and still
    // no trailing newline, because there wasn't one.
    assert_eq!(
        installed,
        "{\n    \"statusLine\": {\n        \"type\": \"command\",\n        \"command\": \"~/.local/bin/track-usage statusline\",\n        \"padding\": 2,\n        \"refreshInterval\": 15\n    },\n    \"theme\": \"dark\"\n}"
    );
    // The untouched original is kept as a backup too.
    assert_eq!(
        fs::read_to_string(sandbox.state("settings.backup.json")).unwrap(),
        original
    );

    let output = run(&sandbox, &["uninstall"]);
    assert!(text(&output.stdout).contains("previous status line is back: $HOME/.claude/statusline"));
    assert_eq!(
        fs::read_to_string(sandbox.settings_file()).unwrap(),
        original
    );
}

#[test]
fn keeps_tuning_done_to_its_own_entry() {
    let sandbox = Sandbox::new();
    sandbox.write(
        &sandbox.settings_file(),
        r#"{"statusLine": {"type": "command", "command": "/old/place/track-usage statusline", "refreshInterval": 5, "padding": 1}}"#,
    );
    let output = run(&sandbox, &["install"]);
    assert!(text(&output.stdout).contains("now points at this copy"));
    assert_eq!(
        settings(&sandbox)["statusLine"],
        json!({
            "type": "command",
            "command": "~/.local/bin/track-usage statusline",
            "refreshInterval": 5,
            "padding": 1
        })
    );
    // Our own older entry is not something to "restore" on uninstall.
    run(&sandbox, &["uninstall"]);
    assert_eq!(settings(&sandbox), json!({}));
}

#[test]
fn leaves_broken_settings_alone() {
    let sandbox = Sandbox::new();
    for broken in ["{ \"model\": \"opus\", }", "[]", "{\"a\": 1} trailing"] {
        sandbox.write(&sandbox.settings_file(), broken);
        let output = run(&sandbox, &["install"]);
        assert_eq!(output.status.code(), Some(1), "{broken}");
        assert!(
            text(&output.stderr).contains("isn't valid JSON"),
            "{broken}"
        );
        assert_eq!(fs::read_to_string(sandbox.settings_file()).unwrap(), broken);
        // Uninstall refuses the same way, and removes nothing.
        let output = run(&sandbox, &["uninstall"]);
        assert_eq!(output.status.code(), Some(1), "{broken}");
        assert!(sandbox.installed_binary().exists());
    }
}

#[test]
fn follows_a_symlinked_settings_file() {
    let sandbox = Sandbox::new();
    let real = sandbox.home.join("dotfiles/claude-settings.json");
    sandbox.write(&real, "{\n  \"theme\": \"dark\"\n}\n");
    fs::create_dir_all(sandbox.home.join(".claude")).unwrap();
    std::os::unix::fs::symlink(&real, sandbox.settings_file()).unwrap();

    assert!(run(&sandbox, &["install"]).status.success());
    assert!(fs::symlink_metadata(sandbox.settings_file())
        .unwrap()
        .is_symlink());
    assert!(fs::read_to_string(&real)
        .unwrap()
        .contains("track-usage statusline"));
}

#[test]
fn honours_claude_config_dir() {
    let sandbox = Sandbox::new();
    let custom = sandbox.home.join("elsewhere");
    let binary = sandbox.installed_binary();
    let output = sandbox
        .command_for(&binary, &["install"])
        .env("CLAUDE_CONFIG_DIR", &custom)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(custom.join("settings.json").exists());
    assert!(!sandbox.settings_file().exists());
}

#[test]
fn uninstall_removes_every_trace() {
    let sandbox = Sandbox::new();
    sandbox.write(&sandbox.settings_file(), SETTINGS);
    run(&sandbox, &["install"]);
    run(&sandbox, &["set", "limits", "used"]);
    run(&sandbox, &["set", "price-updates", "off"]);
    let binary = sandbox.installed_binary();
    feed(
        sandbox.command_for(&binary, &["statusline"]),
        &payload(SESSION_A, 1.0, 10.0).to_string(),
    );
    assert!(sandbox.config_file().exists() && sandbox.state("ledger.json").exists());
    // Let the background transcript scan finish, so it isn't still writing
    // while everything is being removed.
    wait_for("the transcript scan", || {
        sandbox.state("usage.json").exists()
    });

    let output = run(&sandbox, &["uninstall"]);
    assert!(output.status.success());
    assert_eq!(
        fs::read_to_string(sandbox.settings_file()).unwrap(),
        SETTINGS
    );
    for gone in [
        ".config/track-usage",
        ".local/state/track-usage",
        ".local/bin/track-usage",
    ] {
        assert!(!sandbox.home.join(gone).exists(), "{gone} is still there");
    }
}

#[test]
fn uninstall_leaves_someone_elses_status_line_alone() {
    let sandbox = Sandbox::new();
    let theirs = "{\n  \"statusLine\": {\n    \"type\": \"command\",\n    \"command\": \"my-own-line\"\n  }\n}\n";
    sandbox.write(&sandbox.settings_file(), theirs);
    let output = run(&sandbox, &["uninstall"]);
    assert!(text(&output.stdout).contains("wasn't using track-usage"));
    assert_eq!(fs::read_to_string(sandbox.settings_file()).unwrap(), theirs);
}

#[test]
fn a_path_with_spaces_is_quoted() {
    let sandbox = Sandbox::new();
    let odd = sandbox.home.join("My Tools/track-usage");
    place_executable(Path::new(BIN), &odd);
    let output = sandbox.command_for(&odd, &["install"]).output().unwrap();
    assert!(output.status.success());
    let command = settings(&sandbox)["statusLine"]["command"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(command, format!("'{}' statusline", odd.display()));
    let mut shell = Command::new("/bin/sh");
    shell
        .args(["-c", &command])
        .env_clear()
        .env("HOME", &sandbox.home);
    let line = feed(shell, &payload(SESSION_A, 0.42, 62.0).to_string());
    assert!(line.contains("ctx"), "{line}");
}
