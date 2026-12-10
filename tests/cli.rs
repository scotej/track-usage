//! End-to-end tests for the everyday commands: set, get, reset, preview,
//! doctor, and what happens when there's no terminal to draw a panel on.

mod common;

use std::fs;
use std::process::Stdio;
use std::time::{Duration, Instant};

use common::*;

const SAMPLE: &str =
    "~/projects/atlas | ctx 47% | 5h 38% left · limit ~51m (2h00m) | 7d 79% left (3d11h) | burn $40/hr | $0.42";

#[test]
fn preview_prints_the_sample_line() {
    let sandbox = Sandbox::new();
    assert_eq!(sandbox.ok(&["preview"]).trim_end(), SAMPLE);
    assert!(sandbox
        .ok(&["preview", "--color"])
        .contains("\x1b[36m~/projects/atlas"));
}

#[test]
fn without_a_terminal_it_reports_instead_of_waiting() {
    let sandbox = Sandbox::new();
    // An agent's shell often leaves stdin open and silent. Nothing may hang.
    let mut child = sandbox
        .command(&[])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "hung waiting for input"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success());
    let output = child.wait_with_output().unwrap();
    let out = text(&output.stdout);
    assert!(
        out.contains("Not hooked into Claude Code yet. Run: track-usage install"),
        "{out}"
    );
    assert!(out.contains("currency      USD"), "{out}");
    assert!(out.contains("track-usage set <setting> <value>"), "{out}");
}

#[test]
fn set_get_and_reset() {
    let sandbox = Sandbox::new();
    let out = sandbox.ok(&["set", "panels", "model,spend,cost"]);
    assert!(out.starts_with("panels = model,spend,cost\n"), "{out}");
    // Every change echoes what the line now looks like.
    assert!(out.contains("Opus | today $27.30 | $0.42"), "{out}");

    sandbox.ok(&["set", "spend_period", "month"]);
    sandbox.ok(&["set", "limits", "used"]);
    sandbox.ok(&["set", "separator", "dot"]);
    assert_eq!(sandbox.ok(&["get", "spend-period"]), "month\n");
    assert_eq!(
        sandbox.ok(&["preview"]).trim_end(),
        "Opus · month $512.40 · $0.42"
    );

    let all = sandbox.ok(&["get"]);
    for line in [
        "panels        model,spend,cost",
        "limits        used",
        "burn-window   30",
        "path          full",
    ] {
        assert!(all.contains(line), "missing {line:?} in:\n{all}");
    }

    assert!(sandbox.ok(&["reset"]).contains(SAMPLE));
    assert!(!sandbox.config_file().exists());
    assert_eq!(
        sandbox.ok(&["get", "panels"]),
        "dir,context,5h,7d,burn,cost\n"
    );
}

#[test]
fn panels_can_be_given_as_separate_words() {
    let sandbox = Sandbox::new();
    sandbox.ok(&["set", "panels", "cost", "ctx", "weekly"]);
    assert_eq!(sandbox.ok(&["get", "panels"]), "cost,context,7d\n");
}

#[test]
fn mistakes_are_explained_and_change_nothing() {
    let sandbox = Sandbox::new();
    let cases: [(&[&str], &str); 6] = [
        (&["set", "limits", "some"], "Use left | used."),
        (&["set", "panels", "dir,clock"], "\"clock\" isn't a panel"),
        (&["set", "colour", "blue"], "no setting called \"colour\""),
        (
            &["set", "currency", "dollars"],
            "doesn't look like a currency code",
        ),
        (&["set", "limits"], "Usage: track-usage set"),
        (&["get", "nope"], "no setting called \"nope\""),
    ];
    for (args, expected) in cases {
        let output = sandbox.run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            text(&output.stderr).contains(expected),
            "{args:?}: {}",
            text(&output.stderr)
        );
    }
    assert!(!sandbox.config_file().exists());

    let output = sandbox.run(&["frobnicate"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).contains("doesn't have a \"frobnicate\" command"));
}

