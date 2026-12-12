//! Device identity.
//!
//! Every Noosync installation owns a long-lived Ed25519 key pair and a
//! self-signed X.509 certificate used for mutual TLS. The **device ID** is the
//! BLAKE3 hash of the DER-encoded certificate (the same pinning model used by
//! Syncthing, with BLAKE3 instead of SHA-256). Trust is granted to a device ID
//! through explicit pairing; certificates are never validated against a CA.

mod device_id;
mod sas;

use std::path::Path;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

pub use device_id::{DeviceId, ParseDeviceIdError};
pub use sas::{PAIRING_SAS_LABEL, SAS_MATERIAL_LEN, pairing_code};

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error(transparent)]
    Core(#[from] noosync_core::CoreError),
    #[error("certificate generation failed: {0}")]
    Generate(#[from] rcgen::Error),
    #[error("identity file {0} is corrupt or unreadable")]
    Corrupt(std::path::PathBuf),
}

/// The local device's credentials.
pub struct Identity {
    cert: CertificateDer<'static>,
    key: PrivatePkcs8KeyDer<'static>,
    device_id: DeviceId,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

const CERT_FILE: &str = "device.cert.der";
const KEY_FILE: &str = "device.key.der";

impl Identity {
    /// Load the identity from `dir`, generating a fresh one on first run.
    pub fn load_or_generate(dir: &Path) -> Result<Self, IdentityError> {
        let cert_path = dir.join(CERT_FILE);
        let key_path = dir.join(KEY_FILE);
        if cert_path.exists() && key_path.exists() {
            let cert = std::fs::read(&cert_path)
                .map_err(|e| noosync_core::CoreError::io(&cert_path, e))?;
            let key =
                std::fs::read(&key_path).map_err(|e| noosync_core::CoreError::io(&key_path, e))?;
            if cert.is_empty() {
                return Err(IdentityError::Corrupt(cert_path));
            }
            if key.is_empty() {
                return Err(IdentityError::Corrupt(key_path));
            }
            return Ok(Self::from_der(cert, key));
        }
        let id = Self::generate()?;
        noosync_core::util::create_private_dir(dir)?;
        noosync_core::util::write_private_file(&key_path, id.key.secret_pkcs8_der())?;
        noosync_core::util::write_private_file(&cert_path, id.cert.as_ref())?;
        tracing::info!(device_id = %id.device_id, "generated new device identity");
        Ok(id)
    }

    /// Generate a new, unsaved identity (used by tests and first run).
    pub fn generate() -> Result<Self, IdentityError> {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519)?;
        let mut params = rcgen::CertificateParams::new(vec!["noosync.invalid".to_string()])?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Noosync device");
        let cert = params.self_signed(&key)?;
        Ok(Self::from_der(cert.der().to_vec(), key.serialize_der()))
    }

    fn from_der(cert: Vec<u8>, key: Vec<u8>) -> Self {
        let cert = CertificateDer::from(cert);
        let device_id = DeviceId::from_certificate(cert.as_ref());
        Self {
            cert,
            key: PrivatePkcs8KeyDer::from(key),
            device_id,
        }
    }

    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }

    pub fn certificate(&self) -> CertificateDer<'static> {
        self.cert.clone()
    }

    pub fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(self.key.clone_key())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_persist_reload() {
        let dir = tempfile::tempdir().unwrap();
        let a = Identity::load_or_generate(dir.path()).unwrap();
        let b = Identity::load_or_generate(dir.path()).unwrap();
        assert_eq!(a.device_id(), b.device_id());
        let c = Identity::generate().unwrap();
        assert_ne!(a.device_id(), c.device_id());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(KEY_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn empty_files_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CERT_FILE), b"").unwrap();
        std::fs::write(dir.path().join(KEY_FILE), b"x").unwrap();
        assert!(matches!(
            Identity::load_or_generate(dir.path()),
            Err(IdentityError::Corrupt(_))
        ));
    }
}
