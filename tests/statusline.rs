//! End-to-end tests for `track-usage statusline`: the real binary, fed
//! payloads on stdin the way Claude Code feeds them.

mod common;

use std::fs;
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};

#[test]
fn renders_the_whole_line() {
    let sandbox = Sandbox::new();
    assert_eq!(
        sandbox.render(&payload(SESSION_A, 0.42, 62.0)),
        "/work/demo | ctx 47% | 5h 38% left (2h00m) | 7d 78.8% left (3d11h) | $0.42"
    );
}

#[test]
fn colours_by_default_and_respects_no_color() {
    let sandbox = Sandbox::new();
    let raw = payload(SESSION_A, 0.42, 62.0).to_string();
    let mut command = sandbox.command(&["statusline"]);
    command.env_remove("NO_COLOR");
    let coloured = feed(command, &raw);
    assert!(
        coloured.starts_with("\x1b[36m/work/demo\x1b[0m"),
        "{coloured:?}"
    );
    assert!(!sandbox.render_with(&raw, &[]).contains('\x1b'));
}

#[test]
fn home_becomes_a_tilde() {
    let sandbox = Sandbox::new();
    let mut p = payload(SESSION_A, 1.0, 10.0);
    p["workspace"]["current_dir"] = json!(sandbox.home.join("code/app"));
    assert!(sandbox.render(&p).starts_with("~/code/app | "));
    p["workspace"]["current_dir"] = json!(sandbox.home);
    assert!(sandbox.render(&p).starts_with("~ | "));
}

#[test]
fn missing_null_and_quoted_fields() {
    let sandbox = Sandbox::new();
    assert_eq!(sandbox.render(&json!({})), "");

    let mut p = payload(SESSION_A, 0.42, 62.3);
    p["rate_limits"]["five_hour"]["used_percentage"] = json!("62.3");
    p["rate_limits"]["seven_day"]["used_percentage"] = json!("21.2");
    p["cost"]["total_cost_usd"] = json!("0.42");
    p["workspace"]["current_dir"] = json!("");
    p["context_window"]["remaining_percentage"] = Value::Null;
    let out = sandbox.render(&p);
    assert!(out.starts_with("5h 37.7% left"), "{out}");
    assert!(out.contains("7d 78.8% left"), "{out}");
    assert!(out.ends_with("$0.42"), "{out}");
    assert!(!out.contains("ctx"), "{out}");

    // API-key users have no rate limits at all.
    p.as_object_mut().unwrap().remove("rate_limits");
    let out = sandbox.render(&p);
    assert!(!out.contains("5h") && !out.contains("7d"), "{out}");
}

#[test]
fn hostile_input_never_breaks_the_line() {
    let sandbox = Sandbox::new();
    for value in [
        json!("nan"),
        json!("inf"),
        json!("1e309"),
        json!("1e100"),
        json!(-1),
    ] {
        let mut p = payload(SESSION_A, 0.42, 0.0);
        p["rate_limits"]["five_hour"]["used_percentage"] = value.clone();
        p["rate_limits"]["seven_day"]["used_percentage"] = value.clone();
        p["context_window"]["remaining_percentage"] = value.clone();
        let out = sandbox.render(&p);
        assert_eq!(out, "/work/demo | $0.42", "{value}");
    }
    // Numbers too big for a float, written bare.
    let raw = payload(SESSION_A, 0.42, 55.5)
        .to_string()
        .replace("55.5", "1e309");
    assert_eq!(
        sandbox.render_with(&raw, &[]),
        "/work/demo | ctx 47% | 7d 78.8% left (3d11h) | $0.42"
    );
    // And things that aren't a payload at all.
    for junk in [
        "",
        "not json",
        "[1, 2, 3]",
        "\"hello\"",
        "{\"cost\": {\"total_cost_usd\": {}}}",
    ] {
        assert_eq!(sandbox.render_with(junk, &[]), "", "{junk:?}");
    }
}

#[test]
fn usage_shows_at_once_without_waiting_for_a_trend_sample() {
    let sandbox = Sandbox::new();
    sandbox.render(&payload(SESSION_A, 1.0, 62.3));
    // A moment later the percentage has moved. It's shown straight away and
    // remembered for the other sessions, but it's too soon for another trend
    // sample, so the history the estimate is built on doesn't grow.
    let out = sandbox.render(&payload(SESSION_A, 1.0, 62.4));
    assert!(out.contains("5h 37.6% left"), "{out}");
    let ledger = sandbox.ledger();
    assert_eq!(ledger["trend"].as_array().unwrap().len(), 1);
    assert_eq!(ledger["limits"]["five_hour"][0].as_f64(), Some(62.4));
}

