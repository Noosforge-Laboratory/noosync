//! Noosync wire protocol: protobuf messages (`pb`) plus length-prefixed framing.

pub mod framing;

/// Generated protobuf types (package `noosync.v1`).
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/noosync.v1.rs"));
}

pub use framing::{FramingError, read_envelope, write_envelope};
pub use pb::envelope::Body;

/// Current protocol version. Bumped only for incompatible changes.
pub const PROTOCOL_VERSION: u32 = 1;

/// QUIC ALPN identifier.
pub const ALPN: &[u8] = b"noosync/1";

/// Largest envelope accepted (manifests of very large folders fit easily).
pub const MAX_ENVELOPE_LEN: u32 = 16 * 1024 * 1024;

impl pb::Envelope {
    pub fn new(body: Body) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            body: Some(body),
        }
    }

    pub fn error(code: pb::ErrorCode, message: impl Into<String>) -> Self {
        Self::new(Body::Error(pb::Error {
            code: code as i32,
            message: message.into(),
        }))
    }
}

impl From<Body> for pb::Envelope {
    fn from(body: Body) -> Self {
        Self::new(body)
    }
}

/// The `platform` string advertised by this build.
pub fn current_platform() -> &'static str {
    std::env::consts::OS
}
