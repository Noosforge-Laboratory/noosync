//! `tracing` initialisation shared by binaries.
//!
//! The agent also writes its log to `<data>/logs/noosyncd.log`, rotated by
//! size so a long-running install never fills the disk: when the file passes
//! [`RotatingFile::max_bytes`] it becomes `noosyncd.log.1`, the older ones
//! shift up, and the oldest beyond `keep` is deleted.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use tracing_subscriber::{
    EnvFilter, fmt::MakeWriter, layer::SubscriberExt, util::SubscriberInitExt,
};

/// Default size at which the log file is rotated.
pub const DEFAULT_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// Default number of rotated files kept besides the current one.
pub const DEFAULT_KEEP: usize = 5;

fn filter(default_filter: &str) -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter))
}

/// Initialise logging to stderr. `RUST_LOG` overrides `default_filter`.
/// Calling it more than once is harmless.
pub fn init(default_filter: &str) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter(default_filter))
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}

/// Initialise logging to stderr and to a size-rotated file `dir/name`.
/// If the file cannot be opened, logs go to stderr only and the error is
/// returned (after logging is set up, so the caller can report it).
pub fn init_with_file(default_filter: &str, dir: &Path, name: &str) -> io::Result<PathBuf> {
    let file = RotatingFile::open(dir, name, DEFAULT_MAX_BYTES, DEFAULT_KEEP);
    // On Windows the agent starts hidden with stderr redirected to a file
    // that nothing rotates; the rotated file replaces it there. A console
    // (or the journal on Linux) still gets everything.
    let to_stderr = cfg!(not(windows)) || std::io::IsTerminal::is_terminal(&std::io::stderr());
    let stderr_layer = to_stderr.then(|| {
        tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_target(false)
    });
    match file {
        Ok(f) => {
            let path = f.path();
            let file_layer = tracing_subscriber::fmt::layer()
                .with_writer(SharedFile(Arc::new(Mutex::new(f))))
                .with_ansi(false)
                .with_target(false);
            let _ = tracing_subscriber::registry()
                .with(filter(default_filter))
                .with(stderr_layer)
                .with(file_layer)
                .try_init();
            Ok(path)
        }
        Err(e) => {
            let _ = tracing_subscriber::registry()
                .with(filter(default_filter))
                .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
                .try_init();
            Err(e)
        }
    }
}

/// The last `max_lines` lines of the current log file and its previous
/// rotation, oldest first. Used by `noosync diag`.
pub fn tail(dir: &Path, name: &str, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for p in [dir.join(format!("{name}.1")), dir.join(name)] {
        if let Ok(text) = fs::read(&p) {
            lines.extend(String::from_utf8_lossy(&text).lines().map(str::to_owned));
        }
    }
    let skip = lines.len().saturating_sub(max_lines);
    lines.split_off(skip)
}

/// A log file that rotates itself by size.
#[derive(Debug)]
pub struct RotatingFile {
    dir: PathBuf,
    name: String,
    max_bytes: u64,
    keep: usize,
    file: File,
    written: u64,
}

impl RotatingFile {
    pub fn open(dir: &Path, name: &str, max_bytes: u64, keep: usize) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let path = dir.join(name);
        let file = open_append(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            dir: dir.to_path_buf(),
            name: name.to_owned(),
            max_bytes: max_bytes.max(1024),
            keep,
            file,
            written,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(&self.name)
    }

    fn rotated(&self, n: usize) -> PathBuf {
        self.dir.join(format!("{}.{n}", self.name))
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.file.flush()?;
        if self.keep == 0 {
            self.file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(self.path())?;
            self.written = 0;
            return Ok(());
        }
        let _ = fs::remove_file(self.rotated(self.keep));
        for n in (1..self.keep).rev() {
            let from = self.rotated(n);
            if from.exists() {
                fs::rename(&from, self.rotated(n + 1))?;
            }
        }
        // On Windows the open handle must be closed before the rename; open a
        // placeholder first so `self.file` always holds a valid handle.
        let placeholder = open_append(&self.dir.join(format!("{}.rotating", self.name)))?;
        drop(std::mem::replace(&mut self.file, placeholder));
        fs::rename(self.path(), self.rotated(1))?;
        self.file = open_append(&self.path())?;
        let _ = fs::remove_file(self.dir.join(format!("{}.rotating", self.name)));
        self.written = 0;
        Ok(())
    }
}

/// Open for appending; new files are readable by the owner only (logs name
/// devices, addresses and files).
fn open_append(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written > 0 && self.written + buf.len() as u64 > self.max_bytes {
            // A failed rotation must not stop logging: keep appending.
            let _ = self.rotate();
        }
        let n = self.file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[derive(Clone)]
struct SharedFile(Arc<Mutex<RotatingFile>>);

struct SharedFileGuard<'a>(&'a Mutex<RotatingFile>);

impl Write for SharedFileGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.0.lock() {
            Ok(mut f) => f.write(buf),
            // A writer that panicked mid-line: drop the line, keep the process.
            Err(_) => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.0.lock() {
            Ok(mut f) => f.flush(),
            Err(_) => Ok(()),
        }
    }
}

impl<'a> MakeWriter<'a> for SharedFile {
    type Writer = SharedFileGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        SharedFileGuard(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_by_size_and_keeps_only_the_newest() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut f = RotatingFile::open(dir.path(), "a.log", 1024, 2)?;
        let line = [b'x'; 100];
        for _ in 0..60 {
            f.write_all(&line)?;
        }
        f.flush()?;
        let size = |p: PathBuf| fs::metadata(p).map(|m| m.len());
        assert!(size(dir.path().join("a.log"))? <= 1024);
        assert!(size(dir.path().join("a.log.1"))? <= 1024);
        assert!(dir.path().join("a.log.2").exists());
        assert!(!dir.path().join("a.log.3").exists());
        assert!(!dir.path().join("a.log.rotating").exists());
        Ok(())
    }

    #[test]
    fn reopening_continues_the_size_count() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        {
            let mut f = RotatingFile::open(dir.path(), "b.log", 1024, 1)?;
            f.write_all(&[b'y'; 900])?;
        }
        let mut f = RotatingFile::open(dir.path(), "b.log", 1024, 1)?;
        f.write_all(&[b'z'; 200])?;
        assert!(dir.path().join("b.log.1").exists());
        Ok(())
    }

    #[test]
    fn tail_reads_across_the_rotation() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("c.log.1"), "one\ntwo\n")?;
        fs::write(dir.path().join("c.log"), "three\n")?;
        assert_eq!(tail(dir.path(), "c.log", 2), vec!["two", "three"]);
        Ok(())
    }
}
