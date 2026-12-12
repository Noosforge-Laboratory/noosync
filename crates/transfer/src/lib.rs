//! Streaming file and folder transfer.
//!
//! * Files are streamed in bounded chunks; memory use does not depend on file size.
//! * Every file is verified end-to-end with BLAKE3 over the *whole* file, even
//!   when it was resumed from a partial copy.
//! * Data lands in `<dest>/.noosync-partial/<transfer>/<n>.part` and is moved
//!   into place atomically only after verification.
//! * Remote paths are untrusted: see [`path`] for the validation rules.
//!
//! The sender/receiver functions are generic over async byte streams so they
//! can be tested without a network; the agent drives them over QUIC streams.

pub mod manifest;
pub mod path;
pub mod policy;
pub mod rate;
pub mod receiver;
pub mod sender;
pub mod store;

use noosync_protocol::pb::ErrorCode;

pub use manifest::{EntryKind, LocalEntry, LocalManifest, build_manifest};
pub use policy::ReceivePolicy;
pub use rate::RateLimiter;
pub use receiver::ReceivePlan;
pub use sender::{SendOptions, send_file};
pub use store::{Direction, TransferRecord, TransferStatus, TransferStore};

/// Name of the directory (inside the destination) holding partial files.
pub const PARTIAL_DIR: &str = ".noosync-partial";

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("stream error: {0}")]
    Stream(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Framing(#[from] noosync_protocol::FramingError),
    #[error("unsafe or invalid path {path:?}: {reason}")]
    UnsafePath { path: String, reason: &'static str },
    #[error("invalid request: {0}")]
    BadRequest(String),
    #[error("integrity check failed for {0}")]
    Integrity(String),
    #[error("source file changed while sending: {0}")]
    SourceChanged(std::path::PathBuf),
    #[error("not enough disk space: need {needed} bytes, {available} available")]
    InsufficientSpace { needed: u64, available: u64 },
    #[error("peer rejected the file: {message} ({code:?})")]
    Rejected { code: ErrorCode, message: String },
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("transfer cancelled")]
    Cancelled,
    #[error("refused by receive policy: {0}")]
    Policy(String),
}

impl TransferError {
    pub fn io(path: impl Into<std::path::PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    /// Wire error code describing this failure.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Io { .. } => ErrorCode::Io,
            Self::Stream(_) | Self::Framing(_) => ErrorCode::BadRequest,
            Self::UnsafePath { .. } | Self::BadRequest(_) => ErrorCode::BadRequest,
            Self::Integrity(_) => ErrorCode::Integrity,
            Self::SourceChanged(_) => ErrorCode::Io,
            Self::InsufficientSpace { .. } => ErrorCode::InsufficientSpace,
            Self::Rejected { code, .. } => *code,
            Self::Db(_) => ErrorCode::Internal,
            Self::Cancelled => ErrorCode::Declined,
            Self::Policy(_) => ErrorCode::Policy,
        }
    }

    /// Whether retrying (e.g. after reconnecting) could succeed.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Stream(_) | Self::Framing(_))
            || matches!(
                self,
                Self::Rejected {
                    code: ErrorCode::Integrity | ErrorCode::Busy | ErrorCode::Timeout,
                    ..
                }
            )
            || matches!(self, Self::Integrity(_))
    }
}

#[cfg(test)]
mod tests;
