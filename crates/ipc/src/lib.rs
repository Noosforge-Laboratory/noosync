//! Local IPC between the Noosync agent and its clients (desktop app, CLI).
//!
//! Transport: a Unix domain socket (mode 0600, inside a 0700 directory, peer
//! UID checked) or, on Windows, a named pipe that rejects remote clients.
//! Every connection must first present the token stored in the agent's
//! runtime directory (file mode 0600). Messages are length-prefixed JSON.
//!
//! One connection carries concurrent requests (matched by `id`) and, after a
//! `Subscribe` request, a stream of [`Event`]s.

pub mod api;
mod client;
mod frame;
mod server;
mod token;
#[cfg(windows)]
mod win_pipe;

pub use api::*;
pub use client::Client;
pub use server::{Handler, Listener, LocalIo, serve_connection};
pub use token::{Token, load_or_create_token, read_token};

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("agent is not running (could not connect to {0})")]
    NotRunning(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("malformed message: {0}")]
    Json(#[from] serde_json::Error),
    #[error("message too large")]
    TooLarge,
    #[error("authentication with the agent failed")]
    Unauthorized,
    #[error("connection to the agent closed")]
    Closed,
    #[error("{0}")]
    Api(String),
    #[error(transparent)]
    Core(#[from] noosync_core::CoreError),
}
