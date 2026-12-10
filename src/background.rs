//! Work that must not hold up a render: fetching things, scanning transcripts.
//!
//! None of it runs on a thread or in a daemon. A render that notices
//! something is due starts a detached copy of this binary under a hidden
//! subcommand, and moves on. The copy does the work, writes its result to a
//! file, and exits. The next render reads the file.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::util;

/// Starts `track-usage <command> [args]` in its own session, so it outlives
/// this render even if Claude Code cancels it.
pub fn spawn(command: &str, args: &[&str]) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut child = Command::new(exe);
    child
        .arg(command)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches no memory.
    unsafe {
        child.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = child.spawn();
}

/// Starts a background refresh of `result` if it's older than `max_age` and
/// we haven't already tried within `retry_after`. Returns whether it did.
///
/// The attempt is stamped before the child starts. Renders arrive in bursts,
/// and without this each one would start its own copy until the first finished.
pub fn run_if_stale(
    command: &str,
    result: &Path,
    attempt: &Path,
    now: i64,
    max_age: i64,
    retry_after: i64,
) -> bool {
    let fresh = util::age(result, now).is_some_and(|age| age < max_age);
    let tried = util::age(attempt, now).is_some_and(|age| (0..retry_after).contains(&age));
    if fresh || tried {
        return false;
    }
    util::touch(attempt);
    spawn(command, &[]);
    true
}

/// Downloads a URL with curl. Only ever called from a background run.
pub fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let output = Command::new("curl")
        .args(["-fsSL", "--max-time", "8", url])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "curl isn't available".to_string())?;
    if !output.status.success() {
        return Err(format!("couldn't reach {}", host(url)));
    }
    Ok(output.stdout)
}

fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

#[cfg(test)]
mod tests {
    use super::host;

    #[test]
    fn hosts() {
        assert_eq!(
            host("https://open.er-api.com/v6/latest/USD"),
            "open.er-api.com"
        );
        assert_eq!(host("example.org"), "example.org");
    }
}
