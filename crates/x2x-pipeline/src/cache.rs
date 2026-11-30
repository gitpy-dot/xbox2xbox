// Ported from VIctory-7900XTX `victory-pipeline::cache`
// (GPL-3.0-or-later), then hardened with unambiguous key framing, repeated
// outside-repo checks, file sync and deterministic concurrent publication.
// Upstream copyright holders retain their rights.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use x2x_core::ensure_outside_repo;

use crate::Converter;

const KEY_DOMAIN: &[u8] = b"x2x-pipeline-cache-v1\0";
const STAGING_ATTEMPTS: u64 = 128;

/// Identifies one conversion result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey(blake3::Hash);

impl CacheKey {
    /// Hashes the converter identity, version and input bytes.
    ///
    /// Domain separation and length prefixes make the framing unambiguous even
    /// when converter ids contain NUL bytes or one input is a prefix of another.
    pub fn new(converter: &dyn Converter, input: &[u8]) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(KEY_DOMAIN);
        hasher.update(&(converter.id().len() as u64).to_le_bytes());
        hasher.update(converter.id().as_bytes());
        hasher.update(&converter.version().to_le_bytes());
        hasher.update(&(input.len() as u64).to_le_bytes());
        hasher.update(input);
        Self(hasher.finalize())
    }

    /// Lower-case hexadecimal BLAKE3 digest.
    pub fn to_hex(&self) -> String {
        self.0.to_hex().to_string()
    }
}

/// Content-addressed store under the user's cache directory.
#[derive(Debug, Clone)]
pub struct Cache {
    root: PathBuf,
}

impl Cache {
    /// Opens (creating) a cache at `root`. Refuses locations inside the repo.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        ensure_outside_repo(&root).context("refusing cache root inside the source tree")?;
        fs::create_dir_all(&root)
            .with_context(|| format!("creating cache root {}", root.display()))?;
        // Check again after creation: a path that did not exist at the first
        // check may have been introduced as a link by another process.
        ensure_outside_repo(&root).context("refusing resolved cache root")?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Two-level sharded path for a key: `<root>/<first two hex>/<remaining>`.
    pub fn path_for(&self, key: &CacheKey) -> PathBuf {
        let hex = key.to_hex();
        self.root.join(&hex[..2]).join(&hex[2..])
    }

    /// Returns the cached output for `input`, converting it first if needed.
    ///
    /// The converter contract requires deterministic output. Concurrent writers
    /// for the same key therefore publish identical bytes; a competing complete
    /// file is accepted, while a conflicting non-file destination is an error.
    pub fn get_or_convert(&self, converter: &dyn Converter, input: &[u8]) -> Result<PathBuf> {
        let key = CacheKey::new(converter, input);
        let path = self.path_for(&key);
        ensure_outside_repo(&path).context("refusing cache destination inside the source tree")?;
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                tracing::trace!(converter = converter.id(), key = %key.to_hex(), "cache hit");
                return Ok(path);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("checking cache destination {}", path.display()));
            }
        }

        let output = converter
            .convert(input)
            .with_context(|| format!("converter {} v{}", converter.id(), converter.version()))?;
        let dir = path.parent().expect("hashed path has a parent");
        ensure_outside_repo(&path).context("refusing cache destination before creation")?;
        fs::create_dir_all(dir)
            .with_context(|| format!("creating cache shard {}", dir.display()))?;
        ensure_outside_repo(&path).context("refusing resolved cache destination")?;
        write_and_publish(&path, &output, |_| {})?;
        Ok(path)
    }
}