#[test]
fn a_busy_lock_never_holds_up_a_render() {
    let sandbox = Sandbox::new();
    sandbox.render(&payload(SESSION_A, 1.0, 62.3));
    let before = fs::read(sandbox.state("ledger.json")).unwrap();

    let lock = fs::File::open(sandbox.state("ledger.json.lock")).unwrap();
    lock.lock().unwrap();
    let started = Instant::now();
    let out = sandbox.render(&payload(SESSION_A, 3.0, 70.0));
    assert!(started.elapsed() < Duration::from_secs(1));
    // The line is still complete and current...
    assert!(
        out.contains("5h 30% left") && out.contains("burn $24/hr"),
        "{out}"
    );
    // ...but saving waited for a render that could take the lock.
    assert_eq!(fs::read(sandbox.state("ledger.json")).unwrap(), before);
    drop(lock);

    // Once the lock is free, the next render saves what was skipped. (Retried
    // because another test thread's freshly forked child can keep our lock
    // handle alive for a moment after we've let go of it.)
    wait_for("a render to save the skipped change", || {
        let out = sandbox.render(&payload(SESSION_A, 3.0, 70.0));
        assert!(out.contains("burn $24/hr"), "{out}");
        sandbox.ledger()["sessions"][SESSION_A][0].as_f64() == Some(3.0)
    });
}

#[test]
fn time_to_limit_and_window_reset() {
    let sandbox = Sandbox::new();
    let now = now();
    let seed = json!({ "version": 1, "trend": [[now - 300, 40.0], [now - 30, 49.0]] });
    sandbox.write(&sandbox.state("ledger.json"), &seed.to_string());

    // Ten points in five minutes, fifty to go: twenty-five minutes.
    let out = sandbox.render(&payload(SESSION_A, 1.0, 50.0));
    assert!(out.contains("5h 50% left · limit ~25m (2h00m)"), "{out}");

    // A later reset time means a new window. Usage starts over, and the old
    // trend is discarded along with its estimate.
    let mut next = payload(SESSION_A, 1.0, 1.0);
    next["rate_limits"]["five_hour"]["resets_at"] = json!(now + 5 * 3600 + 30);
    let out = sandbox.render(&next);
    assert!(out.contains("5h 99% left (5h00m)"), "{out}");
    assert_eq!(sandbox.ledger()["trend"].as_array().unwrap().len(), 1);
}

#[test]
fn safe_when_the_window_resets_before_the_limit() {
    let sandbox = Sandbox::new();
    let now = now();
    let seed = json!({ "version": 1, "trend": [[now - 300, 40.0], [now - 30, 49.0]] });
    sandbox.write(&sandbox.state("ledger.json"), &seed.to_string());
    let mut soon = payload(SESSION_A, 1.0, 50.0);
    soon["rate_limits"]["five_hour"]["resets_at"] = json!(now + 630);
    let out = sandbox.render(&soon);
    assert!(out.contains("5h 50% left · safe (10m)"), "{out}");
}

