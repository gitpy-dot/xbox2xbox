//! Translation-cache keying, entry codec and conservative file storage.
//!
//! Contract ported from VIctory-7900XTX's `victory-gpu::shader_cache` under
//! GPL-3.0-or-later. Container identity is supplied by the caller as a 32-byte
//! digest: this crate adds no hashing dependency and never reads title files.
//! A changed translator build is reported as stale, never silently reused.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{GpuError, Result};

const MAGIC: &[u8; 8] = b"X2XCACH1";
const ENTRY_VERSION: u32 = 1;
const ENTRY_OVERHEAD: usize = 8 + 4 + 84 + 4 + 8;
const MAX_ENTRY_BYTES: usize = 64 * 1024 * 1024;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMode {
    TranslatorBuild,
    Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheKey {
    pub container: [u8; 32],
    pub translator_version: u32,
    pub translator_build: [u8; 32],
    pub host_wave: u32,
    pub view_limit: u32,
    pub rdna_float: bool,
    pub entry_format: u32,
    pub mode: KeyMode,
}

impl CacheKey {
    pub fn encode(self) -> [u8; 84] {
        let mut out = [0; 84];
        out[..32].copy_from_slice(&self.container);
        out[32..36].copy_from_slice(&self.translator_version.to_le_bytes());
        out[36..68].copy_from_slice(&self.translator_build);
        out[68..72].copy_from_slice(&self.host_wave.to_le_bytes());
        out[72..76].copy_from_slice(&self.view_limit.to_le_bytes());
        out[76] = u8::from(self.rdna_float);
        out[77] = match self.mode {
            KeyMode::TranslatorBuild => 1,
            KeyMode::Source => 2,
        };
        out[78..80].copy_from_slice(&0u16.to_le_bytes());
        out[80..84].copy_from_slice(&self.entry_format.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 84 || bytes[78..80] != [0, 0] || !matches!(bytes[77], 1 | 2) {
            return Err(GpuError::Malformed("cache key"));
        }
        let mut container = [0; 32];
        container.copy_from_slice(&bytes[..32]);
        let mut build = [0; 32];
        build.copy_from_slice(&bytes[36..68]);
        Ok(Self {
            container,
            translator_version: u32::from_le_bytes(
                bytes[32..36]
                    .try_into()
                    .map_err(|_| GpuError::Malformed("cache key"))?,
            ),
            translator_build: build,
            host_wave: u32::from_le_bytes(
                bytes[68..72]
                    .try_into()
                    .map_err(|_| GpuError::Malformed("cache key"))?,
            ),
            view_limit: u32::from_le_bytes(
                bytes[72..76]
                    .try_into()
                    .map_err(|_| GpuError::Malformed("cache key"))?,
            ),
            rdna_float: match bytes[76] {
                0 => false,
                1 => true,
                _ => return Err(GpuError::Malformed("cache key")),
            },
            mode: if bytes[77] == 1 {
                KeyMode::TranslatorBuild
            } else {
                KeyMode::Source
            },
            entry_format: u32::from_le_bytes(
                bytes[80..84]
                    .try_into()
                    .map_err(|_| GpuError::Malformed("cache key"))?,
            ),
        })
    }

    pub fn file_name(self) -> String {
        let bytes = self.encode();
        let mut name = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            use std::fmt::Write as _;
            let _ = write!(name, "{byte:02x}");
        }
        name
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub key: CacheKey,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Hit(CacheEntry),
    Miss,
    Corrupt,
    Stale(CacheEntry),
}

fn checksum(bytes: &[u8]) -> u64 {
    // FNV-1a detects accidental edits; it is not represented as authentication.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

impl CacheEntry {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let len = self.bytes.len();
        if len > MAX_ENTRY_BYTES {
            return Err(GpuError::OutOfMemory);
        }
        let mut out = Vec::with_capacity(ENTRY_OVERHEAD + len);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&ENTRY_VERSION.to_le_bytes());
        out.extend_from_slice(&self.key.encode());
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend_from_slice(&self.bytes);
        out.extend_from_slice(&checksum(&out).to_le_bytes());
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_ENTRY_BYTES + ENTRY_OVERHEAD
            || bytes.len() < ENTRY_OVERHEAD
            || &bytes[..8] != MAGIC
        {
            return Err(GpuError::Malformed("cache entry header"));
        }
        let stored = u64::from_le_bytes(
            bytes[bytes.len() - 8..]
                .try_into()
                .map_err(|_| GpuError::Malformed("cache checksum"))?,
        );
        if checksum(&bytes[..bytes.len() - 8]) != stored {
            return Err(GpuError::Malformed("cache checksum"));
        }
        if u32::from_le_bytes(
            bytes[8..12]
                .try_into()
                .map_err(|_| GpuError::Malformed("cache version"))?,
        ) != ENTRY_VERSION
        {
            return Err(GpuError::Unsupported("cache entry version"));
        }
        let key = CacheKey::decode(&bytes[12..96])?;
        let len = u32::from_le_bytes(
            bytes[96..100]
                .try_into()
                .map_err(|_| GpuError::Malformed("cache length"))?,
        ) as usize;
        if bytes.len() - ENTRY_OVERHEAD != len || len > MAX_ENTRY_BYTES {
            return Err(GpuError::Malformed("cache entry length"));
        }
        Ok(Self {
            key,
            bytes: bytes[100..100 + len].to_vec(),
        })
    }
}

pub trait CacheStore: Send + Sync {
    fn read(&self, key: CacheKey) -> Result<Option<Vec<u8>>>;
    fn write(&self, entry: &CacheEntry) -> Result<()>;
}

#[derive(Debug, Clone)]
pub struct FileStore {
    root: PathBuf,
}

impl FileStore {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        reject_source_tree(&root)?;
        if root.exists() && !root.is_dir() {
            return Err(GpuError::InvalidArgument("cache root is not a directory"));
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// Longest-existing-prefix lexical containment check. No path is created here.
fn reject_source_tree(path: &Path) -> Result<()> {
    let mut current = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| GpuError::InvalidArgument("relative cache path"))?
            .join(path)
    };
    loop {
        if current.join(".x2x-root").exists() {
            return Err(GpuError::InvalidArgument(
                "cache must be outside the source tree",
            ));
        }
        if !current.pop() {
            break;
        }
    }
    Ok(())
}

impl CacheStore for FileStore {
    fn read(&self, key: CacheKey) -> Result<Option<Vec<u8>>> {
        let path = self.root.join(key.file_name());
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(GpuError::Malformed("cache read")),
        };
        let len = file
            .metadata()
            .map_err(|_| GpuError::Malformed("cache metadata"))?
            .len();
        if len > (MAX_ENTRY_BYTES + ENTRY_OVERHEAD) as u64 {
            return Err(GpuError::Malformed("cache entry too large"));
        }
        let mut bytes = Vec::with_capacity(len as usize);
        file.read_to_end(&mut bytes)
            .map_err(|_| GpuError::Malformed("cache read"))?;
        Ok(Some(bytes))
    }

    fn write(&self, entry: &CacheEntry) -> Result<()> {
        let bytes = entry.encode()?;
        fs::create_dir_all(&self.root).map_err(|_| GpuError::OutOfMemory)?;
        reject_source_tree(&self.root)?;
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary = self
            .root
            .join(format!(".{}.{}.tmp", std::process::id(), sequence));
        let destination = self.root.join(entry.key.file_name());
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|_| GpuError::OutOfMemory)?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| GpuError::Malformed("cache write"))?;
            drop(file);
            fs::rename(&temporary, &destination).map_err(|_| GpuError::Malformed("cache publish"))
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}

