//! Receiving side: validating an offer, planning destinations and writing data.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};

use crate::manifest::MAX_ENTRIES;
use crate::path::{RelPath, create_dir_safe, sanitize, unique_name};
use crate::{EntryKind, LocalEntry, PARTIAL_DIR, TransferError};

/// Validated offer with resolved destination paths.
#[derive(Debug, Clone)]
pub struct ReceivePlan {
    pub transfer_id: String,
    pub dest_root: PathBuf,
    /// `local` holds the final destination path of each entry.
    pub entries: Vec<LocalEntry>,
}

/// Transfer IDs become directory names, so only accept plain hex.
pub fn validate_transfer_id(id: &str) -> Result<(), TransferError> {
    if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(TransferError::BadRequest("invalid transfer id".into()))
    }
}

impl ReceivePlan {
    /// Validate an untrusted offer and choose non-conflicting destinations.
    pub fn new(
        dest_root: &Path,
        transfer_id: &str,
        wire: &[pb::ManifestEntry],
    ) -> Result<Self, TransferError> {
        validate_transfer_id(transfer_id)?;
        if wire.is_empty() || wire.len() > MAX_ENTRIES {
            return Err(TransferError::BadRequest(
                "invalid number of entries".into(),
            ));
        }
        let mut parsed: Vec<(RelPath, EntryKind, &pb::ManifestEntry)> =
            Vec::with_capacity(wire.len());
        let mut seen = HashSet::new();
        let mut files = HashSet::new();
        let mut total: u64 = 0;
        for e in wire {
            let rel = sanitize(&e.path)?;
            let kind = match pb::EntryKind::try_from(e.kind) {
                Ok(pb::EntryKind::File) => EntryKind::File,
                Ok(pb::EntryKind::Directory) => EntryKind::Directory,
                _ => {
                    return Err(TransferError::BadRequest(format!(
                        "bad entry kind for {}",
                        e.path
                    )));
                }
            };
            if kind == EntryKind::Directory && e.size != 0 {
                return Err(TransferError::BadRequest("directory with a size".into()));
            }
            if !seen.insert(rel.clone()) {
                return Err(TransferError::BadRequest(format!(
                    "duplicate entry {}",
                    e.path
                )));
            }
            if kind == EntryKind::File {
                files.insert(rel.clone());
            }
            total = total
                .checked_add(e.size)
                .ok_or_else(|| TransferError::BadRequest("size overflow".into()))?;
            parsed.push((rel, kind, e));
        }
        // A file may not also be used as a directory.
        for (rel, _, e) in &parsed {
            let mut anc = rel.parent();
            while let Some(a) = anc {
                if files.contains(&a) {
                    return Err(TransferError::BadRequest(format!(
                        "{} is inside a file entry",
                        e.path
                    )));
                }
                anc = a.parent();
            }
        }
        // Resolve top-level name conflicts once per root.
        let mut root_kind: HashMap<String, bool> = HashMap::new();
        for (rel, kind, _) in &parsed {
            let is_file = rel.components().len() == 1 && *kind == EntryKind::File;
            root_kind.entry(rel.root().to_string()).or_insert(is_file);
        }
        let mut roots: Vec<_> = root_kind.into_iter().collect();
        roots.sort();
        let mut mapping: HashMap<String, String> = HashMap::new();
        let mut taken: HashSet<String> = HashSet::new();
        for (root, is_file) in roots {
            let chosen = {
                let taken_ref = &taken;
                unique_name(dest_root, &root, is_file, &|n| taken_ref.contains(n))
            };
            taken.insert(chosen.clone());
            mapping.insert(root, chosen);
        }
        let entries = parsed
            .into_iter()
            .map(|(rel, kind, e)| {
                let mapped = rel.with_root(&mapping[rel.root()]);
                LocalEntry {
                    path: e.path.clone(),
                    kind,
                    size: e.size,
                    modified_unix: e.modified_unix,
                    local: mapped.to_path(dest_root),
                }
            })
            .collect();
        Ok(Self {
            transfer_id: transfer_id.to_string(),
            dest_root: dest_root.to_path_buf(),
            entries,
        })
    }

