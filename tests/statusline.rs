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
    assert!(out.contains("5h 30% left"), "{out}");
    // ...but saving waited for a render that could take the lock.
    assert_eq!(fs::read(sandbox.state("ledger.json")).unwrap(), before);
    drop(lock);

    // Once the lock is free, the next render saves what was skipped. (Retried
    // because another test thread's freshly forked child can keep our lock
    // handle alive for a moment after we've let go of it.)
    wait_for("a render to save the skipped change", || {
        sandbox.render(&payload(SESSION_A, 3.0, 70.0));
        sandbox.ledger()["sessions"][SESSION_A][0].as_f64() == Some(3.0)
    });
}

#[test]
fn a_corrupt_ledger_is_replaced_not_fatal() {
    let sandbox = Sandbox::new();
    sandbox.write(&sandbox.state("ledger.json"), "{\"sessions\": [oops");
    let out = sandbox.render(&payload(SESSION_A, 1.0, 10.0));
    assert!(out.ends_with("$1.00"), "{out}");
    assert_eq!(sandbox.ledger()["version"].as_i64(), Some(2));
}

// ----- burn rate and spend, which come from the transcripts -----

/// Shows only the figures under test, over a week so that a test running
/// across midnight still sees everything it wrote.
fn spend_only(sandbox: &Sandbox) {
    sandbox.write(
        &sandbox.config_file(),
        r#"{"panels": ["burn", "spend"], "spend_period": "week"}"#,
    );
}

/// A million output tokens on Opus 5.5, which is twenty dollars.
fn twenty_dollars(id: &str, session: &str, at: i64) -> String {
    simple(id, session, "claude-opus-5-5", at, 0, 1_000_000)
}

fn idle() -> Value {
    payload(SESSION_A, 1.0, 10.0)
}

#[test]
fn burn_and_spend_come_from_every_transcript() {
    let sandbox = Sandbox::new();
    spend_only(&sandbox);
    let now = now();
    // One reply in the main session, written once per content block.
    let reply = twenty_dollars("a1", SESSION_A, now - 120);
    sandbox.append(
        &sandbox.transcript(SESSION_A),
        &[reply.clone(), reply.clone(), reply],
    );
    // A subagent of that session: a million input tokens on Sonnet 5.5, $2.
    sandbox.append(
        &sandbox.subagent(SESSION_A, "one"),
        &[simple(
            "s1",
            SESSION_A,
            "claude-sonnet-5-5",
            now - 60,
            1_000_000,
            0,
        )],
    );
    // A session that never drew a status line: 100k input on Haiku 5.5, $0.01.
    sandbox.append(
        &sandbox.transcript(SESSION_B),
        &[simple(
            "b1",
            SESSION_B,
            "claude-haiku-5-5",
            now - 10,
            100_000,
            0,
        )],
    );
    sandbox.scan();
    // $22.01 in all, and all of it in the last five minutes: twelve times
    // that per hour.
    assert_eq!(sandbox.render(&idle()), "burn $264/hr | week $22.01");
    // Scanning again finds nothing new.
    sandbox.scan();
    assert_eq!(sandbox.render(&idle()), "burn $264/hr | week $22.01");
}