#[derive(Debug, Default)]
pub struct Cache<S: CacheStore> {
    store: S,
}

impl<S: CacheStore> Cache<S> {
    pub const fn new(store: S) -> Self {
        Self { store }
    }

    pub fn lookup(&self, key: CacheKey) -> Result<Lookup> {
        self.lookup_for_build(key, key.translator_build)
    }

    /// Reads a known key and compares its entry build with the current build.
    /// A stale entry is returned for explicit refresh, never used as a hit.
    pub fn lookup_for_build(&self, key: CacheKey, expected_build: [u8; 32]) -> Result<Lookup> {
        let Some(bytes) = self.store.read(key)? else {
            return Ok(Lookup::Miss);
        };
        let entry = match CacheEntry::decode(&bytes) {
            Ok(entry) if entry.key == key => entry,
            Ok(_) => return Ok(Lookup::Corrupt),
            Err(_) => return Ok(Lookup::Corrupt),
        };
        if entry.key.translator_build != expected_build {
            return Ok(Lookup::Stale(entry));
        }
        Ok(Lookup::Hit(entry))
    }

    pub fn insert(&self, entry: CacheEntry) -> Result<()> {
        self.store.write(&entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    fn key() -> CacheKey {
        CacheKey {
            container: [7; 32],
            translator_version: 2,
            translator_build: [9; 32],
            host_wave: 64,
            view_limit: 128,
            rdna_float: true,
            entry_format: 1,
            mode: KeyMode::TranslatorBuild,
        }
    }

    #[derive(Default)]
    struct MemoryStore(Mutex<BTreeMap<[u8; 84], Vec<u8>>>);

    impl Clone for MemoryStore {
        fn clone(&self) -> Self {
            Self(Mutex::new(
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone(),
            ))
        }
    }

    impl CacheStore for MemoryStore {
        fn read(&self, key: CacheKey) -> Result<Option<Vec<u8>>> {
            Ok(self
                .0
                .lock()
                .map_err(|_| GpuError::Malformed("test lock"))?
                .get(&key.encode())
                .cloned())
        }
        fn write(&self, entry: &CacheEntry) -> Result<()> {
            self.0
                .lock()
                .map_err(|_| GpuError::Malformed("test lock"))?
                .insert(entry.key.encode(), entry.encode()?);
            Ok(())
        }
    }

    #[test]
    fn empty_and_one_byte_payloads_round_trip() {
        for bytes in [Vec::new(), vec![4]] {
            let entry = CacheEntry {
                key: key(),
                bytes: bytes.clone(),
            };
            let encoded = entry.encode().unwrap();
            assert_eq!(encoded.len(), ENTRY_OVERHEAD + bytes.len());
            assert_eq!(CacheEntry::decode(&encoded).unwrap(), entry);
        }
    }

    #[test]
    fn every_binding_input_changes_the_cache_key() {
        let original = key();
        assert_eq!(CacheKey::decode(&original.encode()).unwrap(), original);
        let variants = [
            CacheKey {
                host_wave: 32,
                ..original
            },
            CacheKey {
                view_limit: 64,
                ..original
            },
            CacheKey {
                rdna_float: false,
                ..original
            },
            CacheKey {
                mode: KeyMode::Source,
                ..original
            },
            CacheKey {
                entry_format: 2,
                ..original
            },
        ];
        for variant in variants {
            assert_ne!(original.encode(), variant.encode());
        }
    }

    #[test]
    fn corrupt_entries_are_misses_not_successful_translations() {
        let store = MemoryStore::default();
        let cache = Cache::new(store);
        let entry = CacheEntry {
            key: key(),
            bytes: b"synthetic DXIL placeholder".to_vec(),
        };
        cache.insert(entry.clone()).unwrap();
        assert_eq!(cache.lookup(key()).unwrap(), Lookup::Hit(entry));
        let mut encoded = CacheEntry {
            key: key(),
            bytes: vec![1, 2, 3],
        }
        .encode()
        .unwrap();
        encoded[103] ^= 1;
        let store = MemoryStore::default();
        store.0.lock().unwrap().insert(key().encode(), encoded);
        assert_eq!(Cache::new(store).lookup(key()).unwrap(), Lookup::Corrupt);
    }

    #[test]
    fn file_store_round_trips_and_replaces_entries_outside_the_source_tree() {
        let root = std::env::temp_dir().join(format!(
            "x2x-gpu-cache-test-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let cache = Cache::new(FileStore::new(&root).unwrap());
        let first = CacheEntry {
            key: key(),
            bytes: vec![4],
        };
        cache.insert(first.clone()).unwrap();
        assert_eq!(cache.lookup(key()).unwrap(), Lookup::Hit(first));
        let second = CacheEntry {
            key: key(),
            bytes: vec![5, 6],
        };
        cache.insert(second.clone()).unwrap();
        assert_eq!(cache.lookup(key()).unwrap(), Lookup::Hit(second));
        drop(cache);
        std::fs::remove_dir_all(&root).unwrap();

        assert!(FileStore::new(env!("CARGO_MANIFEST_DIR")).is_err());
    }

    #[test]
    fn stale_builds_are_visible_and_require_explicit_refresh() {
        let store = MemoryStore::default();
        let mut old = key();
        old.translator_build = [1; 32];
        let cache = Cache::new(store.clone());
        cache
            .insert(CacheEntry {
                key: old,
                bytes: vec![4],
            })
            .unwrap();
        let current_build = key().translator_build;
        match cache.lookup_for_build(old, current_build).unwrap() {
            Lookup::Stale(entry) => assert_eq!(entry.bytes, vec![4]),
            other => panic!("expected stale entry, got {other:?}"),
        }
        // Normal current-key lookup cannot accidentally return the old build.
        assert_eq!(cache.lookup(key()).unwrap(), Lookup::Miss);
    }
}