    pub fn partial_dir(&self) -> PathBuf {
        self.dest_root.join(PARTIAL_DIR).join(&self.transfer_id)
    }

    pub fn part_path(&self, index: usize) -> PathBuf {
        self.partial_dir().join(format!("{index}.part"))
    }

    /// Path of `entry` relative to the destination root.
    fn relative(&self, entry: &LocalEntry) -> Result<RelPath, TransferError> {
        let rel = entry
            .local
            .strip_prefix(&self.dest_root)
            .map_err(|_| TransferError::BadRequest("destination outside root".into()))?;
        let wire: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        crate::path::sanitize_with(&wire.join("/"), false)
    }

    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }

    /// Create the partial directory and every directory entry.
    pub fn prepare(&self) -> Result<(), TransferError> {
        std::fs::create_dir_all(self.partial_dir())
            .map_err(|e| TransferError::io(self.partial_dir(), e))?;
        for e in &self.entries {
            if e.kind == EntryKind::Directory {
                create_dir_safe(&self.dest_root, &self.relative(e)?)?;
            }
        }
        Ok(())
    }

    /// Current partial length of each entry, for resume negotiation.
    pub fn resume_points(&self, completed: &[bool]) -> Vec<pb::FileResume> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind == EntryKind::File)
            .map(|(i, e)| {
                let done = completed.get(i).copied().unwrap_or(false);
                let offset = if done {
                    e.size
                } else {
                    std::fs::metadata(self.part_path(i))
                        .map(|m| m.len().min(e.size))
                        .unwrap_or(0)
                };
                pb::FileResume {
                    index: u32::try_from(i).unwrap_or(u32::MAX),
                    offset,
                    complete: done,
                }
            })
            .collect()
    }

    /// Bytes still to be written (used for the disk-space check).
    pub fn remaining_bytes(&self, completed: &[bool]) -> u64 {
        self.resume_points(completed)
            .iter()
            .filter(|r| !r.complete)
            .map(|r| self.entries[r.index as usize].size - r.offset)
            .sum()
    }

    /// Refuse when the destination file system lacks space (+1% / 16 MiB margin).
    pub fn check_space(&self, completed: &[bool]) -> Result<(), TransferError> {
        let needed = self.remaining_bytes(completed);
        let margin = (needed / 100).max(16 * 1024 * 1024);
        std::fs::create_dir_all(&self.dest_root)
            .map_err(|e| TransferError::io(&self.dest_root, e))?;
        let available = fs4::available_space(&self.dest_root)
            .map_err(|e| TransferError::io(&self.dest_root, e))?;
        if needed.saturating_add(margin) > available {
            return Err(TransferError::InsufficientSpace { needed, available });
        }
        Ok(())
    }

    /// Remove partial data (after completion or cancellation).
    pub fn cleanup(&self) {
        let _ = std::fs::remove_dir_all(self.partial_dir());
        let parent = self.dest_root.join(PARTIAL_DIR);
        let _ = std::fs::remove_dir(parent); // only succeeds when empty
    }

    /// Receive one file whose `FileHeader` was already read from `r`.
    /// Always answers with a `FileResult` before returning.
    pub async fn receive_file<R, W>(
        &self,
        header: &pb::FileHeader,
        r: &mut R,
        w: &mut W,
        chunk_size: usize,
        progress: &AtomicU64,
    ) -> Result<PathBuf, TransferError>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let result = self.receive_inner(header, r, chunk_size, progress).await;
        let reply = match &result {
            Ok(_) => pb::FileResult {
                index: header.index,
                ok: true,
                code: pb::ErrorCode::Unspecified as i32,
                message: String::new(),
            },
            Err(e) => pb::FileResult {
                index: header.index,
                ok: false,
                code: e.code() as i32,
                message: e.to_string(),
            },
        };
        // The stream may already be gone; the local result is what matters.
        if write_envelope(w, &pb::Envelope::new(Body::FileResult(reply)))
            .await
            .is_ok()
        {
            let _ = w.shutdown().await;
        }
        result
    }

    async fn receive_inner<R: AsyncRead + Unpin>(
        &self,
        header: &pb::FileHeader,
        r: &mut R,
        chunk_size: usize,
        progress: &AtomicU64,
    ) -> Result<PathBuf, TransferError> {
        let index = header.index as usize;
        let entry = self
            .entries
            .get(index)
            .filter(|e| e.kind == EntryKind::File)
            .ok_or_else(|| TransferError::BadRequest("unknown file index".into()))?;
        let part = self.part_path(index);
        let mut file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&part)
            .await
            .map_err(|e| TransferError::io(&part, e))?;
        let have = file
            .metadata()
            .await
            .map_err(|e| TransferError::io(&part, e))?
            .len();
        if header.offset > have || header.offset > entry.size {
            return Err(TransferError::BadRequest(format!(
                "resume offset {} beyond partial data ({have} bytes)",
                header.offset
            )));
        }
        file.set_len(header.offset)
            .await
            .map_err(|e| TransferError::io(&part, e))?;

        let mut buf = vec![0u8; chunk_size.max(4096)];
        let mut hasher = blake3::Hasher::new();
        let mut left = header.offset;
        while left > 0 {
            let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
            let n = file
                .read(&mut buf[..want])
                .await
                .map_err(|e| TransferError::io(&part, e))?;
            if n == 0 {
                return Err(TransferError::io(
                    &part,
                    std::io::ErrorKind::UnexpectedEof.into(),
                ));
            }
            hasher.update(&buf[..n]);
            left -= n as u64;
        }
        file.seek(std::io::SeekFrom::Start(header.offset))
            .await
            .map_err(|e| TransferError::io(&part, e))?;

        let mut left = entry.size - header.offset;
        let streamed = async {
            while left > 0 {
                let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
                let n = r.read(&mut buf[..want]).await?;
                if n == 0 {
                    return Err(TransferError::Stream(
                        std::io::ErrorKind::UnexpectedEof.into(),
                    ));
                }
                hasher.update(&buf[..n]);
                file.write_all(&buf[..n])
                    .await
                    .map_err(|e| TransferError::io(&part, e))?;
                progress.fetch_add(n as u64, Ordering::Relaxed);
                left -= n as u64;
            }
            Ok(())
        }
        .await;
        // Persist whatever arrived so an interrupted transfer can resume.
        file.flush()
            .await
            .map_err(|e| TransferError::io(&part, e))?;
        streamed?;

        let expected = match read_envelope(r).await?.body {
            Some(Body::FileTrailer(t)) => t.blake3,
            _ => return Err(TransferError::BadRequest("expected file trailer".into())),
        };
        if expected.as_slice() != hasher.finalize().as_bytes() {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(TransferError::Integrity(entry.path.clone()));
        }
        file.sync_all()
            .await
            .map_err(|e| TransferError::io(&part, e))?;
        let file = file.into_std().await;
        if let Ok(secs) = u64::try_from(entry.modified_unix) {
            if secs > 0 {
                let _ =
                    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs));
            }
        }
        drop(file);
        self.finalize(entry, &part)
    }

    /// Move a verified part file to its destination without overwriting.
    fn finalize(&self, entry: &LocalEntry, part: &Path) -> Result<PathBuf, TransferError> {
        let rel = self.relative(entry)?;
        let parent = match rel.parent() {
            Some(p) => create_dir_safe(&self.dest_root, &p)?,
            None => {
                std::fs::create_dir_all(&self.dest_root)
                    .map_err(|e| TransferError::io(&self.dest_root, e))?;
                self.dest_root.clone()
            }
        };
        let name = rel.components().last().cloned().unwrap_or_default();
        let final_name = unique_name(&parent, &name, true, &|_| false);
        let target = parent.join(final_name);
        std::fs::rename(part, &target).map_err(|e| TransferError::io(&target, e))?;
        Ok(target)
    }
}
