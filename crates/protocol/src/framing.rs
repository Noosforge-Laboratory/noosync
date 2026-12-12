//! Length-prefixed protobuf framing over any async byte stream.

use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::pb::Envelope;
use crate::{MAX_ENVELOPE_LEN, PROTOCOL_VERSION};

#[derive(Debug, thiserror::Error)]
pub enum FramingError {
    #[error("stream closed")]
    Closed,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("message of {0} bytes exceeds the limit")]
    TooLarge(u32),
    #[error("malformed message: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("unsupported protocol version {0}")]
    Version(u32),
    #[error("message has no body")]
    Empty,
}

/// Write one envelope. Does not flush beyond what the stream does itself.
pub async fn write_envelope<W: AsyncWrite + Unpin>(
    w: &mut W,
    env: &Envelope,
) -> Result<(), FramingError> {
    let len = env.encoded_len();
    let len32 = u32::try_from(len).map_err(|_| FramingError::TooLarge(u32::MAX))?;
    if len32 > MAX_ENVELOPE_LEN {
        return Err(FramingError::TooLarge(len32));
    }
    let mut buf = Vec::with_capacity(4 + len);
    buf.extend_from_slice(&len32.to_be_bytes());
    env.encode(&mut buf)
        .map_err(|_| FramingError::TooLarge(len32))?;
    w.write_all(&buf).await?;
    Ok(())
}

/// Read one envelope, enforcing the size limit and protocol version.
pub async fn read_envelope<R: AsyncRead + Unpin>(r: &mut R) -> Result<Envelope, FramingError> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(FramingError::Closed);
        }
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len);
    if len > MAX_ENVELOPE_LEN {
        return Err(FramingError::TooLarge(len));
    }
    let mut buf = vec![0u8; len as usize];
    r.read_exact(&mut buf).await?;
    let env = Envelope::decode(buf.as_slice())?;
    if env.version != PROTOCOL_VERSION {
        return Err(FramingError::Version(env.version));
    }
    if env.body.is_none() {
        return Err(FramingError::Empty);
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Body;
    use crate::pb;

    #[tokio::test]
    async fn roundtrip() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let env = Envelope::new(Body::Ping(pb::Ping { nonce: 7 }));
        write_envelope(&mut a, &env).await.unwrap();
        let got = read_envelope(&mut b).await.unwrap();
        assert_eq!(got, env);
    }

    #[tokio::test]
    async fn rejects_oversized_length() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&(MAX_ENVELOPE_LEN + 1).to_be_bytes())
            .await
            .unwrap();
        assert!(matches!(
            read_envelope(&mut b).await,
            Err(FramingError::TooLarge(_))
        ));
    }

    #[tokio::test]
    async fn rejects_wrong_version_and_empty() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let env = Envelope {
            version: 99,
            body: Some(Body::Ping(pb::Ping { nonce: 1 })),
        };
        write_envelope(&mut a, &env).await.unwrap();
        assert!(matches!(
            read_envelope(&mut b).await,
            Err(FramingError::Version(99))
        ));
        let env = Envelope {
            version: PROTOCOL_VERSION,
            body: None,
        };
        write_envelope(&mut a, &env).await.unwrap();
        assert!(matches!(
            read_envelope(&mut b).await,
            Err(FramingError::Empty)
        ));
    }

    #[tokio::test]
    async fn eof_is_closed_and_garbage_is_decode_error() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        a.write_all(&3u32.to_be_bytes()).await.unwrap();
        a.write_all(&[0xff, 0xff, 0xff]).await.unwrap();
        assert!(matches!(
            read_envelope(&mut b).await,
            Err(FramingError::Decode(_))
        ));
        drop(a);
        assert!(matches!(
            read_envelope(&mut b).await,
            Err(FramingError::Closed)
        ));
    }
}
