//! Shared foundations for every Noosync component: filesystem locations,
//! configuration, the local SQLite database handle, logging and small helpers.
//!
//! This crate deliberately has no networking or UI dependencies.

pub mod config;
pub mod db;
pub mod logging;
pub mod paths;
pub mod policy;
pub mod util;

pub use config::{
    AudioConfig, Config, KvmConfig, KvmNeighbor, LinksConfig, RemoteConfig, TransferConfig,
};
pub use db::Db;
pub use paths::Paths;
pub use policy::{LoadedPolicy, Policy};

/// Product version reported to peers and local clients.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// File name of the agent's log inside [`Paths::log_dir`].
pub const AGENT_LOG: &str = "noosyncd.log";

/// Errors produced by the core crate.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not determine a home/config directory for this user")]
    NoHomeDir,
    #[error("invalid configuration file {path}: {message}")]
    Config {
        path: std::path::PathBuf,
        message: String,
    },
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("random number generator failure: {0}")]
    Rng(String),
}

impl CoreError {
    pub fn io(path: impl Into<std::path::PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
