//! Where things live on disk.
//!
//! Settings go in `~/.config/track-usage`, runtime data in
//! `~/.local/state/track-usage`. Both follow the XDG variables when set.

use std::env;
use std::path::{Path, PathBuf};

pub struct Paths {
    pub home: PathBuf,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub claude_dir: PathBuf,
    /// Empty for the default Claude directory, otherwise `-` and a short hash.
    scope: String,
}

fn absolute_env(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

impl Paths {
    pub fn detect() -> Paths {
        let home = absolute_env("HOME").unwrap_or_else(|| PathBuf::from("/"));
        let config_dir = absolute_env("XDG_CONFIG_HOME")
            .unwrap_or_else(|| home.join(".config"))
            .join("track-usage");
        let state_dir = absolute_env("XDG_STATE_HOME")
            .unwrap_or_else(|| home.join(".local").join("state"))
            .join("track-usage");
        let default_claude = home.join(".claude");
        let claude_dir =
            absolute_env("CLAUDE_CONFIG_DIR").unwrap_or_else(|| default_claude.clone());
        let scope = if claude_dir == default_claude {
            String::new()
        } else {
            format!("-{:08x}", fnv1a(claude_dir.as_os_str().as_encoded_bytes()))
        };
        Paths {
            home,
            config_dir,
            state_dir,
            claude_dir,
            scope,
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }
    pub fn ledger_file(&self) -> PathBuf {
        self.state_dir.join(self.scoped("ledger.json"))
    }
    pub fn ledger_lock(&self) -> PathBuf {
        self.state_dir.join(self.scoped("ledger.json") + ".lock")
    }
    pub fn rates_file(&self) -> PathBuf {
        self.state_dir.join("rates.json")
    }
    pub fn rates_attempt(&self) -> PathBuf {
        self.state_dir.join("rates.attempt")
    }
    pub fn rates_lock(&self) -> PathBuf {
        self.state_dir.join("rates.lock")
    }
    pub fn prices_file(&self) -> PathBuf {
        self.state_dir.join("prices.json")
    }
    pub fn prices_attempt(&self) -> PathBuf {
        self.state_dir.join("prices.attempt")
    }
    pub fn prices_lock(&self) -> PathBuf {
        self.state_dir.join("prices.lock")
    }
    /// What the scanner has learned from the transcripts, in full.
    pub fn scan_file(&self) -> PathBuf {
        self.state_dir.join(self.scoped("scan.json"))
    }
    /// The slice of it a render needs.
    pub fn usage_file(&self) -> PathBuf {
        self.state_dir.join(self.scoped("usage.json"))
    }
    /// Which requests have already been counted.
    pub fn seen_file(&self) -> PathBuf {
        self.state_dir.join(self.scoped("seen.bin"))
    }
    pub fn scan_attempt(&self) -> PathBuf {
        self.state_dir.join(self.scoped("scan.attempt"))
    }
    pub fn scan_lock(&self) -> PathBuf {
        self.state_dir.join(self.scoped("scan.lock"))
    }
    /// Where Claude Code keeps its transcripts. Older versions used
    /// `~/.config/claude`, so both are looked in unless a directory was
    /// chosen explicitly.
    pub fn transcript_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.claude_dir.join("projects")];
        if self.scope.is_empty() {
            roots.push(self.home.join(".config").join("claude").join("projects"));
        }
        roots
    }

    /// A state file name for this Claude config directory. Someone running
    /// two Claude accounts side by side (one per CLAUDE_CONFIG_DIR) has two
    /// sets of limits and two sets of transcripts, so each keeps its own.
    fn scoped(&self, name: &str) -> String {
        match name.rsplit_once('.') {
            Some((stem, extension)) => format!("{stem}{}.{extension}", self.scope),
            None => format!("{name}{}", self.scope),
        }
    }
    pub fn install_record(&self) -> PathBuf {
        self.state_dir.join("install.json")
    }
    pub fn settings_backup(&self) -> PathBuf {
        self.state_dir.join("settings.backup.json")
    }
    pub fn settings_file(&self) -> PathBuf {
        self.claude_dir.join("settings.json")
    }

    /// A path with the home directory written as `~`, for showing to people.
    pub fn pretty(&self, path: &Path) -> String {
        tilde(&path.to_string_lossy(), &self.home.to_string_lossy())
    }
}

/// Replaces a leading home directory with `~`. Only an exact match or a real
/// path prefix counts, so `/home/sam2` is left alone when home is `/home/sam`.
pub fn tilde(path: &str, home: &str) -> String {
    if home.is_empty() || home == "/" {
        return path.to_string();
    }
    if path == home {
        return "~".to_string();
    }
    match path.strip_prefix(home) {
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

fn fnv1a(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for b in bytes {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::tilde;

    #[test]
    fn tilde_only_replaces_a_real_prefix() {
        assert_eq!(tilde("/home/sam", "/home/sam"), "~");
        assert_eq!(tilde("/home/sam/code/app", "/home/sam"), "~/code/app");
        assert_eq!(tilde("/home/sam2/code", "/home/sam"), "/home/sam2/code");
        assert_eq!(tilde("/srv/app", "/home/sam"), "/srv/app");
        assert_eq!(tilde("/srv/app", "/"), "/srv/app");
    }
}
