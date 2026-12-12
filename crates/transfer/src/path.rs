//! Validation of untrusted relative paths received from peers.
//!
//! Wire paths use `/` as the only separator. A path is rejected when any
//! component is empty, `.` or `..`, contains a NUL/control character or a
//! backslash, or (on Windows, or when `strict` is requested) uses characters
//! or reserved device names that Windows interprets specially. Absolute
//! paths, drive prefixes and UNC paths are therefore impossible to express.

use std::path::{Path, PathBuf};

use crate::TransferError;

pub const MAX_COMPONENT_BYTES: usize = 255;
pub const MAX_PATH_BYTES: usize = 4096;
pub const MAX_DEPTH: usize = 64;

/// A validated relative path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(Vec<String>);

impl RelPath {
    pub fn components(&self) -> &[String] {
        &self.0
    }

    pub fn root(&self) -> &str {
        &self.0[0]
    }

    /// Replace the first component (used for conflict renaming).
    pub fn with_root(&self, root: &str) -> Self {
        let mut c = self.0.clone();
        c[0] = root.to_string();
        Self(c)
    }

    pub fn to_path(&self, base: &Path) -> PathBuf {
        let mut p = base.to_path_buf();
        for c in &self.0 {
            p.push(c);
        }
        p
    }

    pub fn parent(&self) -> Option<Self> {
        (self.0.len() > 1).then(|| Self(self.0[..self.0.len() - 1].to_vec()))
    }

    pub fn to_wire(&self) -> String {
        self.0.join("/")
    }
}

impl std::fmt::Display for RelPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_wire())
    }
}

fn unsafe_path(path: &str, reason: &'static str) -> TransferError {
    TransferError::UnsafePath {
        path: path.chars().take(200).collect(),
        reason,
    }
}

/// Validate a wire path with the rules of the current platform.
pub fn sanitize(path: &str) -> Result<RelPath, TransferError> {
    sanitize_with(path, cfg!(windows))
}

/// Validate a wire path; `strict` additionally applies Windows naming rules.
pub fn sanitize_with(path: &str, strict: bool) -> Result<RelPath, TransferError> {
    if path.is_empty() {
        return Err(unsafe_path(path, "empty path"));
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(unsafe_path(path, "path too long"));
    }
    let mut out = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() {
            return Err(unsafe_path(path, "empty component or absolute path"));
        }
        if comp == "." || comp == ".." {
            return Err(unsafe_path(path, "relative traversal component"));
        }
        if comp.len() > MAX_COMPONENT_BYTES {
            return Err(unsafe_path(path, "component too long"));
        }
        if comp.chars().any(|c| c.is_control() || c == '\\') {
            return Err(unsafe_path(path, "control character or backslash"));
        }
        if strict {
            check_windows_component(path, comp)?;
        }
        out.push(comp.to_string());
    }
    if out.len() > MAX_DEPTH {
        return Err(unsafe_path(path, "too deeply nested"));
    }
    if out[0] == crate::PARTIAL_DIR {
        return Err(unsafe_path(path, "reserved name"));
    }
    Ok(RelPath(out))
}

fn check_windows_component(path: &str, comp: &str) -> Result<(), TransferError> {
    if comp
        .chars()
        .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return Err(unsafe_path(path, "character not allowed on Windows"));
    }
    if comp.ends_with('.') || comp.ends_with(' ') {
        return Err(unsafe_path(path, "trailing dot or space"));
    }
    let stem = comp
        .split('.')
        .next()
        .unwrap_or(comp)
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        return Err(unsafe_path(path, "reserved Windows device name"));
    }
    Ok(())
}

/// Create `rel` (a directory path) below `root`, refusing to traverse
/// symbolic links or non-directories. `root` itself is created if missing.
pub fn create_dir_safe(root: &Path, rel: &RelPath) -> Result<PathBuf, TransferError> {
    std::fs::create_dir_all(root).map_err(|e| TransferError::io(root, e))?;
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        ensure_real_dir(&cur)?;
    }
    Ok(cur)
}

