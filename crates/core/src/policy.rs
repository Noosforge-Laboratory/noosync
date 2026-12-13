//! Organisation policy: limits an administrator sets for every user of a
//! computer, stored where users cannot write.
//!
//! * Linux: `/etc/noosync/policy.toml`
//! * Windows: `%ProgramData%\Noosync\policy.toml`
//! * With `NOOSYNC_HOME` (tests, isolated agents): `<home>/policy.toml`
//!
//! The policy only ever *removes* freedom: it can deny capabilities, restrict
//! which devices may pair, force approval of incoming files and tighten
//! transfer limits. Nothing in it can grant a permission. The agent applies
//! it on top of `config.toml` and the trust store each time they are read, so
//! a user changing their own settings cannot get around it; the stored user
//! settings are kept and come back if the policy is lifted.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Config, CoreError};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    /// Shown to the user next to locked settings, e.g. "IT department".
    pub organization: String,
    /// Capabilities no device may hold on this computer, by name
    /// (`INPUT`, `CLIPBOARD`, `TRANSFER`, `FILESYSTEM`, `SCREEN`, `REMOTE`,
    /// `AUDIO`). They are refused even if the user granted them.
    pub deny_capabilities: Vec<String>,
    /// If not empty, only these device IDs may pair or connect.
    pub allowed_devices: Vec<String>,
    /// Every incoming transfer is confirmed by the user: no auto-accept.
    pub require_transfer_approval: bool,
    /// The "my device: allow everything, never ask" mark is unavailable.
    pub forbid_own_device: bool,
    /// Remote sessions hosted here always ask the local user.
    pub require_remote_approval: bool,
    /// This computer may not drive other devices (software KVM off).
    pub disable_kvm: bool,
    /// Links from other devices are never opened automatically.
    pub disable_link_auto_open: bool,
    /// LAN discovery (mDNS) off; devices are added by address only.
    pub disable_discovery: bool,
    /// Upper bound for a single incoming file, bytes; `0` = no policy limit.
    pub max_file_size: u64,
    /// Upper bound for a whole incoming transfer, bytes; `0` = no limit.
    pub max_transfer_size: u64,
    /// Extensions always refused, added to the user's own list.
    pub blocked_extensions: Vec<String>,
    /// Received files always go here (the user cannot change it).
    pub download_dir: Option<PathBuf>,
}

/// A policy file that was found, with where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedPolicy {
    pub path: PathBuf,
    pub policy: Policy,
}

impl Policy {
    /// The default system-wide location for this platform.
    pub fn system_path() -> PathBuf {
        #[cfg(windows)]
        {
            let base = std::env::var_os("ProgramData")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
            base.join("Noosync").join("policy.toml")
        }
        #[cfg(not(windows))]
        {
            PathBuf::from("/etc/noosync/policy.toml")
        }
    }

