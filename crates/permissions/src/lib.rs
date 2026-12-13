//! Capability-based authorization and the trusted-device registry.
//!
//! A device discovered on the network is *never* trusted automatically. It
//! becomes trusted only through explicit, mutually confirmed pairing, and even
//! then it only holds the capabilities that were granted to it. Every feature
//! module must call [`TrustStore::authorize`] before serving a peer request.

mod capability;
mod store;

pub use capability::{Capability, CapabilitySet};
pub use store::{AuditEvent, Denied, TrustStore, TrustedDevice};

#[derive(Debug, thiserror::Error)]
pub enum PermissionError {
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
    #[error("stored device ID is invalid: {0}")]
    BadDeviceId(String),
    #[error("{0}")]
    Policy(String),
}