#[test]
fn an_advisor_and_cache_writes_are_priced_properly() {
    let sandbox = Sandbox::new();
    spend_only(&sandbox);
    // The shape real transcripts have: two halves of a reply with an advisor
    // consulted in between. The headline counts leave the advisor out, and
    // the headline cache-write split describes only the first half.
    let usage = json!({
        "input_tokens": 4, "output_tokens": 1600,
        "cache_creation_input_tokens": 3500, "cache_read_input_tokens": 245_000,
        "cache_creation": { "ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 2000 },
        "speed": "standard",
        "iterations": [
            { "type": "message", "input_tokens": 2, "output_tokens": 1000,
              "cache_creation_input_tokens": 2000, "cache_read_input_tokens": 120_000,
              "cache_creation": { "ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 2000 } },
            { "type": "advisor_message", "model": "claude-mythos-5-2",
              "input_tokens": 120_000, "output_tokens": 20_000,
              "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0 },
            { "type": "message", "input_tokens": 2, "output_tokens": 600,
              "cache_creation_input_tokens": 1500, "cache_read_input_tokens": 125_000,
              "cache_creation": { "ephemeral_5m_input_tokens": 1500, "ephemeral_1h_input_tokens": 0 } },
        ],
    });
    sandbox.append(
        &sandbox.transcript(SESSION_A),
        &[reply("a1", SESSION_A, "claude-opus-5-5", now() - 10, usage)],
    );
    sandbox.scan();
    // Opus: 4 in, 1600 out, 2000 written for an hour, 1500 for five minutes,
    // 245,000 read: $0.104516. The advisor, on Mythos: $1.76.
    assert_eq!(sandbox.render(&idle()), "burn $22/hr | week $1.86");
}

#[test]
fn history_from_before_it_was_installed_counts() {
    let sandbox = Sandbox::new();
    let now = now();
    let day = 86_400;
    sandbox.append(
        &sandbox.transcript(SESSION_A),
        &[
            twenty_dollars("old", SESSION_A, now - 40 * day),
            twenty_dollars("older", SESSION_A, now - 10 * day),
            twenty_dollars("recent", SESSION_A, now - day),
        ],
    );
    sandbox.scan();
    let show = |period: &str| {
        let config = format!(r#"{{"panels": ["spend"], "spend_period": "{period}"}}"#);
        sandbox.write(&sandbox.config_file(), &config);
        sandbox.render(&idle())
    };
    assert_eq!(show("week"), "week $20.00");
    assert_eq!(show("month"), "month $40.00");
}

#[test]
fn a_render_sets_off_a_scan_of_its_own_transcript() {
    let sandbox = Sandbox::new();
    spend_only(&sandbox);
    let transcript = sandbox.transcript(SESSION_A);
    sandbox.append(&transcript, &[twenty_dollars("a1", SESSION_A, now() - 10)]);
    let mut session = idle();
    session["transcript_path"] = json!(transcript);
    sandbox.render(&session);
    wait_for("the background scan", || {
        sandbox.state("usage.json").exists()
    });
    assert_eq!(sandbox.render(&session), "burn $240/hr | week $20.00");
}

#[test]
fn new_lines_are_picked_up_and_unfinished_ones_wait() {
    let sandbox = Sandbox::new();
    spend_only(&sandbox);
    let transcript = sandbox.transcript(SESSION_A);
    let at = now() - 10;
    sandbox.append(&transcript, &[twenty_dollars("a1", SESSION_A, at)]);
    sandbox.scan();
    assert_eq!(sandbox.render(&idle()), "burn $240/hr | week $20.00");

    // Claude Code is halfway through writing the next reply.
    let next = twenty_dollars("a2", SESSION_A, at);
    let (first_half, second_half) = next.split_at(next.len() / 2);
    let write = |text: &str| {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
    };
    write(first_half);
    sandbox.scan();
    assert_eq!(sandbox.render(&idle()), "burn $240/hr | week $20.00");

    // It finishes the line, then writes the same reply again for its next
    // content block. That's one more request, not two.
    write(&format!("{second_half}\n{next}\n"));
    sandbox.scan();
    assert_eq!(sandbox.render(&idle()), "burn $480/hr | week $40.00");
}

#[test]
fn a_resumed_session_is_not_counted_twice() {
    let sandbox = Sandbox::new();
    spend_only(&sandbox);
    let at = now() - 10;
    let earlier = [
        twenty_dollars("a1", SESSION_A, at),
        twenty_dollars("a2", SESSION_A, at),
    ];
    sandbox.append(&sandbox.transcript(SESSION_A), &earlier);
    sandbox.scan();
    // Resuming copies the earlier requests into a new file, then carries on.
    sandbox.append(&sandbox.transcript(SESSION_B), &earlier);
    sandbox.append(
        &sandbox.transcript(SESSION_B),
        &[twenty_dollars("b1", SESSION_B, at)],
    );
    sandbox.scan();
    assert_eq!(sandbox.render(&idle()), "burn $720/hr | week $60.00");
}

#[test]
fn history_outlives_the_transcripts() {
    let sandbox = Sandbox::new();
    spend_only(&sandbox);
    let transcript = sandbox.transcript(SESSION_A);
    sandbox.append(&transcript, &[twenty_dollars("a1", SESSION_A, now() - 10)]);
    sandbox.scan();
    // Claude Code deletes transcripts after a month. What they held stays.
    fs::remove_file(&transcript).unwrap();
    sandbox.scan();
    assert_eq!(sandbox.render(&idle()), "burn $240/hr | week $20.00");
}

#[test]
fn many_scans_at_once_count_everything_once() {
    let sandbox = Sandbox::new();
    spend_only(&sandbox);
    let at = now() - 10;
    for file in 0..12 {
        let session = format!("{file:08}-0000-4000-8000-000000000000");
        let replies: Vec<String> = (0..5)
            .map(|n| twenty_dollars(&format!("{file}-{n}"), &session, at))
            .collect();
        sandbox.append(&sandbox.transcript(&session), &replies);
    }
    std::thread::scope(|scope| {
        for _ in 0..16 {
            let sandbox = &sandbox;
            scope.spawn(move || {
                sandbox.scan();
                sandbox.render(&idle());
            });
        }
    });
    sandbox.scan();
    // Sixty requests at twenty dollars each.
    assert_eq!(sandbox.render(&idle()), "burn $14,400/hr | week $1,200.00");
    let leftovers: Vec<_> = fs::read_dir(sandbox.state(""))
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn damaged_scan_state_is_rebuilt_from_the_transcripts() {
    let sandbox = Sandbox::new();
    spend_only(&sandbox);
    sandbox.append(
        &sandbox.transcript(SESSION_A),
        &[twenty_dollars("a1", SESSION_A, now() - 10)],
    );
    sandbox.scan();
    for (file, junk) in [
        ("scan.json", "{\"days\": [oops"),
        ("usage.json", "nope"),
        ("seen.bin", "xyz"),
    ] {
        sandbox.write(&sandbox.state(file), junk);
    }
    assert_eq!(sandbox.render(&idle()), "week $0.00");
    sandbox.scan();
    assert_eq!(sandbox.render(&idle()), "burn $240/hr | week $20.00");
}

#[test]
fn a_model_with_no_price_shows_a_plus_until_the_table_catches_up() {
    let sandbox = Sandbox::new();
    spend_only(&sandbox);
    let at = now() - 10;
    sandbox.append(
        &sandbox.transcript(SESSION_A),
        &[
            twenty_dollars("a1", SESSION_A, at),
            simple("a2", SESSION_A, "claude-future-9", at, 1_000_000, 0),
        ],
    );
    sandbox.scan();
    // Its tokens are on record but can't be priced, so the figures are a floor.
    assert_eq!(sandbox.render(&idle()), "burn $240+/hr | week $20.00+");

    // A newer price table arrives that knows the model: $4 per million in.
    let mut table: Value = serde_json::from_str(include_str!("../prices.json")).unwrap();
    table["updated"] = json!("2099-01-01");
    table["models"]["claude-future-9"] = table["models"]["claude-opus-5-5"].clone();
    sandbox.write(&sandbox.state("prices.json"), &table.to_string());
    // The next scan prices the same tokens again. It doesn't need the
    // transcript for that, which is just as well, because it's gone.
    fs::remove_file(sandbox.transcript(SESSION_A)).unwrap();
    sandbox.scan();
    assert_eq!(sandbox.render(&idle()), "burn $288/hr | week $24.00");

    // A table that fails its checks is ignored in favour of the built-in one.
    table["models"]["claude-future-9"]["input"] = json!(-4);
    sandbox.write(&sandbox.state("prices.json"), &table.to_string());
    sandbox.scan();
    assert_eq!(sandbox.render(&idle()), "burn $240+/hr | week $20.00+");
    // So is one older than what's built in.
    table["models"]["claude-future-9"]["input"] = json!(4);
    table["updated"] = json!("2001-01-01");
    sandbox.write(&sandbox.state("prices.json"), &table.to_string());
    sandbox.scan();
    assert_eq!(sandbox.render(&idle()), "burn $240+/hr | week $20.00+");
}

#[test]
fn the_price_table_is_fetched_once_and_checked_before_use() {
    let sandbox = Sandbox::new();
    let mut table: Value = serde_json::from_str(include_str!("../prices.json")).unwrap();
    table["updated"] = json!("2099-01-01");
    sandbox.stub_prices(&table.to_string());
    for _ in 0..4 {
        sandbox.render(&idle());
    }
    wait_for("the table to be saved", || {
        sandbox.state("prices.json").exists()
    });
    sandbox.render(&idle());
    assert_eq!(sandbox.price_fetches(), 1);

    // A published table that fails its checks is fetched but never kept.
    let other = Sandbox::new();
    other.stub_prices(r#"{"updated": "2099-01-01", "models": {"claude-x": {"input": "free"}}}"#);
    other.render(&idle());
    wait_for("the fetch", || other.price_fetches() == 1);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!other.state("prices.json").exists());
}

#[test]
fn the_network_is_only_used_for_what_is_switched_on() {
    // Out of the box: the price table is looked for, and nothing else.
    let sandbox = Sandbox::new();
    for _ in 0..3 {
        sandbox.render(&idle());
    }
    wait_for("the price table to be asked for", || {
        sandbox.price_fetches() == 1
    });
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(sandbox.network_calls(), 1);
    assert!(!sandbox.state("rates.attempt").exists());

    // With price updates off there are no requests at all.
    let quiet = Sandbox::new();
    quiet.ok(&["set", "price-updates", "off"]);
    for _ in 0..3 {
        quiet.render(&idle());
    }
    wait_for("the transcript scan", || quiet.state("usage.json").exists());
    assert_eq!(quiet.network_calls(), 0);

    // With no panel that needs prices, nothing happens in the background:
    // no requests and no transcript scan either.
    let bare = Sandbox::new();
    bare.write(
        &bare.config_file(),
        r#"{"panels": ["dir", "context", "5h", "7d", "cost"]}"#,
    );
    for _ in 0..3 {
        bare.render(&idle());
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(bare.network_calls(), 0);
    assert!(!bare.state("usage.json").exists() && !bare.state("scan.attempt").exists());
}

#[test]
fn converts_with_a_cached_rate() {
    let sandbox = Sandbox::new();
    sandbox.write(
        &sandbox.config_file(),
        r#"{"currency": "AUD", "panels": ["burn", "cost"], "price_updates": false}"#,
    );
    sandbox.write(
        &sandbox.state("rates.json"),
        r#"{"rates": {"USD": 1, "AUD": 1.5, "JPY": 150}}"#,
    );
    sandbox.append(
        &sandbox.transcript(SESSION_A),
        &[twenty_dollars("a1", SESSION_A, now() - 10)],
    );
    sandbox.scan();
    assert_eq!(
        sandbox.render(&payload(SESSION_A, 1.42, 10.0)),
        "burn A$360/hr | A$2.13"
    );
    sandbox.write(
        &sandbox.config_file(),
        r#"{"currency": "JPY", "panels": ["cost"]}"#,
    );
    assert_eq!(sandbox.render(&payload(SESSION_A, 1.42, 10.0)), "¥213");
    // A fresh cache means no reason to fetch.
    assert_eq!(sandbox.network_calls(), 0);
}