fn ensure_real_dir(p: &Path) -> Result<(), TransferError> {
    for _ in 0..2 {
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.file_type().is_dir() => return Ok(()),
            Ok(_) => {
                return Err(TransferError::UnsafePath {
                    path: p.display().to_string(),
                    reason: "exists and is not a directory (or is a symlink)",
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::fs::create_dir(p) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(TransferError::io(p, e)),
            },
            Err(e) => return Err(TransferError::io(p, e)),
        }
    }
    Err(TransferError::io(
        p,
        std::io::Error::other("directory creation race"),
    ))
}

/// Does anything (including a dangling symlink) exist at `p`?
pub fn exists_no_follow(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// Pick a non-existing name in `dir` for `name`: `name`, `name (1)`, ...
/// For files the counter goes before the extension: `a (1).txt`.
pub fn unique_name(dir: &Path, name: &str, is_file: bool, taken: &dyn Fn(&str) -> bool) -> String {
    if !exists_no_follow(&dir.join(name)) && !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match (is_file, name.rfind('.')) {
        (true, Some(i)) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 1..10_000u32 {
        let candidate = format!("{stem} ({n}){ext}");
        if !exists_no_follow(&dir.join(&candidate)) && !taken(&candidate) {
            return candidate;
        }
    }
    // Practically unreachable; fall back to a random-ish unique suffix.
    format!("{stem} ({}){ext}", noosync_core::util::now_unix())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_paths() {
        let p = sanitize_with("photos/2024/a b.jpg", true).unwrap();
        assert_eq!(p.components().len(), 3);
        assert_eq!(p.to_wire(), "photos/2024/a b.jpg");
        assert!(sanitize_with("ünïcødé/文件.txt", true).is_ok());
    }

    #[test]
    fn rejects_traversal_and_absolute() {
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a/./b",
            "a//b",
            "a/",
            "..",
            ".",
            "a\\..\\b",
            "C:\\x",
            "a\0b",
            "a\nb",
            ".noosync-partial/x",
        ] {
            assert!(
                sanitize_with(bad, false).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn windows_rules_in_strict_mode() {
        for bad in [
            "C:/x", "a/CON", "nul.txt", "com1", "LPT9.log", "x?.txt", "dir./a", "a ",
        ] {
            assert!(
                sanitize_with(bad, true).is_err(),
                "{bad:?} should be rejected"
            );
        }
        assert!(sanitize_with("COM10", true).is_ok());
        assert!(sanitize_with("console.txt", true).is_ok());
        // Allowed on Unix receivers:
        assert!(sanitize_with("what?.txt", false).is_ok());
    }

    #[test]
    fn limits() {
        let long = "a".repeat(256);
        assert!(sanitize_with(&long, false).is_err());
        let deep = vec!["d"; 65].join("/");
        assert!(sanitize_with(&deep, false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn create_dir_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("evil")).unwrap();
        let rel = sanitize_with("evil/sub", false).unwrap();
        assert!(create_dir_safe(dir.path(), &rel).is_err());
        assert!(!outside.path().join("sub").exists());
        let ok = sanitize_with("good/sub", false).unwrap();
        assert!(create_dir_safe(dir.path(), &ok).unwrap().is_dir());
    }

    #[test]
    fn unique_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"").unwrap();
        std::fs::write(dir.path().join("a (1).txt"), b"").unwrap();
        assert_eq!(
            unique_name(dir.path(), "a.txt", true, &|_| false),
            "a (2).txt"
        );
        assert_eq!(unique_name(dir.path(), "b.txt", true, &|_| false), "b.txt");
        std::fs::create_dir(dir.path().join("d.v1")).unwrap();
        assert_eq!(
            unique_name(dir.path(), "d.v1", false, &|_| false),
            "d.v1 (1)"
        );
        assert_eq!(unique_name(dir.path(), "x", false, &|n| n == "x"), "x (1)");
    }
}
