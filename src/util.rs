//! Small filesystem helpers shared across the crate.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// Seconds since the file was last modified, or `None` if it isn't there.
pub fn age(path: &Path, now: i64) -> Option<i64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let secs = modified.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    Some(now - secs)
}

/// Writes through a temp file and a rename, so a reader never sees half a
/// file and a render that gets cancelled mid-write leaves the old one intact.
pub fn write_atomic(path: &Path, contents: &[u8], mode: u32) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        file.write_all(contents)?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Updates a stamp file's modification time, creating it if needed.
pub fn touch(path: &Path) {
    let _ = write_atomic(path, b"", 0o600);
}

/// Takes an exclusive lock without waiting. The lock lasts as long as the
/// returned file is alive. A render must never block, so callers treat a busy
/// lock as "skip the write this time".
pub fn try_lock(path: &Path) -> Option<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).ok()?;
    }
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Removes temp files left behind by renders that were killed mid-write.
pub fn sweep_stale_tmp(dir: &Path, now: i64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_tmp = path.extension().is_some_and(|e| e == "tmp");
        if is_tmp && age(&path, now).is_some_and(|a| a > 600) {
            let _ = fs::remove_file(&path);
        }
    }
}
