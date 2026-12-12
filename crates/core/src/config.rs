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
    pub remote: RemoteConfig,
    pub audio: AudioConfig,
    pub links: LinksConfig,
}

/// Links (web pages) received from other devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinksConfig {
    /// Open links from the user's own devices immediately in the browser.
    pub auto_open_own: bool,
}

impl Default for LinksConfig {
    fn default() -> Self {
        Self {
            auto_open_own: true,
        }
    }
}

/// Remote desktop settings of *this* device. Who may view or control it is
/// a per-device permission (`SCREEN`, `REMOTE`), not configured here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteConfig {
    /// Ask the local user before every incoming session, even from a device
    /// that holds the permission.
    pub ask: bool,
    /// Seconds an unanswered request waits before it is declined.
    pub ask_timeout_secs: u64,
    /// Upper bounds for sessions hosted here (a viewer may ask for less).
    pub max_fps: u32,
    pub bitrate_kbps: u32,
    /// Seconds between forced key frames.
    pub keyframe_secs: u32,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            ask: true,
            ask_timeout_secs: 60,
            max_fps: 60,
            bitrate_kbps: 20_000,
            keyframe_secs: 10,
        }
    }
}

impl RemoteConfig {
    pub fn sanitized(mut self) -> Self {
        self.ask_timeout_secs = self.ask_timeout_secs.clamp(5, 600);
        self.max_fps = self.max_fps.clamp(1, 120);
        self.bitrate_kbps = self.bitrate_kbps.clamp(100, 100_000);
        self.keyframe_secs = self.keyframe_secs.clamp(1, 120);
        self
    }
}

/// Sound from other devices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Devices whose sound plays on this computer (resumed at start).
    pub listen: Vec<String>,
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
    /// Largest image copied between devices.
    pub clipboard_image_max_bytes: usize,
    /// Largest set of copied files sent ahead to the other devices.
    pub clipboard_files_max_bytes: u64,
    /// Pointer speed on other devices, as a multiple of the local motion.
    pub pointer_speed: f32,
    /// Scroll amount on other devices, as a multiple of the local wheel.
    pub scroll_speed: f32,
    /// Reverse the scroll direction on other devices ("natural" scrolling).
    pub invert_scroll: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KvmNeighbor {
    pub device_id: String,
    /// `left`, `right`, `top` or `bottom`.
    pub edge: String,
    /// Stretch of that edge leading to the device, as fractions 0..1 of the
    /// desktop's extent along it. Defaults to the whole edge.
    #[serde(default)]
    pub start: f32,
    #[serde(default = "one")]
    pub end: f32,
}

fn one() -> f32 {
    1.0
}

impl Default for KvmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            neighbors: Vec::new(),
            clipboard: true,
            clipboard_max_bytes: 1024 * 1024,
            clipboard_image_max_bytes: 12 * 1024 * 1024,
            clipboard_files_max_bytes: 2 * 1024 * 1024 * 1024,
            pointer_speed: 1.0,
            scroll_speed: 1.0,
            invert_scroll: false,
        }
    }
}

impl KvmConfig {
    pub fn sanitized(mut self) -> Self {
        self.clipboard_max_bytes = self.clipboard_max_bytes.clamp(1024, 16 * 1024 * 1024);
        self.clipboard_image_max_bytes = self
            .clipboard_image_max_bytes
            .clamp(64 * 1024, 15 * 1024 * 1024);
        let finite =
            |v: f32, d: f32, lo: f32, hi: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
        self.pointer_speed = finite(self.pointer_speed, 1.0, 0.1, 10.0);
        self.scroll_speed = finite(self.scroll_speed, 1.0, 0.1, 10.0);
        for n in &mut self.neighbors {
            n.edge = n.edge.trim().to_ascii_lowercase();
            let (a, b) = (finite(n.start, 0.0, 0.0, 1.0), finite(n.end, 1.0, 0.0, 1.0));
            (n.start, n.end) = if a <= b { (a, b) } else { (b, a) };
            if n.end - n.start < 0.05 {
                (n.start, n.end) = (0.0, 1.0);
            }
        }
        // One place per device; devices on one edge must not overlap
        // (last entry wins).
        let mut seen: Vec<KvmNeighbor> = Vec::new();
        for n in self.neighbors.into_iter().rev() {
            if !seen.iter().any(|s| {
                s.device_id == n.device_id
                    || (s.edge == n.edge && n.start < s.end - 0.001 && s.start < n.end - 0.001)
            }) {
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
            remote: RemoteConfig::default(),
            audio: AudioConfig::default(),
            links: LinksConfig::default(),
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
        cfg.remote = cfg.remote.sanitized();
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