/// Writes a complete staging file, syncs it, then atomically publishes it.
///
/// `before_publish` runs only after the staging file is complete and synced. It
/// exists so the atomic-publication invariant can be tested without timing a
/// large write; production callers pass a no-op.
fn write_and_publish(
    path: &Path,
    output: &[u8],
    before_publish: impl FnOnce(&Path),
) -> io::Result<()> {
    let dir = path.parent().expect("hashed path has a parent");
    let (staging, mut file) = tempfile_in(dir)?;
    let result = (|| {
        file.write_all(output)?;
        file.sync_all()?;
        drop(file);
        before_publish(&staging);
        publish(path, &staging, output)
    })();
    // On successful publication the staging path normally no longer exists.
    // When an identical concurrent winner was accepted, this removes our copy.
    let _ = fs::remove_file(&staging);
    result
}

/// Atomically moves a staged file into place without replacing a destination.
///
/// A hard link publishes the already-synced inode atomically and, unlike a
/// Windows rename, cannot overwrite a competing file. If another deterministic
/// writer won the race, accept its file only when the bytes are identical;
/// never replace a conflicting file or a directory. The caller removes the
/// staging path after this function returns.
fn publish(path: &Path, staging: &Path, output: &[u8]) -> io::Result<()> {
    match fs::hard_link(staging, path) {
        Ok(()) => {
            let _ = fs::remove_file(staging);
            sync_parent_best_effort(path);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => match fs::read(path) {
            Ok(existing) if existing == output => Ok(()),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "a conflicting cache file appeared for a deterministic key",
            )),
            Err(read_error) if read_error.kind() == io::ErrorKind::IsADirectory => Err(error),
            Err(read_error) => Err(read_error),
        },
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn sync_parent_best_effort(path: &Path) {
    if let Some(parent) = path.parent()
        && let Ok(directory) = File::open(parent)
    {
        let _ = directory.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_best_effort(_path: &Path) {}

fn tempfile_in(dir: &Path) -> io::Result<(PathBuf, File)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    create_tempfile_in(dir, &COUNTER)
}

fn create_tempfile_in(dir: &Path, counter: &AtomicU64) -> io::Result<(PathBuf, File)> {
    // An interrupted writer can leave a file behind, and process IDs are
    // reused. Keep it intact and try a new name rather than failing a miss.
    for _ in 0..STAGING_ATTEMPTS {
        let number = counter.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".tmp-{}-{number}", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a unique cache staging file after 128 attempts",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use std::sync::{Arc, Barrier};
    use tempfile::TempDir;

    struct TestConverter {
        id: &'static str,
        version: u32,
        fail: bool,
        runs: AtomicUsize,
    }

    impl TestConverter {
        fn new(id: &'static str, version: u32) -> Self {
            Self {
                id,
                version,
                fail: false,
                runs: AtomicUsize::new(0),
            }
        }
    }

    impl Converter for TestConverter {
        fn id(&self) -> &'static str {
            self.id
        }

        fn version(&self) -> u32 {
            self.version
        }

        fn convert(&self, input: &[u8]) -> Result<Vec<u8>> {
            self.runs.fetch_add(1, Ordering::Relaxed);
            if self.fail {
                anyhow::bail!("synthetic converter failure");
            }
            Ok(input.to_ascii_uppercase())
        }
    }

    fn converter(version: u32) -> TestConverter {
        TestConverter::new("test.upper", version)
    }

    #[test]
    fn converts_once_then_hits() {
        let tmp = TempDir::new().unwrap();
        let cache = Cache::open(tmp.path().join("cache")).unwrap();
        let conv = converter(1);
        let first = cache.get_or_convert(&conv, b"abc").unwrap();
        let second = cache.get_or_convert(&conv, b"abc").unwrap();
        assert_eq!(first, second);
        assert_eq!(fs::read(&first).unwrap(), b"ABC");
        assert_eq!(conv.runs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn converter_failure_leaves_no_staging_or_final_file() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("cache");
        let cache = Cache::open(&root).unwrap();
        let mut conv = converter(1);
        conv.fail = true;
        assert!(cache.get_or_convert(&conv, b"abc").is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        assert_eq!(conv.runs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn failed_publication_removes_the_staging_file() {
        let tmp = TempDir::new().unwrap();
        let cache = Cache::open(tmp.path().join("cache")).unwrap();
        let conv = converter(1);
        let path = cache.path_for(&CacheKey::new(&conv, b"abc"));
        fs::create_dir_all(&path).unwrap();

        assert!(cache.get_or_convert(&conv, b"abc").is_err());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn final_file_is_absent_until_staging_is_complete() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("cache").join("result");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let output = b"complete output".to_vec();
        let (staging_sender, staging_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let writer = std::thread::spawn({
            let path = path.clone();
            let output = output.clone();
            move || {
                write_and_publish(&path, &output, |staging| {
                    staging_sender.send(staging.to_path_buf()).unwrap();
                    release_receiver.recv().unwrap();
                })
                .unwrap();
            }
        });

        let staging = staging_receiver.recv().unwrap();
        assert!(staging.is_file());
        assert_eq!(fs::read(&staging).unwrap(), output);
        assert!(
            !path.exists(),
            "rename happened before staging was complete"
        );
        release_sender.send(()).unwrap();
        writer.join().unwrap();
        assert_eq!(fs::read(&path).unwrap(), output);
        assert!(!staging.exists());
    }

    #[test]
    fn concurrent_writers_publish_one_complete_file() {
        let tmp = TempDir::new().unwrap();
        let cache = Cache::open(tmp.path().join("cache")).unwrap();
        let conv = Arc::new(converter(1));
        let barrier = Arc::new(Barrier::new(8));
        let mut writers = Vec::new();
        for _ in 0..8 {
            let cache = cache.clone();
            let conv = Arc::clone(&conv);
            let barrier = Arc::clone(&barrier);
            writers.push(std::thread::spawn(move || {
                barrier.wait();
                cache.get_or_convert(&*conv, b"concurrent").unwrap()
            }));
        }
        let mut result = None;
        for writer in writers {
            let path = writer.join().unwrap();
            if let Some(first) = &result {
                assert_eq!(&path, first);
            } else {
                result = Some(path);
            }
        }
        let path = result.unwrap();
        assert_eq!(fs::read(path).unwrap(), b"CONCURRENT");
        assert!(conv.runs.load(Ordering::Relaxed) >= 1);
    }

    #[test]
    fn conflicting_published_bytes_are_rejected() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("result");
        fs::write(&path, b"other").unwrap();
        let staging = tmp.path().join("staging");
        fs::write(&staging, b"wanted").unwrap();
        let error = publish(&path, &staging, b"wanted").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"other");
        assert!(staging.exists());
    }

    #[test]
    fn staging_retries_collisions_without_changing_existing_files() {
        let dir = TempDir::new().unwrap();
        let counter = AtomicU64::new(0);
        for number in 0..2 {
            fs::write(
                dir.path()
                    .join(format!(".tmp-{}-{number}", std::process::id())),
                b"stale",
            )
            .unwrap();
        }

        let (path, mut file) = create_tempfile_in(dir.path(), &counter).unwrap();
        file.write_all(b"fresh").unwrap();
        drop(file);
        assert_eq!(
            path.file_name().unwrap(),
            format!(".tmp-{}-2", std::process::id()).as_str()
        );
        assert_eq!(fs::read(&path).unwrap(), b"fresh");
        for number in 0..2 {
            assert_eq!(
                fs::read(
                    dir.path()
                        .join(format!(".tmp-{}-{number}", std::process::id()))
                )
                .unwrap(),
                b"stale"
            );
        }
        assert_eq!(counter.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn staging_collision_retries_are_bounded() {
        let dir = TempDir::new().unwrap();
        let counter = AtomicU64::new(0);
        for number in 0..STAGING_ATTEMPTS {
            fs::write(
                dir.path()
                    .join(format!(".tmp-{}-{number}", std::process::id())),
                b"stale",
            )
            .unwrap();
        }

        let error = create_tempfile_in(dir.path(), &counter).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(counter.load(Ordering::Relaxed), STAGING_ATTEMPTS);
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count() as u64,
            STAGING_ATTEMPTS
        );
    }

    #[test]
    fn staging_does_not_retry_other_io_errors() {
        let dir = TempDir::new().unwrap();
        let counter = AtomicU64::new(0);
        let missing = dir.path().join("missing");

        let error = create_tempfile_in(&missing, &counter).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(counter.load(Ordering::Relaxed), 1);
        assert!(!missing.exists());
    }

    #[test]
    fn keys_are_deterministic_and_separate_every_input() {
        let conv = converter(7);
        let key = CacheKey::new(&conv, b"input");
        assert_eq!(key, CacheKey::new(&conv, b"input"));
        assert_eq!(key.to_hex().len(), 64);
        assert!(key.to_hex().bytes().all(|byte| byte.is_ascii_hexdigit()));

        let mut keys = vec![
            key,
            CacheKey::new(&conv, b"inpu"),
            CacheKey::new(&conv, b"input\0"),
            CacheKey::new(&converter(8), b"input"),
            CacheKey::new(&TestConverter::new("test.upper\0", 7), b"input"),
            CacheKey::new(&TestConverter::new("test", 7), b".upper"),
        ];
        for i in 0..keys.len() {
            for j in i + 1..keys.len() {
                assert_ne!(keys[i], keys[j], "key collision between {i} and {j}");
            }
        }
        keys.sort_by_key(|key| key.to_hex());
        keys.dedup();
        assert_eq!(keys.len(), 6);
    }

    #[test]
    fn path_is_sharded_and_stable() {
        let tmp = TempDir::new().unwrap();
        let cache = Cache::open(tmp.path().join("cache")).unwrap();
        let conv = converter(1);
        let key = CacheKey::new(&conv, b"x");
        let hex = key.to_hex();
        assert_eq!(cache.root(), tmp.path().join("cache"));
        assert_eq!(
            cache.path_for(&key),
            tmp.path().join("cache").join(&hex[..2]).join(&hex[2..])
        );
    }

    #[test]
    fn version_bump_invalidates() {
        let v1 = converter(1);
        let v2 = converter(2);
        assert_ne!(CacheKey::new(&v1, b"x"), CacheKey::new(&v2, b"x"));
    }

    #[test]
    fn refuses_cache_inside_repo() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("cache");
        assert!(Cache::open(inside).is_err());
        let normalized = Path::new(env!("CARGO_MANIFEST_DIR")).join("../x2x-pipeline/cache");
        assert!(Cache::open(normalized).is_err());
    }

    #[test]
    fn refuses_other_source_clones_by_marker() {
        let tmp = TempDir::new().unwrap();
        let clone = tmp.path().join("clone");
        fs::create_dir_all(&clone).unwrap();
        fs::write(clone.join(x2x_core::policy::ROOT_MARKER), b"synthetic").unwrap();
        assert!(Cache::open(clone.join("new/cache")).is_err());
    }

    #[test]
    fn destination_link_into_repo_is_refused() {
        let tmp = TempDir::new().unwrap();
        let cache = Cache::open(tmp.path().join("cache")).unwrap();
        let conv = converter(1);
        let path = cache.path_for(&CacheKey::new(&conv, b"linked"));
        let parent = path.parent().unwrap();
        #[cfg(windows)]
        let result = std::os::windows::fs::symlink_dir(env!("CARGO_MANIFEST_DIR"), parent);
        #[cfg(unix)]
        let result = std::os::unix::fs::symlink(env!("CARGO_MANIFEST_DIR"), parent);
        if let Err(error) = result {
            println!("symlink unavailable ({error}); skipped");
            return;
        }
        assert!(cache.get_or_convert(&conv, b"linked").is_err());
        assert_eq!(conv.runs.load(Ordering::Relaxed), 0);
    }
}
