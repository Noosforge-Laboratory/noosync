//! Receiver-side policy: limits a user can set on what they accept.
//!
//! Applied to the *offer* before the consent prompt, so a refused transfer
//! never writes anything. The sender's declared sizes are enforced later by
//! the receiver itself (a file can never grow past its declared size), so
//! checking the manifest is sufficient.

use crate::{EntryKind, LocalEntry, TransferError};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceivePolicy {
    /// Largest single file in bytes; `0` = unlimited.
    pub max_file_size: u64,
    /// Largest transfer in bytes; `0` = unlimited.
    pub max_transfer_size: u64,
    /// Lower-case extensions without the dot.
    pub blocked_extensions: Vec<String>,
}

impl ReceivePolicy {
    pub fn check(&self, entries: &[LocalEntry]) -> Result<(), TransferError> {
        let mut total: u64 = 0;
        for e in entries.iter().filter(|e| e.kind == EntryKind::File) {
            total = total.saturating_add(e.size);
            if self.max_file_size > 0 && e.size > self.max_file_size {
                return Err(TransferError::Policy(format!(
                    "{} is {} bytes; the limit is {} bytes per file",
                    e.path, e.size, self.max_file_size
                )));
            }
            if let Some(ext) = extension(&e.path) {
                if self.blocked_extensions.contains(&ext) {
                    return Err(TransferError::Policy(format!(
                        "{}: .{ext} files are not accepted",
                        e.path
                    )));
                }
            }
        }
        if self.max_transfer_size > 0 && total > self.max_transfer_size {
            return Err(TransferError::Policy(format!(
                "transfer is {total} bytes; the limit is {} bytes",
                self.max_transfer_size
            )));
        }
        Ok(())
    }
}

/// Last extension of the final path component, lower-cased. Trailing dots
/// and spaces are ignored (Windows strips them, so `x.exe.` would be `x.exe`).
fn extension(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?.trim_end_matches(['.', ' ']);
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn file(path: &str, size: u64) -> LocalEntry {
        LocalEntry {
            path: path.into(),
            kind: EntryKind::File,
            size,
            modified_unix: 0,
            local: PathBuf::new(),
        }
    }

    #[test]
    fn default_allows_everything() {
        let p = ReceivePolicy::default();
        assert!(
            p.check(&[file("a.exe", u64::MAX / 2), file("b", 1)])
                .is_ok()
        );
    }

    #[test]
    fn per_file_and_total_limits() {
        let p = ReceivePolicy {
            max_file_size: 100,
            max_transfer_size: 150,
            ..Default::default()
        };
        assert!(p.check(&[file("a", 100), file("b", 50)]).is_ok());
        assert!(matches!(
            p.check(&[file("a", 101)]),
            Err(TransferError::Policy(_))
        ));
        assert!(matches!(
            p.check(&[file("a", 100), file("b", 51)]),
            Err(TransferError::Policy(_))
        ));
        let dir = LocalEntry {
            kind: EntryKind::Directory,
            ..file("d", 10_000)
        };
        assert!(p.check(&[dir]).is_ok(), "directories have no size");
    }

    #[test]
    fn blocked_extensions_are_case_insensitive_and_strip_trailing_dots() {
        let p = ReceivePolicy {
            blocked_extensions: vec!["exe".into(), "bat".into()],
            ..Default::default()
        };
        for bad in [
            "x.exe",
            "dir/SETUP.EXE",
            "a/b.tar.Bat",
            "evil.exe.",
            "evil.exe ",
        ] {
            let err = p.check(&[file(bad, 1)]);
            assert!(matches!(err, Err(TransferError::Policy(_))), "{bad}");
            assert_eq!(
                err.map_err(|e| e.code()).err(),
                Some(crate::ErrorCode::Policy)
            );
        }
        for ok in ["exe", ".exe", "notes.txt", "exe/readme", "x.exes"] {
            assert!(p.check(&[file(ok, 1)]).is_ok(), "{ok}");
        }
    }
}
