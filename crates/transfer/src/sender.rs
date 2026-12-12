//! Sending one file over a data stream.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{LocalEntry, RateLimiter, TransferError};

#[derive(Debug, Clone)]
pub struct SendOptions {
    pub chunk_size: usize,
    pub rate: Option<Arc<RateLimiter>>,
}

impl Default for SendOptions {
    fn default() -> Self {
        Self {
            chunk_size: 256 * 1024,
            rate: None,
        }
    }
}

/// Stream `entry` from `offset` and wait for the receiver's verdict.
///
/// Bytes `0..offset` are re-read locally only to compute the whole-file hash,
/// so the final check covers data received in earlier sessions too.
/// `progress` is increased by the number of bytes put on the wire.
#[allow(clippy::too_many_arguments)]
pub async fn send_file<W, R>(
    w: &mut W,
    r: &mut R,
    transfer_id: &str,
    index: u32,
    entry: &LocalEntry,
    offset: u64,
    opts: &SendOptions,
    progress: &AtomicU64,
) -> Result<(), TransferError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let path = &entry.local;
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| TransferError::io(path, e))?;
    let meta = file
        .metadata()
        .await
        .map_err(|e| TransferError::io(path, e))?;
    if meta.len() != entry.size {
        return Err(TransferError::SourceChanged(path.clone()));
    }
    if offset > entry.size {
        return Err(TransferError::BadRequest(format!(
            "resume offset {offset} beyond file size {}",
            entry.size
        )));
    }

    let mut buf = vec![0u8; opts.chunk_size.max(4096)];
    let mut hasher = blake3::Hasher::new();

    // Hash the prefix the receiver already has.
    let mut left = offset;
    while left > 0 {
        let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = file
            .read(&mut buf[..want])
            .await
            .map_err(|e| TransferError::io(path, e))?;
        if n == 0 {
            return Err(TransferError::SourceChanged(path.clone()));
        }
        hasher.update(&buf[..n]);
        left -= n as u64;
    }

    write_envelope(
        w,
        &pb::Envelope::new(Body::FileHeader(pb::FileHeader {
            transfer_id: transfer_id.to_string(),
            index,
            offset,
        })),
    )
    .await?;

    let mut left = entry.size - offset;
    while left > 0 {
        let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = file
            .read(&mut buf[..want])
            .await
            .map_err(|e| TransferError::io(path, e))?;
        if n == 0 {
            return Err(TransferError::SourceChanged(path.clone()));
        }
        hasher.update(&buf[..n]);
        if let Some(rate) = &opts.rate {
            rate.acquire(n).await;
        }
        w.write_all(&buf[..n]).await?;
        progress.fetch_add(n as u64, Ordering::Relaxed);
        left -= n as u64;
    }

    write_envelope(
        w,
        &pb::Envelope::new(Body::FileTrailer(pb::FileTrailer {
            blake3: hasher.finalize().as_bytes().to_vec(),
        })),
    )
    .await?;
    w.flush().await?;
    w.shutdown().await?;

    match read_envelope(r).await?.body {
        Some(Body::FileResult(res)) if res.ok => Ok(()),
        Some(Body::FileResult(res)) => Err(TransferError::Rejected {
            code: pb::ErrorCode::try_from(res.code).unwrap_or(pb::ErrorCode::Unspecified),
            message: res.message,
        }),
        Some(Body::Error(e)) => Err(TransferError::Rejected {
            code: pb::ErrorCode::try_from(e.code).unwrap_or(pb::ErrorCode::Unspecified),
            message: e.message,
        }),
        _ => Err(TransferError::BadRequest(
            "unexpected reply to file data".into(),
        )),
    }
}