#[test]
fn every_session_shows_the_newest_limits() {
    let sandbox = Sandbox::new();
    sandbox.write(&sandbox.config_file(), r#"{"panels": ["5h", "7d"]}"#);
    let weekly =
        |p: &mut Value, used: f64| p["rate_limits"]["seven_day"]["used_percentage"] = json!(used);

    // Two sessions open. Both last heard from the API at 40%.
    sandbox.render(&payload(SESSION_A, 1.0, 40.0));
    let idle = payload(SESSION_B, 5.0, 40.0);
    assert_eq!(
        sandbox.render(&idle),
        "5h 60% left (2h00m) | 7d 78.8% left (3d11h)"
    );

    // One of them gets on with some work.
    let mut busy = payload(SESSION_A, 2.5, 58.0);
    weekly(&mut busy, 24.0);
    assert_eq!(
        sandbox.render(&busy),
        "5h 42% left (2h00m) | 7d 76% left (3d11h)"
    );

    // The other is still handed its old numbers, and shows the new ones.
    assert_eq!(
        sandbox.render(&idle),
        "5h 42% left (2h00m) | 7d 76% left (3d11h)"
    );
    // Its stale reading hasn't been mistaken for a window reset, which would
    // have thrown away the history the time-to-limit estimate needs.
    assert_eq!(sandbox.ledger()["trend"][0][1].as_f64(), Some(40.0));

    // A session with no plan limits in its payload doesn't borrow them.
    let mut api_key = payload(SESSION_B, 6.0, 0.0);
    api_key.as_object_mut().unwrap().remove("rate_limits");
    assert_eq!(sandbox.render(&api_key), "");
}

#[test]
fn burn_and_spend_add_up_across_sessions() {
    let sandbox = Sandbox::new();
    sandbox.write(
        &sandbox.config_file(),
        r#"{"panels": ["burn", "spend", "cost"]}"#,
    );
    // Both sessions were already running, so their first sighting is a baseline.
    assert_eq!(
        sandbox.render(&payload(SESSION_A, 1.0, 10.0)),
        "today $0.00 | $1.00"
    );
    assert_eq!(
        sandbox.render(&payload(SESSION_B, 2.0, 10.0)),
        "today $0.00 | $2.00"
    );
    // Then each spends a little.
    sandbox.render(&payload(SESSION_A, 1.5, 10.0));
    let out = sandbox.render(&payload(SESSION_B, 2.25, 10.0));
    assert_eq!(out, "burn $9.0/hr | today $0.75 | $2.25");
    // Rendering again without new spend changes nothing.
    assert_eq!(sandbox.render(&payload(SESSION_B, 2.25, 10.0)), out);
}

#[test]
fn a_brand_new_session_counts_from_its_first_dollar() {
    let sandbox = Sandbox::new();
    sandbox.write(&sandbox.config_file(), r#"{"panels": ["spend"]}"#);
    let mut p = payload(SESSION_A, 0.30, 10.0);
    p["cost"]["total_duration_ms"] = json!(20_000);
    assert_eq!(sandbox.render(&p), "today $0.30");
}

#[test]
fn simultaneous_renders_lose_nothing() {
    let sandbox = Sandbox::new();
    sandbox.write(&sandbox.config_file(), r#"{"panels": ["spend"]}"#);
    let sessions: Vec<String> = (0..24)
        .map(|i| format!("{i:08}-0000-4000-8000-000000000000"))
        .collect();
    let fresh = |session: &str| {
        let mut p = payload(session, 0.5, 10.0);
        p["cost"]["total_duration_ms"] = json!(1000);
        p
    };
    std::thread::scope(|scope| {
        for session in &sessions {
            let (sandbox, fresh) = (&sandbox, &fresh);
            scope.spawn(move || sandbox.render(&fresh(session)));
        }
    });
    // Renders that found the lock busy skipped saving. The next quiet pass
    // picks up exactly what was skipped, with no double counting.
    for session in &sessions {
        sandbox.render(&fresh(session));
    }
    assert_eq!(sandbox.render(&fresh(&sessions[0])), "today $12.00");
    assert_eq!(sandbox.ledger()["sessions"].as_object().unwrap().len(), 24);
    // And no half-written temp files are left behind.
    let leftovers: Vec<_> = fs::read_dir(sandbox.state(""))
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn a_corrupt_ledger_is_replaced_not_fatal() {
    let sandbox = Sandbox::new();
    sandbox.write(&sandbox.state("ledger.json"), "{\"sessions\": [oops");
    let out = sandbox.render(&payload(SESSION_A, 1.0, 10.0));
    assert!(out.ends_with("$1.00"), "{out}");
    assert_eq!(sandbox.ledger()["version"].as_i64(), Some(1));
}

#[test]
fn dollars_never_touch_the_network() {
    let sandbox = Sandbox::new();
    for _ in 0..3 {
        sandbox.render(&payload(SESSION_A, 1.0, 10.0));
    }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(sandbox.curl_calls(), 0);
    assert!(!sandbox.state("rates.json").exists());
    assert!(!sandbox.state("rates.attempt").exists());
}

#[test]
fn converts_with_a_cached_rate() {
    let sandbox = Sandbox::new();
    sandbox.write(
        &sandbox.config_file(),
        r#"{"currency": "AUD", "panels": ["burn", "cost"]}"#,
    );
    sandbox.write(
        &sandbox.state("rates.json"),
        r#"{"rates": {"USD": 1, "AUD": 1.5, "JPY": 150}}"#,
    );
    sandbox.render(&payload(SESSION_A, 1.0, 10.0));
    assert_eq!(
        sandbox.render(&payload(SESSION_A, 1.42, 10.0)),
        "burn A$7.6/hr | A$2.13"
    );
    sandbox.write(
        &sandbox.config_file(),
        r#"{"currency": "JPY", "panels": ["cost"]}"#,
    );
    assert_eq!(sandbox.render(&payload(SESSION_A, 1.42, 10.0)), "¥213");
    // A fresh cache means no reason to fetch.
    assert_eq!(sandbox.curl_calls(), 0);
}

#[test]
fn a_missing_rate_is_fetched_once_in_the_background() {
    let sandbox = Sandbox::new();
    sandbox.stub_slow_rates();
    sandbox.write(
        &sandbox.config_file(),
        r#"{"currency": "AUD", "panels": ["cost"]}"#,
    );
    // Until the rate arrives, the line stays in dollars rather than guessing.
    assert_eq!(sandbox.render(&payload(SESSION_A, 2.0, 10.0)), "$2.00");
    for _ in 0..4 {
        sandbox.render(&payload(SESSION_A, 2.0, 10.0));
    }
    wait_for("the background fetch", || {
        sandbox.state("rates.json").exists()
    });
    assert_eq!(sandbox.render(&payload(SESSION_A, 2.0, 10.0)), "A$3.00");
    assert_eq!(sandbox.curl_calls(), 1);
}

#[test]
fn a_failed_fetch_backs_off_before_trying_again() {
    let sandbox = Sandbox::new();
    sandbox.write(
        &sandbox.config_file(),
        r#"{"currency": "AUD", "panels": ["cost"]}"#,
    );
    for _ in 0..5 {
        assert_eq!(sandbox.render(&payload(SESSION_A, 2.0, 10.0)), "$2.00");
    }
    wait_for("the first attempt", || sandbox.curl_calls() == 1);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sandbox.curl_calls(), 1);

    // A quarter of an hour later it's worth another go.
    age(&sandbox.state("rates.attempt"), 16 * 60);
    sandbox.render(&payload(SESSION_A, 2.0, 10.0));
    wait_for("the retry", || sandbox.curl_calls() == 2);
}

#[test]
fn a_stale_rate_is_still_used_while_it_refreshes() {
    let sandbox = Sandbox::new();
    sandbox.stub_slow_rates();
    sandbox.write(
        &sandbox.config_file(),
        r#"{"currency": "AUD", "panels": ["cost"]}"#,
    );
    sandbox.write(&sandbox.state("rates.json"), r#"{"rates": {"AUD": 1.25}}"#);
    age(&sandbox.state("rates.json"), 13 * 3600);
    assert_eq!(sandbox.render(&payload(SESSION_A, 2.0, 10.0)), "A$2.50");
    wait_for("the refresh", || sandbox.curl_calls() == 1);
    wait_for("the new rate", || {
        sandbox.render(&payload(SESSION_A, 2.0, 10.0)) == "A$3.00"
    });
}

#[test]
fn tightens_up_when_claude_code_reports_a_narrow_terminal() {
    let sandbox = Sandbox::new();
    let mut p = payload(SESSION_A, 0.42, 62.0);
    p["workspace"]["current_dir"] = json!("/srv/projects/a-long-folder/demo");
    let raw = p.to_string();
    assert!(sandbox
        .render_with(&raw, &[("COLUMNS", "200")])
        .starts_with("/srv/projects/a-long-folder/demo | "));
    assert!(sandbox
        .render_with(&raw, &[("COLUMNS", "96")])
        .starts_with("a-long-folder/demo | "));
    assert_eq!(
        sandbox.render_with(&raw, &[("COLUMNS", "60")]),
        "demo | ctx 47% | 5h 38% left | 7d 78.8% left | $0.42"
    );
    // A nonsense width is ignored.
    assert!(sandbox
        .render_with(&raw, &[("COLUMNS", "wide")])
        .starts_with("/srv/projects/"));
}

#[test]
fn each_claude_config_dir_gets_its_own_ledger() {
    let sandbox = Sandbox::new();
    sandbox.render(&payload(SESSION_A, 1.0, 80.0));
    let other = sandbox.home.join("work-account");
    let raw = payload(SESSION_B, 1.0, 5.0).to_string();
    sandbox.render_with(&raw, &[("CLAUDE_CONFIG_DIR", other.to_str().unwrap())]);
    let ledgers: Vec<String> = fs::read_dir(sandbox.state(""))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("ledger") && name.ends_with(".json"))
        .collect();
    assert_eq!(ledgers.len(), 2, "{ledgers:?}");
    // The first account's trend wasn't reset by the second one's low usage.
    assert_eq!(sandbox.ledger()["trend"][0][1].as_f64(), Some(80.0));
}

#[test]
fn no_input_at_all_prints_an_empty_line() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["statusline"]);
    assert!(output.status.success());
    assert_eq!(text(&output.stdout), "\n");
}