#[test]
fn choosing_a_currency_fetches_its_rate_straight_away() {
    let sandbox = Sandbox::new();
    sandbox.stub_rates();
    let out = sandbox.ok(&["set", "currency", "aud"]);
    assert!(
        out.starts_with("currency = AUD  (1 USD = 1.5 AUD)"),
        "{out}"
    );
    assert!(out.contains("burn A$59/hr | A$0.63"), "{out}");
    assert_eq!(sandbox.curl_calls(), 1);
    // Switching between currencies we already have rates for needs no fetch.
    assert!(sandbox.ok(&["set", "currency", "JPY"]).contains("¥63"));
    assert!(sandbox.ok(&["set", "currency", "USD"]).contains("$0.42"));
    assert_eq!(sandbox.curl_calls(), 1);
}

#[test]
fn a_currency_nobody_publishes_is_refused() {
    let sandbox = Sandbox::new();
    sandbox.stub_rates();
    let output = sandbox.run(&["set", "currency", "XXX"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).contains("no exchange rate published for XXX"));
    assert_eq!(sandbox.ok(&["get", "currency"]), "USD\n");
}

#[test]
fn offline_the_currency_is_saved_and_dollars_shown_meanwhile() {
    let sandbox = Sandbox::new();
    let out = sandbox.ok(&["set", "currency", "EUR"]);
    assert!(
        out.contains("amounts stay in dollars until a rate arrives"),
        "{out}"
    );
    assert!(out.contains("burn $40/hr | $0.42"), "{out}");
    assert_eq!(sandbox.ok(&["get", "currency"]), "EUR\n");
}

#[test]
fn doctor_before_and_after_install() {
    let sandbox = Sandbox::new();
    let binary = sandbox.installed_binary();
    let doctor = || {
        sandbox
            .command_for(&binary, &["doctor"])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };

    let before = doctor();
    assert_eq!(before.status.code(), Some(1));
    let out = text(&before.stdout);
    assert!(
        out.contains("✗ Claude Code has no status line set. Run: track-usage install"),
        "{out}"
    );
    assert!(out.contains("Something needs fixing"), "{out}");

    assert!(sandbox
        .command_for(&binary, &["install"])
        .output()
        .unwrap()
        .status
        .success());
    let after = doctor();
    let out = text(&after.stdout);
    assert_eq!(after.status.code(), Some(0), "{out}");
    for expected in [
        "✓ Claude Code runs ~/.local/bin/track-usage statusline",
        "✓ Using the default settings",
        "✓ Tracking 0 sessions, $0.00 spent today",
        "✓ Showing US dollars, no conversion needed",
        "! ~/.local/bin isn't on your PATH",
    ] {
        assert!(out.contains(expected), "missing {expected:?} in:\n{out}");
    }

    // If the binary the hook points at disappears, say so.
    fs::write(
        sandbox.settings_file(),
        r#"{"statusLine": {"type": "command", "command": "~/gone/track-usage statusline"}}"#,
    )
    .unwrap();
    let broken = doctor();
    assert_eq!(broken.status.code(), Some(1));
    assert!(text(&broken.stdout).contains("that file is missing"));
}

#[test]
fn doctor_reports_on_a_converted_currency() {
    let sandbox = Sandbox::new();
    sandbox.write(&sandbox.config_file(), r#"{"currency": "AUD"}"#);
    let out = text(&sandbox.run(&["doctor"]).stdout);
    assert!(out.contains("! No rate for AUD yet"), "{out}");

    sandbox.write(
        &sandbox.state("rates.json"),
        r#"{"rates": {"AUD": 1.5162}}"#,
    );
    let out = text(&sandbox.run(&["doctor"]).stdout);
    assert!(
        out.contains("✓ AUD at 1.5162 to the dollar, updated just now"),
        "{out}"
    );
    assert!(
        out.contains("✓ Settings at ~/.config/track-usage/config.json"),
        "{out}"
    );
}

#[test]
fn help_and_version() {
    let sandbox = Sandbox::new();
    let version = sandbox.ok(&["--version"]);
    assert_eq!(
        version,
        format!("track-usage {}\n", env!("CARGO_PKG_VERSION"))
    );
    for flag in ["help", "-h", "--help"] {
        let help = sandbox.ok(&[flag]);
        for expected in [
            "track-usage install",
            "track-usage uninstall",
            "spend-period",
            "dir, model, context, 5h, 7d, burn, cost, spend",
        ] {
            assert!(help.contains(expected), "missing {expected:?}");
        }
    }
}
