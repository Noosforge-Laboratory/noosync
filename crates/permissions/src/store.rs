use std::sync::Arc;

use noosync_core::util::now_unix;
use noosync_core::{Db, Policy};
use noosync_identity::DeviceId;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Capability, CapabilitySet, PermissionError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedDevice {
    pub id: DeviceId,
    /// What the user sees: their alias for the device if they set one,
    /// otherwise the name the device reports.
    pub name: String,
    /// The name the device itself reports.
    pub reported_name: String,
    /// The user's local name for this device, if set.
    pub alias: Option<String>,
    pub capabilities: CapabilitySet,
    /// Accept incoming transfers without prompting.
    pub auto_accept: bool,
    pub paired_at: i64,
    pub last_seen: Option<i64>,
    pub last_addr: Option<String>,
}

/// Why an authorization check failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Denied {
    #[error("device is not paired")]
    NotPaired,
    #[error("device lacks the {0} capability")]
    MissingCapability(Capability),
    #[error("this computer's policy does not allow that device")]
    DeviceNotAllowed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub ts: i64,
    pub device: Option<String>,
    pub event: String,
    pub detail: String,
}

/// Persistent registry of trusted devices plus a security audit log.
#[derive(Debug, Clone)]
pub struct TrustStore {
    db: Db,
    /// Organisation limits applied to everything read from the store.
    policy: Arc<Policy>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS trusted_devices (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    capabilities INTEGER NOT NULL,
    auto_accept INTEGER NOT NULL DEFAULT 0,
    paired_at INTEGER NOT NULL,
    last_seen INTEGER,
    last_addr TEXT
);
CREATE TABLE IF NOT EXISTS device_aliases (
    id TEXT PRIMARY KEY NOT NULL,
    alias TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS own_devices (
    id TEXT PRIMARY KEY NOT NULL
);
CREATE TABLE IF NOT EXISTS peer_addresses (
    id TEXT NOT NULL,
    addr TEXT NOT NULL,
    PRIMARY KEY (id, addr)
);
CREATE TABLE IF NOT EXISTS audit_log (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    device TEXT,
    event TEXT NOT NULL,
    detail TEXT NOT NULL
);
";

type Row = (
    String,
    String,
    u32,
    bool,
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
);

impl TrustStore {
    pub fn new(db: Db) -> Result<Self, PermissionError> {
        db.lock().execute_batch(SCHEMA)?;
        Ok(Self {
            db,
            policy: Arc::default(),
        })
    }

    /// The same store with an organisation policy applied: denied
    /// capabilities disappear from every device, auto-accept and the
    /// own-device mark are off when the policy says so, and devices outside
    /// the allowed list are refused. The stored values are not changed.
    pub fn with_policy(mut self, policy: Policy) -> Self {
        self.policy = Arc::new(policy);
        self
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Capabilities the policy leaves available.
    pub fn permitted_capabilities(&self) -> CapabilitySet {
        Capability::ALL
            .into_iter()
            .filter(|c| !self.policy.denies(c.name()))
            .collect()
    }

    fn effective(&self, mut d: TrustedDevice) -> TrustedDevice {
        let allowed = self.permitted_capabilities();
        d.capabilities = d
            .capabilities
            .iter()
            .filter(|c| allowed.contains(*c))
            .collect();
        if self.policy.require_transfer_approval {
            d.auto_accept = false;
        }
        d
    }

    fn check_device(&self, id: DeviceId) -> Result<(), PermissionError> {
        if self.policy.device_allowed(&id.to_string()) {
            Ok(())
        } else {
            Err(PermissionError::Policy(format!(
                "device {id} is not on this computer's allowed list"
            )))
        }
    }

    fn from_row(r: Row) -> Result<TrustedDevice, PermissionError> {
        let id =
            r.0.parse::<DeviceId>()
                .map_err(|_| PermissionError::BadDeviceId(r.0.clone()))?;
        Ok(TrustedDevice {
            id,
            name: r.7.clone().unwrap_or_else(|| r.1.clone()),
            reported_name: r.1,
            alias: r.7,
            capabilities: CapabilitySet::from_bits(r.2),
            auto_accept: r.3,
            paired_at: r.4,
            last_seen: r.5,
            last_addr: r.6,
        })
    }

    /// Record a completed pairing. Re-pairing keeps existing capabilities.
    pub fn add_paired(
        &self,
        id: DeviceId,
        name: &str,
        capabilities: CapabilitySet,
    ) -> Result<(), PermissionError> {
        self.check_device(id)?;
        let conn = self.db.lock();
        conn.execute(
            "INSERT INTO trusted_devices (id, name, capabilities, paired_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name",
            params![id.to_string(), name, capabilities.bits(), now_unix()],
        )?;
        drop(conn);
        self.audit(Some(id), "paired", name)?;
        Ok(())
    }

    pub fn get(&self, id: DeviceId) -> Result<Option<TrustedDevice>, PermissionError> {
        let row: Option<Row> = self
            .db
            .lock()
            .query_row(
                "SELECT t.id, t.name, t.capabilities, t.auto_accept, t.paired_at, t.last_seen,
                        t.last_addr, a.alias
                 FROM trusted_devices t LEFT JOIN device_aliases a ON a.id = t.id
                 WHERE t.id = ?1",
                params![id.to_string()],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .optional()?;
        Ok(row
            .map(Self::from_row)
            .transpose()?
            .map(|d| self.effective(d)))
    }

    /// Paired, and allowed by the policy.
    pub fn is_trusted(&self, id: DeviceId) -> Result<bool, PermissionError> {
        Ok(self.policy.device_allowed(&id.to_string()) && self.get(id)?.is_some())
    }

    pub fn list(&self) -> Result<Vec<TrustedDevice>, PermissionError> {
        let conn = self.db.lock();
        let mut stmt = conn.prepare(
            "SELECT t.id, t.name, t.capabilities, t.auto_accept, t.paired_at, t.last_seen,
                    t.last_addr, a.alias
             FROM trusted_devices t LEFT JOIN device_aliases a ON a.id = t.id
             ORDER BY COALESCE(a.alias, t.name)",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?
            .collect::<Result<Vec<Row>, _>>()?;
        drop(stmt);
        drop(conn);
        rows.into_iter()
            .map(|r| Self::from_row(r).map(|d| self.effective(d)))
            .collect()
    }

    /// Remove trust entirely. Returns whether the device was trusted.
    pub fn revoke(&self, id: DeviceId) -> Result<bool, PermissionError> {
        let n = {
            let db = self.db.lock();
            db.execute(
                "DELETE FROM peer_addresses WHERE id = ?1",
                params![id.to_string()],
            )?;
            db.execute(
                "DELETE FROM own_devices WHERE id = ?1",
                params![id.to_string()],
            )?;
            db.execute(
                "DELETE FROM device_aliases WHERE id = ?1",
                params![id.to_string()],
            )?;
            db.execute(
                "DELETE FROM trusted_devices WHERE id = ?1",
                params![id.to_string()],
            )?
        };
        if n > 0 {
            self.audit(Some(id), "revoked", "")?;
        }
        Ok(n > 0)
    }

    pub fn set_capabilities(
        &self,
        id: DeviceId,
        caps: CapabilitySet,
    ) -> Result<bool, PermissionError> {
        let n = self.db.lock().execute(
            "UPDATE trusted_devices SET capabilities = ?2 WHERE id = ?1",
            params![id.to_string(), caps.bits()],
        )?;
        if n > 0 {
            let names: Vec<_> = caps.iter().map(Capability::name).collect();
            self.audit(Some(id), "capabilities_changed", &names.join(","))?;
        }
        Ok(n > 0)
    }

    pub fn set_auto_accept(&self, id: DeviceId, auto: bool) -> Result<bool, PermissionError> {
        if auto && self.policy.require_transfer_approval {
            return Err(PermissionError::Policy(
                "this computer's policy requires approving every incoming transfer".into(),
            ));
        }
        let n = self.db.lock().execute(
            "UPDATE trusted_devices SET auto_accept = ?2 WHERE id = ?1",
            params![id.to_string(), auto],
        )?;
        Ok(n > 0)
    }

    /// Remember when and where a trusted device was last reachable.
    pub fn touch(&self, id: DeviceId, addr: Option<&str>) -> Result<(), PermissionError> {
        self.db.lock().execute(
            "UPDATE trusted_devices SET last_seen = ?2, last_addr = COALESCE(?3, last_addr)
             WHERE id = ?1",
            params![id.to_string(), now_unix(), addr],
        )?;
        Ok(())
    }

    /// Capabilities an "own device" gets: everything that is implemented.
    pub const OWN_DEVICE_CAPS: [Capability; 7] = [
        Capability::Input,
        Capability::Clipboard,
        Capability::Transfer,
        Capability::Filesystem,
        Capability::Screen,
        Capability::Remote,
        Capability::Audio,
    ];

    /// Whether the user marked this paired device as their own (no prompts).
    pub fn is_own(&self, id: DeviceId) -> Result<bool, PermissionError> {
        if self.policy.forbid_own_device {
            return Ok(false);
        }
        Ok(self
            .db
            .lock()
            .query_row(
                "SELECT 1 FROM own_devices WHERE id = ?1",
                params![id.to_string()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Mark or unmark a paired device as the user's own. Marking grants
    /// every implemented capability and auto-accepts its transfers; only an
    /// explicit user action may call this. Unmarking keeps the capabilities
    /// (the user can lower them) but prompts come back.
    pub fn set_own(&self, id: DeviceId, own: bool) -> Result<bool, PermissionError> {
        if self.get(id)?.is_none() {
            return Ok(false);
        }
        if own && self.policy.forbid_own_device {
            return Err(PermissionError::Policy(
                "this computer's policy does not allow marking devices as your own".into(),
            ));
        }
        if own {
            let caps: CapabilitySet = Self::OWN_DEVICE_CAPS.into_iter().collect();
            self.set_capabilities(id, caps)?;
            if !self.policy.require_transfer_approval {
                self.set_auto_accept(id, true)?;
            }
            self.db.lock().execute(
                "INSERT OR IGNORE INTO own_devices (id) VALUES (?1)",
                params![id.to_string()],
            )?;
        } else {
            self.db.lock().execute(
                "DELETE FROM own_devices WHERE id = ?1",
                params![id.to_string()],
            )?;
        }
        self.audit(Some(id), "own_device", &own.to_string())?;
        Ok(true)
    }

    /// Give a paired device a local name (`None` or blank: use the name it
    /// reports). Returns whether the device is paired.
    pub fn set_alias(&self, id: DeviceId, alias: Option<&str>) -> Result<bool, PermissionError> {
        if self.get(id)?.is_none() {
            return Ok(false);
        }
        let alias = alias.map(str::trim).filter(|a| !a.is_empty());
        match alias {
            Some(a) => self.db.lock().execute(
                "INSERT INTO device_aliases (id, alias) VALUES (?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET alias = excluded.alias",
                params![id.to_string(), a],
            )?,
            None => self.db.lock().execute(
                "DELETE FROM device_aliases WHERE id = ?1",
                params![id.to_string()],
            )?,
        };
        self.audit(Some(id), "alias", alias.unwrap_or(""))?;
        Ok(true)
    }

    /// Replace the addresses a trusted peer says it can be reached at.
    pub fn set_peer_addresses(
        &self,
        id: DeviceId,
        addrs: &[String],
    ) -> Result<(), PermissionError> {
        let db = self.db.lock();
        let id = id.to_string();
        db.execute("DELETE FROM peer_addresses WHERE id = ?1", params![id])?;
        for a in addrs.iter().take(32) {
            db.execute(
                "INSERT OR IGNORE INTO peer_addresses (id, addr) VALUES (?1, ?2)",
                params![id, a],
            )?;
        }
        Ok(())
    }

    pub fn peer_addresses(&self, id: DeviceId) -> Result<Vec<String>, PermissionError> {
        let db = self.db.lock();
        let mut st = db.prepare("SELECT addr FROM peer_addresses WHERE id = ?1 ORDER BY addr")?;
        let rows = st.query_map(params![id.to_string()], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// The single authorization entry point for peer requests.
    pub fn authorize(
        &self,
        id: DeviceId,
        cap: Capability,
    ) -> Result<Result<TrustedDevice, Denied>, PermissionError> {
        if !self.policy.device_allowed(&id.to_string()) {
            return Ok(Err(Denied::DeviceNotAllowed));
        }
        Ok(match self.get(id)? {
            None => Err(Denied::NotPaired),
            Some(d) if !d.capabilities.contains(cap) => Err(Denied::MissingCapability(cap)),
            Some(d) => Ok(d),
        })
    }

    pub fn audit(
        &self,
        device: Option<DeviceId>,
        event: &str,
        detail: &str,
    ) -> Result<(), PermissionError> {
        self.db.lock().execute(
            "INSERT INTO audit_log (ts, device, event, detail) VALUES (?1, ?2, ?3, ?4)",
            params![now_unix(), device.map(|d| d.to_string()), event, detail],
        )?;
        tracing::info!(target: "audit", device = ?device, event, detail);
        Ok(())
    }

    pub fn recent_audit(&self, limit: u32) -> Result<Vec<AuditEvent>, PermissionError> {
        let conn = self.db.lock();
        let mut stmt = conn.prepare(
            "SELECT ts, device, event, detail FROM audit_log ORDER BY seq DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit], |r| {
                Ok(AuditEvent {
                    ts: r.get(0)?,
                    device: r.get(1)?,
                    event: r.get(2)?,
                    detail: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> TrustStore {
        TrustStore::new(Db::open_in_memory().unwrap()).unwrap()
    }

    #[test]
    fn policy_masks_capabilities_and_blocks_devices() {
        let db = Db::open_in_memory().unwrap();
        let plain = TrustStore::new(db.clone()).unwrap();
        let a = DeviceId::from_bytes([7; 32]);
        let b = DeviceId::from_bytes([8; 32]);
        plain
            .add_paired(a, "a", CapabilitySet::default_after_pairing())
            .unwrap();
        plain
            .add_paired(b, "b", CapabilitySet::default_after_pairing())
            .unwrap();
        plain.set_own(a, true).unwrap();
        assert!(plain.authorize(a, Capability::Remote).unwrap().is_ok());

        let pol = Policy {
            deny_capabilities: vec!["REMOTE".into(), "INPUT".into()],
            allowed_devices: vec![a.to_string()],
            require_transfer_approval: true,
            forbid_own_device: true,
            ..Policy::default()
        };
        let s = TrustStore::new(db).unwrap().with_policy(pol);
        assert_eq!(
            s.authorize(a, Capability::Remote).unwrap(),
            Err(Denied::MissingCapability(Capability::Remote))
        );
        assert!(s.authorize(a, Capability::Screen).unwrap().is_ok());
        assert_eq!(
            s.authorize(b, Capability::Transfer).unwrap(),
            Err(Denied::DeviceNotAllowed)
        );
        assert!(!s.is_trusted(b).unwrap());
        let da = s.get(a).unwrap().unwrap();
        assert!(!da.auto_accept);
        assert!(!da.capabilities.contains(Capability::Input));
        assert!(!s.is_own(a).unwrap());
        assert!(matches!(
            s.set_own(a, true),
            Err(PermissionError::Policy(_))
        ));
        assert!(matches!(
            s.set_auto_accept(a, true),
            Err(PermissionError::Policy(_))
        ));
        let c = DeviceId::from_bytes([9; 32]);
        assert!(matches!(
            s.add_paired(c, "c", CapabilitySet::default_after_pairing()),
            Err(PermissionError::Policy(_))
        ));
        // The stored grants are intact: without the policy they come back.
        assert!(plain.authorize(a, Capability::Remote).unwrap().is_ok());
        assert!(plain.is_own(a).unwrap());
    }

    #[test]
    fn alias_replaces_the_shown_name_and_survives_repairing() {
        let s = store();
        let id = DeviceId::from_bytes([3; 32]);
        assert!(!s.set_alias(id, Some("x")).unwrap(), "unpaired");
        s.add_paired(id, "DESKTOP-8F2K", CapabilitySet::default_after_pairing())
            .unwrap();
        assert!(s.set_alias(id, Some("  Office PC ")).unwrap());
        let d = s.get(id).unwrap().unwrap();
        assert_eq!(
            (d.name.as_str(), d.reported_name.as_str()),
            ("Office PC", "DESKTOP-8F2K")
        );
        s.add_paired(id, "DESKTOP-NEW", CapabilitySet::default_after_pairing())
            .unwrap();
        assert_eq!(s.list().unwrap()[0].name, "Office PC");
        s.set_alias(id, Some(" ")).unwrap();
        assert_eq!(s.get(id).unwrap().unwrap().name, "DESKTOP-NEW");
        s.set_alias(id, Some("A")).unwrap();
        s.revoke(id).unwrap();
        s.add_paired(id, "DESKTOP-NEW", CapabilitySet::default_after_pairing())
            .unwrap();
        assert_eq!(
            s.get(id).unwrap().unwrap().alias,
            None,
            "revoke forgets the alias"
        );
    }

    #[test]
    fn unknown_device_is_denied() {
        let s = store();
        let id = DeviceId::from_bytes([1; 32]);
        assert_eq!(
            s.authorize(id, Capability::Transfer).unwrap(),
            Err(Denied::NotPaired)
        );
    }

    #[test]
    fn paired_device_gets_only_granted_capabilities() {
        let s = store();
        let id = DeviceId::from_bytes([2; 32]);
        s.add_paired(id, "laptop", CapabilitySet::default_after_pairing())
            .unwrap();
        assert!(s.authorize(id, Capability::Transfer).unwrap().is_ok());
        assert_eq!(
            s.authorize(id, Capability::Remote).unwrap(),
            Err(Denied::MissingCapability(Capability::Remote))
        );
        assert_eq!(s.list().unwrap().len(), 1);
    }

    #[test]
    fn revocation_removes_trust_and_is_audited() {
        let s = store();
        let id = DeviceId::from_bytes([3; 32]);
        s.add_paired(id, "pc", CapabilitySet::default_after_pairing())
            .unwrap();
        assert!(s.revoke(id).unwrap());
        assert!(!s.revoke(id).unwrap());
        assert_eq!(
            s.authorize(id, Capability::Transfer).unwrap(),
            Err(Denied::NotPaired)
        );
        let audit = s.recent_audit(10).unwrap();
        assert_eq!(audit[0].event, "revoked");
        assert_eq!(audit[1].event, "paired");
    }

    #[test]
    fn own_device_grants_everything_and_is_cleared_by_revoke() {
        let s = store();
        let id = DeviceId::from_bytes([9; 32]);
        assert!(
            !s.set_own(id, true).unwrap(),
            "unpaired devices cannot be own"
        );
        s.add_paired(id, "mine", CapabilitySet::default_after_pairing())
            .unwrap();
        assert!(!s.is_own(id).unwrap());
        assert!(s.set_own(id, true).unwrap());
        let d = s.get(id).unwrap().unwrap();
        assert!(s.is_own(id).unwrap() && d.auto_accept);
        for c in TrustStore::OWN_DEVICE_CAPS {
            assert!(d.capabilities.contains(c), "{c:?}");
        }
        assert!(!d.capabilities.contains(Capability::Automation));
        s.set_own(id, false).unwrap();
        assert!(!s.is_own(id).unwrap());
        s.set_own(id, true).unwrap();
        s.revoke(id).unwrap();
        assert!(!s.is_own(id).unwrap());
    }

    #[test]
    fn repairing_keeps_capabilities() {
        let s = store();
        let id = DeviceId::from_bytes([4; 32]);
        s.add_paired(id, "a", CapabilitySet::default_after_pairing())
            .unwrap();
        let caps: CapabilitySet = [Capability::Transfer, Capability::Clipboard]
            .into_iter()
            .collect();
        s.set_capabilities(id, caps).unwrap();
        s.add_paired(id, "b", CapabilitySet::empty()).unwrap();
        let d = s.get(id).unwrap().unwrap();
        assert_eq!(d.name, "b");
        assert_eq!(d.capabilities, caps);
        s.set_auto_accept(id, true).unwrap();
        s.touch(id, Some("10.0.0.2:47820")).unwrap();
        let d = s.get(id).unwrap().unwrap();
        assert!(d.auto_accept);
        assert_eq!(d.last_addr.as_deref(), Some("10.0.0.2:47820"));
        s.set_peer_addresses(id, &["100.64.0.2:47820".into(), "10.0.0.2:47820".into()])
            .unwrap();
        assert_eq!(s.peer_addresses(id).unwrap().len(), 2);
        s.set_peer_addresses(id, &["100.64.0.3:47820".into()])
            .unwrap();
        assert_eq!(
            s.peer_addresses(id).unwrap(),
            vec!["100.64.0.3:47820".to_string()]
        );
    }
}
