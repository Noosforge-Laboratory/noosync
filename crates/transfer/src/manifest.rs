//! Building the list of entries to send from local paths.

use std::path::{Path, PathBuf};

use noosync_protocol::pb;
use serde::{Deserialize, Serialize};

use crate::TransferError;

/// Upper bound on entries in one transfer (bounds memory and offer size).
pub const MAX_ENTRIES: usize = 200_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Directory,
}

/// An entry with its local location (source path when sending, final
/// destination path when receiving).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalEntry {
    /// Wire path (`/`-separated, relative).
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    pub modified_unix: i64,
    pub local: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalManifest {
    pub entries: Vec<LocalEntry>,
    /// Symbolic links and special files that were not included.
    pub skipped: Vec<PathBuf>,
}

impl LocalManifest {
    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }

    pub fn file_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.kind == EntryKind::File)
            .count()
    }

    pub fn to_wire(&self) -> Vec<pb::ManifestEntry> {
        self.entries
            .iter()
            .map(|e| pb::ManifestEntry {
                path: e.path.clone(),
                kind: match e.kind {
                    EntryKind::File => pb::EntryKind::File as i32,
                    EntryKind::Directory => pb::EntryKind::Directory as i32,
                },
                size: e.size,
                modified_unix: e.modified_unix,
            })
            .collect()
    }
}

fn mtime(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
        .unwrap_or(0)
}

/// Collect files and directories (recursively) for sending.
///
/// Symbolic links are **not followed** and not sent; they are reported in
/// [`LocalManifest::skipped`]. Each selected path becomes a top-level entry
/// named after its final component; duplicate top-level names are an error.
pub fn build_manifest(paths: &[PathBuf]) -> Result<LocalManifest, TransferError> {
    let mut manifest = LocalManifest::default();
    let mut roots = std::collections::HashSet::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| TransferError::BadRequest(format!("cannot send {}", path.display())))?
            .to_string();
        crate::path::sanitize_with(&name, false)?;
        if !roots.insert(name.clone()) {
            return Err(TransferError::BadRequest(format!(
                "two selected items are both named {name:?}"
            )));
        }
        walk(path, &name, &mut manifest)?;
    }
    if manifest.entries.is_empty() {
        return Err(TransferError::BadRequest("nothing to send".into()));
    }
    Ok(manifest)
}

fn walk(path: &Path, wire: &str, m: &mut LocalManifest) -> Result<(), TransferError> {
    if m.entries.len() >= MAX_ENTRIES {
        return Err(TransferError::BadRequest(format!(
            "more than {MAX_ENTRIES} entries"
        )));
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| TransferError::io(path, e))?;
    let ft = meta.file_type();
    if ft.is_file() {
        m.entries.push(LocalEntry {
            path: wire.to_string(),
            kind: EntryKind::File,
            size: meta.len(),
            modified_unix: mtime(&meta),
            local: path.to_path_buf(),
        });
    } else if ft.is_dir() {
        m.entries.push(LocalEntry {
            path: wire.to_string(),
            kind: EntryKind::Directory,
            size: 0,
            modified_unix: mtime(&meta),
            local: path.to_path_buf(),
        });
        let mut children: Vec<_> = std::fs::read_dir(path)
            .map_err(|e| TransferError::io(path, e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| TransferError::io(path, e))?;
        children.sort_by_key(std::fs::DirEntry::file_name);
        for child in children {
            let child_path = child.path();
            let Some(name) = child.file_name().to_str().map(str::to_string) else {
                m.skipped.push(child_path);
                continue;
            };
            if crate::path::sanitize_with(&name, false).is_err() {
                m.skipped.push(child_path);
                continue;
            }
            walk(&child_path, &format!("{wire}/{name}"), m)?;
        }
    } else {
        // Symlinks, sockets, devices, FIFOs.
        m.skipped.push(path.to_path_buf());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_directories_and_skips_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join("src/empty")).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("src/main.rs"), b"fn main() {}").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", root.join("link")).unwrap();
        let m = build_manifest(&[root]).unwrap();
        let paths: Vec<_> = m.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "proj",
                "proj/a.txt",
                "proj/src",
                "proj/src/empty",
                "proj/src/main.rs"
            ]
        );
        assert_eq!(m.total_bytes(), 17);
        assert_eq!(m.file_count(), 2);
        #[cfg(unix)]
        assert_eq!(m.skipped.len(), 1);
    }

    #[test]
    fn duplicate_roots_rejected() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::write(a.path().join("x"), b"1").unwrap();
        std::fs::write(b.path().join("x"), b"2").unwrap();
        assert!(build_manifest(&[a.path().join("x"), b.path().join("x")]).is_err());
    }

    #[test]
    fn missing_path_is_error() {
        assert!(build_manifest(&[PathBuf::from("/definitely/not/here")]).is_err());
    }
}
