//! Atomic publication of prepared images outside the source tree.
//!
//! Adapted from VIctory-7900XTX's `victory-loader/src/publish.rs` under
//! GPL-3.0-or-later.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` only when `path` does not already have exactly those bytes.
///
/// A unique sibling staging file is fully written and synced before rename.
/// The caller is responsible for checking the repository boundary first.
pub(crate) fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Ok(current) = std::fs::read(path)
        && current == bytes
    {
        return Ok(());
    }

    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("no parent directory"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("prepared image path is not UTF-8"))?;
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let staging = parent.join(format!(".{name}.{}-{serial}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .with_context(|| format!("creating {}", staging.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("writing {}", staging.display()))?;
    drop(file);

    match std::fs::rename(&staging, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            // Another publisher may have won the race. Its complete file is
            // usable when it has the same content. Do not key this on the
            // platform-specific error kind: Windows can report access denied
            // rather than already-exists when a destination is present.
            if std::fs::read(path).ok().as_deref() == Some(bytes) {
                Ok(())
            } else {
                Err(error).with_context(|| format!("publishing {}", path.display()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_bytes_are_not_republished() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.dll");
        write_if_changed(&path, b"synthetic prepared image").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        write_if_changed(&path, b"synthetic prepared image").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"synthetic prepared image");
    }
}
