//! Agent configuration stored as TOML.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{CoreError, Paths};

/// Default UDP port for the QUIC endpoint.
pub const DEFAULT_PORT: u16 = 47820;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Human-friendly name advertised to other devices.
    pub device_name: String,
    /// UDP port for QUIC. `0` picks an ephemeral port.
    pub listen_port: u16,
    /// Advertise and browse via mDNS.
    pub discovery_enabled: bool,
    /// Where received files are stored. `None` uses the platform default.
    pub download_dir: Option<PathBuf>,
    pub transfer: TransferConfig,
    pub kvm: KvmConfig,
}

/// Input sharing (software KVM) settings of *this* device as the
/// controlling side. Whether another device may control this one is a
/// per-device permission (`INPUT`), not configured here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KvmConfig {
    /// Watch screen edges and hand input to neighbours.
    pub enabled: bool,
    /// Which paired device sits beyond which edge of this desktop.
    pub neighbors: Vec<KvmNeighbor>,
    /// Sync clipboard text with devices that have the `CLIPBOARD` permission.
    pub clipboard: bool,
    /// Largest clipboard text sent or accepted, in bytes.
    pub clipboard_max_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvmNeighbor {
    pub device_id: String,
    /// `left`, `right`, `top` or `bottom`.
    pub edge: String,
}

impl Default for KvmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            neighbors: Vec::new(),
            clipboard: true,
            clipboard_max_bytes: 1024 * 1024,
        }
    }
}

impl KvmConfig {
    pub fn sanitized(mut self) -> Self {
        self.clipboard_max_bytes = self.clipboard_max_bytes.clamp(1024, 16 * 1024 * 1024);
        for n in &mut self.neighbors {
            n.edge = n.edge.trim().to_ascii_lowercase();
        }
        // One device per edge, one edge per device (last entry wins).
        let mut seen: Vec<KvmNeighbor> = Vec::new();
        for n in self.neighbors.into_iter().rev() {
            if !seen
                .iter()
                .any(|s| s.edge == n.edge || s.device_id == n.device_id)
            {
                seen.push(n);
            }
        }
        seen.reverse();
        self.neighbors = seen;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransferConfig {
    /// Bytes read/written per I/O operation.
    pub chunk_size: usize,
    /// Outgoing bandwidth cap in bytes per second; `0` = unlimited.
    pub max_bytes_per_sec: u64,
    /// Files sent concurrently within one transfer.
    pub parallel_files: usize,
    /// Outgoing transfers that run at the same time; the rest wait as
    /// `queued`. Read at agent start.
    pub max_active_transfers: usize,
    /// Automatic reconnect attempts after a network failure.
    pub max_retries: u32,
    /// Seconds to wait for the receiving user to accept an offer.
    pub consent_timeout_secs: u64,
    /// Incoming: largest single file accepted, in bytes; `0` = no limit.
    pub max_file_size: u64,
    /// Incoming: largest whole transfer accepted, in bytes; `0` = no limit.
    pub max_transfer_size: u64,
    /// Incoming: file extensions that are refused (case-insensitive,
    /// without the dot), e.g. `["exe", "bat"]`. Empty = allow all.
    pub blocked_extensions: Vec<String>,
}

impl Default for TransferConfig {
    fn default() -> Self {
        Self {
            chunk_size: 256 * 1024,
            max_bytes_per_sec: 0,
            parallel_files: 4,
            max_active_transfers: 3,
            max_retries: 8,
            consent_timeout_secs: 300,
            max_file_size: 0,
            max_transfer_size: 0,
            blocked_extensions: Vec::new(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device_name: crate::util::hostname(),
            listen_port: DEFAULT_PORT,
            discovery_enabled: true,
            download_dir: None,
            transfer: TransferConfig::default(),
            kvm: KvmConfig::default(),
        }
    }
}

impl TransferConfig {
    /// Clamp values to safe ranges.
    pub fn sanitized(mut self) -> Self {
        self.chunk_size = self.chunk_size.clamp(16 * 1024, 8 * 1024 * 1024);
        self.parallel_files = self.parallel_files.clamp(1, 16);
        self.max_active_transfers = self.max_active_transfers.clamp(1, 16);
        self.max_retries = self.max_retries.min(100);
        self.consent_timeout_secs = self.consent_timeout_secs.clamp(5, 3600);
        self.blocked_extensions = self
            .blocked_extensions
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        self.blocked_extensions.sort();
        self.blocked_extensions.dedup();
        self
    }
}

impl Config {
    /// Load `config.toml`, creating it with defaults when missing.
    pub fn load_or_create(paths: &Paths) -> Result<Self, CoreError> {
        let path = paths.config_file();
        if path.exists() {
            Self::load(&path)
        } else {
            let cfg = Self::default();
            cfg.save(&path)?;
            Ok(cfg)
        }
    }

    pub fn load(path: &Path) -> Result<Self, CoreError> {
        let text = std::fs::read_to_string(path).map_err(|e| CoreError::io(path, e))?;
        let mut cfg: Self = toml::from_str(&text).map_err(|e| CoreError::Config {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        cfg.transfer = cfg.transfer.sanitized();
        cfg.kvm = cfg.kvm.sanitized();
        if cfg.device_name.trim().is_empty() {
            cfg.device_name = crate::util::hostname();
        }
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<(), CoreError> {
        let text = toml::to_string_pretty(self).map_err(|e| CoreError::Config {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        if let Some(parent) = path.parent() {
            crate::util::create_private_dir(parent)?;
        }
        crate::util::write_private_file(path, text.as_bytes())
    }

    /// Effective download directory.
    pub fn download_dir(&self, paths: &Paths) -> PathBuf {
        self.download_dir
            .clone()
            .unwrap_or_else(|| paths.default_download_dir.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_then_reload() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path().to_path_buf());
        let mut cfg = Config::load_or_create(&paths).unwrap();
        cfg.device_name = "alpha".into();
        cfg.transfer.chunk_size = 1; // will be clamped on load
        cfg.save(&paths.config_file()).unwrap();
        let again = Config::load_or_create(&paths).unwrap();
        assert_eq!(again.device_name, "alpha");
        assert_eq!(again.transfer.chunk_size, 16 * 1024);
    }

    #[test]
    fn partial_file_uses_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.toml");
        std::fs::write(&p, "listen_port = 9\n").unwrap();
        let cfg = Config::load(&p).unwrap();
        assert_eq!(cfg.listen_port, 9);
        assert_eq!(cfg.transfer, TransferConfig::default());
    }

    #[test]
    fn invalid_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.toml");
        std::fs::write(&p, "listen_port = \"nope\"\n").unwrap();
        assert!(matches!(Config::load(&p), Err(CoreError::Config { .. })));
    }
}