    /// Read a policy file. A missing file means no policy. A file that
    /// exists but cannot be read or parsed is an error: the agent must not
    /// silently run unrestricted when an administrator meant to restrict it.
    pub fn load(path: &Path) -> Result<Option<LoadedPolicy>, CoreError> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(CoreError::io(path, e)),
        };
        let mut policy: Policy = toml::from_str(&text).map_err(|e| CoreError::Config {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        policy.normalize();
        Ok(Some(LoadedPolicy {
            path: path.to_path_buf(),
            policy,
        }))
    }

    fn normalize(&mut self) {
        let norm = |v: &mut Vec<String>, f: fn(&str) -> String| {
            *v = v
                .iter()
                .map(|s| f(s.trim()))
                .filter(|s| !s.is_empty())
                .collect();
            v.sort();
            v.dedup();
        };
        norm(&mut self.deny_capabilities, |s| s.to_ascii_uppercase());
        norm(&mut self.allowed_devices, |s| s.to_ascii_uppercase());
        norm(&mut self.blocked_extensions, |s| {
            s.trim_start_matches('.').to_ascii_lowercase()
        });
    }

    /// Whether `name` (e.g. `"REMOTE"`) is denied.
    pub fn denies(&self, capability_name: &str) -> bool {
        self.deny_capabilities
            .iter()
            .any(|c| c.eq_ignore_ascii_case(capability_name))
    }

    /// Whether a device may pair or connect at all.
    pub fn device_allowed(&self, device_id: &str) -> bool {
        self.allowed_devices.is_empty()
            || self
                .allowed_devices
                .iter()
                .any(|d| d.eq_ignore_ascii_case(device_id))
    }

    /// The configuration the agent actually uses: the user's settings with
    /// the policy's limits applied.
    pub fn apply(&self, mut cfg: Config) -> Config {
        if self.disable_kvm {
            cfg.kvm.enabled = false;
        }
        if self.denies("CLIPBOARD") {
            cfg.kvm.clipboard = false;
        }
        if self.disable_link_auto_open {
            cfg.links.auto_open_own = false;
        }
        if self.disable_discovery {
            cfg.discovery_enabled = false;
        }
        if self.require_remote_approval {
            cfg.remote.ask = true;
        }
        let tighter = |user: u64, policy: u64| match (user, policy) {
            (_, 0) => user,
            (0, p) => p,
            (u, p) => u.min(p),
        };
        cfg.transfer.max_file_size = tighter(cfg.transfer.max_file_size, self.max_file_size);
        cfg.transfer.max_transfer_size =
            tighter(cfg.transfer.max_transfer_size, self.max_transfer_size);
        cfg.transfer
            .blocked_extensions
            .extend(self.blocked_extensions.iter().cloned());
        cfg.transfer = cfg.transfer.sanitized();
        if let Some(d) = &self.download_dir {
            cfg.download_dir = Some(d.clone());
        }
        cfg
    }

    /// One line per active rule, for status output and the app.
    pub fn summary(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.deny_capabilities.is_empty() {
            out.push(format!("denied: {}", self.deny_capabilities.join(", ")));
        }
        if !self.allowed_devices.is_empty() {
            out.push(format!(
                "only {} listed devices",
                self.allowed_devices.len()
            ));
        }
        for (on, text) in [
            (
                self.require_transfer_approval,
                "incoming files need approval",
            ),
            (self.forbid_own_device, "no \"my device\" mark"),
            (
                self.require_remote_approval,
                "remote sessions need approval",
            ),
            (self.disable_kvm, "keyboard/mouse sharing off"),
            (
                self.disable_link_auto_open,
                "links not opened automatically",
            ),
            (self.disable_discovery, "LAN discovery off"),
        ] {
            if on {
                out.push(text.to_owned());
            }
        }
        if self.max_file_size > 0 {
            out.push(format!(
                "max file {}",
                crate::util::format_bytes(self.max_file_size)
            ));
        }
        if self.max_transfer_size > 0 {
            out.push(format!(
                "max transfer {}",
                crate::util::format_bytes(self.max_transfer_size)
            ));
        }
        if !self.blocked_extensions.is_empty() {
            out.push(format!("blocked: {}", self.blocked_extensions.join(", ")));
        }
        if let Some(d) = &self.download_dir {
            out.push(format!("downloads go to {}", d.display()));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_is_no_policy_and_bad_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("policy.toml");
        assert_eq!(Policy::load(&p).unwrap(), None);
        std::fs::write(&p, "deny_capabilities = 3\n").unwrap();
        assert!(Policy::load(&p).is_err());
        // A misspelt rule must not be ignored silently.
        std::fs::write(&p, "disable_kvmm = true\n").unwrap();
        assert!(Policy::load(&p).is_err());
    }

    #[test]
    fn normalizes_names() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("policy.toml");
        std::fs::write(
            &p,
            "deny_capabilities = [\"remote\", \" Screen \", \"REMOTE\"]\n\
             blocked_extensions = [\".EXE\", \"bat\"]\n\
             allowed_devices = [\"abc\"]\n",
        )
        .unwrap();
        let pol = Policy::load(&p).unwrap().unwrap().policy;
        assert_eq!(pol.deny_capabilities, vec!["REMOTE", "SCREEN"]);
        assert_eq!(pol.blocked_extensions, vec!["bat", "exe"]);
        assert!(pol.denies("Remote"));
        assert!(!pol.denies("TRANSFER"));
        assert!(pol.device_allowed("ABC"));
        assert!(!pol.device_allowed("XYZ"));
        assert!(Policy::default().device_allowed("XYZ"));
    }

    #[test]
    fn apply_only_tightens() {
        let mut user = Config::default();
        user.kvm.enabled = true;
        user.transfer.max_file_size = 100;
        user.transfer.blocked_extensions = vec!["js".into()];
        user.remote.ask = false;
        let pol = Policy {
            disable_kvm: true,
            require_remote_approval: true,
            max_file_size: 1000,
            max_transfer_size: 5000,
            blocked_extensions: vec!["exe".into()],
            deny_capabilities: vec!["CLIPBOARD".into()],
            ..Policy::default()
        };
        let eff = pol.apply(user.clone());
        assert!(!eff.kvm.enabled);
        assert!(!eff.kvm.clipboard);
        assert!(eff.remote.ask);
        assert_eq!(eff.transfer.max_file_size, 100, "user limit was tighter");
        assert_eq!(eff.transfer.max_transfer_size, 5000);
        assert_eq!(eff.transfer.blocked_extensions, vec!["exe", "js"]);
        assert_eq!(Policy::default().apply(user.clone()), user);
    }
}
