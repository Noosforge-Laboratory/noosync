use noosync_protocol::pb::ErrorCode;

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Core(#[from] noosync_core::CoreError),
    #[error(transparent)]
    Identity(#[from] noosync_identity::IdentityError),
    #[error(transparent)]
    Permission(#[from] noosync_permissions::PermissionError),
    #[error(transparent)]
    Network(#[from] noosync_network::NetworkError),
    #[error(transparent)]
    Transfer(#[from] noosync_transfer::TransferError),
    #[error(transparent)]
    Discovery(#[from] noosync_discovery::DiscoveryError),
    #[error(transparent)]
    Ipc(#[from] noosync_ipc::IpcError),
    #[error("protocol error: {0}")]
    Framing(#[from] noosync_protocol::FramingError),
    #[error("{0}")]
    Invalid(String),
    #[error("device {0} is not paired")]
    NotPaired(String),
    #[error("device is offline or unreachable: {0}")]
    Offline(String),
    #[error("peer refused: {message}")]
    Peer { code: ErrorCode, message: String },
    #[error("timed out: {0}")]
    Timeout(&'static str),
    #[error("cancelled")]
    Cancelled,
}

impl From<std::io::Error> for AgentError {
    fn from(e: std::io::Error) -> Self {
        Self::Core(noosync_core::CoreError::io("<io>", e))
    }
}

impl AgentError {
    /// Could reconnecting and trying again succeed?
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Network(_) | Self::Framing(_) | Self::Offline(_) | Self::Timeout(_) => true,
            Self::Transfer(t) => t.is_transient(),
            Self::Peer { code, .. } => matches!(
                code,
                ErrorCode::Busy | ErrorCode::Timeout | ErrorCode::Integrity
            ),
            _ => false,
        }
    }
}
