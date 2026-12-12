//! Local API authentication token.

use std::path::Path;

use crate::IpcError;

/// Shared secret proving the client can read the agent's runtime directory.
#[derive(Clone)]
pub struct Token(String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(..)")
    }
}

impl Token {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Constant-time comparison (compares BLAKE3 digests, whose `==` is constant-time).
    pub fn matches(&self, presented: &str) -> bool {
        blake3::hash(self.0.as_bytes()) == blake3::hash(presented.as_bytes())
    }
}

/// Create a fresh token on every agent start (0600 file).
pub fn load_or_create_token(path: &Path) -> Result<Token, IpcError> {
    let token = noosync_core::util::hex(&noosync_core::util::random_bytes::<32>()?);
    noosync_core::util::write_private_file(path, token.as_bytes())?;
    Ok(Token(token))
}

pub fn read_token(path: &Path) -> Result<Token, IpcError> {
    let s = std::fs::read_to_string(path)
        .map_err(|_| IpcError::NotRunning(path.display().to_string()))?;
    Ok(Token(s.trim().to_string()))
}
