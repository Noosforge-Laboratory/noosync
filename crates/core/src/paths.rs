//! Platform-specific filesystem locations.
//!
//! When the `NOOSYNC_HOME` environment variable is set, *all* state (config,
//! data and the IPC socket) lives below that directory. This makes it possible
//! to run several isolated agents on one machine for testing.

use std::path::{Path, PathBuf};

use crate::CoreError;

/// Environment variable that overrides every Noosync directory.
pub const HOME_ENV: &str = "NOOSYNC_HOME";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Configuration (`config.toml`) and identity material.
    pub config_dir: PathBuf,
    /// Database and other persistent data.
    pub data_dir: PathBuf,
    /// Location of the local IPC endpoint and its token.
    pub runtime_dir: PathBuf,
    /// Default destination for received files.
    pub default_download_dir: PathBuf,
    /// Organisation policy (read-only for users), see [`crate::Policy`].
    pub policy_file: PathBuf,
}

impl Paths {
    /// Resolve paths from `NOOSYNC_HOME` or the platform conventions.
    pub fn resolve() -> Result<Self, CoreError> {
        if let Some(home) = std::env::var_os(HOME_ENV).filter(|v| !v.is_empty()) {
            return Ok(Self::under(PathBuf::from(home)));
        }
        let dirs = directories::ProjectDirs::from("dev", "Noosync", "noosync")
            .ok_or(CoreError::NoHomeDir)?;
        let user = directories::UserDirs::new().ok_or(CoreError::NoHomeDir)?;
        let download_base = user
            .download_dir()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| user.home_dir().join("Downloads"));
        let runtime_dir = dirs
            .runtime_dir()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dirs.data_local_dir().join("run"));
        Ok(Self {
            config_dir: dirs.config_dir().to_path_buf(),
            data_dir: dirs.data_local_dir().to_path_buf(),
            runtime_dir,
            default_download_dir: download_base.join("Noosync"),
            policy_file: crate::Policy::system_path(),
        })
    }

    /// All directories rooted below a single directory.
    pub fn under(root: PathBuf) -> Self {
        Self {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            runtime_dir: root.join("run"),
            default_download_dir: root.join("downloads"),
            policy_file: root.join("policy.toml"),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn identity_dir(&self) -> PathBuf {
        self.config_dir.join("identity")
    }

    /// Rotated log files of the agent.
    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    pub fn database_file(&self) -> PathBuf {
        self.data_dir.join("noosync.sqlite3")
    }

    /// Unix socket path (Unix) used by the local IPC server.
    pub fn ipc_socket(&self) -> PathBuf {
        self.runtime_dir.join("agent.sock")
    }

    /// File holding the local IPC authentication token.
    pub fn ipc_token_file(&self) -> PathBuf {
        self.runtime_dir.join("agent.token")
    }

    /// Windows named-pipe name, unique per runtime directory.
    pub fn ipc_pipe_name(&self) -> String {
        let hash = blake3_short(self.runtime_dir.to_string_lossy().as_bytes());
        format!(r"\\.\pipe\noosync-agent-{hash}")
    }

    /// Create every directory with owner-only permissions where supported.
    pub fn ensure(&self) -> Result<(), CoreError> {
        for dir in [&self.config_dir, &self.data_dir, &self.runtime_dir] {
            crate::util::create_private_dir(dir)?;
        }
        Ok(())
    }
}

fn blake3_short(data: &[u8]) -> String {
    // A tiny non-cryptographic name derivation (FNV-1a) is enough here: the
    // pipe name only needs to be stable and distinct per runtime directory.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in data {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn under_root_is_self_contained() {
        let p = Paths::under(PathBuf::from("/tmp/x"));
        assert!(p.config_file().starts_with("/tmp/x"));
        assert!(p.database_file().starts_with("/tmp/x"));
        assert!(p.ipc_socket().starts_with("/tmp/x"));
        assert!(p.ipc_pipe_name().starts_with(r"\\.\pipe\noosync-agent-"));
    }
}
